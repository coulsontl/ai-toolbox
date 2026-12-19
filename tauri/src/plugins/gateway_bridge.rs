//! Bridge between the Proxy Gateway and the plugin runtimes.
//!
//! The gateway owns protocol conversion, routing and SSE rewriting; provider
//! plugins own the vendor transport. This module is the only place that turns
//! one into the other:
//!
//! - it resolves a plugin provider (its API base URL, its target protocol and
//!   its model list) from the Bun host's provider listing;
//! - it selects and cools down plugin accounts (the host keeps the actual
//!   credentials in `plugin-auth.json`);
//! - it sends one upstream request through the host's `fetch` RPC and hands
//!   the reply back as a plain status/headers/body triple.
//!
//! Everything else stays in `coding::proxy_gateway::runtime`: conversion
//! routes, headers, usage parsing and response shaping are reused unchanged.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map as JsonMap, Value};

use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::db::SqliteDbState;
use crate::http_client::{self, ProxyMode};
use crate::settings::proxy_pool::{find_proxy_profile_by_id, ProxySelection};

use super::bun_host::auth::{list_accounts, PluginAccountSummary};
use super::bun_host::protocol::CapturedWireRequest;
use super::credential_schedule::{ChannelScheduleStrategy, CredentialSlotRouter};
use super::store;
use super::types::PluginAccountMetaRecord;
use super::PluginManagerState;

/// The body of a plugin fetch reply, in the shape the gateway forwards.
///
/// This is the same concrete type as the gateway's private `DebugBodyStream`;
/// keeping a local alias avoids widening that module's visibility.
pub type PluginGatewayBody = Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>;

/// How a gateway provider that references a plugin picks accounts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginAccountStrategy {
    #[default]
    AutoRotate,
    Single,
}

/// A gateway provider record that delegates its transport to a plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderRef {
    /// The plugin package spec, used for display and to disambiguate two
    /// plugins that happen to register the same provider id.
    pub plugin_spec: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
    #[serde(default)]
    pub account_strategy: PluginAccountStrategy,
}

/// Map the npm package a plugin model runs on onto the wire protocol the
/// gateway has to speak to it.
pub fn npm_to_ai_protocol(npm: &str) -> Option<AiProtocol> {
    let npm = npm
        .split([',', ' ', ';'])
        .map(str::trim)
        .find(|part| !part.is_empty())?;
    match npm {
        "@ai-sdk/anthropic" | "@ai-sdk/google-vertex/anthropic" => {
            Some(AiProtocol::AnthropicMessages)
        }
        "@ai-sdk/openai" | "@ai-sdk/azure" => Some(AiProtocol::OpenAiResponses),
        "@ai-sdk/openai-compatible"
        | "@ai-sdk/openrouter"
        | "@ai-sdk/deepseek"
        | "@ai-sdk/xai"
        | "@ai-sdk/github-copilot" => Some(AiProtocol::OpenAiChat),
        "@ai-sdk/google" | "@ai-sdk/google-vertex" => Some(AiProtocol::GeminiNative),
        _ => None,
    }
}

/// One model a plugin provider exposes, as far as the gateway needs it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginModelInfo {
    pub id: String,
    pub name: String,
    pub npm: String,
    /// The model's own API base URL, when it differs from the provider's.
    pub url: String,
    /// The vendor's own id for the model, when it differs from `id`.
    pub api_id: String,
    /// Other AI SDK packages the vendor serves this model on, besides `npm`.
    pub also: Vec<String>,
    /// Every kind of output the model declared (`text`, `image`, ...).
    pub outputs: Vec<String>,
    /// Whether the plugin actually said what the model outputs. A model that
    /// said nothing is treated as chat-capable.
    pub outputs_said: bool,
}

/// Whether a model can serve a chat CLI. Models that never declared their
/// output kinds keep the old behaviour; a model that declared them must list
/// `text` somewhere.
pub fn model_supports_chat(model: &PluginModelInfo) -> bool {
    !model.outputs_said
        || model
            .outputs
            .iter()
            .any(|output| output.eq_ignore_ascii_case("text"))
}

/// Everything the gateway needs to talk to one plugin provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginProviderEndpoint {
    pub provider_id: String,
    pub plugin_spec: String,
    pub provider_name: String,
    /// Base URL the provider's paths are appended to.
    pub base_url: String,
    pub npm: String,
    pub target_protocol: AiProtocol,
    /// The vendor's own id for the requested model, when it differs from the
    /// public id the CLI asked for. Upstream requests must carry this value.
    pub upstream_model_id: Option<String>,
    pub models: Vec<PluginModelInfo>,
}

/// The options a provider plugin's auth loader returned for one signed-in
/// account, as far as the gateway's URL resolution is concerned.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginLoaderOptions {
    pub base_url: String,
    /// Whether the loader returns its own `fetch` that rewrites the target.
    pub has_fetch: bool,
}

impl PluginLoaderOptions {
    pub fn from_host_value(value: &Value) -> Self {
        Self {
            base_url: value
                .get("baseURL")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string(),
            has_fetch: value
                .get("fetch")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// Placeholder base used when a loader's own `fetch` rewrites the request
/// target and neither the model nor the provider declares a static URL.
pub const PLUGIN_LOADER_FETCH_PLACEHOLDER_BASE_URL: &str = "https://plugin.invalid";

/// Resolve the final API base URL of one plugin provider request.
///
/// Mirrors Magpie's `pluginRequestBase`: the account loader's `baseURL` wins
/// over the model's own `url`, then the provider's `api`. An Anthropic model
/// whose own URL ends in `/v1` gets `/v1` appended to a bare loader base. A
/// loader with its own `fetch` needs only a placeholder address because the
/// plugin rewrites the target itself.
/// Whether `url` is an absolute HTTP(S) URL the host can fetch directly.
fn is_http_base_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// A static model/provider URL is taken as-is when it is HTTP(S), or when the
/// plugin's own `fetch` handles a virtual scheme such as `agy://local`.
fn resolve_static_base_url(
    provider_id: &str,
    url: &str,
    loader: Option<&PluginLoaderOptions>,
    signed_in: bool,
) -> Result<String, String> {
    if is_http_base_url(url) || loader.is_some_and(|options| options.has_fetch) {
        return Ok(url.to_string());
    }
    if !signed_in {
        return Err(format!(
            "Plugin provider '{provider_id}' is not signed in and declares no static API base URL"
        ));
    }
    Err(format!(
        "Plugin provider '{provider_id}' declares non-HTTP base URL '{url}' without a plugin fetch handler"
    ))
}

pub fn resolve_plugin_base_url(
    provider_id: &str,
    row_api: &str,
    model_url: &str,
    target_protocol: AiProtocol,
    loader: Option<&PluginLoaderOptions>,
    signed_in: bool,
) -> Result<String, String> {
    let model_url = model_url.trim().trim_end_matches('/');
    let row_api = row_api.trim().trim_end_matches('/');
    if let Some(loader_base) = loader
        .map(|options| options.base_url.trim().trim_end_matches('/'))
        .filter(|base_url| !base_url.is_empty())
    {
        let mut base_url = loader_base.to_string();
        if target_protocol == AiProtocol::AnthropicMessages
            && model_url.ends_with("/v1")
            && !base_url.ends_with("/v1")
        {
            base_url.push_str("/v1");
        }
        return Ok(base_url);
    }
    if !model_url.is_empty() {
        return resolve_static_base_url(provider_id, model_url, loader, signed_in);
    }
    if !row_api.is_empty() {
        return resolve_static_base_url(provider_id, row_api, loader, signed_in);
    }
    if loader.is_some_and(|options| options.has_fetch) {
        return Ok(PLUGIN_LOADER_FETCH_PLACEHOLDER_BASE_URL.to_string());
    }
    if !signed_in {
        return Err(format!(
            "Plugin provider '{provider_id}' is not signed in and declares no static API base URL"
        ));
    }
    Err(format!(
        "Plugin provider '{provider_id}' does not declare an API base URL"
    ))
}

/// Ask the Bun host to capture the outbound HTTP request a provider plugin
/// really sent. Both switches off means no capture at all.
#[derive(Clone, Debug, Default)]
pub struct PluginRequestCapture {
    pub headers: bool,
    pub body: bool,
    /// Decoded body cap in bytes; the host falls back to its own 256 KiB
    /// default when this is zero and never exceeds 256 KiB.
    pub max_body_bytes: usize,
}

/// The request the host captured, re-exported for gateway consumers.
pub type CapturedPluginRequest = CapturedWireRequest;

/// A fetch reply headed for `UpstreamResponse::PluginStream`.
pub struct PluginFetchReply {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: PluginGatewayBody,
    /// Present when the caller asked for a capture and the plugin's fetch
    /// reached the vendor through the host's `fetch`.
    pub wire_request: Option<CapturedPluginRequest>,
}

const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);
/// Bounds `Retry-After` so a broken header can neither thrash nor park an
/// account for longer than an hour.
const RETRY_AFTER_MIN: Duration = Duration::from_secs(5);
const RETRY_AFTER_MAX: Duration = Duration::from_secs(3600);
/// How long an account whose sign-in the host marked `expired` is skipped.
const EXPIRED_SIGN_IN_COOLDOWN: Duration = Duration::from_secs(300);
const PROVIDER_CACHE_TTL: Duration = Duration::from_secs(60);
/// Upper bound on account switches for one logical request (429 only).
const MAX_ACCOUNT_SWITCHES: usize = 4;

/// In-memory account selection state: the shared credential-slot router with
/// a per-provider cursor, cooldown table and sticky bindings.
///
/// Nothing here is persisted; a restart simply starts the rotation over. The
/// scheduling mode itself comes from `PluginSettings.provider_account_strategy`
/// and is passed in by the caller.
#[derive(Default)]
pub struct PluginAccountRouter {
    inner: CredentialSlotRouter,
}

impl PluginAccountRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pick the account for one attempt with the legacy round-robin schedule.
    ///
    /// `candidates` are the provider's enabled, signed-in account keys in
    /// display order. An empty list means the provider authenticates without
    /// a stored sign-in, so the provider id itself is the host-side key.
    pub fn select(
        &self,
        provider_id: &str,
        strategy: PluginAccountStrategy,
        pinned: Option<&str>,
        candidates: &[String],
    ) -> String {
        self.select_with_session(
            provider_id,
            strategy,
            pinned,
            ChannelScheduleStrategy::RoundRobin,
            None,
            candidates,
        )
    }

    /// Pick the account for one attempt under an explicit scheduling mode.
    ///
    /// `Single` keeps the old pin semantics and never consults `schedule`.
    #[allow(clippy::too_many_arguments)]
    pub fn select_with_session(
        &self,
        provider_id: &str,
        strategy: PluginAccountStrategy,
        pinned: Option<&str>,
        schedule: ChannelScheduleStrategy,
        session_key: Option<&str>,
        candidates: &[String],
    ) -> String {
        if candidates.is_empty() {
            return provider_id.to_string();
        }
        if strategy == PluginAccountStrategy::Single {
            if let Some(pinned) = pinned.filter(|key| candidates.iter().any(|c| c == *key)) {
                return pinned.to_string();
            }
            return candidates[0].clone();
        }
        self.inner
            .select(provider_id, schedule, session_key, candidates)
            .unwrap_or_else(|| provider_id.to_string())
    }

    /// Record one successful request for the account that served it.
    pub fn record_success(
        &self,
        provider_id: &str,
        schedule: ChannelScheduleStrategy,
        session_key: Option<&str>,
        account: &str,
    ) {
        self.inner
            .record_success(provider_id, schedule, session_key, account);
    }

    /// Cool an account down after the upstream answered 429.
    pub fn mark_rate_limited(&self, provider_id: &str, account: &str) {
        self.mark_rate_limited_for(provider_id, account, RATE_LIMIT_COOLDOWN);
    }

    /// Cool an account down for an explicit duration (a `Retry-After`, or a
    /// sign-in the host marked expired).
    pub fn mark_rate_limited_for(&self, provider_id: &str, account: &str, duration: Duration) {
        self.inner.mark_cooldown(provider_id, account, duration);
    }

    /// The accounts of `provider_id` that are currently cooling down.
    pub fn cooling_down(&self, provider_id: &str) -> Vec<String> {
        self.inner.cooling_down(provider_id)
    }
}

/// Whether an account's cached quota snapshot says it has nothing left to
/// spend. Deliberately conservative: only an explicit full window (or a
/// non-positive balance) counts, so a plugin's partial or unfamiliar shape
/// never sidelines a working account.
pub fn is_quota_exhausted(quota: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    let Some(object) = quota.as_object() else {
        return false;
    };
    if let Some(windows) = object
        .get("windows")
        .and_then(Value::as_array)
        .filter(|windows| !windows.is_empty())
    {
        return windows
            .iter()
            .any(|window| quota_window_exhausted(window, now));
    }
    let Some(balance) = object.get("balance") else {
        return false;
    };
    if let Some(balance) = balance.as_f64() {
        return balance <= 0.0;
    }
    let Some(balance) = balance.as_str() else {
        return false;
    };
    matches!(balance.trim(), "0" | "$0" | "$0.00")
}

/// One usage window. `used` is a percentage (0–100) of the window, exactly as
/// `host.js` documents it; `limit` is the window's own amount in its unit and
/// is not `used`'s denominator. A window marked `aside` never sidelines the
/// account, and one whose reset moment already passed (or carries an
/// unreadable one) is not evidence.
fn quota_window_exhausted(window: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    let Some(window) = window.as_object() else {
        return false;
    };
    if window.get("aside").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    if let Some(resets_at) = window.get("resetsAt").filter(|value| !value.is_null()) {
        let Some(resets_at) = resets_at
            .as_str()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|resets_at| resets_at.with_timezone(&chrono::Utc))
        else {
            return false;
        };
        if resets_at <= now {
            return false;
        }
    }
    let Some(used) = window.get("used").and_then(Value::as_f64) else {
        return false;
    };
    used >= 100.0
}

/// Split candidate account keys into the ones whose cached quota is not
/// exhausted. When every candidate looks exhausted the full list is returned:
/// a stale snapshot must never leave the router without an account to try.
pub fn preferred_account_candidates(
    db: &SqliteDbState,
    provider_id: &str,
    candidates: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let metas = store::list_account_metas(db).unwrap_or_default();
    let healthy = candidates
        .iter()
        .filter(|account| !account_quota_exhausted(&metas, provider_id, account, now))
        .cloned()
        .collect::<Vec<_>>();
    if healthy.is_empty() {
        candidates.to_vec()
    } else {
        healthy
    }
}

fn account_quota_exhausted(
    metas: &[PluginAccountMetaRecord],
    provider_id: &str,
    account: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    metas.iter().any(|meta| {
        meta.id == account
            && (meta.provider_id.trim().is_empty() || meta.provider_id == provider_id)
            && is_quota_exhausted(&meta.quota, now)
    })
}

/// Provider rows fetched from the host plus a short-lived cache.
pub struct PluginGatewayState {
    pub accounts: PluginAccountRouter,
    provider_cache: Mutex<HashMap<String, (Instant, Vec<PluginProviderRow>)>>,
    /// Last raw host `providers` reply, reused by the workspace tabs.
    raw_provider_listing: Mutex<Option<(Instant, Value)>>,
    /// Bumped by `clear_provider_cache`; a probe that started before the
    /// invalidation must not write its stale reply back.
    provider_listing_generation: AtomicU64,
    /// Serializes host `providers` RPCs so concurrent tabs share one probe.
    provider_listing_lock: tokio::sync::Mutex<()>,
    /// `(provider_id, account_key)` pairs already announced as `signed-out`,
    /// so one expired sign-in does not spawn a hook notice per request. A
    /// successful request of the same account removes the pair, making a
    /// later expiry notify again.
    notified_sign_in_expired: Mutex<HashSet<(String, String)>>,
}

impl Default for PluginGatewayState {
    fn default() -> Self {
        Self {
            accounts: PluginAccountRouter::new(),
            provider_cache: Mutex::new(HashMap::new()),
            raw_provider_listing: Mutex::new(None),
            provider_listing_generation: AtomicU64::new(0),
            provider_listing_lock: tokio::sync::Mutex::new(()),
            notified_sign_in_expired: Mutex::new(HashSet::new()),
        }
    }
}

impl PluginGatewayState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a `signed-out` notice. `true` means this is the first time for
    /// this `(provider, account)` pair.
    fn mark_sign_in_notified(&self, provider_id: &str, account: &str) -> bool {
        self.notified_sign_in_expired
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((provider_id.to_string(), account.to_string()))
    }

    fn clear_sign_in_notified(&self, provider_id: &str, account: &str) {
        self.notified_sign_in_expired
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(provider_id.to_string(), account.to_string()));
    }

    /// Drop cached provider listings (plugin install / enable / option change).
    ///
    /// The generation is bumped before the caches are cleared so a probe that
    /// started earlier can never resurrect its stale reply: either it already
    /// holds the raw-listing lock (and its write is cleared afterwards), or it
    /// sees the new generation and refuses to write.
    pub fn clear_provider_cache(&self) {
        self.provider_listing_generation
            .fetch_add(1, Ordering::SeqCst);
        self.provider_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .raw_provider_listing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// The current cache generation, captured before a host probe starts.
    pub(crate) fn provider_listing_generation(&self) -> u64 {
        self.provider_listing_generation.load(Ordering::SeqCst)
    }

    /// The last raw host `providers` reply while it is still fresh. The
    /// workspace tabs reuse it instead of paying one models-hook round trip
    /// per tab; a stale reply is a miss.
    pub(crate) fn cached_raw_provider_listing(&self) -> Option<Value> {
        let cache = self
            .raw_provider_listing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .as_ref()
            .filter(|(at, _)| at.elapsed() <= PROVIDER_CACHE_TTL)
            .map(|(_, listing)| listing.clone())
    }

    /// Remember one raw host `providers` reply for the tabs, unless the cache
    /// was cleared after the probe captured `expected_generation`.
    ///
    /// Also refreshes the parsed `provider_cache["providers"]` entry so
    /// `cached_provider_rows()` (catalog reads, CLI sync and background
    /// maintenance) immediately observes the same listing. The two locks are
    /// acquired one after the other, never nested, matching
    /// `clear_provider_cache`'s lock order-free clear semantics.
    pub(crate) fn store_raw_provider_listing_if_current(
        &self,
        listing: Value,
        expected_generation: u64,
    ) -> bool {
        let rows = parse_provider_rows(&listing);
        let now = Instant::now();
        {
            let mut cache = self
                .raw_provider_listing
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.provider_listing_generation.load(Ordering::SeqCst) != expected_generation {
                return false;
            }
            *cache = Some((now, listing));
        }
        let mut provider_cache = self
            .provider_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.provider_listing_generation.load(Ordering::SeqCst) != expected_generation {
            return false;
        }
        provider_cache.insert("providers".to_string(), (now, rows));
        true
    }

    /// Serialize host `providers` RPCs so concurrent tabs share one probe.
    pub(crate) async fn lock_provider_listing(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.provider_listing_lock.lock().await
    }

    /// The last provider listing, without asking the host. Background
    /// maintenance reads `renewLead` from here so it never starts Bun just to
    /// learn a renewal window.
    pub fn cached_provider_rows(&self) -> Vec<PluginProviderRow> {
        self.cached_rows("providers").unwrap_or_default()
    }

    fn cached_rows(&self, key: &str) -> Option<Vec<PluginProviderRow>> {
        let cache = self
            .provider_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .get(key)
            .filter(|(at, _)| at.elapsed() <= PROVIDER_CACHE_TTL)
            .map(|(_, rows)| rows.clone())
    }

    fn store_rows(&self, key: String, rows: Vec<PluginProviderRow>) {
        self.provider_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, (Instant::now(), rows));
    }

    /// Seed the provider listing cache so gateway tests can route to plugin
    /// channels without starting the Bun host.
    #[cfg(test)]
    pub(crate) fn seed_provider_rows_for_test(&self, rows: Vec<PluginProviderRow>) {
        self.store_rows("providers".to_string(), rows);
    }
}

/// Extra per-model metadata the plugin listing may carry besides the fields
/// [`PluginModelInfo`] keeps (which custom channels also construct).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginModelMetadata {
    /// Declared context window in tokens; 0 when the plugin did not say.
    pub max_context: u64,
    /// Older model ids this id replaced, as declared by the plugin.
    pub former: Vec<String>,
    /// Whether the model has a search tool.
    pub search_tool: bool,
    /// The tag the listing declared (`""` when none).
    pub tag: String,
}

/// One provider as the host lists it.
#[derive(Clone, Debug, Default)]
pub struct PluginProviderRow {
    pub id: String,
    pub spec: String,
    pub name: String,
    pub api: String,
    pub npm: String,
    pub models: Vec<PluginModelInfo>,
    /// Account keys in the host's display order.
    pub accounts: Vec<String>,
    /// Per-account model ids, when the plugin lists each account separately.
    pub account_models: HashMap<String, Vec<String>>,
    /// The channel only ever uses one account.
    pub single: bool,
    /// The plugin's sign-ins are renewed in the background.
    pub renews: bool,
    /// The lead window the plugin asks for before expiry.
    pub renew_lead_ms: Option<i64>,
    /// The vendor spends a refresh token once, so never copy the sign-in.
    pub rotating: bool,
    /// The plugin has deferred tools (`magpie.deferredTools` in its manifest).
    pub deferred_tools: bool,
    /// The plugin asks for passthrough handling.
    pub passthrough: bool,
    /// Usage needs the provider's own usage command (`usageCmdOnly`).
    pub usage_cmd_only: bool,
    /// Whether the provider's auth hook declares card actions (`auth.action`).
    pub actions: bool,
    /// Per-account plan labels the listing declared (`plan`).
    pub account_plans: HashMap<String, String>,
    /// Per-model metadata keyed by lowercase model id.
    pub model_metadata: HashMap<String, PluginModelMetadata>,
    /// Tags pushed at runtime by `magpie.tag`, keyed by lowercase model id.
    /// A null pushed by the plugin removes its entry, leaving the listed tag.
    pub dynamic_model_tags: HashMap<String, String>,
}

impl PluginProviderRow {
    /// The effective tag for one model: a pushed tag wins (with a model@suffix
    /// falling back to its base model's pushed tag), otherwise the listed tag.
    pub fn model_tag(&self, model_id: &str) -> String {
        let lower = model_id.trim().to_lowercase();
        if let Some(tag) = self.dynamic_model_tags.get(&lower) {
            return tag.clone();
        }
        if let Some((base, _)) = lower.split_once('@') {
            if let Some(tag) = self.dynamic_model_tags.get(base) {
                return tag.clone();
            }
            if let Some(metadata) = self.model_metadata.get(base) {
                if !metadata.tag.is_empty() {
                    return metadata.tag.clone();
                }
            }
        }
        self.model_metadata
            .get(&lower)
            .map(|metadata| metadata.tag.clone())
            .unwrap_or_default()
    }
}

/// The leading model id of `model@suffix` when a suffix is present.
fn base_model_id(lower_id: &str) -> &str {
    lower_id.split_once('@').map(|(base, _)| base).unwrap_or(lower_id)
}

/// Overlay `magpie.tag` pushed tags on a raw host `providers` listing: a
/// provider's pushed tags replace each matching model's `tag` field (an empty
/// string overrides the listed tag; null pushes are already gone from `tags`).
/// Models not pushed keep the tag the listing declared.
pub fn attach_host_model_tags_to_listing(
    mut listing: Value,
    dynamic: &HashMap<String, HashMap<String, String>>,
) -> Value {
    let Some(entries) = listing.as_array_mut() else {
        return listing;
    };
    for entry in entries {
        let Some(provider_id) = entry.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(tags) = dynamic.get(provider_id).filter(|tags| !tags.is_empty()) else {
            continue;
        };
        let Some(models) = entry.get_mut("models").and_then(Value::as_array_mut) else {
            continue;
        };
        for model in models {
            let Some(model_id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            let lower = model_id.trim().to_lowercase();
            let tag = tags
                .get(&lower)
                .or_else(|| tags.get(base_model_id(&lower)));
            let Some(tag) = tag else {
                continue;
            };
            if let Some(object) = model.as_object_mut() {
                object.insert("tag".to_string(), Value::String(tag.clone()));
            }
        }
    }
    listing
}

/// Copy the host's pushed model tags onto parsed provider rows.
pub fn apply_dynamic_model_tags(
    rows: &mut [PluginProviderRow],
    dynamic: &HashMap<String, HashMap<String, String>>,
) {
    for row in rows {
        row.dynamic_model_tags = dynamic.get(&row.id).cloned().unwrap_or_default();
    }
}

/// List every provider the installed plugins expose, cached briefly.
pub async fn list_plugin_provider_rows(
    manager: &PluginManagerState,
    refresh: bool,
) -> Result<Vec<PluginProviderRow>, String> {
    let state = manager.gateway();
    if !refresh {
        if let Some(rows) = state.cached_rows("providers") {
            return Ok(rows);
        }
    }
    let params = provider_listing_params(manager).await?;
    let listing = manager.host().providers(params).await?;
    let mut rows = parse_provider_rows(&listing);
    let dynamic_tags = manager.host().model_tags().await;
    apply_dynamic_model_tags(&mut rows, &dynamic_tags);
    state.store_rows("providers".to_string(), rows.clone());
    Ok(rows)
}

/// The params the host's `providers` RPC takes. `proxies` is keyed by
/// provider id and then by account key (`""` covers every account). Every
/// installed / cached provider gets a channel-level value, and accounts with
/// their own override get an account-keyed entry.
pub async fn provider_listing_params(manager: &PluginManagerState) -> Result<Value, String> {
    let db = manager.db();
    let mut provider_ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for record in super::store::list_installed_plugins(db)? {
        for provider in record.providers {
            let provider = provider.trim().to_string();
            if !provider.is_empty() && seen.insert(provider.clone()) {
                provider_ids.push(provider);
            }
        }
    }
    // A legacy package may not declare `magpie.providers`; the previous
    // listing still knows the ids it exposed.
    for row in manager.gateway().cached_provider_rows() {
        let provider = row.id.trim().to_string();
        if !provider.is_empty() && seen.insert(provider.clone()) {
            provider_ids.push(provider);
        }
    }

    let mut proxies = JsonMap::new();
    for provider_id in &provider_ids {
        let proxy = match resolve_plugin_proxy(manager, provider_id, "", None).await {
            Ok(proxy) => proxy,
            Err(error) => {
                log::warn!(
                    "Skipping proxy for plugin provider '{provider_id}' in provider listing: {error}"
                );
                continue;
            }
        };
        let mut entry = JsonMap::new();
        entry.insert(String::new(), Value::String(proxy));
        proxies.insert(provider_id.clone(), Value::Object(entry));
    }

    for meta in store::list_account_metas(db)? {
        if meta.proxy.is_none() {
            continue;
        }
        let provider_id = store::provider_id_for_meta(&meta).trim().to_string();
        if provider_id.is_empty() || meta.id.trim().is_empty() {
            continue;
        }
        let proxy = match resolve_plugin_proxy(manager, &provider_id, &meta.id, None).await {
            Ok(proxy) => proxy,
            Err(error) => {
                log::warn!(
                    "Skipping proxy for plugin account '{}' of provider '{}' in provider listing: {error}",
                    meta.id,
                    provider_id
                );
                continue;
            }
        };
        let entry = proxies
            .entry(provider_id)
            .or_insert_with(|| Value::Object(JsonMap::new()));
        if let Some(object) = entry.as_object_mut() {
            object.insert(meta.id.clone(), Value::String(proxy));
        }
    }

    if proxies.is_empty() {
        Ok(json!({}))
    } else {
        Ok(json!({ "proxies": proxies }))
    }
}

async fn resolve_plugin_selection_proxy(
    db: &SqliteDbState,
    selection: &ProxySelection,
) -> Result<Option<String>, String> {
    match selection.mode.trim().to_ascii_lowercase().as_str() {
        "" | "inherit" => Ok(None),
        "system" => Ok(Some(
            http_client::resolve_bun_proxy_url(ProxyMode::System, "").await?,
        )),
        "direct" => Ok(Some(String::new())),
        "profile" => {
            let proxy_id = selection
                .proxy_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "Proxy selection mode 'profile' requires a proxy id".to_string())?;
            let profile = find_proxy_profile_by_id(db, proxy_id)?;
            match profile {
                Some(profile) if profile.enabled => Ok(Some(
                    http_client::resolve_bun_proxy_url(ProxyMode::Custom, &profile.to_url())
                        .await?,
                )),
                _ => Err(format!(
                    "Selected proxy profile '{proxy_id}' is disabled or not found"
                )),
            }
        }
        other => Err(format!("Invalid proxy selection mode '{other}'")),
    }
}

async fn resolve_explicit_plugin_proxy(
    db: &SqliteDbState,
    explicit: &str,
) -> Result<String, String> {
    let lower = explicit.to_ascii_lowercase();
    if lower == "direct" {
        return Ok(String::new());
    }
    if lower == "system" {
        return http_client::resolve_bun_proxy_url(ProxyMode::System, "").await;
    }
    if lower.starts_with("profile:") {
        // `profile:` is ASCII, so slicing at byte 8 is always on a char boundary.
        let proxy_id = explicit[8..].trim();
        if proxy_id.is_empty() {
            return Err("Proxy selection mode 'profile' requires a proxy id".to_string());
        }
        let profile = find_proxy_profile_by_id(db, proxy_id)?;
        return match profile {
            Some(profile) if profile.enabled => {
                http_client::resolve_bun_proxy_url(ProxyMode::Custom, &profile.to_url()).await
            }
            _ => Err(format!(
                "Selected proxy profile '{proxy_id}' is disabled or not found"
            )),
        };
    }
    http_client::resolve_bun_proxy_url(ProxyMode::Custom, explicit).await
}

/// Resolve the proxy URL the Bun host should use for one plugin provider call.
///
/// Precedence: an explicit caller override (`direct` / `system` /
/// `profile:<id>` / raw URL), then the account-level override, then the
/// channel-level provider proxy, then the app proxy when plugin settings follow
/// it. SOCKS5 endpoints are exposed through the local HTTP bridge.
pub async fn resolve_plugin_proxy(
    manager: &PluginManagerState,
    provider_id: &str,
    account_key: &str,
    explicit_override: Option<&str>,
) -> Result<String, String> {
    let db = manager.db();
    let provider_id = provider_id.trim();
    let account_key = account_key.trim();
    if let Some(explicit) = explicit_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return resolve_explicit_plugin_proxy(db, explicit).await;
    }
    let settings = store::get_plugin_settings(db)?;
    if !account_key.is_empty() {
        let metas = store::list_account_metas(db)?;
        if let Some(selection) = metas
            .iter()
            .find(|meta| {
                meta.id == account_key
                    && (meta.provider_id.trim().is_empty()
                        || meta.provider_id.trim() == provider_id)
            })
            .and_then(|meta| meta.proxy.as_ref())
        {
            if let Some(resolved) = resolve_plugin_selection_proxy(db, selection).await? {
                return Ok(resolved);
            }
        }
    }
    if let Some(selection) = settings.provider_proxies.get(provider_id) {
        if let Some(resolved) = resolve_plugin_selection_proxy(db, selection).await? {
            return Ok(resolved);
        }
    }
    if settings.follow_app_proxy {
        let (proxy_mode, proxy_url) = http_client::get_proxy_from_settings(db).await?;
        return http_client::resolve_bun_proxy_url(proxy_mode, &proxy_url).await;
    }
    Ok(String::new())
}

/// The proxy a plugin host call should use: an explicit caller override wins,
/// otherwise the app proxy the plugin settings follow (empty = direct).
pub async fn effective_proxy(
    manager: &PluginManagerState,
    explicit: Option<String>,
) -> Result<String, String> {
    match explicit
        .map(|proxy| proxy.trim().to_string())
        .filter(|proxy| !proxy.is_empty())
    {
        Some(proxy) => Ok(proxy),
        None => manager.proxy_url().await,
    }
}

fn parse_provider_rows(listing: &Value) -> Vec<PluginProviderRow> {
    let Some(entries) = listing.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let id = json_text(entry.get("id"))?;
            let mut model_metadata: HashMap<String, PluginModelMetadata> = HashMap::new();
            let models = entry
                .get("models")
                .and_then(Value::as_array)
                .map(|models| {
                    models
                        .iter()
                        .filter_map(|model| {
                            let model_id = json_text(model.get("id"))?;
                            let max_context = model
                                .get("maxContext")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let former = json_string_array(model.get("former"));
                            let search_tool = model
                                .get("searchTool")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let tag = json_text(model.get("tag")).unwrap_or_default();
                            model_metadata.insert(
                                model_id.trim().to_lowercase(),
                                PluginModelMetadata {
                                    max_context,
                                    former,
                                    search_tool,
                                    tag,
                                },
                            );
                            Some(PluginModelInfo {
                                id: model_id,
                                name: json_text(model.get("name")).unwrap_or_default(),
                                npm: json_text(model.get("npm")).unwrap_or_default(),
                                url: json_text(model.get("url")).unwrap_or_default(),
                                api_id: json_text(model.get("apiId")).unwrap_or_default(),
                                also: json_string_array(model.get("also")),
                                outputs: json_string_array(model.get("outputs")),
                                outputs_said: model
                                    .get("outputsSaid")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let accounts = entry
                .get("accounts")
                .and_then(Value::as_array)
                .map(|accounts| {
                    accounts
                        .iter()
                        .filter_map(|account| json_text(account.get("key")))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let mut account_models = HashMap::new();
            let mut account_plans = HashMap::new();
            if let Some(accounts) = entry.get("accounts").and_then(Value::as_array) {
                for account in accounts {
                    let Some(key) = json_text(account.get("key")) else {
                        continue;
                    };
                    let per_account = json_string_array(account.get("models"));
                    if !per_account.is_empty() {
                        account_models.insert(key.clone(), per_account);
                    }
                    if let Some(plan) = json_text(account.get("plan")) {
                        account_plans.insert(key, plan);
                    }
                }
            }
            Some(PluginProviderRow {
                id,
                spec: json_text(entry.get("spec")).unwrap_or_default(),
                name: json_text(entry.get("name")).unwrap_or_default(),
                api: json_text(entry.get("api")).unwrap_or_default(),
                npm: json_text(entry.get("npm")).unwrap_or_default(),
                models,
                accounts,
                account_models,
                single: entry
                    .get("single")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                renews: entry
                    .get("renews")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                renew_lead_ms: entry
                    .get("renewLead")
                    .and_then(|lead| {
                        lead.as_i64()
                            .or_else(|| lead.as_f64().map(|lead| lead.round() as i64))
                    })
                    .filter(|lead| *lead >= 0),
                rotating: entry
                    .get("rotating")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                deferred_tools: entry
                    .get("deferredTools")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                passthrough: entry
                    .get("passthrough")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                usage_cmd_only: entry
                    .get("usageCmdOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                actions: entry
                    .get("actions")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                account_plans,
                model_metadata,
                dynamic_model_tags: HashMap::new(),
            })
        })
        .collect()
}

fn json_text(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn json_string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .collect()
}

/// Resolve one plugin provider from the host listing.
///
/// `requested_model` only chooses the protocol: a model may run on a
/// different npm package than its provider's default.
pub async fn resolve_plugin_provider_endpoint(
    manager: &PluginManagerState,
    plugin_spec: Option<&str>,
    provider_id: &str,
    requested_model: &str,
    fallback_protocol: AiProtocol,
) -> Result<PluginProviderEndpoint, String> {
    resolve_plugin_provider_endpoint_for_account(
        manager,
        plugin_spec,
        provider_id,
        requested_model,
        fallback_protocol,
        None,
    )
    .await
}

/// Resolve one plugin provider endpoint for `account`, consulting the Bun
/// host's `load` RPC for the account's `auth.loader()` options when needed.
///
/// The loader is asked only for a signed-in account, and only when the
/// provider declares no static base URL, the host is already running, or the
/// provider belongs to an installed, enabled plugin. Static unit-test rows
/// seeded into the gateway cache have no installed record, so they never
/// start Bun just to resolve a URL.
pub async fn resolve_plugin_provider_endpoint_for_account(
    manager: &PluginManagerState,
    plugin_spec: Option<&str>,
    provider_id: &str,
    requested_model: &str,
    fallback_protocol: AiProtocol,
    account: Option<&str>,
) -> Result<PluginProviderEndpoint, String> {
    let rows = list_plugin_provider_rows(manager, false).await?;
    let row = find_plugin_provider_row(&rows, plugin_spec, provider_id)?;
    let model = endpoint_model(row, requested_model);
    let model_url = model.map(|model| model.url.as_str()).unwrap_or_default();
    let static_base_url = static_base_url(row, model);
    let (npm, target_protocol) = endpoint_npm_and_protocol(row, model, fallback_protocol);
    let (loader_account, signed_in) = loader_account_for_provider(manager, &row.id, account);
    let mut loader = None;
    if let Some(loader_account) = loader_account {
        let host = manager.host();
        let should_load_options = static_base_url.is_empty()
            || host.is_running().await
            || has_enabled_installed_plugin(manager, &row.spec);
        if should_load_options {
            let proxy = resolve_plugin_proxy(manager, &row.id, &loader_account, None).await?;
            match host
                .load_provider_options(json!({
                    "provider": row.id,
                    "account": loader_account,
                    "proxy": proxy,
                }))
                .await
            {
                Ok(value) => loader = Some(PluginLoaderOptions::from_host_value(&value)),
                Err(error) if static_base_url.is_empty() => {
                    return Err(format!(
                        "Failed to load plugin provider '{}' auth options: {error}",
                        row.id
                    ));
                }
                Err(error) => {
                    log::warn!(
                        "Failed to load plugin provider '{}' auth options; using the static API base URL: {error}",
                        row.id
                    );
                }
            }
        }
    }
    let base_url = resolve_plugin_base_url(
        &row.id,
        &row.api,
        model_url,
        target_protocol,
        loader.as_ref(),
        signed_in,
    )?;
    Ok(build_endpoint(row, model, base_url, npm, target_protocol))
}

/// Whether an installed, enabled plugin record provides `plugin_spec`.
fn has_enabled_installed_plugin(manager: &PluginManagerState, plugin_spec: &str) -> bool {
    let plugin_spec = plugin_spec.trim();
    if plugin_spec.is_empty() {
        return false;
    }
    store::list_installed_plugins(manager.db())
        .map(|records| {
            records
                .iter()
                .any(|record| record.spec == plugin_spec && record.enabled)
        })
        .unwrap_or(false)
}

/// Pick the enabled, signed-in account whose loader supplies the endpoint
/// base URL. Only accounts selectable by the gateway count as signed in: a
/// disabled account must never supply a base URL or trigger a loader RPC.
fn loader_account_for_provider(
    manager: &PluginManagerState,
    provider_id: &str,
    requested_account: Option<&str>,
) -> (Option<String>, bool) {
    let enabled = enabled_accounts(manager, provider_id).unwrap_or_default();
    if let Some(account) = requested_account
        .map(str::trim)
        .filter(|account| !account.is_empty())
        .filter(|account| enabled.iter().any(|candidate| candidate == account))
    {
        return (Some(account.to_string()), true);
    }
    match enabled.first() {
        Some(account) => (Some(account.clone()), true),
        None => (None, false),
    }
}

fn endpoint_model<'a>(
    row: &'a PluginProviderRow,
    requested_model: &str,
) -> Option<&'a PluginModelInfo> {
    // Exact public id first. `upstream_model_id` is the vendor's own id, so a
    // second lookup by `api_id` must still find the model's own URL and npm
    // instead of falling back to the channel defaults.
    row.models
        .iter()
        .find(|model| model.id == requested_model)
        .or_else(|| {
            row.models
                .iter()
                .find(|model| !model.api_id.is_empty() && model.api_id == requested_model)
        })
}

fn static_base_url(row: &PluginProviderRow, model: Option<&PluginModelInfo>) -> String {
    // A model may be served on a different API base than its provider, and
    // the host reports that as `model.url`.
    model
        .map(|model| model.url.trim())
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| row.api.trim())
        .trim_end_matches('/')
        .to_string()
}

fn endpoint_npm_and_protocol(
    row: &PluginProviderRow,
    model: Option<&PluginModelInfo>,
    fallback_protocol: AiProtocol,
) -> (String, AiProtocol) {
    let npm = model
        .map(|model| model.npm.clone())
        .filter(|npm| !npm.trim().is_empty())
        .unwrap_or_else(|| row.npm.clone());
    let target_protocol = npm_to_ai_protocol(&npm).unwrap_or(fallback_protocol);
    (npm, target_protocol)
}

fn build_endpoint(
    row: &PluginProviderRow,
    model: Option<&PluginModelInfo>,
    base_url: String,
    npm: String,
    target_protocol: AiProtocol,
) -> PluginProviderEndpoint {
    // A model may be public under one id while the vendor serves it under
    // another (`api.id`); the gateway must send the vendor's id upstream.
    let upstream_model_id = model.and_then(|model| {
        let api_id = model.api_id.trim();
        (!api_id.is_empty() && api_id != model.id).then(|| api_id.to_string())
    });
    PluginProviderEndpoint {
        provider_id: row.id.clone(),
        plugin_spec: row.spec.clone(),
        provider_name: row.name.clone(),
        base_url,
        npm,
        target_protocol,
        upstream_model_id,
        models: row.models.clone(),
    }
}

#[cfg(test)]
fn endpoint_from_row(
    row: &PluginProviderRow,
    requested_model: &str,
    fallback_protocol: AiProtocol,
) -> Result<PluginProviderEndpoint, String> {
    let model = endpoint_model(row, requested_model);
    let base_url = static_base_url(row, model);
    if base_url.is_empty() {
        return Err(format!(
            "Plugin provider '{}' does not declare an API base URL",
            row.id
        ));
    }
    let (npm, target_protocol) = endpoint_npm_and_protocol(row, model, fallback_protocol);
    Ok(build_endpoint(row, model, base_url, npm, target_protocol))
}

/// Find one provider row. A non-empty plugin spec is authoritative: when that
/// plugin does not expose the provider the call fails rather than silently
/// using another plugin's provider with the same id.
pub fn find_plugin_provider_row<'a>(
    rows: &'a [PluginProviderRow],
    plugin_spec: Option<&str>,
    provider_id: &str,
) -> Result<&'a PluginProviderRow, String> {
    let plugin_spec = plugin_spec
        .map(str::trim)
        .filter(|plugin_spec| !plugin_spec.is_empty());
    rows.iter()
        .find(|row| {
            row.id == provider_id && plugin_spec.is_none_or(|plugin_spec| row.spec == plugin_spec)
        })
        .ok_or_else(|| match plugin_spec {
            Some(plugin_spec) => {
                format!("Plugin provider '{provider_id}' is not offered by plugin '{plugin_spec}'")
            }
            None => {
                format!("Plugin provider '{provider_id}' is not offered by any installed plugin")
            }
        })
}

/// The models a coding CLI may be offered: chat-capable ones only, and for a
/// single-account channel narrowed to that account's own list when the
/// plugin lists models per account.
pub fn models_for_cli(
    row: &PluginProviderRow,
    strategy: PluginAccountStrategy,
    pinned_account: Option<&str>,
) -> Vec<PluginModelInfo> {
    let mut models = row
        .models
        .iter()
        .filter(|model| model_supports_chat(model))
        .cloned()
        .collect::<Vec<_>>();
    if strategy == PluginAccountStrategy::Single {
        if let Some(allowed) = account_model_ids(row, pinned_account) {
            models.retain(|model| allowed.iter().any(|id| id == &model.id));
        }
    }
    models
}

/// The model ids the single selected account serves, when the plugin lists
/// them. `pinned_account` wins; otherwise the first listed account that has
/// its own list is used, mirroring the host's single-account order.
fn account_model_ids<'a>(
    row: &'a PluginProviderRow,
    pinned_account: Option<&str>,
) -> Option<&'a Vec<String>> {
    if let Some(pinned) = pinned_account {
        // The pinned account is the one that will serve requests: when the
        // plugin gives it no list of its own, the provider's union is right.
        return row.account_models.get(pinned);
    }
    row.accounts
        .iter()
        .find_map(|key| row.account_models.get(key))
}

/// Every signed-in account, read from `plugin-auth.json` plus the SQLite
/// account metadata. This never starts the Bun host, so callers on the model
/// catalog path can inspect account state without paying for a runtime.
pub fn list_account_summaries(
    manager: &PluginManagerState,
) -> Result<Vec<PluginAccountSummary>, String> {
    list_accounts(manager.db(), manager.paths())
}

/// The enabled account keys of one plugin provider, in display order.
pub fn enabled_accounts(
    manager: &PluginManagerState,
    provider_id: &str,
) -> Result<Vec<String>, String> {
    let mut accounts = list_accounts(manager.db(), manager.paths())?
        .into_iter()
        .filter(|account| account.provider == provider_id && account.enabled)
        .collect::<Vec<_>>();
    accounts.sort_by(|left, right| {
        left.sort_index
            .cmp(&right.sort_index)
            .then_with(|| left.account.cmp(&right.account))
    });
    Ok(accounts
        .into_iter()
        .map(|account| account.account)
        .collect())
}

/// The channel-level scheduling mode of one plugin provider.
///
/// `Single` channels never consult it: their pinned account stays authoritative.
pub fn provider_account_schedule(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
) -> ChannelScheduleStrategy {
    if reference.account_strategy != PluginAccountStrategy::AutoRotate {
        return ChannelScheduleStrategy::RoundRobin;
    }
    store::resolve_provider_account_strategy(manager.db(), &reference.provider_id)
        .map(|strategy| ChannelScheduleStrategy::from_name_or_default(&strategy))
        .unwrap_or_default()
}

/// Pick the account one request will start on.
pub fn select_plugin_account(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
) -> String {
    select_plugin_account_with_session(manager, reference, None)
}

/// Pick the account one request will start on, honoring the provider's
/// configured scheduling mode and (for `sticky`) the request's session.
pub fn select_plugin_account_with_session(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
    session_key: Option<&str>,
) -> String {
    let candidates = enabled_accounts(manager, &reference.provider_id).unwrap_or_default();
    // An explicitly pinned Single account is authoritative: the caller (a
    // Magpie root request naming `X-Magpie-Account`) chose it, so a stale
    // quota snapshot must not silently move the request to another account.
    if reference.account_strategy == PluginAccountStrategy::Single {
        if let Some(pinned) = reference.account_key.as_deref() {
            if candidates.iter().any(|candidate| candidate == pinned) {
                return pinned.to_string();
            }
        }
    }
    let selectable = preferred_account_candidates(
        manager.db(),
        &reference.provider_id,
        &candidates,
        chrono::Utc::now(),
    );
    manager.gateway().accounts.select_with_session(
        &reference.provider_id,
        reference.account_strategy,
        reference.account_key.as_deref(),
        provider_account_schedule(manager, reference),
        session_key,
        &selectable,
    )
}

/// Send one upstream request through the plugin host.
///
/// Credentials never leave the host: the gateway passes no auth header, the
/// host injects the signed-in account's own key. `headers` are the request
/// headers the gateway already decided to forward.
#[allow(clippy::too_many_arguments)]
pub async fn send_via_plugin_host(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
    npm: &str,
    upstream_model_id: &str,
    url: &str,
    method: &str,
    headers: &HeaderMap,
    body: &[u8],
    proxy: Option<&str>,
    initial_account: &str,
) -> Result<PluginFetchReply, String> {
    send_via_plugin_host_with_capture(
        manager,
        reference,
        npm,
        upstream_model_id,
        url,
        method,
        headers,
        body,
        proxy,
        initial_account,
        None,
    )
    .await
}

/// Send one upstream request and, when `capture` asks for it, also return the
/// request the plugin really made to the vendor.
#[allow(clippy::too_many_arguments)]
pub async fn send_via_plugin_host_with_capture(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
    npm: &str,
    upstream_model_id: &str,
    url: &str,
    method: &str,
    headers: &HeaderMap,
    body: &[u8],
    proxy: Option<&str>,
    initial_account: &str,
    capture: Option<PluginRequestCapture>,
) -> Result<PluginFetchReply, String> {
    send_via_plugin_host_with_account_check(
        manager,
        reference,
        npm,
        upstream_model_id,
        url,
        method,
        headers,
        body,
        proxy,
        initial_account,
        None,
        capture,
        |_account| std::future::ready(true),
    )
    .await
}

/// Send one upstream request while letting the caller veto account switches.
///
/// `allow_account` is consulted for every candidate the 401/429 rotation
/// would move to; `false` removes that account from this attempt's pool and
/// the search continues with the next one. This is how `onAccount` skips an
/// account that only becomes the next candidate after the first try failed.
/// The initial account is chosen by the caller and is not re-checked here.
#[allow(clippy::too_many_arguments)]
pub async fn send_via_plugin_host_with_account_check<F, Fut>(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
    npm: &str,
    upstream_model_id: &str,
    url: &str,
    method: &str,
    headers: &HeaderMap,
    body: &[u8],
    proxy: Option<&str>,
    initial_account: &str,
    session_key: Option<&str>,
    capture: Option<PluginRequestCapture>,
    mut allow_account: F,
) -> Result<PluginFetchReply, String>
where
    F: FnMut(String) -> Fut + Send,
    Fut: Future<Output = bool> + Send,
{
    let capture = capture.filter(|capture| capture.headers || capture.body);
    let schedule = provider_account_schedule(manager, reference);
    let candidates = enabled_accounts(manager, &reference.provider_id)?;
    // Rotation prefers accounts whose cached quota is not used up; a fresh
    // snapshot is not required — the persisted one is the conservative guess
    // until the next `usage` call replaces it.
    let selectable = preferred_account_candidates(
        manager.db(),
        &reference.provider_id,
        &candidates,
        chrono::Utc::now(),
    );
    let mut account = initial_account.to_string();
    let mut switches_left = if reference.account_strategy == PluginAccountStrategy::AutoRotate {
        candidates.len().clamp(1, MAX_ACCOUNT_SWITCHES)
    } else {
        0
    };
    let mut reloaded = false;
    let session = session_from_headers(headers);

    loop {
        let resolved_proxy =
            resolve_plugin_proxy(manager, &reference.provider_id, &account, proxy).await?;
        let mut params = json!({
            "provider": reference.provider_id,
            "account": account,
            "model": upstream_model_id,
            "npm": npm,
            "url": url,
            "method": method,
            "headers": header_map_to_json(headers),
            "body": base64::engine::general_purpose::STANDARD.encode(body),
            "proxy": resolved_proxy,
        });
        if let Some(object) = params.as_object_mut() {
            if let Some(capture) = capture_request_json(capture.as_ref()) {
                object.insert("captureRequest".to_string(), capture);
            }
            if let Some(session) = session {
                object.insert("session".to_string(), Value::String(session.to_string()));
            }
        }
        let response = manager.host().fetch(params).await?;

        if response.status == 401 {
            let sign_in = header_value(&response.headers, "x-magpie-sign-in");
            if sign_in.is_some_and(|said| said.eq_ignore_ascii_case("expired")) {
                // The host already judged this account's sign-in dead. Do not
                // retry it: park it briefly and, in rotation mode, move on to
                // another account.
                manager.gateway().accounts.mark_rate_limited_for(
                    &reference.provider_id,
                    &account,
                    EXPIRED_SIGN_IN_COOLDOWN,
                );
                notify_sign_in_expired(manager, reference, &account);
                if reference.account_strategy == PluginAccountStrategy::AutoRotate
                    && switches_left > 0
                {
                    switches_left -= 1;
                    if let Some(next) = select_allowed_account(
                        manager,
                        reference,
                        schedule,
                        session_key,
                        &selectable,
                        &account,
                        &mut allow_account,
                    )
                    .await
                    {
                        drop(response.body);
                        account = next;
                        continue;
                    }
                }
            } else if !reloaded {
                // The account was renewed on disk after the host cached it.
                // Clearing this account's loader/auth cache makes the host
                // re-read `plugin-auth.json` on the retry; the whole Bun
                // process must keep running.
                reloaded = true;
                drop(response.body);
                if let Err(error) = manager
                    .host()
                    .reload_account(&reference.provider_id, Some(&account))
                    .await
                {
                    log::debug!("reloading plugin account '{account}' after a 401 failed: {error}");
                }
                continue;
            }
        }

        if response.status == 429
            && reference.account_strategy == PluginAccountStrategy::AutoRotate
            && switches_left > 0
        {
            let cooldown = parse_retry_after(&response.headers, SystemTime::now())
                .unwrap_or(RATE_LIMIT_COOLDOWN);
            manager.gateway().accounts.mark_rate_limited_for(
                &reference.provider_id,
                &account,
                cooldown,
            );
            switches_left -= 1;
            if let Some(next) = select_allowed_account(
                manager,
                reference,
                schedule,
                session_key,
                &selectable,
                &account,
                &mut allow_account,
            )
            .await
            {
                drop(response.body);
                account = next;
                continue;
            }
            // Every account is cooling down (or vetoed); the caller keeps this
            // 429 instead of paying for another request.
        }

        manager
            .gateway()
            .clear_sign_in_notified(&reference.provider_id, &account);
        if response.status < 400 {
            manager.gateway().accounts.record_success(
                &reference.provider_id,
                schedule,
                session_key,
                &account,
            );
        }
        return Ok(PluginFetchReply {
            status: response.status,
            headers: plugin_headers(&response.headers),
            body: Box::pin(
                response
                    .body
                    .map(|chunk| chunk.map(|bytes: Bytes| bytes.to_vec())),
            ),
            wire_request: response.wire_request,
        });
    }
}

/// Pick the next account the rotation may move to.
///
/// Candidates the caller vetoes (an `onAccount` middleware returned
/// `{ skip: true }`) are removed from this attempt's pool, and the search
/// continues until one is accepted or none is left. `None` means "keep the
/// current reply": every remaining candidate is cooling down or vetoed.
#[allow(clippy::too_many_arguments)]
async fn select_allowed_account<F, Fut>(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
    schedule: ChannelScheduleStrategy,
    session_key: Option<&str>,
    candidates: &[String],
    current: &str,
    allow_account: &mut F,
) -> Option<String>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = bool>,
{
    let mut pool: Vec<String> = candidates
        .iter()
        .filter(|candidate| candidate.as_str() != current)
        .cloned()
        .collect();
    while !pool.is_empty() {
        let next = manager.gateway().accounts.select_with_session(
            &reference.provider_id,
            reference.account_strategy,
            reference.account_key.as_deref(),
            schedule,
            session_key,
            &pool,
        );
        if !pool.iter().any(|account| account == &next) {
            // `select` fell back to the provider key, which is not a stored
            // account: there is nothing left to try.
            return None;
        }
        if allow_account(next.clone()).await {
            return Some(next);
        }
        pool.retain(|account| account != &next);
    }
    None
}

/// Announce `state: "signed-out"` for one account, at most once until a later
/// request of the same account succeeds. The event carries only identifiers,
/// never a token or credential.
fn notify_sign_in_expired(
    manager: &PluginManagerState,
    reference: &PluginProviderRef,
    account: &str,
) {
    if !manager.host().has_enabled_gateway_hooks() {
        return;
    }
    if !manager
        .gateway()
        .mark_sign_in_notified(&reference.provider_id, account)
    {
        return;
    }
    let provider_name = manager
        .gateway()
        .cached_provider_rows()
        .iter()
        .find(|row| row.id == reference.provider_id)
        .map(|row| row.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| reference.provider_id.clone());
    let event = json!({
        "provider": reference.provider_id,
        "providerName": provider_name,
        "account": account,
        "state": "signed-out",
    });
    let host = manager.host().clone();
    tokio::spawn(async move { host.gateway_request_sign_in(event).await });
}

/// The `Retry-After` of a plugin reply, as a cooldown. Accepts decimal
/// seconds and an HTTP-date, and clamps to 5s..=1h.
pub fn parse_retry_after(headers: &[(String, String)], now: SystemTime) -> Option<Duration> {
    parse_retry_after_header(header_value(headers, "retry-after"), now)
}

/// A single `Retry-After` value as a clamped cooldown. Shared with the custom
/// channel key rotation, which reads the header from a `reqwest` response.
pub fn parse_retry_after_header(value: Option<&str>, now: SystemTime) -> Option<Duration> {
    parse_retry_after_header_with_bounds(value, now, RETRY_AFTER_MIN, RETRY_AFTER_MAX)
}

/// Same parser with caller-chosen clamps. The gateway's 429 wait uses
/// `1s..=1h` so a test can exercise a one-second `Retry-After` without waiting
/// for the five-second account-cooldown floor. `Retry-After` stays optional:
/// malformed values return `None` so callers fall back to their own backoff.
pub fn parse_retry_after_header_with_bounds(
    value: Option<&str>,
    now: SystemTime,
    min: Duration,
    max: Duration,
) -> Option<Duration> {
    let raw = value.map(str::trim).filter(|value| !value.is_empty())?;
    let duration = if let Ok(seconds) = raw.parse::<u64>() {
        Duration::from_secs(seconds)
    } else {
        let at = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
        let now = chrono::DateTime::<chrono::Utc>::from(now);
        Duration::from_secs(at.signed_duration_since(now).num_seconds().max(0) as u64)
    };
    Some(duration.clamp(min, max))
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// A session identifier the host may hand to `chat.headers` hooks. Only
/// well-known session headers are read; nothing else from the request is
/// forwarded as a session.
fn session_from_headers(headers: &HeaderMap) -> Option<&str> {
    const SESSION_HEADERS: [&str; 4] = [
        "x-magpie-session",
        "x-claude-code-session-id",
        "x-session-id",
        "session_id",
    ];
    SESSION_HEADERS.iter().find_map(|name| {
        headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    })
}

/// Request headers forwarded to the host. Inbound placeholder credentials are
/// dropped: the host injects the signed-in account's real key itself, and a
/// stale gateway placeholder must never overwrite it. `x-magpie-account` and
/// the process-local `x-ai-toolbox-host-token` are gateway directives, never
/// upstream headers, so plugin code must not see them either.
fn header_map_to_json(headers: &HeaderMap) -> Value {
    let mut object = JsonMap::new();
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "authorization"
                | "x-api-key"
                | "x-goog-api-key"
                | "x-magpie-account"
                | "x-ai-toolbox-host-token"
        ) {
            continue;
        }
        let Ok(text) = value.to_str() else {
            continue;
        };
        object.insert(lower, Value::String(text.to_string()));
    }
    Value::Object(object)
}

/// The `captureRequest` param sent to the host, or `None` when even the
/// capture itself is off (both switches false).
fn capture_request_json(capture: Option<&PluginRequestCapture>) -> Option<Value> {
    let capture = capture.filter(|capture| capture.headers || capture.body)?;
    Some(json!({
        "headers": capture.headers,
        "body": capture.body,
        "maxBodyBytes": capture.max_body_bytes,
    }))
}

/// Host reply headers as a `HeaderMap`, dropping framing headers the gateway
/// rewrites itself. Bun has already decoded any content encoding.
fn plugin_headers(pairs: &[(String, String)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        let lower = name.trim().to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "content-length"
                | "content-encoding"
                | "transfer-encoding"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
        ) {
            continue;
        }
        let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(lower.as_bytes()),
            HeaderValue::from_str(value),
        ) else {
            continue;
        };
        headers.insert(name, value);
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npm_packages_map_to_wire_protocols() {
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/anthropic"),
            Some(AiProtocol::AnthropicMessages)
        );
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/openai"),
            Some(AiProtocol::OpenAiResponses)
        );
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/openai-compatible"),
            Some(AiProtocol::OpenAiChat)
        );
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/google-vertex"),
            Some(AiProtocol::GeminiNative)
        );
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/azure"),
            Some(AiProtocol::OpenAiResponses)
        );
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/google-vertex/anthropic"),
            Some(AiProtocol::AnthropicMessages)
        );
        assert_eq!(
            npm_to_ai_protocol("@ai-sdk/github-copilot"),
            Some(AiProtocol::OpenAiChat)
        );
        assert_eq!(npm_to_ai_protocol("@ai-sdk/unknown"), None);
    }

    #[test]
    fn a_capture_request_is_only_sent_when_asked_for() {
        assert!(capture_request_json(None).is_none());
        assert!(capture_request_json(Some(&PluginRequestCapture::default())).is_none());

        let value = capture_request_json(Some(&PluginRequestCapture {
            headers: true,
            body: false,
            max_body_bytes: 4096,
        }))
        .expect("capture params");
        assert_eq!(value["headers"], true);
        assert_eq!(value["body"], false);
        assert_eq!(value["maxBodyBytes"], 4096);
    }

    #[test]
    fn inbound_placeholder_credentials_never_reach_the_host() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("Bearer gateway"));
        headers.insert("X-Api-Key", HeaderValue::from_static("placeholder"));
        headers.insert(
            "x-goog-api-key",
            HeaderValue::from_static("gemini-placeholder"),
        );
        headers.insert(
            "x-ai-toolbox-host-token",
            HeaderValue::from_static("process-local"),
        );
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));

        let value = header_map_to_json(&headers);
        assert!(value.get("authorization").is_none());
        assert!(value.get("x-api-key").is_none());
        assert!(value.get("x-goog-api-key").is_none());
        assert!(value.get("x-ai-toolbox-host-token").is_none());
        assert_eq!(value["anthropic-version"], "2023-06-01");
    }

    #[test]
    fn a_pinned_plugin_spec_never_falls_back_to_another_plugin() {
        let rows = vec![
            PluginProviderRow {
                id: "demo".to_string(),
                spec: "plugin-a".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "demo".to_string(),
                spec: "plugin-b".to_string(),
                ..PluginProviderRow::default()
            },
        ];
        let exact = find_plugin_provider_row(&rows, Some("plugin-b"), "demo").unwrap();
        assert_eq!(exact.spec, "plugin-b");

        let error = find_plugin_provider_row(&rows, Some("missing"), "demo").unwrap_err();
        assert!(error.contains("missing"), "{error}");

        // An empty spec still means "any plugin".
        let any = find_plugin_provider_row(&rows, Some("  "), "demo").unwrap();
        assert_eq!(any.spec, "plugin-a");
    }

    fn candidates() -> Vec<String> {
        vec![
            "demo".to_string(),
            "demo#2".to_string(),
            "demo#3".to_string(),
        ]
    }

    #[test]
    fn auto_rotate_walks_accounts_in_order() {
        let router = PluginAccountRouter::new();
        let accounts = candidates();
        let first = router.select("demo", PluginAccountStrategy::AutoRotate, None, &accounts);
        let second = router.select("demo", PluginAccountStrategy::AutoRotate, None, &accounts);
        let third = router.select("demo", PluginAccountStrategy::AutoRotate, None, &accounts);
        let fourth = router.select("demo", PluginAccountStrategy::AutoRotate, None, &accounts);
        assert_eq!(first, "demo");
        assert_eq!(second, "demo#2");
        assert_eq!(third, "demo#3");
        assert_eq!(fourth, "demo");
    }

    #[test]
    fn auto_rotate_skips_cooling_accounts() {
        let router = PluginAccountRouter::new();
        let accounts = candidates();
        router.mark_rate_limited("demo", "demo");
        let selected = router.select("demo", PluginAccountStrategy::AutoRotate, None, &accounts);
        assert_eq!(selected, "demo#2");
        assert_eq!(router.cooling_down("demo"), vec!["demo".to_string()]);
    }

    #[test]
    fn auto_rotate_falls_back_to_the_soonest_account() {
        let router = PluginAccountRouter::new();
        let accounts = candidates();
        for account in &accounts {
            router.mark_rate_limited("demo", account);
        }
        let selected = router.select("demo", PluginAccountStrategy::AutoRotate, None, &accounts);
        assert!(accounts.contains(&selected));
    }

    fn quota_now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-11-28T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn quota_windows_mark_only_full_unreset_accounts() {
        let now = quota_now();
        // `used` is a percentage: 100% is exhausted even without a limit.
        assert!(is_quota_exhausted(
            &json!({ "windows": [{ "used": 100 }] }),
            now
        ));
        assert!(is_quota_exhausted(
            &json!({ "windows": [{ "used": 120 }] }),
            now
        ));
        // `limit` is the window's own amount, never `used`'s denominator:
        // 50% of 10 credits still has half its allowance left.
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 50, "limit": 10 }] }),
            now
        ));
        // Full and not reset yet.
        assert!(is_quota_exhausted(
            &json!({ "windows": [{ "used": 100, "resetsAt": "2026-11-29T00:00:00Z" }] }),
            now
        ));
        // The reset moment already passed: the snapshot is stale.
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 100, "resetsAt": "2026-11-27T00:00:00Z" }] }),
            now
        ));
        // An unreadable reset is not evidence either.
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 100, "resetsAt": "soon" }] }),
            now
        ));
        // `aside` windows never stop the account, even at 100%.
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 100, "aside": true }] }),
            now
        ));
        assert!(is_quota_exhausted(
            &json!({ "windows": [{ "used": 100, "aside": false }] }),
            now
        ));
        // Room left.
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 99 }] }),
            now
        ));
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 99, "limit": 100 }] }),
            now
        ));
    }

    #[test]
    fn quota_balances_apply_only_without_windows() {
        let now = quota_now();
        assert!(is_quota_exhausted(&json!({ "balance": 0 }), now));
        assert!(is_quota_exhausted(&json!({ "balance": -3.5 }), now));
        assert!(is_quota_exhausted(&json!({ "balance": "0" }), now));
        assert!(is_quota_exhausted(&json!({ "balance": "$0" }), now));
        assert!(is_quota_exhausted(&json!({ "balance": "$0.00" }), now));
        assert!(!is_quota_exhausted(&json!({ "balance": 1.5 }), now));
        assert!(!is_quota_exhausted(&json!({ "balance": "$1.00" }), now));
        // Empty windows are no valid windows, so the balance decides.
        assert!(is_quota_exhausted(
            &json!({ "windows": [], "balance": 0 }),
            now
        ));
        // A non-empty window list always wins over the balance.
        assert!(!is_quota_exhausted(
            &json!({ "windows": [{ "used": 1, "limit": 100 }], "balance": 0 }),
            now
        ));
    }

    #[test]
    fn quota_shapes_that_are_not_objects_are_ignored() {
        let now = quota_now();
        assert!(!is_quota_exhausted(&json!({}), now));
        assert!(!is_quota_exhausted(&json!(null), now));
        assert!(!is_quota_exhausted(&json!("0"), now));
        assert!(!is_quota_exhausted(&json!([{ "used": 100 }]), now));
    }

    #[tokio::test]
    async fn quota_exhausted_accounts_are_rotated_out() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().to_path_buf());
        manager.paths().ensure_dirs().unwrap();
        std::fs::write(
            manager.paths().auth_path(),
            json!({
                "demo": { "type": "oauth", "access": "one" },
                "demo#2": { "type": "oauth", "access": "two" },
            })
            .to_string(),
        )
        .unwrap();
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "demo".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "demo".to_string(),
                quota: json!({
                    "windows": [{ "used": 100, "limit": 100, "resetsAt": "2999-01-01T00:00:00Z" }],
                }),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();

        let reference = PluginProviderRef {
            plugin_spec: "demo-plugin".to_string(),
            provider_id: "demo".to_string(),
            account_key: None,
            account_strategy: PluginAccountStrategy::AutoRotate,
        };
        // The exhausted account is never selected while a healthy one exists,
        // even across the round-robin cursor.
        for _ in 0..4 {
            assert_eq!(select_plugin_account(&manager, &reference), "demo#2");
        }

        // With only the exhausted account left, it is still attempted rather
        // than failing locally.
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "demo#2".to_string(),
                plugin_id: "demo-plugin".to_string(),
                enabled: false,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        assert_eq!(select_plugin_account(&manager, &reference), "demo");
    }

    #[tokio::test]
    async fn account_switches_honor_the_allow_callback() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        let reference = PluginProviderRef {
            plugin_spec: "demo-plugin".to_string(),
            provider_id: "demo".to_string(),
            account_key: None,
            account_strategy: PluginAccountStrategy::AutoRotate,
        };
        let accounts = candidates();

        // The plugin vetoes `demo#2`, so the rotation moves on to `demo#3`.
        let mut veto_second = |account: String| async move { account != "demo#2" };
        let picked = select_allowed_account(
            &manager,
            &reference,
            ChannelScheduleStrategy::RoundRobin,
            None,
            &accounts,
            "demo",
            &mut veto_second,
        )
        .await;
        assert_eq!(picked.as_deref(), Some("demo#3"));

        // Every candidate vetoed: the caller keeps its current reply.
        let mut veto_all = |_account: String| async move { false };
        assert_eq!(
            select_allowed_account(
                &manager,
                &reference,
                ChannelScheduleStrategy::RoundRobin,
                None,
                &accounts,
                "demo",
                &mut veto_all,
            )
            .await,
            None
        );
    }

    fn select_scheduled(
        router: &PluginAccountRouter,
        schedule: ChannelScheduleStrategy,
        session_key: Option<&str>,
    ) -> String {
        router.select_with_session(
            "demo",
            PluginAccountStrategy::AutoRotate,
            None,
            schedule,
            session_key,
            &candidates(),
        )
    }

    #[test]
    fn sticky_schedule_pins_a_session_until_its_slot_cools() {
        let router = PluginAccountRouter::new();
        let first = select_scheduled(&router, ChannelScheduleStrategy::Sticky, Some("session-1"));
        assert!(candidates().contains(&first));
        for _ in 0..5 {
            assert_eq!(
                select_scheduled(&router, ChannelScheduleStrategy::Sticky, Some("session-1")),
                first
            );
        }

        // A cooling pinned slot is replaced and the session rebinds, even after
        // the original slot recovers.
        router.mark_rate_limited("demo", &first);
        let rebound = select_scheduled(&router, ChannelScheduleStrategy::Sticky, Some("session-1"));
        assert_ne!(rebound, first);
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Sticky, Some("session-1")),
            rebound
        );
    }

    #[test]
    fn random_schedule_varies_between_requests() {
        let router = PluginAccountRouter::new();
        let mut seen = HashSet::new();
        for _ in 0..64 {
            seen.insert(select_scheduled(
                &router,
                ChannelScheduleStrategy::Random,
                None,
            ));
        }
        assert_eq!(seen.len(), candidates().len());
    }

    #[test]
    fn priority_schedule_takes_the_first_available_in_order() {
        let router = PluginAccountRouter::new();
        for _ in 0..2 {
            assert_eq!(
                select_scheduled(&router, ChannelScheduleStrategy::Priority, None),
                "demo"
            );
        }
        router.mark_rate_limited("demo", "demo");
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Priority, None),
            "demo#2"
        );
        router.mark_rate_limited("demo", "demo#2");
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Priority, None),
            "demo#3"
        );
    }

    #[test]
    fn fixed_schedule_holds_its_slot_until_it_cools() {
        let router = PluginAccountRouter::new();
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Fixed, None),
            "demo"
        );
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Fixed, None),
            "demo"
        );
        router.mark_rate_limited("demo", "demo");
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Fixed, None),
            "demo#2"
        );
        router.mark_rate_limited_for("demo", "demo", Duration::ZERO);
        assert_eq!(
            select_scheduled(&router, ChannelScheduleStrategy::Fixed, None),
            "demo#2",
            "a recovered earlier slot must not pull the cursor back"
        );
    }

    #[test]
    fn round_robin_on_success_advances_only_after_a_successful_request() {
        let router = PluginAccountRouter::new();
        let schedule = ChannelScheduleStrategy::RoundRobinOnSuccess;
        assert_eq!(select_scheduled(&router, schedule, None), "demo");
        assert_eq!(select_scheduled(&router, schedule, None), "demo");
        router.record_success("demo", schedule, None, "demo");
        assert_eq!(select_scheduled(&router, schedule, None), "demo#2");
        router.record_success("demo", schedule, None, "demo#2");
        assert_eq!(select_scheduled(&router, schedule, None), "demo#3");
    }

    #[test]
    fn every_schedule_falls_back_to_the_soonest_recovery_when_all_cool() {
        let router = PluginAccountRouter::new();
        router.mark_rate_limited_for("demo", "demo", Duration::from_secs(10));
        router.mark_rate_limited_for("demo", "demo#2", Duration::from_secs(20));
        router.mark_rate_limited_for("demo", "demo#3", Duration::from_secs(30));
        for schedule in [
            ChannelScheduleStrategy::Sticky,
            ChannelScheduleStrategy::Random,
            ChannelScheduleStrategy::RoundRobin,
            ChannelScheduleStrategy::RoundRobinOnSuccess,
            ChannelScheduleStrategy::Priority,
            ChannelScheduleStrategy::Fixed,
        ] {
            assert_eq!(
                select_scheduled(&router, schedule, Some("session-1")),
                "demo",
                "{schedule:?} must fall back to the soonest recovery"
            );
        }
    }

    #[test]
    fn single_strategy_ignores_the_channel_schedule_and_keeps_its_pin() {
        let router = PluginAccountRouter::new();
        let accounts = candidates();
        for schedule in [
            ChannelScheduleStrategy::Sticky,
            ChannelScheduleStrategy::Random,
            ChannelScheduleStrategy::RoundRobin,
            ChannelScheduleStrategy::RoundRobinOnSuccess,
            ChannelScheduleStrategy::Priority,
            ChannelScheduleStrategy::Fixed,
        ] {
            assert_eq!(
                router.select_with_session(
                    "demo",
                    PluginAccountStrategy::Single,
                    Some("demo#3"),
                    schedule,
                    Some("session-1"),
                    &accounts,
                ),
                "demo#3"
            );
            // A missing pinned key still falls back to the first account.
            assert_eq!(
                router.select_with_session(
                    "demo",
                    PluginAccountStrategy::Single,
                    Some("missing"),
                    schedule,
                    Some("session-1"),
                    &accounts,
                ),
                "demo"
            );
        }
    }

    #[test]
    fn raw_provider_listing_cache_clears_with_the_provider_cache() {
        let state = PluginGatewayState::new();
        let listing = json!([{ "id": "demo", "models": [] }]);
        let generation = state.provider_listing_generation();
        assert!(state.store_raw_provider_listing_if_current(listing.clone(), generation));
        assert_eq!(state.cached_raw_provider_listing(), Some(listing));

        state.clear_provider_cache();
        assert_eq!(state.cached_raw_provider_listing(), None);
    }

    #[test]
    fn stale_raw_listing_cannot_repopulate_a_cleared_cache() {
        let state = PluginGatewayState::new();
        let listing = json!([{ "id": "demo", "models": [] }]);

        // A probe that captured the generation before the clear must not write
        // its stale reply back.
        let stale_generation = state.provider_listing_generation();
        state.clear_provider_cache();
        assert!(!state.store_raw_provider_listing_if_current(listing.clone(), stale_generation));
        assert_eq!(state.cached_raw_provider_listing(), None);

        // A probe that captured the post-clear generation may write.
        let fresh_generation = state.provider_listing_generation();
        assert!(state.store_raw_provider_listing_if_current(listing.clone(), fresh_generation));
        assert_eq!(state.cached_raw_provider_listing(), Some(listing));
    }

    #[test]
    fn raw_provider_listing_write_refreshes_the_parsed_provider_rows() {
        let state = PluginGatewayState::new();
        let listing = json!([
            {
                "id": "demo",
                "spec": "demo-plugin@1.0.0",
                "name": "Demo Provider",
                "api": "https://demo.example/v1",
                "npm": "@ai-sdk/openai-compatible",
                "models": [
                    { "id": "vendor-model", "apiId": "vendor-api" }
                ]
            }
        ]);
        let generation = state.provider_listing_generation();
        assert!(state.store_raw_provider_listing_if_current(listing.clone(), generation));
        assert_eq!(state.cached_raw_provider_listing(), Some(listing));

        let rows = state.cached_provider_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "demo");
        assert_eq!(rows[0].spec, "demo-plugin@1.0.0");
        assert_eq!(rows[0].name, "Demo Provider");
        assert_eq!(rows[0].api, "https://demo.example/v1");
        assert_eq!(rows[0].models.len(), 1);
        assert_eq!(rows[0].models[0].id, "vendor-model");
        assert_eq!(rows[0].models[0].api_id, "vendor-api");
    }

    #[test]
    fn stale_raw_listing_cannot_overwrite_existing_raw_or_parsed_caches() {
        let state = PluginGatewayState::new();
        let stale_generation = state.provider_listing_generation();
        state.clear_provider_cache();

        let fresh_listing = json!([
            {
                "id": "fresh",
                "models": [{ "id": "fresh-model" }]
            }
        ]);
        let fresh_generation = state.provider_listing_generation();
        assert!(state.store_raw_provider_listing_if_current(fresh_listing.clone(), fresh_generation));
        assert_eq!(state.cached_raw_provider_listing(), Some(fresh_listing.clone()));
        assert_eq!(state.cached_provider_rows()[0].id, "fresh");

        let stale_listing = json!([
            {
                "id": "stale",
                "models": [{ "id": "stale-model" }]
            }
        ]);
        assert!(!state.store_raw_provider_listing_if_current(stale_listing, stale_generation));
        assert_eq!(state.cached_raw_provider_listing(), Some(fresh_listing));
        let rows = state.cached_provider_rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "fresh");
        assert_eq!(rows[0].models.len(), 1);
        assert_eq!(rows[0].models[0].id, "fresh-model");
    }

    #[test]
    fn sign_in_notices_are_deduplicated_until_the_next_success() {
        let state = PluginGatewayState::new();
        assert!(state.mark_sign_in_notified("demo", "demo#2"));
        assert!(!state.mark_sign_in_notified("demo", "demo#2"));
        assert!(state.mark_sign_in_notified("demo", "demo"));

        state.clear_sign_in_notified("demo", "demo#2");
        assert!(state.mark_sign_in_notified("demo", "demo#2"));
    }

    #[test]
    fn single_strategy_pins_or_falls_back_to_the_first_account() {
        let router = PluginAccountRouter::new();
        let accounts = candidates();
        assert_eq!(
            router.select(
                "demo",
                PluginAccountStrategy::Single,
                Some("demo#3"),
                &accounts
            ),
            "demo#3"
        );
        assert_eq!(
            router.select(
                "demo",
                PluginAccountStrategy::Single,
                Some("missing"),
                &accounts
            ),
            "demo"
        );
    }

    #[test]
    fn no_accounts_falls_back_to_the_provider_key() {
        let router = PluginAccountRouter::new();
        assert_eq!(
            router.select("demo", PluginAccountStrategy::AutoRotate, None, &[]),
            "demo"
        );
    }

    #[test]
    fn endpoint_prefers_the_model_npm_over_the_provider_default() {
        let row = PluginProviderRow {
            id: "demo".to_string(),
            spec: "demo-plugin".to_string(),
            name: "Demo".to_string(),
            api: "https://api.example.com/".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models: vec![PluginModelInfo {
                id: "claude-x".to_string(),
                name: "Claude X".to_string(),
                npm: "@ai-sdk/anthropic".to_string(),
                ..PluginModelInfo::default()
            }],
            ..PluginProviderRow::default()
        };
        let endpoint =
            endpoint_from_row(&row, "claude-x", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.base_url, "https://api.example.com");
        assert_eq!(endpoint.target_protocol, AiProtocol::AnthropicMessages);

        let fallback = endpoint_from_row(&row, "other", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(fallback.target_protocol, AiProtocol::OpenAiChat);
    }

    #[test]
    fn endpoint_carries_the_vendor_api_id_of_the_requested_model() {
        let row = PluginProviderRow {
            id: "demo".to_string(),
            spec: "demo-plugin".to_string(),
            api: "https://api.example.com/v1".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models: vec![
                PluginModelInfo {
                    id: "public-alias".to_string(),
                    api_id: "vendor-model".to_string(),
                    ..PluginModelInfo::default()
                },
                PluginModelInfo {
                    id: "same-id".to_string(),
                    api_id: "same-id".to_string(),
                    ..PluginModelInfo::default()
                },
                PluginModelInfo {
                    id: "no-api-id".to_string(),
                    ..PluginModelInfo::default()
                },
            ],
            ..PluginProviderRow::default()
        };

        let endpoint =
            endpoint_from_row(&row, "public-alias", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.upstream_model_id.as_deref(), Some("vendor-model"));

        // A model whose api.id is its public id needs no rewrite.
        let endpoint =
            endpoint_from_row(&row, "same-id", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.upstream_model_id, None);

        let endpoint =
            endpoint_from_row(&row, "no-api-id", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.upstream_model_id, None);
    }

    #[test]
    fn endpoint_resolves_a_model_by_api_id_without_losing_its_url_and_npm() {
        let row = PluginProviderRow {
            id: "demo".to_string(),
            spec: "demo-plugin".to_string(),
            name: "Demo".to_string(),
            api: "https://channel.example".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models: vec![PluginModelInfo {
                id: "public-model".to_string(),
                name: "Public Model".to_string(),
                npm: "@ai-sdk/anthropic".to_string(),
                url: "https://vendor.example".to_string(),
                api_id: "vendor-model".to_string(),
                ..PluginModelInfo::default()
            }],
            ..PluginProviderRow::default()
        };

        // The route target resolves the public id; the in-process endpoint
        // lookup inside `send_upstream_request` resolves the vendor id.
        for requested_model in ["public-model", "vendor-model"] {
            let endpoint =
                endpoint_from_row(&row, requested_model, AiProtocol::OpenAiChat).expect("endpoint");
            assert_eq!(
                endpoint.base_url, "https://vendor.example",
                "{requested_model} keeps the model-level URL"
            );
            assert_eq!(
                endpoint.target_protocol,
                AiProtocol::AnthropicMessages,
                "{requested_model} keeps the model-level npm"
            );
            assert_eq!(
                endpoint.upstream_model_id.as_deref(),
                Some("vendor-model"),
                "{requested_model} still sends the vendor id upstream"
            );
        }
    }

    #[test]
    fn endpoint_prefers_an_exact_model_id_over_an_api_id_match() {
        let row = PluginProviderRow {
            id: "demo".to_string(),
            api: "https://channel.example".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models: vec![
                PluginModelInfo {
                    id: "vendor-model".to_string(),
                    api_id: "vendor-model".to_string(),
                    ..PluginModelInfo::default()
                },
                PluginModelInfo {
                    id: "public-model".to_string(),
                    api_id: "vendor-model".to_string(),
                    npm: "@ai-sdk/anthropic".to_string(),
                    url: "https://vendor.example".to_string(),
                    ..PluginModelInfo::default()
                },
            ],
            ..PluginProviderRow::default()
        };

        let endpoint =
            endpoint_from_row(&row, "vendor-model", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.base_url, "https://channel.example");
        assert_eq!(endpoint.target_protocol, AiProtocol::OpenAiChat);
        assert_eq!(endpoint.upstream_model_id, None);
    }

    fn model(id: &str, outputs_said: bool, outputs: &[&str]) -> PluginModelInfo {
        PluginModelInfo {
            id: id.to_string(),
            name: id.to_string(),
            outputs: outputs.iter().map(|output| output.to_string()).collect(),
            outputs_said,
            ..PluginModelInfo::default()
        }
    }

    #[test]
    fn a_model_url_overrides_the_provider_api_base() {
        let row = PluginProviderRow {
            id: "demo".to_string(),
            spec: "demo-plugin".to_string(),
            api: "https://api.example.com/v1".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            models: vec![PluginModelInfo {
                id: "vision-model".to_string(),
                url: "https://media.example.com/v2/".to_string(),
                ..PluginModelInfo::default()
            }],
            ..PluginProviderRow::default()
        };
        let endpoint =
            endpoint_from_row(&row, "vision-model", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.base_url, "https://media.example.com/v2");

        // A model without its own URL keeps the provider base.
        let endpoint = endpoint_from_row(&row, "other", AiProtocol::OpenAiChat).expect("endpoint");
        assert_eq!(endpoint.base_url, "https://api.example.com/v1");
    }

    #[test]
    fn chat_models_skip_declared_non_chat_outputs() {
        assert!(model_supports_chat(&model("chat", false, &[])));
        assert!(model_supports_chat(&model(
            "chat",
            true,
            &["text", "image"]
        )));
        assert!(model_supports_chat(&model("chat", true, &["TEXT"])));
        assert!(!model_supports_chat(&model("image", true, &["image"])));

        let row = PluginProviderRow {
            id: "demo".to_string(),
            models: vec![
                model("chat", true, &["text"]),
                model("image", true, &["image"]),
                model("unsaid", false, &[]),
            ],
            ..PluginProviderRow::default()
        };
        let models = models_for_cli(&row, PluginAccountStrategy::AutoRotate, None);
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["chat", "unsaid"]
        );
    }

    #[test]
    fn a_single_account_narrows_models_to_its_own_list() {
        let row = PluginProviderRow {
            id: "demo".to_string(),
            models: vec![
                model("alpha", true, &["text"]),
                model("beta", true, &["text"]),
                model("gamma", true, &["text"]),
            ],
            accounts: vec!["demo".to_string(), "demo#2".to_string()],
            account_models: HashMap::from([
                ("demo".to_string(), vec!["alpha".to_string()]),
                ("demo#2".to_string(), vec!["beta".to_string()]),
            ]),
            ..PluginProviderRow::default()
        };

        let pinned = models_for_cli(&row, PluginAccountStrategy::Single, Some("demo#2"));
        assert_eq!(
            pinned
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["beta"]
        );

        // No pinned key: the first listed account with its own list wins.
        let first = models_for_cli(&row, PluginAccountStrategy::Single, None);
        assert_eq!(
            first
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha"]
        );

        // Rotation keeps the union.
        let union = models_for_cli(&row, PluginAccountStrategy::AutoRotate, Some("demo"));
        assert_eq!(union.len(), 3);
    }

    #[test]
    fn parse_retry_after_accepts_seconds_dates_and_clamps() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let header = |value: &str| vec![("retry-after".to_string(), value.to_string())];

        assert_eq!(
            parse_retry_after(&header("120"), now),
            Some(Duration::from_secs(120))
        );
        // Anything shorter than five seconds is raised to five.
        assert_eq!(
            parse_retry_after(&header("0"), now),
            Some(Duration::from_secs(5))
        );
        // Anything longer than an hour is capped.
        assert_eq!(
            parse_retry_after(&header("86400"), now),
            Some(Duration::from_secs(3600))
        );

        let at = chrono::DateTime::<chrono::Utc>::from(now) + chrono::Duration::seconds(90);
        assert_eq!(
            parse_retry_after(&header(&at.to_rfc2822()), now),
            Some(Duration::from_secs(90))
        );
        let past = chrono::DateTime::<chrono::Utc>::from(now) - chrono::Duration::seconds(90);
        assert_eq!(
            parse_retry_after(&header(&past.to_rfc2822()), now),
            Some(Duration::from_secs(5))
        );

        assert_eq!(parse_retry_after(&header("soon"), now), None);
        assert_eq!(parse_retry_after(&[], now), None);
    }

    #[test]
    fn parse_retry_after_with_bounds_keeps_short_values_for_the_gateway() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let min = Duration::from_secs(1);
        let max = Duration::from_secs(3600);

        assert_eq!(
            parse_retry_after_header_with_bounds(Some("1"), now, min, max),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            parse_retry_after_header_with_bounds(Some("0"), now, min, max),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            parse_retry_after_header_with_bounds(Some("7200"), now, min, max),
            Some(Duration::from_secs(3600))
        );
        let at = chrono::DateTime::<chrono::Utc>::from(now) + chrono::Duration::seconds(1);
        assert_eq!(
            parse_retry_after_header_with_bounds(Some(&at.to_rfc2822()), now, min, max),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            parse_retry_after_header_with_bounds(Some("not-a-date"), now, min, max),
            None
        );
    }

    #[test]
    fn provider_rows_carry_the_hosts_account_and_renewal_facts() {
        let rows = parse_provider_rows(&json!([{
            "id": "demo",
            "spec": "demo-plugin",
            "name": "Demo",
            "api": "https://api.example.com",
            "npm": "@ai-sdk/openai-compatible",
            "single": true,
            "renews": true,
            "renewLead": 900000,
            "rotating": true,
            "accounts": [
                { "key": "demo", "models": ["alpha"] },
                { "key": "demo#2" },
                { "key": "demo#3", "models": [] }
            ],
            "models": [{
                "id": "alpha",
                "name": "Alpha",
                "npm": "",
                "url": "https://alpha.example.com/v1",
                "apiId": "vendor-alpha",
                "also": ["@ai-sdk/anthropic"],
                "outputs": ["text"],
                "outputsSaid": true
            }]
        }]));

        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.single);
        assert!(row.renews);
        assert_eq!(row.renew_lead_ms, Some(900_000));
        assert!(row.rotating);
        assert_eq!(
            row.accounts,
            vec![
                "demo".to_string(),
                "demo#2".to_string(),
                "demo#3".to_string()
            ]
        );
        assert_eq!(
            row.account_models.get("demo"),
            Some(&vec!["alpha".to_string()])
        );
        assert!(!row.account_models.contains_key("demo#2"));
        assert!(!row.account_models.contains_key("demo#3"));
        assert_eq!(row.models[0].url, "https://alpha.example.com/v1");
        assert_eq!(row.models[0].api_id, "vendor-alpha");
        assert_eq!(row.models[0].also, vec!["@ai-sdk/anthropic"]);
        assert_eq!(row.models[0].outputs, vec!["text"]);
        assert!(row.models[0].outputs_said);
    }

    #[test]
    fn provider_rows_carry_new_magpie_fields_and_dynamic_tags() {
        let mut rows = parse_provider_rows(&json!([{
            "id": "demo",
            "spec": "demo-plugin",
            "name": "Demo",
            "deferredTools": true,
            "passthrough": true,
            "usageCmdOnly": true,
            "actions": true,
            "accounts": [
                { "key": "demo", "plan": "Pro" }
            ],
            "models": [{
                "id": "alpha",
                "maxContext": 128000,
                "former": ["alpha-old"],
                "searchTool": true,
                "tag": "Listed"
            }]
        }]));
        assert_eq!(rows.len(), 1);
        let row = &mut rows[0];
        assert!(row.deferred_tools);
        assert!(row.passthrough);
        assert!(row.usage_cmd_only);
        assert!(row.actions);
        assert_eq!(row.account_plans.get("demo"), Some(&"Pro".to_string()));
        let metadata = row.model_metadata.get("alpha").unwrap();
        assert_eq!(metadata.max_context, 128_000);
        assert_eq!(metadata.former, vec!["alpha-old".to_string()]);
        assert!(metadata.search_tool);
        assert_eq!(row.model_tag("alpha"), "Listed");

        let dynamic = HashMap::from([(
            "demo".to_string(),
            HashMap::from([
                ("alpha".to_string(), "Pushed".to_string()),
                ("beta".to_string(), "".to_string()),
            ]),
        )]);
        apply_dynamic_model_tags(std::slice::from_mut(row), &dynamic);
        assert_eq!(row.model_tag("alpha"), "Pushed");
        // model@size without its own push falls back to the base model's push.
        assert_eq!(row.model_tag("beta@200k"), "");
        assert_eq!(row.model_tag("ALPHA"), "Pushed");

        let listing = json!([{
            "id": "demo",
            "models": [
                { "id": "alpha", "tag": "Listed" },
                { "id": "beta@200k", "tag": "Listed beta" },
                { "id": "gamma", "tag": "Listed gamma" }
            ]
        }]);
        let tagged = attach_host_model_tags_to_listing(listing, &dynamic);
        assert_eq!(tagged[0]["models"][0]["tag"], "Pushed");
        assert_eq!(tagged[0]["models"][1]["tag"], "");
        // Models never pushed keep the listing's own tag.
        assert_eq!(tagged[0]["models"][2]["tag"], "Listed gamma");
    }

    #[test]
    fn loader_base_url_wins_over_model_url_and_provider_api() {
        let loader = PluginLoaderOptions {
            base_url: "https://loader.example/v2/".to_string(),
            has_fetch: false,
        };
        let base = resolve_plugin_base_url(
            "demo",
            "https://api.example/v1",
            "https://model.example/v3",
            AiProtocol::OpenAiChat,
            Some(&loader),
            true,
        )
        .unwrap();
        assert_eq!(base, "https://loader.example/v2");

        // An empty loader base falls through to the model's own URL.
        let empty_loader = PluginLoaderOptions {
            base_url: "  ".to_string(),
            has_fetch: true,
        };
        assert_eq!(
            resolve_plugin_base_url(
                "demo",
                "https://api.example/v1",
                "https://model.example/v3/",
                AiProtocol::OpenAiChat,
                Some(&empty_loader),
                true,
            )
            .unwrap(),
            "https://model.example/v3"
        );
        // Then to the provider's API.
        assert_eq!(
            resolve_plugin_base_url(
                "demo",
                "https://api.example/v1/",
                "",
                AiProtocol::OpenAiChat,
                Some(&empty_loader),
                false,
            )
            .unwrap(),
            "https://api.example/v1"
        );
        // With no static URL at all, a loader fetch receives a placeholder.
        let fetch_only = PluginLoaderOptions {
            base_url: String::new(),
            has_fetch: true,
        };
        assert_eq!(
            resolve_plugin_base_url(
                "demo",
                "",
                "",
                AiProtocol::OpenAiChat,
                Some(&fetch_only),
                true,
            )
            .unwrap(),
            "https://plugin.invalid"
        );
    }

    #[test]
    fn anthropic_loader_base_gets_v1_when_the_model_url_does() {
        let loader = PluginLoaderOptions {
            base_url: "https://api.githubcopilot.com/".to_string(),
            has_fetch: false,
        };
        assert_eq!(
            resolve_plugin_base_url(
                "github-copilot",
                "",
                "https://api.githubcopilot.com/v1/",
                AiProtocol::AnthropicMessages,
                Some(&loader),
                true,
            )
            .unwrap(),
            "https://api.githubcopilot.com/v1"
        );
        // An already versioned loader base is kept once.
        let versioned = PluginLoaderOptions {
            base_url: "https://api.githubcopilot.com/v1".to_string(),
            has_fetch: false,
        };
        assert_eq!(
            resolve_plugin_base_url(
                "github-copilot",
                "",
                "https://api.githubcopilot.com/v1",
                AiProtocol::AnthropicMessages,
                Some(&versioned),
                true,
            )
            .unwrap(),
            "https://api.githubcopilot.com/v1"
        );
        // Other protocols and non-/v1 model URLs never gain the suffix.
        assert_eq!(
            resolve_plugin_base_url(
                "demo",
                "",
                "https://vendor.example/v1",
                AiProtocol::OpenAiChat,
                Some(&loader),
                true,
            )
            .unwrap(),
            "https://api.githubcopilot.com"
        );
        assert_eq!(
            resolve_plugin_base_url(
                "demo",
                "",
                "https://vendor.example/v2",
                AiProtocol::AnthropicMessages,
                Some(&loader),
                true,
            )
            .unwrap(),
            "https://api.githubcopilot.com"
        );
    }

    #[test]
    fn empty_base_errors_distinguish_missing_sign_in() {
        let error =
            resolve_plugin_base_url("demo", "", "", AiProtocol::OpenAiChat, None, false)
                .unwrap_err();
        assert_eq!(
            error,
            "Plugin provider 'demo' is not signed in and declares no static API base URL"
        );

        let loader = PluginLoaderOptions::default();
        let error = resolve_plugin_base_url(
            "demo",
            "",
            "",
            AiProtocol::OpenAiChat,
            Some(&loader),
            true,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "Plugin provider 'demo' does not declare an API base URL"
        );

        let error =
            resolve_plugin_base_url("demo", "", "", AiProtocol::OpenAiChat, None, true)
                .unwrap_err();
        assert_eq!(
            error,
            "Plugin provider 'demo' does not declare an API base URL"
        );
    }

    #[test]
    fn non_http_model_url_requires_sign_in_or_custom_fetch() {
        // Not signed in and no loaded options: report the missing sign-in
        // instead of letting a virtual scheme fail later as a bad HTTP URL.
        let error = resolve_plugin_base_url(
            "agy",
            "",
            "agy://local",
            AiProtocol::OpenAiChat,
            None,
            false,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "Plugin provider 'agy' is not signed in and declares no static API base URL"
        );

        // A loaded plugin `fetch` handles the custom scheme itself.
        let fetch_loader = PluginLoaderOptions {
            base_url: String::new(),
            has_fetch: true,
        };
        assert_eq!(
            resolve_plugin_base_url(
                "agy",
                "",
                "agy://local",
                AiProtocol::OpenAiChat,
                Some(&fetch_loader),
                true,
            )
            .unwrap(),
            "agy://local"
        );

        // Signed in without a plugin fetch cannot serve a non-HTTP scheme.
        let no_fetch_loader = PluginLoaderOptions::default();
        let error = resolve_plugin_base_url(
            "agy",
            "",
            "agy://local",
            AiProtocol::OpenAiChat,
            Some(&no_fetch_loader),
            true,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "Plugin provider 'agy' declares non-HTTP base URL 'agy://local' without a plugin fetch handler"
        );

        // A real loader base URL still wins over the model's custom scheme.
        let http_loader = PluginLoaderOptions {
            base_url: "https://real.example/v1".to_string(),
            has_fetch: true,
        };
        assert_eq!(
            resolve_plugin_base_url(
                "agy",
                "",
                "agy://local",
                AiProtocol::OpenAiChat,
                Some(&http_loader),
                true,
            )
            .unwrap(),
            "https://real.example/v1"
        );

        // The provider `row_api` follows the same non-HTTP guard.
        let error = resolve_plugin_base_url(
            "agy",
            "agy://local",
            "",
            AiProtocol::OpenAiChat,
            Some(&no_fetch_loader),
            true,
        )
        .unwrap_err();
        assert_eq!(
            error,
            "Plugin provider 'agy' declares non-HTTP base URL 'agy://local' without a plugin fetch handler"
        );
    }

    #[test]
    fn loader_options_parse_the_host_load_reply() {
        let options = PluginLoaderOptions::from_host_value(&json!({
            "baseURL": "https://loader.example/v1",
            "apiKey": "not-kept",
            "headers": {"x-demo": "1"},
            "fetch": true
        }));
        assert_eq!(options.base_url, "https://loader.example/v1");
        assert!(options.has_fetch);

        let empty = PluginLoaderOptions::from_host_value(&json!({"baseURL": "", "fetch": false}));
        assert!(empty.base_url.is_empty());
        assert!(!empty.has_fetch);
    }

    #[tokio::test]
    async fn static_endpoint_resolution_does_not_start_bun_or_require_sign_in() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![PluginProviderRow {
                id: "demo".to_string(),
                spec: "demo-plugin".to_string(),
                name: "Demo".to_string(),
                api: "https://api.example".to_string(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                models: vec![PluginModelInfo {
                    id: "model-a".to_string(),
                    name: "Model A".to_string(),
                    npm: "@ai-sdk/openai-compatible".to_string(),
                    ..PluginModelInfo::default()
                }],
                ..PluginProviderRow::default()
            }]);

        let endpoint = resolve_plugin_provider_endpoint(
            &manager,
            None,
            "demo",
            "model-a",
            AiProtocol::OpenAiChat,
        )
        .await
        .expect("static endpoint");
        assert_eq!(endpoint.base_url, "https://api.example");
        assert_eq!(endpoint.target_protocol, AiProtocol::OpenAiChat);
        assert!(!manager.host().is_running().await);
    }

    #[tokio::test]
    async fn loader_only_provider_without_a_sign_in_reports_a_clear_error() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![PluginProviderRow {
                id: "loader-only".to_string(),
                spec: "loader-plugin".to_string(),
                name: "Loader Only".to_string(),
                api: String::new(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                models: vec![PluginModelInfo {
                    id: "model-a".to_string(),
                    name: "Model A".to_string(),
                    ..PluginModelInfo::default()
                }],
                ..PluginProviderRow::default()
            }]);

        let error = resolve_plugin_provider_endpoint(
            &manager,
            None,
            "loader-only",
            "model-a",
            AiProtocol::OpenAiChat,
        )
        .await
        .expect_err("no account and no static base");
        assert_eq!(
            error,
            "Plugin provider 'loader-only' is not signed in and declares no static API base URL"
        );
        assert!(!manager.host().is_running().await);
    }

    #[tokio::test]
    async fn cold_start_static_provider_with_uninstalled_spec_stays_on_the_static_base() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        manager.paths().ensure_dirs().unwrap();
        std::fs::write(
            manager.paths().auth_path(),
            json!({
                "demo": { "type": "api", "key": "secret-api-key" }
            })
            .to_string(),
        )
        .unwrap();
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![PluginProviderRow {
                id: "demo".to_string(),
                spec: "demo-plugin".to_string(),
                name: "Demo".to_string(),
                api: "https://api.example/".to_string(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                models: vec![PluginModelInfo {
                    id: "model-a".to_string(),
                    name: "Model A".to_string(),
                    npm: "@ai-sdk/openai-compatible".to_string(),
                    ..PluginModelInfo::default()
                }],
                ..PluginProviderRow::default()
            }]);

        // The account is signed in, but the provider only exists in the test
        // cache: there is no installed, enabled plugin record, so resolving
        // the endpoint must not wake the Bun host to ask `auth.loader()`.
        let endpoint = resolve_plugin_provider_endpoint_for_account(
            &manager,
            None,
            "demo",
            "model-a",
            AiProtocol::OpenAiChat,
            Some("demo"),
        )
        .await
        .expect("static endpoint");
        assert_eq!(endpoint.base_url, "https://api.example");
        assert!(!manager.host().is_running().await);
    }

    #[test]
    fn only_enabled_installed_plugins_trigger_the_loader_rpc() {
        use crate::plugins::types::InstalledPluginRecord;

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        let record = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            spec: "demo-plugin".to_string(),
            package_name: "demo-plugin".to_string(),
            enabled: false,
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(manager.db(), &record).unwrap();
        assert!(!has_enabled_installed_plugin(&manager, "demo-plugin"));
        assert!(!has_enabled_installed_plugin(&manager, "  "));

        store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                enabled: true,
                ..record
            },
        )
        .unwrap();
        assert!(has_enabled_installed_plugin(&manager, "demo-plugin"));
        assert!(!has_enabled_installed_plugin(&manager, "other-plugin"));
    }

    #[tokio::test]
    async fn disabled_accounts_never_supply_a_loader_base_url() {
        use crate::plugins::types::PluginAccountMetaRecord;

        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        manager.paths().ensure_dirs().unwrap();
        std::fs::write(
            manager.paths().auth_path(),
            json!({
                "loader-only": { "type": "api", "key": "secret-api-key" }
            })
            .to_string(),
        )
        .unwrap();
        store::upsert_account_meta(
            manager.db(),
            &PluginAccountMetaRecord {
                id: "loader-only".to_string(),
                plugin_id: "loader-plugin".to_string(),
                provider_id: "loader-only".to_string(),
                enabled: false,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![PluginProviderRow {
                id: "loader-only".to_string(),
                spec: "loader-plugin".to_string(),
                name: "Loader Only".to_string(),
                api: String::new(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                models: vec![PluginModelInfo {
                    id: "model-a".to_string(),
                    name: "Model A".to_string(),
                    ..PluginModelInfo::default()
                }],
                ..PluginProviderRow::default()
            }]);

        let (account, signed_in) =
            loader_account_for_provider(&manager, "loader-only", Some("loader-only"));
        assert_eq!(account, None);
        assert!(!signed_in);

        let error = resolve_plugin_provider_endpoint_for_account(
            &manager,
            None,
            "loader-only",
            "model-a",
            AiProtocol::OpenAiChat,
            Some("loader-only"),
        )
        .await
        .expect_err("disabled accounts are not signed in");
        assert!(error.contains("not signed in"), "{error}");
        assert!(!manager.host().is_running().await);
    }

    #[tokio::test]
    async fn plugin_proxy_hierarchy_account_channel_global_and_overrides() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().to_path_buf());
        let input = |name: &str, host: &str, port: u16| {
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: name.to_string(),
                protocol: "http".to_string(),
                host: host.to_string(),
                port,
                username: None,
                password: None,
                enabled: Some(true),
            }
        };
        let account_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Account", "account.proxy.test", 1081),
        )
        .unwrap();
        let channel_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Channel", "channel.proxy.test", 1082),
        )
        .unwrap();
        let global_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Global", "global.proxy.test", 1083),
        )
        .unwrap();

        // Global app proxy follows the active pool profile.
        let mut app_settings =
            crate::settings::store::load_settings_from_sqlite_state(&db).unwrap();
        app_settings.proxy_mode = "custom".to_string();
        app_settings.active_proxy_id = Some(global_profile.id.clone());
        crate::settings::store::save_settings_to_sqlite_state(&db, &app_settings).unwrap();

        store::set_provider_proxy(
            &db,
            "demo",
            Some(ProxySelection::profile(channel_profile.id.clone())),
        )
        .unwrap();
        store::set_account_proxy(
            &db,
            "demo",
            "demo#2",
            Some(ProxySelection::profile(account_profile.id.clone())),
        )
        .unwrap();
        manager
            .gateway()
            .seed_provider_rows_for_test(vec![PluginProviderRow {
                id: "demo".to_string(),
                spec: "demo-plugin".to_string(),
                ..PluginProviderRow::default()
            }]);

        // Channel-level resolution and account override.
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "", None).await.unwrap(),
            "http://channel.proxy.test:1082"
        );
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "demo", None).await.unwrap(),
            "http://channel.proxy.test:1082"
        );
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "demo#2", None)
                .await
                .unwrap(),
            "http://account.proxy.test:1081"
        );

        // Provider listing exposes channel-level and account-level entries.
        let params = provider_listing_params(&manager).await.unwrap();
        assert_eq!(params["proxies"]["demo"][""], "http://channel.proxy.test:1082");
        assert_eq!(
            params["proxies"]["demo"]["demo#2"],
            "http://account.proxy.test:1081"
        );

        // Clearing channel and account overrides falls back to the global proxy.
        store::set_provider_proxy(&db, "demo", None).unwrap();
        store::set_account_proxy(&db, "demo", "demo#2", None).unwrap();
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "demo#2", None)
                .await
                .unwrap(),
            "http://global.proxy.test:1083"
        );

        // Explicit overrides win over the hierarchy.
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "demo#2", Some("direct"))
                .await
                .unwrap(),
            ""
        );
        assert_eq!(
            resolve_plugin_proxy(
                &manager,
                "demo",
                "demo#2",
                Some(&format!("profile:{}", account_profile.id))
            )
            .await
            .unwrap(),
            "http://account.proxy.test:1081"
        );
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "demo#2", Some("http://raw.proxy.test:9999"))
                .await
                .unwrap(),
            "http://raw.proxy.test:9999"
        );

        // Turning off follow-app-proxy stops inheriting the global proxy.
        let mut plugin_settings = store::get_plugin_settings(&db).unwrap();
        plugin_settings.follow_app_proxy = false;
        store::save_plugin_settings(&db, &plugin_settings).unwrap();
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "demo#2", None)
                .await
                .unwrap(),
            ""
        );

        // A disabled referenced profile is reported instead of silently bypassed.
        store::set_account_proxy(
            &db,
            "demo",
            "demo#2",
            Some(ProxySelection::profile(account_profile.id.clone())),
        )
        .unwrap();
        crate::settings::proxy_pool::toggle_proxy_profile(&db, &account_profile.id, false)
            .unwrap();
        let error = resolve_plugin_proxy(&manager, "demo", "demo#2", None)
            .await
            .unwrap_err();
        assert!(error.contains("disabled or not found"), "{error}");
    }

    #[tokio::test]
    async fn provider_listing_params_skips_failing_proxy_entries() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().to_path_buf());
        let input = |name: &str, host: &str, port: u16| {
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: name.to_string(),
                protocol: "http".to_string(),
                host: host.to_string(),
                port,
                username: None,
                password: None,
                enabled: Some(true),
            }
        };
        let good = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Good", "good.proxy.test", 8080),
        )
        .unwrap();
        let disabled = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Disabled", "disabled.proxy.test", 8081),
        )
        .unwrap();
        crate::settings::proxy_pool::toggle_proxy_profile(&db, &disabled.id, false).unwrap();
        let deleted = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Deleted", "deleted.proxy.test", 8082),
        )
        .unwrap();
        crate::settings::proxy_pool::delete_proxy_profile(&db, &deleted.id).unwrap();

        store::set_provider_proxy(
            &db,
            "good",
            Some(ProxySelection::profile(good.id.clone())),
        )
        .unwrap();
        store::set_provider_proxy(
            &db,
            "disabled",
            Some(ProxySelection::profile(disabled.id.clone())),
        )
        .unwrap();
        store::set_provider_proxy(
            &db,
            "deleted",
            Some(ProxySelection::profile(deleted.id.clone())),
        )
        .unwrap();
        store::set_account_proxy(
            &db,
            "good",
            "good#2",
            Some(ProxySelection::profile(good.id.clone())),
        )
        .unwrap();
        store::set_account_proxy(
            &db,
            "disabled",
            "disabled#2",
            Some(ProxySelection::profile(disabled.id.clone())),
        )
        .unwrap();
        store::set_account_proxy(
            &db,
            "deleted",
            "deleted#2",
            Some(ProxySelection::profile(deleted.id.clone())),
        )
        .unwrap();

        manager
            .gateway()
            .seed_provider_rows_for_test(vec![
                PluginProviderRow {
                    id: "good".to_string(),
                    ..PluginProviderRow::default()
                },
                PluginProviderRow {
                    id: "disabled".to_string(),
                    ..PluginProviderRow::default()
                },
                PluginProviderRow {
                    id: "deleted".to_string(),
                    ..PluginProviderRow::default()
                },
            ]);

        let params = provider_listing_params(&manager)
            .await
            .expect("provider listing params must tolerate a broken proxy entry");
        assert_eq!(params["proxies"]["good"][""], "http://good.proxy.test:8080");
        assert_eq!(
            params["proxies"]["good"]["good#2"],
            "http://good.proxy.test:8080"
        );
        assert!(params["proxies"].get("disabled").is_none(), "{params}");
        assert!(params["proxies"].get("deleted").is_none(), "{params}");
    }

    #[tokio::test]
    async fn account_proxy_meta_must_match_provider_when_declared() {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db.clone(), root.path().to_path_buf());
        let input = |name: &str, host: &str, port: u16| {
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: name.to_string(),
                protocol: "http".to_string(),
                host: host.to_string(),
                port,
                username: None,
                password: None,
                enabled: Some(true),
            }
        };
        let other_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Other", "other.proxy.test", 1080),
        )
        .unwrap();
        let demo_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            input("Demo", "demo.proxy.test", 1081),
        )
        .unwrap();
        store::set_provider_proxy(
            &db,
            "demo",
            Some(ProxySelection::profile(demo_profile.id.clone())),
        )
        .unwrap();

        store::upsert_account_meta(
            &manager.db(),
            &PluginAccountMetaRecord {
                id: "shared-account".to_string(),
                plugin_id: "other-plugin".to_string(),
                provider_id: "other-provider".to_string(),
                proxy: Some(ProxySelection::profile(other_profile.id.clone())),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();

        // The same account key under another provider must not reuse this
        // meta's proxy; it falls through to that provider's own selection.
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "shared-account", None)
                .await
                .unwrap(),
            "http://demo.proxy.test:1081"
        );
        assert_eq!(
            resolve_plugin_proxy(&manager, "other-provider", "shared-account", None)
                .await
                .unwrap(),
            "http://other.proxy.test:1080"
        );

        // A legacy meta with an empty provider_id still matches by account key.
        store::upsert_account_meta(
            &manager.db(),
            &PluginAccountMetaRecord {
                id: "legacy-account".to_string(),
                plugin_id: "other-plugin".to_string(),
                provider_id: String::new(),
                proxy: Some(ProxySelection::profile(other_profile.id.clone())),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        assert_eq!(
            resolve_plugin_proxy(&manager, "demo", "legacy-account", None)
                .await
                .unwrap(),
            "http://other.proxy.test:1080"
        );
    }
}
