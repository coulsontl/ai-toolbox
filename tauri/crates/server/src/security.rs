//! Server-mode panel security: unified global IP allowlist and dedicated
//! panel entry path.
//!
//! - Configuration is persisted in SQLite `settings` row `panel_security`
//!   (same table as `panel_admin`, no schema migration).
//! - The IP allowlist shares its single source of truth with the gateway:
//!   when it covers the gateway scope it is mirrored into
//!   `PluginSettings.api_key_allowed_ips` and the plugin API key runtime is
//!   refreshed.
//! - The dedicated entry path issues an HMAC cookie on `/<entry_path>`; when
//!   active, every panel surface route without a valid cookie answers 404 so
//!   the panel is indistinguishable from a missing route.
//! - Denial audit events are throttled per `(event_type, client_ip)` to one
//!   row per 60 seconds so scanners cannot flood `security_audit_logs`.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ai_toolbox_lib::db::helpers::{db_get, db_put};
use ai_toolbox_lib::db::schema::DbTable;
use ai_toolbox_lib::db::security_audit::{
    record_security_audit_event, sanitize_user_agent, SecurityAuditEvent,
};
use ai_toolbox_lib::db::SqliteDbState;
use ai_toolbox_lib::plugins::api_keys::{
    ip_ban_disabled_by_env, normalize_ban_reason, normalize_ip_ban_scope, IpBanEntry,
    PersistedIpBanRecord, IP_BAN_SCOPE_ALL, IP_BAN_SCOPE_GATEWAY, IP_BAN_SCOPE_PANEL,
    IP_BAN_SOURCE_MANUAL, IP_BAN_SOURCE_PANEL_LOGIN,
};
use ai_toolbox_lib::plugins::api_keys::ip_filter::{
    is_loopback_ip, normalize_and_validate_allowed_ips, IpAllowlist,
};
use ai_toolbox_lib::plugins::store as plugin_store;
use ai_toolbox_lib::plugins::PluginManagerState;
use http::header::{COOKIE, USER_AGENT};
use http::HeaderMap;
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::trusted_proxies::normalize_ip;

pub const PANEL_SECURITY_SETTINGS_ID: &str = "panel_security";
pub const PANEL_ENTRY_COOKIE_NAME: &str = "ai-toolbox-panel-entry";
pub const PANEL_ENTRY_MIN_LENGTH: usize = 6;
pub const PANEL_ENTRY_MAX_LENGTH: usize = 64;
pub const MAX_RULE_REMARK_CHARS: usize = 128;
pub const DENIED_AUDIT_EVENT_IP_WHITELIST: &str = "security.ip_whitelist_denied";
pub const DENIED_AUDIT_EVENT_PANEL_ENTRY: &str = "security.panel_entry_denied";

pub const DEFAULT_PANEL_LOGIN_FAILURE_THRESHOLD: u32 = 5;
pub const MIN_PANEL_LOGIN_FAILURE_THRESHOLD: u32 = 1;
pub const MAX_PANEL_LOGIN_FAILURE_THRESHOLD: u32 = 100;
pub const DEFAULT_PANEL_LOGIN_BASE_BAN_MINUTES: u32 = 5;
pub const MIN_PANEL_LOGIN_BASE_BAN_MINUTES: u32 = 1;
pub const MAX_PANEL_LOGIN_BASE_BAN_MINUTES: u32 = 1440;
/// Progressive escalation cap: 24 hours.
pub const MAX_PANEL_BAN_MINUTES: u64 = 1440;
/// Window in seconds for progressive escalation (24 hours).
pub const PANEL_ESCALATION_WINDOW_SECS: u64 = 24 * 60 * 60;
pub const MAX_LOCKOUT_ENTRIES: usize = 1024;

fn default_true_flag() -> bool {
    true
}

fn default_panel_failure_threshold() -> u32 {
    DEFAULT_PANEL_LOGIN_FAILURE_THRESHOLD
}

fn default_panel_base_ban_minutes() -> u32 {
    DEFAULT_PANEL_LOGIN_BASE_BAN_MINUTES
}

fn default_panel_ban_scope() -> String {
    IP_BAN_SCOPE_PANEL.to_string()
}

/// Persisted panel login / password-change brute-force policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelLoginBruteForceConfig {
    #[serde(default = "default_true_flag")]
    pub enabled: bool,
    #[serde(default = "default_true_flag")]
    pub progressive_enabled: bool,
    #[serde(default = "default_exempt_loopback")]
    pub exempt_loopback: bool,
    #[serde(default = "default_panel_failure_threshold")]
    pub failure_threshold: u32,
    #[serde(default = "default_panel_base_ban_minutes")]
    pub base_ban_minutes: u32,
    #[serde(default = "default_panel_ban_scope")]
    pub ban_scope: String,
}

impl Default for PanelLoginBruteForceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            progressive_enabled: true,
            exempt_loopback: true,
            failure_threshold: DEFAULT_PANEL_LOGIN_FAILURE_THRESHOLD,
            base_ban_minutes: DEFAULT_PANEL_LOGIN_BASE_BAN_MINUTES,
            ban_scope: default_panel_ban_scope(),
        }
    }
}

/// Validate a panel login brute-force policy and return the normalized value.
pub fn normalize_panel_login_brute_force_config(
    config: &PanelLoginBruteForceConfig,
) -> Result<PanelLoginBruteForceConfig, String> {
    if !(MIN_PANEL_LOGIN_FAILURE_THRESHOLD..=MAX_PANEL_LOGIN_FAILURE_THRESHOLD)
        .contains(&config.failure_threshold)
    {
        return Err(format!(
            "failureThreshold must be between {MIN_PANEL_LOGIN_FAILURE_THRESHOLD} and {MAX_PANEL_LOGIN_FAILURE_THRESHOLD} (got {})",
            config.failure_threshold
        ));
    }
    if !(MIN_PANEL_LOGIN_BASE_BAN_MINUTES..=MAX_PANEL_LOGIN_BASE_BAN_MINUTES)
        .contains(&config.base_ban_minutes)
    {
        return Err(format!(
            "baseBanMinutes must be between {MIN_PANEL_LOGIN_BASE_BAN_MINUTES} and {MAX_PANEL_LOGIN_BASE_BAN_MINUTES} (got {})",
            config.base_ban_minutes
        ));
    }
    let ban_scope = match config.ban_scope.trim().to_ascii_lowercase().as_str() {
        IP_BAN_SCOPE_PANEL => IP_BAN_SCOPE_PANEL.to_string(),
        IP_BAN_SCOPE_ALL => IP_BAN_SCOPE_ALL.to_string(),
        other => {
            return Err(format!(
                "banScope must be 'panel' or 'all' (got '{other}')"
            ));
        }
    };
    Ok(PanelLoginBruteForceConfig {
        enabled: config.enabled,
        progressive_enabled: config.progressive_enabled,
        exempt_loopback: config.exempt_loopback,
        failure_threshold: config.failure_threshold,
        base_ban_minutes: config.base_ban_minutes,
        ban_scope,
    })
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Paths owned by the server; the entry path must never shadow one of them.
pub const PANEL_ENTRY_RESERVED_PATHS: &[&str] = &[
    "api",
    "_rpc",
    "_plugin",
    "health",
    "web",
    "v1",
    "v1beta",
    "plugin",
    "mcp",
    "agent",
    "anthropic",
    "openai",
    "grok",
    "kimi",
    "gemini",
    "antigravity",
    "workbuddy",
    "codebuddy",
    "claude-desktop",
];

const DENIED_AUDIT_THROTTLE_SECS: u64 = 60;
const MAX_DENIED_AUDIT_ENTRIES: usize = 1024;
const ENTRY_SECRET_BYTES: usize = 32;

fn default_exempt_loopback() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PanelIpWhitelistScope {
    #[default]
    All,
    Panel,
    Gateway,
}

impl PanelIpWhitelistScope {
    /// Whether this configured scope covers the given surface.
    fn covers(self, required: PanelIpWhitelistScope) -> bool {
        match self {
            Self::All => true,
            other => other == required,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Panel => "panel",
            Self::Gateway => "gateway",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPanelSecurity {
    #[serde(default)]
    ip_whitelist: StoredIpWhitelist,
    #[serde(default)]
    panel_entry: StoredPanelEntry,
    #[serde(default, rename = "antiBruteForce", alias = "anti_brute_force")]
    anti_brute_force: PanelLoginBruteForceConfig,
    #[serde(default, rename = "ipBans", alias = "ip_bans")]
    ip_bans: Vec<PersistedIpBanRecord>,
}

impl Default for StoredPanelSecurity {
    fn default() -> Self {
        Self {
            ip_whitelist: StoredIpWhitelist::default(),
            panel_entry: StoredPanelEntry::default(),
            anti_brute_force: PanelLoginBruteForceConfig::default(),
            ip_bans: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredIpWhitelist {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_exempt_loopback")]
    exempt_loopback: bool,
    #[serde(default)]
    scope: PanelIpWhitelistScope,
    #[serde(default)]
    rules: Vec<StoredIpRule>,
}

impl Default for StoredIpWhitelist {
    fn default() -> Self {
        Self {
            enabled: false,
            exempt_loopback: true,
            scope: PanelIpWhitelistScope::All,
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredIpRule {
    cidr: String,
    #[serde(default)]
    remark: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StoredPanelEntry {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    entry_path: String,
    #[serde(default)]
    secret: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSecurityConfigResponse {
    pub current_ip: String,
    pub trusted_proxies_configured: bool,
    pub ip_whitelist: PanelIpWhitelistConfig,
    pub panel_entry: PanelEntryConfig,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelIpWhitelistConfig {
    pub enabled: bool,
    pub exempt_loopback: bool,
    pub scope: PanelIpWhitelistScope,
    pub rules: Vec<PanelIpWhitelistRule>,
    pub disabled_by_env: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelIpWhitelistRule {
    pub cidr: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remark: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelEntryConfig {
    pub enabled: bool,
    pub entry_path: String,
    pub disabled_by_env: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelIpWhitelistUpdatePayload {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_exempt_loopback")]
    pub exempt_loopback: bool,
    #[serde(default)]
    pub scope: PanelIpWhitelistScope,
    #[serde(default)]
    pub rules: Vec<PanelIpWhitelistRuleInput>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PanelIpWhitelistRuleInput {
    #[serde(default)]
    pub cidr: String,
    #[serde(default)]
    pub remark: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelEntryUpdatePayload {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub entry_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelSecurityUpdateError {
    InvalidInput(String),
    WouldLockOutCurrentIp,
    Internal(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelEntryPathError {
    Empty,
    Reserved,
    InvalidFormat,
}

impl PanelEntryPathError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty => "Panel entry path is required when the dedicated entry is enabled.",
            Self::Reserved => {
                "Panel entry path must not shadow a reserved server path (for example api, web, mcp or v1)."
            }
            Self::InvalidFormat => {
                "Panel entry path must be 6-64 characters of letters, digits, '_' or '-'."
            }
        }
    }
}

#[derive(Debug, Clone)]
struct CompiledIpWhitelist {
    enabled: bool,
    exempt_loopback: bool,
    scope: PanelIpWhitelistScope,
    rules: Vec<PanelIpWhitelistRule>,
    allowlist: IpAllowlist,
}

impl Default for CompiledIpWhitelist {
    fn default() -> Self {
        Self {
            enabled: false,
            exempt_loopback: true,
            scope: PanelIpWhitelistScope::All,
            rules: Vec::new(),
            allowlist: IpAllowlist::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CompiledPanelEntry {
    enabled: bool,
    entry_path: String,
    secret: String,
}

#[derive(Debug, Clone, Default)]
struct CompiledPanelSecurity {
    ip_whitelist: CompiledIpWhitelist,
    panel_entry: CompiledPanelEntry,
    anti_brute_force: PanelLoginBruteForceConfig,
}

#[derive(Clone, Debug)]
struct PanelBanRecord {
    source: String,
    scope: String,
    reason: Option<String>,
    failure_count: u32,
    banned_at: u64,
    expires_at: Option<u64>,
}

impl PanelBanRecord {
    fn is_active(&self, now: u64) -> bool {
        self.expires_at.map_or(true, |expires| now < expires)
    }

    fn covers_panel(&self) -> bool {
        self.scope == IP_BAN_SCOPE_ALL || self.scope == IP_BAN_SCOPE_PANEL
    }

    fn covers_gateway(&self) -> bool {
        match self.source.as_str() {
            s if s == IP_BAN_SOURCE_MANUAL => {
                self.scope == IP_BAN_SCOPE_ALL || self.scope == IP_BAN_SCOPE_GATEWAY
            }
            s if s == IP_BAN_SOURCE_PANEL_LOGIN => self.scope == IP_BAN_SCOPE_ALL,
            _ => false,
        }
    }

    fn to_entry(&self, ip: IpAddr, now: u64) -> IpBanEntry {
        IpBanEntry {
            ip: ip.to_string(),
            source: self.source.clone(),
            scope: self.scope.clone(),
            reason: self.reason.clone(),
            failure_count: self.failure_count,
            banned_at: self.banned_at,
            expires_at: self.expires_at,
            remaining_secs: self
                .expires_at
                .map(|expires| expires.saturating_sub(now)),
            permanent: self.expires_at.is_none(),
        }
    }
}

#[derive(Debug, Default)]
struct PanelBanTracker {
    failures: Vec<u64>,
    ban: Option<PanelBanRecord>,
    /// Exponent for the next progressive automatic ban (0 = base duration).
    escalation_level: u32,
    /// Timestamp of the last automatic ban, for the 24h escalation window.
    last_auto_ban_at: u64,
    last_seen: u64,
}

impl PanelBanTracker {
    fn is_empty(&self) -> bool {
        self.ban.is_none()
            && self.failures.is_empty()
            && self.escalation_level == 0
            && self.last_auto_ban_at == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PanelManualBanError {
    InvalidIp(String),
    WouldLockOutCurrentIp,
    LoopbackExempt,
    Internal(String),
}

/// Snapshot of the active dedicated panel entry.
#[derive(Debug, Clone)]
pub struct ActivePanelEntry {
    pub entry_path: String,
    pub secret: String,
}

impl ActivePanelEntry {
    pub fn token(&self) -> String {
        panel_entry_token(&self.secret, &self.entry_path)
    }

    /// Exact, case-sensitive match of `/<entry_path>` or `/<entry_path>/`.
    pub fn matches_path(&self, path: &str) -> bool {
        let base = format!("/{}", self.entry_path);
        path == base || path == format!("{base}/")
    }

    pub fn cookie_matches(&self, headers: &HeaderMap) -> bool {
        let expected = self.token();
        cookie_values(headers, PANEL_ENTRY_COOKIE_NAME)
            .iter()
            .any(|value| constant_time_eq(value.as_bytes(), expected.as_bytes()))
    }
}

pub struct PanelSecurityState {
    db: SqliteDbState,
    ip_whitelist_disabled_by_env: bool,
    panel_entry_disabled_by_env: bool,
    ip_ban_disabled_by_env: bool,
    snapshot: RwLock<Arc<CompiledPanelSecurity>>,
    panel_bans: Mutex<HashMap<IpAddr, PanelBanTracker>>,
    persist_lock: Mutex<()>,
    has_persisted_record: AtomicBool,
    denied_audit_throttler: Mutex<HashMap<(String, IpAddr), Instant>>,
}

impl PanelSecurityState {
    pub fn new(
        db: SqliteDbState,
        ip_whitelist_disabled_by_env: bool,
        panel_entry_disabled_by_env: bool,
        ip_ban_disabled_by_env: bool,
    ) -> Self {
        let (compiled, has_record, panel_bans) = load_initial_state(&db);
        Self {
            db,
            ip_whitelist_disabled_by_env,
            panel_entry_disabled_by_env,
            ip_ban_disabled_by_env,
            snapshot: RwLock::new(Arc::new(compiled)),
            panel_bans: Mutex::new(panel_bans),
            persist_lock: Mutex::new(()),
            has_persisted_record: AtomicBool::new(has_record),
            denied_audit_throttler: Mutex::new(HashMap::new()),
        }
    }

    fn snapshot(&self) -> Arc<CompiledPanelSecurity> {
        self.snapshot
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn config_response(
        &self,
        client_ip: IpAddr,
        trusted_proxies_configured: bool,
    ) -> PanelSecurityConfigResponse {
        let snapshot = self.snapshot();
        let whitelist = &snapshot.ip_whitelist;
        let entry = &snapshot.panel_entry;
        PanelSecurityConfigResponse {
            current_ip: normalize_ip(client_ip).to_string(),
            trusted_proxies_configured,
            ip_whitelist: PanelIpWhitelistConfig {
                enabled: whitelist.enabled,
                exempt_loopback: whitelist.exempt_loopback,
                scope: whitelist.scope,
                rules: whitelist.rules.clone(),
                disabled_by_env: self.ip_whitelist_disabled_by_env,
            },
            panel_entry: PanelEntryConfig {
                enabled: entry.enabled,
                entry_path: entry.entry_path.clone(),
                disabled_by_env: self.panel_entry_disabled_by_env,
            },
        }
    }

    pub fn update_ip_whitelist(
        &self,
        payload: PanelIpWhitelistUpdatePayload,
        client_ip: IpAddr,
    ) -> Result<(), PanelSecurityUpdateError> {
        let inputs: Vec<(String, Option<String>)> = payload
            .rules
            .iter()
            .map(|rule| (rule.cidr.clone(), rule.remark.clone()))
            .collect();
        let rules = normalize_rules(&inputs).map_err(PanelSecurityUpdateError::InvalidInput)?;
        if payload.enabled && rules.is_empty() {
            return Err(PanelSecurityUpdateError::InvalidInput(
                "At least one valid IP or CIDR rule is required when the IP whitelist is enabled."
                    .to_string(),
            ));
        }
        let cidrs: Vec<String> = rules.iter().map(|rule| rule.cidr.clone()).collect();
        let allowlist =
            IpAllowlist::from_rules(&cidrs).map_err(PanelSecurityUpdateError::InvalidInput)?;
        if payload.enabled && payload.scope.covers(PanelIpWhitelistScope::Panel) {
            let loopback_exempt = payload.exempt_loopback && is_loopback_ip(client_ip);
            let allowed =
                loopback_exempt || (!allowlist.is_empty() && allowlist.allows(client_ip));
            if !allowed {
                return Err(PanelSecurityUpdateError::WouldLockOutCurrentIp);
            }
        }

        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut compiled = (*self.snapshot()).clone();
        compiled.ip_whitelist = CompiledIpWhitelist {
            enabled: payload.enabled,
            exempt_loopback: payload.exempt_loopback,
            scope: payload.scope,
            rules,
            allowlist,
        };
        self.write_compiled_snapshot(compiled)
    }

    pub fn update_panel_entry(
        &self,
        payload: PanelEntryUpdatePayload,
    ) -> Result<(), PanelSecurityUpdateError> {
        let normalized_raw = normalize_panel_entry_path(&payload.entry_path);
        let entry_path = if payload.enabled || !normalized_raw.is_empty() {
            validate_panel_entry_path(&payload.entry_path)
                .map_err(|error| PanelSecurityUpdateError::InvalidInput(error.message().to_string()))?
        } else {
            String::new()
        };

        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut compiled = (*self.snapshot()).clone();
        compiled.panel_entry.enabled = payload.enabled;
        compiled.panel_entry.entry_path = entry_path;
        self.write_compiled_snapshot(compiled)
    }

    pub fn panel_login_brute_force_config(&self) -> PanelLoginBruteForceConfig {
        self.snapshot().anti_brute_force.clone()
    }

    pub fn update_panel_login_brute_force_config(
        &self,
        config: PanelLoginBruteForceConfig,
    ) -> Result<PanelLoginBruteForceConfig, PanelSecurityUpdateError> {
        let normalized = normalize_panel_login_brute_force_config(&config)
            .map_err(PanelSecurityUpdateError::InvalidInput)?;
        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut compiled = (*self.snapshot()).clone();
        compiled.anti_brute_force = normalized.clone();
        self.write_compiled_snapshot(compiled)?;
        Ok(normalized)
    }

    /// Whether IP ban blocking is disabled by the emergency environment flag.
    pub fn ip_bans_disabled(&self) -> bool {
        self.ip_ban_disabled_by_env || ip_ban_disabled_by_env()
    }

    /// Export active panel-managed bans for SQLite persistence.
    ///
    /// Read-only: expired entries are skipped in the export without mutating
    /// the in-memory tracker (tests may use a logical clock distinct from the
    /// wall clock used for persistence timestamps).
    fn export_stored_bans(&self) -> Vec<PersistedIpBanRecord> {
        let now = now_unix_secs();
        let trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut records = Vec::new();
        for (ip, tracker) in trackers.iter() {
            if let Some(ban) = tracker.ban.as_ref().filter(|ban| ban.is_active(now)) {
                records.push(PersistedIpBanRecord {
                    ip: ip.to_string(),
                    source: ban.source.clone(),
                    scope: ban.scope.clone(),
                    reason: ban.reason.clone(),
                    failure_count: ban.failure_count,
                    banned_at: ban.banned_at,
                    expires_at: ban.expires_at,
                });
            }
        }
        records.sort_by(|left, right| {
            right
                .banned_at
                .cmp(&left.banned_at)
                .then_with(|| left.ip.cmp(&right.ip))
        });
        records
    }

    /// Persist the full `panel_security` row from an in-memory snapshot.
    /// Caller must hold `persist_lock`.
    fn write_compiled_snapshot(
        &self,
        mut compiled: CompiledPanelSecurity,
    ) -> Result<(), PanelSecurityUpdateError> {
        if compiled.panel_entry.secret.trim().is_empty() {
            compiled.panel_entry.secret = generate_entry_secret()
                .map_err(PanelSecurityUpdateError::Internal)?;
        }
        let bans = self.export_stored_bans();
        let stored = stored_from_compiled(&compiled, bans);
        let value = serde_json::to_value(&stored).map_err(|error| {
            PanelSecurityUpdateError::Internal(format!(
                "Failed to serialize panel security settings: {error}"
            ))
        })?;
        self.db
            .with_conn(|conn| db_put(conn, DbTable::Settings, PANEL_SECURITY_SETTINGS_ID, &value))
            .map_err(PanelSecurityUpdateError::Internal)?;
        self.has_persisted_record.store(true, Ordering::Release);
        let mut guard = self
            .snapshot
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Arc::new(compiled);
        Ok(())
    }

    /// Best-effort persistence after a ban mutation (caller holds no locks).
    fn persist_ban_state(&self) {
        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let compiled = (*self.snapshot()).clone();
        if let Err(error) = self.write_compiled_snapshot(compiled) {
            log::warn!("[server-security] Failed to persist panel IP ban state: {error:?}");
        }
    }

    /// Every active panel-managed ban (`panel_login` + `manual`), most recent first.
    pub fn list_panel_bans(&self) -> Vec<IpBanEntry> {
        let now = now_unix_secs();
        let mut trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut entries = Vec::new();
        for (ip, tracker) in trackers.iter_mut() {
            let expired = tracker
                .ban
                .as_ref()
                .is_some_and(|ban| !ban.is_active(now));
            if expired {
                tracker.ban = None;
            }
            if let Some(ban) = &tracker.ban {
                if ban.is_active(now) {
                    entries.push(ban.to_entry(*ip, now));
                }
            }
        }
        trackers.retain(|_, tracker| !tracker.is_empty());
        entries.sort_by(|left, right| {
            right
                .banned_at
                .cmp(&left.banned_at)
                .then_with(|| left.ip.cmp(&right.ip))
                .then_with(|| left.source.cmp(&right.source))
        });
        entries
    }

    /// Active ban from `panel_security` that covers the panel surface.
    pub fn check_panel_ban(&self, client_ip: IpAddr) -> Option<IpBanEntry> {
        if self.ip_bans_disabled() {
            return None;
        }
        let ip = normalize_ip(client_ip);
        let now = now_unix_secs();
        let mut trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tracker = trackers.get_mut(&ip)?;
        let expired = tracker
            .ban
            .as_ref()
            .is_some_and(|ban| !ban.is_active(now));
        if expired {
            tracker.ban = None;
        }
        let entry = tracker
            .ban
            .as_ref()
            .filter(|ban| ban.is_active(now) && ban.covers_panel())
            .map(|ban| ban.to_entry(ip, now));
        if tracker.is_empty() {
            trackers.remove(&ip);
        }
        entry
    }

    /// Active ban from `panel_security` that covers the gateway API surface
    /// (`manual` bans and `panel_login` bans with scope `all`).
    pub fn check_gateway_ban(&self, client_ip: IpAddr) -> Option<IpBanEntry> {
        if self.ip_bans_disabled() {
            return None;
        }
        let ip = normalize_ip(client_ip);
        let now = now_unix_secs();
        let mut trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tracker = trackers.get_mut(&ip)?;
        let expired = tracker
            .ban
            .as_ref()
            .is_some_and(|ban| !ban.is_active(now));
        if expired {
            tracker.ban = None;
        }
        let entry = tracker
            .ban
            .as_ref()
            .filter(|ban| ban.is_active(now) && ban.covers_gateway())
            .map(|ban| ban.to_entry(ip, now));
        if tracker.is_empty() {
            trackers.remove(&ip);
        }
        entry
    }

    /// Remaining lockout seconds for an active panel ban covering the panel,
    /// used by login and password-change handlers.
    pub fn panel_login_retry_after(&self, client_ip: IpAddr, now: u64) -> Option<u64> {
        if self.ip_bans_disabled() {
            return None;
        }
        let ip = normalize_ip(client_ip);
        let mut trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tracker = trackers.get_mut(&ip)?;
        let expired = tracker
            .ban
            .as_ref()
            .is_some_and(|ban| !ban.is_active(now));
        if expired {
            tracker.ban = None;
            tracker.failures.clear();
        }
        let retry = tracker
            .ban
            .as_ref()
            .filter(|ban| ban.is_active(now) && ban.covers_panel())
            .map(|ban| {
                ban.expires_at
                    .map(|expires_at| expires_at.saturating_sub(now).max(1))
                    .unwrap_or(86_400)
            });
        if tracker.is_empty() {
            trackers.remove(&ip);
        }
        retry
    }

    /// Record one failed panel login / password change.
    ///
    /// `timing_override` is `(threshold, ban_secs)` for tests using a custom
    /// [`crate::auth::AuthTiming`]; production calls pass `None` so the
    /// persisted policy applies. Returns the new ban entry when this failure
    /// crosses the threshold (and persists it to SQLite).
    pub fn record_panel_login_failure(
        &self,
        client_ip: IpAddr,
        now: u64,
        timing_override: Option<(u32, u64)>,
    ) -> Option<IpBanEntry> {
        let config = self.snapshot().anti_brute_force.clone();
        if self.ip_bans_disabled() || !config.enabled {
            return None;
        }
        let ip = normalize_ip(client_ip);
        if config.exempt_loopback && is_loopback_ip(ip) {
            return None;
        }
        let threshold = timing_override
            .map(|(threshold, _)| threshold.max(1))
            .unwrap_or(config.failure_threshold.max(1));
        let base_ban_secs = timing_override
            .map(|(_, ban_secs)| ban_secs.max(1))
            .unwrap_or(
                u64::from(config.base_ban_minutes)
                    .saturating_mul(60)
                    .max(1),
            );
        let progressive = config.progressive_enabled;
        let ban_scope = normalize_ip_ban_scope(&config.ban_scope).to_string();

        let mut trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tracker = trackers.entry(ip).or_default();
        tracker.last_seen = now;
        if let Some(ban) = &tracker.ban {
            if ban.is_active(now) {
                return None;
            }
            tracker.ban = None;
            tracker.failures.clear();
        }
        tracker.failures.push(now);
        let failure_count = tracker.failures.len();
        let entry = if failure_count >= threshold as usize {
            let max_ban_secs = MAX_PANEL_BAN_MINUTES.saturating_mul(60);
            let previous_escalation_recent = tracker.last_auto_ban_at > 0
                && now.saturating_sub(tracker.last_auto_ban_at) <= PANEL_ESCALATION_WINDOW_SECS;
            let exponent = if progressive && previous_escalation_recent {
                tracker.escalation_level
            } else {
                0
            };
            let mut duration_secs = base_ban_secs.min(max_ban_secs);
            for _ in 0..exponent {
                duration_secs = duration_secs.saturating_mul(3).min(max_ban_secs);
            }
            let ban = PanelBanRecord {
                source: IP_BAN_SOURCE_PANEL_LOGIN.to_string(),
                scope: ban_scope,
                reason: None,
                failure_count: failure_count.min(u32::MAX as usize) as u32,
                banned_at: now,
                expires_at: Some(now.saturating_add(duration_secs)),
            };
            tracker.escalation_level = exponent.saturating_add(1);
            tracker.last_auto_ban_at = now;
            tracker.failures.clear();
            tracker.ban = Some(ban.clone());
            Some(ban.to_entry(ip, now))
        } else {
            None
        };
        let failure_ttl = base_ban_secs.max(1);
        prune_panel_trackers(&mut trackers, now, failure_ttl, MAX_LOCKOUT_ENTRIES);
        drop(trackers);
        if entry.is_some() {
            self.persist_ban_state();
        }
        entry
    }

    /// Clear the failure window and escalation level after a successful
    /// login or password change.
    pub fn record_panel_login_success(&self, client_ip: IpAddr) {
        let ip = normalize_ip(client_ip);
        let mut trackers = self
            .panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(tracker) = trackers.get_mut(&ip) else {
            return;
        };
        tracker.failures.clear();
        tracker.escalation_level = 0;
        tracker.last_auto_ban_at = 0;
        let mut removed_auto_ban = false;
        let is_auto = tracker
            .ban
            .as_ref()
            .is_some_and(|ban| ban.source == IP_BAN_SOURCE_PANEL_LOGIN);
        if is_auto {
            tracker.ban = None;
            removed_auto_ban = true;
        }
        if tracker.is_empty() {
            trackers.remove(&ip);
        }
        drop(trackers);
        if removed_auto_ban {
            self.persist_ban_state();
        }
    }

    /// Manually ban an IP from the panel (`scope = all`, persisted).
    pub fn add_panel_manual_ban(
        &self,
        client_ip: IpAddr,
        raw_ip: &str,
        duration_minutes: Option<u64>,
        reason: Option<&str>,
    ) -> Result<IpBanEntry, PanelManualBanError> {
        let parsed: IpAddr = raw_ip
            .trim()
            .parse()
            .map_err(|_| PanelManualBanError::InvalidIp(raw_ip.trim().to_string()))?;
        let ip = normalize_ip(parsed);
        if ip == normalize_ip(client_ip) {
            return Err(PanelManualBanError::WouldLockOutCurrentIp);
        }
        let config = self.snapshot().anti_brute_force.clone();
        if config.exempt_loopback && is_loopback_ip(ip) {
            return Err(PanelManualBanError::LoopbackExempt);
        }
        let now = now_unix_secs();
        let expires_at = match duration_minutes {
            Some(minutes) if minutes > 0 => {
                Some(now.saturating_add(minutes.saturating_mul(60)))
            }
            _ => None,
        };
        let ban = PanelBanRecord {
            source: IP_BAN_SOURCE_MANUAL.to_string(),
            scope: IP_BAN_SCOPE_ALL.to_string(),
            reason: normalize_ban_reason(reason),
            failure_count: 0,
            banned_at: now,
            expires_at,
        };
        let entry = ban.to_entry(ip, now);
        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        {
            let mut trackers = self
                .panel_bans
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let tracker = trackers.entry(ip).or_default();
            tracker.last_seen = now;
            tracker.ban = Some(ban);
        }
        let compiled = (*self.snapshot()).clone();
        if let Err(error) = self.write_compiled_snapshot(compiled) {
            log::warn!("[server-security] Failed to persist manual IP ban: {error:?}");
        }
        Ok(entry)
    }

    /// Remove active panel-managed bans for `raw_ip`, optionally filtered by
    /// `source`, and reset the IP's failure window and escalation level.
    ///
    /// A source-filtered call only resets the tracker when the active ban's
    /// source matches (or when no source filter is given); a mismatch leaves
    /// the failure window and escalation level untouched.
    pub fn remove_panel_bans(
        &self,
        raw_ip: &str,
        source: Option<&str>,
    ) -> Result<usize, PanelManualBanError> {
        let parsed: IpAddr = raw_ip
            .trim()
            .parse()
            .map_err(|_| PanelManualBanError::InvalidIp(raw_ip.trim().to_string()))?;
        let ip = normalize_ip(parsed);
        let normalized_source = source
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let now = now_unix_secs();
        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut removed = 0usize;
        {
            let mut trackers = self
                .panel_bans
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut remove_entry = false;
            if let Some(tracker) = trackers.get_mut(&ip) {
                let should_remove = match tracker.ban.as_ref() {
                    Some(ban) if ban.is_active(now) => match normalized_source.as_deref() {
                        None => true,
                        Some(source_value) => ban.source == source_value,
                    },
                    _ => false,
                };
                if should_remove {
                    tracker.ban = None;
                    removed = 1;
                }
                if should_remove || normalized_source.is_none() {
                    tracker.failures.clear();
                    tracker.escalation_level = 0;
                    tracker.last_auto_ban_at = 0;
                    remove_entry = tracker.is_empty();
                }
            }
            if remove_entry {
                trackers.remove(&ip);
            }
        }
        if removed > 0 {
            let compiled = (*self.snapshot()).clone();
            if let Err(error) = self.write_compiled_snapshot(compiled) {
                log::warn!("[server-security] Failed to persist panel IP unban: {error:?}");
            }
        }
        Ok(removed)
    }

    /// Clear every panel-managed ban, failure window and escalation level.
    pub fn clear_panel_bans(&self) -> usize {
        let now = now_unix_secs();
        let _persist_guard = self
            .persist_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let removed = {
            let mut trackers = self
                .panel_bans
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let count = trackers
                .values()
                .filter(|tracker| {
                    tracker
                        .ban
                        .as_ref()
                        .is_some_and(|ban| ban.is_active(now))
                })
                .count();
            trackers.clear();
            count
        };
        let compiled = (*self.snapshot()).clone();
        if let Err(error) = self.write_compiled_snapshot(compiled) {
            log::warn!("[server-security] Failed to persist cleared panel IP bans: {error:?}");
        }
        removed
    }

    #[cfg(test)]
    pub(crate) fn panel_login_tracker_count(&self) -> usize {
        self.panel_bans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Whether the IP allowlist enforces on the panel surface right now.
    fn ip_whitelist_allows(&self, client_ip: IpAddr, surface: PanelIpWhitelistScope) -> bool {
        let snapshot = self.snapshot();
        let whitelist = &snapshot.ip_whitelist;
        if !whitelist.enabled
            || self.ip_whitelist_disabled_by_env
            || !whitelist.scope.covers(surface)
        {
            return true;
        }
        if whitelist.exempt_loopback && is_loopback_ip(client_ip) {
            return true;
        }
        !whitelist.allowlist.is_empty() && whitelist.allowlist.allows(client_ip)
    }

    pub fn allows_panel_ip(&self, client_ip: IpAddr) -> bool {
        self.ip_whitelist_allows(client_ip, PanelIpWhitelistScope::Panel)
    }

    /// Gateway scope check used by the single-port gateway proxy precheck.
    /// Honors `exempt_loopback` and `AI_TOOLBOX_IP_WHITELIST_DISABLE`.
    pub fn check_gateway_ip(&self, client_ip: IpAddr) -> bool {
        self.ip_whitelist_allows(client_ip, PanelIpWhitelistScope::Gateway)
    }

    /// The active dedicated entry, or `None` when disabled or force-disabled
    /// by `AI_TOOLBOX_PANEL_ENTRY_DISABLE`.
    pub fn active_panel_entry(&self) -> Option<ActivePanelEntry> {
        if self.panel_entry_disabled_by_env {
            return None;
        }
        let snapshot = self.snapshot();
        let entry = &snapshot.panel_entry;
        if !entry.enabled || entry.entry_path.is_empty() {
            return None;
        }
        Some(ActivePanelEntry {
            entry_path: entry.entry_path.clone(),
            secret: entry.secret.clone(),
        })
    }

    /// Cookie that grants access to the panel for the current saved entry
    /// configuration, or `None` when the entry is disabled.
    pub fn current_panel_entry_cookie(&self, is_https: bool) -> Option<String> {
        let snapshot = self.snapshot();
        let entry = &snapshot.panel_entry;
        if !entry.enabled || entry.entry_path.is_empty() {
            return None;
        }
        let token = panel_entry_token(&entry.secret, &entry.entry_path);
        Some(build_panel_entry_cookie(&token, is_https))
    }

    /// Append a throttled denial audit row (`security.ip_whitelist_denied` /
    /// `security.panel_entry_denied`): at most one row per
    /// `(event_type, client_ip)` every 60 seconds.
    ///
    /// The throttle table has a hard cap of [`MAX_DENIED_AUDIT_ENTRIES`]:
    /// once full (after dropping expired entries) new keys are skipped instead
    /// of growing without bound, so an IPv6 flood cannot cause O(n²) scans or
    /// unbounded SQLite writes.
    pub fn record_denied_audit(
        &self,
        db: &SqliteDbState,
        event_type: &str,
        client_ip: IpAddr,
        headers: &HeaderMap,
        detail_json: Option<Value>,
    ) {
        let normalized_ip = normalize_ip(client_ip);
        let key = (event_type.to_string(), normalized_ip);
        let now = Instant::now();
        let throttle_window = Duration::from_secs(DENIED_AUDIT_THROTTLE_SECS);
        {
            let mut throttler = self
                .denied_audit_throttler
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(last) = throttler.get(&key) {
                if now.duration_since(*last) < throttle_window {
                    return;
                }
            }
            if !throttler.contains_key(&key) && throttler.len() >= MAX_DENIED_AUDIT_ENTRIES {
                throttler.retain(|_, last| now.duration_since(*last) < throttle_window);
                if throttler.len() >= MAX_DENIED_AUDIT_ENTRIES {
                    return;
                }
            }
            throttler.insert(key, now);
        }
        record_security_audit_event(
            db,
            SecurityAuditEvent {
                event_type: event_type.to_string(),
                actor: None,
                client_ip: Some(normalized_ip.to_string()),
                user_agent: sanitize_user_agent(header_user_agent(headers).as_deref()),
                target: None,
                outcome: "denied".to_string(),
                detail_json,
            },
        );
    }
}

/// Mirror the unified panel IP allowlist into the gateway's global allowlist
/// (`PluginSettings.api_key_allowed_ips`) and refresh the API key runtime.
///
/// - `AI_TOOLBOX_IP_WHITELIST_DISABLE=1` clears the gateway allowlist so the
///   emergency bypass also reaches the in-process gateway.
/// - When no `panel_security` record has ever been saved, legacy
///   `api_key_allowed_ips` configured from the API key page are left intact.
/// - Once a `panel_security` record exists, it is the single source of truth:
///   the gateway allowlist is its normalized rules when enabled for the
///   gateway (scope `all` or `gateway`) and empty otherwise.
pub fn sync_gateway_whitelist(
    db: &SqliteDbState,
    plugin_manager: Option<&PluginManagerState>,
    security: &PanelSecurityState,
) {
    let Some(desired) = security.desired_gateway_allowed_ips() else {
        return;
    };
    let current = match plugin_store::get_plugin_settings(db) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!(
                "[server-security] Failed to read plugin settings for gateway IP allowlist sync: {error}"
            );
            return;
        }
    };
    if current.api_key_allowed_ips == desired {
        return;
    }
    if let Err(error) = plugin_store::set_api_key_network_access(
        db,
        current.api_key_allow_remote,
        desired,
    ) {
        log::warn!("[server-security] Failed to sync the gateway IP allowlist: {error}");
        return;
    }
    if let Some(manager) = plugin_manager {
        if let Err(error) = manager.api_keys().refresh(db) {
            log::warn!(
                "[server-security] Failed to refresh the plugin API key runtime after IP allowlist sync: {error}"
            );
        }
    }
}

impl PanelSecurityState {
    fn desired_gateway_allowed_ips(&self) -> Option<Vec<String>> {
        if self.ip_whitelist_disabled_by_env {
            return Some(Vec::new());
        }
        if !self.has_persisted_record.load(Ordering::Acquire) {
            return None;
        }
        let snapshot = self.snapshot();
        let whitelist = &snapshot.ip_whitelist;
        if whitelist.enabled && whitelist.scope.covers(PanelIpWhitelistScope::Gateway) {
            Some(whitelist.rules.iter().map(|rule| rule.cidr.clone()).collect())
        } else {
            Some(Vec::new())
        }
    }
}

fn load_initial_state(
    db: &SqliteDbState,
) -> (CompiledPanelSecurity, bool, HashMap<IpAddr, PanelBanTracker>) {
    match load_persisted_record(db) {
        Ok(Some(record)) => {
            let trackers = build_initial_panel_trackers(&record.ip_bans, now_unix_secs());
            (compile_loaded_record(db, record), true, trackers)
        }
        Ok(None) => (compile_default_state(db), false, HashMap::new()),
        Err(error) => {
            log::warn!(
                "[server-security] Failed to load panel security settings, using defaults: {error}"
            );
            (CompiledPanelSecurity::default(), false, HashMap::new())
        }
    }
}

fn build_initial_panel_trackers(
    bans: &[PersistedIpBanRecord],
    now: u64,
) -> HashMap<IpAddr, PanelBanTracker> {
    let mut trackers = HashMap::new();
    for record in bans {
        let Ok(parsed) = record.ip.trim().parse::<IpAddr>() else {
            continue;
        };
        let ip = normalize_ip(parsed);
        if let Some(expires_at) = record.expires_at {
            if now >= expires_at {
                continue;
            }
        }
        let source = record.source.trim().to_string();
        let source = if source.is_empty() {
            IP_BAN_SOURCE_PANEL_LOGIN.to_string()
        } else {
            source
        };
        let scope = normalize_ip_ban_scope(&record.scope).to_string();
        let ban = PanelBanRecord {
            source,
            scope,
            reason: normalize_ban_reason(record.reason.as_deref()),
            failure_count: record.failure_count,
            banned_at: record.banned_at,
            expires_at: record.expires_at,
        };
        trackers.insert(
            ip,
            PanelBanTracker {
                failures: Vec::new(),
                ban: Some(ban),
                escalation_level: 0,
                last_auto_ban_at: 0,
                last_seen: record.banned_at,
            },
        );
    }
    trackers
}

fn stored_from_compiled(
    compiled: &CompiledPanelSecurity,
    bans: Vec<PersistedIpBanRecord>,
) -> StoredPanelSecurity {
    StoredPanelSecurity {
        ip_whitelist: StoredIpWhitelist {
            enabled: compiled.ip_whitelist.enabled,
            exempt_loopback: compiled.ip_whitelist.exempt_loopback,
            scope: compiled.ip_whitelist.scope,
            rules: compiled
                .ip_whitelist
                .rules
                .iter()
                .map(|rule| StoredIpRule {
                    cidr: rule.cidr.clone(),
                    remark: rule.remark.clone().unwrap_or_default(),
                })
                .collect(),
        },
        panel_entry: StoredPanelEntry {
            enabled: compiled.panel_entry.enabled,
            entry_path: compiled.panel_entry.entry_path.clone(),
            secret: compiled.panel_entry.secret.clone(),
        },
        anti_brute_force: compiled.anti_brute_force.clone(),
        ip_bans: bans,
    }
}

/// Drop expired bans/failures and evict the oldest entries beyond capacity.
fn prune_panel_trackers(
    trackers: &mut HashMap<IpAddr, PanelBanTracker>,
    now: u64,
    failure_ttl_secs: u64,
    max_entries: usize,
) {
    let ttl = failure_ttl_secs.max(1);
    trackers.retain(|_, tracker| {
        let ban_expired = tracker
            .ban
            .as_ref()
            .is_some_and(|ban| !ban.is_active(now));
        if ban_expired {
            tracker.ban = None;
        }
        tracker
            .failures
            .retain(|timestamp| now.saturating_sub(*timestamp) < ttl);
        let escalation_active = tracker.escalation_level > 0
            && tracker.last_auto_ban_at > 0
            && now.saturating_sub(tracker.last_auto_ban_at) <= PANEL_ESCALATION_WINDOW_SECS;
        if !escalation_active {
            tracker.escalation_level = 0;
            tracker.last_auto_ban_at = 0;
        }
        !tracker.is_empty()
    });
    if trackers.len() <= max_entries {
        return;
    }
    let mut candidates: Vec<(IpAddr, u64, bool)> = trackers
        .iter()
        .map(|(ip, tracker)| {
            (
                *ip,
                tracker.last_seen,
                tracker
                    .ban
                    .as_ref()
                    .is_some_and(|ban| ban.is_active(now)),
            )
        })
        .collect();
    candidates.sort_by_key(|(_, last_seen, banned)| (*banned, *last_seen));
    let excess = trackers.len().saturating_sub(max_entries);
    for (ip, _, _) in candidates.into_iter().take(excess) {
        trackers.remove(&ip);
    }
}

fn load_persisted_record(db: &SqliteDbState) -> Result<Option<StoredPanelSecurity>, String> {
    let value = db.with_conn(|conn| db_get(conn, DbTable::Settings, PANEL_SECURITY_SETTINGS_ID))?;
    let Some(value) = value else {
        return Ok(None);
    };
    serde_json::from_value::<StoredPanelSecurity>(value)
        .map(Some)
        .map_err(|error| format!("Failed to parse panel security settings: {error}"))
}

/// Compile a persisted record and backfill a missing entry secret.
fn compile_loaded_record(db: &SqliteDbState, mut record: StoredPanelSecurity) -> CompiledPanelSecurity {
    if record.panel_entry.secret.trim().is_empty() {
        match generate_entry_secret() {
            Ok(secret) => {
                record.panel_entry.secret = secret;
                let value = match serde_json::to_value(&record) {
                    Ok(value) => value,
                    Err(error) => {
                        log::warn!(
                            "[server-security] Failed to serialize backfilled panel security record: {error}"
                        );
                        return compile_stored(&record);
                    }
                };
                if let Err(error) = db.with_conn(|conn| {
                    db_put(conn, DbTable::Settings, PANEL_SECURITY_SETTINGS_ID, &value)
                }) {
                    log::warn!(
                        "[server-security] Failed to persist panel entry secret: {error}"
                    );
                }
            }
            Err(error) => {
                log::warn!("[server-security] Failed to generate panel entry secret: {error}");
            }
        }
    }
    compile_stored(&record)
}

/// Default state when no `panel_security` record exists yet. Legacy
/// `PluginSettings.api_key_allowed_ips` configured from the API key page are
/// shown as a gateway-scoped allowlist so existing deployments keep working
/// unchanged until the admin explicitly saves the panel security form.
fn compile_default_state(db: &SqliteDbState) -> CompiledPanelSecurity {
    let mut compiled = CompiledPanelSecurity::default();
    let settings = match plugin_store::get_plugin_settings(db) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!(
                "[server-security] Failed to read legacy gateway IP allowlist: {error}"
            );
            return compiled;
        }
    };
    if settings.api_key_allowed_ips.is_empty() {
        return compiled;
    }
    let inputs: Vec<(String, Option<String>)> = settings
        .api_key_allowed_ips
        .iter()
        .map(|cidr| (cidr.clone(), None))
        .collect();
    let rules = match normalize_rules(&inputs) {
        Ok(rules) => rules,
        Err(error) => {
            log::warn!(
                "[server-security] Ignoring invalid legacy gateway IP allowlist entries: {error}"
            );
            return compiled;
        }
    };
    if rules.is_empty() {
        return compiled;
    }
    let cidrs: Vec<String> = rules.iter().map(|rule| rule.cidr.clone()).collect();
    compiled.ip_whitelist = CompiledIpWhitelist {
        enabled: true,
        exempt_loopback: true,
        scope: PanelIpWhitelistScope::Gateway,
        rules,
        allowlist: IpAllowlist::from_rules(&cidrs).unwrap_or_default(),
    };
    compiled
}

fn compile_stored(record: &StoredPanelSecurity) -> CompiledPanelSecurity {
    let mut seen = HashSet::new();
    let mut rules = Vec::new();
    for rule in &record.ip_whitelist.rules {
        let trimmed = rule.cidr.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = match normalize_and_validate_allowed_ips(&[trimmed.to_string()]) {
            Ok(normalized) => normalized,
            Err(error) => {
                log::warn!(
                    "[server-security] Dropping invalid stored IP whitelist entry: {error}"
                );
                continue;
            }
        };
        let Some(cidr) = normalized.into_iter().next() else {
            continue;
        };
        if !seen.insert(cidr.clone()) {
            continue;
        }
        rules.push(PanelIpWhitelistRule {
            cidr,
            remark: normalize_remark(Some(rule.remark.as_str())),
        });
    }
    let cidrs: Vec<String> = rules.iter().map(|rule| rule.cidr.clone()).collect();
    let entry_path = normalize_panel_entry_path(&record.panel_entry.entry_path);
    let anti_brute_force = match normalize_panel_login_brute_force_config(&record.anti_brute_force)
    {
        Ok(config) => config,
        Err(error) => {
            log::warn!(
                "[server-security] Dropping invalid stored panel brute-force policy, using defaults: {error}"
            );
            PanelLoginBruteForceConfig::default()
        }
    };
    CompiledPanelSecurity {
        ip_whitelist: CompiledIpWhitelist {
            enabled: record.ip_whitelist.enabled,
            exempt_loopback: record.ip_whitelist.exempt_loopback,
            scope: record.ip_whitelist.scope,
            rules,
            allowlist: IpAllowlist::from_rules(&cidrs).unwrap_or_default(),
        },
        panel_entry: CompiledPanelEntry {
            enabled: record.panel_entry.enabled,
            entry_path,
            secret: record.panel_entry.secret.trim().to_string(),
        },
        anti_brute_force,
    }
}

fn normalize_rules(
    inputs: &[(String, Option<String>)],
) -> Result<Vec<PanelIpWhitelistRule>, String> {
    let mut seen = HashSet::new();
    let mut rules = Vec::new();
    for (raw_cidr, raw_remark) in inputs {
        let trimmed = raw_cidr.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = normalize_and_validate_allowed_ips(&[trimmed.to_string()])?;
        let Some(cidr) = normalized.into_iter().next() else {
            continue;
        };
        if !seen.insert(cidr.clone()) {
            continue;
        }
        rules.push(PanelIpWhitelistRule {
            cidr,
            remark: normalize_remark(raw_remark.as_deref()),
        });
    }
    Ok(rules)
}

fn normalize_remark(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(MAX_RULE_REMARK_CHARS).collect();
    let truncated = truncated.trim_end();
    if truncated.is_empty() {
        None
    } else {
        Some(truncated.to_string())
    }
}

/// Trim and strip leading/trailing slashes from an entry path.
pub fn normalize_panel_entry_path(raw: &str) -> String {
    raw.trim().trim_matches('/').to_string()
}

pub fn validate_panel_entry_path(raw: &str) -> Result<String, PanelEntryPathError> {
    let normalized = normalize_panel_entry_path(raw);
    if normalized.is_empty() {
        return Err(PanelEntryPathError::Empty);
    }
    if PANEL_ENTRY_RESERVED_PATHS
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(&normalized))
    {
        return Err(PanelEntryPathError::Reserved);
    }
    let valid_length =
        normalized.len() >= PANEL_ENTRY_MIN_LENGTH && normalized.len() <= PANEL_ENTRY_MAX_LENGTH;
    let valid_chars = normalized
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if !valid_length || !valid_chars {
        return Err(PanelEntryPathError::InvalidFormat);
    }
    Ok(normalized)
}

/// Whether a path belongs to the panel surface (guarded by the IP allowlist):
/// `/`, `/web`, `/web/*`, `/api/panel/*`, `/api/oauth/*`, `/_rpc/*`,
/// `/_plugin/*` and the currently active entry path.
pub fn is_panel_surface_path(path: &str, active_entry_path: Option<&str>) -> bool {
    if path == "/" || path == "/web" || path.starts_with("/web/") {
        return true;
    }
    if path == "/api/panel" || path.starts_with("/api/panel/") {
        return true;
    }
    if path == "/api/oauth" || path.starts_with("/api/oauth/") {
        return true;
    }
    if path == "/_rpc" || path.starts_with("/_rpc/") {
        return true;
    }
    if path == "/_plugin" || path.starts_with("/_plugin/") {
        return true;
    }
    if let Some(entry_path) = active_entry_path.filter(|entry| !entry.is_empty()) {
        let base = format!("/{entry_path}");
        if path == base || path == format!("{base}/") {
            return true;
        }
    }
    false
}

/// Panel routes that require a valid entry cookie when the dedicated entry is
/// active.
pub fn is_panel_entry_guarded_path(path: &str) -> bool {
    is_panel_surface_path(path, None)
}

pub fn panel_entry_token(secret: &str, entry_path: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hex::encode(hmac::sign(&key, entry_path.as_bytes()).as_ref())
}

pub fn build_panel_entry_cookie(token: &str, secure: bool) -> String {
    let secure_suffix = if secure { "; Secure" } else { "" };
    format!(
        "{PANEL_ENTRY_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax{secure_suffix}"
    )
}

pub fn build_clear_panel_entry_cookie(secure: bool) -> String {
    let secure_suffix = if secure { "; Secure" } else { "" };
    format!(
        "{PANEL_ENTRY_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure_suffix}"
    )
}

fn generate_entry_secret() -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; ENTRY_SECRET_BYTES];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Failed to generate panel entry secret".to_string())?;
    Ok(hex::encode(bytes))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

fn cookie_values(headers: &HeaderMap, cookie_name: &str) -> Vec<String> {
    let mut values = Vec::new();
    for header in headers.get_all(COOKIE).iter() {
        let Ok(raw) = header.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            let Some((name, value)) = part.trim().split_once('=') else {
                continue;
            };
            if name.trim() != cookie_name {
                continue;
            }
            let value = value.trim().trim_matches('"').trim();
            if !value.is_empty() {
                values.push(value.to_string());
            }
        }
    }
    values
}

fn header_user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_path_normalization_and_validation_match_frontend_helpers() {
        assert_eq!(normalize_panel_entry_path(" /abc_01/ "), "abc_01");
        assert_eq!(
            validate_panel_entry_path("/SecretPath-01/"),
            Ok("SecretPath-01".to_string())
        );
        assert_eq!(validate_panel_entry_path("   "), Err(PanelEntryPathError::Empty));
        assert_eq!(validate_panel_entry_path("web"), Err(PanelEntryPathError::Reserved));
        assert_eq!(
            validate_panel_entry_path("MCP"),
            Err(PanelEntryPathError::Reserved)
        );
        assert_eq!(
            validate_panel_entry_path("claude-desktop"),
            Err(PanelEntryPathError::Reserved)
        );
        assert_eq!(
            validate_panel_entry_path("short"),
            Err(PanelEntryPathError::InvalidFormat)
        );
        assert_eq!(
            validate_panel_entry_path("bad path!"),
            Err(PanelEntryPathError::InvalidFormat)
        );
        let too_long = "a".repeat(65);
        assert_eq!(
            validate_panel_entry_path(&too_long),
            Err(PanelEntryPathError::InvalidFormat)
        );
    }

    #[test]
    fn rules_normalize_deduplicate_and_truncate_remarks() {
        let long_remark = "r".repeat(200);
        let rules = normalize_rules(&[
            (" 10.0.0.1/8 ".to_string(), Some("first".to_string())),
            ("10.0.0.0/8".to_string(), Some("duplicate".to_string())),
            ("192.168.1.5".to_string(), Some(long_remark)),
            ("   ".to_string(), None),
        ])
        .expect("valid rules");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].cidr, "10.0.0.0/8");
        assert_eq!(rules[0].remark.as_deref(), Some("first"));
        assert_eq!(rules[1].cidr, "192.168.1.5");
        assert_eq!(
            rules[1].remark.as_deref().map(|remark| remark.chars().count()),
            Some(MAX_RULE_REMARK_CHARS)
        );
        assert!(normalize_rules(&[("not-an-ip".to_string(), None)]).is_err());
    }

    #[test]
    fn panel_surface_classification_covers_panel_paths_only() {
        for path in [
            "/",
            "/web",
            "/web/",
            "/web/mcp",
            "/api/panel/status",
            "/api/panel/security",
            "/api/oauth",
            "/api/oauth/complete-url",
            "/_rpc/invoke",
            "/_plugin/token/index.html",
            "/EntryPath",
            "/EntryPath/",
        ] {
            assert!(
                is_panel_surface_path(path, Some("EntryPath")),
                "{path} should be a panel surface path"
            );
        }
        for path in [
            "/health",
            "/v1/models",
            "/mcp",
            "/plugin/model-router/v1",
            "/api/hello",
            "/unrelated/EntryPath",
        ] {
            assert!(
                !is_panel_surface_path(path, Some("EntryPath")),
                "{path} must not be a panel surface path"
            );
        }
        assert!(!is_panel_surface_path("/v1/models", None));
    }

    #[test]
    fn remove_panel_bans_source_mismatch_keeps_failure_window() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let security = PanelSecurityState::new(db, false, false, false);
        let ip: IpAddr = "203.0.113.50".parse().unwrap();
        let now = now_unix_secs();
        assert!(security
            .record_panel_login_failure(ip, now, Some((2, 300)))
            .is_none());
        assert_eq!(
            security
                .remove_panel_bans("203.0.113.50", Some("manual"))
                .expect("remove mismatched source"),
            0
        );
        let entry = security
            .record_panel_login_failure(ip, now + 1, Some((2, 300)))
            .expect("second failure still triggers the ban");
        assert_eq!(entry.source, "panel_login");
        assert_eq!(
            security
                .remove_panel_bans("203.0.113.50", Some("panel_login"))
                .expect("remove matching source"),
            1
        );
        assert!(security.list_panel_bans().is_empty());
    }

    #[test]
    fn denied_audit_throttler_is_capped_under_distinct_ip_flood() {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let security = PanelSecurityState::new(db.clone(), false, false, false);
        let headers = HeaderMap::new();
        let count_audit_rows = || -> usize {
            db.with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM security_audit_logs WHERE event_type = ?1",
                    [DENIED_AUDIT_EVENT_IP_WHITELIST],
                    |row| row.get::<_, i64>(0),
                )
                .map_err(|error| error.to_string())
            })
            .expect("count audit rows") as usize
        };

        for index in 0..MAX_DENIED_AUDIT_ENTRIES {
            let ip = IpAddr::V6(std::net::Ipv6Addr::from(
                0x2001_0db8_0000_0000_0000_0000_0000_0000u128 + index as u128,
            ));
            security.record_denied_audit(
                &db,
                DENIED_AUDIT_EVENT_IP_WHITELIST,
                ip,
                &headers,
                None,
            );
        }
        assert_eq!(
            security
                .denied_audit_throttler
                .lock()
                .unwrap()
                .len(),
            MAX_DENIED_AUDIT_ENTRIES
        );
        assert_eq!(count_audit_rows(), MAX_DENIED_AUDIT_ENTRIES);

        // A new key beyond the hard cap is skipped instead of growing the
        // table or writing another audit row.
        let overflow_ip: IpAddr = "2001:db8:ffff::1".parse().unwrap();
        security.record_denied_audit(
            &db,
            DENIED_AUDIT_EVENT_IP_WHITELIST,
            overflow_ip,
            &headers,
            None,
        );
        assert_eq!(
            security
                .denied_audit_throttler
                .lock()
                .unwrap()
                .len(),
            MAX_DENIED_AUDIT_ENTRIES
        );
        assert_eq!(count_audit_rows(), MAX_DENIED_AUDIT_ENTRIES);
        assert!(!security
            .denied_audit_throttler
            .lock()
            .unwrap()
            .contains_key(&(DENIED_AUDIT_EVENT_IP_WHITELIST.to_string(), overflow_ip)));

        // Keys already tracked stay throttled inside the 60s window.
        let tracked_ip = IpAddr::V6(std::net::Ipv6Addr::from(
            0x2001_0db8_0000_0000_0000_0000_0000_0000u128,
        ));
        security.record_denied_audit(
            &db,
            DENIED_AUDIT_EVENT_IP_WHITELIST,
            tracked_ip,
            &headers,
            None,
        );
        assert_eq!(count_audit_rows(), MAX_DENIED_AUDIT_ENTRIES);
    }
}
