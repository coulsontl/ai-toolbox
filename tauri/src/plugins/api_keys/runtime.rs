//! In-memory API key table and the gateway authentication hot path.
//!
//! The runtime caches the global switch and every key record. When the switch
//! is off the gateway pays exactly one atomic load and ignores credentials, so
//! existing installations keep their old behavior by default. Enabling the
//! switch, or changing any key, must call [`ApiKeyRuntime::refresh`].

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use ring::rand::{SecureRandom, SystemRandom};
use rust_decimal::Decimal;

use crate::db::SqliteDbState;
use crate::plugins::channel_rate_limit::ChannelRateLimitRuntime;

use super::brute_force::{IpBanEntry, IpBruteForceGuard};
use super::ip_filter::IpAllowlist;
use super::store;
use super::types::{
    normalize_allowed_models, normalize_max_total_requests, parse_max_total_cost_usd,
    ApiKeyAccessScope, ApiKeyRateLimitConfig, API_KEY_PREFIX, API_KEY_RANDOM_LENGTH,
};
use super::usage;

const KEY_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Why a request that must present a key was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiKeyAuthError {
    /// No key was supplied, the key is unknown, or its record is disabled.
    InvalidOrMissing,
    /// The key exists and is enabled, but its `expiresAt` is in the past.
    Expired { key_id: String, key_name: String },
}

/// One key as the gateway hot path sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticatedApiKey {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub channel_scope: ApiKeyAccessScope,
    /// Provider ids allowed when `channel_scope` is `Selected`.
    pub allowed_channel_ids: HashSet<String>,
    pub tool_scope: ApiKeyAccessScope,
    /// MCP tool names allowed when `tool_scope` is `Selected`.
    pub allowed_tool_names: HashSet<String>,
    /// Empty means any source address.
    pub allowed_ips: IpAllowlist,
    /// Optional per-key rate limit configuration.
    pub rate_limit: Option<ApiKeyRateLimitConfig>,
    /// Optional all-time cost quota in USD.
    pub max_total_cost_usd: Option<Decimal>,
    /// Optional all-time request quota.
    pub max_total_requests: Option<u64>,
    /// Optional expiration time as Unix seconds. `None` never expires.
    pub expires_at: Option<i64>,
    /// Model allowlist (lowercased rules, `prefix*` wildcard). Empty allows all.
    pub allowed_models: Vec<String>,
}

fn model_rule_matches(rule: &str, candidate: &str) -> bool {
    match rule.strip_suffix('*') {
        Some(prefix) => candidate.starts_with(prefix),
        None => candidate == rule,
    }
}

impl AuthenticatedApiKey {
    pub fn allows_any_channel(&self) -> bool {
        !matches!(self.channel_scope, ApiKeyAccessScope::None)
    }

    pub fn allows_channel(&self, provider_id: &str) -> bool {
        match self.channel_scope {
            ApiKeyAccessScope::All => true,
            ApiKeyAccessScope::None => false,
            ApiKeyAccessScope::Selected => {
                self.allowed_channel_ids.contains(provider_id.trim())
            }
        }
    }

    pub fn allows_any_tool(&self) -> bool {
        !matches!(self.tool_scope, ApiKeyAccessScope::None)
    }

    pub fn allows_tool(&self, mcp_name: &str) -> bool {
        match self.tool_scope {
            ApiKeyAccessScope::All => true,
            ApiKeyAccessScope::None => false,
            ApiKeyAccessScope::Selected => self.allowed_tool_names.contains(mcp_name.trim()),
        }
    }

    /// Whether this key may be used from one source address.
    pub fn allows_ip(&self, ip: IpAddr) -> bool {
        self.allowed_ips.allows(ip)
    }

    /// Whether this key has any all-time quota limit configured.
    pub fn has_quota_limits(&self) -> bool {
        self.max_total_cost_usd.is_some() || self.max_total_requests.is_some()
    }

    /// Whether this key has an active rate limit configured.
    pub fn has_rate_limit(&self) -> bool {
        self.rate_limit
            .as_ref()
            .is_some_and(ApiKeyRateLimitConfig::is_active)
    }

    /// Whether this key has any rate or quota limit configured.
    pub fn has_any_limits(&self) -> bool {
        self.has_quota_limits() || self.has_rate_limit()
    }

    /// Whether this key has expired at `now_ts` (Unix seconds).
    pub fn is_expired_at(&self, now_ts: i64) -> bool {
        self.expires_at.is_some_and(|expires| now_ts >= expires)
    }

    /// Whether this key may use `model`.
    ///
    /// An empty allowlist permits every model. Matching ignores case and
    /// surrounding whitespace; rules ending with `*` match by prefix, other
    /// rules match exactly. A request model containing `/` is also matched by
    /// its bare model name (the segment after the first `/`).
    pub fn allows_model(&self, model: &str) -> bool {
        if self.allowed_models.is_empty() {
            return true;
        }
        let model = model.trim().to_ascii_lowercase();
        if model.is_empty() {
            return false;
        }
        let bare = model.split_once('/').map(|(_, bare)| bare);
        self.allowed_models.iter().any(|rule| {
            let rule = rule.trim().to_ascii_lowercase();
            if rule.is_empty() {
                return false;
            }
            model_rule_matches(&rule, &model)
                || bare.is_some_and(|bare| model_rule_matches(&rule, bare))
        })
    }
}

/// Why a request was rejected by an API key's all-time quota.
///
/// Stage 2 uses this to build a 429 `insufficient_quota` response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiKeyQuotaRejection {
    CostQuotaExceeded { current: String, limit: String },
    RequestQuotaExceeded { current: u64, limit: u64 },
}

impl ApiKeyQuotaRejection {
    /// Stable error code for the 429 response body.
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::CostQuotaExceeded { .. } => "api_key_cost_quota_exhausted",
            Self::RequestQuotaExceeded { .. } => "api_key_request_quota_exhausted",
        }
    }

    /// Human-readable rejection message.
    pub fn message(&self) -> String {
        match self {
            Self::CostQuotaExceeded { current, limit } => {
                format!("API key total cost limit exceeded (${current} / ${limit})")
            }
            Self::RequestQuotaExceeded { current, limit } => {
                format!("API key total request limit exceeded ({current} / {limit})")
            }
        }
    }
}

impl std::fmt::Display for ApiKeyQuotaRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ApiKeyQuotaCounter {
    request_count: u64,
    total_cost_usd: Decimal,
}

fn lock_quota_usage(
    quota_usage: &Mutex<HashMap<String, ApiKeyQuotaCounter>>,
) -> MutexGuard<'_, HashMap<String, ApiKeyQuotaCounter>> {
    quota_usage
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The API key subset of the plugin manager's runtime state.
pub struct ApiKeyRuntime {
    auth_enabled: AtomicBool,
    /// Whether non-local connections are accepted at all.
    allow_remote: AtomicBool,
    /// Global source allowlist for non-local connections. Empty allows any.
    global_allowed_ips: RwLock<IpAllowlist>,
    keys_by_secret: RwLock<HashMap<String, AuthenticatedApiKey>>,
    /// Shared rate limit engine dedicated to API keys (separate state file).
    rate_limiter: Arc<ChannelRateLimitRuntime>,
    /// Lazy per-key all-time quota counters (`request_count`, `total_cost_usd`).
    quota_usage: Mutex<HashMap<String, ApiKeyQuotaCounter>>,
    /// In-memory per-IP brute-force failure guard.
    brute_force: IpBruteForceGuard,
}

impl Default for ApiKeyRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl ApiKeyRuntime {
    /// Runtime with an isolated temporary state file for tests that do not care
    /// about persistence. Production callers use [`Self::new_with_state_path`].
    pub fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        Self::new_with_state_path(std::env::temp_dir().join(format!(
            "ai-toolbox-api-key-rate-limit-state-{}-{id}.json",
            std::process::id()
        )))
    }

    /// Runtime that persists API key rate-limit windows to `state_path`.
    pub fn new_with_state_path(state_path: PathBuf) -> Self {
        Self {
            auth_enabled: AtomicBool::new(false),
            allow_remote: AtomicBool::new(false),
            global_allowed_ips: RwLock::new(IpAllowlist::default()),
            keys_by_secret: RwLock::new(HashMap::new()),
            rate_limiter: Arc::new(ChannelRateLimitRuntime::new(state_path)),
            quota_usage: Mutex::new(HashMap::new()),
            brute_force: IpBruteForceGuard::new(),
        }
    }

    /// Active ban for `ip`, if any (loopback is always exempt).
    pub fn check_ip_banned(&self, ip: IpAddr) -> Option<IpBanEntry> {
        self.brute_force.check_banned(ip)
    }

    /// Record one failed authentication from `ip`.
    ///
    /// Returns the new ban entry only when this failure triggers a ban.
    pub fn record_auth_failure(&self, ip: IpAddr) -> Option<IpBanEntry> {
        self.brute_force.record_auth_failure(ip)
    }

    /// Every active IP ban, most recently banned first.
    pub fn list_ip_bans(&self) -> Vec<IpBanEntry> {
        self.brute_force.list_active_bans()
    }

    /// Remove an IP ban and clear its failure window.
    ///
    /// Returns `true` when an active ban was removed.
    pub fn unban_ip(&self, raw_ip: &str) -> Result<bool, String> {
        self.unban_ip_with_source(raw_ip, None)
    }

    /// Remove an IP ban only when its source matches `source` (any source
    /// when `None`), clearing its failure window.
    ///
    /// Returns `true` when an active ban was removed.
    pub fn unban_ip_with_source(
        &self,
        raw_ip: &str,
        source: Option<&str>,
    ) -> Result<bool, String> {
        let ip: IpAddr = raw_ip
            .trim()
            .parse()
            .map_err(|_| format!("Invalid IP address: '{}'", raw_ip.trim()))?;
        Ok(self.brute_force.unban_ip_with_source(ip, source))
    }

    /// Clear every IP ban and failure window; returns active bans removed.
    pub fn clear_ip_bans(&self) -> usize {
        self.brute_force.clear_all()
    }

    /// Current gateway API key brute-force policy.
    pub fn get_ip_ban_policy(&self) -> super::brute_force::GatewayBruteForceConfig {
        self.brute_force.get_config()
    }

    /// Replace the gateway brute-force policy in memory (validated input).
    pub fn set_ip_ban_policy(
        &self,
        config: super::brute_force::GatewayBruteForceConfig,
    ) -> Result<super::brute_force::GatewayBruteForceConfig, String> {
        let normalized = super::brute_force::normalize_gateway_brute_force_config(&config)?;
        self.brute_force.set_config(normalized.clone());
        Ok(normalized)
    }

    /// Validate, apply and persist the gateway brute-force policy.
    pub fn save_ip_ban_policy(
        &self,
        db: &SqliteDbState,
        config: super::brute_force::GatewayBruteForceConfig,
    ) -> Result<super::brute_force::GatewayBruteForceConfig, String> {
        let normalized = self.set_ip_ban_policy(config)?;
        self.persist_ip_bans(db)?;
        Ok(normalized)
    }

    /// Add a manual gateway ban (privilege `scope` normalized to panel/gateway/all).
    pub fn add_manual_ip_ban(
        &self,
        ip: IpAddr,
        duration_minutes: Option<u64>,
        reason: Option<String>,
        scope: &str,
    ) -> IpBanEntry {
        self.brute_force
            .add_manual_ban(ip, duration_minutes, reason, scope)
    }

    /// Load the persisted policy and active bans from SQLite.
    pub fn load_ip_bans(&self, db: &SqliteDbState) -> Result<(), String> {
        self.brute_force.load_from_db(db)
    }

    /// Persist the policy and active bans to SQLite.
    pub fn persist_ip_bans(&self, db: &SqliteDbState) -> Result<(), String> {
        self.brute_force.save_to_db(db)
    }

    /// Best-effort persistence helper for hot paths (logs failures).
    pub fn persist_ip_bans_best_effort(&self, db: &SqliteDbState) {
        if let Err(error) = self.persist_ip_bans(db) {
            log::warn!("Failed to persist gateway IP ban state: {error}");
        }
    }

    /// Shared rate limit engine for per-key limits.
    pub fn rate_limiter(&self) -> &Arc<ChannelRateLimitRuntime> {
        &self.rate_limiter
    }

    /// Reload the switch and every key from SQLite.
    ///
    /// A read failure keeps the previous snapshot: one transient database
    /// error must not silently open a gateway that was enforcing keys.
    pub fn refresh(&self, db: &SqliteDbState) -> Result<(), String> {
        type Snapshot = (bool, bool, IpAllowlist, HashMap<String, AuthenticatedApiKey>);
        let result = (|| -> Result<Snapshot, String> {
            let settings = crate::plugins::store::get_plugin_settings(db)?;
            let global_allowed_ips = IpAllowlist::from_rules(&settings.api_key_allowed_ips)?;
            let records = store::list_api_keys(db)?;
            let mut keys = HashMap::new();
            for record in records {
                let secret = record.key.trim();
                if secret.is_empty() {
                    continue;
                }
                // A key with a malformed allowlist is dropped instead of
                // loaded with an open list: corrupted rows must fail closed.
                let allowed_ips = match IpAllowlist::from_rules(&record.allowed_ips) {
                    Ok(allowed_ips) => allowed_ips,
                    Err(error) => {
                        log::warn!(
                            "Skipping plugin API key '{}' with an invalid IP allowlist: {error}",
                            record.id
                        );
                        continue;
                    }
                };
                let channel_scope = record.effective_channel_scope();
                let tool_scope = record.effective_tool_scope();
                let allowed_channel_ids = if channel_scope == ApiKeyAccessScope::Selected {
                    record
                        .allowed_channel_ids
                        .into_iter()
                        .map(|id| id.trim().to_string())
                        .filter(|id| !id.is_empty())
                        .collect()
                } else {
                    HashSet::new()
                };
                let allowed_tool_names = if tool_scope == ApiKeyAccessScope::Selected {
                    record
                        .allowed_tool_names
                        .into_iter()
                        .map(|name| name.trim().to_string())
                        .filter(|name| !name.is_empty())
                        .collect()
                } else {
                    HashSet::new()
                };
                let expires_at = record
                    .expires_at
                    .as_deref()
                    .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw.trim()).ok())
                    .map(|parsed| parsed.timestamp());
                let allowed_models = normalize_allowed_models(&record.allowed_models);
                keys.insert(
                    secret.to_string(),
                    AuthenticatedApiKey {
                        id: record.id,
                        name: record.name,
                        enabled: record.enabled,
                        channel_scope,
                        allowed_channel_ids,
                        tool_scope,
                        allowed_tool_names,
                        allowed_ips,
                        rate_limit: record.rate_limit,
                        max_total_cost_usd: parse_max_total_cost_usd(
                            record.max_total_cost_usd.as_deref(),
                        ),
                        max_total_requests: normalize_max_total_requests(
                            record.max_total_requests,
                        ),
                        expires_at,
                        allowed_models,
                    },
                );
            }
            Ok((
                settings.api_key_auth_enabled,
                settings.api_key_allow_remote,
                global_allowed_ips,
                keys,
            ))
        })();

        match result {
            Ok((enabled, allow_remote, global_allowed_ips, keys)) => {
                let loaded_key_ids: HashSet<String> = keys
                    .values()
                    .map(|key| key.id.clone())
                    .collect();
                for key in keys.values() {
                    let channel_config = key
                        .rate_limit
                        .as_ref()
                        .filter(|config| config.is_active())
                        .map(ApiKeyRateLimitConfig::to_channel_rate_limit_config);
                    self.rate_limiter
                        .sync_channel_config(&key.id, channel_config.as_ref());
                }
                if let Ok(mut guard) = self.keys_by_secret.write() {
                    *guard = keys;
                }
                if let Ok(mut guard) = self.global_allowed_ips.write() {
                    *guard = global_allowed_ips;
                }
                self.auth_enabled.store(enabled, Ordering::Release);
                self.allow_remote.store(allow_remote, Ordering::Release);
                lock_quota_usage(&self.quota_usage)
                    .retain(|api_key_id, _| loaded_key_ids.contains(api_key_id));
                Ok(())
            }
            Err(error) => {
                log::warn!(
                    "Failed to refresh the plugin API key runtime; keeping the previous snapshot: {error}"
                );
                Err(error)
            }
        }
    }

    /// Ensure the key's quota counter is cached, lazily loading its baseline
    /// from SQLite outside the lock.
    fn ensure_quota_counter_loaded(
        &self,
        db: &SqliteDbState,
        api_key_id: &str,
    ) -> Result<(), String> {
        if lock_quota_usage(&self.quota_usage).contains_key(api_key_id) {
            return Ok(());
        }
        let summary = usage::api_key_model_usage_summary(db, api_key_id)?;
        let baseline_cost = summary
            .total_cost_usd
            .trim()
            .parse::<Decimal>()
            .unwrap_or(Decimal::ZERO);
        lock_quota_usage(&self.quota_usage)
            .entry(api_key_id.to_string())
            .or_insert(ApiKeyQuotaCounter {
                request_count: summary.request_count,
                total_cost_usd: baseline_cost,
            });
        Ok(())
    }

    /// Reserve one request against the key's all-time request and cost quotas.
    ///
    /// Returns `Ok(false)` when the key has no quota limits (zero lock, zero
    /// DB) or when the baseline could not be loaded (fail-open with a warning).
    /// Returns `Ok(true)` when one request was reserved, `Err` when a quota is
    /// already exhausted (the counter is not modified).
    pub fn reserve_quota(
        &self,
        db: &SqliteDbState,
        key: &AuthenticatedApiKey,
    ) -> Result<bool, ApiKeyQuotaRejection> {
        if !key.has_quota_limits() {
            return Ok(false);
        }
        if let Err(error) = self.ensure_quota_counter_loaded(db, &key.id) {
            log::warn!(
                "Failed to load the quota baseline for API key '{}'; allowing the request: {error}",
                key.id
            );
            return Ok(false);
        }
        let mut quota_usage = lock_quota_usage(&self.quota_usage);
        let Some(counter) = quota_usage.get_mut(&key.id) else {
            return Ok(false);
        };
        if let Some(limit) = key.max_total_requests {
            if counter.request_count >= limit {
                return Err(ApiKeyQuotaRejection::RequestQuotaExceeded {
                    current: counter.request_count,
                    limit,
                });
            }
        }
        if let Some(limit) = key.max_total_cost_usd {
            if counter.total_cost_usd >= limit {
                return Err(ApiKeyQuotaRejection::CostQuotaExceeded {
                    current: usage::format_cost(counter.total_cost_usd),
                    limit: limit.normalize().to_string(),
                });
            }
        }
        counter.request_count = counter.request_count.saturating_add(1);
        Ok(true)
    }

    /// Undo a request reservation when a request fails before completion.
    pub fn rollback_request_reservation(&self, api_key_id: &str) {
        let mut quota_usage = lock_quota_usage(&self.quota_usage);
        if let Some(counter) = quota_usage.get_mut(api_key_id) {
            counter.request_count = counter.request_count.saturating_sub(1);
        }
    }

    /// Accumulate a completed request's cost into the cached counter.
    ///
    /// Keys that were never loaded into `quota_usage` are intentionally
    /// skipped: the next lazy baseline load reads the persisted cost from
    /// SQLite, so the cost is never double counted.
    pub fn record_usage_cost(&self, api_key_id: &str, cost_usd: Decimal) {
        if cost_usd <= Decimal::ZERO {
            return;
        }
        let mut quota_usage = lock_quota_usage(&self.quota_usage);
        if let Some(counter) = quota_usage.get_mut(api_key_id) {
            counter.total_cost_usd += cost_usd;
        }
    }

    /// Drop every cached quota counter so the next request reloads baselines.
    pub fn invalidate_quota_cache(&self) {
        lock_quota_usage(&self.quota_usage).clear();
    }

    /// Clear every runtime state belonging to a deleted API key.
    pub fn remove_key_runtime_state(&self, api_key_id: &str) {
        let api_key_id = api_key_id.trim();
        if api_key_id.is_empty() {
            return;
        }
        lock_quota_usage(&self.quota_usage).remove(api_key_id);
        self.rate_limiter.sync_channel_config(api_key_id, None);
        if let Err(error) = self.rate_limiter.reset_channel(api_key_id, None) {
            log::warn!(
                "Failed to reset rate limit counters for deleted API key '{api_key_id}': {error}"
            );
        }
    }

    /// Persist dirty API key rate-limit state synchronously.
    pub fn flush_if_dirty(&self) -> Result<(), String> {
        self.rate_limiter.flush_if_dirty()
    }

    #[cfg(test)]
    pub(crate) fn has_cached_quota(&self, api_key_id: &str) -> bool {
        lock_quota_usage(&self.quota_usage).contains_key(api_key_id)
    }

    #[cfg(test)]
    pub(crate) fn cached_quota_request_count(&self, api_key_id: &str) -> Option<u64> {
        lock_quota_usage(&self.quota_usage)
            .get(api_key_id)
            .map(|counter| counter.request_count)
    }

    /// Whether non-local connections are enabled.
    pub fn allow_remote(&self) -> bool {
        self.allow_remote.load(Ordering::Acquire)
    }

    /// Whether one source address passes the global allowlist. An empty
    /// allowlist admits every address.
    pub fn allows_global_ip(&self, ip: IpAddr) -> bool {
        match self.global_allowed_ips.read() {
            Ok(guard) => guard.allows(ip),
            // A poisoned lock must not widen access.
            Err(_) => false,
        }
    }

    /// Whether a peer passes the global allowlist.
    ///
    /// An empty allowlist admits every peer, but a non-empty allowlist cannot
    /// admit a peer whose address is unknown, so a missing address fails
    /// closed.
    pub fn allows_global_peer(&self, peer_ip: Option<IpAddr>) -> bool {
        match (peer_ip, self.global_allowed_ips.read()) {
            (Some(ip), Ok(guard)) => guard.allows(ip),
            (None, Ok(guard)) => guard.is_empty(),
            (_, Err(_)) => false,
        }
    }

    /// Whether the gateway must authenticate plugin requests.
    pub fn auth_enabled(&self) -> bool {
        self.auth_enabled.load(Ordering::Acquire)
    }

    /// Whether at least one enabled API key is loaded. Server Fail-Closed mode
    /// treats the first enabled key as sufficient authentication even while
    /// the desktop `api_key_auth_enabled` switch is still off.
    pub fn has_enabled_key(&self) -> bool {
        match self.keys_by_secret.read() {
            Ok(guard) => guard.values().any(|key| key.enabled),
            Err(_) => false,
        }
    }

    /// Authenticate one request.
    ///
    /// `Ok(None)` means authentication is disabled. When it is enabled a
    /// missing, unknown or disabled key is always
    /// [`ApiKeyAuthError::InvalidOrMissing`]; the gateway must not reveal
    /// which of the three happened.
    pub fn authenticate(
        &self,
        headers: &[(String, String)],
        query: Option<&str>,
    ) -> Result<Option<AuthenticatedApiKey>, ApiKeyAuthError> {
        if !self.auth_enabled.load(Ordering::Acquire) {
            return Ok(None);
        }
        self.authenticate_configured_key(headers, query).map(Some)
    }

    /// Authenticate one request against the configured key table regardless of
    /// the desktop `api_key_auth_enabled` switch.
    ///
    /// Server Fail-Closed mode uses this so creating and enabling a key is
    /// enough to restore service without also toggling the desktop switch.
    pub fn authenticate_configured_key(
        &self,
        headers: &[(String, String)],
        query: Option<&str>,
    ) -> Result<AuthenticatedApiKey, ApiKeyAuthError> {
        let Some(secret) = extract_api_key_from_request(headers, query) else {
            return Err(ApiKeyAuthError::InvalidOrMissing);
        };
        self.authenticate_secret(&secret)
    }

    /// Authenticate a raw secret against the configured key table regardless
    /// of the desktop `api_key_auth_enabled` switch.
    ///
    /// Gateway takeover routes store the configured secret in the provider
    /// record and authenticate with it directly, so they share the same
    /// lookup and enabled-key check as header-based requests.
    pub fn authenticate_secret(
        &self,
        secret: &str,
    ) -> Result<AuthenticatedApiKey, ApiKeyAuthError> {
        let secret = secret.trim();
        if secret.is_empty() {
            return Err(ApiKeyAuthError::InvalidOrMissing);
        }
        let Ok(guard) = self.keys_by_secret.read() else {
            return Err(ApiKeyAuthError::InvalidOrMissing);
        };
        match guard.get(secret) {
            Some(key) if key.enabled => {
                if key.is_expired_at(chrono::Utc::now().timestamp()) {
                    return Err(ApiKeyAuthError::Expired {
                        key_id: key.id.clone(),
                        key_name: key.name.clone(),
                    });
                }
                Ok(key.clone())
            }
            _ => Err(ApiKeyAuthError::InvalidOrMissing),
        }
    }
}

/// Generate a new `sk-atb-<48 characters>` secret.
///
/// The alphabet is 62 characters, so bytes at or above 248 are rejected to
/// keep the distribution uniform instead of biasing the first eight symbols.
pub fn generate_api_key_secret() -> Result<String, String> {
    let random = SystemRandom::new();
    let mut secret = String::with_capacity(API_KEY_PREFIX.len() + API_KEY_RANDOM_LENGTH);
    secret.push_str(API_KEY_PREFIX);
    let mut produced = 0;
    let mut buffer = [0_u8; 64];
    while produced < API_KEY_RANDOM_LENGTH {
        random
            .fill(&mut buffer)
            .map_err(|_| "Failed to read the system random source".to_string())?;
        for byte in buffer {
            if produced >= API_KEY_RANDOM_LENGTH {
                break;
            }
            if byte >= 248 {
                continue;
            }
            secret.push(KEY_ALPHABET[usize::from(byte % 62)] as char);
            produced += 1;
        }
    }
    Ok(secret)
}

/// Extract a presented API key from headers and the query string.
///
/// Order follows AxonHub's `header.go`: `Authorization`, `x-api-key`,
/// `api-key`, the Google key headers, then the Gemini-style `?key=`. An
/// `Authorization` value may use `Bearer`, `Token` or `Api-Key`; a bare value
/// is accepted as-is.
pub fn extract_api_key_from_request(
    headers: &[(String, String)],
    query: Option<&str>,
) -> Option<String> {
    if let Some(value) = header_value(headers, "authorization") {
        if let Some(secret) = strip_authorization_prefix(value) {
            return Some(secret);
        }
    }
    for name in ["x-api-key", "api-key", "x-goog-api-key", "x-google-api-key"] {
        if let Some(value) = header_value(headers, name) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    query.and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, value)| key == "key" && !value.trim().is_empty())
            .map(|(_, value)| value.trim().to_string())
    })
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn strip_authorization_prefix(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    for prefix in ["Bearer", "Token", "Api-Key"] {
        let Some(head) = trimmed.get(..prefix.len()) else {
            continue;
        };
        if !head.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let rest = &trimmed[prefix.len()..];
        // A scheme with no credential is not a raw key.
        if rest.is_empty() {
            return None;
        }
        // A scheme must be separated from its credential by whitespace;
        // otherwise the whole value is a bare key that merely looks like one.
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let rest = rest.trim();
        return (!rest.is_empty()).then(|| rest.to_string());
    }
    Some(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::api_keys::brute_force::DEFAULT_BRUTE_FORCE_THRESHOLD;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn generated_keys_have_the_prefix_and_uniform_alphabet_length() {
        let first = generate_api_key_secret().expect("random key");
        let second = generate_api_key_secret().expect("random key");
        assert!(first.starts_with(API_KEY_PREFIX));
        assert_eq!(first.len(), API_KEY_PREFIX.len() + API_KEY_RANDOM_LENGTH);
        assert!(first[API_KEY_PREFIX.len()..]
            .bytes()
            .all(|byte| KEY_ALPHABET.contains(&byte)));
        assert_ne!(first, second);
    }

    #[test]
    fn authorization_accepts_bearer_token_api_key_and_bare_values() {
        for value in [
            "Bearer sk-atb-one",
            "bearer sk-atb-one",
            "Token sk-atb-one",
            "Api-Key sk-atb-one",
            "sk-atb-one",
        ] {
            assert_eq!(
                extract_api_key_from_request(&headers(&[("Authorization", value)]), None),
                Some("sk-atb-one".to_string()),
                "{value}"
            );
        }
        assert_eq!(
            extract_api_key_from_request(&headers(&[("authorization", "Bearer   ")]), None),
            None
        );
        assert_eq!(
            extract_api_key_from_request(&headers(&[("authorization", "BearerX")]), None),
            Some("BearerX".to_string()),
            "a scheme needs a whitespace separator; otherwise the value is a bare key"
        );
    }

    #[test]
    fn key_headers_and_query_are_checked_in_documented_order() {
        assert_eq!(
            extract_api_key_from_request(
                &headers(&[("X-Api-Key", "sk-atb-header")]),
                Some("key=sk-atb-query")
            ),
            Some("sk-atb-header".to_string())
        );
        assert_eq!(
            extract_api_key_from_request(
                &headers(&[("api-key", "sk-atb-plain")]),
                Some("key=sk-atb-query")
            ),
            Some("sk-atb-plain".to_string())
        );
        assert_eq!(
            extract_api_key_from_request(&headers(&[("X-Goog-Api-Key", "sk-atb-google")]), None),
            Some("sk-atb-google".to_string())
        );
        assert_eq!(
            extract_api_key_from_request(
                &headers(&[("x-google-api-key", "sk-atb-google-alt")]),
                None
            ),
            Some("sk-atb-google-alt".to_string())
        );
        // Query values arrive percent-encoded from Gemini clients.
        assert_eq!(
            extract_api_key_from_request(
                &headers(&[("Content-Type", "application/json")]),
                Some("alt=sse&key=sk%2Datb%2Dquery")
            ),
            Some("sk-atb-query".to_string())
        );
    }

    #[test]
    fn authenticate_short_circuits_when_disabled_and_enforces_enabled_keys() {
        let runtime = ApiKeyRuntime::new();
        assert!(!runtime.auth_enabled());
        assert_eq!(
            runtime.authenticate(&headers(&[("authorization", "Bearer anything")]), None),
            Ok(None)
        );

        runtime.auth_enabled.store(true, Ordering::Release);
        runtime.keys_by_secret.write().unwrap().insert(
            "sk-atb-enabled".to_string(),
            AuthenticatedApiKey {
                id: "key-1".to_string(),
                name: "Enabled".to_string(),
                enabled: true,
                channel_scope: ApiKeyAccessScope::Selected,
                allowed_channel_ids: HashSet::from(["channel-a".to_string()]),
                tool_scope: ApiKeyAccessScope::All,
                allowed_tool_names: HashSet::new(),
                allowed_ips: IpAllowlist::default(),
                rate_limit: None,
                max_total_cost_usd: None,
                max_total_requests: None,
                expires_at: None,
                allowed_models: Vec::new(),
            },
        );
        runtime.keys_by_secret.write().unwrap().insert(
            "sk-atb-disabled".to_string(),
            AuthenticatedApiKey {
                id: "key-2".to_string(),
                name: "Disabled".to_string(),
                enabled: false,
                channel_scope: ApiKeyAccessScope::All,
                allowed_channel_ids: HashSet::new(),
                tool_scope: ApiKeyAccessScope::All,
                allowed_tool_names: HashSet::new(),
                allowed_ips: IpAllowlist::default(),
                rate_limit: None,
                max_total_cost_usd: None,
                max_total_requests: None,
                expires_at: None,
                allowed_models: Vec::new(),
            },
        );

        assert_eq!(
            runtime.authenticate(&headers(&[]), None),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        assert_eq!(
            runtime.authenticate(&headers(&[("authorization", "Bearer wrong")]), None),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        assert_eq!(
            runtime.authenticate(
                &headers(&[("authorization", "Bearer sk-atb-disabled")]),
                None
            ),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        let key = runtime
            .authenticate(
                &headers(&[("authorization", "Bearer sk-atb-enabled")]),
                None,
            )
            .expect("valid key")
            .expect("authentication enabled");
        assert_eq!(key.id, "key-1");
        assert!(key.allows_channel("channel-a"));
        assert!(!key.allows_channel("channel-b"));
        assert!(key.allows_any_channel());
        assert!(key.allows_tool("any_tool"));
        assert!(
            key.allows_ip("203.0.113.9".parse().unwrap()),
            "a key without an allowlist accepts any address"
        );
    }

    #[test]
    fn configured_key_authentication_ignores_the_desktop_switch() {
        let runtime = ApiKeyRuntime::new();
        assert!(!runtime.has_enabled_key());
        runtime.keys_by_secret.write().unwrap().insert(
            "sk-atb-enabled".to_string(),
            AuthenticatedApiKey {
                id: "key-1".to_string(),
                name: "Enabled".to_string(),
                enabled: true,
                channel_scope: ApiKeyAccessScope::All,
                allowed_channel_ids: HashSet::new(),
                tool_scope: ApiKeyAccessScope::All,
                allowed_tool_names: HashSet::new(),
                allowed_ips: IpAllowlist::default(),
                rate_limit: None,
                max_total_cost_usd: None,
                max_total_requests: None,
                expires_at: None,
                allowed_models: Vec::new(),
            },
        );
        runtime.keys_by_secret.write().unwrap().insert(
            "sk-atb-disabled".to_string(),
            AuthenticatedApiKey {
                id: "key-2".to_string(),
                name: "Disabled".to_string(),
                enabled: false,
                channel_scope: ApiKeyAccessScope::All,
                allowed_channel_ids: HashSet::new(),
                tool_scope: ApiKeyAccessScope::All,
                allowed_tool_names: HashSet::new(),
                allowed_ips: IpAllowlist::default(),
                rate_limit: None,
                max_total_cost_usd: None,
                max_total_requests: None,
                expires_at: None,
                allowed_models: Vec::new(),
            },
        );
        assert!(runtime.has_enabled_key());
        assert!(!runtime.auth_enabled());

        // The desktop-facing methods still short-circuit while the switch is
        // off, so desktop behavior does not change.
        assert_eq!(
            runtime.authenticate(
                &headers(&[("authorization", "Bearer sk-atb-enabled")]),
                None,
            ),
            Ok(None)
        );
        // Server Fail-Closed uses the configured key table directly.
        let key = runtime
            .authenticate_configured_key(
                &headers(&[("authorization", "Bearer sk-atb-enabled")]),
                None,
            )
            .expect("configured key");
        assert_eq!(key.id, "key-1");
        assert_eq!(
            runtime.authenticate_configured_key(
                &headers(&[("authorization", "Bearer sk-atb-disabled")]),
                None,
            ),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        assert_eq!(
            runtime.authenticate_configured_key(&headers(&[]), None),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
    }

    #[test]
    fn authenticate_secret_trims_and_enforces_enabled_keys() {
        let runtime = ApiKeyRuntime::new();
        runtime.keys_by_secret.write().unwrap().insert(
            "sk-atb-enabled".to_string(),
            AuthenticatedApiKey {
                id: "key-1".to_string(),
                name: "Enabled".to_string(),
                enabled: true,
                channel_scope: ApiKeyAccessScope::All,
                allowed_channel_ids: HashSet::new(),
                tool_scope: ApiKeyAccessScope::All,
                allowed_tool_names: HashSet::new(),
                allowed_ips: IpAllowlist::default(),
                rate_limit: None,
                max_total_cost_usd: None,
                max_total_requests: None,
                expires_at: None,
                allowed_models: Vec::new(),
            },
        );
        runtime.keys_by_secret.write().unwrap().insert(
            "sk-atb-disabled".to_string(),
            AuthenticatedApiKey {
                id: "key-2".to_string(),
                name: "Disabled".to_string(),
                enabled: false,
                channel_scope: ApiKeyAccessScope::All,
                allowed_channel_ids: HashSet::new(),
                tool_scope: ApiKeyAccessScope::All,
                allowed_tool_names: HashSet::new(),
                allowed_ips: IpAllowlist::default(),
                rate_limit: None,
                max_total_cost_usd: None,
                max_total_requests: None,
                expires_at: None,
                allowed_models: Vec::new(),
            },
        );

        let key = runtime
            .authenticate_secret("  sk-atb-enabled \n")
            .expect("trimmed enabled key");
        assert_eq!(key.id, "key-1");
        assert_eq!(
            runtime.authenticate_secret(""),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        assert_eq!(
            runtime.authenticate_secret("   "),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        assert_eq!(
            runtime.authenticate_secret("sk-atb-unknown"),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
        assert_eq!(
            runtime.authenticate_secret("sk-atb-disabled"),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
    }

    #[test]
    fn refresh_loads_the_global_allowlist_and_network_switch() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let runtime = ApiKeyRuntime::new();
        runtime.refresh(&db).expect("refresh defaults");
        assert!(!runtime.auth_enabled());
        assert!(!runtime.allow_remote());
        assert!(
            runtime.allows_global_ip("203.0.113.9".parse().unwrap()),
            "an empty allowlist admits every address"
        );

        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable auth");
        crate::plugins::store::set_api_key_network_access(
            &db,
            true,
            vec!["192.168.31.0/24".to_string()],
        )
        .expect("set network access");
        runtime.refresh(&db).expect("refresh network policy");

        assert!(runtime.auth_enabled());
        assert!(runtime.allow_remote());
        assert!(runtime.allows_global_ip("192.168.31.10".parse().unwrap()));
        assert!(!runtime.allows_global_ip("10.0.0.5".parse().unwrap()));
        assert!(runtime.allows_global_peer(Some("192.168.31.10".parse().unwrap())));
        assert!(!runtime.allows_global_peer(None));
    }

    #[test]
    fn refresh_skips_keys_with_a_malformed_allowlist() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable auth");
        let (record, secret) = store::create_api_key(
            &db,
            crate::plugins::api_keys::types::CreatePluginApiKeyInput {
                name: "Remote key".to_string(),
                allowed_ips: Some(vec!["192.168.31.3".to_string()]),
                ..Default::default()
            },
        )
        .expect("create key");

        // Simulate a hand-edited row: the stored allowlist is not validated.
        let mut value = serde_json::to_value(&record).expect("record json");
        value["allowedIps"] = serde_json::json!(["not-an-ip"]);
        db.with_conn(|conn| {
            crate::db::helpers::db_put(
                conn,
                crate::db::schema::DbTable::PluginEntity(
                    crate::db::schema::PluginEntityKind::ApiKey,
                ),
                &record.id,
                &value,
            )
        })
        .expect("store malformed row");

        let runtime = ApiKeyRuntime::new();
        runtime.refresh(&db).expect("refresh");
        assert_eq!(
            runtime.authenticate(&headers(&[("authorization", &format!("Bearer {secret}"))]), None),
            Err(ApiKeyAuthError::InvalidOrMissing),
            "a malformed allowlist must disable the key instead of opening it"
        );
    }

    #[test]
    fn scope_helpers_enforce_all_selected_and_none() {
        let mut key = AuthenticatedApiKey {
            id: "key-1".to_string(),
            name: "Scoped".to_string(),
            enabled: true,
            channel_scope: ApiKeyAccessScope::All,
            allowed_channel_ids: HashSet::from(["channel-a".to_string()]),
            tool_scope: ApiKeyAccessScope::Selected,
            allowed_tool_names: HashSet::from(["web_search".to_string()]),
            allowed_ips: IpAllowlist::default(),
            rate_limit: None,
            max_total_cost_usd: None,
            max_total_requests: None,
            expires_at: None,
            allowed_models: Vec::new(),
        };
        assert!(key.allows_any_channel());
        assert!(key.allows_channel("anything"));
        assert!(key.allows_any_tool());
        assert!(key.allows_tool("web_search"));
        assert!(key.allows_tool(" web_search "));
        assert!(!key.allows_tool("web_fetch"));

        key.channel_scope = ApiKeyAccessScope::Selected;
        assert!(key.allows_any_channel());
        assert!(key.allows_channel("channel-a"));
        assert!(!key.allows_channel("channel-b"));

        key.channel_scope = ApiKeyAccessScope::None;
        assert!(!key.allows_any_channel());
        assert!(!key.allows_channel("channel-a"));

        key.tool_scope = ApiKeyAccessScope::None;
        assert!(!key.allows_any_tool());
        assert!(!key.allows_tool("web_search"));

        key.tool_scope = ApiKeyAccessScope::All;
        assert!(key.allows_tool("any_tool"));
    }

    #[test]
    fn refresh_loads_effective_and_explicit_scopes() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable auth");
        let create = |input: crate::plugins::api_keys::types::CreatePluginApiKeyInput| {
            store::create_api_key(&db, input).expect("create key").1
        };
        // Legacy-style global key (no explicit scopes, empty channels).
        let global_secret = create(crate::plugins::api_keys::types::CreatePluginApiKeyInput {
            name: "Global".to_string(),
            ..Default::default()
        });
        // Legacy-style channel-scoped key.
        let channel_secret = create(crate::plugins::api_keys::types::CreatePluginApiKeyInput {
            name: "Channel".to_string(),
            allowed_channel_ids: Some(vec![" channel-a ".to_string()]),
            ..Default::default()
        });
        // New key restricted to two search tools and no channels.
        let search_secret = create(crate::plugins::api_keys::types::CreatePluginApiKeyInput {
            name: "Search".to_string(),
            channel_scope: Some(ApiKeyAccessScope::None),
            tool_scope: Some(ApiKeyAccessScope::Selected),
            allowed_tool_names: Some(vec![
                "web_search".to_string(),
                " web_fetch ".to_string(),
            ]),
            ..Default::default()
        });

        let runtime = ApiKeyRuntime::new();
        runtime.refresh(&db).expect("refresh");
        let auth = |secret: &str| {
            runtime
                .authenticate(
                    &headers(&[("authorization", &format!("Bearer {secret}"))]),
                    None,
                )
                .expect("valid key")
                .expect("auth enabled")
        };

        let global = auth(&global_secret);
        assert_eq!(global.channel_scope, ApiKeyAccessScope::All);
        assert_eq!(global.tool_scope, ApiKeyAccessScope::All);
        assert!(global.allows_channel("channel-a"));
        assert!(global.allows_tool("anything"));

        let channel = auth(&channel_secret);
        assert_eq!(channel.channel_scope, ApiKeyAccessScope::Selected);
        assert_eq!(channel.tool_scope, ApiKeyAccessScope::None);
        assert!(channel.allows_channel("channel-a"));
        assert!(!channel.allows_channel("channel-b"));
        assert!(!channel.allows_any_tool());

        let search = auth(&search_secret);
        assert_eq!(search.channel_scope, ApiKeyAccessScope::None);
        assert!(!search.allows_any_channel());
        assert!(search.allowed_channel_ids.is_empty());
        assert_eq!(search.tool_scope, ApiKeyAccessScope::Selected);
        assert!(search.allows_tool("web_search"));
        assert!(search.allows_tool("web_fetch"));
        assert!(!search.allows_tool("other_tool"));
    }

    fn quota_key(
        id: &str,
        max_total_cost_usd: Option<&str>,
        max_total_requests: Option<u64>,
    ) -> AuthenticatedApiKey {
        AuthenticatedApiKey {
            id: id.to_string(),
            name: "Quota key".to_string(),
            enabled: true,
            channel_scope: ApiKeyAccessScope::All,
            allowed_channel_ids: HashSet::new(),
            tool_scope: ApiKeyAccessScope::All,
            allowed_tool_names: HashSet::new(),
            allowed_ips: IpAllowlist::default(),
            rate_limit: None,
            max_total_cost_usd: parse_max_total_cost_usd(max_total_cost_usd),
            max_total_requests,
            expires_at: None,
            allowed_models: Vec::new(),
        }
    }

    fn insert_usage_row(
        db: &SqliteDbState,
        request_id: &str,
        api_key_id: &str,
        request_count: i64,
        cost: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, usage_request_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, status_code, stream_outcome, created_at, api_key_id
                 ) VALUES (?1, 'provider-a', 'claude', 'model-a', ?2, 0, 0, 0, 0, ?3, 200, 'completed', 1700000000, ?4)",
                rusqlite::params![request_id, request_count, cost, api_key_id],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert usage row");
    }

    #[test]
    fn authenticated_key_limit_helpers_detect_configured_dimensions() {
        let plain = quota_key("plain", None, None);
        assert!(!plain.has_quota_limits());
        assert!(!plain.has_rate_limit());
        assert!(!plain.has_any_limits());

        let request_limited = quota_key("requests", None, Some(5));
        assert!(request_limited.has_quota_limits());
        assert!(!request_limited.has_rate_limit());
        assert!(request_limited.has_any_limits());

        let cost_limited = quota_key("cost", Some("2.5"), None);
        assert!(cost_limited.has_quota_limits());
        assert_eq!(
            cost_limited.max_total_cost_usd,
            Some(Decimal::from_str_exact("2.5").unwrap())
        );

        let mut rate_limited = quota_key("rate", None, None);
        rate_limited.rate_limit = Some(ApiKeyRateLimitConfig::default());
        assert!(!rate_limited.has_rate_limit(), "an empty config is inactive");
        assert!(!rate_limited.has_any_limits());
        rate_limited.rate_limit = Some(ApiKeyRateLimitConfig {
            rpm: Some(5),
            ..ApiKeyRateLimitConfig::default()
        });
        assert!(rate_limited.has_rate_limit());
        assert!(rate_limited.has_any_limits());
    }

    #[test]
    fn quota_rejections_expose_stable_codes_and_messages() {
        let cost = ApiKeyQuotaRejection::CostQuotaExceeded {
            current: "10.000000".to_string(),
            limit: "10".to_string(),
        };
        assert_eq!(cost.error_code(), "api_key_cost_quota_exhausted");
        assert_eq!(
            cost.message(),
            "API key total cost limit exceeded ($10.000000 / $10)"
        );
        assert_eq!(cost.to_string(), cost.message());

        let requests = ApiKeyQuotaRejection::RequestQuotaExceeded {
            current: 100,
            limit: 100,
        };
        assert_eq!(requests.error_code(), "api_key_request_quota_exhausted");
        assert_eq!(
            requests.message(),
            "API key total request limit exceeded (100 / 100)"
        );
    }

    #[test]
    fn reserve_quota_without_limits_returns_false_without_touching_state() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let runtime = ApiKeyRuntime::new();
        let key = quota_key("plain", None, None);
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(false));
        assert!(runtime.quota_usage.lock().unwrap().is_empty());
    }

    #[test]
    fn reserve_quota_counts_requests_and_rejects_once_exhausted() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let runtime = ApiKeyRuntime::new();
        let key = quota_key("key-requests", None, Some(2));

        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));
        assert_eq!(
            runtime.reserve_quota(&db, &key),
            Err(ApiKeyQuotaRejection::RequestQuotaExceeded {
                current: 2,
                limit: 2,
            })
        );
        assert_eq!(
            runtime
                .quota_usage
                .lock()
                .unwrap()
                .get("key-requests")
                .unwrap()
                .request_count,
            2,
            "a rejected reservation must not modify the counter"
        );
    }

    #[test]
    fn reserve_quota_ignores_tool_call_counts() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        for _ in 0..3 {
            crate::plugins::api_keys::usage::record_api_key_tool_call(
                &db,
                "key-tools",
                "web_search",
                true,
            )
            .unwrap();
        }
        let runtime = ApiKeyRuntime::new();
        let key = quota_key("key-tools", None, Some(1));

        // Tool calls must not count toward the model request quota baseline:
        // the first reservation succeeds and only the second exhausts it.
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));
        assert_eq!(
            runtime.reserve_quota(&db, &key),
            Err(ApiKeyQuotaRejection::RequestQuotaExceeded {
                current: 1,
                limit: 1,
            })
        );
    }

    #[test]
    fn reserve_quota_loads_the_baseline_and_enforces_the_cost_limit() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        insert_usage_row(&db, "req-1", "key-cost", 1, "10.000000");
        let runtime = ApiKeyRuntime::new();
        let key = quota_key("key-cost", Some("10"), None);

        assert_eq!(
            runtime.reserve_quota(&db, &key),
            Err(ApiKeyQuotaRejection::CostQuotaExceeded {
                current: "10.000000".to_string(),
                limit: "10".to_string(),
            })
        );
        assert_eq!(
            runtime
                .quota_usage
                .lock()
                .unwrap()
                .get("key-cost")
                .unwrap()
                .request_count,
            1,
            "the rejected reservation must keep the baseline request count"
        );

        insert_usage_row(&db, "req-2", "key-below", 1, "2.500000");
        let below = quota_key("key-below", Some("10"), None);
        assert_eq!(runtime.reserve_quota(&db, &below), Ok(true));
        let usage = runtime.quota_usage.lock().unwrap();
        let counter = usage.get("key-below").unwrap();
        assert_eq!(counter.total_cost_usd, Decimal::from_str_exact("2.5").unwrap());
        assert_eq!(counter.request_count, 2, "baseline 1 + reserved 1");
    }

    #[test]
    fn record_usage_cost_only_accumulates_for_cached_keys() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let runtime = ApiKeyRuntime::new();
        let key = quota_key("key-cached", Some("10"), Some(10));
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));

        runtime.record_usage_cost("key-cached", Decimal::from_str_exact("3.5").unwrap());
        runtime.record_usage_cost("key-cached", Decimal::ZERO);
        runtime.record_usage_cost("key-cached", Decimal::from_str_exact("-1").unwrap());
        {
            let usage = runtime.quota_usage.lock().unwrap();
            let counter = usage.get("key-cached").unwrap();
            assert_eq!(counter.total_cost_usd, Decimal::from_str_exact("3.5").unwrap());
            assert_eq!(counter.request_count, 1);
        }

        // An uncached key is not inserted; its next baseline load reads the
        // persisted cost from SQLite without double counting.
        runtime.record_usage_cost("key-uncached", Decimal::from_str_exact("4").unwrap());
        assert!(!runtime.quota_usage.lock().unwrap().contains_key("key-uncached"));
        insert_usage_row(&db, "req-uncached", "key-uncached", 1, "4.000000");
        let uncached = quota_key("key-uncached", Some("10"), None);
        assert_eq!(runtime.reserve_quota(&db, &uncached), Ok(true));
        let usage = runtime.quota_usage.lock().unwrap();
        let counter = usage.get("key-uncached").unwrap();
        assert_eq!(counter.total_cost_usd, Decimal::from_str_exact("4").unwrap());
        assert_eq!(counter.request_count, 2);
    }

    #[test]
    fn reserve_quota_is_atomic_under_concurrency() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let runtime = Arc::new(ApiKeyRuntime::new());
        let key = quota_key("key-concurrent", None, Some(5));

        let results = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let runtime = Arc::clone(&runtime);
                    let db = db.clone();
                    let key = key.clone();
                    scope.spawn(move || runtime.reserve_quota(&db, &key))
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("reservation thread"))
                .collect::<Vec<_>>()
        });

        let accepted = results.iter().filter(|result| **result == Ok(true)).count();
        let rejected = results
            .iter()
            .filter(|result| {
                matches!(
                    result,
                    Err(ApiKeyQuotaRejection::RequestQuotaExceeded {
                        current: 5,
                        limit: 5
                    })
                )
            })
            .count();
        assert_eq!(accepted, 5, "exactly the quota may be reserved");
        assert_eq!(rejected, 11, "every other concurrent request is rejected");
        assert_eq!(
            runtime
                .quota_usage
                .lock()
                .unwrap()
                .get("key-concurrent")
                .unwrap()
                .request_count,
            5
        );
    }

    #[test]
    fn rollback_request_reservation_decrements_cached_counter() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let runtime = ApiKeyRuntime::new();
        let key = quota_key("key-rollback", None, Some(2));
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));

        runtime.rollback_request_reservation("key-rollback");
        assert_eq!(
            runtime
                .quota_usage
                .lock()
                .unwrap()
                .get("key-rollback")
                .unwrap()
                .request_count,
            1
        );
        assert_eq!(runtime.reserve_quota(&db, &key), Ok(true));
        runtime.rollback_request_reservation("missing-key");
    }

    #[test]
    fn remove_key_runtime_state_clears_quota_cache_and_rate_counters() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = ApiKeyRuntime::new_with_state_path(dir.path().join("state.json"));
        let config = ApiKeyRateLimitConfig {
            rpm: Some(1),
            ..ApiKeyRateLimitConfig::default()
        };
        let channel_config = config.to_channel_rate_limit_config();
        runtime
            .rate_limiter()
            .try_acquire_rate("key-remove", "", &channel_config)
            .expect("record one request");
        assert!(
            runtime
                .rate_limiter()
                .get_channel_status("key-remove", Some(&channel_config), &[])
                .exhausted
        );
        runtime
            .quota_usage
            .lock()
            .unwrap()
            .insert(
                "key-remove".to_string(),
                ApiKeyQuotaCounter {
                    request_count: 1,
                    total_cost_usd: Decimal::ONE,
                },
            );

        runtime.remove_key_runtime_state("key-remove");

        assert!(!runtime.quota_usage.lock().unwrap().contains_key("key-remove"));
        let status = runtime
            .rate_limiter()
            .get_channel_status("key-remove", Some(&channel_config), &[]);
        assert_eq!(
            status.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            0
        );
        assert!(!status.exhausted);

        runtime
            .quota_usage
            .lock()
            .unwrap()
            .insert("key-other".to_string(), ApiKeyQuotaCounter::default());
        runtime.invalidate_quota_cache();
        assert!(runtime.quota_usage.lock().unwrap().is_empty());
    }

    #[test]
    fn refresh_syncs_rate_limit_config_and_prunes_removed_quota_cache() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable auth");
        let rate_limit = ApiKeyRateLimitConfig {
            rpm: Some(5),
            max_concurrent: Some(2),
            ..ApiKeyRateLimitConfig::default()
        };
        let (kept, kept_secret) = store::create_api_key(
            &db,
            crate::plugins::api_keys::types::CreatePluginApiKeyInput {
                name: "Kept".to_string(),
                rate_limit: Some(rate_limit.clone()),
                max_total_requests: Some(10),
                ..Default::default()
            },
        )
        .expect("create kept key");
        let (removed, _) = store::create_api_key(
            &db,
            crate::plugins::api_keys::types::CreatePluginApiKeyInput {
                name: "Removed".to_string(),
                max_total_requests: Some(10),
                ..Default::default()
            },
        )
        .expect("create removed key");

        let dir = tempfile::tempdir().unwrap();
        let runtime = ApiKeyRuntime::new_with_state_path(dir.path().join("state.json"));
        runtime.refresh(&db).expect("refresh");

        let auth = runtime
            .authenticate_configured_key(
                &headers(&[("authorization", &format!("Bearer {kept_secret}"))]),
                None,
            )
            .expect("authenticated key");
        assert_eq!(auth.rate_limit, Some(rate_limit.clone()));
        assert_eq!(auth.max_total_requests, Some(10));
        assert!(auth.has_rate_limit());
        assert!(auth.has_quota_limits());
        let channel_config = rate_limit.to_channel_rate_limit_config();
        let status = runtime
            .rate_limiter()
            .get_channel_status(&kept.id, Some(&channel_config), &[]);
        assert!(status.config.is_some());

        assert_eq!(runtime.reserve_quota(&db, &auth), Ok(true));
        let removed_key = quota_key(&removed.id, None, Some(10));
        assert_eq!(runtime.reserve_quota(&db, &removed_key), Ok(true));
        {
            let usage = runtime.quota_usage.lock().unwrap();
            assert!(usage.contains_key(&kept.id));
            assert!(usage.contains_key(&removed.id));
        }

        store::delete_api_key(&db, &removed.id).expect("delete removed key");
        runtime.refresh(&db).expect("refresh after delete");
        let usage = runtime.quota_usage.lock().unwrap();
        assert!(usage.contains_key(&kept.id));
        assert!(
            !usage.contains_key(&removed.id),
            "keys missing from the database are pruned from the quota cache"
        );
    }

    #[test]
    fn flush_if_dirty_persists_api_key_rate_limit_state() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("api-key-rate-limit-state.json");
        let runtime = ApiKeyRuntime::new_with_state_path(state_path.clone());
        let config = ApiKeyRateLimitConfig {
            rph: Some(1),
            ..ApiKeyRateLimitConfig::default()
        };
        runtime
            .rate_limiter()
            .try_acquire_rate("key-flush", "", &config.to_channel_rate_limit_config())
            .expect("record one request");
        runtime.flush_if_dirty().expect("flush state");
        let persisted = std::fs::read_to_string(&state_path).expect("state file");
        assert!(persisted.contains("key-flush"), "{persisted}");
    }

    #[test]
    fn key_expiration_helpers_check_boundaries() {
        let mut key = quota_key("expiring", None, None);
        assert!(!key.is_expired_at(i64::MAX), "no expiry never expires");
        assert_eq!(key.allows_model("anything"), true);
        key.expires_at = Some(1_000);
        assert!(!key.is_expired_at(999));
        assert!(key.is_expired_at(1_000));
        assert!(key.is_expired_at(1_001));
    }

    #[test]
    fn allowed_models_match_exact_prefix_case_insensitive_and_provider_prefixed() {
        let mut key = quota_key("models", None, None);
        assert!(key.allows_model("anything"));
        assert!(key.allows_model(""));

        key.allowed_models = vec![
            "gpt-4o".to_string(),
            "claude-*".to_string(),
            "google/gemini-2.5-pro".to_string(),
        ];
        assert!(key.allows_model("gpt-4o"));
        assert!(key.allows_model(" GPT-4O "));
        assert!(key.allows_model("gpt-4o-mini") == false);
        assert!(key.allows_model("claude-3-7-sonnet"));
        assert!(key.allows_model("openai/claude-3-7-sonnet"));
        assert!(key.allows_model("CLAUDE-*"));
        assert!(key.allows_model("google/gemini-2.5-pro"));
        // Candidate matching splits the *request* model; a bare request does not
        // match a provider-qualified rule.
        assert!(!key.allows_model("gemini-2.5-pro"));
        key.allowed_models.push("gemini-2.5-pro".to_string());
        assert!(key.allows_model("google/gemini-2.5-pro"));
        assert!(key.allows_model("gemini-2.5-pro"));
        assert!(!key.allows_model("gemini-2.5-flash"));
        assert!(!key.allows_model("openai/gpt-4o-mini"));
        assert!(!key.allows_model(""));
        assert!(!key.allows_model("   "));
    }

    #[test]
    fn expired_keys_return_expired_not_invalid_or_missing() {
        let runtime = ApiKeyRuntime::new();
        runtime.auth_enabled.store(true, Ordering::Release);
        let mut expired = quota_key("key-expired", None, None);
        expired.name = "Trial".to_string();
        expired.expires_at = Some(chrono::Utc::now().timestamp() - 60);
        runtime
            .keys_by_secret
            .write()
            .unwrap()
            .insert("sk-atb-expired".to_string(), expired);
        let mut disabled = quota_key("key-disabled", None, None);
        disabled.enabled = false;
        disabled.expires_at = Some(chrono::Utc::now().timestamp() - 60);
        runtime
            .keys_by_secret
            .write()
            .unwrap()
            .insert("sk-atb-disabled".to_string(), disabled);

        assert_eq!(
            runtime.authenticate(
                &headers(&[("authorization", "Bearer sk-atb-expired")]),
                None
            ),
            Err(ApiKeyAuthError::Expired {
                key_id: "key-expired".to_string(),
                key_name: "Trial".to_string(),
            })
        );
        assert_eq!(
            runtime.authenticate_secret("sk-atb-disabled"),
            Err(ApiKeyAuthError::InvalidOrMissing),
            "disabled keys stay indistinguishable from unknown keys"
        );
        assert_eq!(
            runtime.authenticate_secret("sk-atb-missing"),
            Err(ApiKeyAuthError::InvalidOrMissing)
        );
    }

    #[test]
    fn refresh_loads_expires_at_and_allowed_models() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable auth");
        let (record, secret) = store::create_api_key(
            &db,
            crate::plugins::api_keys::types::CreatePluginApiKeyInput {
                name: "Trial".to_string(),
                expires_at: Some("2099-01-02T03:04:05+08:00".to_string()),
                allowed_models: Some(vec![" GPT-4o* ".to_string(), "Claude".to_string()]),
                ..Default::default()
            },
        )
        .expect("create key");

        let runtime = ApiKeyRuntime::new();
        runtime.refresh(&db).expect("refresh");
        let key = runtime
            .authenticate_secret(&secret)
            .expect("authenticate refreshed key");
        assert_eq!(
            key.expires_at,
            Some(
                chrono::DateTime::parse_from_rfc3339("2099-01-01T19:04:05Z")
                    .unwrap()
                    .timestamp()
            )
        );
        assert_eq!(key.allowed_models, vec!["gpt-4o*", "claude"]);
        assert!(key.allows_model("gpt-4o-mini"));
        assert!(key.allows_model("provider/claude"));
        assert!(!key.allows_model("claude-opus"));

        // Clearing expiresAt and allowedModels updates the runtime snapshot.
        store::update_api_key(
            &db,
            crate::plugins::api_keys::types::UpdatePluginApiKeyInput {
                id: record.id.clone(),
                expires_at: Some(String::new()),
                allowed_models: Some(Vec::new()),
                ..Default::default()
            },
        )
        .expect("clear fields");
        runtime.refresh(&db).expect("refresh after clear");
        let key = runtime.authenticate_secret(&secret).expect("key");
        assert_eq!(key.expires_at, None);
        assert!(key.allowed_models.is_empty());
        assert!(key.allows_model("anything"));
    }

    #[test]
    fn runtime_ip_ban_helpers_delegate_and_validate_input() {
        let runtime = ApiKeyRuntime::new();
        let remote: IpAddr = "203.0.113.55".parse().unwrap();
        for _ in 0..DEFAULT_BRUTE_FORCE_THRESHOLD {
            assert!(runtime.record_auth_failure(remote).is_none());
        }
        let entry = runtime
            .record_auth_failure(remote)
            .expect("101st failure bans");
        assert_eq!(entry.ip, "203.0.113.55");
        assert!(runtime.check_ip_banned(remote).is_some());
        assert_eq!(runtime.list_ip_bans().len(), 1);

        // Loopback is never banned.
        let loopback: IpAddr = "127.0.0.1".parse().unwrap();
        assert!(runtime.check_ip_banned(loopback).is_none());
        assert!(runtime.record_auth_failure(loopback).is_none());

        assert_eq!(runtime.unban_ip("not-an-ip").unwrap_err(), "Invalid IP address: 'not-an-ip'");
        assert_eq!(runtime.unban_ip(" 203.0.113.55 ").unwrap(), true);
        assert!(runtime.check_ip_banned(remote).is_none());
        assert_eq!(runtime.unban_ip("203.0.113.55").unwrap(), false);

        for _ in 0..=DEFAULT_BRUTE_FORCE_THRESHOLD {
            runtime.record_auth_failure(remote);
        }
        assert_eq!(runtime.clear_ip_bans(), 1);
        assert!(runtime.list_ip_bans().is_empty());
    }
}
