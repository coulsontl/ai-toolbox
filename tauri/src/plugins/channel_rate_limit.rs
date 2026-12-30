//! Channel-level and per-credential rate limiting for plugin providers and
//! custom channels.
//!
//! The runtime owns two layers:
//!
//! * A strict FIFO concurrency limiter per `(channel_id, subject_key)` with an
//!   optional bounded queue and optional queue wait timeout.
//! * A multi-dimensional request/token window tracker (`rpm`, `rph`, `rpd`,
//!   `tpm`) where admission is atomic across every enabled dimension: a
//!   rejected request never mutates any window.
//!
//! Long-window (`rph` / `rpd`) buckets are persisted to a JSON state file in
//! the plugin data directory. Writes are atomic and throttled off the request
//! hot path; [`ChannelRateLimitRuntime::flush`] writes synchronously.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Days, Local, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use crate::db::SqliteDbState;

use super::{custom_channels, store};

/// Process-wide generation of the persisted rate limit configuration. Every
/// write that can change a channel's stored config bumps it, so each runtime
/// knows when its in-memory snapshot is stale without touching SQLite.
static RATE_LIMIT_CONFIG_GENERATION: AtomicU64 = AtomicU64::new(1);

/// Invalidate every runtime's cached rate limit configuration.
pub fn bump_rate_limit_config_generation() {
    RATE_LIMIT_CONFIG_GENERATION.fetch_add(1, Ordering::Release);
}

/// Current configuration generation (read by tests and diagnostics).
pub fn rate_limit_config_generation() -> u64 {
    RATE_LIMIT_CONFIG_GENERATION.load(Ordering::Acquire)
}

/// Minimum interval between background persistence passes.
const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
/// Number of minute buckets kept for sliding `rph` / `rpd` windows (24h).
const SLIDING_MINUTE_WINDOW: i64 = 1440;
const SLIDING_HOUR_WINDOW: i64 = 60;

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn active_limit(limit: Option<u64>) -> Option<u64> {
    limit.filter(|value| *value > 0)
}

fn active_u32(limit: Option<u32>) -> Option<u32> {
    limit.filter(|value| *value > 0)
}

// ---- configuration ----------------------------------------------------------

/// Which traffic bucket a rate limit applies to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitScope {
    /// One shared bucket for the whole channel.
    #[default]
    Channel,
    /// Independent buckets per account / API key.
    PerCredential,
}

/// How long-window (`rph` / `rpd`) limits reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitWindowMode {
    /// Natural local-time hour / calendar day, resetting at the boundary.
    #[default]
    Fixed,
    /// Rolling 60-minute / 24-hour window.
    Sliding,
}

/// Rate limit configuration for one plugin provider or custom channel.
///
/// `rpm` and `tpm` always use a precise 60-second sliding window; `rph` and
/// `rpd` follow [`Self::window_mode`]. Per-model rules in [`Self::model_rules`]
/// are layered on top of the channel default: both apply when set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRateLimitConfig {
    #[serde(default)]
    pub scope: RateLimitScope,
    #[serde(default)]
    pub window_mode: RateLimitWindowMode,
    #[serde(default)]
    pub rpm: Option<u64>,
    #[serde(default)]
    pub rph: Option<u64>,
    #[serde(default)]
    pub rpd: Option<u64>,
    #[serde(default)]
    pub tpm: Option<u64>,
    #[serde(default)]
    pub max_concurrent: Option<u32>,
    /// Maximum queued requests while concurrency is saturated. `None` or `0`
    /// means unbounded (requests wait instead of being rejected).
    #[serde(default)]
    pub queue_size: Option<u32>,
    /// Per-request queue wait timeout in milliseconds. `None` or `0` means no
    /// dedicated timeout (the caller's cancellation remains authoritative).
    #[serde(default)]
    pub queue_timeout_ms: Option<u64>,
    /// Optional per-model rules layered on top of the channel default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_rules: Vec<ChannelModelRateLimitRule>,
}

/// Per-model rate limit rule layered on top of the channel default.
///
/// A rule may list several models in `model_ids`. Every listed model applies
/// the same limit parameters, but each model keeps its own independent runtime
/// bucket (`model:<modelId>`), so exhausting one model never consumes another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelModelRateLimitRule {
    pub model_ids: Vec<String>,
    #[serde(default)]
    pub scope: RateLimitScope,
    #[serde(default)]
    pub window_mode: RateLimitWindowMode,
    #[serde(default)]
    pub rpm: Option<u64>,
    #[serde(default)]
    pub rph: Option<u64>,
    #[serde(default)]
    pub rpd: Option<u64>,
    #[serde(default)]
    pub tpm: Option<u64>,
    #[serde(default)]
    pub max_concurrent: Option<u32>,
    #[serde(default)]
    pub queue_size: Option<u32>,
    #[serde(default)]
    pub queue_timeout_ms: Option<u64>,
}

impl ChannelModelRateLimitRule {
    /// Project the rule onto the shared limit value structure.
    pub fn limits(&self) -> RateLimitRuleLimits {
        RateLimitRuleLimits {
            scope: self.scope,
            window_mode: self.window_mode,
            rpm: self.rpm,
            rph: self.rph,
            rpd: self.rpd,
            tpm: self.tpm,
            max_concurrent: self.max_concurrent,
            queue_size: self.queue_size,
            queue_timeout_ms: self.queue_timeout_ms,
        }
    }
}

/// Window and concurrency limits shared by the channel default layer and each
/// per-model rule so both layers run the exact same checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateLimitRuleLimits {
    pub scope: RateLimitScope,
    pub window_mode: RateLimitWindowMode,
    pub rpm: Option<u64>,
    pub rph: Option<u64>,
    pub rpd: Option<u64>,
    pub tpm: Option<u64>,
    pub max_concurrent: Option<u32>,
    pub queue_size: Option<u32>,
    pub queue_timeout_ms: Option<u64>,
}

impl RateLimitRuleLimits {
    /// Whether any request/token rate dimension is configured.
    pub fn has_rate_limits(&self) -> bool {
        active_limit(self.rpm).is_some()
            || active_limit(self.rph).is_some()
            || active_limit(self.rpd).is_some()
            || active_limit(self.tpm).is_some()
    }

    /// Whether a concurrency limit is configured.
    pub fn has_concurrency_limit(&self) -> bool {
        active_u32(self.max_concurrent).is_some()
    }

    /// Whether this layer enables any limiter at all.
    pub fn is_active(&self) -> bool {
        self.has_rate_limits() || self.has_concurrency_limit()
    }

    fn normalize_fields(&mut self) {
        self.rpm = active_limit(self.rpm);
        self.rph = active_limit(self.rph);
        self.rpd = active_limit(self.rpd);
        self.tpm = active_limit(self.tpm);
        self.max_concurrent = active_u32(self.max_concurrent);
        self.queue_size = active_u32(self.queue_size);
        self.queue_timeout_ms = active_limit(self.queue_timeout_ms);
    }
}

/// One concrete rate limit layer for a request: the subject bucket key and the
/// limits that apply to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRateLimitLayer {
    pub subject_key: String,
    pub limits: RateLimitRuleLimits,
}

impl ChannelRateLimitConfig {
    /// Project the channel default fields onto the shared limit value structure.
    pub fn limits(&self) -> RateLimitRuleLimits {
        RateLimitRuleLimits {
            scope: self.scope,
            window_mode: self.window_mode,
            rpm: self.rpm,
            rph: self.rph,
            rpd: self.rpd,
            tpm: self.tpm,
            max_concurrent: self.max_concurrent,
            queue_size: self.queue_size,
            queue_timeout_ms: self.queue_timeout_ms,
        }
    }

    /// Whether any request/token rate dimension is configured on the channel default.
    pub fn has_rate_limits(&self) -> bool {
        self.limits().has_rate_limits()
    }

    /// Whether a concurrency limit is configured on the channel default.
    pub fn has_concurrency_limit(&self) -> bool {
        self.limits().has_concurrency_limit()
    }

    /// Whether the channel default layer enables any limiter.
    pub fn has_channel_default_limits(&self) -> bool {
        self.limits().is_active()
    }

    /// Whether this configuration enables any limiter at all, including
    /// configurations that only carry per-model rules.
    pub fn is_active(&self) -> bool {
        self.has_channel_default_limits() || !self.model_rules.is_empty()
    }

    /// Whether any layer (channel default or a model rule) configures concurrency.
    pub fn has_any_concurrency_limit(&self) -> bool {
        self.limits().has_concurrency_limit()
            || self
                .model_rules
                .iter()
                .any(|rule| rule.limits().has_concurrency_limit())
    }

    /// Whether any live status subject list is needed to render this config.
    pub fn needs_credential_subjects(&self) -> bool {
        self.scope == RateLimitScope::PerCredential
            || self
                .model_rules
                .iter()
                .any(|rule| rule.scope == RateLimitScope::PerCredential)
    }

    /// Return the first model rule matching any candidate model alias
    /// (case-insensitive exact match) together with the matched rule model id.
    /// Empty candidates are ignored.
    pub fn find_model_rule_match<'a>(
        &'a self,
        candidate_models: &[&str],
    ) -> Option<(&'a str, &'a ChannelModelRateLimitRule)> {
        self.model_rules.iter().find_map(|rule| {
            rule.model_ids.iter().find_map(|rule_model_id| {
                let rule_id = rule_model_id.trim();
                if rule_id.is_empty() {
                    return None;
                }
                candidate_models
                    .iter()
                    .any(|candidate| {
                        let candidate = candidate.trim();
                        !candidate.is_empty() && candidate.eq_ignore_ascii_case(rule_id)
                    })
                    .then_some((rule_id, rule))
            })
        })
    }

    /// Whether any active layer for this request uses per-credential scope.
    pub fn has_per_credential_limits(&self, candidate_models: &[&str]) -> bool {
        (self.has_channel_default_limits() && self.scope == RateLimitScope::PerCredential)
            || self
                .find_model_rule_match(candidate_models)
                .is_some_and(|(_, rule)| rule.scope == RateLimitScope::PerCredential)
    }

    /// Resolve the active layers for one credential, in fixed order: channel
    /// default first, then the matched model rule.
    pub fn resolve_layers(
        &self,
        candidate_models: &[&str],
        credential_subject_key: &str,
    ) -> Vec<ResolvedRateLimitLayer> {
        let mut layers = Vec::new();
        if self.has_channel_default_limits() {
            let subject_key = match self.scope {
                RateLimitScope::Channel => CHANNEL_SUBJECT_KEY.to_string(),
                RateLimitScope::PerCredential => credential_subject_key.to_string(),
            };
            layers.push(ResolvedRateLimitLayer {
                subject_key,
                limits: self.limits(),
            });
        }
        if let Some((matched_model_id, rule)) = self.find_model_rule_match(candidate_models) {
            let subject_key = match rule.scope {
                RateLimitScope::Channel => model_channel_subject_key(matched_model_id),
                RateLimitScope::PerCredential => {
                    model_credential_subject_key(matched_model_id, credential_subject_key)
                }
            };
            layers.push(ResolvedRateLimitLayer {
                subject_key,
                limits: rule.limits(),
            });
        }
        layers
    }
}

/// Normalize user input: `0` values become `None`, queue options require
/// `maxConcurrent`, model rules are trimmed/deduplicated/validated, and a
/// configuration with no active limit collapses to `None`.
pub fn normalize_rate_limit_config(
    input: Option<ChannelRateLimitConfig>,
) -> Result<Option<ChannelRateLimitConfig>, String> {
    let Some(mut config) = input else {
        return Ok(None);
    };
    let mut default_limits = config.limits();
    default_limits.normalize_fields();
    config.scope = default_limits.scope;
    config.window_mode = default_limits.window_mode;
    config.rpm = default_limits.rpm;
    config.rph = default_limits.rph;
    config.rpd = default_limits.rpd;
    config.tpm = default_limits.tpm;
    config.max_concurrent = default_limits.max_concurrent;
    config.queue_size = default_limits.queue_size;
    config.queue_timeout_ms = default_limits.queue_timeout_ms;
    if config.max_concurrent.is_none()
        && (config.queue_size.is_some() || config.queue_timeout_ms.is_some())
    {
        return Err("queueSize and queueTimeoutMs require maxConcurrent to be set".to_string());
    }
    let mut normalized_rules = Vec::with_capacity(config.model_rules.len());
    let mut seen_model_ids = HashSet::new();
    for rule in config.model_rules {
        let mut model_ids: Vec<String> = Vec::with_capacity(rule.model_ids.len());
        let mut rule_seen_model_ids = HashSet::new();
        for raw_model_id in &rule.model_ids {
            let model_id = raw_model_id.trim().to_string();
            if model_id.is_empty() {
                return Err("modelRules[].modelIds cannot be empty".to_string());
            }
            if model_id.chars().any(char::is_control) {
                return Err("modelRules[].modelIds cannot contain control characters".to_string());
            }
            let model_key = model_id.to_ascii_lowercase();
            if !rule_seen_model_ids.insert(model_key.clone()) {
                continue;
            }
            if !seen_model_ids.insert(model_key) {
                return Err(format!("Duplicate rate limit modelId '{model_id}'"));
            }
            model_ids.push(model_id);
        }
        if model_ids.is_empty() {
            return Err("modelRules[].modelIds cannot be empty".to_string());
        }
        let rule_label = model_ids.join(", ");
        let mut limits = rule.limits();
        limits.normalize_fields();
        if limits.max_concurrent.is_none()
            && (limits.queue_size.is_some() || limits.queue_timeout_ms.is_some())
        {
            return Err(format!(
                "modelRules['{rule_label}'] queueSize and queueTimeoutMs require maxConcurrent to be set"
            ));
        }
        if !limits.is_active() {
            return Err(format!(
                "modelRules['{rule_label}'] must configure at least one rate limit"
            ));
        }
        normalized_rules.push(ChannelModelRateLimitRule {
            model_ids,
            scope: limits.scope,
            window_mode: limits.window_mode,
            rpm: limits.rpm,
            rph: limits.rph,
            rpd: limits.rpd,
            tpm: limits.tpm,
            max_concurrent: limits.max_concurrent,
            queue_size: limits.queue_size,
            queue_timeout_ms: limits.queue_timeout_ms,
        });
    }
    config.model_rules = normalized_rules;
    if !config.is_active() {
        return Ok(None);
    }
    Ok(Some(config))
}

// ---- subject keys -----------------------------------------------------------

/// Subject key for a custom-channel API key: `key:<first 16 hex of SHA-256>`.
/// Plaintext keys never enter runtime state, persisted state or DTOs.
pub fn credential_subject_key(raw_key: &str) -> String {
    let digest = Sha256::digest(raw_key.trim().as_bytes());
    format!("key:{}", hex::encode(&digest[..8]))
}

/// Subject key for a plugin provider account.
pub fn account_subject_key(account_key: &str) -> String {
    format!("acct:{}", account_key.trim())
}

/// Subject key for a channel-scoped configuration.
pub const CHANNEL_SUBJECT_KEY: &str = "";

/// Subject key for a model rule with channel scope:
/// `model:<lowercase model id>`.
pub fn model_channel_subject_key(model_id: &str) -> String {
    format!("model:{}", model_id.trim().to_ascii_lowercase())
}

/// Subject key for a model rule with per-credential scope:
/// `model:<lowercase model id>|<credential subject key>`.
pub fn model_credential_subject_key(model_id: &str, cred_subject_key: &str) -> String {
    format!(
        "model:{}|{}",
        model_id.trim().to_ascii_lowercase(),
        cred_subject_key
    )
}

/// Human-readable layer label used in rejection messages: model buckets are
/// prefixed with `model:` while every other subject belongs to the channel
/// default layer.
fn layer_display_label(subject_key: &str) -> String {
    match subject_key.strip_prefix("model:") {
        Some(rest) => {
            let model_id = rest.split('|').next().unwrap_or(rest);
            format!("Model '{model_id}'")
        }
        None => "Channel".to_string(),
    }
}

// ---- rejections -------------------------------------------------------------

/// Which limiter dimension rejected a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitDimension {
    Rpm,
    Rph,
    Rpd,
    Tpm,
    ConcurrencyQueueFull,
    ConcurrencyQueueTimeout,
}

/// Structured rejection returned by admission checks. Stage 2 uses it to build
/// a 429 response body and `Retry-After` header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitRejection {
    pub dimension: RateLimitDimension,
    pub limit: u64,
    pub current: u64,
    pub retry_after_secs: u64,
    pub message: String,
}

impl RateLimitRejection {
    /// Stable error code for the 429 response body.
    pub fn error_code(&self) -> &'static str {
        match self.dimension {
            RateLimitDimension::Rpm => "channel_rpm_exhausted",
            RateLimitDimension::Rph => "channel_rph_exhausted",
            RateLimitDimension::Rpd => "channel_rpd_exhausted",
            RateLimitDimension::Tpm => "channel_tpm_exhausted",
            RateLimitDimension::ConcurrencyQueueFull => "channel_queue_full",
            RateLimitDimension::ConcurrencyQueueTimeout => "channel_queue_timeout",
        }
    }
}

#[cfg(test)]
fn rate_limit_rejection(
    dimension: RateLimitDimension,
    limit: u64,
    current: u64,
    retry_after_secs: u64,
) -> RateLimitRejection {
    rate_limit_rejection_with_label("Channel", dimension, limit, current, retry_after_secs)
}

fn rate_limit_rejection_with_label(
    label: &str,
    dimension: RateLimitDimension,
    limit: u64,
    current: u64,
    retry_after_secs: u64,
) -> RateLimitRejection {
    let message = match dimension {
        RateLimitDimension::Rpm => {
            format!("{label} RPM limit {limit} reached ({current} requests in the last 60 seconds)")
        }
        RateLimitDimension::Rph => {
            format!("{label} RPH limit {limit} reached ({current} requests in the current hour window)")
        }
        RateLimitDimension::Rpd => {
            format!("{label} RPD limit {limit} reached ({current} requests in the current day window)")
        }
        RateLimitDimension::Tpm => {
            format!("{label} TPM limit {limit} reached ({current} tokens in the last 60 seconds)")
        }
        RateLimitDimension::ConcurrencyQueueFull => {
            format!("{label} concurrency queue is full ({current}/{limit})")
        }
        RateLimitDimension::ConcurrencyQueueTimeout => {
            format!("{label} concurrency queue wait timed out")
        }
    };
    RateLimitRejection {
        dimension,
        limit,
        current,
        retry_after_secs: retry_after_secs.max(1),
        message,
    }
}

fn update_best_rejection(
    best: &mut Option<RateLimitRejection>,
    candidate: RateLimitRejection,
) {
    if best
        .as_ref()
        .is_none_or(|current| candidate.retry_after_secs < current.retry_after_secs)
    {
        *best = Some(candidate);
    }
}

// ---- rate window state ------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct SubjectRateState {
    /// Millisecond timestamps of accepted requests in the last 60 seconds.
    rpm_timestamps: VecDeque<i64>,
    /// `(millisecond timestamp, tokens)` pairs in the last 60 seconds.
    tpm_events: VecDeque<(i64, u64)>,
    /// Local hour bucket key (`YYYY-MM-DD HH`) and its request count.
    fixed_hour_bucket: Option<String>,
    fixed_hour_count: u64,
    /// Local day bucket key (`YYYY-MM-DD`) and its request count.
    fixed_day_bucket: Option<String>,
    fixed_day_count: u64,
    /// Minute-index buckets (`unix_secs / 60`) used by sliding windows.
    minute_buckets: BTreeMap<i64, u64>,
}

impl SubjectRateState {
    fn prune_rpm(&mut self, now_ms: i64) {
        while self
            .rpm_timestamps
            .front()
            .is_some_and(|timestamp| now_ms - *timestamp >= 60_000)
        {
            self.rpm_timestamps.pop_front();
        }
    }

    fn rpm_count(&self, now_ms: i64) -> u64 {
        let cutoff = now_ms - 60_000;
        self.rpm_timestamps
            .iter()
            .filter(|timestamp| **timestamp > cutoff)
            .count() as u64
    }

    fn rpm_retry_after_secs(&self, now_ms: i64) -> u64 {
        let cutoff = now_ms - 60_000;
        self.rpm_timestamps
            .iter()
            .find(|timestamp| **timestamp > cutoff)
            .map(|timestamp| millis_retry_after_secs(*timestamp, now_ms))
            .unwrap_or(1)
    }

    fn prune_tpm(&mut self, now_ms: i64) {
        while self
            .tpm_events
            .front()
            .is_some_and(|(timestamp, _)| now_ms - *timestamp >= 60_000)
        {
            self.tpm_events.pop_front();
        }
    }

    fn tpm_sum(&self, now_ms: i64) -> u64 {
        let cutoff = now_ms - 60_000;
        self.tpm_events
            .iter()
            .filter(|(timestamp, _)| *timestamp > cutoff)
            .fold(0_u64, |total, (_, tokens)| total.saturating_add(*tokens))
    }

    fn tpm_retry_after_secs(&self, now_ms: i64) -> u64 {
        let cutoff = now_ms - 60_000;
        self.tpm_events
            .iter()
            .find(|(timestamp, _)| *timestamp > cutoff)
            .map(|(timestamp, _)| millis_retry_after_secs(*timestamp, now_ms))
            .unwrap_or(1)
    }

    fn sliding_minute_sum(&self, now_min: i64, window_minutes: i64) -> u64 {
        let cutoff = now_min - window_minutes;
        self.minute_buckets
            .iter()
            .filter(|(minute, _)| **minute > cutoff)
            .fold(0_u64, |total, (_, count)| total.saturating_add(*count))
    }

    fn sliding_retry_after_secs(&self, now_secs: i64, now_min: i64, window_minutes: i64) -> u64 {
        let cutoff = now_min - window_minutes;
        let Some((earliest_minute, _)) = self.minute_buckets.range((cutoff + 1)..).next() else {
            return 1;
        };
        let expires_at_secs = (*earliest_minute + window_minutes) * 60;
        (expires_at_secs - now_secs).max(1) as u64
    }

    fn rph_count(&self, mode: RateLimitWindowMode, hour_key: &str, now_min: i64) -> u64 {
        match mode {
            RateLimitWindowMode::Fixed => {
                if self.fixed_hour_bucket.as_deref() == Some(hour_key) {
                    self.fixed_hour_count
                } else {
                    0
                }
            }
            RateLimitWindowMode::Sliding => {
                self.sliding_minute_sum(now_min, SLIDING_HOUR_WINDOW)
            }
        }
    }

    fn rpd_count(&self, mode: RateLimitWindowMode, day_key: &str, now_min: i64) -> u64 {
        match mode {
            RateLimitWindowMode::Fixed => {
                if self.fixed_day_bucket.as_deref() == Some(day_key) {
                    self.fixed_day_count
                } else {
                    0
                }
            }
            RateLimitWindowMode::Sliding => {
                self.sliding_minute_sum(now_min, SLIDING_MINUTE_WINDOW)
            }
        }
    }

    fn record_request(&mut self, now_ms: i64, now_min: i64, hour_key: &str, day_key: &str) {
        self.prune_rpm(now_ms);
        self.rpm_timestamps.push_back(now_ms);
        // Keep the token window pruned even when only requests are recorded.
        self.prune_tpm(now_ms);

        if self.fixed_hour_bucket.as_deref() != Some(hour_key) {
            self.fixed_hour_bucket = Some(hour_key.to_string());
            self.fixed_hour_count = 0;
        }
        self.fixed_hour_count = self.fixed_hour_count.saturating_add(1);

        if self.fixed_day_bucket.as_deref() != Some(day_key) {
            self.fixed_day_bucket = Some(day_key.to_string());
            self.fixed_day_count = 0;
        }
        self.fixed_day_count = self.fixed_day_count.saturating_add(1);

        let cutoff = now_min - SLIDING_MINUTE_WINDOW;
        self.minute_buckets
            .retain(|minute, count| *minute > cutoff && *count > 0);
        let minute_count = self.minute_buckets.entry(now_min).or_insert(0);
        *minute_count = minute_count.saturating_add(1);
    }

    fn persisted_copy(&self, cutoff_minute: i64) -> Option<PersistedSubjectState> {
        let fixed_hour_bucket = if self.fixed_hour_count > 0 {
            self.fixed_hour_bucket.clone()
        } else {
            None
        };
        let fixed_day_bucket = if self.fixed_day_count > 0 {
            self.fixed_day_bucket.clone()
        } else {
            None
        };
        let minute_buckets: BTreeMap<i64, u64> = self
            .minute_buckets
            .iter()
            .filter(|(minute, count)| **minute > cutoff_minute && **count > 0)
            .map(|(minute, count)| (*minute, *count))
            .collect();
        if fixed_hour_bucket.is_none() && fixed_day_bucket.is_none() && minute_buckets.is_empty() {
            return None;
        }
        Some(PersistedSubjectState {
            fixed_hour_count: if fixed_hour_bucket.is_some() {
                self.fixed_hour_count
            } else {
                0
            },
            fixed_day_count: if fixed_day_bucket.is_some() {
                self.fixed_day_count
            } else {
                0
            },
            fixed_hour_bucket,
            fixed_day_bucket,
            minute_buckets,
        })
    }
}

/// Only the long-window buckets are persisted; RPM / TPM stay in memory.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedSubjectState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fixed_hour_bucket: Option<String>,
    #[serde(default)]
    fixed_hour_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fixed_day_bucket: Option<String>,
    #[serde(default)]
    fixed_day_count: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    minute_buckets: BTreeMap<i64, u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRateLimitState {
    #[serde(default)]
    channels: HashMap<String, HashMap<String, PersistedSubjectState>>,
}

fn millis_retry_after_secs(oldest_ts_ms: i64, now_ms: i64) -> u64 {
    let remaining_ms = (oldest_ts_ms + 60_000 - now_ms).max(1000);
    (((remaining_ms + 999) / 1000).max(1)) as u64
}

fn local_hour_bucket(now: &DateTime<Local>) -> String {
    now.format("%Y-%m-%d %H").to_string()
}

fn local_day_bucket(now: &DateTime<Local>) -> String {
    now.format("%Y-%m-%d").to_string()
}

fn seconds_until_next_local_hour(now: &DateTime<Local>) -> u64 {
    let elapsed = now.minute() as i64 * 60 + now.second() as i64;
    (3600 - elapsed).max(1) as u64
}

fn seconds_until_next_local_midnight(now: &DateTime<Local>) -> u64 {
    let next_day = now.date_naive() + Days::new(1);
    if let Some(next_midnight) = next_day.and_hms_opt(0, 0, 0) {
        let next_local = match Local.from_local_datetime(&next_midnight) {
            chrono::LocalResult::Single(value) => Some(value),
            chrono::LocalResult::Ambiguous(value, _) => Some(value),
            chrono::LocalResult::None => None,
        };
        if let Some(next_local) = next_local {
            let remaining = next_local.signed_duration_since(*now).num_seconds();
            return remaining.max(1) as u64;
        }
    }
    let elapsed = now.num_seconds_from_midnight() as i64;
    (86_400 - elapsed).max(1) as u64
}

// ---- concurrency limiter ----------------------------------------------------

/// Strict FIFO concurrency limiter with an optional bounded queue.
///
/// The inner state is shared through `Arc`, so a permit keeps releasing into
/// the limiter it was acquired from even after the runtime swaps in a rebuilt
/// limiter for a new configuration.
#[derive(Clone)]
pub struct ChannelConcurrencyLimiter {
    inner: Arc<ConcurrencyLimiterInner>,
}

struct ConcurrencyLimiterInner {
    capacity: u32,
    queue_size: Option<u32>,
    queue_timeout_ms: Option<u64>,
    /// Layer label ("Channel" or "Model '<id>'") used in rejection messages.
    label: String,
    state: Mutex<ConcurrencyState>,
}

#[derive(Default)]
struct ConcurrencyState {
    in_flight: u32,
    waiters: VecDeque<ConcurrencyWaiter>,
    next_waiter_id: u64,
}

struct ConcurrencyWaiter {
    id: u64,
    sender: oneshot::Sender<()>,
    granted: Arc<AtomicBool>,
}

fn desired_concurrency_limits(limits: &RateLimitRuleLimits) -> (u32, Option<u32>, Option<u64>) {
    (
        active_u32(limits.max_concurrent).unwrap_or(0),
        active_u32(limits.queue_size),
        active_limit(limits.queue_timeout_ms),
    )
}

/// RAII slot guard. Dropping it returns the slot to the FIFO queue or
/// decrements the in-flight count.
pub struct ChannelConcurrencyPermit {
    limiter: Option<ChannelConcurrencyLimiter>,
}

impl std::fmt::Debug for ChannelConcurrencyPermit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChannelConcurrencyPermit")
            .finish_non_exhaustive()
    }
}

impl Drop for ChannelConcurrencyPermit {
    fn drop(&mut self) {
        if let Some(limiter) = &self.limiter {
            limiter.release();
        }
    }
}

/// Ordered group of concurrency permits (one per admission layer). Dropping the
/// group returns every permit to its limiter; a failed second-layer acquisition
/// therefore never leaks the first layer's slot.
#[derive(Debug, Default)]
pub struct ChannelConcurrencyPermits(Vec<ChannelConcurrencyPermit>);

impl ChannelConcurrencyPermits {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn push(&mut self, permit: ChannelConcurrencyPermit) {
        self.0.push(permit);
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.into_vec());
    }

    pub(crate) fn into_vec(mut self) -> Vec<ChannelConcurrencyPermit> {
        std::mem::take(&mut self.0)
    }
}

impl Drop for ChannelConcurrencyPermits {
    fn drop(&mut self) {
        self.0.clear();
    }
}

struct ConcurrencyWaiterGuard {
    limiter: ChannelConcurrencyLimiter,
    waiter_id: u64,
    granted: Arc<AtomicBool>,
    active: bool,
}

impl Drop for ConcurrencyWaiterGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = lock_mutex(&self.limiter.inner.state);
        if let Some(index) = state
            .waiters
            .iter()
            .position(|waiter| waiter.id == self.waiter_id)
        {
            state.waiters.remove(index);
            return;
        }
        if self.granted.load(Ordering::Acquire) {
            // The slot was transferred to this waiter right as it timed out or
            // was cancelled; hand it to the next waiter (or drop in_flight).
            release_slot_locked(&mut state);
        }
    }
}

fn release_slot_locked(state: &mut ConcurrencyState) {
    while let Some(waiter) = state.waiters.pop_front() {
        if waiter.sender.send(()).is_ok() {
            waiter.granted.store(true, Ordering::Release);
            return;
        }
    }
    state.in_flight = state.in_flight.saturating_sub(1);
}

impl ChannelConcurrencyLimiter {
    /// Build a limiter from the concurrency fields of `config`.
    pub fn new(config: &ChannelRateLimitConfig) -> Self {
        Self::from_limits(&config.limits(), "Channel")
    }

    /// Build a limiter for one admission layer.
    fn from_limits(limits: &RateLimitRuleLimits, subject_key: &str) -> Self {
        let (capacity, queue_size, queue_timeout_ms) = desired_concurrency_limits(limits);
        let label = layer_display_label(subject_key);
        Self {
            inner: Arc::new(ConcurrencyLimiterInner {
                capacity,
                queue_size,
                queue_timeout_ms,
                label,
                state: Mutex::new(ConcurrencyState::default()),
            }),
        }
    }

    fn matches_limits(&self, limits: &RateLimitRuleLimits) -> bool {
        let (capacity, queue_size, queue_timeout_ms) = desired_concurrency_limits(limits);
        self.inner.capacity == capacity
            && self.inner.queue_size == queue_size
            && self.inner.queue_timeout_ms == queue_timeout_ms
    }

    /// Acquire one concurrency slot, waiting in FIFO order when saturated.
    ///
    /// Cancellation-safe: dropping the future or timing out after a slot was
    /// transferred immediately returns that slot to the limiter.
    pub async fn acquire(
        &self,
        config: &ChannelRateLimitConfig,
    ) -> Result<ChannelConcurrencyPermit, RateLimitRejection> {
        self.acquire_limits(&config.limits()).await
    }

    async fn acquire_limits(
        &self,
        limits: &RateLimitRuleLimits,
    ) -> Result<ChannelConcurrencyPermit, RateLimitRejection> {
        let timeout = active_limit(limits.queue_timeout_ms).map(Duration::from_millis);
        let label = self.inner.label.as_str();
        let (waiter_id, mut receiver, granted) = {
            let mut state = lock_mutex(&self.inner.state);
            if self.inner.capacity == 0 {
                return Err(rate_limit_rejection_with_label(
                    label,
                    RateLimitDimension::ConcurrencyQueueFull,
                    0,
                    0,
                    1,
                ));
            }
            if state.in_flight < self.inner.capacity {
                state.in_flight += 1;
                return Ok(ChannelConcurrencyPermit {
                    limiter: Some(self.clone()),
                });
            }
            let waiting = state.waiters.len() as u32;
            if let Some(queue_size) = self.inner.queue_size {
                if waiting >= queue_size {
                    let in_flight = state.in_flight;
                    let capacity = self.inner.capacity;
                    return Err(RateLimitRejection {
                        dimension: RateLimitDimension::ConcurrencyQueueFull,
                        limit: queue_size as u64,
                        current: waiting as u64,
                        retry_after_secs: 1,
                        message: format!(
                            "{label} concurrency queue is full ({waiting}/{queue_size} waiting; {in_flight}/{capacity} in flight)"
                        ),
                    });
                }
            }
            let waiter_id = state.next_waiter_id;
            state.next_waiter_id = state.next_waiter_id.wrapping_add(1);
            let (sender, receiver) = oneshot::channel();
            let granted = Arc::new(AtomicBool::new(false));
            state.waiters.push_back(ConcurrencyWaiter {
                id: waiter_id,
                sender,
                granted: granted.clone(),
            });
            (waiter_id, receiver, granted)
        };

        let mut guard = ConcurrencyWaiterGuard {
            limiter: self.clone(),
            waiter_id,
            granted,
            active: true,
        };
        let wait_result = match timeout {
            Some(timeout) => match tokio::time::timeout(timeout, &mut receiver).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) => Err(false),
                Err(_) => Err(true),
            },
            None => match (&mut receiver).await {
                Ok(()) => Ok(()),
                Err(_) => Err(false),
            },
        };
        match wait_result {
            Ok(()) => {
                guard.active = false;
                Ok(ChannelConcurrencyPermit {
                    limiter: Some(self.clone()),
                })
            }
            Err(timed_out) => {
                drop(guard);
                let (in_flight, _) = self.stats();
                let limit = self.inner.capacity as u64;
                let current = in_flight as u64;
                if timed_out {
                    Err(RateLimitRejection {
                        dimension: RateLimitDimension::ConcurrencyQueueTimeout,
                        limit,
                        current,
                        retry_after_secs: 1,
                        message: format!(
                            "{label} concurrency queue wait timed out after {}ms",
                            timeout.unwrap_or_default().as_millis()
                        ),
                    })
                } else {
                    Err(RateLimitRejection {
                        dimension: RateLimitDimension::ConcurrencyQueueTimeout,
                        limit,
                        current,
                        retry_after_secs: 1,
                        message: format!("{label} concurrency queue wait was cancelled"),
                    })
                }
            }
        }
    }

    /// Try to take a concurrency slot without queueing.
    ///
    /// Returns `None` when the layer is saturated or someone is already
    /// waiting (strict FIFO: a new caller never jumps an existing queue).
    pub fn try_acquire_immediate(&self) -> Option<ChannelConcurrencyPermit> {
        let mut state = lock_mutex(&self.inner.state);
        if self.inner.capacity > 0
            && state.in_flight < self.inner.capacity
            && state.waiters.is_empty()
        {
            state.in_flight += 1;
            return Some(ChannelConcurrencyPermit {
                limiter: Some(self.clone()),
            });
        }
        None
    }

    fn release(&self) {
        let mut state = lock_mutex(&self.inner.state);
        release_slot_locked(&mut state);
    }

    /// Current `(in_flight, waiting)` counts.
    pub fn stats(&self) -> (u32, u32) {
        let state = lock_mutex(&self.inner.state);
        (state.in_flight, state.waiters.len() as u32)
    }
}

// ---- evaluation and observability DTOs --------------------------------------

/// Result of evaluating one subject (channel or credential) against its config.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubjectRateLimitEvaluation {
    pub exhausted: bool,
    /// Highest utilization ratio across configured dimensions (0.0..=1.0).
    pub max_ratio: f64,
    pub rejection: Option<RateLimitRejection>,
    /// True when the concurrency limit is saturated (`in_flight >= maxConcurrent`),
    /// so a new request would have to wait in the queue instead of running now.
    pub concurrency_busy: bool,
    /// Current queue depth when `concurrency_busy` is true; 0 otherwise.
    pub concurrency_waiting: u32,
}

/// Result of evaluating a whole channel (including per-credential aggregation).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChannelRateLimitEvaluation {
    pub exhausted: bool,
    /// Lowest ratio among non-exhausted subjects when at least one is free.
    pub max_ratio: f64,
    /// Shortest wait until a subject frees up when every subject is exhausted.
    pub retry_after_secs: u64,
    pub rejection: Option<RateLimitRejection>,
    /// True when every non-exhausted subject is concurrency-saturated and a
    /// request would have to queue. False as soon as any subject has a free slot.
    pub concurrency_busy: bool,
    /// Shallowest queue among the busy subjects when `concurrency_busy` is true.
    pub concurrency_waiting: u32,
}

/// Live status of one configured rate dimension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRateLimitDimensionStatus {
    pub current: u64,
    pub limit: u64,
    pub remaining: u64,
    pub reset_in_secs: Option<u64>,
    pub exhausted: bool,
}

/// Live status of one subject's concurrency limiter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelConcurrencyStatus {
    pub in_flight: u32,
    pub waiting: u32,
    pub max_concurrent: u32,
    pub queue_size: Option<u32>,
    pub queue_timeout_ms: Option<u64>,
    pub exhausted: bool,
}

/// Live status of one subject (channel scope uses the empty subject key).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectRateLimitStatus {
    pub subject_key: String,
    #[serde(default)]
    pub label: Option<String>,
    pub exhausted: bool,
    #[serde(default)]
    pub rpm: Option<ChannelRateLimitDimensionStatus>,
    #[serde(default)]
    pub rph: Option<ChannelRateLimitDimensionStatus>,
    #[serde(default)]
    pub rpd: Option<ChannelRateLimitDimensionStatus>,
    #[serde(default)]
    pub tpm: Option<ChannelRateLimitDimensionStatus>,
    #[serde(default)]
    pub concurrency: Option<ChannelConcurrencyStatus>,
}

/// Live status of one per-model rate limit rule of a channel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRateLimitStatus {
    pub model_id: String,
    pub scope: RateLimitScope,
    pub window_mode: RateLimitWindowMode,
    pub exhausted: bool,
    #[serde(default)]
    pub overall: Option<SubjectRateLimitStatus>,
    #[serde(default)]
    pub subjects: Vec<SubjectRateLimitStatus>,
}

/// Live status of one channel's rate limiter configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRateLimitStatus {
    pub channel_id: String,
    #[serde(default)]
    pub config: Option<ChannelRateLimitConfig>,
    pub exhausted: bool,
    #[serde(default)]
    pub overall: Option<SubjectRateLimitStatus>,
    #[serde(default)]
    pub subjects: Vec<SubjectRateLimitStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelRateLimitStatus>,
}

fn dimension_status(
    current: u64,
    limit: u64,
    reset_in_secs: Option<u64>,
) -> ChannelRateLimitDimensionStatus {
    ChannelRateLimitDimensionStatus {
        current,
        limit,
        remaining: limit.saturating_sub(current),
        reset_in_secs: reset_in_secs.map(|seconds| seconds.max(1)),
        exhausted: current >= limit,
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_rate_windows(
    existing: Option<&SubjectRateState>,
    subject_key: &str,
    limits: &RateLimitRuleLimits,
    now: &DateTime<Local>,
    now_ms: i64,
    now_secs: i64,
    now_min: i64,
    hour_key: &str,
    day_key: &str,
) -> (f64, Option<RateLimitRejection>) {
    let label = layer_display_label(subject_key);
    let mut max_ratio = 0.0_f64;
    let mut rejection: Option<RateLimitRejection> = None;
    if let Some(limit) = active_limit(limits.rpm) {
        let current = existing.map(|state| state.rpm_count(now_ms)).unwrap_or(0);
        max_ratio = max_ratio.max((current as f64 / limit as f64).clamp(0.0, 1.0));
        if current >= limit && rejection.is_none() {
            let retry_after_secs = existing
                .map(|state| state.rpm_retry_after_secs(now_ms))
                .unwrap_or(1);
            rejection = Some(rate_limit_rejection_with_label(
                &label,
                RateLimitDimension::Rpm,
                limit,
                current,
                retry_after_secs,
            ));
        }
    }
    if let Some(limit) = active_limit(limits.rph) {
        let current = existing
            .map(|state| state.rph_count(limits.window_mode, hour_key, now_min))
            .unwrap_or(0);
        max_ratio = max_ratio.max((current as f64 / limit as f64).clamp(0.0, 1.0));
        if current >= limit && rejection.is_none() {
            let retry_after_secs = match limits.window_mode {
                RateLimitWindowMode::Fixed => seconds_until_next_local_hour(now),
                RateLimitWindowMode::Sliding => existing
                    .map(|state| {
                        state.sliding_retry_after_secs(now_secs, now_min, SLIDING_HOUR_WINDOW)
                    })
                    .unwrap_or(1),
            };
            rejection = Some(rate_limit_rejection_with_label(
                &label,
                RateLimitDimension::Rph,
                limit,
                current,
                retry_after_secs,
            ));
        }
    }
    if let Some(limit) = active_limit(limits.rpd) {
        let current = existing
            .map(|state| state.rpd_count(limits.window_mode, day_key, now_min))
            .unwrap_or(0);
        max_ratio = max_ratio.max((current as f64 / limit as f64).clamp(0.0, 1.0));
        if current >= limit && rejection.is_none() {
            let retry_after_secs = match limits.window_mode {
                RateLimitWindowMode::Fixed => seconds_until_next_local_midnight(now),
                RateLimitWindowMode::Sliding => existing
                    .map(|state| {
                        state.sliding_retry_after_secs(now_secs, now_min, SLIDING_MINUTE_WINDOW)
                    })
                    .unwrap_or(1),
            };
            rejection = Some(rate_limit_rejection_with_label(
                &label,
                RateLimitDimension::Rpd,
                limit,
                current,
                retry_after_secs,
            ));
        }
    }
    if let Some(limit) = active_limit(limits.tpm) {
        let current = existing.map(|state| state.tpm_sum(now_ms)).unwrap_or(0);
        max_ratio = max_ratio.max((current as f64 / limit as f64).clamp(0.0, 1.0));
        if current >= limit && rejection.is_none() {
            let retry_after_secs = existing
                .map(|state| state.tpm_retry_after_secs(now_ms))
                .unwrap_or(1);
            rejection = Some(rate_limit_rejection_with_label(
                &label,
                RateLimitDimension::Tpm,
                limit,
                current,
                retry_after_secs,
            ));
        }
    }
    (max_ratio, rejection)
}

// ---- runtime ----------------------------------------------------------------

struct RuntimeState {
    /// `channel_id -> subject_key -> window state`.
    rate: HashMap<String, HashMap<String, SubjectRateState>>,
    /// `channel_id -> subject_key -> concurrency limiter`.
    concurrency: HashMap<String, HashMap<String, ChannelConcurrencyLimiter>>,
    dirty: bool,
    last_flush_schedule: Option<Instant>,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            rate: HashMap::new(),
            concurrency: HashMap::new(),
            dirty: false,
            last_flush_schedule: None,
        }
    }
}

impl RuntimeState {
    fn to_persisted(&self, cutoff_minute: i64) -> PersistedRateLimitState {
        let mut channels = HashMap::new();
        for (channel_id, subjects) in &self.rate {
            let mut persisted_subjects = HashMap::new();
            for (subject_key, state) in subjects {
                if let Some(persisted) = state.persisted_copy(cutoff_minute) {
                    persisted_subjects.insert(subject_key.clone(), persisted);
                }
            }
            if !persisted_subjects.is_empty() {
                channels.insert(channel_id.clone(), persisted_subjects);
            }
        }
        PersistedRateLimitState { channels }
    }
}

#[derive(Clone, Debug, Default)]
struct ConfigCacheSnapshot {
    loaded_generation: u64,
    configs: HashMap<String, ChannelRateLimitConfig>,
}

struct RuntimeShared {
    state_path: PathBuf,
    state: Mutex<RuntimeState>,
    flush_lock: Mutex<()>,
    /// Process-wide generation the snapshot was loaded from plus every active
    /// channel config found in SQLite at that generation.
    config_cache: RwLock<ConfigCacheSnapshot>,
    /// Fast atomic mirror of "the loaded snapshot has at least one config".
    has_any_config: AtomicBool,
}

/// Unified rate limit runtime shared by gateway requests and Tauri commands.
pub struct ChannelRateLimitRuntime {
    shared: Arc<RuntimeShared>,
}

impl ChannelRateLimitRuntime {
    /// Create the runtime and load persisted long-window state when present.
    /// Missing or corrupt files degrade to an empty state.
    pub fn new(state_path: PathBuf) -> Self {
        let state = load_persisted_state(&state_path);
        Self {
            shared: Arc::new(RuntimeShared {
                state_path,
                state: Mutex::new(state),
                flush_lock: Mutex::new(()),
                config_cache: RwLock::new(ConfigCacheSnapshot::default()),
                has_any_config: AtomicBool::new(false),
            }),
        }
    }

    fn refresh_config_cache(&self, db: &SqliteDbState) {
        let generation = RATE_LIMIT_CONFIG_GENERATION.load(Ordering::Acquire);
        {
            let snapshot = self
                .shared
                .config_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if snapshot.loaded_generation == generation {
                return;
            }
        }
        let mut configs = HashMap::new();
        let settings = match store::get_plugin_settings(db) {
            Ok(settings) => settings,
            Err(error) => {
                log::warn!("Failed to load plugin rate limit configs: {error}");
                // Keep the previous snapshot and generation so a transient
                // SQLite error is retried instead of caching an empty config.
                return;
            }
        };
        for (provider_id, config) in settings.provider_rate_limits {
            if config.is_active() {
                configs.insert(provider_id, config);
            }
        }
        let records = match custom_channels::list_custom_channel_records(db) {
            Ok(records) => records,
            Err(error) => {
                log::warn!("Failed to load custom channel rate limit configs: {error}");
                return;
            }
        };
        for record in records {
            if let Some(config) = record.rate_limit.filter(ChannelRateLimitConfig::is_active) {
                configs.insert(record.id, config);
            }
        }
        let has_any = !configs.is_empty();
        let mut snapshot = self
            .shared
            .config_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if snapshot.loaded_generation > generation {
            // A concurrent call already loaded a newer generation.
            return;
        }
        snapshot.configs = configs;
        snapshot.loaded_generation = generation;
        self.shared
            .has_any_config
            .store(has_any, Ordering::Release);
    }

    /// Cached active configuration of one plugin provider or custom channel.
    ///
    /// Steady state is a single atomic generation read plus a read lock on the
    /// in-memory snapshot: no SQLite lock and no file IO.
    pub fn get_cached_channel_config(
        &self,
        db: &SqliteDbState,
        channel_id: &str,
    ) -> Option<ChannelRateLimitConfig> {
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            return None;
        }
        let generation = RATE_LIMIT_CONFIG_GENERATION.load(Ordering::Acquire);
        {
            let snapshot = self
                .shared
                .config_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if snapshot.loaded_generation == generation {
                if !self.shared.has_any_config.load(Ordering::Acquire) {
                    return None;
                }
                return snapshot.configs.get(channel_id).cloned();
            }
        }
        self.refresh_config_cache(db);
        let snapshot = self
            .shared
            .config_cache
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.shared.has_any_config.load(Ordering::Acquire) {
            return None;
        }
        snapshot.configs.get(channel_id).cloned()
    }

    /// Whether any channel currently has an active rate limit configuration.
    /// When false, callers on the hot path can skip all per-request lookups.
    pub fn has_any_active_config(&self, db: &SqliteDbState) -> bool {
        let generation = RATE_LIMIT_CONFIG_GENERATION.load(Ordering::Acquire);
        {
            let snapshot = self
                .shared
                .config_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if snapshot.loaded_generation == generation {
                return self.shared.has_any_config.load(Ordering::Acquire);
            }
        }
        self.refresh_config_cache(db);
        self.shared.has_any_config.load(Ordering::Acquire)
    }

    /// Path of the persisted state file.
    pub fn state_path(&self) -> &Path {
        &self.shared.state_path
    }

    /// Atomically check every enabled rate dimension and record one request.
    ///
    /// All-or-nothing: when any dimension is exhausted no window is mutated.
    pub fn try_acquire_rate(
        &self,
        channel_id: &str,
        subject_key: &str,
        config: &ChannelRateLimitConfig,
    ) -> Result<(), RateLimitRejection> {
        let limits = config.limits();
        self.try_acquire_rate_layers(channel_id, &[(subject_key, &limits)])
    }

    /// Atomically check every configured rate dimension of every layer and, only
    /// when all layers pass, record one request in each layer. Any rejection
    /// leaves every layer untouched.
    pub fn try_acquire_rate_layers(
        &self,
        channel_id: &str,
        layers: &[(&str, &RateLimitRuleLimits)],
    ) -> Result<(), RateLimitRejection> {
        self.shared
            .try_acquire_rate_layers_at(channel_id, layers, &Local::now())
    }

    /// Add tokens to the 60-second TPM window after a request completes.
    pub fn record_tokens(&self, channel_id: &str, subject_key: &str, total_tokens: u64) {
        if total_tokens == 0 {
            return;
        }
        self.shared.record_tokens_at(
            channel_id,
            subject_key,
            total_tokens,
            Local::now().timestamp_millis(),
        );
    }

    /// Acquire one concurrency slot for the subject. When the configuration
    /// has no concurrency limit, the returned permit is a no-op.
    pub async fn acquire_concurrency(
        &self,
        channel_id: &str,
        subject_key: &str,
        config: &ChannelRateLimitConfig,
    ) -> Result<ChannelConcurrencyPermit, RateLimitRejection> {
        if !config.has_concurrency_limit() {
            return Ok(ChannelConcurrencyPermit { limiter: None });
        }
        let limits = config.limits();
        let permits = self
            .acquire_concurrency_layers(channel_id, &[(subject_key, &limits)])
            .await?;
        Ok(permits
            .into_vec()
            .pop()
            .unwrap_or(ChannelConcurrencyPermit { limiter: None }))
    }

    /// Acquire one concurrency permit per layer in order. Layers without a
    /// concurrency limit still receive a no-op permit so the result stays
    /// aligned with `layers`. When a later layer fails, every permit acquired
    /// earlier is dropped (released) before returning the rejection.
    pub async fn acquire_concurrency_layers(
        &self,
        channel_id: &str,
        layers: &[(&str, &RateLimitRuleLimits)],
    ) -> Result<ChannelConcurrencyPermits, RateLimitRejection> {
        let mut permits = Vec::with_capacity(layers.len());
        for &(subject_key, limits) in layers {
            if !limits.has_concurrency_limit() {
                permits.push(ChannelConcurrencyPermit { limiter: None });
                continue;
            }
            let limiter = self
                .shared
                .concurrency_limiter_for(channel_id, subject_key, limits);
            let permit = limiter.acquire_limits(limits).await?;
            permits.push(permit);
        }
        Ok(ChannelConcurrencyPermits(permits))
    }

    /// Try to acquire every concurrency layer without waiting. Layers without
    /// a concurrency limit receive a no-op permit. When any layer is busy the
    /// permits already acquired for earlier layers are dropped immediately and
    /// `None` is returned.
    pub fn try_acquire_concurrency_layers_immediate(
        &self,
        channel_id: &str,
        layers: &[(&str, &RateLimitRuleLimits)],
    ) -> Option<ChannelConcurrencyPermits> {
        let mut permits = Vec::with_capacity(layers.len());
        for &(subject_key, limits) in layers {
            if !limits.has_concurrency_limit() {
                permits.push(ChannelConcurrencyPermit { limiter: None });
                continue;
            }
            let limiter = self
                .shared
                .concurrency_limiter_for(channel_id, subject_key, limits);
            let Some(permit) = limiter.try_acquire_immediate() else {
                drop(permits);
                return None;
            };
            permits.push(permit);
        }
        Some(ChannelConcurrencyPermits(permits))
    }

    /// Rebuild or remove concurrency limiters for a channel after its config
    /// changed, covering both the channel default layer and every model rule.
    /// Old in-flight permits release into the orphaned limiter.
    pub fn sync_channel_config(&self, channel_id: &str, config: Option<&ChannelRateLimitConfig>) {
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            return;
        }
        let mut guard = lock_mutex(&self.shared.state);
        let Some(config) = config.filter(|config| config.has_any_concurrency_limit()) else {
            guard.concurrency.remove(channel_id);
            return;
        };
        let default_limits = config.limits();
        let channel_limits = default_limits
            .has_concurrency_limit()
            .then_some(default_limits);
        let model_rules: Vec<(String, RateLimitRuleLimits)> = config
            .model_rules
            .iter()
            .flat_map(|rule| {
                let limits = rule.limits();
                rule.model_ids
                    .iter()
                    .map(move |model_id| (model_id.trim().to_ascii_lowercase(), limits.clone()))
            })
            .collect();
        let mut desired_channel_scoped: HashMap<String, RateLimitRuleLimits> = HashMap::new();
        if let Some(limits) = channel_limits.as_ref() {
            if limits.scope == RateLimitScope::Channel {
                desired_channel_scoped.insert(CHANNEL_SUBJECT_KEY.to_string(), limits.clone());
            }
        }
        for (model_lower, limits) in &model_rules {
            if limits.has_concurrency_limit() && limits.scope == RateLimitScope::Channel {
                desired_channel_scoped
                    .insert(model_channel_subject_key(model_lower), limits.clone());
            }
        }
        let channel_entry = guard.concurrency.entry(channel_id.to_string()).or_default();
        channel_entry.retain(|subject_key, limiter| {
            if let Some(limits) = desired_channel_scoped.get(subject_key) {
                if !limiter.matches_limits(limits) {
                    *limiter = ChannelConcurrencyLimiter::from_limits(limits, subject_key);
                }
                return true;
            }
            if subject_key.is_empty() {
                return false;
            }
            if let Some(rest) = subject_key.strip_prefix("model:") {
                if let Some((model_part, _credential_part)) = rest.split_once('|') {
                    return model_rules
                        .iter()
                        .find(|(model_lower, _)| model_lower == model_part)
                        .is_some_and(|(_, limits)| {
                            if limits.has_concurrency_limit()
                                && limits.scope == RateLimitScope::PerCredential
                            {
                                if !limiter.matches_limits(limits) {
                                    *limiter = ChannelConcurrencyLimiter::from_limits(
                                        limits,
                                        subject_key,
                                    );
                                }
                                true
                            } else {
                                false
                            }
                        });
                }
                return false;
            }
            match channel_limits.as_ref() {
                Some(limits) if limits.scope == RateLimitScope::PerCredential => {
                    if !limiter.matches_limits(limits) {
                        *limiter = ChannelConcurrencyLimiter::from_limits(limits, subject_key);
                    }
                    true
                }
                _ => false,
            }
        });
        for (subject_key, limits) in desired_channel_scoped {
            let needs_insert = channel_entry
                .get(&subject_key)
                .is_none_or(|existing| !existing.matches_limits(&limits));
            if needs_insert {
                channel_entry.insert(
                    subject_key.clone(),
                    ChannelConcurrencyLimiter::from_limits(&limits, &subject_key),
                );
            }
        }
        if channel_entry.is_empty() {
            guard.concurrency.remove(channel_id);
        }
    }

    /// Sync runtime limiters and clean counters after a channel rate limit save.
    ///
    /// Clearing a config wipes every counter of the channel so re-enabling it
    /// starts fresh; changing a config keeps the current counters (raising or
    /// lowering a limit must not lose usage), except for model rules removed by
    /// the edit whose own buckets are dropped. The channel default bucket and
    /// every surviving model bucket stay untouched.
    pub fn apply_saved_config(
        &self,
        channel_id: &str,
        previous: Option<&ChannelRateLimitConfig>,
        saved: Option<&ChannelRateLimitConfig>,
    ) {
        self.sync_channel_config(channel_id, saved);
        if saved.is_none() {
            if let Err(error) = self.reset_channel(channel_id, None) {
                log::warn!(
                    "Failed to reset channel rate limit counters for '{channel_id}': {error}"
                );
            }
        } else if let Err(error) = self.clear_removed_model_buckets(channel_id, previous, saved) {
            log::warn!(
                "Failed to clear removed model rate limit buckets for '{channel_id}': {error}"
            );
        }
    }

    /// Evaluate one subject for candidate routing / load balancing.
    pub fn evaluate_subject(
        &self,
        channel_id: &str,
        subject_key: &str,
        config: &ChannelRateLimitConfig,
    ) -> SubjectRateLimitEvaluation {
        let limits = config.limits();
        self.shared
            .evaluate_subject_limits_at(channel_id, subject_key, &limits, &Local::now())
    }

    /// Evaluate one credential jointly against every layer of a request. The
    /// credential is exhausted when any layer rejects it; `max_ratio` is the
    /// highest utilization across layers.
    pub fn evaluate_credential_layers(
        &self,
        channel_id: &str,
        layers: &[(&str, &RateLimitRuleLimits)],
    ) -> SubjectRateLimitEvaluation {
        let now = Local::now();
        let mut max_ratio = 0.0_f64;
        let mut best_rejection: Option<RateLimitRejection> = None;
        let mut any_layer = false;
        let mut concurrency_busy = false;
        let mut concurrency_waiting = 0_u32;
        for (subject_key, limits) in layers {
            if !limits.is_active() {
                continue;
            }
            any_layer = true;
            let evaluation =
                self.shared
                    .evaluate_subject_limits_at(channel_id, subject_key, limits, &now);
            max_ratio = max_ratio.max(evaluation.max_ratio);
            concurrency_busy |= evaluation.concurrency_busy;
            concurrency_waiting = concurrency_waiting.max(evaluation.concurrency_waiting);
            if let Some(rejection) = evaluation.rejection {
                update_best_rejection(&mut best_rejection, rejection);
            }
        }
        if !any_layer {
            return SubjectRateLimitEvaluation::default();
        }
        SubjectRateLimitEvaluation {
            exhausted: best_rejection.is_some(),
            max_ratio,
            rejection: best_rejection,
            concurrency_busy,
            concurrency_waiting,
        }
    }

    /// Evaluate a whole channel, aggregating per-credential subjects when the
    /// configuration uses `PerCredential` scope.
    pub fn evaluate_channel(
        &self,
        channel_id: &str,
        config: &ChannelRateLimitConfig,
        active_subject_keys: &[String],
    ) -> ChannelRateLimitEvaluation {
        self.evaluate_channel_for_models(channel_id, config, active_subject_keys, &[])
    }

    /// Evaluate a channel for a request touching `candidate_models`, applying
    /// the channel default layer and the matched model rule together.
    pub fn evaluate_channel_for_models(
        &self,
        channel_id: &str,
        config: &ChannelRateLimitConfig,
        active_subject_keys: &[String],
        candidate_models: &[&str],
    ) -> ChannelRateLimitEvaluation {
        if !config.is_active() {
            return ChannelRateLimitEvaluation::default();
        }
        self.shared.evaluate_channel_for_models_at(
            channel_id,
            config,
            active_subject_keys,
            candidate_models,
            &Local::now(),
        )
    }

    /// Build the live status snapshot for a channel.
    ///
    /// `subjects` supplies `(subject_key, label)` pairs for `PerCredential`
    /// configurations; `Channel` scope ignores it and evaluates the empty key.
    pub fn get_channel_status(
        &self,
        channel_id: &str,
        config: Option<&ChannelRateLimitConfig>,
        subjects: &[(String, Option<String>)],
    ) -> ChannelRateLimitStatus {
        self.shared
            .get_channel_status_at(channel_id, config, subjects, &Local::now())
    }

    /// Clear rate counters for a channel (or one subject) and persist the
    /// change. Concurrency slots currently in flight are not affected.
    pub fn reset_channel(
        &self,
        channel_id: &str,
        subject_key: Option<&str>,
    ) -> Result<(), String> {
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            return Err("Channel id cannot be empty".to_string());
        }
        {
            let mut guard = lock_mutex(&self.shared.state);
            let changed = match subject_key {
                Some(key) => {
                    let removed = guard
                        .rate
                        .get_mut(channel_id)
                        .and_then(|subjects| subjects.remove(key))
                        .is_some();
                    if guard
                        .rate
                        .get(channel_id)
                        .is_some_and(|subjects| subjects.is_empty())
                    {
                        guard.rate.remove(channel_id);
                    }
                    removed
                }
                None => guard.rate.remove(channel_id).is_some(),
            };
            if changed {
                guard.dirty = true;
            }
        }
        self.shared.flush_sync()
    }

    /// Persist dirty state synchronously.
    pub fn flush(&self) -> Result<(), String> {
        self.shared.flush_sync()
    }

    /// Clear the request/token counters of model rule buckets that existed in
    /// `previous` but are no longer part of `next`, keeping the channel
    /// default bucket and every surviving model bucket untouched.
    pub fn clear_removed_model_buckets(
        &self,
        channel_id: &str,
        previous: Option<&ChannelRateLimitConfig>,
        next: Option<&ChannelRateLimitConfig>,
    ) -> Result<(), String> {
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            return Ok(());
        }
        let Some(previous) = previous.filter(|config| config.is_active()) else {
            return Ok(());
        };
        let next_model_ids: HashSet<String> = next
            .filter(|config| config.is_active())
            .map(|config| {
                config
                    .model_rules
                    .iter()
                    .flat_map(|rule| rule.model_ids.iter())
                    .map(|model_id| model_id.trim().to_ascii_lowercase())
                    .filter(|model_id| !model_id.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let removed: HashSet<String> = previous
            .model_rules
            .iter()
            .flat_map(|rule| rule.model_ids.iter())
            .map(|model_id| model_id.trim().to_ascii_lowercase())
            .filter(|model_id| !model_id.is_empty() && !next_model_ids.contains(model_id))
            .collect();
        if removed.is_empty() {
            return Ok(());
        }
        let subject_matches_removed = |subject_key: &str| -> bool {
            let Some(rest) = subject_key.strip_prefix("model:") else {
                return false;
            };
            let model_part = rest.split('|').next().unwrap_or(rest);
            removed.contains(model_part)
        };
        let changed = {
            let mut guard = lock_mutex(&self.shared.state);
            let Some(subjects) = guard.rate.get_mut(channel_id) else {
                return Ok(());
            };
            let before = subjects.len();
            subjects.retain(|subject_key, _| !subject_matches_removed(subject_key));
            let changed = subjects.len() != before;
            if subjects.is_empty() {
                guard.rate.remove(channel_id);
            }
            if changed {
                guard.dirty = true;
            }
            changed
        };
        if changed {
            self.shared.flush_sync()?;
        }
        Ok(())
    }

    /// Persist state only when something changed since the last flush.
    pub fn flush_if_dirty(&self) -> Result<(), String> {
        let dirty = lock_mutex(&self.shared.state).dirty;
        if !dirty {
            return Ok(());
        }
        self.shared.flush_sync()
    }

    #[cfg(test)]
    pub(crate) fn total_tpm_event_count(&self, channel_id: &str) -> usize {
        let guard = lock_mutex(&self.shared.state);
        guard
            .rate
            .get(channel_id)
            .map(|subjects| {
                subjects
                    .values()
                    .map(|subject| subject.tpm_events.len())
                    .sum()
            })
            .unwrap_or(0)
    }
}

impl RuntimeShared {
    #[cfg(test)]
    fn try_acquire_rate_at(
        self: &Arc<Self>,
        channel_id: &str,
        subject_key: &str,
        config: &ChannelRateLimitConfig,
        now: &DateTime<Local>,
    ) -> Result<(), RateLimitRejection> {
        let limits = config.limits();
        self.try_acquire_rate_layers_at(channel_id, &[(subject_key, &limits)], now)
    }

    fn try_acquire_rate_layers_at(
        self: &Arc<Self>,
        channel_id: &str,
        layers: &[(&str, &RateLimitRuleLimits)],
        now: &DateTime<Local>,
    ) -> Result<(), RateLimitRejection> {
        let active_layers: Vec<(&str, &RateLimitRuleLimits)> = layers
            .iter()
            .copied()
            .filter(|(_, limits)| limits.has_rate_limits())
            .collect();
        if active_layers.is_empty() {
            return Ok(());
        }
        let now_ms = now.timestamp_millis();
        let now_secs = now.timestamp();
        let now_min = now_secs.div_euclid(60);
        let hour_key = local_hour_bucket(now);
        let day_key = local_day_bucket(now);

        let should_schedule_flush = {
            let mut guard = lock_mutex(&self.state);
            // Phase 1: validate every layer without mutating any window.
            for &(subject_key, limits) in &active_layers {
                let existing = guard
                    .rate
                    .get(channel_id)
                    .and_then(|subjects| subjects.get(subject_key));
                let (_, rejection) = evaluate_rate_windows(
                    existing,
                    subject_key,
                    limits,
                    now,
                    now_ms,
                    now_secs,
                    now_min,
                    &hour_key,
                    &day_key,
                );
                if let Some(rejection) = rejection {
                    return Err(rejection);
                }
            }
            // Phase 2: record the request in every layer.
            for &(subject_key, _) in &active_layers {
                let state = guard
                    .rate
                    .entry(channel_id.to_string())
                    .or_default()
                    .entry(subject_key.to_string())
                    .or_default();
                state.record_request(now_ms, now_min, &hour_key, &day_key);
            }
            guard.dirty = true;
            let now_instant = Instant::now();
            let should_schedule = guard.last_flush_schedule.is_none_or(|last| {
                now_instant.duration_since(last) >= FLUSH_INTERVAL
            });
            if should_schedule {
                guard.last_flush_schedule = Some(now_instant);
            }
            should_schedule
        };

        if should_schedule_flush {
            self.spawn_background_flush();
        }
        Ok(())
    }

    fn record_tokens_at(
        &self,
        channel_id: &str,
        subject_key: &str,
        total_tokens: u64,
        now_ms: i64,
    ) {
        let mut guard = lock_mutex(&self.state);
        let state = guard
            .rate
            .entry(channel_id.to_string())
            .or_default()
            .entry(subject_key.to_string())
            .or_default();
        state.prune_tpm(now_ms);
        state.tpm_events.push_back((now_ms, total_tokens));
    }

    fn concurrency_limiter_for(
        &self,
        channel_id: &str,
        subject_key: &str,
        limits: &RateLimitRuleLimits,
    ) -> ChannelConcurrencyLimiter {
        let mut guard = lock_mutex(&self.state);
        let channel_entry = guard
            .concurrency
            .entry(channel_id.to_string())
            .or_default();
        let needs_rebuild = channel_entry
            .get(subject_key)
            .is_none_or(|existing| !existing.matches_limits(limits));
        if needs_rebuild {
            channel_entry.insert(
                subject_key.to_string(),
                ChannelConcurrencyLimiter::from_limits(limits, subject_key),
            );
        }
        channel_entry
            .get(subject_key)
            .cloned()
            .expect("concurrency limiter inserted above")
    }

    fn evaluate_subject_limits_at(
        &self,
        channel_id: &str,
        subject_key: &str,
        limits: &RateLimitRuleLimits,
        now: &DateTime<Local>,
    ) -> SubjectRateLimitEvaluation {
        if !limits.is_active() {
            return SubjectRateLimitEvaluation::default();
        }
        let now_ms = now.timestamp_millis();
        let now_secs = now.timestamp();
        let now_min = now_secs.div_euclid(60);
        let hour_key = local_hour_bucket(now);
        let day_key = local_day_bucket(now);
        let label = layer_display_label(subject_key);

        let (mut max_ratio, mut rejection, limiter) = {
            let guard = lock_mutex(&self.state);
            let existing = guard
                .rate
                .get(channel_id)
                .and_then(|subjects| subjects.get(subject_key));
            let (max_ratio, rejection) = evaluate_rate_windows(
                existing,
                subject_key,
                limits,
                now,
                now_ms,
                now_secs,
                now_min,
                &hour_key,
                &day_key,
            );
            let limiter = guard
                .concurrency
                .get(channel_id)
                .and_then(|subjects| subjects.get(subject_key))
                .cloned();
            (max_ratio, rejection, limiter)
        };

        let mut concurrency_busy = false;
        let mut concurrency_waiting = 0_u32;
        if let Some(capacity) = active_u32(limits.max_concurrent) {
            let (in_flight, waiting) = limiter.map(|limiter| limiter.stats()).unwrap_or((0, 0));
            let ratio = if in_flight >= capacity {
                concurrency_busy = true;
                concurrency_waiting = waiting;
                1.0
            } else {
                in_flight as f64 / capacity as f64
            };
            max_ratio = max_ratio.max(ratio);
            if rejection.is_none() && in_flight >= capacity {
                if let Some(queue_size) = active_u32(limits.queue_size) {
                    if waiting >= queue_size {
                        rejection = Some(RateLimitRejection {
                            dimension: RateLimitDimension::ConcurrencyQueueFull,
                            limit: queue_size as u64,
                            current: waiting as u64,
                            retry_after_secs: 1,
                            message: format!(
                                "{label} concurrency queue is full ({waiting}/{queue_size} waiting; {in_flight}/{capacity} in flight)"
                            ),
                        });
                    }
                }
            }
        }

        SubjectRateLimitEvaluation {
            exhausted: rejection.is_some(),
            max_ratio,
            rejection,
            concurrency_busy,
            concurrency_waiting,
        }
    }

    fn evaluate_channel_for_models_at(
        &self,
        channel_id: &str,
        config: &ChannelRateLimitConfig,
        active_subject_keys: &[String],
        candidate_models: &[&str],
        now: &DateTime<Local>,
    ) -> ChannelRateLimitEvaluation {
        let channel_limits = config
            .has_channel_default_limits()
            .then(|| config.limits());
        let model_rule_match = config.find_model_rule_match(candidate_models);
        let model_limits = model_rule_match.map(|(_, rule)| rule.limits());

        // Channel-scoped layers apply to every credential and are evaluated once.
        let mut fixed_max_ratio = 0.0_f64;
        let mut fixed_busy = false;
        let mut fixed_waiting = 0_u32;
        let mut fixed_rejections: Vec<RateLimitRejection> = Vec::new();
        if let Some(limits) = channel_limits
            .as_ref()
            .filter(|limits| limits.scope == RateLimitScope::Channel)
        {
            let evaluation =
                self.evaluate_subject_limits_at(channel_id, CHANNEL_SUBJECT_KEY, limits, now);
            fixed_max_ratio = fixed_max_ratio.max(evaluation.max_ratio);
            if evaluation.concurrency_busy {
                fixed_busy = true;
                fixed_waiting = fixed_waiting.max(evaluation.concurrency_waiting);
            }
            if let Some(rejection) = evaluation.rejection {
                fixed_rejections.push(rejection);
            }
        }
        if let (Some((matched_model_id, _)), Some(limits)) = (
            model_rule_match.filter(|(_, rule)| rule.scope == RateLimitScope::Channel),
            model_limits
                .as_ref()
                .filter(|limits| limits.scope == RateLimitScope::Channel),
        ) {
            let subject_key = model_channel_subject_key(matched_model_id);
            let evaluation =
                self.evaluate_subject_limits_at(channel_id, &subject_key, limits, now);
            fixed_max_ratio = fixed_max_ratio.max(evaluation.max_ratio);
            if evaluation.concurrency_busy {
                fixed_busy = true;
                fixed_waiting = fixed_waiting.max(evaluation.concurrency_waiting);
            }
            if let Some(rejection) = evaluation.rejection {
                fixed_rejections.push(rejection);
            }
        }
        if !fixed_rejections.is_empty() {
            let mut best_rejection: Option<RateLimitRejection> = None;
            for rejection in fixed_rejections {
                update_best_rejection(&mut best_rejection, rejection);
            }
            let retry_after_secs = best_rejection
                .as_ref()
                .map(|rejection| rejection.retry_after_secs)
                .unwrap_or(0);
            return ChannelRateLimitEvaluation {
                exhausted: true,
                max_ratio: fixed_max_ratio,
                retry_after_secs,
                rejection: best_rejection,
                concurrency_busy: fixed_busy,
                concurrency_waiting: fixed_waiting,
            };
        }

        let channel_per_credential = channel_limits
            .as_ref()
            .filter(|limits| limits.scope == RateLimitScope::PerCredential);
        let model_per_credential = model_rule_match
            .filter(|(_, rule)| rule.scope == RateLimitScope::PerCredential)
            .zip(
                model_limits
                    .as_ref()
                    .filter(|limits| limits.scope == RateLimitScope::PerCredential),
            );
        if channel_per_credential.is_none() && model_per_credential.is_none() {
            if channel_limits.is_none() && model_limits.is_none() {
                return ChannelRateLimitEvaluation::default();
            }
            return ChannelRateLimitEvaluation {
                exhausted: false,
                max_ratio: fixed_max_ratio,
                retry_after_secs: 0,
                rejection: None,
                concurrency_busy: fixed_busy,
                concurrency_waiting: fixed_waiting,
            };
        }

        let mut seen = HashSet::new();
        let credentials: Vec<&String> = active_subject_keys
            .iter()
            .filter(|subject_key| seen.insert(subject_key.as_str()))
            .collect();
        if credentials.is_empty() {
            return ChannelRateLimitEvaluation {
                exhausted: false,
                max_ratio: fixed_max_ratio,
                retry_after_secs: 0,
                rejection: None,
                concurrency_busy: fixed_busy,
                concurrency_waiting: fixed_waiting,
            };
        }

        let mut ready_ratios: Vec<f64> = Vec::new();
        let mut busy_ratios: Vec<f64> = Vec::new();
        let mut busy_waitings: Vec<u32> = Vec::new();
        let mut rejections: Vec<RateLimitRejection> = Vec::new();
        for credential in credentials {
            let mut credential_ratio = fixed_max_ratio;
            let mut credential_busy = fixed_busy;
            let mut credential_waiting = fixed_waiting;
            let mut credential_rejections: Vec<RateLimitRejection> = Vec::new();
            if let Some(limits) = channel_per_credential {
                let evaluation =
                    self.evaluate_subject_limits_at(channel_id, credential, limits, now);
                credential_ratio = credential_ratio.max(evaluation.max_ratio);
                credential_busy |= evaluation.concurrency_busy;
                credential_waiting = credential_waiting.max(evaluation.concurrency_waiting);
                if let Some(rejection) = evaluation.rejection {
                    credential_rejections.push(rejection);
                }
            }
            if let Some(((matched_model_id, _rule), limits)) = model_per_credential {
                let subject_key = model_credential_subject_key(matched_model_id, credential);
                let evaluation =
                    self.evaluate_subject_limits_at(channel_id, &subject_key, limits, now);
                credential_ratio = credential_ratio.max(evaluation.max_ratio);
                credential_busy |= evaluation.concurrency_busy;
                credential_waiting = credential_waiting.max(evaluation.concurrency_waiting);
                if let Some(rejection) = evaluation.rejection {
                    credential_rejections.push(rejection);
                }
            }
            if credential_rejections.is_empty() {
                if credential_busy {
                    busy_ratios.push(credential_ratio);
                    busy_waitings.push(credential_waiting);
                } else {
                    ready_ratios.push(credential_ratio);
                }
            } else {
                rejections.extend(credential_rejections);
            }
        }
        // Any credential with a free concurrency slot serves the request
        // immediately; only when every non-exhausted credential is saturated
        // does the channel become "busy" (reporting its shallowest queue).
        if !ready_ratios.is_empty() {
            let max_ratio = ready_ratios.into_iter().fold(f64::INFINITY, f64::min);
            return ChannelRateLimitEvaluation {
                exhausted: false,
                max_ratio,
                retry_after_secs: 0,
                rejection: None,
                concurrency_busy: false,
                concurrency_waiting: 0,
            };
        }
        if !busy_ratios.is_empty() {
            let max_ratio = busy_ratios.into_iter().fold(f64::INFINITY, f64::min);
            let concurrency_waiting = busy_waitings.into_iter().min().unwrap_or(0);
            return ChannelRateLimitEvaluation {
                exhausted: false,
                max_ratio,
                retry_after_secs: 0,
                rejection: None,
                concurrency_busy: true,
                concurrency_waiting,
            };
        }
        let mut best_rejection: Option<RateLimitRejection> = None;
        for rejection in rejections {
            update_best_rejection(&mut best_rejection, rejection);
        }
        let retry_after_secs = best_rejection
            .as_ref()
            .map(|rejection| rejection.retry_after_secs)
            .unwrap_or(0);
        ChannelRateLimitEvaluation {
            exhausted: true,
            max_ratio: 1.0,
            retry_after_secs,
            rejection: best_rejection,
            concurrency_busy: false,
            concurrency_waiting: 0,
        }
    }

    fn subject_status_at(
        &self,
        channel_id: &str,
        subject_key: &str,
        label: Option<String>,
        limits: &RateLimitRuleLimits,
        now: &DateTime<Local>,
    ) -> SubjectRateLimitStatus {
        let now_ms = now.timestamp_millis();
        let now_secs = now.timestamp();
        let now_min = now_secs.div_euclid(60);
        let hour_key = local_hour_bucket(now);
        let day_key = local_day_bucket(now);

        let (rpm, rph, rpd, tpm, limiter) = {
            let guard = lock_mutex(&self.state);
            let existing = guard
                .rate
                .get(channel_id)
                .and_then(|subjects| subjects.get(subject_key));

            let rpm = active_limit(limits.rpm).map(|limit| {
                let current = existing.map(|state| state.rpm_count(now_ms)).unwrap_or(0);
                let reset_in_secs = (current > 0).then(|| {
                    existing
                        .map(|state| state.rpm_retry_after_secs(now_ms))
                        .unwrap_or(1)
                });
                dimension_status(current, limit, reset_in_secs)
            });
            let rph = active_limit(limits.rph).map(|limit| {
                let current = existing
                    .map(|state| state.rph_count(limits.window_mode, &hour_key, now_min))
                    .unwrap_or(0);
                let reset_in_secs = (current > 0).then(|| match limits.window_mode {
                    RateLimitWindowMode::Fixed => seconds_until_next_local_hour(now),
                    RateLimitWindowMode::Sliding => existing
                        .map(|state| {
                            state.sliding_retry_after_secs(
                                now_secs,
                                now_min,
                                SLIDING_HOUR_WINDOW,
                            )
                        })
                        .unwrap_or(1),
                });
                dimension_status(current, limit, reset_in_secs)
            });
            let rpd = active_limit(limits.rpd).map(|limit| {
                let current = existing
                    .map(|state| state.rpd_count(limits.window_mode, &day_key, now_min))
                    .unwrap_or(0);
                let reset_in_secs = (current > 0).then(|| match limits.window_mode {
                    RateLimitWindowMode::Fixed => seconds_until_next_local_midnight(now),
                    RateLimitWindowMode::Sliding => existing
                        .map(|state| {
                            state.sliding_retry_after_secs(
                                now_secs,
                                now_min,
                                SLIDING_MINUTE_WINDOW,
                            )
                        })
                        .unwrap_or(1),
                });
                dimension_status(current, limit, reset_in_secs)
            });
            let tpm = active_limit(limits.tpm).map(|limit| {
                let current = existing.map(|state| state.tpm_sum(now_ms)).unwrap_or(0);
                let reset_in_secs = (current > 0).then(|| {
                    existing
                        .map(|state| state.tpm_retry_after_secs(now_ms))
                        .unwrap_or(1)
                });
                dimension_status(current, limit, reset_in_secs)
            });
            let limiter = guard
                .concurrency
                .get(channel_id)
                .and_then(|subjects| subjects.get(subject_key))
                .cloned();
            (rpm, rph, rpd, tpm, limiter)
        };

        let concurrency = active_u32(limits.max_concurrent).map(|max_concurrent| {
            let (in_flight, waiting) = limiter.map(|limiter| limiter.stats()).unwrap_or((0, 0));
            let queue_size = active_u32(limits.queue_size);
            let queue_timeout_ms = active_limit(limits.queue_timeout_ms);
            let exhausted =
                in_flight >= max_concurrent && queue_size.is_some_and(|queue| waiting >= queue);
            ChannelConcurrencyStatus {
                in_flight,
                waiting,
                max_concurrent,
                queue_size,
                queue_timeout_ms,
                exhausted,
            }
        });

        let exhausted = rpm.as_ref().is_some_and(|status| status.exhausted)
            || rph.as_ref().is_some_and(|status| status.exhausted)
            || rpd.as_ref().is_some_and(|status| status.exhausted)
            || tpm.as_ref().is_some_and(|status| status.exhausted)
            || concurrency
                .as_ref()
                .is_some_and(|status| status.exhausted);

        SubjectRateLimitStatus {
            subject_key: subject_key.to_string(),
            label,
            exhausted,
            rpm,
            rph,
            rpd,
            tpm,
            concurrency,
        }
    }

    fn get_channel_status_at(
        &self,
        channel_id: &str,
        config: Option<&ChannelRateLimitConfig>,
        subjects: &[(String, Option<String>)],
        now: &DateTime<Local>,
    ) -> ChannelRateLimitStatus {
        let Some(config) = config.filter(|config| config.is_active()) else {
            return ChannelRateLimitStatus {
                channel_id: channel_id.to_string(),
                config: None,
                exhausted: false,
                overall: None,
                subjects: Vec::new(),
                models: Vec::new(),
            };
        };
        let has_channel_default = config.has_channel_default_limits();
        let (overall, subject_statuses, channel_default_exhausted) = if has_channel_default {
            let channel_limits = config.limits();
            match config.scope {
                RateLimitScope::Channel => {
                    let overall = self.subject_status_at(
                        channel_id,
                        CHANNEL_SUBJECT_KEY,
                        None,
                        &channel_limits,
                        now,
                    );
                    let exhausted = overall.exhausted;
                    (Some(overall), Vec::new(), exhausted)
                }
                RateLimitScope::PerCredential => {
                    let subject_statuses: Vec<SubjectRateLimitStatus> = subjects
                        .iter()
                        .map(|(subject_key, label)| {
                            self.subject_status_at(
                                channel_id,
                                subject_key,
                                label.clone(),
                                &channel_limits,
                                now,
                            )
                        })
                        .collect();
                    let exhausted = !subject_statuses.is_empty()
                        && subject_statuses
                            .iter()
                            .all(|subject| subject.exhausted);
                    (None, subject_statuses, exhausted)
                }
            }
        } else {
            (None, Vec::new(), false)
        };

        let mut models: Vec<ModelRateLimitStatus> = Vec::new();
        for rule in &config.model_rules {
            let limits = rule.limits();
            for model_id in &rule.model_ids {
                let model_id = model_id.trim();
                let status = match rule.scope {
                    RateLimitScope::Channel => {
                        let subject_key = model_channel_subject_key(model_id);
                        let overall = self.subject_status_at(
                            channel_id,
                            &subject_key,
                            None,
                            &limits,
                            now,
                        );
                        let exhausted = overall.exhausted;
                        ModelRateLimitStatus {
                            model_id: model_id.to_string(),
                            scope: rule.scope,
                            window_mode: rule.window_mode,
                            exhausted,
                            overall: Some(overall),
                            subjects: Vec::new(),
                        }
                    }
                    RateLimitScope::PerCredential => {
                        let model_subjects: Vec<SubjectRateLimitStatus> = subjects
                            .iter()
                            .map(|(subject_key, label)| {
                                let key = model_credential_subject_key(model_id, subject_key);
                                self.subject_status_at(
                                    channel_id,
                                    &key,
                                    label.clone(),
                                    &limits,
                                    now,
                                )
                            })
                            .collect();
                        let exhausted = !model_subjects.is_empty()
                            && model_subjects.iter().all(|subject| subject.exhausted);
                        ModelRateLimitStatus {
                            model_id: model_id.to_string(),
                            scope: rule.scope,
                            window_mode: rule.window_mode,
                            exhausted,
                            overall: None,
                            subjects: model_subjects,
                        }
                    }
                };
                models.push(status);
            }
        }
        let all_models_exhausted = !models.is_empty() && models.iter().all(|model| model.exhausted);
        let exhausted =
            channel_default_exhausted || (!has_channel_default && all_models_exhausted);
        ChannelRateLimitStatus {
            channel_id: channel_id.to_string(),
            config: Some(config.clone()),
            exhausted,
            overall,
            subjects: subject_statuses,
            models,
        }
    }

    fn flush_sync(&self) -> Result<(), String> {
        let _write_guard = lock_mutex(&self.flush_lock);
        let snapshot = {
            let mut guard = lock_mutex(&self.state);
            if !guard.dirty {
                return Ok(());
            }
            let cutoff = Local::now().timestamp().div_euclid(60) - SLIDING_MINUTE_WINDOW;
            for subjects in guard.rate.values_mut() {
                for subject in subjects.values_mut() {
                    subject
                        .minute_buckets
                        .retain(|minute, count| *minute > cutoff && *count > 0);
                }
            }
            let snapshot = guard.to_persisted(cutoff);
            guard.dirty = false;
            snapshot
        };
        if let Err(error) = write_persisted_state_atomic(&self.state_path, &snapshot) {
            let mut guard = lock_mutex(&self.state);
            guard.dirty = true;
            return Err(error);
        }
        Ok(())
    }

    fn spawn_background_flush(self: &Arc<Self>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let shared = Arc::clone(self);
        let _ = handle.spawn_blocking(move || {
            if let Err(error) = shared.flush_sync() {
                log::warn!("Failed to persist channel rate limit state: {error}");
            }
        });
    }
}

fn load_persisted_state(path: &Path) -> RuntimeState {
    let mut runtime = RuntimeState::default();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return runtime,
        Err(error) => {
            log::warn!(
                "Failed to read channel rate limit state '{}': {error}",
                path.display()
            );
            return runtime;
        }
    };
    let persisted: PersistedRateLimitState = match serde_json::from_slice(&bytes) {
        Ok(persisted) => persisted,
        Err(error) => {
            log::warn!(
                "Invalid channel rate limit state '{}': {error}",
                path.display()
            );
            return runtime;
        }
    };
    let cutoff = Local::now().timestamp().div_euclid(60) - SLIDING_MINUTE_WINDOW;
    for (channel_id, subjects) in persisted.channels {
        for (subject_key, persisted_subject) in subjects {
            let PersistedSubjectState {
                fixed_hour_bucket,
                fixed_hour_count,
                fixed_day_bucket,
                fixed_day_count,
                minute_buckets,
            } = persisted_subject;
            let fixed_hour_bucket = fixed_hour_bucket.filter(|_| fixed_hour_count > 0);
            let fixed_hour_count = if fixed_hour_bucket.is_some() {
                fixed_hour_count
            } else {
                0
            };
            let fixed_day_bucket = fixed_day_bucket.filter(|_| fixed_day_count > 0);
            let fixed_day_count = if fixed_day_bucket.is_some() {
                fixed_day_count
            } else {
                0
            };
            let minute_buckets: BTreeMap<i64, u64> = minute_buckets
                .into_iter()
                .filter(|(minute, count)| *minute > cutoff && *count > 0)
                .collect();
            if fixed_hour_bucket.is_none() && fixed_day_bucket.is_none() && minute_buckets.is_empty()
            {
                continue;
            }
            let state = SubjectRateState {
                fixed_hour_bucket,
                fixed_hour_count,
                fixed_day_bucket,
                fixed_day_count,
                minute_buckets,
                ..SubjectRateState::default()
            };
            runtime
                .rate
                .entry(channel_id.clone())
                .or_default()
                .insert(subject_key, state);
        }
    }
    runtime
}

fn write_persisted_state_atomic(
    path: &Path,
    state: &PersistedRateLimitState,
) -> Result<(), String> {
    let payload = serde_json::to_vec_pretty(state)
        .map_err(|error| format!("Failed to serialize channel rate limit state: {error}"))?;
    let parent = path.parent().ok_or_else(|| {
        format!(
            "Channel rate limit state path '{}' has no parent directory",
            path.display()
        )
    })?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("channel-rate-limit-state.json");
    let temp_path = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
    fs::write(&temp_path, &payload)
        .map_err(|error| format!("Failed to write '{}': {error}", temp_path.display()))?;
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!("Failed to replace '{}': {error}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_at(seconds: i64) -> DateTime<Local> {
        Local
            .timestamp_opt(seconds, 0)
            .earliest()
            .expect("valid local timestamp")
    }

    fn runtime_in_tempdir() -> (tempfile::TempDir, ChannelRateLimitRuntime) {
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            ChannelRateLimitRuntime::new(dir.path().join("channel-rate-limit-state.json"));
        (dir, runtime)
    }

    async fn wait_for_waiting(limiter: &ChannelConcurrencyLimiter, expected: u32) {
        for _ in 0..200 {
            if limiter.stats().1 == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!(
            "waiting count was {} instead of {expected}",
            limiter.stats().1
        );
    }

    async fn wait_for_stats(limiter: &ChannelConcurrencyLimiter, expected: (u32, u32)) {
        for _ in 0..200 {
            if limiter.stats() == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("stats were {:?} instead of {expected:?}", limiter.stats());
    }

    #[test]
    fn normalize_rate_limit_config_zeroes_and_validates() {
        assert_eq!(normalize_rate_limit_config(None).unwrap(), None);
        assert_eq!(
            normalize_rate_limit_config(Some(ChannelRateLimitConfig::default())).unwrap(),
            None
        );
        assert_eq!(
            normalize_rate_limit_config(Some(ChannelRateLimitConfig {
                rpm: Some(0),
                rph: Some(0),
                rpd: Some(0),
                tpm: Some(0),
                max_concurrent: Some(0),
                queue_size: Some(0),
                queue_timeout_ms: Some(0),
                ..ChannelRateLimitConfig::default()
            }))
            .unwrap(),
            None
        );

        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            queue_size: Some(2),
            ..ChannelRateLimitConfig::default()
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "queueSize and queueTimeoutMs require maxConcurrent to be set"
        );
        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            max_concurrent: Some(0),
            queue_timeout_ms: Some(100),
            ..ChannelRateLimitConfig::default()
        }))
        .unwrap_err();
        assert!(error.contains("maxConcurrent"), "{error}");

        let normalized = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            window_mode: RateLimitWindowMode::Sliding,
            rpm: Some(0),
            rph: Some(5),
            rpd: None,
            tpm: Some(0),
            max_concurrent: Some(2),
            queue_size: Some(0),
            queue_timeout_ms: Some(0),
            ..ChannelRateLimitConfig::default()
        }))
        .unwrap()
        .unwrap();
        assert_eq!(normalized.rpm, None);
        assert_eq!(normalized.rph, Some(5));
        assert_eq!(normalized.tpm, None);
        assert_eq!(normalized.max_concurrent, Some(2));
        assert_eq!(normalized.queue_size, None);
        assert_eq!(normalized.queue_timeout_ms, None);
        assert!(normalized.has_rate_limits());
        assert!(normalized.has_concurrency_limit());
        assert!(normalized.is_active());

        let concurrency_only = ChannelRateLimitConfig {
            max_concurrent: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        assert!(!concurrency_only.has_rate_limits());
        assert!(concurrency_only.has_concurrency_limit());
        assert!(concurrency_only.is_active());
    }

    #[test]
    fn config_serde_uses_camel_case_and_snake_scope() {
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            window_mode: RateLimitWindowMode::Sliding,
            rpm: Some(10),
            rph: Some(100),
            rpd: Some(1000),
            tpm: Some(5000),
            max_concurrent: Some(2),
            queue_size: Some(3),
            queue_timeout_ms: Some(1500),
            model_rules: Vec::new(),
        };
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["scope"], "per_credential");
        assert_eq!(value["windowMode"], "sliding");
        assert_eq!(value["rpm"], 10);
        assert_eq!(value["rph"], 100);
        assert_eq!(value["rpd"], 1000);
        assert_eq!(value["tpm"], 5000);
        assert_eq!(value["maxConcurrent"], 2);
        assert_eq!(value["queueSize"], 3);
        assert_eq!(value["queueTimeoutMs"], 1500);
        assert!(value.get("rps").is_none());

        let parsed: ChannelRateLimitConfig = serde_json::from_value(serde_json::json!({
            "scope": "channel",
            "windowMode": "fixed",
            "rpm": 5
        }))
        .unwrap();
        assert_eq!(parsed.scope, RateLimitScope::Channel);
        assert_eq!(parsed.window_mode, RateLimitWindowMode::Fixed);
        assert_eq!(parsed.rpm, Some(5));
        assert_eq!(parsed.max_concurrent, None);
    }

    #[test]
    fn subject_keys_never_reveal_raw_credentials() {
        assert_eq!(CHANNEL_SUBJECT_KEY, "");
        let raw = "sk-secret-1234567890";
        let subject = credential_subject_key(raw);
        assert!(subject.starts_with("key:"));
        assert_eq!(subject.len(), 4 + 16);
        assert!(subject[4..].chars().all(|ch| ch.is_ascii_hexdigit()));
        assert!(!subject.contains("sk-secret"));
        assert_eq!(subject, credential_subject_key(&format!("  {raw}  ")));
        assert_ne!(subject, credential_subject_key("sk-other-0987654321"));
        assert_eq!(account_subject_key(" demo#2 "), "acct:demo#2");
    }

    #[test]
    fn rejection_error_codes_match_dimensions() {
        let cases = [
            (RateLimitDimension::Rpm, "channel_rpm_exhausted"),
            (RateLimitDimension::Rph, "channel_rph_exhausted"),
            (RateLimitDimension::Rpd, "channel_rpd_exhausted"),
            (RateLimitDimension::Tpm, "channel_tpm_exhausted"),
            (RateLimitDimension::ConcurrencyQueueFull, "channel_queue_full"),
            (
                RateLimitDimension::ConcurrencyQueueTimeout,
                "channel_queue_timeout",
            ),
        ];
        for (dimension, code) in cases {
            let rejection = rate_limit_rejection(dimension, 1, 1, 0);
            assert_eq!(rejection.error_code(), code);
            assert_eq!(rejection.retry_after_secs, 1);
        }
    }

    #[test]
    fn rpm_sliding_window_and_atomic_multi_dimension_checks() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rpm: Some(2),
            rph: Some(5),
            rpd: Some(5),
            tpm: Some(1000),
            ..ChannelRateLimitConfig::default()
        };
        let base = local_at(1_800_000_000);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &base)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &base)
            .unwrap();

        // Third request is rejected without consuming any window slot.
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpm);
        assert_eq!(rejection.limit, 2);
        assert_eq!(rejection.current, 2);
        assert_eq!(rejection.retry_after_secs, 60);
        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &base);
        let overall = status.overall.unwrap();
        assert_eq!(overall.rpm.as_ref().unwrap().current, 2);
        assert_eq!(overall.rph.as_ref().unwrap().current, 2);
        assert_eq!(overall.rpd.as_ref().unwrap().current, 2);
        assert_eq!(overall.tpm.as_ref().unwrap().current, 0);

        // One second before the oldest timestamp expires the request still fails.
        let almost = local_at(base.timestamp() + 59);
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &almost)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpm);
        assert_eq!(rejection.retry_after_secs, 1);

        // At exactly 60s the old timestamps leave the sliding window.
        let later = local_at(base.timestamp() + 60);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &later)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &later)
            .unwrap();
        assert!(runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &later)
            .is_err());
    }

    #[test]
    fn tpm_records_tokens_and_rejects_until_window_expires() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rpm: Some(10),
            tpm: Some(100),
            ..ChannelRateLimitConfig::default()
        };
        let base = local_at(1_800_000_000);
        let base_ms = base.timestamp_millis();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &base)
            .unwrap();
        runtime.shared.record_tokens_at("ch", "", 60, base_ms);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &base)
            .unwrap();
        runtime.shared.record_tokens_at("ch", "", 40, base_ms);

        let one_second = local_at(base.timestamp() + 1);
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &one_second)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Tpm);
        assert_eq!(rejection.limit, 100);
        assert_eq!(rejection.current, 100);
        assert_eq!(rejection.retry_after_secs, 59);

        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &one_second);
        let tpm = status.overall.unwrap().tpm.unwrap();
        assert_eq!(tpm.current, 100);
        assert_eq!(tpm.remaining, 0);
        assert!(tpm.exhausted);
        assert_eq!(tpm.reset_in_secs, Some(59));

        let after_window = local_at(base.timestamp() + 60);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &after_window)
            .unwrap();
    }

    #[test]
    fn fixed_rph_resets_at_next_local_hour() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rph: Some(2),
            window_mode: RateLimitWindowMode::Fixed,
            ..ChannelRateLimitConfig::default()
        };
        let first = Local
            .with_ymd_and_hms(2026, 6, 15, 10, 30, 0)
            .earliest()
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &first)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &first)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &first)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert_eq!(rejection.limit, 2);
        assert_eq!(rejection.current, 2);
        assert_eq!(
            rejection.retry_after_secs,
            seconds_until_next_local_hour(&first)
        );
        assert_eq!(rejection.retry_after_secs, 1800);

        let later_in_hour = Local
            .with_ymd_and_hms(2026, 6, 15, 10, 45, 0)
            .earliest()
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &later_in_hour)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert_eq!(rejection.retry_after_secs, 900);

        let next_hour = Local
            .with_ymd_and_hms(2026, 6, 15, 11, 0, 0)
            .earliest()
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &next_hour)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &next_hour)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &next_hour)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert_eq!(
            rejection.retry_after_secs,
            seconds_until_next_local_hour(&next_hour)
        );
    }

    #[test]
    fn fixed_rpd_resets_at_local_midnight() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rpd: Some(2),
            window_mode: RateLimitWindowMode::Fixed,
            ..ChannelRateLimitConfig::default()
        };
        let late = Local
            .with_ymd_and_hms(2026, 6, 15, 23, 0, 0)
            .earliest()
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &late)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &late)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &late)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpd);
        assert_eq!(rejection.current, 2);
        assert_eq!(
            rejection.retry_after_secs,
            seconds_until_next_local_midnight(&late)
        );

        let next_day = Local
            .with_ymd_and_hms(2026, 6, 16, 10, 0, 0)
            .earliest()
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &next_day)
            .unwrap();
    }

    #[test]
    fn sliding_rph_and_rpd_use_rolling_minute_buckets() {
        let (_dir, runtime) = runtime_in_tempdir();
        let rph_config = ChannelRateLimitConfig {
            rph: Some(2),
            window_mode: RateLimitWindowMode::Sliding,
            ..ChannelRateLimitConfig::default()
        };
        let base = local_at(1_800_000_000);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &rph_config, &base)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &rph_config, &base)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &rph_config, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert_eq!(rejection.retry_after_secs, 3600);

        let almost_hour = local_at(base.timestamp() + 3599);
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &rph_config, &almost_hour)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert_eq!(rejection.retry_after_secs, 1);

        let after_hour = local_at(base.timestamp() + 3600);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &rph_config, &after_hour)
            .unwrap();

        let rpd_config = ChannelRateLimitConfig {
            rpd: Some(2),
            window_mode: RateLimitWindowMode::Sliding,
            ..ChannelRateLimitConfig::default()
        };
        let day_base = local_at(1_800_000_000 + 86_400);
        runtime
            .shared
            .try_acquire_rate_at("ch-day", "", &rpd_config, &day_base)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("ch-day", "", &rpd_config, &day_base)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch-day", "", &rpd_config, &day_base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpd);
        assert_eq!(rejection.retry_after_secs, 86_400);
        let almost_day = local_at(day_base.timestamp() + 86_399);
        assert_eq!(
            runtime
                .shared
                .try_acquire_rate_at("ch-day", "", &rpd_config, &almost_day)
                .unwrap_err()
                .retry_after_secs,
            1
        );
        let after_day = local_at(day_base.timestamp() + 86_400);
        runtime
            .shared
            .try_acquire_rate_at("ch-day", "", &rpd_config, &after_day)
            .unwrap();
    }

    #[test]
    fn window_mode_switch_keeps_recorded_counts() {
        let (_dir, runtime) = runtime_in_tempdir();
        let fixed = ChannelRateLimitConfig {
            rph: Some(1),
            window_mode: RateLimitWindowMode::Fixed,
            ..ChannelRateLimitConfig::default()
        };
        let base = local_at(1_800_000_000);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &fixed, &base)
            .unwrap();
        assert!(runtime
            .shared
            .try_acquire_rate_at("ch", "", &fixed, &base)
            .is_err());

        let sliding = ChannelRateLimitConfig {
            window_mode: RateLimitWindowMode::Sliding,
            ..fixed.clone()
        };
        let rejection = runtime
            .shared
            .try_acquire_rate_at("ch", "", &sliding, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert_eq!(rejection.current, 1);
    }

    #[test]
    fn per_credential_subjects_are_isolated_and_evaluate_channel_aggregates() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            rpm: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        let first = credential_subject_key("sk-first-123456");
        let second = credential_subject_key("sk-second-123456");
        runtime.try_acquire_rate("ch", &first, &config).unwrap();
        runtime.try_acquire_rate("ch", &second, &config).unwrap();
        assert_eq!(
            runtime
                .try_acquire_rate("ch", &first, &config)
                .unwrap_err()
                .dimension,
            RateLimitDimension::Rpm
        );
        assert_eq!(
            runtime
                .try_acquire_rate("ch", &second, &config)
                .unwrap_err()
                .dimension,
            RateLimitDimension::Rpm
        );

        let evaluation = runtime.evaluate_subject("ch", &first, &config);
        assert!(evaluation.exhausted);
        assert_eq!(evaluation.max_ratio, 1.0);
        assert!(evaluation.rejection.is_some());

        // Every active subject exhausted: aggregate is exhausted with the
        // shortest retry delay.
        let aggregate =
            runtime.evaluate_channel("ch", &config, &[first.clone(), second.clone()]);
        assert!(aggregate.exhausted);
        assert!(aggregate.retry_after_secs >= 1);
        assert!(aggregate.rejection.is_some());

        // One fresh credential keeps the channel available and preferred.
        let third = credential_subject_key("sk-third-123456");
        let aggregate = runtime.evaluate_channel("ch", &config, &[first.clone(), third]);
        assert!(!aggregate.exhausted);
        assert_eq!(aggregate.max_ratio, 0.0);
        assert!(aggregate.rejection.is_none());
        assert_eq!(aggregate.retry_after_secs, 0);

        // Channel-scope evaluation ignores the subject list.
        let channel_config = ChannelRateLimitConfig {
            scope: RateLimitScope::Channel,
            rpm: Some(2),
            ..ChannelRateLimitConfig::default()
        };
        runtime
            .try_acquire_rate("ch", CHANNEL_SUBJECT_KEY, &channel_config)
            .unwrap();
        let aggregate = runtime.evaluate_channel("ch", &channel_config, &[]);
        assert!(!aggregate.exhausted);
        assert_eq!(aggregate.max_ratio, 0.5);
    }

    #[test]
    fn evaluate_subject_reports_max_ratio_and_first_exhausted_dimension() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rpm: Some(4),
            rph: Some(10),
            ..ChannelRateLimitConfig::default()
        };
        for _ in 0..2 {
            runtime.try_acquire_rate("ch", "", &config).unwrap();
        }
        let evaluation = runtime.evaluate_subject("ch", "", &config);
        assert!(!evaluation.exhausted);
        assert!((evaluation.max_ratio - 0.5).abs() < 1e-9);
        assert!(evaluation.rejection.is_none());

        for _ in 0..2 {
            runtime.try_acquire_rate("ch", "", &config).unwrap();
        }
        let evaluation = runtime.evaluate_subject("ch", "", &config);
        assert!(evaluation.exhausted);
        assert_eq!(evaluation.max_ratio, 1.0);
        let rejection = evaluation.rejection.unwrap();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpm);
        assert_eq!(rejection.current, 4);
    }

    #[tokio::test]
    async fn concurrency_limiter_is_fifo_and_rejects_when_queue_full() {
        let config = ChannelRateLimitConfig {
            max_concurrent: Some(1),
            queue_size: Some(2),
            ..ChannelRateLimitConfig::default()
        };
        let limiter = ChannelConcurrencyLimiter::new(&config);
        let first = limiter.acquire(&config).await.unwrap();
        assert_eq!(limiter.stats(), (1, 0));

        let (acquired2_tx, acquired2_rx) = oneshot::channel();
        let (release2_tx, release2_rx) = oneshot::channel();
        let limiter2 = limiter.clone();
        let config2 = config.clone();
        let task2 = tokio::spawn(async move {
            let permit = limiter2.acquire(&config2).await.expect("second acquires");
            let _ = acquired2_tx.send(());
            let _ = release2_rx.await;
            drop(permit);
        });
        wait_for_waiting(&limiter, 1).await;

        let (acquired3_tx, acquired3_rx) = oneshot::channel();
        let (release3_tx, release3_rx) = oneshot::channel();
        let limiter3 = limiter.clone();
        let config3 = config.clone();
        let task3 = tokio::spawn(async move {
            let permit = limiter3.acquire(&config3).await.expect("third acquires");
            let _ = acquired3_tx.send(());
            let _ = release3_rx.await;
            drop(permit);
        });
        wait_for_waiting(&limiter, 2).await;

        // The bounded queue is full: a fourth request is rejected immediately.
        let rejection = limiter.acquire(&config).await.unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::ConcurrencyQueueFull);
        assert_eq!(rejection.limit, 2);
        assert_eq!(rejection.current, 2);
        assert_eq!(rejection.error_code(), "channel_queue_full");

        // Releasing the slot transfers it to the head waiter (FIFO).
        drop(first);
        acquired2_rx.await.unwrap();
        assert_eq!(limiter.stats(), (1, 1));
        release2_tx.send(()).unwrap();
        acquired3_rx.await.unwrap();
        assert_eq!(limiter.stats(), (1, 0));
        release3_tx.send(()).unwrap();
        wait_for_stats(&limiter, (0, 0)).await;
        task2.await.unwrap();
        task3.await.unwrap();
    }

    #[tokio::test]
    async fn concurrency_limiter_times_out_and_releases_on_cancel() {
        let timeout_config = ChannelRateLimitConfig {
            max_concurrent: Some(1),
            queue_timeout_ms: Some(30),
            ..ChannelRateLimitConfig::default()
        };
        let limiter = ChannelConcurrencyLimiter::new(&timeout_config);
        let first = limiter.acquire(&timeout_config).await.unwrap();
        let started = Instant::now();
        let rejection = limiter.acquire(&timeout_config).await.unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(20));
        assert_eq!(
            rejection.dimension,
            RateLimitDimension::ConcurrencyQueueTimeout
        );
        assert_eq!(rejection.error_code(), "channel_queue_timeout");
        assert_eq!(limiter.stats(), (1, 0));
        drop(first);
        assert_eq!(limiter.stats(), (0, 0));

        // Dropping a queued future removes its waiter without leaking a slot.
        let unbounded_config = ChannelRateLimitConfig {
            max_concurrent: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        let limiter = ChannelConcurrencyLimiter::new(&unbounded_config);
        let held = limiter.acquire(&unbounded_config).await.unwrap();
        let waiting_limiter = limiter.clone();
        let waiting_config = unbounded_config.clone();
        let waiting_task = tokio::spawn(async move {
            let _permit = waiting_limiter.acquire(&waiting_config).await;
        });
        wait_for_waiting(&limiter, 1).await;
        waiting_task.abort();
        let _ = waiting_task.await;
        assert_eq!(limiter.stats(), (1, 0));
        drop(held);
        assert_eq!(limiter.stats(), (0, 0));

        // Cancelling right as a slot is transferred must return that slot.
        let held = limiter.acquire(&unbounded_config).await.unwrap();
        let (acquired_tx, _acquired_rx) = oneshot::channel();
        let transfer_limiter = limiter.clone();
        let transfer_config = unbounded_config.clone();
        let transfer_task = tokio::spawn(async move {
            if let Ok(permit) = transfer_limiter.acquire(&transfer_config).await {
                let _ = acquired_tx.send(());
                tokio::time::sleep(Duration::from_secs(60)).await;
                drop(permit);
            }
        });
        wait_for_waiting(&limiter, 1).await;
        drop(held);
        transfer_task.abort();
        let _ = transfer_task.await;
        wait_for_stats(&limiter, (0, 0)).await;
    }

    #[tokio::test]
    async fn runtime_concurrency_isolates_subjects_and_rebuilds_on_config_change() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            max_concurrent: Some(1),
            queue_timeout_ms: Some(10),
            ..ChannelRateLimitConfig::default()
        };
        let permit_a = runtime
            .acquire_concurrency("ch", "acct:a", &config)
            .await
            .unwrap();
        let permit_b = runtime
            .acquire_concurrency("ch", "acct:b", &config)
            .await
            .unwrap();
        let rejection = runtime
            .acquire_concurrency("ch", "acct:a", &config)
            .await
            .unwrap_err();
        assert_eq!(
            rejection.dimension,
            RateLimitDimension::ConcurrencyQueueTimeout
        );

        let subjects = vec![
            ("acct:a".to_string(), Some("Account A".to_string())),
            ("acct:b".to_string(), Some("Account B".to_string())),
        ];
        let status = runtime.get_channel_status("ch", Some(&config), &subjects);
        assert!(status.overall.is_none());
        assert_eq!(status.subjects.len(), 2);
        assert_eq!(status.subjects[0].concurrency.as_ref().unwrap().in_flight, 1);
        assert_eq!(status.subjects[1].concurrency.as_ref().unwrap().in_flight, 1);
        assert!(!status.exhausted);

        // Rebuilding for a higher capacity lets new requests acquire without
        // waiting for permits held by the old limiter.
        let rebuilt = ChannelRateLimitConfig {
            max_concurrent: Some(2),
            ..config.clone()
        };
        runtime.sync_channel_config("ch", Some(&rebuilt));
        let rebuilt_a1 = runtime
            .acquire_concurrency("ch", "acct:a", &rebuilt)
            .await
            .unwrap();
        let rebuilt_a2 = runtime
            .acquire_concurrency("ch", "acct:a", &rebuilt)
            .await
            .unwrap();
        drop(permit_a);
        drop(permit_b);
        let status = runtime.get_channel_status("ch", Some(&rebuilt), &subjects);
        assert_eq!(status.subjects[0].concurrency.as_ref().unwrap().in_flight, 2);
        drop(rebuilt_a1);
        drop(rebuilt_a2);
        let status = runtime.get_channel_status("ch", Some(&rebuilt), &subjects);
        assert_eq!(status.subjects[0].concurrency.as_ref().unwrap().in_flight, 0);

        // Clearing the concurrency limit drops runtime limiter entries.
        runtime.sync_channel_config("ch", None);
        assert!(lock_mutex(&runtime.shared.state).concurrency.is_empty());

        // A configuration without concurrency returns a no-op permit.
        let rate_only = ChannelRateLimitConfig {
            rpm: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        let noop = runtime
            .acquire_concurrency("ch", CHANNEL_SUBJECT_KEY, &rate_only)
            .await
            .unwrap();
        drop(noop);
    }

    #[test]
    fn status_reports_dimensions_and_channel_scope_overall() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rpm: Some(2),
            rph: Some(5),
            tpm: Some(100),
            max_concurrent: Some(1),
            queue_size: Some(1),
            queue_timeout_ms: Some(500),
            ..ChannelRateLimitConfig::default()
        };
        let base = local_at(1_800_000_000);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &base)
            .unwrap();
        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &base);
        assert_eq!(status.channel_id, "ch");
        assert_eq!(status.config, Some(config.clone()));
        assert!(!status.exhausted);
        assert!(status.subjects.is_empty());
        let overall = status.overall.unwrap();
        assert_eq!(overall.subject_key, "");
        assert_eq!(overall.label, None);
        assert!(!overall.exhausted);
        let rpm = overall.rpm.unwrap();
        assert_eq!((rpm.current, rpm.limit, rpm.remaining), (1, 2, 1));
        assert_eq!(rpm.reset_in_secs, Some(60));
        assert!(!rpm.exhausted);
        let rph = overall.rph.unwrap();
        assert_eq!((rph.current, rph.limit, rph.remaining), (1, 5, 4));
        assert_eq!(rph.reset_in_secs, Some(seconds_until_next_local_hour(&base)));
        assert!(overall.rpd.is_none());
        let tpm = overall.tpm.unwrap();
        assert_eq!((tpm.current, tpm.limit, tpm.remaining), (0, 100, 100));
        assert_eq!(tpm.reset_in_secs, None);
        let concurrency = overall.concurrency.unwrap();
        assert_eq!(concurrency.in_flight, 0);
        assert_eq!(concurrency.waiting, 0);
        assert_eq!(concurrency.max_concurrent, 1);
        assert_eq!(concurrency.queue_size, Some(1));
        assert_eq!(concurrency.queue_timeout_ms, Some(500));
        assert!(!concurrency.exhausted);

        let base_ms = base.timestamp_millis();
        runtime.shared.record_tokens_at("ch", "", 40, base_ms);
        let one_second = local_at(base.timestamp() + 1);
        runtime
            .shared
            .try_acquire_rate_at("ch", "", &config, &one_second)
            .unwrap();
        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &one_second);
        assert!(status.exhausted);
        let overall = status.overall.unwrap();
        assert!(overall.exhausted);
        let rpm = overall.rpm.unwrap();
        assert_eq!((rpm.current, rpm.remaining), (2, 0));
        assert!(rpm.exhausted);
        let tpm = overall.tpm.unwrap();
        assert_eq!((tpm.current, tpm.remaining), (40, 60));
        assert_eq!(tpm.reset_in_secs, Some(59));

        // Unconfigured channels return an empty inactive status.
        let empty = runtime.shared.get_channel_status_at("none", None, &[], &base);
        assert_eq!(empty.config, None);
        assert!(!empty.exhausted);
        assert!(empty.overall.is_none());
        assert!(empty.subjects.is_empty());
    }

    #[test]
    fn per_credential_status_aggregates_exhaustion() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            rpm: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        let first = credential_subject_key("sk-first-123456");
        let second = credential_subject_key("sk-second-123456");
        let subjects = vec![
            (first.clone(), Some("sk-f...3456".to_string())),
            (second.clone(), Some("sk-s...3456".to_string())),
        ];
        runtime.try_acquire_rate("ch", &first, &config).unwrap();
        let status = runtime.get_channel_status("ch", Some(&config), &subjects);
        assert!(status.overall.is_none());
        assert!(!status.exhausted);
        assert_eq!(status.subjects.len(), 2);
        assert_eq!(status.subjects[0].subject_key, first);
        assert_eq!(status.subjects[0].label.as_deref(), Some("sk-f...3456"));
        assert!(status.subjects[0].exhausted);
        assert!(!status.subjects[1].exhausted);

        runtime.try_acquire_rate("ch", &second, &config).unwrap();
        let status = runtime.get_channel_status("ch", Some(&config), &subjects);
        assert!(status.exhausted);
        assert!(status.subjects.iter().all(|subject| subject.exhausted));
    }

    #[tokio::test]
    async fn status_reports_concurrency_exhaustion_when_queue_is_full() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::Channel,
            max_concurrent: Some(1),
            queue_size: Some(1),
            queue_timeout_ms: Some(500),
            ..ChannelRateLimitConfig::default()
        };
        let permit = runtime
            .acquire_concurrency("ch", CHANNEL_SUBJECT_KEY, &config)
            .await
            .unwrap();
        let waiting_limiter = runtime.shared.concurrency_limiter_for(
            "ch",
            CHANNEL_SUBJECT_KEY,
            &config.limits(),
        );
        let waiting_config = config.clone();
        let waiting_task = tokio::spawn(async move {
            let _permit = waiting_limiter.acquire(&waiting_config).await;
        });
        for _ in 0..200 {
            let status = runtime.get_channel_status("ch", Some(&config), &[]);
            if status
                .overall
                .as_ref()
                .and_then(|overall| overall.concurrency.as_ref())
                .is_some_and(|concurrency| concurrency.waiting == 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let status = runtime.get_channel_status("ch", Some(&config), &[]);
        let concurrency = status.overall.unwrap().concurrency.unwrap();
        assert_eq!(concurrency.in_flight, 1);
        assert_eq!(concurrency.waiting, 1);
        assert!(concurrency.exhausted);
        assert!(status.exhausted);
        drop(permit);
        let _ = waiting_task.await;
    }

    #[test]
    fn persistence_roundtrip_prunes_expired_buckets_and_tolerates_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channel-rate-limit-state.json");
        let runtime = ChannelRateLimitRuntime::new(path.clone());
        let config = ChannelRateLimitConfig {
            rph: Some(5),
            rpd: Some(5),
            ..ChannelRateLimitConfig::default()
        };
        let now = Local::now();
        let raw_key = "sk-secret-1234567890";
        let subject_key = credential_subject_key(raw_key);
        runtime
            .shared
            .try_acquire_rate_at("plugin-a", "", &config, &now)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("plugin-a", "", &config, &now)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_at("custom-a", &subject_key, &config, &now)
            .unwrap();
        runtime.flush().unwrap();
        assert!(path.exists());

        // The file is valid JSON, contains no plaintext key, and leaves no temp file.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(raw_key));
        assert!(!text.contains("sk-secret"));
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value["channels"]["plugin-a"][""]["fixedHourCount"],
            serde_json::json!(2)
        );
        assert_eq!(
            value["channels"]["plugin-a"][""]["fixedDayCount"],
            serde_json::json!(2)
        );
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);

        // Reloading restores both fixed and sliding counts.
        let reloaded = ChannelRateLimitRuntime::new(path.clone());
        let fixed_status = reloaded.get_channel_status("plugin-a", Some(&config), &[]);
        let overall = fixed_status.overall.unwrap();
        assert_eq!(overall.rph.as_ref().unwrap().current, 2);
        assert_eq!(overall.rpd.as_ref().unwrap().current, 2);
        let sliding = ChannelRateLimitConfig {
            window_mode: RateLimitWindowMode::Sliding,
            ..config.clone()
        };
        let sliding_status = reloaded.get_channel_status("plugin-a", Some(&sliding), &[]);
        let overall = sliding_status.overall.unwrap();
        assert_eq!(overall.rph.as_ref().unwrap().current, 2);
        assert_eq!(overall.rpd.as_ref().unwrap().current, 2);
        assert!(!reloaded.evaluate_subject("plugin-a", "", &config).exhausted);

        // Missing and corrupt files degrade to an empty runtime.
        let missing = ChannelRateLimitRuntime::new(dir.path().join("missing.json"));
        let status = missing.get_channel_status("plugin-a", Some(&config), &[]);
        assert_eq!(status.overall.unwrap().rph.unwrap().current, 0);
        let corrupt_path = dir.path().join("corrupt.json");
        std::fs::write(&corrupt_path, b"not-json").unwrap();
        let corrupt = ChannelRateLimitRuntime::new(corrupt_path);
        let status = corrupt.get_channel_status("plugin-a", Some(&config), &[]);
        assert_eq!(status.overall.unwrap().rph.unwrap().current, 0);
        corrupt
            .shared
            .try_acquire_rate_at("plugin-a", "", &config, &now)
            .unwrap();
        assert_eq!(
            corrupt
                .get_channel_status("plugin-a", Some(&config), &[])
                .overall
                .unwrap()
                .rph
                .unwrap()
                .current,
            1
        );

        // Expired minute buckets are pruned on load; recent buckets survive.
        let now_min = Local::now().timestamp().div_euclid(60);
        let expired_minute = now_min - SLIDING_MINUTE_WINDOW - 1;
        let recent_minute = now_min - 1;
        let mut persisted_buckets = serde_json::Map::new();
        persisted_buckets.insert(expired_minute.to_string(), serde_json::json!(5));
        persisted_buckets.insert(recent_minute.to_string(), serde_json::json!(1));
        let persisted = serde_json::json!({
            "channels": {
                "custom-pruned": {
                    "": { "minuteBuckets": persisted_buckets }
                }
            }
        });
        let pruned_path = dir.path().join("pruned.json");
        std::fs::write(&pruned_path, serde_json::to_vec(&persisted).unwrap()).unwrap();
        let pruned = ChannelRateLimitRuntime::new(pruned_path.clone());
        let sliding_config = ChannelRateLimitConfig {
            rph: Some(10),
            window_mode: RateLimitWindowMode::Sliding,
            ..ChannelRateLimitConfig::default()
        };
        let status = pruned.get_channel_status("custom-pruned", Some(&sliding_config), &[]);
        assert_eq!(status.overall.unwrap().rph.unwrap().current, 1);
        {
            let guard = lock_mutex(&pruned.shared.state);
            let buckets = &guard.rate["custom-pruned"][""].minute_buckets;
            assert!(!buckets.contains_key(&expired_minute));
            assert!(buckets.contains_key(&recent_minute));
        }
        // A flush after new activity rewrites the file without the expired bucket.
        pruned
            .shared
            .try_acquire_rate_at("custom-pruned", "", &sliding_config, &Local::now())
            .unwrap();
        pruned.flush().unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pruned_path).unwrap()).unwrap();
        let buckets = &written["channels"]["custom-pruned"][""]["minuteBuckets"];
        assert!(buckets.get(expired_minute.to_string()).is_none());
        assert!(buckets.get(recent_minute.to_string()).is_some());
    }

    #[tokio::test]
    async fn reset_channel_clears_rate_counters_without_touching_concurrency() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            rpm: Some(1),
            max_concurrent: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        let permit = runtime
            .acquire_concurrency("ch", CHANNEL_SUBJECT_KEY, &config)
            .await
            .unwrap();
        runtime.try_acquire_rate("ch", "", &config).unwrap();
        assert!(runtime.try_acquire_rate("ch", "", &config).is_err());

        runtime.reset_channel("ch", None).unwrap();
        let status = runtime.get_channel_status("ch", Some(&config), &[]);
        let overall = status.overall.unwrap();
        assert_eq!(overall.rpm.unwrap().current, 0);
        assert_eq!(overall.concurrency.unwrap().in_flight, 1);
        runtime.try_acquire_rate("ch", "", &config).unwrap();
        drop(permit);
        let status = runtime.get_channel_status("ch", Some(&config), &[]);
        assert_eq!(status.overall.unwrap().concurrency.unwrap().in_flight, 0);

        // Per-subject reset only clears the selected credential.
        let per_credential = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            rpm: Some(1),
            ..ChannelRateLimitConfig::default()
        };
        let first = credential_subject_key("sk-first-123456");
        let second = credential_subject_key("sk-second-123456");
        runtime
            .try_acquire_rate("ch-pc", &first, &per_credential)
            .unwrap();
        runtime
            .try_acquire_rate("ch-pc", &second, &per_credential)
            .unwrap();
        runtime.reset_channel("ch-pc", Some(&first)).unwrap();
        let subjects = vec![
            (first.clone(), Some("A".to_string())),
            (second.clone(), Some("B".to_string())),
        ];
        let status = runtime.get_channel_status("ch-pc", Some(&per_credential), &subjects);
        assert_eq!(status.subjects[0].rpm.as_ref().unwrap().current, 0);
        assert_eq!(status.subjects[1].rpm.as_ref().unwrap().current, 1);
        assert!(runtime.reset_channel("  ", None).is_err());
    }

    fn layer_refs(layers: &[ResolvedRateLimitLayer]) -> Vec<(&str, &RateLimitRuleLimits)> {
        layers
            .iter()
            .map(|layer| (layer.subject_key.as_str(), &layer.limits))
            .collect()
    }

    #[test]
    fn normalize_rate_limit_config_validates_and_normalizes_model_rules() {
        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["   ".to_string()],
                rpm: Some(5),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(error, "modelRules[].modelIds cannot be empty");

        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: Vec::new(),
                rpm: Some(5),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(error, "modelRules[].modelIds cannot be empty");

        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt\n4".to_string()],
                rpm: Some(5),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap_err();
        assert!(error.contains("control characters"), "{error}");

        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![
                ChannelModelRateLimitRule {
                    model_ids: vec!["GPT-4".to_string()],
                    rpm: Some(1),
                    ..Default::default()
                },
                ChannelModelRateLimitRule {
                    model_ids: vec!["claude".to_string(), "gpt-4".to_string()],
                    rpm: Some(2),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(error, "Duplicate rate limit modelId 'gpt-4'");

        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                queue_size: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap_err();
        assert!(error.contains("maxConcurrent"), "{error}");

        let error = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                rpm: Some(0),
                max_concurrent: Some(0),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap_err();
        assert_eq!(
            error,
            "modelRules['gpt-4'] must configure at least one rate limit"
        );

        let normalized = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(0),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec![
                    "  gpt-4  ".to_string(),
                    "GPT-4".to_string(),
                    "claude-opus-4-6".to_string(),
                ],
                scope: RateLimitScope::PerCredential,
                window_mode: RateLimitWindowMode::Sliding,
                rpm: Some(5),
                rph: Some(0),
                max_concurrent: Some(0),
                queue_timeout_ms: Some(0),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .expect("model-rule-only config stays active");
        assert!(!normalized.has_channel_default_limits());
        assert!(normalized.is_active());
        assert_eq!(normalized.rpm, None);
        assert_eq!(normalized.model_rules.len(), 1);
        let rule = &normalized.model_rules[0];
        assert_eq!(
            rule.model_ids,
            vec!["gpt-4".to_string(), "claude-opus-4-6".to_string()]
        );
        assert_eq!(rule.scope, RateLimitScope::PerCredential);
        assert_eq!(rule.window_mode, RateLimitWindowMode::Sliding);
        assert_eq!(rule.rpm, Some(5));
        assert_eq!(rule.rph, None);
        assert_eq!(rule.max_concurrent, None);
        assert_eq!(rule.queue_timeout_ms, None);

        let value = serde_json::to_value(&normalized).unwrap();
        assert!(value.get("rpm").is_none() || value["rpm"].is_null());
        assert_eq!(
            value["modelRules"][0]["modelIds"],
            serde_json::json!(["gpt-4", "claude-opus-4-6"])
        );
        assert!(value["modelRules"][0].get("modelId").is_none());
        assert_eq!(value["modelRules"][0]["scope"], "per_credential");
        assert_eq!(value["modelRules"][0]["windowMode"], "sliding");
        assert_eq!(value["modelRules"][0]["rpm"], 5);

        // find_model_rule_match matches case-insensitively across aliases and ignores blanks.
        let rules_config = ChannelRateLimitConfig {
            model_rules: vec![
                ChannelModelRateLimitRule {
                    model_ids: vec!["gpt-4".to_string()],
                    rpm: Some(1),
                    ..Default::default()
                },
                ChannelModelRateLimitRule {
                    model_ids: vec!["claude".to_string()],
                    rpd: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let (matched, rule) = rules_config
            .find_model_rule_match(&["", " ", "GPT-4"])
            .unwrap();
        assert_eq!(matched, "gpt-4");
        assert_eq!(rule.rpm, Some(1));
        let (matched, rule) = rules_config
            .find_model_rule_match(&["other", "Claude"])
            .unwrap();
        assert_eq!(matched, "claude");
        assert_eq!(rule.rpd, Some(1));
        assert!(rules_config.find_model_rule_match(&["other"]).is_none());
        assert!(rules_config.find_model_rule_match(&[]).is_none());
        assert!(!rules_config.has_per_credential_limits(&["gpt-4"]));

        // One rule with several modelIds matches each concrete model and
        // resolves its own independent bucket key.
        let multi_rule_config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec![
                    "claude-opus-4-6".to_string(),
                    "claude-sonnet-4-6".to_string(),
                ],
                rph: Some(20),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let (matched, _) = multi_rule_config
            .find_model_rule_match(&["CLAUDE-SONNET-4-6"])
            .unwrap();
        assert_eq!(matched, "claude-sonnet-4-6");
        let opus_layers = multi_rule_config.resolve_layers(&["claude-opus-4-6"], "acct:demo");
        assert_eq!(opus_layers.len(), 1);
        assert_eq!(opus_layers[0].subject_key, "model:claude-opus-4-6");
        let sonnet_layers =
            multi_rule_config.resolve_layers(&["claude-sonnet-4-6"], "acct:demo");
        assert_eq!(sonnet_layers.len(), 1);
        assert_eq!(sonnet_layers[0].subject_key, "model:claude-sonnet-4-6");
    }

    #[test]
    fn model_rules_only_layer_limits_requests_and_reports_status() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                rpm: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let base = local_at(1_800_000_000);
        let gpt_layers = config.resolve_layers(&["gpt-4"], "acct:demo");
        assert_eq!(gpt_layers.len(), 1);
        assert_eq!(gpt_layers[0].subject_key, "model:gpt-4");
        let refs = layer_refs(&gpt_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &refs, &base)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &refs, &base)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_layers_at("ch", &refs, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpm);
        assert_eq!(rejection.limit, 2);
        assert!(
            rejection.message.contains("Model 'gpt-4'"),
            "{}",
            rejection.message
        );
        assert!(rejection.message.contains("RPM"), "{}", rejection.message);

        // A model without a rule resolves no layers and is never limited.
        assert!(config.resolve_layers(&["claude"], "acct:demo").is_empty());

        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &base);
        assert!(status.overall.is_none());
        assert!(status.subjects.is_empty());
        assert_eq!(status.models.len(), 1);
        let model = &status.models[0];
        assert_eq!(model.model_id, "gpt-4");
        assert_eq!(model.scope, RateLimitScope::Channel);
        assert!(model.exhausted);
        let overall = model.overall.as_ref().unwrap();
        assert_eq!(overall.subject_key, "model:gpt-4");
        let rpm = overall.rpm.as_ref().unwrap();
        assert_eq!((rpm.current, rpm.limit, rpm.remaining), (2, 2, 0));
        assert!(
            status.exhausted,
            "all model rules exhausted without channel defaults"
        );
    }

    #[test]
    fn layered_rate_limits_are_atomic_across_channel_and_model() {
        let (_dir, runtime) = runtime_in_tempdir();
        let base = local_at(1_800_000_000);
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(5),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                rpm: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();

        let gpt_layers = config.resolve_layers(&["vendor-gpt-4", "gpt-4"], "");
        assert_eq!(
            gpt_layers
                .iter()
                .map(|layer| layer.subject_key.as_str())
                .collect::<Vec<_>>(),
            vec!["", "model:gpt-4"]
        );
        let gpt_refs = layer_refs(&gpt_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &gpt_refs, &base)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &gpt_refs, &base)
            .unwrap();

        // Third gpt-4 request is rejected by the model layer; the channel
        // default bucket must stay at 2 (not consumed).
        let rejection = runtime
            .shared
            .try_acquire_rate_layers_at("ch", &gpt_refs, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpm);
        assert_eq!(rejection.limit, 2);
        assert!(
            rejection.message.contains("Model 'gpt-4'"),
            "{}",
            rejection.message
        );
        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &base);
        assert_eq!(
            status
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            2
        );
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            2
        );

        // A different model on the same channel only uses the channel default
        // layer and can still consume the remaining 3 channel slots.
        let other_layers = config.resolve_layers(&["gpt-3"], "");
        assert_eq!(
            other_layers
                .iter()
                .map(|layer| layer.subject_key.as_str())
                .collect::<Vec<_>>(),
            vec![""]
        );
        let other_refs = layer_refs(&other_layers);
        for _ in 0..3 {
            runtime
                .shared
                .try_acquire_rate_layers_at("ch", &other_refs, &base)
                .unwrap();
        }
        let rejection = runtime
            .shared
            .try_acquire_rate_layers_at("ch", &other_refs, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rpm);
        assert_eq!(rejection.limit, 5);
        assert!(
            rejection.message.contains("Channel RPM"),
            "{}",
            rejection.message
        );

        // Channel-layer rejection does not consume the model bucket.
        let second = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(1),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                rpm: Some(5),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let layers = second.resolve_layers(&["gpt-4"], "");
        let refs = layer_refs(&layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch2", &refs, &base)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_layers_at("ch2", &refs, &base)
            .unwrap_err();
        assert_eq!(rejection.limit, 1);
        assert!(
            rejection.message.contains("Channel RPM"),
            "{}",
            rejection.message
        );
        let status = runtime
            .shared
            .get_channel_status_at("ch2", Some(&second), &[], &base);
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            1
        );
    }

    #[test]
    fn per_credential_layers_are_evaluated_jointly() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            rpm: Some(1),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                scope: RateLimitScope::PerCredential,
                rpm: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let acct_a = account_subject_key("demo");
        let acct_b = account_subject_key("demo#2");
        let subjects = vec![acct_a.clone(), acct_b.clone()];
        let base = local_at(1_800_000_000);

        // Scenario A: account A hits the channel default, account B hits the
        // model rule; no single credential satisfies both layers.
        let channel_layers = config.resolve_layers(&[], &acct_a);
        assert_eq!(channel_layers.len(), 1);
        assert_eq!(channel_layers[0].subject_key, acct_a);
        let channel_refs = layer_refs(&channel_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &channel_refs, &base)
            .unwrap();
        let model_limits = config.model_rules[0].limits();
        let model_subject_b = model_credential_subject_key("gpt-4", &acct_b);
        let model_refs = [(model_subject_b.as_str(), &model_limits)];
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &model_refs, &base)
            .unwrap();
        let evaluation = runtime.evaluate_channel_for_models("ch", &config, &subjects, &["gpt-4"]);
        assert!(
            evaluation.exhausted,
            "no credential satisfies both layers"
        );
        assert!(evaluation.rejection.is_some());

        // Scenario B: account A exhausted both layers, account B free.
        let (_dir2, runtime2) = runtime_in_tempdir();
        let layers_a = config.resolve_layers(&["gpt-4"], &acct_a);
        assert_eq!(layers_a.len(), 2);
        let refs_a = layer_refs(&layers_a);
        runtime2
            .shared
            .try_acquire_rate_layers_at("ch", &refs_a, &base)
            .unwrap();
        let evaluation = runtime2.evaluate_channel_for_models("ch", &config, &subjects, &["gpt-4"]);
        assert!(!evaluation.exhausted);
        assert_eq!(evaluation.max_ratio, 0.0);
        assert!(evaluation.rejection.is_none());

        // Model Y does not match the model rule; account B's channel bucket is
        // still free, so the channel remains available for that model.
        let evaluation_y =
            runtime2.evaluate_channel_for_models("ch", &config, &subjects, &["gpt-3"]);
        assert!(!evaluation_y.exhausted);
        assert_eq!(evaluation_y.max_ratio, 0.0);

        // Exhausting account B too makes every credential unavailable.
        let layers_b = config.resolve_layers(&["gpt-4"], &acct_b);
        let refs_b = layer_refs(&layers_b);
        runtime2
            .shared
            .try_acquire_rate_layers_at("ch", &refs_b, &base)
            .unwrap();
        let evaluation = runtime2.evaluate_channel_for_models("ch", &config, &subjects, &["gpt-4"]);
        assert!(evaluation.exhausted);
    }

    #[tokio::test]
    async fn model_rule_concurrency_layers_release_channel_permits_on_failure() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            max_concurrent: Some(1),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                max_concurrent: Some(1),
                queue_size: Some(1),
                queue_timeout_ms: Some(5000),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let resolved = config.resolve_layers(&["gpt-4"], "");
        let refs = layer_refs(&resolved);
        let model_limits = config.model_rules[0].limits();
        let model_key = model_channel_subject_key("gpt-4");
        let model_refs = [(model_key.as_str(), &model_limits)];

        // Hold the model layer slot and fill its queue.
        let held_model = runtime
            .acquire_concurrency_layers("ch", &model_refs)
            .await
            .unwrap();
        let waiting_limiter = runtime
            .shared
            .concurrency_limiter_for("ch", &model_key, &model_limits);
        let waiting_limits = model_limits.clone();
        let waiting_task = tokio::spawn(async move {
            let _permit = waiting_limiter.acquire_limits(&waiting_limits).await;
        });
        for _ in 0..200 {
            let status = runtime.get_channel_status("ch", Some(&config), &[]);
            if status.models[0]
                .overall
                .as_ref()
                .and_then(|overall| overall.concurrency.as_ref())
                .is_some_and(|concurrency| concurrency.waiting == 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        // Channel layer is free, model layer is queue-full: the channel permit
        // acquired first must be released when the second layer fails.
        let rejection = runtime
            .acquire_concurrency_layers("ch", &refs)
            .await
            .unwrap_err();
        assert_eq!(
            rejection.dimension,
            RateLimitDimension::ConcurrencyQueueFull
        );
        assert!(
            rejection.message.contains("Model 'gpt-4'"),
            "{}",
            rejection.message
        );
        let status = runtime.get_channel_status("ch", Some(&config), &[]);
        let channel_concurrency = status
            .overall
            .as_ref()
            .unwrap()
            .concurrency
            .as_ref()
            .unwrap();
        assert_eq!(
            (channel_concurrency.in_flight, channel_concurrency.waiting),
            (0, 0)
        );

        drop(held_model);
        let _ = waiting_task.await;
    }

    #[test]
    fn model_status_reset_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channel-rate-limit-state.json");
        let runtime = ChannelRateLimitRuntime::new(path.clone());
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rph: Some(5),
            model_rules: vec![
                ChannelModelRateLimitRule {
                    model_ids: vec!["gpt-4".to_string()],
                    rph: Some(2),
                    ..Default::default()
                },
                ChannelModelRateLimitRule {
                    model_ids: vec!["claude".to_string()],
                    scope: RateLimitScope::PerCredential,
                    rpm: Some(1),
                    rph: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let now = Local::now();
        let gpt_layers = config.resolve_layers(&["gpt-4"], "");
        let gpt_refs = layer_refs(&gpt_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &gpt_refs, &now)
            .unwrap();
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &gpt_refs, &now)
            .unwrap();
        let acct_a = account_subject_key("demo");
        let acct_b = account_subject_key("demo#2");
        let claude_layers = config.resolve_layers(&["claude"], &acct_a);
        let claude_refs = layer_refs(&claude_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &claude_refs, &now)
            .unwrap();

        let subjects = vec![
            (acct_a.clone(), Some("Demo".to_string())),
            (acct_b.clone(), Some("Demo 2".to_string())),
        ];
        let status = runtime.get_channel_status("ch", Some(&config), &subjects);
        assert!(!status.exhausted);
        let overall = status.overall.as_ref().unwrap();
        assert_eq!(overall.rph.as_ref().unwrap().current, 3);
        assert_eq!(status.models.len(), 2);
        let gpt = &status.models[0];
        assert_eq!(gpt.model_id, "gpt-4");
        assert_eq!(gpt.scope, RateLimitScope::Channel);
        assert_eq!(gpt.window_mode, RateLimitWindowMode::Fixed);
        assert!(gpt.exhausted);
        assert_eq!(gpt.overall.as_ref().unwrap().subject_key, "model:gpt-4");
        assert_eq!(
            gpt.overall.as_ref().unwrap().rph.as_ref().unwrap().current,
            2
        );
        assert!(gpt.subjects.is_empty());
        let claude = &status.models[1];
        assert_eq!(claude.model_id, "claude");
        assert_eq!(claude.scope, RateLimitScope::PerCredential);
        assert!(!claude.exhausted, "one credential still has capacity");
        assert!(claude.overall.is_none());
        assert_eq!(claude.subjects.len(), 2);
        assert_eq!(claude.subjects[0].subject_key, "model:claude|acct:demo");
        assert_eq!(claude.subjects[0].rpm.as_ref().unwrap().current, 1);
        assert!(claude.subjects[0].exhausted);
        assert_eq!(claude.subjects[1].subject_key, "model:claude|acct:demo#2");
        assert_eq!(claude.subjects[1].rpm.as_ref().unwrap().current, 0);
        assert!(!claude.subjects[1].exhausted);

        // Single-subject reset clears only the selected model bucket and persists.
        runtime.reset_channel("ch", Some("model:gpt-4")).unwrap();
        let status = runtime.get_channel_status("ch", Some(&config), &subjects);
        assert_eq!(status.overall.as_ref().unwrap().rph.as_ref().unwrap().current, 3);
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            0
        );
        assert!(!status.models[0].exhausted);

        // Reload restores model buckets from the persisted state file.
        let reloaded = ChannelRateLimitRuntime::new(path.clone());
        let status = reloaded.get_channel_status("ch", Some(&config), &subjects);
        assert_eq!(status.overall.as_ref().unwrap().rph.as_ref().unwrap().current, 3);
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            0
        );
        assert_eq!(
            status.models[1].subjects[0]
                .rph
                .as_ref()
                .unwrap()
                .current,
            1
        );
    }

    #[tokio::test]
    async fn sync_channel_config_rebuilds_and_cleans_model_limiters() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            max_concurrent: Some(1),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["gpt-4".to_string()],
                max_concurrent: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        };
        runtime.sync_channel_config("ch", Some(&config));
        {
            let guard = lock_mutex(&runtime.shared.state);
            let mut keys: Vec<String> = guard.concurrency["ch"].keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, vec!["".to_string(), "model:gpt-4".to_string()]);
        }
        let resolved = config.resolve_layers(&["gpt-4"], "");
        let refs = layer_refs(&resolved);
        let permits = runtime
            .acquire_concurrency_layers("ch", &refs)
            .await
            .unwrap();
        assert_eq!(permits.len(), 2);

        // Removing the model rule drops its limiter entry.
        let channel_only = ChannelRateLimitConfig {
            max_concurrent: Some(1),
            ..Default::default()
        };
        runtime.sync_channel_config("ch", Some(&channel_only));
        {
            let guard = lock_mutex(&runtime.shared.state);
            let keys: Vec<String> = guard.concurrency["ch"].keys().cloned().collect();
            assert_eq!(keys, vec!["".to_string()]);
        }
        drop(permits);

        // Removing every concurrency limit drops the channel entry entirely.
        runtime.sync_channel_config("ch", None);
        assert!(lock_mutex(&runtime.shared.state).concurrency.is_empty());
    }

    #[test]
    fn multi_model_rule_isolates_quota_per_model_and_status() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec![
                    "claude-opus-4-6".to_string(),
                    "claude-sonnet-4-6".to_string(),
                ],
                rph: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let base = local_at(1_800_000_000);

        let opus_layers = config.resolve_layers(&["claude-opus-4-6"], "acct:demo");
        assert_eq!(opus_layers.len(), 1);
        assert_eq!(opus_layers[0].subject_key, "model:claude-opus-4-6");
        let opus_refs = layer_refs(&opus_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &opus_refs, &base)
            .unwrap();
        let rejection = runtime
            .shared
            .try_acquire_rate_layers_at("ch", &opus_refs, &base)
            .unwrap_err();
        assert_eq!(rejection.dimension, RateLimitDimension::Rph);
        assert!(
            rejection.message.contains("Model 'claude-opus-4-6'"),
            "{}",
            rejection.message
        );

        // Exhausting opus does not consume sonnet's independent quota.
        let sonnet_layers = config.resolve_layers(&["claude-sonnet-4-6"], "acct:demo");
        assert_eq!(sonnet_layers.len(), 1);
        assert_eq!(sonnet_layers[0].subject_key, "model:claude-sonnet-4-6");
        let sonnet_refs = layer_refs(&sonnet_layers);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &sonnet_refs, &base)
            .unwrap();

        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &base);
        assert_eq!(status.models.len(), 2);
        assert_eq!(status.models[0].model_id, "claude-opus-4-6");
        assert!(status.models[0].exhausted);
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            1
        );
        assert_eq!(status.models[1].model_id, "claude-sonnet-4-6");
        assert!(status.models[1].exhausted);
        assert_eq!(
            status.models[1]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            1
        );
        assert!(status.exhausted, "all model buckets are exhausted");

        // Resetting one model bucket leaves the sibling untouched.
        runtime
            .reset_channel("ch", Some("model:claude-opus-4-6"))
            .unwrap();
        let status = runtime
            .shared
            .get_channel_status_at("ch", Some(&config), &[], &base);
        assert!(!status.models[0].exhausted);
        assert!(status.models[1].exhausted);
        assert!(!status.exhausted);

        // Evaluation follows the concrete matched model only.
        let opus_eval = runtime
            .shared
            .evaluate_channel_for_models_at("ch", &config, &[], &["claude-opus-4-6"], &base);
        assert!(!opus_eval.exhausted);
        let sonnet_eval = runtime
            .shared
            .evaluate_channel_for_models_at("ch", &config, &[], &["claude-sonnet-4-6"], &base);
        assert!(sonnet_eval.exhausted);
    }

    #[tokio::test]
    async fn multi_model_rule_syncs_independent_concurrency_limiters() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["model-a".to_string(), "model-b".to_string()],
                max_concurrent: Some(1),
                queue_timeout_ms: Some(10),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        runtime.sync_channel_config("ch", Some(&config));
        {
            let guard = lock_mutex(&runtime.shared.state);
            let mut keys: Vec<String> = guard.concurrency["ch"].keys().cloned().collect();
            keys.sort();
            assert_eq!(
                keys,
                vec!["model:model-a".to_string(), "model:model-b".to_string()]
            );
        }

        let layers_a = config.resolve_layers(&["model-a"], "");
        let refs_a = layer_refs(&layers_a);
        let permit_a = runtime
            .acquire_concurrency_layers("ch", &refs_a)
            .await
            .unwrap();
        let rejection = runtime
            .acquire_concurrency_layers("ch", &refs_a)
            .await
            .unwrap_err();
        assert_eq!(
            rejection.dimension,
            RateLimitDimension::ConcurrencyQueueTimeout
        );

        // Model B has its own limiter and is not blocked by model A.
        let layers_b = config.resolve_layers(&["model-b"], "");
        let refs_b = layer_refs(&layers_b);
        let permit_b = runtime
            .acquire_concurrency_layers("ch", &refs_b)
            .await
            .unwrap();
        drop(permit_a);
        drop(permit_b);

        let status = runtime.get_channel_status("ch", Some(&config), &[]);
        assert_eq!(status.models.len(), 2);
        assert_eq!(status.models[0].model_id, "model-a");
        assert_eq!(status.models[1].model_id, "model-b");

        // Removing the rule cleans up every model limiter entry.
        runtime.sync_channel_config("ch", None);
        assert!(lock_mutex(&runtime.shared.state).concurrency.is_empty());
    }

    #[test]
    fn multi_model_rule_persistence_and_reset_are_independent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channel-rate-limit-state.json");
        let runtime = ChannelRateLimitRuntime::new(path.clone());
        let config = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["model-a".to_string(), "model-b".to_string()],
                window_mode: RateLimitWindowMode::Sliding,
                rph: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let now = Local::now();
        let layers_a = config.resolve_layers(&["model-a"], "");
        let refs_a = layer_refs(&layers_a);
        for _ in 0..2 {
            runtime
                .shared
                .try_acquire_rate_layers_at("ch", &refs_a, &now)
                .unwrap();
        }
        let layers_b = config.resolve_layers(&["model-b"], "");
        let refs_b = layer_refs(&layers_b);
        runtime
            .shared
            .try_acquire_rate_layers_at("ch", &refs_b, &now)
            .unwrap();
        runtime.flush().unwrap();

        let reloaded = ChannelRateLimitRuntime::new(path.clone());
        let status = reloaded.get_channel_status("ch", Some(&config), &[]);
        assert_eq!(status.models.len(), 2);
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            2
        );
        assert!(status.models[0].exhausted);
        assert_eq!(
            status.models[1]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            1
        );
        assert!(!status.models[1].exhausted);

        // Single-subject reset clears only model-a and persists.
        reloaded
            .reset_channel("ch", Some("model:model-a"))
            .unwrap();
        let reloaded_again = ChannelRateLimitRuntime::new(path);
        let status = reloaded_again.get_channel_status("ch", Some(&config), &[]);
        assert_eq!(
            status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            0
        );
        assert_eq!(
            status.models[1]
                .overall
                .as_ref()
                .unwrap()
                .rph
                .as_ref()
                .unwrap()
                .current,
            1
        );
        assert!(!status.models[1].exhausted);
    }

    #[test]
    fn try_acquire_immediate_respects_capacity_and_releases_on_drop() {
        let limits = RateLimitRuleLimits {
            max_concurrent: Some(1),
            queue_size: Some(1),
            ..Default::default()
        };
        let limiter = ChannelConcurrencyLimiter::from_limits(&limits, "subject");
        let permit = limiter
            .try_acquire_immediate()
            .expect("first immediate slot");
        assert_eq!(limiter.stats(), (1, 0));
        assert!(
            limiter.try_acquire_immediate().is_none(),
            "a saturated limiter must report busy"
        );
        drop(permit);
        assert_eq!(limiter.stats(), (0, 0));
        assert!(limiter.try_acquire_immediate().is_some());
    }

    #[test]
    fn try_acquire_concurrency_layers_immediate_releases_partial_permits() {
        let (_dir, runtime) = runtime_in_tempdir();
        let channel_limits = RateLimitRuleLimits {
            max_concurrent: Some(1),
            queue_size: Some(1),
            ..Default::default()
        };
        let model_limits = RateLimitRuleLimits {
            max_concurrent: Some(1),
            queue_size: Some(1),
            ..Default::default()
        };
        let layers = [("", &channel_limits), ("model:a", &model_limits)];
        let hold_channel_only = [("", &channel_limits)];
        let hold_model_only = [("model:a", &model_limits)];

        let both = runtime
            .try_acquire_concurrency_layers_immediate("ch", &layers)
            .expect("both idle");
        assert!(
            runtime
                .try_acquire_concurrency_layers_immediate("ch", &layers)
                .is_none()
        );
        drop(both);

        let channel_permit = runtime
            .try_acquire_concurrency_layers_immediate("ch", &hold_channel_only)
            .expect("channel layer idle");
        assert!(
            runtime
                .try_acquire_concurrency_layers_immediate("ch", &layers)
                .is_none(),
            "failing on the first layer must release any earlier permits"
        );
        assert!(
            runtime
                .try_acquire_concurrency_layers_immediate("ch", &hold_model_only)
                .is_some(),
            "model layer must remain free after a failed partial acquisition"
        );
        drop(channel_permit);
        assert!(runtime
            .try_acquire_concurrency_layers_immediate("ch", &layers)
            .is_some());
    }

    #[test]
    fn clear_removed_model_buckets_drops_removed_channel_and_credential_buckets() {
        let (_dir, runtime) = runtime_in_tempdir();
        let previous = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(10),
            model_rules: vec![
                ChannelModelRateLimitRule {
                    model_ids: vec!["model-a".to_string()],
                    scope: RateLimitScope::PerCredential,
                    rpm: Some(1),
                    ..Default::default()
                },
                ChannelModelRateLimitRule {
                    model_ids: vec!["model-b".to_string()],
                    scope: RateLimitScope::Channel,
                    rpm: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let next = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(10),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["model-b".to_string()],
                scope: RateLimitScope::Channel,
                rpm: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();

        let credential = credential_subject_key("sk-test");
        let layers_a = previous.resolve_layers(&["model-a"], &credential);
        let refs_a = layer_refs(&layers_a);
        runtime
            .try_acquire_rate_layers("ch", &refs_a)
            .expect("model-a request");
        let layers_b = previous.resolve_layers(&["model-b"], "");
        let refs_b = layer_refs(&layers_b);
        runtime
            .try_acquire_rate_layers("ch", &refs_b)
            .expect("model-b request");

        let model_a_limits = previous.model_rules[0].limits();
        let model_a_subject = model_credential_subject_key("model-a", &credential);
        let model_b_limits = previous.model_rules[1].limits();
        assert!(
            runtime
                .evaluate_credential_layers("ch", &[(&model_a_subject, &model_a_limits)])
                .exhausted
        );
        assert!(
            runtime
                .evaluate_credential_layers("ch", &[("model:model-b", &model_b_limits)])
                .exhausted
        );

        runtime
            .clear_removed_model_buckets("ch", Some(&previous), Some(&next))
            .expect("clear removed model buckets");

        assert!(
            !runtime
                .evaluate_credential_layers("ch", &[(&model_a_subject, &model_a_limits)])
                .exhausted,
            "the removed per-credential model bucket must be dropped"
        );
        assert!(
            runtime
                .evaluate_credential_layers("ch", &[("model:model-b", &model_b_limits)])
                .exhausted,
            "the surviving model bucket must keep its counters"
        );
        let status = runtime.get_channel_status("ch", Some(&next), &[]);
        assert_eq!(
            status
                .overall
                .as_ref()
                .expect("channel default status")
                .rpm
                .as_ref()
                .expect("channel rpm")
                .current,
            2,
            "the channel default bucket must be preserved"
        );
        assert_eq!(status.models.len(), 1);
        assert_eq!(status.models[0].model_id, "model-b");
        assert!(status.models[0].exhausted);
    }

    #[test]
    fn apply_saved_config_resets_cleared_channel_and_drops_removed_model_buckets() {
        let (_dir, runtime) = runtime_in_tempdir();
        let previous = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(2),
            model_rules: vec![
                ChannelModelRateLimitRule {
                    model_ids: vec!["model-a".to_string()],
                    rpm: Some(1),
                    ..Default::default()
                },
                ChannelModelRateLimitRule {
                    model_ids: vec!["model-b".to_string()],
                    rpm: Some(1),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();
        let next = normalize_rate_limit_config(Some(ChannelRateLimitConfig {
            rpm: Some(2),
            model_rules: vec![ChannelModelRateLimitRule {
                model_ids: vec!["model-b".to_string()],
                rpm: Some(1),
                ..Default::default()
            }],
            ..Default::default()
        }))
        .unwrap()
        .unwrap();

        let model_a_limits = previous.model_rules[0].limits();
        let model_b_limits = previous.model_rules[1].limits();
        for model in ["model-a", "model-b"] {
            let layers = previous.resolve_layers(&[model], "");
            runtime
                .try_acquire_rate_layers("ch", &layer_refs(&layers))
                .expect("model request");
        }
        assert!(
            runtime
                .evaluate_credential_layers("ch", &[("model:model-a", &model_a_limits)])
                .exhausted
        );
        assert!(
            runtime
                .evaluate_credential_layers("ch", &[("model:model-b", &model_b_limits)])
                .exhausted
        );
        assert!(
            runtime
                .evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &next)
                .exhausted
        );

        // Removing model-a keeps the channel default and model-b counters.
        runtime.apply_saved_config("ch", Some(&previous), Some(&next));
        assert!(
            !runtime
                .evaluate_credential_layers("ch", &[("model:model-a", &model_a_limits)])
                .exhausted
        );
        assert!(
            runtime
                .evaluate_credential_layers("ch", &[("model:model-b", &model_b_limits)])
                .exhausted
        );
        assert!(
            runtime
                .evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &next)
                .exhausted
        );

        // Clearing the config resets every counter of the channel.
        runtime.apply_saved_config("ch", Some(&next), None);
        assert!(
            !runtime
                .evaluate_credential_layers("ch", &[("model:model-b", &model_b_limits)])
                .exhausted
        );
        let cleared = runtime.evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &next);
        assert!(!cleared.exhausted);
        assert_eq!(cleared.max_ratio, 0.0);
    }

    fn spawn_waiting_acquire(
        limiter: ChannelConcurrencyLimiter,
        config: ChannelRateLimitConfig,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let _permit = limiter.acquire(&config).await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        })
    }

    #[tokio::test]
    async fn evaluate_subject_reports_concurrency_busy_and_waiting_depth() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::Channel,
            max_concurrent: Some(1),
            queue_size: Some(3),
            ..ChannelRateLimitConfig::default()
        };
        let initial = runtime.evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &config);
        assert!(!initial.concurrency_busy);
        assert_eq!(initial.concurrency_waiting, 0);
        assert_eq!(initial.max_ratio, 0.0);

        let permit = runtime
            .acquire_concurrency("ch", CHANNEL_SUBJECT_KEY, &config)
            .await
            .expect("acquire the single slot");

        // Saturated slot with an empty queue: busy, nothing waiting yet.
        let saturated = runtime.evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &config);
        assert!(saturated.concurrency_busy);
        assert_eq!(saturated.concurrency_waiting, 0);
        assert_eq!(saturated.max_ratio, 1.0);
        assert!(!saturated.exhausted);

        let limiter = runtime.shared.concurrency_limiter_for(
            "ch",
            CHANNEL_SUBJECT_KEY,
            &config.limits(),
        );
        let mut waiters = Vec::new();
        for _ in 0..3 {
            waiters.push(spawn_waiting_acquire(limiter.clone(), config.clone()));
        }
        wait_for_waiting(&limiter, 3).await;

        // Queue full: exhausted takes precedence while busy/waiting still
        // report the real depth.
        let queue_full = runtime.evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &config);
        assert!(queue_full.exhausted);
        assert!(queue_full.concurrency_busy);
        assert_eq!(queue_full.concurrency_waiting, 3);
        assert_eq!(
            queue_full.rejection.expect("rejection").dimension,
            RateLimitDimension::ConcurrencyQueueFull
        );

        // Cancelling one waiter leaves room in the queue: no longer exhausted,
        // still busy with the shallower depth.
        let cancelled = waiters.pop().expect("third waiter handle");
        cancelled.abort();
        let _ = cancelled.await;
        wait_for_waiting(&limiter, 2).await;
        let two_waiting = runtime.evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &config);
        assert!(!two_waiting.exhausted);
        assert!(two_waiting.concurrency_busy);
        assert_eq!(two_waiting.concurrency_waiting, 2);

        for waiter in waiters {
            waiter.abort();
            let _ = waiter.await;
        }
        wait_for_stats(&limiter, (1, 0)).await;
        drop(permit);
        wait_for_stats(&limiter, (0, 0)).await;
        let idle = runtime.evaluate_subject("ch", CHANNEL_SUBJECT_KEY, &config);
        assert!(!idle.concurrency_busy);
        assert_eq!(idle.concurrency_waiting, 0);
    }

    #[tokio::test]
    async fn evaluate_channel_per_credential_aggregates_concurrency_busy_across_credentials() {
        let (_dir, runtime) = runtime_in_tempdir();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            max_concurrent: Some(1),
            queue_size: Some(10),
            ..ChannelRateLimitConfig::default()
        };
        let subject_a = credential_subject_key("sk-cred-a");
        let subject_b = credential_subject_key("sk-cred-b");
        let subjects = vec![subject_a.clone(), subject_b.clone()];

        let permit_a = runtime
            .acquire_concurrency("ch", &subject_a, &config)
            .await
            .expect("credential A slot");
        // One busy credential plus one idle credential: the channel can serve
        // immediately, and its ratio comes from the ready credential.
        let one_busy = runtime.evaluate_channel_for_models("ch", &config, &subjects, &[]);
        assert!(!one_busy.exhausted);
        assert!(!one_busy.concurrency_busy);
        assert_eq!(one_busy.concurrency_waiting, 0);
        assert_eq!(one_busy.max_ratio, 0.0);

        let permit_b = runtime
            .acquire_concurrency("ch", &subject_b, &config)
            .await
            .expect("credential B slot");
        let all_saturated = runtime.evaluate_channel_for_models("ch", &config, &subjects, &[]);
        assert!(!all_saturated.exhausted);
        assert!(all_saturated.concurrency_busy);
        assert_eq!(all_saturated.concurrency_waiting, 0);
        assert_eq!(all_saturated.max_ratio, 1.0);

        // Queue three waiters on A and one on B: the channel reports the
        // shallowest queue among the busy credentials.
        let limiter_a =
            runtime
                .shared
                .concurrency_limiter_for("ch", &subject_a, &config.limits());
        let limiter_b =
            runtime
                .shared
                .concurrency_limiter_for("ch", &subject_b, &config.limits());
        let mut waiters = Vec::new();
        for _ in 0..3 {
            waiters.push(spawn_waiting_acquire(limiter_a.clone(), config.clone()));
        }
        wait_for_waiting(&limiter_a, 3).await;
        waiters.push(spawn_waiting_acquire(limiter_b.clone(), config.clone()));
        wait_for_waiting(&limiter_b, 1).await;

        let all_busy = runtime.evaluate_channel_for_models("ch", &config, &subjects, &[]);
        assert!(!all_busy.exhausted);
        assert!(all_busy.concurrency_busy);
        assert_eq!(all_busy.concurrency_waiting, 1);
        assert_eq!(all_busy.max_ratio, 1.0);

        for waiter in waiters {
            waiter.abort();
            let _ = waiter.await;
        }
        drop(permit_a);
        drop(permit_b);
        wait_for_stats(&limiter_a, (0, 0)).await;
        wait_for_stats(&limiter_b, (0, 0)).await;
    }
}
