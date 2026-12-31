//! Per-IP brute-force protection for gateway API key authentication.
//!
//! Failed authentications from non-loopback peers are counted in a sliding
//! window. Once a peer exceeds the threshold, further requests from that IP
//! are rejected until the ban expires. The policy is configurable and active
//! bans (automatic and manual) are persisted in the SQLite `settings` row
//! `gateway_ip_bans`, so restarts keep unexpired bans. Failure counters stay
//! in memory; the database is only written when a ban/policy changes.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use serde::{Deserialize, Serialize};

use crate::db::helpers::{db_get, db_put};
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;

use super::ip_filter::{is_loopback_ip, unmap_ip};

/// Emergency switch that disables IP ban blocking without clearing records.
pub const ENV_IP_BAN_DISABLE: &str = "AI_TOOLBOX_IP_BAN_DISABLE";
/// SQLite `settings` row holding the persisted gateway IP ban policy + bans.
pub const GATEWAY_IP_BANS_SETTINGS_ID: &str = "gateway_ip_bans";

/// Failures allowed within the window before an IP is banned. The
/// `threshold + 1`-th failure triggers the ban.
pub const DEFAULT_BRUTE_FORCE_THRESHOLD: u32 = 100;
/// Sliding window in seconds for counting failed authentications.
pub const DEFAULT_BRUTE_FORCE_WINDOW_SECS: u64 = 15 * 60;
/// How long a triggered ban lasts, in seconds.
pub const DEFAULT_BRUTE_FORCE_BAN_SECS: u64 = 60 * 60;
/// Default ban length in minutes.
pub const DEFAULT_GATEWAY_BAN_MINUTES: u64 = 60;
/// Valid range for [`GatewayBruteForceConfig::threshold`].
pub const MIN_GATEWAY_THRESHOLD: u32 = 1;
pub const MAX_GATEWAY_THRESHOLD: u32 = 10_000;
/// Valid range for [`GatewayBruteForceConfig::window_secs`].
pub const MIN_GATEWAY_WINDOW_SECS: u64 = 10;
pub const MAX_GATEWAY_WINDOW_SECS: u64 = 24 * 60 * 60;
/// Valid range for [`GatewayBruteForceConfig::ban_minutes`].
pub const MIN_GATEWAY_BAN_MINUTES: u64 = 1;
pub const MAX_GATEWAY_BAN_MINUTES: u64 = 30 * 24 * 60;
/// Upper bound on tracked IPs; the least recently active entries are evicted.
pub const MAX_TRACKED_IPS: usize = 4096;
/// Maximum characters kept from a manual ban reason.
pub const MAX_BAN_REASON_CHARS: usize = 200;

/// `source` value attached to bans produced by gateway API key auth.
pub const IP_BAN_SOURCE_GATEWAY_API_KEY: &str = "gateway_api_key";
/// `source` value attached to bans produced by panel login failures.
pub const IP_BAN_SOURCE_PANEL_LOGIN: &str = "panel_login";
/// `source` value attached to administrator-created bans.
pub const IP_BAN_SOURCE_MANUAL: &str = "manual";

/// Ban scope covering only the management panel.
pub const IP_BAN_SCOPE_PANEL: &str = "panel";
/// Ban scope covering only the gateway API.
pub const IP_BAN_SCOPE_GATEWAY: &str = "gateway";
/// Ban scope covering both the panel and the gateway API.
pub const IP_BAN_SCOPE_ALL: &str = "all";

/// Whether `AI_TOOLBOX_IP_BAN_DISABLE` is set to a truthy value.
pub fn ip_ban_disabled_by_env() -> bool {
    match std::env::var(ENV_IP_BAN_DISABLE) {
        Ok(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

fn default_true() -> bool {
    true
}

fn default_gateway_threshold() -> u32 {
    DEFAULT_BRUTE_FORCE_THRESHOLD
}

fn default_gateway_window_secs() -> u64 {
    DEFAULT_BRUTE_FORCE_WINDOW_SECS
}

fn default_gateway_ban_minutes() -> u64 {
    DEFAULT_GATEWAY_BAN_MINUTES
}

/// Persisted gateway API key brute-force policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayBruteForceConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_gateway_threshold")]
    pub threshold: u32,
    #[serde(default = "default_gateway_window_secs")]
    pub window_secs: u64,
    #[serde(default = "default_gateway_ban_minutes")]
    pub ban_minutes: u64,
    #[serde(default = "default_true")]
    pub exempt_loopback: bool,
}

impl Default for GatewayBruteForceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: DEFAULT_BRUTE_FORCE_THRESHOLD,
            window_secs: DEFAULT_BRUTE_FORCE_WINDOW_SECS,
            ban_minutes: DEFAULT_GATEWAY_BAN_MINUTES,
            exempt_loopback: true,
        }
    }
}

/// Validate a gateway brute-force policy and return the normalized value.
pub fn normalize_gateway_brute_force_config(
    config: &GatewayBruteForceConfig,
) -> Result<GatewayBruteForceConfig, String> {
    if !(MIN_GATEWAY_THRESHOLD..=MAX_GATEWAY_THRESHOLD).contains(&config.threshold) {
        return Err(format!(
            "threshold must be between {MIN_GATEWAY_THRESHOLD} and {MAX_GATEWAY_THRESHOLD} (got {})",
            config.threshold
        ));
    }
    if !(MIN_GATEWAY_WINDOW_SECS..=MAX_GATEWAY_WINDOW_SECS).contains(&config.window_secs) {
        return Err(format!(
            "windowSecs must be between {MIN_GATEWAY_WINDOW_SECS} and {MAX_GATEWAY_WINDOW_SECS} (got {})",
            config.window_secs
        ));
    }
    if !(MIN_GATEWAY_BAN_MINUTES..=MAX_GATEWAY_BAN_MINUTES).contains(&config.ban_minutes) {
        return Err(format!(
            "banMinutes must be between {MIN_GATEWAY_BAN_MINUTES} and {MAX_GATEWAY_BAN_MINUTES} (got {})",
            config.ban_minutes
        ));
    }
    Ok(config.clone())
}

/// Trim a manual ban reason, truncating to [`MAX_BAN_REASON_CHARS`].
pub fn normalize_ban_reason(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(MAX_BAN_REASON_CHARS).collect();
    let truncated = truncated.trim_end();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated.to_string())
    }
}

/// Normalize a scope string to one of `panel`, `gateway` or `all`.
pub fn normalize_ip_ban_scope(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        IP_BAN_SCOPE_PANEL => IP_BAN_SCOPE_PANEL,
        IP_BAN_SCOPE_ALL => IP_BAN_SCOPE_ALL,
        _ => IP_BAN_SCOPE_GATEWAY,
    }
}

/// One active IP ban, as returned by the admin commands and the gateway.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpBanEntry {
    pub ip: String,
    pub source: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub failure_count: u32,
    pub banned_at: u64,
    /// Unix seconds when the ban expires; `None` means permanent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    /// Seconds left until `expires_at`; `None` means permanent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_secs: Option<u64>,
    pub permanent: bool,
}

/// One persisted IP ban record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedIpBanRecord {
    pub ip: String,
    pub source: String,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub failure_count: u32,
    pub banned_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// Persisted snapshot of the gateway brute-force policy and active bans.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedGatewayIpBanState {
    #[serde(default)]
    pub config: GatewayBruteForceConfig,
    #[serde(default)]
    pub bans: Vec<PersistedIpBanRecord>,
}

type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Debug)]
struct BanRecord {
    source: String,
    scope: String,
    reason: Option<String>,
    banned_at: u64,
    expires_at: Option<u64>,
    failure_count: u32,
}

impl BanRecord {
    fn is_active(&self, now: u64) -> bool {
        self.expires_at.map_or(true, |expires| now < expires)
    }
}

#[derive(Debug, Default)]
struct TrackedIp {
    /// Failure timestamps inside the current sliding window.
    failures: Vec<u64>,
    ban: Option<BanRecord>,
    /// Last failure time, used to evict the least recently active IPs.
    last_seen: u64,
}

impl TrackedIp {
    fn is_empty(&self) -> bool {
        self.ban.is_none() && self.failures.is_empty()
    }
}

/// Thread-safe in-memory brute-force guard keyed by client IP.
pub struct IpBruteForceGuard {
    config: RwLock<GatewayBruteForceConfig>,
    /// Exact ban duration in seconds used by legacy constructors / tests.
    ban_secs_override: Option<u64>,
    max_tracked_ips: usize,
    now: ClockFn,
    state: Mutex<HashMap<IpAddr, TrackedIp>>,
}

impl Default for IpBruteForceGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl IpBruteForceGuard {
    /// Guard with the production defaults and the system clock.
    pub fn new() -> Self {
        Self::with_clock_and_config(
            GatewayBruteForceConfig::default(),
            None,
            MAX_TRACKED_IPS,
            Arc::new(system_now_secs),
        )
    }

    /// Guard with custom threshold, window, ban duration and clock.
    pub fn with_config(
        threshold: u32,
        window_secs: u64,
        ban_secs: u64,
        now: ClockFn,
    ) -> Self {
        Self::with_config_and_capacity(threshold, window_secs, ban_secs, MAX_TRACKED_IPS, now)
    }

    /// Like [`Self::with_config`] but with a custom tracked-IP capacity.
    pub fn with_config_and_capacity(
        threshold: u32,
        window_secs: u64,
        ban_secs: u64,
        max_tracked_ips: usize,
        now: ClockFn,
    ) -> Self {
        let config = GatewayBruteForceConfig {
            enabled: true,
            threshold,
            window_secs,
            ban_minutes: ban_secs.div_ceil(60).max(1),
            exempt_loopback: true,
        };
        Self::with_clock_and_config(config, Some(ban_secs), max_tracked_ips, now)
    }

    fn with_clock_and_config(
        config: GatewayBruteForceConfig,
        ban_secs_override: Option<u64>,
        max_tracked_ips: usize,
        now: ClockFn,
    ) -> Self {
        Self {
            config: RwLock::new(config),
            ban_secs_override,
            max_tracked_ips: max_tracked_ips.max(1),
            now,
            state: Mutex::new(HashMap::new()),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, HashMap<IpAddr, TrackedIp>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn config_snapshot(&self) -> GatewayBruteForceConfig {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn now_secs(&self) -> u64 {
        (self.now)()
    }

    fn effective_ban_secs(&self, config: &GatewayBruteForceConfig) -> u64 {
        self.ban_secs_override
            .unwrap_or_else(|| config.ban_minutes.saturating_mul(60))
    }

    fn make_entry(ip: IpAddr, ban: &BanRecord, now: u64) -> IpBanEntry {
        IpBanEntry {
            ip: ip.to_string(),
            source: ban.source.clone(),
            scope: ban.scope.clone(),
            reason: ban.reason.clone(),
            failure_count: ban.failure_count,
            banned_at: ban.banned_at,
            expires_at: ban.expires_at,
            remaining_secs: ban
                .expires_at
                .map(|expires| expires.saturating_sub(now)),
            permanent: ban.expires_at.is_none(),
        }
    }

    /// Current gateway brute-force policy.
    pub fn get_config(&self) -> GatewayBruteForceConfig {
        self.config_snapshot()
    }

    /// Replace the gateway brute-force policy (hot update).
    pub fn set_config(&self, config: GatewayBruteForceConfig) {
        let mut guard = self
            .config
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = config;
    }

    /// Return the active ban for `ip`, lazily dropping expired bans.
    pub fn check_banned(&self, ip: IpAddr) -> Option<IpBanEntry> {
        if ip_ban_disabled_by_env() {
            return None;
        }
        let config = self.config_snapshot();
        let ip = unmap_ip(ip);
        if config.exempt_loopback && is_loopback_ip(ip) {
            return None;
        }
        let now = self.now_secs();
        let mut state = self.lock_state();
        let tracked = state.get_mut(&ip)?;
        let entry = match &tracked.ban {
            Some(ban) if ban.is_active(now) => Some(Self::make_entry(ip, ban, now)),
            Some(_) => {
                tracked.ban = None;
                None
            }
            None => None,
        };
        if tracked.is_empty() {
            state.remove(&ip);
        }
        entry
    }

    /// Record one failed authentication from `ip`.
    ///
    /// Returns `Some(entry)` only when this failure triggers a new ban.
    /// Loopback addresses are never counted or banned. Already-banned IPs keep
    /// their existing ban and return `None`.
    pub fn record_auth_failure(&self, ip: IpAddr) -> Option<IpBanEntry> {
        if ip_ban_disabled_by_env() {
            return None;
        }
        let config = self.config_snapshot();
        let ip = unmap_ip(ip);
        if config.exempt_loopback && is_loopback_ip(ip) {
            return None;
        }
        if !config.enabled {
            return None;
        }
        let now = self.now_secs();
        let mut state = self.lock_state();
        let tracked = state.entry(ip).or_default();
        tracked.last_seen = now;
        if let Some(existing) = &tracked.ban {
            if existing.is_active(now) {
                Self::evict_excess(&mut state, self.max_tracked_ips, now);
                return None;
            }
            tracked.ban = None;
        }
        let cutoff = now.saturating_sub(config.window_secs);
        tracked.failures.retain(|timestamp| *timestamp >= cutoff);
        tracked.failures.push(now);
        let failure_count = tracked.failures.len();
        let triggered = failure_count > config.threshold as usize;
        let entry = if triggered {
            let ban_secs = self.effective_ban_secs(&config);
            let ban = BanRecord {
                source: IP_BAN_SOURCE_GATEWAY_API_KEY.to_string(),
                scope: IP_BAN_SCOPE_GATEWAY.to_string(),
                reason: None,
                banned_at: now,
                expires_at: Some(now.saturating_add(ban_secs)),
                failure_count: failure_count.min(u32::MAX as usize) as u32,
            };
            tracked.ban = Some(ban.clone());
            Some(Self::make_entry(ip, &ban, now))
        } else {
            None
        };
        Self::evict_excess(&mut state, self.max_tracked_ips, now);
        entry
    }

    /// Insert a manual ban for `ip`, replacing any previous ban record.
    pub fn add_manual_ban(
        &self,
        ip: IpAddr,
        duration_minutes: Option<u64>,
        reason: Option<String>,
        scope: &str,
    ) -> IpBanEntry {
        let ip = unmap_ip(ip);
        let now = self.now_secs();
        let expires_at = match duration_minutes {
            Some(minutes) if minutes > 0 => {
                Some(now.saturating_add(minutes.saturating_mul(60)))
            }
            _ => None,
        };
        let ban = BanRecord {
            source: IP_BAN_SOURCE_MANUAL.to_string(),
            scope: normalize_ip_ban_scope(scope).to_string(),
            reason: normalize_ban_reason(reason.as_deref()),
            banned_at: now,
            expires_at,
            failure_count: 0,
        };
        let mut state = self.lock_state();
        let tracked = state.entry(ip).or_default();
        tracked.last_seen = now;
        tracked.ban = Some(ban.clone());
        Self::evict_excess(&mut state, self.max_tracked_ips, now);
        Self::make_entry(ip, &ban, now)
    }

    /// Drop the least recently active tracked IPs until the capacity holds.
    ///
    /// Currently banned entries with an unexpired ban are evicted only when no
    /// unbanned entry remains, so a flood of new IPs cannot lift an active ban.
    fn evict_excess(
        state: &mut HashMap<IpAddr, TrackedIp>,
        max_tracked_ips: usize,
        now: u64,
    ) {
        while state.len() > max_tracked_ips {
            let victim = state
                .iter()
                .filter(|(_, tracked)| {
                    tracked
                        .ban
                        .as_ref()
                        .map(|ban| !ban.is_active(now))
                        .unwrap_or(true)
                })
                .min_by(|left, right| {
                    left.1
                        .last_seen
                        .cmp(&right.1.last_seen)
                        .then_with(|| left.0.cmp(right.0))
                })
                .or_else(|| {
                    state.iter().min_by(|left, right| {
                        left.1
                            .last_seen
                            .cmp(&right.1.last_seen)
                            .then_with(|| left.0.cmp(right.0))
                    })
                })
                .map(|(ip, _)| *ip);
            match victim {
                Some(ip) => {
                    state.remove(&ip);
                }
                None => break,
            }
        }
    }

    /// Active bans sorted by most recently banned first, with fresh
    /// `remaining_secs` values.
    pub fn list_active_bans(&self) -> Vec<IpBanEntry> {
        let now = self.now_secs();
        let mut state = self.lock_state();
        state.retain(|_, tracked| {
            if let Some(ban) = &tracked.ban {
                if !ban.is_active(now) {
                    tracked.ban = None;
                }
            }
            !tracked.is_empty()
        });
        let mut entries: Vec<IpBanEntry> = state
            .iter()
            .filter_map(|(ip, tracked)| {
                tracked
                    .ban
                    .as_ref()
                    .map(|ban| Self::make_entry(*ip, ban, now))
            })
            .collect();
        entries.sort_by(|left, right| {
            right
                .banned_at
                .cmp(&left.banned_at)
                .then_with(|| left.ip.cmp(&right.ip))
        });
        entries
    }

    /// Remove an active ban and clear the failure window for `ip`.
    ///
    /// Returns `true` when an active ban was removed.
    pub fn unban_ip(&self, ip: IpAddr) -> bool {
        self.unban_ip_with_source(ip, None)
    }

    /// Remove an active ban for `ip` only when its source matches `source`
    /// (any source when `source` is `None`), clearing the failure window.
    ///
    /// Returns `true` when an active ban was removed. A source mismatch
    /// leaves the tracked ban and failure window untouched, so unbanning a
    /// mirrored panel `manual` ban cannot drop an unrelated
    /// `gateway_api_key` automatic ban for the same IP.
    pub fn unban_ip_with_source(&self, ip: IpAddr, source: Option<&str>) -> bool {
        let ip = unmap_ip(ip);
        let now = self.now_secs();
        let normalized_source = source
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let mut state = self.lock_state();
        let Some(tracked) = state.get_mut(&ip) else {
            return false;
        };
        let had_active_ban = tracked
            .ban
            .as_ref()
            .map(|ban| ban.is_active(now))
            .unwrap_or(false);
        if let Some(expected) = normalized_source.as_deref() {
            let matches_source = tracked
                .ban
                .as_ref()
                .is_some_and(|ban| ban.is_active(now) && ban.source == expected);
            if !matches_source {
                return false;
            }
        }
        state.remove(&ip);
        had_active_ban
    }

    /// Drop every tracked failure window and ban.
    ///
    /// Returns the number of active bans that were removed.
    pub fn clear_all(&self) -> usize {
        let now = self.now_secs();
        let mut state = self.lock_state();
        let active_bans = state
            .values()
            .filter(|tracked| {
                tracked
                    .ban
                    .as_ref()
                    .map(|ban| ban.is_active(now))
                    .unwrap_or(false)
            })
            .count();
        state.clear();
        active_bans
    }

    /// Snapshot of the policy and active bans for SQLite persistence.
    pub fn export_persisted_state(&self) -> PersistedGatewayIpBanState {
        let now = self.now_secs();
        let config = self.config_snapshot();
        let mut state = self.lock_state();
        state.retain(|_, tracked| {
            if let Some(ban) = &tracked.ban {
                if !ban.is_active(now) {
                    tracked.ban = None;
                }
            }
            !tracked.is_empty()
        });
        let mut bans: Vec<PersistedIpBanRecord> = state
            .iter()
            .filter_map(|(ip, tracked)| {
                tracked.ban.as_ref().map(|ban| PersistedIpBanRecord {
                    ip: ip.to_string(),
                    source: ban.source.clone(),
                    scope: ban.scope.clone(),
                    reason: ban.reason.clone(),
                    failure_count: ban.failure_count,
                    banned_at: ban.banned_at,
                    expires_at: ban.expires_at,
                })
            })
            .collect();
        bans.sort_by(|left, right| {
            right
                .banned_at
                .cmp(&left.banned_at)
                .then_with(|| left.ip.cmp(&right.ip))
        });
        PersistedGatewayIpBanState { config, bans }
    }

    /// Replace the policy and active bans from a persisted snapshot, skipping
    /// expired non-permanent entries.
    pub fn import_persisted_state(&self, persisted: PersistedGatewayIpBanState) {
        let config =
            normalize_gateway_brute_force_config(&persisted.config).unwrap_or_default();
        {
            let mut guard = self
                .config
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = config;
        }
        let now = self.now_secs();
        let mut state = self.lock_state();
        state.clear();
        for record in persisted.bans {
            let Ok(parsed) = record.ip.trim().parse::<IpAddr>() else {
                continue;
            };
            let ip = unmap_ip(parsed);
            if let Some(expires_at) = record.expires_at {
                if now >= expires_at {
                    continue;
                }
            }
            let source = if record.source.trim().is_empty() {
                IP_BAN_SOURCE_GATEWAY_API_KEY.to_string()
            } else {
                record.source.trim().to_string()
            };
            let ban = BanRecord {
                source,
                scope: normalize_ip_ban_scope(&record.scope).to_string(),
                reason: normalize_ban_reason(record.reason.as_deref()),
                banned_at: record.banned_at,
                expires_at: record.expires_at,
                failure_count: record.failure_count,
            };
            state.insert(
                ip,
                TrackedIp {
                    failures: Vec::new(),
                    ban: Some(ban),
                    last_seen: record.banned_at,
                },
            );
        }
    }

    /// Load the persisted policy and bans from SQLite, if a row exists.
    pub fn load_from_db(&self, db: &SqliteDbState) -> Result<(), String> {
        let value =
            db.with_conn(|conn| db_get(conn, DbTable::Settings, GATEWAY_IP_BANS_SETTINGS_ID))?;
        let Some(value) = value else {
            return Ok(());
        };
        let persisted: PersistedGatewayIpBanState = serde_json::from_value(value)
            .map_err(|error| format!("Failed to parse persisted gateway IP ban state: {error}"))?;
        self.import_persisted_state(persisted);
        Ok(())
    }

    /// Persist the policy and active bans to SQLite.
    pub fn save_to_db(&self, db: &SqliteDbState) -> Result<(), String> {
        let persisted = self.export_persisted_state();
        let value = serde_json::to_value(&persisted)
            .map_err(|error| format!("Failed to serialize gateway IP ban state: {error}"))?;
        db.with_conn(|conn| {
            db_put(conn, DbTable::Settings, GATEWAY_IP_BANS_SETTINGS_ID, &value)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn ip(value: &str) -> IpAddr {
        value.parse().expect("test ip")
    }

    /// Serializes tests that read the process-wide `AI_TOOLBOX_IP_BAN_DISABLE`
    /// environment variable: `env_disable_bypasses_blocking_but_keeps_listing_and_unban`
    /// mutates it, which would otherwise poison tests running in parallel.
    static ENV_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_env_test() -> MutexGuard<'static, ()> {
        ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Guard wrapper that holds [`ENV_TEST_LOCK`] for the test's lifetime.
    struct SerialTestGuard {
        guard: IpBruteForceGuard,
        _lock: MutexGuard<'static, ()>,
    }

    impl std::ops::Deref for SerialTestGuard {
        type Target = IpBruteForceGuard;

        fn deref(&self) -> &Self::Target {
            &self.guard
        }
    }

    fn test_guard(
        threshold: u32,
        window_secs: u64,
        ban_secs: u64,
    ) -> (SerialTestGuard, Arc<AtomicU64>) {
        let lock = lock_env_test();
        let clock = Arc::new(AtomicU64::new(1_000));
        let clock_clone = Arc::clone(&clock);
        let guard = IpBruteForceGuard::with_config(
            threshold,
            window_secs,
            ban_secs,
            Arc::new(move || clock_clone.load(Ordering::SeqCst)),
        );
        (
            SerialTestGuard {
                guard,
                _lock: lock,
            },
            clock,
        )
    }

    #[test]
    fn ban_triggers_only_after_more_than_threshold_failures() {
        let (guard, clock) = test_guard(100, 900, 3600);
        let client = ip("203.0.113.7");
        for attempt in 1..=100 {
            assert_eq!(
                guard.record_auth_failure(client),
                None,
                "attempt {attempt} must not ban"
            );
            assert_eq!(guard.check_banned(client), None);
        }
        let entry = guard
            .record_auth_failure(client)
            .expect("101st failure triggers a ban");
        assert_eq!(entry.ip, "203.0.113.7");
        assert_eq!(entry.source, IP_BAN_SOURCE_GATEWAY_API_KEY);
        assert_eq!(entry.scope, IP_BAN_SCOPE_GATEWAY);
        assert_eq!(entry.failure_count, 101);
        assert_eq!(entry.banned_at, 1_000);
        assert_eq!(entry.expires_at, Some(4_600));
        assert_eq!(entry.remaining_secs, Some(3_600));
        assert!(!entry.permanent);

        // Further failures while banned do not re-trigger.
        clock.store(1_500, Ordering::SeqCst);
        assert_eq!(guard.record_auth_failure(client), None);
        let current = guard.check_banned(client).expect("still banned");
        assert_eq!(current.remaining_secs, Some(3_100));
        assert_eq!(current.banned_at, 1_000);
    }

    #[test]
    fn loopback_addresses_are_never_counted_or_banned() {
        let (guard, _clock) = test_guard(1, 900, 3600);
        for address in [
            ip("127.0.0.1"),
            ip("127.0.0.2"),
            ip("::1"),
            ip("::ffff:127.0.0.1"),
        ] {
            for _ in 0..10 {
                assert_eq!(guard.record_auth_failure(address), None);
            }
            assert_eq!(guard.check_banned(address), None);
        }
        assert!(guard.list_active_bans().is_empty());
        assert_eq!(guard.clear_all(), 0);
    }

    #[test]
    fn ipv4_mapped_addresses_share_the_canonical_ipv4_bucket() {
        let (guard, _clock) = test_guard(1, 900, 3600);
        let mapped: IpAddr = "::ffff:203.0.113.9".parse().unwrap();
        assert_eq!(guard.record_auth_failure(mapped), None);
        let entry = guard
            .record_auth_failure(ip("203.0.113.9"))
            .expect("mapped and plain IPv4 share failures");
        assert_eq!(entry.ip, "203.0.113.9");
        assert!(guard.check_banned(mapped).is_some());
    }

    #[test]
    fn failures_outside_the_sliding_window_do_not_add_up() {
        let (guard, clock) = test_guard(2, 100, 3600);
        let client = ip("198.51.100.4");
        assert_eq!(guard.record_auth_failure(client), None);
        clock.store(1_050, Ordering::SeqCst);
        assert_eq!(guard.record_auth_failure(client), None);
        // First failure at t=1000 is now older than window start (1101-100=1001).
        clock.store(1_101, Ordering::SeqCst);
        assert_eq!(guard.record_auth_failure(client), None);
        // Failures at 1050, 1101 are within the window, and 1101 is the third.
        let entry = guard
            .record_auth_failure(client)
            .expect("third failure inside window bans");
        assert_eq!(entry.failure_count, 3);
        assert_eq!(entry.banned_at, 1_101);
    }

    #[test]
    fn ban_expires_and_is_lazily_cleaned() {
        let (guard, clock) = test_guard(1, 900, 60);
        let client = ip("198.51.100.8");
        assert_eq!(guard.record_auth_failure(client), None);
        assert!(guard.record_auth_failure(client).is_some());
        clock.store(1_059, Ordering::SeqCst);
        let active = guard.check_banned(client).expect("still active");
        assert_eq!(active.remaining_secs, Some(1));
        clock.store(1_060, Ordering::SeqCst);
        assert_eq!(guard.check_banned(client), None);
        assert!(guard.list_active_bans().is_empty());
    }

    #[test]
    fn list_active_bans_sorts_by_banned_at_desc_and_refreshes_remaining() {
        let (guard, clock) = test_guard(0, 900, 600);
        let first = ip("203.0.113.1");
        let second = ip("203.0.113.2");
        guard.record_auth_failure(first).expect("instant ban");
        clock.store(1_030, Ordering::SeqCst);
        guard.record_auth_failure(second).expect("instant ban");
        clock.store(1_100, Ordering::SeqCst);

        let bans = guard.list_active_bans();
        assert_eq!(bans.len(), 2);
        assert_eq!(bans[0].ip, "203.0.113.2");
        assert_eq!(bans[0].remaining_secs, Some(530));
        assert_eq!(bans[1].ip, "203.0.113.1");
        assert_eq!(bans[1].remaining_secs, Some(500));
    }

    #[test]
    fn unban_clears_both_the_ban_and_the_failure_window() {
        let (guard, _clock) = test_guard(2, 900, 3600);
        let client = ip("203.0.113.10");
        guard.record_auth_failure(client);
        guard.record_auth_failure(client);
        assert!(guard.record_auth_failure(client).is_some());
        assert!(guard.unban_ip(client));
        assert!(!guard.unban_ip(client));
        assert_eq!(guard.check_banned(client), None);

        // The cleared failure window means new failures start from zero.
        assert_eq!(guard.record_auth_failure(client), None);
        assert_eq!(guard.record_auth_failure(client), None);
        assert!(guard.list_active_bans().is_empty());
        assert!(guard.record_auth_failure(client).is_some());
    }

    #[test]
    fn unban_returns_false_for_unknown_ip_or_expired_ban() {
        let (guard, clock) = test_guard(0, 900, 10);
        assert!(!guard.unban_ip(ip("203.0.113.20")));
        let client = ip("203.0.113.21");
        assert!(guard.record_auth_failure(client).is_some());
        clock.store(1_010, Ordering::SeqCst);
        assert!(!guard.unban_ip(client));
        assert_eq!(guard.check_banned(client), None);
    }

    #[test]
    fn unban_with_source_only_removes_the_matching_ban() {
        let (guard, _clock) = test_guard(0, 900, 3600);
        let client = ip("203.0.113.11");
        let auto = guard.record_auth_failure(client).expect("instant auto ban");
        assert_eq!(auto.source, IP_BAN_SOURCE_GATEWAY_API_KEY);

        // Unbanning the `manual` source leaves the automatic ban intact.
        assert!(!guard.unban_ip_with_source(client, Some(IP_BAN_SOURCE_MANUAL)));
        let still_banned = guard.check_banned(client).expect("auto ban remains");
        assert_eq!(still_banned.source, IP_BAN_SOURCE_GATEWAY_API_KEY);

        // A matching source removes the ban.
        assert!(guard.unban_ip_with_source(client, Some(IP_BAN_SOURCE_GATEWAY_API_KEY)));
        assert!(guard.check_banned(client).is_none());
        assert!(guard.list_active_bans().is_empty());

        // A manual ban is only removed by the `manual` source.
        let manual_client = ip("203.0.113.12");
        guard.add_manual_ban(manual_client, Some(10), Some("manual".to_string()), "all");
        assert!(!guard.unban_ip_with_source(manual_client, Some(IP_BAN_SOURCE_GATEWAY_API_KEY)));
        assert_eq!(
            guard
                .check_banned(manual_client)
                .expect("manual ban remains")
                .source,
            IP_BAN_SOURCE_MANUAL
        );
        assert!(guard.unban_ip_with_source(manual_client, Some(IP_BAN_SOURCE_MANUAL)));
        assert!(guard.check_banned(manual_client).is_none());

        // No source filter keeps the legacy remove-any behavior.
        guard.add_manual_ban(manual_client, Some(10), None, "gateway");
        assert!(guard.unban_ip_with_source(manual_client, None));
        assert!(guard.check_banned(manual_client).is_none());
    }

    #[test]
    fn clear_all_returns_the_number_of_active_bans() {
        let (guard, clock) = test_guard(0, 900, 20);
        let first = ip("203.0.113.30");
        let second = ip("203.0.113.31");
        guard.record_auth_failure(first).expect("ban");
        clock.store(1_010, Ordering::SeqCst);
        guard.record_auth_failure(second).expect("ban");
        clock.store(1_015, Ordering::SeqCst);
        // first expires at 1020, second at 1030; at 1015 both are active.
        assert_eq!(guard.clear_all(), 2);
        assert!(guard.list_active_bans().is_empty());
        assert_eq!(guard.check_banned(first), None);
        assert_eq!(guard.clear_all(), 0);

        // Expired bans are not counted.
        let third = ip("203.0.113.32");
        let fourth = ip("203.0.113.33");
        guard.record_auth_failure(third);
        clock.store(1_030, Ordering::SeqCst);
        guard.record_auth_failure(fourth);
        clock.store(1_040, Ordering::SeqCst);
        assert_eq!(guard.clear_all(), 1);
    }

    #[test]
    fn tracked_ips_are_capped_by_evicting_the_least_recently_active() {
        let _lock = lock_env_test();
        let clock = Arc::new(AtomicU64::new(100));
        let clock_clone = Arc::clone(&clock);
        let guard = IpBruteForceGuard::with_config_and_capacity(
            5,
            900,
            3600,
            2,
            Arc::new(move || clock_clone.load(Ordering::SeqCst)),
        );
        let oldest = ip("203.0.113.40");
        let middle = ip("203.0.113.41");
        let newest = ip("203.0.113.42");
        guard.record_auth_failure(oldest);
        clock.store(110, Ordering::SeqCst);
        guard.record_auth_failure(middle);
        clock.store(120, Ordering::SeqCst);
        guard.record_auth_failure(newest);

        // The oldest IP was evicted, so its earlier failure no longer counts.
        let mut failure_count = 0;
        for step in 0..5 {
            clock.store(120 + step, Ordering::SeqCst);
            if guard.record_auth_failure(oldest).is_none() {
                failure_count += 1;
            }
        }
        assert_eq!(failure_count, 5, "oldest IP starts a fresh window");
    }

    #[test]
    fn ipv6_addresses_are_supported() {
        let (guard, _clock) = test_guard(1, 900, 3600);
        let client: IpAddr = "2001:db8::1".parse::<Ipv6Addr>().unwrap().into();
        assert_eq!(guard.record_auth_failure(client), None);
        let entry = guard.record_auth_failure(client).expect("banned");
        assert_eq!(entry.ip, "2001:db8::1");
        // Sanity-check that IPv4 still works alongside IPv6 (threshold 1 needs a second failure).
        let v4: IpAddr = Ipv4Addr::new(203, 0, 113, 50).into();
        assert_eq!(guard.record_auth_failure(v4), None);
        assert!(guard.record_auth_failure(v4).is_some());
    }

    fn test_guard_with_clock() -> (SerialTestGuard, Arc<AtomicU64>) {
        let lock = lock_env_test();
        let clock = Arc::new(AtomicU64::new(1_000));
        let clock_clone = Arc::clone(&clock);
        let guard = IpBruteForceGuard::with_clock_and_config(
            GatewayBruteForceConfig::default(),
            None,
            MAX_TRACKED_IPS,
            Arc::new(move || clock_clone.load(Ordering::SeqCst)),
        );
        (
            SerialTestGuard {
                guard,
                _lock: lock,
            },
            clock,
        )
    }

    #[test]
    fn config_hot_update_changes_threshold_window_and_ban_duration() {
        let (guard, clock) = test_guard_with_clock();
        let client = ip("203.0.113.60");
        guard.set_config(GatewayBruteForceConfig {
            enabled: true,
            threshold: 2,
            window_secs: 60,
            ban_minutes: 2,
            exempt_loopback: true,
        });
        assert_eq!(guard.get_config().threshold, 2);
        assert_eq!(guard.record_auth_failure(client), None);
        assert_eq!(guard.record_auth_failure(client), None);
        let entry = guard.record_auth_failure(client).expect("third failure bans");
        assert_eq!(entry.failure_count, 3);
        assert_eq!(entry.expires_at, Some(1_000 + 120));
        assert_eq!(entry.remaining_secs, Some(120));
        assert!(!entry.permanent);

        // Disabled policy never counts failures.
        guard.clear_all();
        clock.store(2_000, Ordering::SeqCst);
        guard.set_config(GatewayBruteForceConfig {
            enabled: false,
            threshold: 1,
            window_secs: 60,
            ban_minutes: 2,
            exempt_loopback: true,
        });
        for _ in 0..5 {
            assert_eq!(guard.record_auth_failure(client), None);
        }
        assert!(guard.check_banned(client).is_none());

        // Exempt loopback can be turned off to ban loopback addresses too.
        guard.set_config(GatewayBruteForceConfig {
            enabled: true,
            threshold: 1,
            window_secs: 60,
            ban_minutes: 1,
            exempt_loopback: false,
        });
        let loopback = ip("127.0.0.1");
        assert_eq!(guard.record_auth_failure(loopback), None);
        assert!(guard.record_auth_failure(loopback).is_some());
        assert!(guard.check_banned(loopback).is_some());
    }

    #[test]
    fn normalize_gateway_config_rejects_out_of_range_values() {
        let valid = GatewayBruteForceConfig::default();
        assert_eq!(normalize_gateway_brute_force_config(&valid), Ok(valid.clone()));
        for (config, needle) in [
            (
                GatewayBruteForceConfig {
                    threshold: 0,
                    ..valid.clone()
                },
                "threshold",
            ),
            (
                GatewayBruteForceConfig {
                    threshold: 10_001,
                    ..valid.clone()
                },
                "threshold",
            ),
            (
                GatewayBruteForceConfig {
                    window_secs: 9,
                    ..valid.clone()
                },
                "windowSecs",
            ),
            (
                GatewayBruteForceConfig {
                    window_secs: 86_401,
                    ..valid.clone()
                },
                "windowSecs",
            ),
            (
                GatewayBruteForceConfig {
                    ban_minutes: 0,
                    ..valid.clone()
                },
                "banMinutes",
            ),
            (
                GatewayBruteForceConfig {
                    ban_minutes: 43_201,
                    ..valid.clone()
                },
                "banMinutes",
            ),
        ] {
            let error = normalize_gateway_brute_force_config(&config)
                .expect_err("out of range config must fail");
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn manual_bans_support_timed_and_permanent_entries_and_normalize_reason() {
        let (guard, clock) = test_guard_with_clock();
        let timed = ip("198.51.100.20");
        let entry = guard.add_manual_ban(timed, Some(15), Some("  scanner  ".to_string()), "all");
        assert_eq!(entry.ip, "198.51.100.20");
        assert_eq!(entry.source, IP_BAN_SOURCE_MANUAL);
        assert_eq!(entry.scope, IP_BAN_SCOPE_ALL);
        assert_eq!(entry.reason.as_deref(), Some("scanner"));
        assert_eq!(entry.failure_count, 0);
        assert_eq!(entry.banned_at, 1_000);
        assert_eq!(entry.expires_at, Some(1_000 + 15 * 60));
        assert_eq!(entry.remaining_secs, Some(15 * 60));
        assert!(!entry.permanent);
        assert!(guard.check_banned(timed).is_some());

        clock.store(1_900, Ordering::SeqCst);
        assert_eq!(guard.check_banned(timed), None);
        assert!(guard.unban_ip(timed) == false);

        let permanent = ip("198.51.100.21");
        let long_reason = "r".repeat(250);
        let entry = guard.add_manual_ban(
            permanent,
            None,
            Some(long_reason),
            "gateway",
        );
        assert!(entry.permanent);
        assert_eq!(entry.expires_at, None);
        assert_eq!(entry.remaining_secs, None);
        assert_eq!(entry.scope, IP_BAN_SCOPE_GATEWAY);
        assert_eq!(
            entry.reason.as_deref().map(|value| value.chars().count()),
            Some(MAX_BAN_REASON_CHARS)
        );
        clock.store(9_999_999, Ordering::SeqCst);
        assert!(guard.check_banned(permanent).is_some());

        let zero = ip("198.51.100.22");
        let entry = guard.add_manual_ban(zero, Some(0), Some("   ".to_string()), "panel");
        assert!(entry.permanent);
        assert_eq!(entry.reason, None);
        assert_eq!(entry.scope, IP_BAN_SCOPE_PANEL);
    }

    #[test]
    fn persisted_state_round_trips_and_skips_expired_bans() {
        let (guard, clock) = test_guard_with_clock();
        guard.set_config(GatewayBruteForceConfig {
            enabled: true,
            threshold: 3,
            window_secs: 120,
            ban_minutes: 5,
            exempt_loopback: false,
        });
        guard.add_manual_ban(ip("198.51.100.30"), Some(10), Some("manual".to_string()), "gateway");
        guard.add_manual_ban(ip("198.51.100.31"), None, None, "all");
        clock.store(1_100, Ordering::SeqCst);
        let expired = ip("198.51.100.32");
        guard.add_manual_ban(expired, Some(1), None, "gateway"); // expires at 1160
        let state = guard.export_persisted_state();
        assert_eq!(state.config.threshold, 3);
        assert_eq!(state.bans.len(), 3);

        let clock2 = Arc::new(AtomicU64::new(1_300));
        let clock2_clone = Arc::clone(&clock2);
        let restored = IpBruteForceGuard::with_clock_and_config(
            GatewayBruteForceConfig::default(),
            None,
            MAX_TRACKED_IPS,
            Arc::new(move || clock2_clone.load(Ordering::SeqCst)),
        );
        restored.import_persisted_state(state);
        assert_eq!(restored.get_config().threshold, 3);
        let bans = restored.list_active_bans();
        assert_eq!(bans.len(), 2, "expired timed ban is skipped on import");
        let timed = restored
            .check_banned(ip("198.51.100.30"))
            .expect("active timed ban restored");
        assert!(!timed.permanent);
        assert_eq!(timed.remaining_secs, Some(300));
        let permanent = restored
            .check_banned(ip("198.51.100.31"))
            .expect("permanent ban restored");
        assert!(permanent.permanent);
        assert_eq!(permanent.scope, IP_BAN_SCOPE_ALL);
        assert!(restored.check_banned(expired).is_none());
    }

    #[test]
    fn save_and_load_from_db_persists_policy_and_active_bans() {
        let db = SqliteDbState::in_memory_for_test().expect("in memory db");
        let (guard, clock) = test_guard_with_clock();
        guard.set_config(GatewayBruteForceConfig {
            enabled: true,
            threshold: 7,
            window_secs: 300,
            ban_minutes: 30,
            exempt_loopback: false,
        });
        guard.add_manual_ban(ip("203.0.113.70"), Some(60), Some("bad actor".to_string()), "gateway");
        guard.add_manual_ban(ip("203.0.113.71"), None, None, "all");
        guard.save_to_db(&db).expect("save to db");

        let (reloaded, clock2) = {
            let clock2 = Arc::new(AtomicU64::new(clock.load(Ordering::SeqCst)));
            let clock2_clone = Arc::clone(&clock2);
            (
                IpBruteForceGuard::with_clock_and_config(
                    GatewayBruteForceConfig::default(),
                    None,
                    MAX_TRACKED_IPS,
                    Arc::new(move || clock2_clone.load(Ordering::SeqCst)),
                ),
                clock2,
            )
        };
        reloaded.load_from_db(&db).expect("load from db");
        let config = reloaded.get_config();
        assert_eq!(config.threshold, 7);
        assert_eq!(config.window_secs, 300);
        assert_eq!(config.ban_minutes, 30);
        assert!(!config.exempt_loopback);
        let timed = reloaded
            .check_banned(ip("203.0.113.70"))
            .expect("timed ban restored");
        assert_eq!(timed.reason.as_deref(), Some("bad actor"));
        assert_eq!(timed.expires_at, Some(1_000 + 60 * 60));
        assert!(reloaded
            .check_banned(ip("203.0.113.71"))
            .is_some_and(|entry| entry.permanent));

        // After the timed ban expires, a fresh load skips it.
        clock2.store(1_000 + 60 * 60 + 1, Ordering::SeqCst);
        reloaded.load_from_db(&db).expect("reload from db");
        assert!(reloaded.check_banned(ip("203.0.113.70")).is_none());
        assert!(reloaded.check_banned(ip("203.0.113.71")).is_some());
    }

    struct EnvDisableGuard {
        previous: Option<String>,
    }

    impl Drop for EnvDisableGuard {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var(ENV_IP_BAN_DISABLE, value),
                None => std::env::remove_var(ENV_IP_BAN_DISABLE),
            }
        }
    }

    #[test]
    fn env_disable_bypasses_blocking_but_keeps_listing_and_unban() {
        let previous = std::env::var(ENV_IP_BAN_DISABLE).ok();
        // Acquire the shared lock before touching process env; `_env_guard`
        // is declared after `guard` so it restores the env var before the
        // lock is released.
        let (guard, clock) = test_guard(0, 900, 60);
        std::env::set_var(ENV_IP_BAN_DISABLE, "yes");
        let _env_guard = EnvDisableGuard { previous };
        assert!(ip_ban_disabled_by_env());
        let client = ip("203.0.113.80");
        // No new automatic bans while disabled.
        assert_eq!(guard.record_auth_failure(client), None);
        // Existing bans are still listed and unban-able but not enforced.
        guard.add_manual_ban(client, Some(10), None, "gateway");
        assert_eq!(guard.list_active_bans().len(), 1);
        assert!(guard.check_banned(client).is_none());
        assert_eq!(guard.record_auth_failure(client), None);
        assert!(guard.unban_ip(client));
        assert!(guard.list_active_bans().is_empty());
        assert_eq!(guard.clear_all(), 0);

        // After clearing env, a manual ban is enforced again.
        drop(_env_guard);
        let banned = ip("203.0.113.81");
        guard.add_manual_ban(banned, Some(10), None, "gateway");
        assert!(guard.check_banned(banned).is_some());
        let _ = clock;
    }
}
