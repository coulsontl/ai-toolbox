//! Optional runtime privacy policy. Wire conversion and credentials remain outside this module.
mod config;
mod model_cache;
pub(crate) mod models;
pub(crate) mod onnx_runtime;
mod payload;
mod personal;
pub(crate) mod plugin_models;
pub(crate) mod reveal;
pub(crate) mod stream;

pub(crate) use config::load_settings;
pub use config::{
    PrivacyAction, PrivacyCustomRule, PrivacyModelSettings, PrivacyRuleKind, PrivacyRules,
    PrivacySettings, PrivacySettingsUpdate,
};

use super::paths::ProxyGatewayPaths;
use super::types::GatewayCliKey;
use super::usage_parser::{
    anthropic_start_input_placeholder_bytes, from_response_body_with_provider_type_and_origin,
    is_anthropic_cumulative_usage_snapshot_bytes, TokenUsage,
};
use crate::db::SqliteDbState;
use crate::plugins::paths::PluginPaths;
use regex::{Captures, Regex, RegexBuilder};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) const TOKEN_PREFIX: &str = "__AITB_PRIV_";
const TOKEN_HEX_LEN: usize = 16;
const MAX_MAPPINGS: usize = 20_000;
const MAX_MAPPING_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESPONSE_IDS: usize = 2048;
const RESPONSE_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_MATCHES: usize = 8192;
const MAX_HITS: usize = 200;
const MAX_WORDS: usize = 500;
const MAX_WORD_BYTES: usize = 200;
const MAX_VALUE_KIND_BYTES: usize = 64;
/// Deterministic placeholders are 64-bit; a salt retry only matters for an
/// astronomically unlikely collision between two different originals.
const MAX_PLACEHOLDER_SALT: u8 = 32;
const PRIVACY_KEY_BYTES: usize = 32;

/// Why a response was intentionally left un-redacted.
///
/// Observability must treat every variant as an explicit opt-out rather than a
/// privacy failure, while still refusing to persist request/response bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrivacySkip {
    /// The request was re-routed to another model (reserved for M4d).
    RouteTo(String),
    /// The provider that served the attempt is configured with `skip_privacy`.
    Provider(String),
}

impl PrivacySkip {
    /// Provider id when this skip came from a provider-level flag.
    pub(crate) fn provider_skipped_id(&self) -> Option<&str> {
        match self {
            Self::Provider(id) => Some(id),
            Self::RouteTo(_) => None,
        }
    }

    /// Target model when the request was intentionally re-routed by `route_to`.
    pub(crate) fn route_to_model(&self) -> Option<&str> {
        match self {
            Self::RouteTo(model) => Some(model),
            Self::Provider(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(default)]
pub struct PrivacyDetail {
    pub matched_values: usize,
    pub restored_values: usize,
    pub rules: BTreeMap<String, usize>,
    pub log_redacted: bool,
    pub failed: bool,
    /// Provider that served the request with `skip_privacy` enabled. Set only
    /// on an intentional skip; no values were masked for this request.
    pub provider_skipped: Option<String>,
    /// Target model the request was routed to by `route_to`. Set only on an
    /// intentional skip; the request body was sent unredacted.
    #[serde(default)]
    pub route_to: Option<String>,
    /// Local model that contributed spans to this request, if any.
    pub model_used: Option<String>,
    /// Failure code when an enabled model could not run (`unavailable`,
    /// `load`, `inference`, `timeout`, `truncated`). Broken codes block a
    /// request before it is sent; `timeout` and `truncated` are observational
    /// and keep the collected spans. Previews and log copies never set this
    /// field.
    pub model_failed: Option<String>,
    /// First-hit order, deduplicated by original value; at most `MAX_HITS`.
    pub hits: Vec<PrivacyHit>,
    pub warned_values: usize,
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
pub struct PrivacyHit {
    /// Empty for `warn` and `block` hits, which never produce a placeholder.
    pub placeholder: String,
    pub kind: String,
    pub rule_id: String,
    /// `rule`, `word`, `known` or `model`.
    pub by: String,
    /// `mask`, `warn` or `block`.
    pub action: String,
    /// UTF-8-safe and never the full original value. Personal kinds keep at
    /// most the first character; secret kinds keep the non-random key head for
    /// values of at least 16 characters. The tail is never kept.
    pub preview: String,
    /// Character count of the original value, not bytes.
    pub original_len: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RedactMode {
    /// Live request: `block` fails closed and `warn` passes the value through.
    Request,
    /// Local preview: records every action but never rejects and never sends.
    Preview,
}

#[derive(Clone, Copy)]
enum RuleFilter {
    None,
    Credentials,
    Password,
    ConnectionString,
    Email,
    Ip,
    Phone,
    IdCard,
    BankCard,
    Ssn,
    Passport,
    Iban,
    Birthday,
    Mac,
    Serial,
    Username,
    Hostname,
    Bucket,
}

struct CompiledRule {
    id: String,
    kind: String,
    by: &'static str,
    regex: Regex,
    priority: i32,
    capture_group: Option<&'static str>,
    filter: RuleFilter,
    whole_word: bool,
}

struct SelectedMatch {
    start: usize,
    end: usize,
    rule_id: String,
    kind: String,
    by: &'static str,
}

#[derive(Debug, Clone)]
struct CompiledModel {
    /// Selected model ID (`astrlink-guard` or `plugin:<plugin>:<model>`);
    /// kept on the snapshot for labels and hit rule IDs.
    name: String,
    min_score: f32,
    /// True when the user saved a score for this model. A plugin model without
    /// one falls back to its package-declared `minScore` at request time.
    score_configured: bool,
}

/// The request path only needs scanning; keeping it behind a trait lets tests
/// and detector-less runtimes skip the model without touching `models.rs`.
pub(crate) trait ModelDetector: Send + Sync {
    fn scan(
        &self,
        text: &str,
        min_score: f32,
        budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError>;

    /// Scan several texts under one deadline. The default is a sequential
    /// fallback for detectors without a native batch protocol.
    fn scan_batch(
        &self,
        texts: &[&str],
        min_score: f32,
        budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        let deadline = Instant::now() + budget;
        let mut scans = Vec::with_capacity(texts.len());
        for text in texts {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                scans.push(models::ModelScan {
                    spans: Vec::new(),
                    timed_out: true,
                    truncated: false,
                });
                continue;
            }
            scans.push(self.scan(text, min_score, remaining)?);
        }
        Ok(scans)
    }
}

impl ModelDetector for models::PrivacyModelStore {
    fn scan(
        &self,
        text: &str,
        min_score: f32,
        budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        self.scan_with_budget(text, min_score, budget)
    }

    fn scan_batch(
        &self,
        texts: &[&str],
        min_score: f32,
        budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        self.scan_batch_with_budget(texts, min_score, budget)
    }
}

/// Resolves the selected model to its detector and effective threshold. This is
/// the only place that distinguishes the built-in model from a plugin model.
enum PrivacyModelDispatcher {
    Builtin {
        detector: Arc<dyn ModelDetector>,
        name: String,
        min_score: f32,
    },
    Plugin {
        manager: Arc<plugin_models::PluginModelManager>,
        name: String,
        min_score: f32,
    },
}

impl PrivacyModelDispatcher {
    fn new(
        model: &CompiledModel,
        builtin: Option<Arc<dyn ModelDetector>>,
        plugin_manager: Option<Arc<plugin_models::PluginModelManager>>,
    ) -> Result<Self, models::PrivacyModelError> {
        if plugin_models::is_plugin_model_id(&model.name) {
            let manager = plugin_manager.ok_or_else(|| {
                models::PrivacyModelError::RuntimeUnavailable(
                    "plugin model manager is unavailable".into(),
                )
            })?;
            // A plugin model without a user score falls back to the threshold
            // declared in the plugin's `options.models`.
            let min_score = if model.score_configured {
                model.min_score
            } else {
                manager
                    .declared_min_score(&model.name)
                    .unwrap_or(model.min_score)
            };
            Ok(Self::Plugin {
                manager,
                name: model.name.clone(),
                min_score,
            })
        } else {
            let detector = builtin.ok_or_else(|| {
                models::PrivacyModelError::RuntimeUnavailable(
                    "privacy model detector is unavailable".into(),
                )
            })?;
            Ok(Self::Builtin {
                detector,
                name: model.name.clone(),
                min_score: model.min_score,
            })
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::Builtin { name, .. } | Self::Plugin { name, .. } => name,
        }
    }

    fn scan(
        &self,
        text: &str,
        budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        match self {
            Self::Builtin {
                detector,
                min_score,
                ..
            } => detector.scan(text, *min_score, budget),
            Self::Plugin {
                manager,
                name,
                min_score,
            } => manager.scan(name, text, *min_score, budget),
        }
    }

    fn scan_batch(
        &self,
        texts: &[&str],
        budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        match self {
            Self::Builtin {
                detector,
                min_score,
                ..
            } => detector.scan_batch(texts, *min_score, budget),
            Self::Plugin {
                manager,
                name,
                min_score,
            } => manager.scan_batch(name, texts, *min_score, budget),
        }
    }
}

const MAX_MODEL_CACHE_TEXTS: usize = 128;

fn text_digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// One detector span ready for `select_matches`: `kind` is the placeholder
/// kind and `rule_id` is the provenance shown in hit details (a selected
/// model's `model:<name>`, or a rule category's full `plugin:<pkg>:<category>`
/// id).
#[derive(Debug, Clone, PartialEq)]
struct RequestSpan {
    start: usize,
    end: usize,
    kind: String,
    score: f32,
    rule_id: String,
}

/// One detector consulted for a live request: the selected model (built-in or
/// plugin) and each enabled rule pack with at least one category on.
enum ScanSource {
    Model(PrivacyModelDispatcher),
    RulePack {
        manager: Arc<plugin_models::PluginModelManager>,
        detector_id: String,
        /// Enabled category labels mapped to their full category id.
        labels: HashMap<String, String>,
    },
}

impl ScanSource {
    fn scan(
        &self,
        text: &str,
        budget: Duration,
    ) -> Result<models::ModelScan, models::PrivacyModelError> {
        match self {
            Self::Model(dispatcher) => dispatcher.scan(text, budget),
            Self::RulePack {
                manager,
                detector_id,
                ..
            } => manager.scan(
                detector_id,
                text,
                plugin_models::PLUGIN_MIN_SCORE_FLOOR as f32,
                budget,
            ),
        }
    }

    fn scan_batch(
        &self,
        texts: &[&str],
        budget: Duration,
    ) -> Result<Vec<models::ModelScan>, models::PrivacyModelError> {
        match self {
            Self::Model(dispatcher) => dispatcher.scan_batch(texts, budget),
            Self::RulePack {
                manager,
                detector_id,
                ..
            } => manager.scan_batch(
                detector_id,
                texts,
                plugin_models::PLUGIN_MIN_SCORE_FLOOR as f32,
                budget,
            ),
        }
    }

    /// The selected model name recorded in `detail.model_used`; rule packs
    /// are supplementary detectors and never claim the selected model slot.
    fn used_name(&self) -> Option<&str> {
        match self {
            Self::Model(dispatcher) => Some(dispatcher.name()),
            Self::RulePack { .. } => None,
        }
    }

    fn tag_spans(&self, spans: Vec<models::ModelSpan>) -> Vec<RequestSpan> {
        match self {
            Self::Model(dispatcher) => {
                let rule_id = format!("model:{}", dispatcher.name());
                spans
                    .into_iter()
                    .map(|span| RequestSpan {
                        start: span.start,
                        end: span.end,
                        kind: span.kind,
                        score: span.score,
                        rule_id: rule_id.clone(),
                    })
                    .collect()
            }
            Self::RulePack { labels, .. } => spans
                .into_iter()
                .filter_map(|span| {
                    // Disabled categories and undeclared labels are dropped
                    // even if the launcher reported them.
                    let rule_id = labels.get(&span.kind)?.clone();
                    Some(RequestSpan {
                        start: span.start,
                        end: span.end,
                        kind: span.kind,
                        score: span.score,
                        rule_id,
                    })
                })
                .collect(),
        }
    }
}

/// Per-request detector budget and text cache. The lock is never held while
/// the detector runs: scanning may block for the whole remaining budget. Texts
/// are keyed by SHA-256 so long tool payloads never duplicate request text
/// here.
struct ModelRequestCache {
    budget: Duration,
    started: Option<Instant>,
    disabled: bool,
    used: Option<String>,
    /// A broken outcome (unavailable/load/inference) that must fail the
    /// request closed. Kept separately from `busy` so an earlier truncation or
    /// timeout can never mask a later broken error.
    broken: Option<String>,
    /// A busy outcome (timeout/truncated) that leaves the request usable.
    busy: Option<String>,
    spans: HashMap<[u8; 32], Vec<RequestSpan>>,
}

impl ModelRequestCache {
    fn new(budget: Duration) -> Self {
        Self {
            budget,
            started: None,
            disabled: false,
            used: None,
            broken: None,
            busy: None,
            spans: HashMap::new(),
        }
    }

    fn summary(&self) -> (Option<String>, Option<String>) {
        // Broken outcomes win: the detail must report the real failing code
        // even when an earlier truncated/timeout result is also recorded.
        (
            self.used.clone(),
            self.broken.clone().or_else(|| self.busy.clone()),
        )
    }

    fn record_broken(&mut self, code: &str) {
        self.disabled = true;
        if self.broken.is_none() {
            self.broken = Some(code.to_string());
        }
    }

    fn record_busy(&mut self, code: &str) {
        if code == "timeout" {
            self.disabled = true;
        }
        if self.busy.is_none() || code == "timeout" {
            self.busy = Some(code.to_string());
        }
    }

    /// Remaining request budget, or `None` once the budget is exhausted. An
    /// exhausted budget is a `timeout` (busy), not a broken model.
    fn remaining(&mut self) -> Option<Duration> {
        let started = *self.started.get_or_insert_with(Instant::now);
        let elapsed = started.elapsed();
        if elapsed >= self.budget {
            self.record_busy("timeout");
            return None;
        }
        Some(self.budget - elapsed)
    }

    fn spans(&self, key: &[u8; 32]) -> Option<Vec<RequestSpan>> {
        self.spans.get(key).cloned()
    }

    fn insert(&mut self, key: [u8; 32], spans: Vec<RequestSpan>) {
        if self.spans.len() < MAX_MODEL_CACHE_TEXTS || self.spans.contains_key(&key) {
            self.spans.insert(key, spans);
        }
    }

    /// Add one detector's spans to a prefetched text, creating the entry even
    /// when empty so later texts do not rescan a clean result.
    fn append(&mut self, key: [u8; 32], spans: Vec<RequestSpan>) {
        if let Some(existing) = self.spans.get_mut(&key) {
            existing.extend(spans);
        } else {
            self.insert(key, spans);
        }
    }
}

fn run_blocking<T>(task: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(task)
        }
        _ => task(),
    }
}

fn model_error_code(error: &models::PrivacyModelError) -> &'static str {
    match error {
        models::PrivacyModelError::NotDownloaded
        | models::PrivacyModelError::RuntimeUnavailable(_)
        | models::PrivacyModelError::Download(_)
        | models::PrivacyModelError::DownloadBusy => "unavailable",
        models::PrivacyModelError::Load(_) => "load",
        models::PrivacyModelError::Inference(_) => "inference",
        models::PrivacyModelError::Timeout => "timeout",
    }
}

/// `timeout` and `truncated` are busy/partial outcomes: the request continues
/// with the spans it already has and rule-based masking covers the rest.
fn is_busy_model_failure(code: &str) -> bool {
    matches!(code, "timeout" | "truncated")
}

/// Store one detector scan result and record request-level pressure. Broken
/// errors are recorded independently of busy outcomes so the request-mode
/// caller always fails closed, even when a truncation or timeout was seen
/// first. The returned bool stops further detectors for this text/pass.
fn apply_scan_outcome(
    cache: &Mutex<ModelRequestCache>,
    source: &ScanSource,
    result: Result<models::ModelScan, models::PrivacyModelError>,
) -> (Vec<RequestSpan>, bool) {
    match result {
        Ok(scan) => {
            let timed_out = scan.timed_out;
            let truncated = scan.truncated;
            let tagged = source.tag_spans(scan.spans);
            {
                let mut cache = cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(name) = source.used_name() {
                    cache.used = Some(name.to_string());
                }
                if timed_out {
                    cache.record_busy("timeout");
                } else if truncated {
                    cache.record_busy("truncated");
                }
            }
            if timed_out {
                models::note_scan_timeout();
            } else if !truncated {
                models::note_scan_success();
            }
            (tagged, timed_out)
        }
        Err(error) => {
            let code = model_error_code(&error);
            {
                let mut cache = cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                // A timeout is busy, not broken: keep the spans collected so
                // far and let the rules cover the remainder. Any other detector
                // error is broken and unconditionally wins over a busy outcome.
                if code == "timeout" {
                    cache.record_busy(code);
                } else {
                    cache.record_broken(code);
                }
            }
            if code == "timeout" {
                models::note_scan_timeout();
            }
            (Vec::new(), true)
        }
    }
}

/// Scan one text through a single source and share one time budget across the
/// whole request. Kept for focused budget tests; live requests walk all
/// sources in `model_spans_for_text`.
#[cfg(test)]
fn scan_text_with_cache(
    cache: &Mutex<ModelRequestCache>,
    source: &ScanSource,
    text: &str,
) -> Vec<RequestSpan> {
    let key = text_digest(text);
    let remaining = {
        let mut cache = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A text scanned before the request ran out of budget stays usable.
        if let Some(spans) = cache.spans(&key) {
            return spans;
        }
        if cache.disabled {
            return Vec::new();
        }
        let Some(remaining) = cache.remaining() else {
            drop(cache);
            models::note_scan_timeout();
            return Vec::new();
        };
        remaining
    };
    let result = run_blocking(|| source.scan(text, remaining));
    let (spans, _) = apply_scan_outcome(cache, source, result);
    cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, spans.clone());
    spans
}

pub(crate) struct CompiledPolicy {
    enabled: bool,
    rules: Vec<CompiledRule>,
    allowlist: Vec<String>,
    passwords: bool,
    actions: HashMap<String, PrivacyAction>,
    keep_key_shape: bool,
    notify_masked: bool,
    route_to: Option<String>,
    model: Option<CompiledModel>,
    /// Saved per-category rule pack switches, keyed by full category id.
    rule_categories: BTreeMap<String, bool>,
}

impl CompiledPolicy {
    fn disabled() -> Arc<Self> {
        Arc::new(Self {
            enabled: false,
            rules: Vec::new(),
            allowlist: Vec::new(),
            passwords: false,
            actions: HashMap::new(),
            keep_key_shape: false,
            notify_masked: false,
            route_to: None,
            model: None,
            rule_categories: BTreeMap::new(),
        })
    }

    /// Whether this request's policy snapshot asked for a masking notification.
    /// Read from the compiled snapshot so the request path never queries SQLite.
    pub(crate) fn notify_masked(&self) -> bool {
        self.notify_masked
    }

    fn action_for(&self, kind: &str) -> PrivacyAction {
        self.actions.get(kind).copied().unwrap_or_default()
    }

    /// Whether a rule pack category is on. A category with no saved entry
    /// follows its declared `on` default.
    fn rule_category_enabled(&self, id: &str, default_on: bool) -> bool {
        self.rule_categories.get(id).copied().unwrap_or(default_on)
    }

    fn has_block_actions(&self) -> bool {
        self.actions
            .values()
            .any(|action| *action == PrivacyAction::Block)
    }

    pub(crate) fn compile(settings: &PrivacySettings) -> Result<Arc<Self>, String> {
        let config = &settings.rules;
        if config.custom.len() > 100 || config.allowlist.len() > 1000 {
            return Err(
                "privacy_config_limit: at most 100 custom rules and 1000 allowed values".into(),
            );
        }
        if config
            .allowlist
            .iter()
            .any(|value| value.trim().is_empty() || value.len() > 4096)
        {
            return Err("privacy_allowlist_invalid: values must contain 1 to 4096 bytes".into());
        }
        // `route_to` is a model id forwarded upstream; control characters would
        // split/obfuscate headers and an unbounded value is never legitimate.
        let route_to = match settings.route_to.as_deref() {
            Some(value) => {
                let value = value.trim();
                if value.is_empty() {
                    None
                } else if value.len() > 512 || value.chars().any(char::is_control) {
                    return Err("privacy_route_to_invalid".into());
                } else {
                    Some(value.to_string())
                }
            }
            None => None,
        };
        // Model settings are validated even while the model is disabled, so a
        // stale or hand-edited record cannot silently become activatable.
        // `None` and the empty string mean the built-in model.
        let model_name = settings
            .model
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .map(|name| {
                if plugin_models::is_valid_model_id(name) {
                    Ok(name.to_string())
                } else {
                    Err("privacy_model_unknown".to_string())
                }
            })
            .transpose()?
            .unwrap_or_else(|| models::MODEL_NAME.to_string());
        for (name, score) in &settings.model_scores {
            // A score for a plugin that has since been uninstalled stays
            // savable; availability is checked by the catalog/request path.
            if !plugin_models::is_valid_model_id(name) {
                return Err("privacy_model_unknown".into());
            }
            if !(models::MIN_SCORE_FLOOR as f64..=1.0).contains(score) {
                return Err("privacy_model_score_invalid".into());
            }
        }
        let model = if settings.model.enabled {
            let configured_score = settings.model_scores.get(&model_name).copied();
            let min_score = configured_score.unwrap_or(models::DEFAULT_MIN_SCORE as f64) as f32;
            Some(CompiledModel {
                name: model_name,
                min_score,
                score_configured: configured_score.is_some(),
            })
        } else {
            None
        };
        let mut rules = Vec::new();
        let mut ids = HashSet::new();
        for id in &config.builtins {
            if !ids.insert(id.clone()) {
                return Err("privacy_duplicate_rule".into());
            }
            // `credentials` splits into stable kinds: standalone API key shapes
            // (API_KEY) and JWT/header credentials (TOKEN). Both share the
            // builtin id so `detail.rules` keeps its builtin-id contract.
            let compiled: Vec<(
                &'static str,
                &'static str,
                i32,
                Option<&'static str>,
                RuleFilter,
            )> = match id.as_str() {
                "credentials" => vec![
                    (
                        CREDENTIALS_TOKEN_PATTERN,
                        "API_KEY",
                        80,
                        None,
                        RuleFilter::Credentials,
                    ),
                    (CREDENTIALS_JWT_PATTERN, "TOKEN", 80, None, RuleFilter::None),
                    (
                        CREDENTIALS_AUTHORIZATION_PATTERN,
                        "TOKEN",
                        80,
                        Some("secret"),
                        RuleFilter::None,
                    ),
                    (
                        CREDENTIALS_COOKIE_PATTERN,
                        "TOKEN",
                        80,
                        Some("secret"),
                        RuleFilter::None,
                    ),
                ],
                "private_keys" => vec![(
                    r"(?s)-----BEGIN (?:RSA |EC |OPENSSH |DSA |ENCRYPTED )?PRIVATE KEY-----.*?-----END (?:RSA |EC |OPENSSH |DSA |ENCRYPTED )?PRIVATE KEY-----",
                    "PRIVATE_KEY",
                    100,
                    None,
                    RuleFilter::None,
                )],
                "passwords" => vec![(
                    PASSWORDS_PATTERN,
                    "PASSWORD",
                    70,
                    Some("secret"),
                    RuleFilter::Password,
                )],
                "connection_strings" => vec![(
                    CONNECTION_STRINGS_PATTERN,
                    "SECRET",
                    90,
                    Some("secret"),
                    RuleFilter::ConnectionString,
                )],
                "email" => vec![(EMAIL_PATTERN, "EMAIL", 10, Some("email"), RuleFilter::Email)],
                "ip" => vec![(IP_PATTERN, "IP", 10, None, RuleFilter::Ip)],
                _ => personal::builtin_rules(id)
                    .ok_or_else(|| format!("privacy_builtin_unknown: {id}"))?,
            };
            for (pattern, kind, priority, capture_group, filter) in compiled {
                rules.push(CompiledRule {
                    id: id.clone(),
                    kind: kind.to_string(),
                    by: "rule",
                    regex: Regex::new(pattern).map_err(|_| "privacy_builtin_invalid")?,
                    priority,
                    capture_group,
                    filter,
                    whole_word: false,
                });
            }
        }
        for rule in &config.custom {
            if rule.id.is_empty()
                || rule.id.len() > 64
                || !rule
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                || !ids.insert(rule.id.clone())
            {
                return Err(
                    "privacy_rule_id_invalid: rule IDs must be unique ASCII identifiers".into(),
                );
            }
            if rule.name.trim().is_empty()
                || rule.name.len() > 200
                || rule.pattern.is_empty()
                || rule.pattern.len() > 4096
            {
                return Err(format!("privacy_rule_invalid: {}", rule.id));
            }
            let value_kind = normalize_value_kind(&rule.value_kind);
            if value_kind.len() > MAX_VALUE_KIND_BYTES {
                return Err(format!("privacy_rule_value_kind_invalid: {}", rule.id));
            }
            let pattern = match rule.kind {
                PrivacyRuleKind::Literal => regex::escape(&rule.pattern),
                PrivacyRuleKind::Regex => rule.pattern.clone(),
                PrivacyRuleKind::Prefix => {
                    // Magpie masks the prefix and at least eight key characters
                    // anywhere in the text; anchoring it would leave keys in the
                    // middle of a prompt in the clear.
                    let prefix = rule.pattern.trim();
                    if !(3..=64).contains(&prefix.chars().count()) {
                        return Err(format!("privacy_rule_prefix_invalid: {}", rule.id));
                    }
                    format!("{}[A-Za-z0-9_-]{{8,}}", regex::escape(prefix))
                }
            };
            let regex = RegexBuilder::new(&pattern).size_limit(1024 * 1024).build()
                .map_err(|_| format!("privacy_regex_invalid: {} (use Rust regex syntax; no lookaround or backreferences)", rule.id))?;
            if regex.is_match("") {
                return Err(format!("privacy_regex_empty_match: {}", rule.id));
            }
            if rule.enabled {
                rules.push(CompiledRule {
                    id: rule.id.clone(),
                    kind: value_kind,
                    by: "rule",
                    regex,
                    priority: rule.priority,
                    capture_group: None,
                    filter: RuleFilter::None,
                    whole_word: false,
                });
            }
        }
        if settings.words.len() > MAX_WORDS {
            return Err(format!("privacy_words_limit: at most {MAX_WORDS} words"));
        }
        let mut seen_words = HashSet::new();
        for word in &settings.words {
            let word = word.trim();
            if word.is_empty() || word.len() > MAX_WORD_BYTES {
                return Err(format!(
                    "privacy_words_invalid: each word must contain 1 to {MAX_WORD_BYTES} bytes"
                ));
            }
            if !seen_words.insert(word.to_string()) {
                continue;
            }
            let regex = RegexBuilder::new(&regex::escape(word))
                .case_insensitive(settings.words_any_case)
                .size_limit(1024 * 1024)
                .build()
                .map_err(|_| format!("privacy_word_invalid: {word}"))?;
            rules.push(CompiledRule {
                id: "words".to_string(),
                kind: "TERM".to_string(),
                by: "word",
                regex,
                priority: 120,
                capture_group: None,
                filter: RuleFilter::None,
                whole_word: settings.words_whole,
            });
        }
        rules.sort_by(|a, b| b.priority.cmp(&a.priority));
        let mut allowlist = config
            .allowlist
            .iter()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        allowlist.sort_by(|a, b| b.len().cmp(&a.len()));
        allowlist.dedup();
        let mut actions = HashMap::new();
        for (kind, action) in &settings.actions {
            if let Some(kind) = normalize_action_kind(kind) {
                actions.insert(kind, *action);
            }
        }
        let mut rule_categories = BTreeMap::new();
        for (id, on) in &settings.plugin_rule_categories {
            let id = id.trim();
            // Full category ids are `plugin:<package>:<category_id>`; stale
            // entries for uninstalled plugins stay savable, but malformed keys
            // are rejected instead of silently ignored.
            if !id.starts_with(plugin_models::PLUGIN_MODEL_PREFIX)
                || id.len() <= plugin_models::PLUGIN_MODEL_PREFIX.len()
                || id.len() > 512
                || id
                    .chars()
                    .any(|character| character.is_whitespace() || character.is_control())
            {
                return Err("privacy_rule_category_invalid".into());
            }
            rule_categories.insert(id.to_string(), *on);
        }
        Ok(Arc::new(Self {
            enabled: settings.enabled,
            rules,
            allowlist,
            passwords: config.builtins.iter().any(|id| id == "passwords"),
            actions,
            keep_key_shape: settings.keep_key_shape,
            notify_masked: settings.notify_masked,
            route_to,
            model,
            rule_categories,
        }))
    }

    fn allowlisted(&self, text: &str) -> bool {
        let text = text.trim().to_ascii_lowercase();
        !text.is_empty() && self.allowlist.iter().any(|value| value == &text)
    }

    fn allowlist_ranges(&self, text: &str) -> Vec<(usize, usize)> {
        if self.allowlist.is_empty() {
            return Vec::new();
        }
        // `to_ascii_lowercase` keeps byte offsets identical to the original.
        let lower = text.to_ascii_lowercase();
        let mut ranges = Vec::new();
        for value in &self.allowlist {
            for (start, matched) in lower.match_indices(value.as_str()) {
                ranges.push((start, start + matched.len()));
            }
        }
        ranges
    }

    fn matches(&self, text: &str, credential: bool) -> Result<Vec<SelectedMatch>, String> {
        if self.allowlisted(text) {
            return Ok(Vec::new());
        }
        let mut selected: Vec<SelectedMatch> = Vec::new();
        let mut protected = placeholder_ranges(text);
        protected.extend(self.allowlist_ranges(text));
        if credential
            && self.passwords
            && !text.is_empty()
            && !is_exact_placeholder(text)
            && !is_exact_shaped_placeholder(text)
        {
            return Ok(vec![SelectedMatch {
                start: 0,
                end: text.len(),
                rule_id: "passwords".to_string(),
                kind: "PASSWORD".to_string(),
                by: "rule",
            }]);
        }
        for rule in &self.rules {
            for captures in rule.regex.captures_iter(text) {
                let Some(found) = rule
                    .capture_group
                    .and_then(|name| captures.name(name))
                    .or_else(|| captures.get(0))
                else {
                    continue;
                };
                if found.is_empty() {
                    return Err("privacy_regex_empty_match".into());
                }
                if self.allowlisted(found.as_str()) || found.as_str().contains(TOKEN_PREFIX) {
                    continue;
                }
                let start = found.start();
                let end = found.end();
                if rule.whole_word && !whole_word_match(text, start, end) {
                    continue;
                }
                if !rule_accepts(rule.filter, &captures, text, start, end) {
                    continue;
                }
                if protected
                    .iter()
                    .any(|(left, right)| start < *right && end > *left)
                {
                    continue;
                }
                if !selected
                    .iter()
                    .any(|found| start < found.end && end > found.start)
                {
                    selected.push(SelectedMatch {
                        start,
                        end,
                        rule_id: rule.id.clone(),
                        kind: rule.kind.clone(),
                        by: rule.by,
                    });
                    if selected.len() > MAX_MATCHES {
                        return Err("privacy_match_limit".into());
                    }
                }
            }
        }
        selected.sort_by_key(|found| found.start);
        Ok(selected)
    }
}

/// Custom-rule kinds are display/action labels, not match syntax: uppercase
/// them and fold spaces/dots/hyphens into underscores.
fn normalize_value_kind(raw: &str) -> String {
    let mut kind = String::with_capacity(raw.len());
    for character in raw.trim().to_ascii_uppercase().chars() {
        match character {
            ' ' | '.' | '-' => kind.push('_'),
            'A'..='Z' | '0'..='9' | '_' => kind.push(character),
            _ => {}
        }
    }
    let kind = kind.trim_matches('_').to_string();
    if kind.is_empty() {
        "CUSTOM".to_string()
    } else {
        kind
    }
}

fn normalize_action_kind(raw: &str) -> Option<String> {
    let kind = raw.trim().to_ascii_uppercase();
    if kind.is_empty()
        || !kind
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    Some(kind)
}

/// `words_whole` means the literal touch no Unicode word character on either
/// side. CJK text therefore only matches when the word stands alone, which is
/// what a user asking for whole-word matching expects.
fn whole_word_match(text: &str, start: usize, end: usize) -> bool {
    let word_character = |character: char| character.is_alphanumeric() || character == '_';
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    !before.is_some_and(word_character) && !after.is_some_and(word_character)
}

/// Personal data and word kinds may keep at most the first character.
fn personal_preview_kind(kind: &str) -> bool {
    matches!(
        kind,
        "PRIVATE_PERSON"
            | "PRIVATE_ADDRESS"
            | "EMAIL"
            | "IP"
            | "PHONE"
            | "ID_CARD"
            | "BANK_CARD"
            | "ACCOUNT"
            | "SSN"
            | "PASSPORT"
            | "IBAN"
            | "BIRTHDAY"
            | "MAC"
            | "SERIAL"
            | "USERNAME"
            | "HOSTNAME"
            | "BUCKET"
            | "TERM"
    )
}

/// Magpie `Hint`: up to four leading letters, `-` or `_`, ending at the
/// separator that names the key's kind. A value without such a head keeps one
/// character at most.
fn non_random_prefix_len(characters: &[char]) -> usize {
    let mut length = 0;
    for character in characters {
        let separator = *character == '-' || *character == '_';
        if length >= 4 || !(character.is_ascii_alphabetic() || separator) {
            break;
        }
        length += 1;
        if separator {
            break;
        }
    }
    length.max(1)
}

/// Kind-aware preview: personal data keeps at most its first character and a
/// secret keeps the non-random head of a key. The tail is never kept, and
/// values of one or two characters are fully masked.
fn preview_of(kind: &str, original: &str) -> String {
    let characters = original.chars().collect::<Vec<_>>();
    let length = characters.len();
    if length <= 2 {
        return "*".repeat(length);
    }
    let head_len = if personal_preview_kind(kind) {
        1
    } else if length >= 16 {
        non_random_prefix_len(&characters)
    } else {
        0
    };
    if head_len == 0 {
        return "*".repeat(length);
    }
    let mut preview = characters[..head_len].iter().collect::<String>();
    preview.push('…');
    preview
}

fn blocked_message(kind: &str, rule_id: &str) -> String {
    format!("privacy_request_blocked: kind={kind} rule={rule_id}")
}

const CREDENTIALS_TOKEN_PATTERN: &str = r#"(?:AIza[0-9A-Za-z_-]{30,}|ASIA[0-9A-Z]{16}|(?:sk|rk)_live_[0-9A-Za-z]{16,}|glpat-[0-9A-Za-z_-]{20,}|hf_[A-Za-z0-9]{20,}|gsk_[A-Za-z0-9]{20,}|xai-[A-Za-z0-9]{20,}|npm_[A-Za-z0-9]{20,}|pypi-[A-Za-z0-9_-]{20,}|cf(?:ut|at|k|oat)_[A-Za-z0-9_-]{20,}|SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}|ark-[A-Za-z0-9_-]{20,}|sk-(?:proj-|ant-|or-v1-)?[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[A-Za-z0-9-]{20,})"#;

const CREDENTIALS_JWT_PATTERN: &str =
    r#"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"#;

const CREDENTIALS_AUTHORIZATION_PATTERN: &str = r#"(?i)\b(?:authorization|proxy-authorization)\s*[:=]\s*(?:bearer|basic|digest|token)\s+(?P<secret>[^\r\n"',;<>]{8,})"#;

const CREDENTIALS_COOKIE_PATTERN: &str =
    r#"(?i)\b(?:cookie|set-cookie)\s*[:=]\s*(?P<secret>[^\r\n"',;<>]{8,})"#;

const PASSWORDS_PATTERN: &str = r#"(?:(?i:password|passwd|pwd|passphrase|secret|token|api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|private[_-]?key|credential)\s*[:=]\s*|[A-Z][A-Z0-9_]*(?:_KEY|_PASS|_PASSWORD|_SECRET|_TOKEN)\s*[:=]\s*|(?i:密码|密钥|令牌|口令)\s*[：:=是为]\s*)["'`]?(?P<secret>[^\s"'`,;}{)\]<>]{4,})"#;

const CONNECTION_STRINGS_PATTERN: &str = r#"(?i)\b(?:https?|ftps?|sftp|socks5h?|postgres(?:ql)?|mariadb|mysql|mongodb(?:\+srv)?|rediss?|amqp(?:s)?|mssql|clickhouse)://(?P<user>[^\s/@:{}]*):(?P<secret>[^\s@/"'`;,\]}>{}]+)@"#;

const EMAIL_PATTERN: &str = r"(?:^|[^A-Za-z0-9_:./-])(?P<email>[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+)\b";

const IP_PATTERN: &str = r"\b(?:(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\b";

fn rule_accepts(
    filter: RuleFilter,
    captures: &Captures<'_>,
    text: &str,
    start: usize,
    end: usize,
) -> bool {
    match filter {
        RuleFilter::None => true,
        RuleFilter::Credentials => credential_value_is_real(&text[start..end]),
        RuleFilter::Password => {
            password_key_is_secret(captures, text, start)
                && password_value_is_real(&text[start..end])
        }
        RuleFilter::ConnectionString => connection_password_is_real(captures, &text[start..end]),
        RuleFilter::Email => email_value_is_real(&text[start..end]),
        RuleFilter::Ip => ip_value_is_real(text, start, end),
        RuleFilter::Phone => personal::phone_value_is_real(text, start, end),
        RuleFilter::IdCard => personal::id_card_value_is_real(text, start, end),
        RuleFilter::BankCard => personal::bank_card_value_is_real(text, start, end),
        RuleFilter::Ssn => personal::ssn_value_is_real(text, start, end),
        RuleFilter::Passport => personal::passport_value_is_real(text, start, end),
        RuleFilter::Iban => personal::iban_value_is_real(text, start, end),
        RuleFilter::Birthday => personal::birthday_value_is_real(&text[start..end]),
        RuleFilter::Mac => personal::mac_value_is_real(text, start, end),
        RuleFilter::Serial => personal::serial_value_is_real(&text[start..end]),
        RuleFilter::Username => personal::username_value_is_real(text, start, end),
        RuleFilter::Hostname => personal::hostname_value_is_real(&text[start..end]),
        RuleFilter::Bucket => personal::bucket_value_is_real(&text[start..end]),
    }
}

fn credential_value_is_real(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let Some(_) = lower.strip_prefix("sk-") else {
        return true;
    };
    // Prefix checks are case-insensitive so `SK-hynix-...` gets the same
    // prose treatment as the lowercase spelling.
    if ["sk-proj-", "sk-ant-", "sk-or-v1-"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }
    let rest = &value[3..];
    let lower_rest = lower[3..].to_string();
    // News-style slugs ("sk-hynix-Q3-profit") are prose for this gateway.
    if lower_rest.starts_with("hynix-") {
        return false;
    }
    // Every real token carries mixed case, a digit or a long hex payload.
    rest.chars().any(|character| character.is_ascii_uppercase())
        || rest.chars().any(|character| character.is_ascii_digit())
        || (rest.len() >= 24 && rest.chars().all(|character| character.is_ascii_hexdigit()))
}

/// `*_KEY` names are only sensitive when they are uppercase environment
/// variables, and even then some are ordinary identifiers (cache keys, ORM
/// primary/foreign keys). Everything else keeps the case-insensitive keyword
/// behavior.
fn password_key_is_secret(captures: &Captures<'_>, text: &str, secret_start: usize) -> bool {
    let Some(full) = captures.get(0) else {
        return true;
    };
    if secret_start < full.start() || secret_start > text.len() {
        return true;
    }
    let key = text[full.start()..secret_start]
        .split(|character| matches!(character, ':' | '=' | '：'))
        .next()
        .unwrap_or_default()
        .trim();
    !matches!(
        key.to_ascii_uppercase().as_str(),
        "CACHE_KEY"
            | "SORT_KEY"
            | "PUBLIC_KEY"
            | "PROMPT_CACHE_KEY"
            | "PRIMARY_KEY"
            | "FOREIGN_KEY"
    )
}

fn password_value_is_real(value: &str) -> bool {
    let value = value.trim();
    if value.len() < 4 {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with('$')
        || lower.starts_with('<')
        || lower.starts_with('{')
        || lower.starts_with("process.env.")
        || lower.starts_with("env.")
        || lower.starts_with("os.")
    {
        return false;
    }
    if matches!(
        lower.as_str(),
        "string"
            | "number"
            | "boolean"
            | "null"
            | "undefined"
            | "true"
            | "false"
            | "object"
            | "array"
            | "password"
            | "secret"
            | "token"
            | "passwd"
            | "pwd"
    ) {
        return false;
    }
    if value.starts_with('/')
        || value.starts_with('~')
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with(".\\")
    {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    if value.chars().all(|character| !character.is_alphanumeric()) {
        return false;
    }
    true
}

fn connection_password_is_real(captures: &Captures<'_>, password: &str) -> bool {
    let user = captures
        .name("user")
        .map(|found| found.as_str())
        .unwrap_or("");
    if password.is_empty() || user.eq_ignore_ascii_case(password) {
        return false;
    }
    // Documentation placeholders and test credentials do not name a secret.
    if matches!(
        password.to_ascii_lowercase().as_str(),
        "pass" | "password" | "secret" | "test" | "changeme" | "example"
    ) {
        return false;
    }
    !user.contains('$') && !password.contains('$')
}

fn email_value_is_real(value: &str) -> bool {
    let Some((local, domain)) = value.rsplit_once('@') else {
        return false;
    };
    if local.eq_ignore_ascii_case("git") {
        return false;
    }
    let domain = domain.to_ascii_lowercase();
    let first = domain.split('.').next().unwrap_or_default();
    // Local-only hosts are not routable identities; example domains are ordinary
    // text to the model and stay redactable so test fixtures behave like real data.
    if matches!(first, "localhost" | "local") {
        return false;
    }
    let extension = domain.rsplit('.').next().unwrap_or_default();
    const FILE_EXTENSIONS: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "svg", "webp", "avif", "bmp", "ico", "pdf", "md", "txt",
        "json", "jsonl", "yaml", "yml", "toml", "rs", "ts", "tsx", "js", "jsx", "css", "html",
        "htm", "xml", "zip", "tar", "gz", "tgz", "lock", "log", "csv", "xlsx", "xls", "docx",
        "doc", "exe", "dll", "so", "dylib", "mp4", "mp3", "wav", "sh", "py", "go", "java", "rb",
        "php", "c", "h", "cpp", "hpp", "wasm", "map",
    ];
    !FILE_EXTENSIONS.contains(&extension)
}

fn ip_value_is_real(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    if start > 0 {
        let before = bytes[start - 1];
        if before.is_ascii_alphanumeric() || before == b'.' || before == b':' || before == b'/' {
            return false;
        }
    }
    if bytes.get(end).is_some_and(|byte| *byte == b'.')
        && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
    {
        return false;
    }
    let prefix = text[..start].trim_end();
    let word = prefix
        .rsplit(|character: char| !character.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    !(word.eq_ignore_ascii_case("version")
        || word.eq_ignore_ascii_case("ver")
        || word.eq_ignore_ascii_case("v"))
}

/// The route key is the CLI's `as_str()` spelling, so every takeover key must
/// have an explicit arm; the fallback only serves the preview/unknown callers.
fn cli_key_from_route_key(cli: &str) -> GatewayCliKey {
    match cli {
        "claude" => GatewayCliKey::Claude,
        "claude_desktop" => GatewayCliKey::ClaudeDesktop,
        "gemini" => GatewayCliKey::Gemini,
        "kimi" => GatewayCliKey::Kimi,
        "grok" => GatewayCliKey::Grok,
        "antigravity" => GatewayCliKey::Antigravity,
        "workbuddy_desktop" | "workbuddy" => GatewayCliKey::Workbuddy,
        "codebuddy_cli" | "codebuddy" => GatewayCliKey::Codebuddy,
        _ => GatewayCliKey::Codex,
    }
}

/// Ranges of complete placeholders (including Markdown-escaped tolerant forms).
fn placeholder_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut offset = 0;
    while let Some(start) = next_placeholder_start(text, offset) {
        match parse_placeholder(text, start) {
            PlaceholderParse::Valid { end, .. } => {
                ranges.push((start, end));
                offset = end;
            }
            PlaceholderParse::Incomplete => break,
            PlaceholderParse::NotPlaceholder { consumed } => {
                offset = start + consumed.max(1);
            }
        }
    }
    ranges
}

fn is_exact_placeholder(text: &str) -> bool {
    let trimmed = text.trim();
    matches!(
        parse_placeholder(trimmed, 0),
        PlaceholderParse::Valid { end, .. } if end == trimmed.len()
    )
}

/// Structured credential fields may already hold a shaped placeholder from an
/// earlier turn (`sk-proj-__AITB_PRIV_<hex>__`). It is already redacted and
/// must not be treated as a whole-value password again.
fn is_exact_shaped_placeholder(text: &str) -> bool {
    let trimmed = text.trim();
    let Some(head) = key_head(trimmed) else {
        return false;
    };
    is_exact_placeholder(&trimmed[head.len()..])
}

/// Prefixes that may stay in front of a placeholder when `keep_key_shape` is
/// on. They mirror the built-in API key shapes so a kept head never invents a
/// new recognizable credential form.
const KEY_HEADS: &[&str] = &[
    "sk-svcacct-",
    "sk-proj-",
    "sk-or-v1-",
    "sk-ant-",
    "sk-",
    "sk_live_",
    "rk_live_",
    "github_pat_",
    "glpat-",
    "hf_",
    "gsk_",
    "xai-",
    "npm_",
    "pypi-",
    "cfoat_",
    "cfut_",
    "cfat_",
    "cfk_",
    "SG.",
    "ark-",
    "xoxb-",
    "xoxa-",
    "xoxp-",
    "xoxr-",
    "xoxs-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "AIza",
    "ASIA",
    "AKIA",
];

/// A safe prefix of an API key: ASCII letters, digits, `-`, `_` and `.`, with
/// at least one character of the secret left after it. Known multi-segment
/// prefixes win; otherwise a Magpie-style `abc-`/`abc_` head of at most four
/// letters is accepted. Unknown shapes (for example bare hex) have no head and
/// keep the ordinary placeholder.
fn key_head(original: &str) -> Option<&str> {
    for head in KEY_HEADS {
        if let Some(rest) = original.strip_prefix(head) {
            if !rest.is_empty() {
                return Some(&original[..head.len()]);
            }
        }
    }
    let letters = original
        .bytes()
        .take(4)
        .take_while(u8::is_ascii_alphabetic)
        .count();
    if letters == 0 {
        return None;
    }
    match original.as_bytes().get(letters) {
        Some(&b'-') | Some(&b'_') if original.len() > letters + 1 => Some(&original[..=letters]),
        _ => None,
    }
}

enum PlaceholderParse {
    Valid { end: usize, token: String },
    Incomplete,
    NotPlaceholder { consumed: usize },
}

/// One `_` of a placeholder, optionally escaped as `\_` (Markdown rendering).
fn escaped_underscore_at(text: &str, offset: usize) -> Option<usize> {
    let rest = text.get(offset..)?;
    if rest.starts_with('_') {
        Some(1)
    } else if rest.starts_with("\\_") {
        Some(2)
    } else {
        None
    }
}

fn next_placeholder_start(text: &str, from: usize) -> Option<usize> {
    let exact = text[from..].find(TOKEN_PREFIX).map(|index| from + index);
    let escaped = text[from..].find("\\_\\_AITB").map(|index| from + index);
    match (exact, escaped) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

fn parse_placeholder(text: &str, start: usize) -> PlaceholderParse {
    let mut offset = start;
    if text[offset..].starts_with(TOKEN_PREFIX) {
        offset += TOKEN_PREFIX.len();
    } else {
        // Tolerant Markdown form: every structured underscore may be escaped.
        for expected in [
            b'_', b'_', b'A', b'I', b'T', b'B', b'_', b'P', b'R', b'I', b'V', b'_',
        ] {
            match expected {
                b'_' => match escaped_underscore_at(text, offset) {
                    Some(consumed) => offset += consumed,
                    None => {
                        return PlaceholderParse::NotPlaceholder {
                            consumed: offset - start,
                        }
                    }
                },
                other => {
                    if text.as_bytes().get(offset) != Some(&other) {
                        return PlaceholderParse::NotPlaceholder {
                            consumed: offset - start,
                        };
                    }
                    offset += 1;
                }
            }
        }
    }
    let hex_start = offset;
    while offset < text.len()
        && text.as_bytes()[offset].is_ascii_hexdigit()
        && offset - hex_start < TOKEN_HEX_LEN
    {
        offset += 1;
    }
    if offset == text.len() && offset - hex_start < TOKEN_HEX_LEN {
        return PlaceholderParse::Incomplete;
    }
    if offset - hex_start < TOKEN_HEX_LEN {
        return PlaceholderParse::NotPlaceholder {
            consumed: offset - start,
        };
    }
    let hex = text[hex_start..offset].to_ascii_lowercase();
    match escaped_underscore_at(text, offset) {
        Some(first) => offset += first,
        None if offset == text.len() => return PlaceholderParse::Incomplete,
        None => {
            return PlaceholderParse::NotPlaceholder {
                consumed: offset - start,
            }
        }
    }
    match escaped_underscore_at(text, offset) {
        Some(second) => offset += second,
        None if offset == text.len() => return PlaceholderParse::Incomplete,
        None => {
            return PlaceholderParse::NotPlaceholder {
                consumed: offset - start,
            }
        }
    }
    PlaceholderParse::Valid {
        end: offset,
        token: format!("{TOKEN_PREFIX}{hex}__"),
    }
}

/// Choose ranges in the original text once, so short secrets cannot rewrite generated tokens.
fn redact_known_values(text: &str, originals: &[(String, String)]) -> Result<String, String> {
    let protected = placeholder_ranges(text);
    let mut selected = Vec::new();
    for (token, original) in originals {
        if original.is_empty() {
            continue;
        }
        for (start, matched) in text.match_indices(original.as_str()) {
            let end = start + matched.len();
            if !known_value_stands_alone(text, start, end)
                || protected
                    .iter()
                    .any(|(left, right)| start < *right && end > *left)
                || selected
                    .iter()
                    .any(|(left, right, _)| start < *right && end > *left)
            {
                continue;
            }
            selected.push((start, end, token.as_str()));
            if selected.len() > MAX_MATCHES {
                return Err("privacy_match_limit".into());
            }
        }
    }
    selected.sort_by_key(|(start, _, _)| *start);
    Ok(apply_ranges(text, &selected))
}

/// Log copies always mask, whatever action the live policy uses, and never
/// touch request state or the production token LRU.
fn redact_log_with_policy(
    policy: &CompiledPolicy,
    key: &[u8],
    text: &str,
    credential: bool,
) -> Result<String, String> {
    let selected = policy.matches(text, credential)?;
    let mut mapping = GlobalMappings::default();
    let mut out = String::new();
    let mut offset = 0;
    for found in selected {
        out.push_str(&text[offset..found.start]);
        let token = mapping.token_for(key, &text[found.start..found.end], &found.kind, false)?;
        out.push_str(&token);
        offset = found.end;
    }
    out.push_str(&text[offset..]);
    Ok(out)
}

fn apply_ranges(text: &str, ranges: &[(usize, usize, &str)]) -> String {
    let mut result = String::new();
    let mut offset = 0;
    for (start, end, replacement) in ranges {
        result.push_str(&text[offset..*start]);
        result.push_str(replacement);
        offset = *end;
    }
    result.push_str(&text[offset..]);
    result
}

/// A short known value must not rewrite a substring of an ordinary ASCII word.
/// CJK scripts do not separate words with spaces, so a secret glued to Chinese
/// prose (e.g. `密码hunter2已保存`) still stands alone and must be redacted.
fn known_value_stands_alone(text: &str, start: usize, end: usize) -> bool {
    let word = |character: char| character.is_ascii_alphanumeric() || character == '_';
    let before = text[..start].chars().next_back();
    let first = text[start..].chars().next();
    if before.is_some_and(word) && first.is_some_and(word) {
        return false;
    }
    let last = text[..end].chars().next_back();
    let after = text[end..].chars().next();
    if last.is_some_and(word) && after.is_some_and(word) {
        return false;
    }
    true
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner_pad = [0x36u8; BLOCK];
    let mut outer_pad = [0x5cu8; BLOCK];
    for index in 0..BLOCK {
        inner_pad[index] ^= block[index];
        outer_pad[index] ^= block[index];
    }
    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner);
    let digest = outer.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn placeholder_token(key: &[u8], original: &str, salt: u8, shaped: bool) -> String {
    let mut message = Vec::with_capacity(original.len() + 12);
    // A shaped marker uses its own HMAC domain so the same original never
    // shares a token between the plain and the kept-head form.
    if shaped {
        message.extend_from_slice(b"shape\0");
    }
    if salt > 0 {
        message.extend_from_slice(format!("salt-{salt}\0").as_bytes());
    }
    message.extend_from_slice(original.as_bytes());
    let digest = hmac_sha256(key, &message);
    let mut hex = String::with_capacity(TOKEN_HEX_LEN);
    for byte in &digest[..8] {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("{TOKEN_PREFIX}{hex}__")
}

fn load_privacy_key(paths: Option<&ProxyGatewayPaths>) -> Arc<[u8; PRIVACY_KEY_BYTES]> {
    if let Some(path) = paths.map(ProxyGatewayPaths::privacy_key_path) {
        if let Some(key) = read_privacy_key(&path) {
            return Arc::new(key);
        }
        let key = random_privacy_key();
        if let Err(error) = write_privacy_key(&path, &key) {
            log::warn!("Failed to persist the gateway privacy key: {error}");
        }
        return Arc::new(key);
    }
    Arc::new(random_privacy_key())
}

fn random_privacy_key() -> [u8; PRIVACY_KEY_BYTES] {
    let mut key = [0u8; PRIVACY_KEY_BYTES];
    key[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    key
}

fn read_privacy_key(path: &Path) -> Option<[u8; PRIVACY_KEY_BYTES]> {
    let bytes = std::fs::read(path).ok()?;
    bytes.try_into().ok()
}

fn write_privacy_key(path: &Path, key: &[u8; PRIVACY_KEY_BYTES]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(key)?;
        Ok(())
    }
    #[cfg(not(unix))]
    std::fs::write(path, key)
}

#[derive(Default)]
struct KnownEntry {
    /// Full original value; used for LRU bookkeeping and kind lookups.
    original: String,
    /// Text substituted when the marker is restored: the full original, or its
    /// tail without the kept head for shaped tokens.
    restore: String,
    /// Kind of the first redaction that produced this token. Later turns reuse
    /// it so the same value keeps the same action semantics.
    kind: String,
    last_used: u64,
}

/// An emitted token may start with a kept head; the marker begins at the
/// placeholder prefix and is the only part the restore parser sees.
fn marker_of(token: &str) -> &str {
    token
        .find(TOKEN_PREFIX)
        .map_or(token, |start| &token[start..])
}

/// Log copies drop the kept head again so JSONL only ever contains the plain
/// placeholder. Only a recognized `KEY_HEADS` entry directly in front of a
/// marker is removed; ordinary text keeps its prefixes.
fn strip_kept_heads(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut offset = 0;
    while let Some(start) = text[offset..]
        .find(TOKEN_PREFIX)
        .map(|index| offset + index)
    {
        out.push_str(&text[offset..start]);
        let mut head_len = 0;
        for head in KEY_HEADS {
            if start >= offset + head.len() && text[..start].ends_with(head) {
                head_len = head_len.max(head.len());
            }
        }
        if head_len > 0 {
            out.truncate(out.len() - head_len);
        }
        out.push_str(TOKEN_PREFIX);
        offset = start + TOKEN_PREFIX.len();
    }
    out.push_str(&text[offset..]);
    out
}

/// One process-wide, bounded LRU. Deterministic placeholders make the mapping
/// global: the same original always produces the same token, so unrelated
/// requests no longer need their own session-scoped table.
#[derive(Default)]
struct GlobalMappings {
    by_token: HashMap<String, KnownEntry>,
    by_original: HashMap<String, String>,
    order: VecDeque<(String, u64)>,
    heads: HashMap<[u8; 4], Vec<String>>,
    short_originals: Vec<String>,
    bytes: usize,
    clock: u64,
}

impl GlobalMappings {
    fn next_clock(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn touch(&mut self, token: &str) {
        let clock = self.next_clock();
        if let Some(entry) = self.by_token.get_mut(token) {
            entry.last_used = clock;
            self.order.push_back((token.to_string(), clock));
        }
    }

    fn restore_for(&mut self, marker: &str) -> Option<String> {
        let restore = self.by_token.get(marker)?.restore.clone();
        self.touch(marker);
        Some(restore)
    }

    /// `shaped` asks for a kept-head token; an existing mapping for the same
    /// original wins so a token never changes its shape during the process.
    fn token_for(
        &mut self,
        key: &[u8],
        original: &str,
        kind: &str,
        shaped: bool,
    ) -> Result<String, String> {
        if let Some(token) = self.by_original.get(original) {
            let token = token.clone();
            self.touch(marker_of(&token));
            return Ok(token);
        }
        if original.len() > MAX_MAPPING_BYTES {
            return Err("privacy_mapping_limit: start a new conversation".into());
        }
        let head = if shaped { key_head(original) } else { None };
        let mut marker = None;
        for salt in 0..=MAX_PLACEHOLDER_SALT {
            let candidate = placeholder_token(key, original, salt, head.is_some());
            match self.by_token.get(&candidate) {
                Some(entry) if entry.original == original => {
                    marker = Some(candidate);
                    break;
                }
                None => {
                    marker = Some(candidate);
                    break;
                }
                _ => continue,
            }
        }
        let marker =
            marker.ok_or("privacy_placeholder_collision: start a new conversation".to_string())?;
        while self.by_token.len() >= MAX_MAPPINGS
            || self.bytes.saturating_add(original.len()) > MAX_MAPPING_BYTES
        {
            if !self.evict_one() {
                return Err("privacy_mapping_limit: start a new conversation".into());
            }
        }
        let clock = self.next_clock();
        self.bytes += original.len();
        let emitted = match head {
            Some(head) => format!("{head}{marker}"),
            None => marker.clone(),
        };
        let restore = match head {
            Some(head) => original[head.len()..].to_string(),
            None => original.to_string(),
        };
        self.by_original
            .insert(original.to_string(), emitted.clone());
        self.by_token.insert(
            marker.clone(),
            KnownEntry {
                original: original.to_string(),
                restore,
                kind: kind.to_string(),
                last_used: clock,
            },
        );
        self.order.push_back((marker, clock));
        if original.len() >= 4 {
            let mut head = [0u8; 4];
            head.copy_from_slice(&original.as_bytes()[..4]);
            self.heads
                .entry(head)
                .or_default()
                .push(original.to_string());
        } else {
            self.short_originals.push(original.to_string());
        }
        Ok(emitted)
    }

    fn evict_one(&mut self) -> bool {
        while let Some((token, clock)) = self.order.pop_front() {
            let stale = self
                .by_token
                .get(&token)
                .is_some_and(|entry| entry.last_used != clock);
            if stale {
                continue;
            }
            let Some(entry) = self.by_token.remove(&token) else {
                continue;
            };
            self.by_original.remove(&entry.original);
            self.bytes = self.bytes.saturating_sub(entry.original.len());
            if entry.original.len() >= 4 {
                let mut head = [0u8; 4];
                head.copy_from_slice(&entry.original.as_bytes()[..4]);
                if let Some(values) = self.heads.get_mut(&head) {
                    if let Some(index) = values.iter().position(|value| value == &entry.original) {
                        values.swap_remove(index);
                    }
                    if values.is_empty() {
                        self.heads.remove(&head);
                    }
                }
            } else if let Some(index) = self
                .short_originals
                .iter()
                .position(|value| value == &entry.original)
            {
                self.short_originals.remove(index);
            }
            return true;
        }
        false
    }

    /// (emitted token, full original), longest original first. Shaped tokens
    /// keep their head so known-value replacement produces the same bytes the
    /// request path emitted.
    fn snapshot_pairs(&self) -> Vec<(String, String)> {
        let mut pairs = self
            .by_original
            .iter()
            .map(|(original, token)| (token.clone(), original.clone()))
            .collect::<Vec<_>>();
        pairs.sort_by(|left, right| right.1.len().cmp(&left.1.len()));
        pairs
    }

    fn kind_for(&self, original: &str) -> Option<&str> {
        let token = self.by_original.get(original)?;
        self.by_token
            .get(marker_of(token))
            .map(|entry| entry.kind.as_str())
    }

    /// Known values in `text`, longest first, never overlapping `blocked`.
    /// Returns `(start, end, original, kind)`.
    fn known_spans(
        &self,
        text: &str,
        blocked: &[(usize, usize)],
    ) -> Vec<(usize, usize, String, String)> {
        let mut found: Vec<(usize, usize, String, String)> = Vec::new();
        let bytes = text.as_bytes();
        if bytes.len() >= 4 {
            for start in 0..=bytes.len() - 4 {
                let head = [
                    bytes[start],
                    bytes[start + 1],
                    bytes[start + 2],
                    bytes[start + 3],
                ];
                let Some(candidates) = self.heads.get(&head) else {
                    continue;
                };
                let mut candidates = candidates.iter().collect::<Vec<_>>();
                candidates.sort_by(|left, right| right.len().cmp(&left.len()));
                for original in candidates {
                    let end = start + original.len();
                    if end > text.len()
                        || !text.is_char_boundary(start)
                        || !text.is_char_boundary(end)
                        || &text.as_bytes()[start..end] != original.as_bytes()
                    {
                        continue;
                    }
                    if !known_value_stands_alone(text, start, end)
                        || overlaps(&found, start, end)
                        || blocked
                            .iter()
                            .any(|(left, right)| start < *right && end > *left)
                    {
                        continue;
                    }
                    found.push((
                        start,
                        end,
                        original.clone(),
                        self.kind_for(original).unwrap_or("CUSTOM").to_string(),
                    ));
                    break;
                }
            }
        }
        for original in &self.short_originals {
            for (start, matched) in text.match_indices(original.as_str()) {
                let end = start + matched.len();
                if text.is_char_boundary(start)
                    && text.is_char_boundary(end)
                    && known_value_stands_alone(text, start, end)
                    && !overlaps(&found, start, end)
                    && !blocked
                        .iter()
                        .any(|(left, right)| start < *right && end > *left)
                {
                    found.push((
                        start,
                        end,
                        original.clone(),
                        self.kind_for(original).unwrap_or("CUSTOM").to_string(),
                    ));
                }
            }
        }
        found.sort_by_key(|(start, _, _, _)| *start);
        found
    }
}

fn overlaps(found: &[(usize, usize, String, String)], start: usize, end: usize) -> bool {
    found
        .iter()
        .any(|(left, right, _, _)| start < *right && end > *left)
}

struct ResponseEntry {
    touched: Instant,
    session: Option<String>,
}

#[derive(Default)]
struct ResponseStore {
    responses: HashMap<String, ResponseEntry>,
}

impl ResponseStore {
    fn prune(&mut self) {
        self.responses
            .retain(|_, entry| entry.touched.elapsed() < RESPONSE_TTL);
    }

    fn remember(&mut self, key: String, session: Option<String>) {
        self.prune();
        if self.responses.len() >= MAX_RESPONSE_IDS && !self.responses.contains_key(&key) {
            if let Some(oldest) = self
                .responses
                .iter()
                .min_by_key(|(_, entry)| entry.touched)
                .map(|(key, _)| key.clone())
            {
                self.responses.remove(&oldest);
            }
        }
        self.responses.insert(
            key,
            ResponseEntry {
                touched: Instant::now(),
                session,
            },
        );
    }

    fn authorize(
        &mut self,
        key: &str,
        session: Option<&str>,
        provider: &str,
    ) -> Result<(), String> {
        self.prune();
        let entry = self.responses.get_mut(key).ok_or_else(|| {
            format!(
                "privacy_history_missing: previous response mapping expired or belongs to another provider ({provider}); start a new conversation"
            )
        })?;
        if entry.session.as_deref() != session {
            return Err("privacy_history_scope_mismatch".into());
        }
        entry.touched = Instant::now();
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct PrivacyRuntime {
    policy: Arc<RwLock<Result<Arc<CompiledPolicy>, String>>>,
    mappings: Arc<Mutex<GlobalMappings>>,
    responses: Arc<Mutex<ResponseStore>>,
    key: Arc<[u8; PRIVACY_KEY_BYTES]>,
    epoch: Arc<AtomicU64>,
    /// `None` for previews and unit tests. In request mode an enabled model
    /// without a detector fails closed with `unavailable`; previews and log
    /// copies never reach this field.
    model: Option<Arc<dyn ModelDetector>>,
    /// Live plugin detector manager. `None` without both a database and gateway
    /// paths (tests and previews); request mode then fails closed with
    /// `unavailable` when a plugin model is enabled.
    plugin_models: Option<Arc<plugin_models::PluginModelManager>>,
}

impl PrivacyRuntime {
    /// Standalone runtime (unit tests, previews). It creates its own model
    /// store; the gateway runtime shares the management store through
    /// [`Self::new_with_model_store`].
    pub(crate) fn new(db: Option<&SqliteDbState>, paths: Option<&ProxyGatewayPaths>) -> Self {
        Self::new_with_model_store(db, paths, None)
    }

    /// Build a runtime that reuses the gateway's single lazy model store, so a
    /// downloaded model is immediately visible to live requests and no second
    /// worker is created.
    pub(crate) fn new_with_model_store(
        db: Option<&SqliteDbState>,
        paths: Option<&ProxyGatewayPaths>,
        model_store: Option<Arc<models::PrivacyModelStore>>,
    ) -> Self {
        let policy = db
            .map(load_settings)
            .unwrap_or_else(|| Ok(PrivacySettings::default()))
            .and_then(|settings| {
                if settings.enabled {
                    CompiledPolicy::compile(&settings)
                } else {
                    Ok(CompiledPolicy::disabled())
                }
            });
        let model = model_store
            .map(|store| store as Arc<dyn ModelDetector>)
            .or_else(|| {
                paths.map(|paths| {
                    Arc::new(models::PrivacyModelStore::new(paths.privacy_models_dir()))
                        as Arc<dyn ModelDetector>
                })
            });
        // Plugin declarations live under app data, not under the gateway
        // subdirectory that `privacy_models_dir` belongs to.
        let plugin_models = match (db, paths) {
            (Some(db), Some(paths)) => Some(Arc::new(
                plugin_models::PluginModelManager::new(
                    db.clone(),
                    PluginPaths::new(paths.app_data_dir()),
                )
                .with_cache_root(paths.privacy_models_dir().join("plugins")),
            )),
            _ => None,
        };
        Self {
            policy: Arc::new(RwLock::new(policy)),
            mappings: Arc::new(Mutex::new(GlobalMappings::default())),
            responses: Arc::new(Mutex::new(ResponseStore::default())),
            key: load_privacy_key(paths),
            epoch: Arc::new(AtomicU64::new(0)),
            model,
            plugin_models,
        }
    }

    /// Shared manager for catalog queries; `None` when plugin detection is not
    /// wired for this runtime (tests, previews, plugin-less contexts).
    pub(crate) fn plugin_models(&self) -> Option<Arc<plugin_models::PluginModelManager>> {
        self.plugin_models.clone()
    }

    pub(crate) fn publish(&self, policy: Arc<CompiledPolicy>) {
        let mut current = self
            .policy
            .write()
            .unwrap_or_else(|error| error.into_inner());
        // Old requests keep restoring through the deterministic LRU; a mode
        // change only starts a new epoch so old response IDs cannot authorize
        // against the new runtime.
        if current.as_ref().map(|policy| policy.enabled).ok() != Some(policy.enabled) {
            self.epoch.fetch_add(1, Ordering::Relaxed);
        }
        *current = Ok(policy);
    }

    pub(crate) fn enabled(&self) -> bool {
        self.policy
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|policy| policy.enabled)
            .unwrap_or(true)
    }

    /// Rule-based redaction without request state, for log lines that must
    /// never fall back to raw request text. Known values come from a read-only
    /// snapshot; tokens generated here stay in a throwaway map and never
    /// pollute the production LRU used by live requests. This path allocates
    /// no request state, mappings or response store.
    pub(crate) fn redact_log_text(&self, text: &str) -> String {
        let Ok(policy) = self
            .policy
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        else {
            return "[privacy: text omitted]".into();
        };
        let originals = self
            .mappings
            .lock()
            .map(|mapping| mapping.snapshot_pairs())
            .unwrap_or_default();
        let Ok(text) = redact_known_values(text, &originals) else {
            return "[privacy: text omitted]".into();
        };
        redact_log_with_policy(&policy, &self.key[..], &text, false)
            .map(|text| strip_kept_heads(&text))
            .unwrap_or_else(|_| "[privacy: text omitted]".into())
    }

    pub(crate) fn begin(
        &self,
        cli: &str,
        headers: &[(String, String)],
        body: &[u8],
        connection: Option<&str>,
    ) -> Result<Option<PrivacyRequest>, String> {
        let (policy, epoch) = {
            let current = self
                .policy
                .read()
                .unwrap_or_else(|error| error.into_inner());
            (current.clone()?, self.epoch.load(Ordering::Relaxed))
        };
        if !policy.enabled {
            return Ok(None);
        }
        let mut value: Value = serde_json::from_slice(body)
            .map_err(|_| "privacy_request_invalid: expected a JSON request")?;
        if !value.is_object() {
            return Err("privacy_request_invalid: expected a JSON object".into());
        }
        let header = |names: &[&str]| {
            headers
                .iter()
                .find(|(name, value)| {
                    !value.trim().is_empty()
                        && names.iter().any(|key| name.eq_ignore_ascii_case(key))
                })
                .map(|(_, value)| value.as_str())
        };
        let namespace = format!(
            "{epoch}:{cli}:{:x}",
            Sha256::digest(header(&["authorization", "x-api-key"]).unwrap_or_default())
        );
        let turn_metadata = header(&["x-codex-turn-metadata"])
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        let session = header(&[
            "session_id",
            "x-ai-toolbox-session-id",
            "x-session-id",
            "x-conversation-id",
            "chatgpt-conversation-id",
        ])
        .or_else(|| {
            value
                .pointer("/metadata/session_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            value
                .pointer("/metadata/conversation_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            turn_metadata
                .as_ref()
                .and_then(|value| value.get("session_id"))
                .and_then(Value::as_str)
        })
        .or(connection)
        .filter(|id| !id.is_empty())
        .map(|id| format!("{namespace}:{:x}", Sha256::digest(id)));
        let previous = value
            .get("previous_response_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let cli_key = cli_key_from_route_key(cli);
        let request = PrivacyRequest {
            policy,
            mappings: self.mappings.clone(),
            responses: self.responses.clone(),
            key: self.key.clone(),
            namespace,
            session,
            previous,
            cli_key,
            state: Arc::new(Mutex::new(RequestState::default())),
            model: self.model.clone(),
            plugin_models: self.plugin_models.clone(),
            model_cache: Arc::new(Mutex::new(ModelRequestCache::new(
                models::current_scan_budget(),
            ))),
        };
        // A blocked kind rejects the whole request before any provider work.
        // The message names only the kind and rule, never the matched value.
        if let Some((kind, rule_id)) = request.first_blocked_value(&mut value)? {
            return Err(blocked_message(&kind, &rule_id));
        }
        Ok(Some(request))
    }
}

/// Pre-scan for `route_to`: reports whether a real request pass would mask a
/// value without producing placeholders, writing mappings or recording request
/// detail. It deliberately records no hits: the documented `route_to` contract
/// keeps `PrivacyDetail.hits` empty. Model spans come from the prefetched
/// request cache, so the later real redaction does not scan the same text twice.
struct RouteScan<'a> {
    request: &'a PrivacyRequest,
    masked: bool,
    blocked: bool,
}

impl RouteScan<'_> {
    fn record(&mut self, found: &SelectedMatch) {
        match self.request.policy.action_for(&found.kind) {
            PrivacyAction::Mask => self.masked = true,
            PrivacyAction::Block => self.blocked = true,
            PrivacyAction::Warn => {}
        }
    }
}

impl payload::TextOps for RouteScan<'_> {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String> {
        if self.blocked {
            return Ok(text.to_string());
        }
        let model_spans =
            self.request
                .model_spans_for_text(text, credential, RedactMode::Request)?;
        let mapping = self
            .request
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let selected = self
            .request
            .select_matches(text, credential, &mapping, &model_spans)?;
        drop(mapping);
        for found in &selected {
            self.record(found);
            if self.blocked {
                break;
            }
        }
        Ok(text.to_string())
    }

    fn remap_known(&mut self, text: &str) -> Result<String, String> {
        if self.blocked {
            return Ok(text.to_string());
        }
        let remapped = self.request.remap_known_values(text)?;
        if remapped != text {
            self.masked = true;
        }
        Ok(remapped)
    }

    fn restore(&mut self, text: &str) -> Result<String, String> {
        Ok(text.to_string())
    }
}

/// Collects the same business texts a real request pass would transform. Every
/// transform returns its input unchanged, so the prefetch pass never mutates
/// the body.
#[derive(Default)]
struct BusinessTextCollector {
    texts: Vec<String>,
}

impl payload::TextOps for BusinessTextCollector {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String> {
        // Credential fields and one-character values never reach the model in
        // the real pass either.
        if !credential && text.chars().count() >= 2 {
            self.texts.push(text.to_string());
        }
        Ok(text.to_string())
    }

    fn remap_known(&mut self, text: &str) -> Result<String, String> {
        Ok(text.to_string())
    }

    fn restore(&mut self, text: &str) -> Result<String, String> {
        Ok(text.to_string())
    }
}

struct BlockScan<'a> {
    request: &'a PrivacyRequest,
    blocked: Option<(String, String)>,
}

impl payload::TextOps for BlockScan<'_> {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String> {
        if self.blocked.is_none() {
            self.blocked = self.request.first_blocked_text(text, credential)?;
        }
        Ok(text.to_string())
    }

    fn remap_known(&mut self, text: &str) -> Result<String, String> {
        Ok(text.to_string())
    }

    fn restore(&mut self, text: &str) -> Result<String, String> {
        Ok(text.to_string())
    }
}

/// Usage observation state kept separate from the mapping/detail state. The
/// writer and the WebSocket relay feed the same tracker.
#[derive(Default)]
struct PrivacyUsageTracker {
    usage: TokenUsage,
    provider_type: Option<String>,
    /// Set once an Anthropic `message_delta` snapshot replaced the accumulated
    /// input count, so a repeat of that input may still bring final cache
    /// counters (see `TokenUsage::apply_snapshot`).
    input_from_delta: bool,
    /// Set once an Anthropic `message_start` reported a positive input count.
    /// Until then the start is a placeholder, so any positive delta may fill it.
    start_input_authoritative: bool,
    /// Set when the observed bytes came from our own conversion layer; its
    /// `message_start` usage is a client-facing request estimate, not measured
    /// upstream usage, so it must not enter recorded totals.
    gateway_generated: bool,
}

impl PrivacyUsageTracker {
    fn observe(&mut self, bytes: &[u8], cli_key: GatewayCliKey) {
        if let Some(placeholder) = anthropic_start_input_placeholder_bytes(bytes) {
            self.start_input_authoritative = !placeholder;
        }
        // Converted streams start with a client-facing request estimate; the
        // origin-aware parser drops that frame's usage (keeping the id) for
        // both a single JSON payload and a multi-event SSE remainder.
        let usage = from_response_body_with_provider_type_and_origin(
            cli_key,
            self.provider_type.as_deref(),
            self.gateway_generated,
            bytes,
        );
        // The redactor sees one SSE `data` payload at a time, so the collector
        // never gets to fold an Anthropic cumulative `message_delta` into its
        // `message_start` estimate; apply the same rule here instead of
        // max-merging the two snapshots.
        if !self.gateway_generated && is_anthropic_cumulative_usage_snapshot_bytes(bytes) {
            let input_from_delta = self.input_from_delta;
            let start_input_placeholder = !self.start_input_authoritative;
            self.input_from_delta |=
                self.usage
                    .apply_snapshot(usage, input_from_delta, start_input_placeholder);
        } else if matches!(
            cli_key,
            GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop
        ) {
            self.usage.merge_max(usage);
        } else {
            // Non-Anthropic streams may change the fresh/cached split between
            // frames, so field-wise max-merging would double-count the cache.
            self.usage.merge_non_anthropic_snapshot(usage);
        }
    }

    fn set_provider(&mut self, provider_type: Option<String>) {
        self.provider_type = provider_type;
    }

    fn set_gateway_generated(&mut self, gateway_generated: bool) {
        self.gateway_generated = gateway_generated;
    }

    fn reset(&mut self) {
        self.usage = TokenUsage::default();
        self.input_from_delta = false;
        self.start_input_authoritative = false;
    }

    fn usage(&self) -> TokenUsage {
        self.usage.clone()
    }
}

#[derive(Default)]
struct RequestState {
    provider: String,
    previous_authorized: bool,
    matched_tokens: HashSet<String>,
    warned_originals: HashSet<String>,
    hit_values: HashSet<String>,
    /// Index-aligned with `detail.hits`; never serialized with the detail.
    hit_originals: Vec<String>,
    detail: PrivacyDetail,
    usage: PrivacyUsageTracker,
}

#[derive(Clone)]
pub(crate) struct PrivacyRequest {
    policy: Arc<CompiledPolicy>,
    mappings: Arc<Mutex<GlobalMappings>>,
    responses: Arc<Mutex<ResponseStore>>,
    key: Arc<[u8; PRIVACY_KEY_BYTES]>,
    namespace: String,
    session: Option<String>,
    previous: Option<String>,
    cli_key: GatewayCliKey,
    state: Arc<Mutex<RequestState>>,
    model: Option<Arc<dyn ModelDetector>>,
    plugin_models: Option<Arc<plugin_models::PluginModelManager>>,
    model_cache: Arc<Mutex<ModelRequestCache>>,
}

impl PrivacyRequest {
    pub(crate) fn prepare(&self, body: &[u8], provider: &str) -> Result<Vec<u8>, String> {
        {
            let mut state = self.state.lock().map_err(|_| "privacy_state_unavailable")?;
            if self.previous.is_some() && !state.provider.is_empty() && state.provider != provider {
                return Err("privacy_history_provider_changed: start a new conversation".into());
            }
            if let Some(previous) = &self.previous {
                if !state.previous_authorized {
                    self.responses
                        .lock()
                        .map_err(|_| "privacy_state_unavailable")?
                        .authorize(
                            &format!("{}:{provider}:{previous}", self.namespace),
                            self.session.as_deref(),
                            provider,
                        )?;
                    state.previous_authorized = true;
                }
            }
            state.provider = provider.to_string();
        }
        self.transform_body(body, false)
    }

    pub(crate) fn restore(&self, body: &[u8]) -> Result<Vec<u8>, String> {
        self.transform_body(body, true)
    }

    fn transform_body(&self, body: &[u8], restoring: bool) -> Result<Vec<u8>, String> {
        if body.is_empty() {
            return Ok(body.to_vec());
        }
        let mut value: Value =
            serde_json::from_slice(body).map_err(|_| "privacy_payload_invalid: expected JSON")?;
        let changed = self.transform_value(&mut value, restoring)?;
        if changed {
            serde_json::to_vec(&value).map_err(|_| "privacy_payload_invalid".into())
        } else {
            Ok(body.to_vec())
        }
    }

    pub(crate) fn transform_value(
        &self,
        value: &mut Value,
        restoring: bool,
    ) -> Result<bool, String> {
        if !restoring {
            // One batch pass first, so `select_matches` later reads model spans
            // from the request cache instead of scanning text by text.
            self.prefetch_model_spans(value)?;
        }
        let mut ops = RequestOps { request: self };
        payload::transform(value, &mut ops, restoring)
    }

    /// Build every detector that must run for this request: the selected model
    /// when enabled, plus each enabled rule pack with at least one category on.
    /// Disabled categories never launch a pack.
    fn scan_sources(&self) -> Result<Vec<ScanSource>, String> {
        let mut sources = Vec::new();
        if let Some(model) = self.policy.model.as_ref() {
            let dispatcher =
                PrivacyModelDispatcher::new(model, self.model.clone(), self.plugin_models.clone())
                    .map_err(|error| self.record_model_failure(model_error_code(&error)))?;
            sources.push(ScanSource::Model(dispatcher));
        }
        if let Some(manager) = self.plugin_models.as_ref() {
            for pack in manager.rule_packs() {
                let mut labels = HashMap::new();
                for category in &pack.categories {
                    if self
                        .policy
                        .rule_category_enabled(&category.id, category.default_on)
                    {
                        labels.insert(category.label.clone(), category.id.clone());
                    }
                }
                if labels.is_empty() {
                    continue;
                }
                sources.push(ScanSource::RulePack {
                    manager: manager.clone(),
                    detector_id: pack.detector_id,
                    labels,
                });
            }
        }
        Ok(sources)
    }

    /// Strict detector scan for live requests. Preview and log copies are
    /// deliberately rule-only: they return empty without touching any
    /// detector or starting a plugin process.
    ///
    /// A missing detector or manager and broken runtime outcomes fail closed
    /// with `privacy_model_failed: <code>`. A timeout or truncated result is
    /// busy/partial: its spans stay usable and the request continues.
    fn model_spans_for_text(
        &self,
        text: &str,
        credential: bool,
        mode: RedactMode,
    ) -> Result<Vec<RequestSpan>, String> {
        if mode != RedactMode::Request {
            return Ok(Vec::new());
        }
        if credential || text.chars().count() < 2 {
            return Ok(Vec::new());
        }
        let key = text_digest(text);
        // Prefetch already filled the request cache for this body; a lookup is
        // O(1) and avoids another cross-thread/IPC round trip.
        if let Some(spans) = self
            .model_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .spans(&key)
        {
            return Ok(spans);
        }
        let sources = self.scan_sources()?;
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        {
            let cache = self
                .model_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if cache.disabled {
                return match cache.broken.clone() {
                    Some(code) => Err(format!("privacy_model_failed: {code}")),
                    None => Ok(Vec::new()),
                };
            }
        }
        let mut combined: Vec<RequestSpan> = Vec::new();
        for source in &sources {
            let remaining = {
                let mut cache = self
                    .model_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if cache.disabled || cache.broken.is_some() {
                    break;
                }
                cache.remaining()
            };
            let Some(remaining) = remaining else {
                models::note_scan_timeout();
                break;
            };
            let result = run_blocking(|| source.scan(text, remaining));
            let (spans, stop) = apply_scan_outcome(&self.model_cache, source, result);
            combined.extend(spans);
            if stop {
                break;
            }
        }
        self.model_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, combined.clone());
        self.finish_model_scan(combined)
    }

    /// One read-only body pass that batch-scans every business text before the
    /// real redaction starts. Rules still win overlaps; this only removes the
    /// serial scan-per-text round trips. Every active detector receives the
    /// same texts, and their tagged spans are merged into one cache entry.
    fn prefetch_model_spans(&self, value: &mut Value) -> Result<(), String> {
        if self.policy.model.is_none() && self.plugin_models.is_none() {
            return Ok(());
        }
        let mut collector = BusinessTextCollector::default();
        // The collector returns every text unchanged, so `value` is untouched.
        payload::transform(value, &mut collector, false)?;
        let mut selected: Vec<&str> = Vec::new();
        {
            let cache = self
                .model_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut seen = HashSet::new();
            for text in &collector.texts {
                if selected.len() >= MAX_MODEL_CACHE_TEXTS {
                    break;
                }
                let key = text_digest(text);
                if !seen.insert(key) || cache.spans(&key).is_some() {
                    continue;
                }
                selected.push(text.as_str());
            }
        }
        if selected.is_empty() {
            return Ok(());
        }
        let sources = self.scan_sources()?;
        if sources.is_empty() {
            return Ok(());
        }
        // A pass that already failed must not scan again: broken errors keep
        // failing closed, and a timed-out pass keeps its partial results.
        // Truncation leaves the cache enabled so other texts can still scan.
        {
            let cache = self
                .model_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(code) = cache.broken.clone() {
                drop(cache);
                return Err(self.record_model_failure(&code));
            }
            if cache.disabled {
                return Ok(());
            }
            if let Some(code) = cache.busy.clone() {
                if is_busy_model_failure(&code) && cache.disabled {
                    return Ok(());
                }
            }
        }
        for source in &sources {
            let remaining = {
                let mut cache = self
                    .model_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if cache.disabled || cache.broken.is_some() {
                    break;
                }
                cache.remaining()
            };
            let Some(remaining) = remaining else {
                models::note_scan_timeout();
                return Ok(());
            };
            match run_blocking(|| source.scan_batch(&selected, remaining)) {
                Ok(scans) => {
                    let mut timed_out = false;
                    let mut truncated = false;
                    let mut succeeded = false;
                    {
                        let mut cache = self
                            .model_cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Some(name) = source.used_name() {
                            cache.used = Some(name.to_string());
                        }
                        for (text, scan) in selected.iter().zip(scans) {
                            if scan.timed_out {
                                timed_out = true;
                            } else if scan.truncated {
                                truncated = true;
                            } else {
                                succeeded = true;
                            }
                            let tagged = source.tag_spans(scan.spans);
                            cache.append(text_digest(text), tagged);
                        }
                        if timed_out {
                            cache.record_busy("timeout");
                        } else if truncated {
                            cache.record_busy("truncated");
                        }
                    }
                    if timed_out {
                        models::note_scan_timeout();
                    } else if succeeded {
                        models::note_scan_success();
                    }
                    if timed_out {
                        break;
                    }
                }
                Err(error) => {
                    let code = model_error_code(&error);
                    if is_busy_model_failure(code) {
                        if code == "timeout" {
                            models::note_scan_timeout();
                        }
                        let mut cache = self
                            .model_cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        cache.record_busy(code);
                        drop(cache);
                        if code == "timeout" {
                            break;
                        }
                    } else {
                        return Err(self.record_model_failure(code));
                    }
                }
            }
        }
        Ok(())
    }

    /// Record `code` once and return the only error text the request path may
    /// expose: no request text, model output or plugin stderr ever appears.
    fn record_model_failure(&self, code: &str) -> String {
        let mut cache = self
            .model_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.record_broken(code);
        // The first broken outcome wins, so the error and the request detail
        // always name the same stable code.
        let code = cache.broken.clone().unwrap_or_else(|| code.to_string());
        drop(cache);
        if let Ok(mut state) = self.state.lock() {
            if state.detail.model_failed.is_none() {
                state.detail.model_failed = Some(code.clone());
            }
        }
        format!("privacy_model_failed: {code}")
    }

    /// A truncated scan still yields spans, so the cache is checked after
    /// every call instead of relying on an empty span vector. Only broken
    /// outcomes turn into a request error; timeouts and truncation are
    /// reported through `detail.model_failed` while masking continues.
    fn finish_model_scan(
        &self,
        spans: Vec<RequestSpan>,
    ) -> Result<Vec<RequestSpan>, String> {
        let broken = self
            .model_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .broken
            .clone();
        match broken {
            Some(code) => Err(format!("privacy_model_failed: {code}")),
            None => Ok(spans),
        }
    }

    fn model_summary(&self) -> (Option<String>, Option<String>) {
        self.model_cache
            .lock()
            .map(|cache| cache.summary())
            .unwrap_or((None, None))
    }

    /// Rule matches plus known values from earlier turns, first-hit order.
    /// Model spans only fill ranges that rules, existing placeholders and the
    /// allowlist left uncovered, so a rule hit always wins an overlap.
    fn select_matches(
        &self,
        text: &str,
        credential: bool,
        mapping: &GlobalMappings,
        model_spans: &[RequestSpan],
    ) -> Result<Vec<SelectedMatch>, String> {
        let mut selected = self.policy.matches(text, credential)?;
        let mut occupied = placeholder_ranges(text);
        occupied.extend(selected.iter().map(|found| (found.start, found.end)));
        occupied.extend(self.policy.allowlist_ranges(text));
        let mut spans = model_spans.to_vec();
        spans.sort_by_key(|span| (span.start, span.end));
        for span in spans {
            if span.start >= span.end
                || span.end > text.len()
                || !text.is_char_boundary(span.start)
                || !text.is_char_boundary(span.end)
                || text[span.start..span.end].trim().is_empty()
            {
                continue;
            }
            if occupied
                .iter()
                .any(|(left, right)| span.start < *right && span.end > *left)
            {
                continue;
            }
            if selected.len() >= MAX_MATCHES {
                break;
            }
            selected.push(SelectedMatch {
                start: span.start,
                end: span.end,
                rule_id: span.rule_id.clone(),
                kind: span.kind.clone(),
                by: "model",
            });
            occupied.push((span.start, span.end));
        }
        if !credential {
            for (start, end, original, kind) in mapping.known_spans(text, &occupied) {
                // A value the user explicitly allowlisted must not come back
                // through the known-values LRU.
                if self.policy.allowlisted(&original) {
                    continue;
                }
                if selected.len() >= MAX_MATCHES {
                    return Err("privacy_match_limit".into());
                }
                selected.push(SelectedMatch {
                    start,
                    end,
                    rule_id: "known_values".to_string(),
                    kind,
                    by: "known",
                });
            }
        }
        selected.sort_by_key(|found| found.start);
        Ok(selected)
    }

    /// Whether the normal request pass would mask at least one value.
    ///
    /// Reuses `payload::transform` and `select_matches`, so rules, words,
    /// allowlist, known values, credential fields and model spans all behave
    /// exactly like `prepare`. Invalid bodies report `false` (the real path
    /// still reports its own errors), and a block hit also reports `false` so
    /// `route_to` can never bypass a blocked value.
    pub(crate) fn route_to_would_mask(&self, body: &[u8]) -> Result<bool, String> {
        // A broken model is folded into "would not mask" here; the later
        // `prepare` runs the same scan and fails the request closed. The
        // pre-scan never records hits, so `PrivacyDetail.hits` stays empty.
        Ok(self.scan_route_to_would_mask(body).unwrap_or(false))
    }

    fn scan_route_to_would_mask(&self, body: &[u8]) -> Result<bool, String> {
        let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
            return Ok(false);
        };
        if !value.is_object() {
            return Ok(false);
        }
        self.prefetch_model_spans(&mut value)?;
        let mut scan = RouteScan {
            request: self,
            masked: false,
            blocked: false,
        };
        if payload::transform(&mut value, &mut scan, false).is_err() {
            return Ok(false);
        }
        Ok(scan.masked && !scan.blocked)
    }

    fn first_blocked_value(&self, value: &mut Value) -> Result<Option<(String, String)>, String> {
        if !self.policy.has_block_actions() {
            return Ok(None);
        }
        // Block scans are a live request pass: prefetch so the pre-scan and the
        // later `prepare` share one model batch.
        self.prefetch_model_spans(value)?;
        let mut scan = BlockScan {
            request: self,
            blocked: None,
        };
        payload::transform(value, &mut scan, false)?;
        Ok(scan.blocked)
    }

    fn first_blocked_text(
        &self,
        text: &str,
        credential: bool,
    ) -> Result<Option<(String, String)>, String> {
        // Scan before locking any shared mapping; the detector may block for
        // the rest of the request budget.
        let model_spans = self.model_spans_for_text(text, credential, RedactMode::Request)?;
        let mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        for found in self.select_matches(text, credential, &mapping, &model_spans)? {
            if self.policy.action_for(&found.kind) == PrivacyAction::Block {
                return Ok(Some((found.kind, found.rule_id)));
            }
        }
        Ok(None)
    }

    pub(crate) fn redact_text(&self, text: &str, credential: bool) -> Result<String, String> {
        self.redact_text_inner(text, credential, RedactMode::Request)
    }

    fn preview_redact_text(&self, text: &str, credential: bool) -> Result<String, String> {
        self.redact_text_inner(text, credential, RedactMode::Preview)
    }

    fn redact_text_inner(
        &self,
        text: &str,
        credential: bool,
        mode: RedactMode,
    ) -> Result<String, String> {
        // Scan before locking `state`/`mappings`: the detector may block for the
        // rest of the request budget, and no shared lock may be held meanwhile.
        let model_spans = match self.model_spans_for_text(text, credential, mode) {
            Ok(spans) => spans,
            Err(error) => {
                // Strict failures happen before the state lock, so record the
                // stable code here; prepare-stage failures then still explain
                // in the request detail why the request was blocked.
                if let Some(code) = error.strip_prefix("privacy_model_failed: ") {
                    if let Ok(mut state) = self.state.lock() {
                        state.detail.model_failed = Some(code.to_string());
                    }
                }
                return Err(error);
            }
        };
        let mut state = self.state.lock().map_err(|_| "privacy_state_unavailable")?;
        let (used, failed) = self.model_summary();
        if used.is_some() {
            state.detail.model_used = used;
        }
        if failed.is_some() {
            state.detail.model_failed = failed;
        }
        let mut mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let selected = self.select_matches(text, credential, &mapping, &model_spans)?;
        if mode == RedactMode::Request {
            if let Some(found) = selected
                .iter()
                .find(|found| self.policy.action_for(&found.kind) == PrivacyAction::Block)
            {
                return Err(blocked_message(&found.kind, &found.rule_id));
            }
        }
        let key: &[u8] = &self.key[..];
        let mut out = String::new();
        let mut offset = 0;
        for found in selected {
            let action = self.policy.action_for(&found.kind);
            let original = &text[found.start..found.end];
            match action {
                PrivacyAction::Block => {
                    state.detail.blocked = true;
                    if record_hit(
                        &mut state,
                        original,
                        "",
                        &found.kind,
                        &found.rule_id,
                        found.by,
                        action,
                    ) {
                        *state.detail.rules.entry(found.rule_id).or_default() += 1;
                    }
                }
                PrivacyAction::Warn => {
                    if state.warned_originals.insert(original.to_string()) {
                        state.detail.warned_values += 1;
                        *state.detail.rules.entry(found.rule_id.clone()).or_default() += 1;
                        record_hit(
                            &mut state,
                            original,
                            "",
                            &found.kind,
                            &found.rule_id,
                            found.by,
                            action,
                        );
                    }
                }
                PrivacyAction::Mask => {
                    out.push_str(&text[offset..found.start]);
                    let shaped = self.policy.keep_key_shape && found.kind == "API_KEY";
                    let token = mapping.token_for(key, original, &found.kind, shaped)?;
                    if state.matched_tokens.insert(token.clone()) {
                        state.detail.matched_values += 1;
                        *state.detail.rules.entry(found.rule_id.clone()).or_default() += 1;
                        record_hit(
                            &mut state,
                            original,
                            &token,
                            &found.kind,
                            &found.rule_id,
                            found.by,
                            action,
                        );
                    }
                    out.push_str(&token);
                    offset = found.end;
                }
            }
        }
        out.push_str(&text[offset..]);
        Ok(out)
    }

    /// Request-side signed blocks may only be reverted to the placeholders
    /// that signed them; running generic rules would invalidate the signature.
    pub(crate) fn remap_known_values(&self, text: &str) -> Result<String, String> {
        let mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let blocked = placeholder_ranges(text);
        let spans = mapping.known_spans(text, &blocked);
        if spans.is_empty() {
            return Ok(text.to_string());
        }
        let mut out = String::new();
        let mut offset = 0;
        for (start, end, original, _kind) in spans {
            let token = mapping
                .by_original
                .get(&original)
                .cloned()
                .unwrap_or_else(|| text[start..end].to_string());
            out.push_str(&text[offset..start]);
            out.push_str(&token);
            offset = end;
        }
        out.push_str(&text[offset..]);
        Ok(out)
    }

    /// Partial tokens are held only by the event restorer, never emitted to the client.
    pub(crate) fn restore_text(
        &self,
        text: &str,
        json_fragment: bool,
    ) -> Result<(String, usize), String> {
        if !text.contains("AITB") {
            return Ok((text.to_string(), 0));
        }
        let mut state = self.state.lock().map_err(|_| "privacy_state_unavailable")?;
        let mut mapping = self
            .mappings
            .lock()
            .map_err(|_| "privacy_state_unavailable")?;
        let mut out = String::new();
        let mut offset = 0;
        let mut count = 0;
        while let Some(start) = next_placeholder_start(text, offset) {
            out.push_str(&text[offset..start]);
            match parse_placeholder(text, start) {
                PlaceholderParse::Valid { end, token } => {
                    let restored = mapping.restore_for(&token).ok_or(
                        "privacy_token_unknown: mapping unavailable; start a new conversation",
                    )?;
                    if json_fragment {
                        let escaped = serde_json::to_string(&restored)
                            .map_err(|_| "privacy_payload_invalid")?;
                        out.push_str(&escaped[1..escaped.len() - 1]);
                    } else {
                        out.push_str(&restored);
                    }
                    count += 1;
                    offset = end;
                }
                PlaceholderParse::Incomplete | PlaceholderParse::NotPlaceholder { consumed: 0 } => {
                    // A literal prefix is ordinary text, not a malformed token.
                    out.push_str(&text[start..]);
                    offset = text.len();
                }
                PlaceholderParse::NotPlaceholder { consumed } => {
                    offset = start + consumed;
                    out.push_str(&text[start..offset]);
                }
            }
        }
        out.push_str(&text[offset..]);
        state.detail.restored_values += count;
        Ok((out, count))
    }

    /// Registers a response ID observed on an unmasked path (`skip_privacy` or
    /// `route_to`), where `prepare` never ran and `state.provider` stays empty.
    /// Only the ID is kept; the response body is never stored.
    pub(crate) fn remember_opaque_response(&self, value: &Value, provider: &str) {
        if provider.is_empty() {
            return;
        }
        let response = value.get("response").unwrap_or(value);
        let Some(id) = response.get("id").and_then(Value::as_str) else {
            return;
        };
        if id.is_empty() || id.len() > 512 {
            return;
        }
        let Ok(mut store) = self.responses.lock() else {
            return;
        };
        store.remember(
            format!("{}:{}:{id}", self.namespace, provider),
            self.session.clone(),
        );
    }

    pub(crate) fn remember_response(&self, value: &Value) {
        let Ok(state) = self.state.lock() else {
            return;
        };
        if state.provider.is_empty() {
            return;
        }
        let provider = state.provider.clone();
        drop(state);
        self.remember_opaque_response(value, &provider);
    }

    pub(crate) fn observe_usage(&self, bytes: &[u8]) {
        if let Ok(mut state) = self.state.lock() {
            state.usage.observe(bytes, self.cli_key);
        }
    }

    pub(crate) fn reset_usage(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.usage.reset();
        }
    }

    /// Mark the observed stream as produced by our own conversion layer, whose
    /// `message_start` usage is a client-facing request estimate rather than
    /// measured upstream usage. Must be set before the stream is wrapped.
    pub(crate) fn set_usage_gateway_generated(&self, gateway_generated: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.usage.set_gateway_generated(gateway_generated);
        }
    }

    pub(crate) fn set_usage_provider(&self, provider_type: Option<String>) {
        if let Ok(mut state) = self.state.lock() {
            state.usage.set_provider(provider_type);
        }
    }

    pub(crate) fn usage(&self) -> TokenUsage {
        self.state
            .lock()
            .map(|state| state.usage.usage())
            .unwrap_or_default()
    }

    pub(crate) fn fail(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.detail.failed = true;
        }
    }

    pub(crate) fn detail(&self) -> PrivacyDetail {
        self.state
            .lock()
            .map(|state| state.detail.clone())
            .unwrap_or_else(|_| PrivacyDetail {
                failed: true,
                ..Default::default()
            })
    }

    /// Originals aligned with `detail().hits`, for the opt-in in-memory reveal
    /// store only. Callers must never persist or log this vector.
    pub(crate) fn hit_originals(&self) -> Vec<String> {
        self.state
            .lock()
            .map(|state| state.hit_originals.clone())
            .unwrap_or_default()
    }

    /// Notification preference captured with this request's policy snapshot.
    pub(crate) fn notify_masked(&self) -> bool {
        self.policy.notify_masked()
    }

    /// Target model configured when this request's policy snapshot was taken.
    /// Read from the snapshot so a mid-request settings change cannot reroute.
    pub(crate) fn route_to(&self) -> Option<&str> {
        self.policy.route_to.as_deref()
    }

    /// Logs are independent copies; truncated/invalid payloads must never fall back to plaintext.
    pub(crate) fn log_body(&self, body: &[u8], original_len: u64) -> String {
        if (body.len() as u64) < original_len {
            return "[privacy: truncated body omitted]".into();
        }
        let originals = self.known_values();
        let mut redact = |text: &str, credential: bool| {
            let text = redact_known_values(text, &originals)?;
            // A throwaway mapping per call is deliberate: fresh secrets found
            // in a log must never enter the production known-values LRU.
            redact_log_with_policy(&self.policy, &self.key[..], &text, credential)
        };
        if let Ok(mut value) = serde_json::from_slice::<Value>(body) {
            let mut ops = payload::ClosureOps::new(&mut redact);
            if payload::transform_business(&mut value, &mut ops, true).is_ok() {
                return strip_kept_heads(&value.to_string());
            }
        } else if let Ok(log) = stream::redact_log(body, &mut redact) {
            return strip_kept_heads(&log);
        }
        "[privacy: unparseable or incomplete body omitted]".into()
    }

    fn known_values(&self) -> Vec<(String, String)> {
        self.mappings
            .lock()
            .map(|mapping| mapping.snapshot_pairs())
            .unwrap_or_default()
    }

    pub(crate) fn log_text(&self, text: &str) -> String {
        redact_known_values(text, &self.known_values())
            .and_then(|text| redact_log_with_policy(&self.policy, &self.key[..], &text, false))
            .map(|text| strip_kept_heads(&text))
            .unwrap_or_else(|_| "[privacy: text omitted]".into())
    }
}

struct RequestOps<'a> {
    request: &'a PrivacyRequest,
}

impl payload::TextOps for RequestOps<'_> {
    fn redact(&mut self, text: &str, credential: bool) -> Result<String, String> {
        self.request.redact_text(text, credential)
    }

    fn remap_known(&mut self, text: &str) -> Result<String, String> {
        self.request.remap_known_values(text)
    }

    fn restore(&mut self, text: &str) -> Result<String, String> {
        self.request
            .restore_text(text, false)
            .map(|restored| restored.0)
    }
}

#[derive(Serialize)]
pub struct PrivacyPreview {
    pub redacted: String,
    pub restored: String,
    pub detail: PrivacyDetail,
}

pub(crate) fn preview(rules: PrivacyRules, text: String) -> Result<PrivacyPreview, String> {
    preview_settings(
        PrivacySettings {
            enabled: true,
            rules,
            ..Default::default()
        },
        text,
    )
}

/// The rule-only command keeps its old shape; tests and the future settings
/// sections use this entry point so words and actions also affect the preview.
pub(crate) fn preview_settings(
    settings: PrivacySettings,
    text: String,
) -> Result<PrivacyPreview, String> {
    if text.len() > 64 * 1024 {
        return Err("privacy_preview_limit: at most 64 KiB".into());
    }
    let runtime = PrivacyRuntime::new(None, None);
    runtime.publish(CompiledPolicy::compile(&PrivacySettings {
        enabled: true,
        ..settings
    })?);
    let request = runtime
        .begin("preview", &[], b"{}", None)?
        .ok_or("privacy_preview_unavailable")?;
    // The preview reports block hits instead of failing: it never sends text
    // anywhere, and users need to see which action fired.
    let redacted = request.preview_redact_text(&text, false)?;
    let restored = request.restore_text(&redacted, false)?.0;
    Ok(PrivacyPreview {
        redacted,
        restored,
        detail: request.detail(),
    })
}

fn action_name(action: PrivacyAction) -> &'static str {
    match action {
        PrivacyAction::Mask => "mask",
        PrivacyAction::Warn => "warn",
        PrivacyAction::Block => "block",
    }
}

fn record_hit(
    state: &mut RequestState,
    original: &str,
    placeholder: &str,
    kind: &str,
    rule_id: &str,
    by: &'static str,
    action: PrivacyAction,
) -> bool {
    if !state.hit_values.insert(original.to_string()) {
        return false;
    }
    if state.detail.hits.len() < MAX_HITS {
        state.hit_originals.push(original.to_string());
        state.detail.hits.push(PrivacyHit {
            placeholder: placeholder.to_string(),
            kind: kind.to_string(),
            rule_id: rule_id.to_string(),
            by: by.to_string(),
            action: action_name(action).to_string(),
            preview: preview_of(kind, original),
            original_len: original.chars().count(),
        });
    }
    true
}

/// Caller serializes the entire read/compile/save/publish operation with the manager lock.
pub(crate) fn update_settings(
    db: &SqliteDbState,
    update: PrivacySettingsUpdate,
) -> Result<(PrivacySettings, Arc<CompiledPolicy>), String> {
    let mut settings = load_settings(db)?;
    let validate_policy = update.rules.is_some()
        || update.actions.is_some()
        || update.words.is_some()
        || update.words_any_case.is_some()
        || update.words_whole.is_some()
        || update.keep_key_shape.is_some()
        || update.route_to.is_some()
        || update.model.is_some()
        || update.model_scores.is_some()
        || update.plugin_rule_categories.is_some();
    if let Some(enabled) = update.enabled {
        settings.enabled = enabled;
    }
    if let Some(rules) = update.rules {
        settings.rules = rules;
    }
    if let Some(actions) = update.actions {
        settings.actions = actions;
    }
    if let Some(words) = update.words {
        settings.words = words;
    }
    if let Some(words_any_case) = update.words_any_case {
        settings.words_any_case = words_any_case;
    }
    if let Some(words_whole) = update.words_whole {
        settings.words_whole = words_whole;
    }
    if let Some(keep_key_shape) = update.keep_key_shape {
        settings.keep_key_shape = keep_key_shape;
    }
    if let Some(notify_masked) = update.notify_masked {
        settings.notify_masked = notify_masked;
    }
    if let Some(route_to) = update.route_to {
        // Normalize on write so old records need no migration and a whitespace
        // value clears the target instead of forwarding a blank model id.
        settings.route_to = route_to
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }
    if let Some(model) = update.model {
        settings.model = model;
    }
    if let Some(model_scores) = update.model_scores {
        settings.model_scores = model_scores;
    }
    if let Some(plugin_rule_categories) = update.plugin_rule_categories {
        settings.plugin_rule_categories = plugin_rule_categories
            .into_iter()
            .map(|(id, on)| (id.trim().to_string(), on))
            .collect();
    }
    let policy = if !settings.enabled && !validate_policy {
        CompiledPolicy::disabled()
    } else {
        CompiledPolicy::compile(&settings)?
    };
    config::save_settings(db, &settings)?;
    Ok((settings, policy))
}

#[cfg(test)]
mod extra_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod personal_tests;
#[cfg(test)]
mod plugin_runtime_tests;
#[cfg(test)]
mod route_to_tests;
#[cfg(test)]
mod tests;
