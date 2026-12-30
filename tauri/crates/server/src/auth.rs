//! Panel administrator authentication, dual-token sessions and IP lockout.
//!
//! - Admin credentials live in SQLite `settings` row `panel_admin` as
//!   `{ username, passwordHash, createdAt, updatedAt }`; environment variables
//!   only seed the row on first run.
//! - One cookie carries both tokens: `ai-toolbox-panel=<access>.<refresh>`.
//!   Access tokens live in process memory (2h TTL); refresh tokens are stored
//!   in SQLite `settings` row `panel_refresh_tokens` as SHA-256 hashes only
//!   (30d TTL) and rotate with a 60s grace window for concurrent tabs.
//! - Replaying a rotated refresh token outside that window revokes the whole
//!   session chain.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use ai_toolbox_lib::db::helpers::{db_get, db_put};
use ai_toolbox_lib::db::schema::DbTable;
use ai_toolbox_lib::db::SqliteDbState;
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::config::AdminSeed;
use crate::trusted_proxies::normalize_ip;

pub const PANEL_COOKIE_NAME: &str = "ai-toolbox-panel";
pub const ACCESS_TOKEN_HEADER: &str = "x-panel-token";
pub const REFRESH_TOKEN_HEADER: &str = "x-panel-refresh";

pub const ACCESS_TTL_SECS: u64 = 2 * 60 * 60;
pub const REFRESH_TTL_SECS: u64 = 30 * 24 * 60 * 60;
pub const ROTATION_GRACE_SECS: u64 = 60;
pub const LOCKOUT_THRESHOLD: u32 = 5;
pub const LOCKOUT_DURATION_SECS: u64 = 300;

const ADMIN_SETTINGS_ID: &str = "panel_admin";
const REFRESH_SETTINGS_ID: &str = "panel_refresh_tokens";
const BCRYPT_COST: u32 = 10;
const MAX_USERNAME_CHARS: usize = 64;
const MIN_PASSWORD_CHARS: usize = 8;
const MAX_LOCKOUT_ENTRIES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthTiming {
    pub access_ttl_secs: u64,
    pub refresh_ttl_secs: u64,
    pub rotation_grace_secs: u64,
    pub lockout_threshold: u32,
    pub lockout_duration_secs: u64,
}

impl Default for AuthTiming {
    fn default() -> Self {
        Self {
            access_ttl_secs: ACCESS_TTL_SECS,
            refresh_ttl_secs: REFRESH_TTL_SECS,
            rotation_grace_secs: ROTATION_GRACE_SECS,
            lockout_threshold: LOCKOUT_THRESHOLD,
            lockout_duration_secs: LOCKOUT_DURATION_SECS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminRecord {
    username: String,
    password_hash: String,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RefreshTokenRecord {
    hash: String,
    chain_id: String,
    expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rotated_at: Option<u64>,
    #[serde(default)]
    created_at: u64,
}

#[derive(Debug, Clone)]
struct AccessRecord {
    username: String,
    chain_id: String,
    expires_at: u64,
}

#[derive(Debug, Default, Clone)]
struct LockoutRecord {
    failures: u32,
    locked_until: Option<u64>,
    last_failure_at: u64,
}

#[derive(Default)]
struct AuthInner {
    access_tokens: HashMap<String, AccessRecord>,
    lockouts: HashMap<IpAddr, LockoutRecord>,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedSession {
    pub username: String,
    pub token_hash: String,
    pub chain_id: String,
}

#[derive(Debug, Clone)]
pub struct IssuedSession {
    pub username: String,
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelStatus {
    pub initialized: bool,
    pub authenticated: bool,
    pub username: Option<String>,
}

#[derive(Debug)]
pub enum SetupOutcome {
    Issued(IssuedSession),
    AlreadyInitialized,
    InvalidInput(String),
}

#[derive(Debug)]
pub enum LoginOutcome {
    Issued(IssuedSession),
    InvalidCredentials,
    Locked { retry_after_secs: u64 },
    NotInitialized,
    InvalidInput(String),
}

#[derive(Debug)]
pub enum RefreshOutcome {
    Issued(IssuedSession),
    Invalid,
    Replay,
    NotInitialized,
}

#[derive(Debug)]
pub enum ChangePasswordOutcome {
    Changed,
    InvalidCurrentPassword,
    Locked { retry_after_secs: u64 },
    NotInitialized,
    InvalidInput(String),
}

pub struct AuthState {
    db: SqliteDbState,
    timing: AuthTiming,
    inner: Mutex<AuthInner>,
}

impl AuthState {
    pub fn new(db: SqliteDbState) -> Self {
        Self::with_timing(db, AuthTiming::default())
    }

    pub fn with_timing(db: SqliteDbState, timing: AuthTiming) -> Self {
        Self {
            db,
            timing,
            inner: Mutex::new(AuthInner::default()),
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, AuthInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn load_admin_record(&self) -> Result<Option<AdminRecord>, String> {
        let value = self
            .db
            .with_conn(|conn| db_get(conn, DbTable::Settings, ADMIN_SETTINGS_ID))?;
        let Some(value) = value else {
            return Ok(None);
        };
        let record = parse_admin_record(value)?;
        Ok(Some(record))
    }

    fn save_admin_record(&self, record: &AdminRecord) -> Result<(), String> {
        let value = serde_json::to_value(record)
            .map_err(|error| format!("Failed to serialize panel admin record: {error}"))?;
        self.db
            .with_conn(|conn| db_put(conn, DbTable::Settings, ADMIN_SETTINGS_ID, &value))
    }

    fn load_refresh_records(&self) -> Result<Vec<RefreshTokenRecord>, String> {
        let value = self
            .db
            .with_conn(|conn| db_get(conn, DbTable::Settings, REFRESH_SETTINGS_ID))?;
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        let tokens = value
            .get("tokens")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        serde_json::from_value::<Vec<RefreshTokenRecord>>(tokens)
            .map_err(|error| format!("Failed to parse panel refresh token store: {error}"))
    }

    fn save_refresh_records(&self, records: &[RefreshTokenRecord]) -> Result<(), String> {
        let payload = serde_json::json!({ "tokens": records });
        self.db.with_conn(|conn| {
            db_put(conn, DbTable::Settings, REFRESH_SETTINGS_ID, &payload)
        })
    }

    /// Seed the admin account from environment variables only when no
    /// `panel_admin` record exists yet. Returns whether a new record was
    /// written.
    pub fn seed_admin_from_env(&self, seed: &AdminSeed) -> Result<bool, String> {
        let _inner = self.lock_inner();
        if self.load_admin_record()?.is_some() {
            return Ok(false);
        }
        let Some(username) = seed
            .username
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Ok(false);
        };
        if username.chars().count() > MAX_USERNAME_CHARS {
            log::warn!("Skipping admin environment seed: username is longer than {MAX_USERNAME_CHARS} characters");
            return Ok(false);
        }
        let password_hash = match seed
            .password_hash
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(raw_hash) => {
                let normalized = normalize_password_hash(raw_hash);
                if !is_valid_bcrypt_hash(&normalized) {
                    log::warn!(
                        "Skipping admin environment seed: AI_TOOLBOX_ADMIN_PASSWORD_HASH must be a valid bcrypt hash (for example $2b$10$...)"
                    );
                    return Ok(false);
                }
                normalized
            }
            None => match seed
                .password
                .as_deref()
                .filter(|value| !value.is_empty())
            {
                Some(plain) => {
                    if plain.chars().count() < MIN_PASSWORD_CHARS {
                        log::warn!(
                            "Skipping admin environment seed: AI_TOOLBOX_ADMIN_PASSWORD must be at least {MIN_PASSWORD_CHARS} characters"
                        );
                        return Ok(false);
                    }
                    match bcrypt::hash(plain, BCRYPT_COST) {
                        Ok(hash) => hash,
                        Err(error) => {
                            log::error!("Failed to hash AI_TOOLBOX_ADMIN_PASSWORD: {error}");
                            return Ok(false);
                        }
                    }
                }
                None => return Ok(false),
            },
        };
        let now = now_rfc3339();
        let record = AdminRecord {
            username: username.to_string(),
            password_hash,
            created_at: now.clone(),
            updated_at: now,
        };
        self.save_admin_record(&record)?;
        log::info!("Seeded panel admin account from environment variables");
        Ok(true)
    }

    pub fn is_initialized(&self) -> Result<bool, String> {
        Ok(self.load_admin_record()?.is_some())
    }

    pub fn panel_status(&self, headers: &HeaderMap) -> Result<PanelStatus, String> {
        let Some(admin) = self.load_admin_record()? else {
            return Ok(PanelStatus {
                initialized: false,
                authenticated: false,
                username: None,
            });
        };
        let authenticated = self.authenticate_headers(headers).is_some();
        Ok(PanelStatus {
            initialized: true,
            authenticated,
            username: authenticated.then_some(admin.username),
        })
    }

    pub fn setup_admin(&self, username: &str, password: &str) -> Result<SetupOutcome, String> {
        let mut inner = self.lock_inner();
        if self.load_admin_record()?.is_some() {
            return Ok(SetupOutcome::AlreadyInitialized);
        }
        let username = username.trim();
        if username.is_empty() {
            return Ok(SetupOutcome::InvalidInput(
                "Username is required".to_string(),
            ));
        }
        if username.chars().count() > MAX_USERNAME_CHARS {
            return Ok(SetupOutcome::InvalidInput(format!(
                "Username must be at most {MAX_USERNAME_CHARS} characters"
            )));
        }
        if password.chars().count() < 8 {
            return Ok(SetupOutcome::InvalidInput(
                "Password must be at least 8 characters".to_string(),
            ));
        }
        let password_hash = bcrypt::hash(password, BCRYPT_COST)
            .map_err(|error| format!("Failed to hash password: {error}"))?;
        let now = now_unix_secs();
        let now_text = now_rfc3339();
        let record = AdminRecord {
            username: username.to_string(),
            password_hash,
            created_at: now_text.clone(),
            updated_at: now_text,
        };
        self.save_admin_record(&record)?;
        let session = self.issue_session_locked(&mut inner, username, now)?;
        Ok(SetupOutcome::Issued(session))
    }

    pub fn login(
        &self,
        client_ip: IpAddr,
        username: &str,
        password: &str,
    ) -> Result<LoginOutcome, String> {
        self.login_at(client_ip, username, password, now_unix_secs())
    }

    pub(crate) fn login_at(
        &self,
        client_ip: IpAddr,
        username: &str,
        password: &str,
        now: u64,
    ) -> Result<LoginOutcome, String> {
        let ip = normalize_ip(client_ip);
        if let Some(retry_after_secs) = self.lockout_retry_after(ip, now) {
            return Ok(LoginOutcome::Locked { retry_after_secs });
        }
        let Some(admin) = self.load_admin_record()? else {
            return Ok(LoginOutcome::NotInitialized);
        };
        let username_trimmed = username.trim();
        let username_matches = !username_trimmed.is_empty() && username_trimmed == admin.username;
        let password_matches = if username_matches {
            bcrypt::verify(password, &admin.password_hash).unwrap_or(false)
        } else {
            // Spend the same bcrypt work for unknown usernames so login
            // timing does not reveal whether an account exists.
            let _ = bcrypt::verify(password, dummy_password_hash());
            false
        };
        if !password_matches {
            self.record_login_failure(ip, now);
            return Ok(LoginOutcome::InvalidCredentials);
        }
        let mut inner = self.lock_inner();
        inner.lockouts.remove(&ip);
        let session = self.issue_session_locked(&mut inner, &admin.username, now)?;
        Ok(LoginOutcome::Issued(session))
    }

    fn lockout_retry_after(&self, ip: IpAddr, now: u64) -> Option<u64> {
        let mut inner = self.lock_inner();
        let entry = inner.lockouts.get(&ip)?;
        let locked_until = entry.locked_until?;
        if now < locked_until {
            Some((locked_until - now).max(1))
        } else {
            inner.lockouts.remove(&ip);
            None
        }
    }

    /// Remaining lockout seconds for an address that is currently locked,
    /// used by HTTP handlers to emit `panel.login_locked` /
    /// `panel.change_password` audit events when the failure threshold is
    /// crossed.
    pub fn active_lockout_retry_after(&self, client_ip: IpAddr) -> Option<u64> {
        self.lockout_retry_after(normalize_ip(client_ip), now_unix_secs())
    }

    fn record_login_failure(&self, ip: IpAddr, now: u64) {
        let mut inner = self.lock_inner();
        let threshold = self.timing.lockout_threshold.max(1);
        let duration = self.timing.lockout_duration_secs;
        let entry = inner.lockouts.entry(ip).or_default();
        if entry.locked_until.is_some_and(|until| until <= now) {
            *entry = LockoutRecord::default();
        }
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure_at = now;
        if entry.failures >= threshold {
            entry.locked_until = Some(now.saturating_add(duration));
        }
        if inner.lockouts.len() > MAX_LOCKOUT_ENTRIES {
            prune_lockouts(&mut inner.lockouts, now, duration, MAX_LOCKOUT_ENTRIES);
        }
    }

    #[cfg(test)]
    pub(crate) fn record_login_failure_for_test(&self, ip: IpAddr, now: u64) {
        self.record_login_failure(normalize_ip(ip), now);
    }

    #[cfg(test)]
    pub(crate) fn lockout_entry_count(&self) -> usize {
        self.lock_inner().lockouts.len()
    }

    fn issue_session_locked(
        &self,
        inner: &mut AuthInner,
        username: &str,
        now: u64,
    ) -> Result<IssuedSession, String> {
        let access_token = random_token_hex(32)?;
        let refresh_token = random_token_hex(48)?;
        let chain_id = uuid::Uuid::new_v4().to_string();
        let mut records = self.load_refresh_records()?;
        records.retain(|record| record.expires_at > now);
        records.push(RefreshTokenRecord {
            hash: sha256_hex(&refresh_token),
            chain_id: chain_id.clone(),
            expires_at: now.saturating_add(self.timing.refresh_ttl_secs),
            rotated_at: None,
            created_at: now,
        });
        self.save_refresh_records(&records)?;
        inner.access_tokens.insert(
            sha256_hex(&access_token),
            AccessRecord {
                username: username.to_string(),
                chain_id,
                expires_at: now.saturating_add(self.timing.access_ttl_secs),
            },
        );
        Ok(IssuedSession {
            username: username.to_string(),
            access_token,
            refresh_token,
        })
    }

    pub fn refresh(&self, refresh_token: &str) -> Result<RefreshOutcome, String> {
        self.refresh_at(refresh_token, now_unix_secs())
    }

    pub(crate) fn refresh_at(
        &self,
        refresh_token: &str,
        now: u64,
    ) -> Result<RefreshOutcome, String> {
        let token = refresh_token.trim();
        if token.is_empty() {
            return Ok(RefreshOutcome::Invalid);
        }
        let Some(admin) = self.load_admin_record()? else {
            return Ok(RefreshOutcome::NotInitialized);
        };
        let mut inner = self.lock_inner();
        let mut records = self.load_refresh_records()?;
        records.retain(|record| record.expires_at > now);
        let token_hash = sha256_hex(token);
        let Some(index) = records
            .iter()
            .position(|record| record.hash == token_hash)
        else {
            self.save_refresh_records(&records)?;
            return Ok(RefreshOutcome::Invalid);
        };
        let chain_id = records[index].chain_id.clone();
        match records[index].rotated_at {
            None => {
                records[index].rotated_at = Some(now);
            }
            Some(rotated_at_secs) => {
                let elapsed = now.saturating_sub(rotated_at_secs);
                if elapsed >= self.timing.rotation_grace_secs {
                    // Replay outside the grace window: revoke every refresh
                    // token and access token in this session chain.
                    let revoked_chain = chain_id.clone();
                    records.retain(|record| record.chain_id != revoked_chain);
                    self.save_refresh_records(&records)?;
                    inner
                        .access_tokens
                        .retain(|_, access| access.chain_id != revoked_chain);
                    return Ok(RefreshOutcome::Replay);
                }
            }
        }
        let new_refresh_token = random_token_hex(48)?;
        records.push(RefreshTokenRecord {
            hash: sha256_hex(&new_refresh_token),
            chain_id: chain_id.clone(),
            expires_at: now.saturating_add(self.timing.refresh_ttl_secs),
            rotated_at: None,
            created_at: now,
        });
        self.save_refresh_records(&records)?;
        let new_access_token = random_token_hex(32)?;
        inner.access_tokens.insert(
            sha256_hex(&new_access_token),
            AccessRecord {
                username: admin.username.clone(),
                chain_id,
                expires_at: now.saturating_add(self.timing.access_ttl_secs),
            },
        );
        Ok(RefreshOutcome::Issued(IssuedSession {
            username: admin.username,
            access_token: new_access_token,
            refresh_token: new_refresh_token,
        }))
    }

    pub fn logout(&self, headers: &HeaderMap) -> Result<(), String> {
        let mut inner = self.lock_inner();
        let mut records = self.load_refresh_records()?;
        let mut revoked_chain_ids: Vec<String> = Vec::new();
        if let Some(refresh_token) = extract_refresh_token(headers) {
            let hash = sha256_hex(&refresh_token);
            if let Some(record) = records.iter().find(|record| record.hash == hash) {
                revoked_chain_ids.push(record.chain_id.clone());
            }
        }
        for access_token in collect_access_tokens(headers) {
            let hash = sha256_hex(&access_token);
            if let Some(access) = inner.access_tokens.get(&hash) {
                if !revoked_chain_ids.contains(&access.chain_id) {
                    revoked_chain_ids.push(access.chain_id.clone());
                }
            }
            inner.access_tokens.remove(&hash);
        }
        if !revoked_chain_ids.is_empty() {
            let record_count_before = records.len();
            records.retain(|record| !revoked_chain_ids.contains(&record.chain_id));
            if records.len() != record_count_before {
                self.save_refresh_records(&records)?;
            }
            inner
                .access_tokens
                .retain(|_, access| !revoked_chain_ids.contains(&access.chain_id));
        }
        Ok(())
    }

    pub fn change_password(
        &self,
        client_ip: IpAddr,
        session: &AuthenticatedSession,
        current_password: &str,
        new_password: &str,
    ) -> Result<ChangePasswordOutcome, String> {
        self.change_password_at(client_ip, session, current_password, new_password, now_unix_secs())
    }

    pub(crate) fn change_password_at(
        &self,
        client_ip: IpAddr,
        session: &AuthenticatedSession,
        current_password: &str,
        new_password: &str,
        now: u64,
    ) -> Result<ChangePasswordOutcome, String> {
        let ip = normalize_ip(client_ip);
        if let Some(retry_after_secs) = self.lockout_retry_after(ip, now) {
            return Ok(ChangePasswordOutcome::Locked { retry_after_secs });
        }
        let Some(admin) = self.load_admin_record()? else {
            return Ok(ChangePasswordOutcome::NotInitialized);
        };
        if current_password.is_empty() {
            return Ok(ChangePasswordOutcome::InvalidInput(
                "Current password is required".to_string(),
            ));
        }
        if new_password.chars().count() < MIN_PASSWORD_CHARS {
            return Ok(ChangePasswordOutcome::InvalidInput(
                "New password must be at least 8 characters".to_string(),
            ));
        }
        if !bcrypt::verify(current_password, &admin.password_hash).unwrap_or(false) {
            self.record_login_failure(ip, now);
            return Ok(ChangePasswordOutcome::InvalidCurrentPassword);
        }
        let new_hash = bcrypt::hash(new_password, BCRYPT_COST)
            .map_err(|error| format!("Failed to hash password: {error}"))?;
        let now_text = now_rfc3339();
        let updated = AdminRecord {
            username: admin.username,
            password_hash: new_hash,
            created_at: if admin.created_at.is_empty() {
                now_text.clone()
            } else {
                admin.created_at
            },
            updated_at: now_text,
        };
        self.save_admin_record(&updated)?;
        // Keep the caller's session chain and revoke every other chain.
        let mut inner = self.lock_inner();
        inner.lockouts.remove(&ip);
        let records = self.load_refresh_records()?;
        let retained: Vec<RefreshTokenRecord> = records
            .into_iter()
            .filter(|record| record.chain_id == session.chain_id)
            .collect();
        self.save_refresh_records(&retained)?;
        inner
            .access_tokens
            .retain(|_, access| access.chain_id == session.chain_id);
        Ok(ChangePasswordOutcome::Changed)
    }

    pub fn authenticate_headers(&self, headers: &HeaderMap) -> Option<AuthenticatedSession> {
        let now = now_unix_secs();
        let candidates = collect_access_tokens(headers);
        if candidates.is_empty() {
            return None;
        }
        let mut inner = self.lock_inner();
        inner.access_tokens.retain(|_, record| record.expires_at > now);
        for candidate in candidates {
            let token_hash = sha256_hex(&candidate);
            if let Some(record) = inner.access_tokens.get(&token_hash) {
                if record.expires_at > now {
                    return Some(AuthenticatedSession {
                        username: record.username.clone(),
                        token_hash,
                        chain_id: record.chain_id.clone(),
                    });
                }
            }
        }
        None
    }
}

fn parse_admin_record(value: Value) -> Result<AdminRecord, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "Panel admin record must be a JSON object".to_string())?;
    let username = object
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Panel admin record is missing username".to_string())?
        .to_string();
    let password_hash = object
        .get("passwordHash")
        .or_else(|| object.get("password_hash"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Panel admin record is missing passwordHash".to_string())?
        .to_string();
    let created_at = object
        .get("createdAt")
        .or_else(|| object.get("created_at"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let updated_at = object
        .get("updatedAt")
        .or_else(|| object.get("updated_at"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Ok(AdminRecord {
        username,
        password_hash,
        created_at,
        updated_at,
    })
}

fn normalize_password_hash(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, hash)) = trimmed.split_once(':') {
        if hash.starts_with("$2") {
            return hash.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn is_valid_bcrypt_hash(hash: &str) -> bool {
    if !(hash.starts_with("$2a$") || hash.starts_with("$2b$") || hash.starts_with("$2y$")) {
        return false;
    }
    matches!(bcrypt::verify("", hash), Ok(_))
}

fn dummy_password_hash() -> &'static str {
    static DUMMY_HASH: OnceLock<String> = OnceLock::new();
    DUMMY_HASH
        .get_or_init(|| {
            bcrypt::hash("ai-toolbox-dummy-password", BCRYPT_COST).unwrap_or_default()
        })
        .as_str()
}

/// Keep the in-memory lockout table bounded: drop expired records first, then
/// evict the oldest unlocked entries when the table is still over capacity.
fn prune_lockouts(
    lockouts: &mut HashMap<IpAddr, LockoutRecord>,
    now: u64,
    lockout_duration_secs: u64,
    max_entries: usize,
) {
    lockouts.retain(|_, record| {
        record
            .locked_until
            .is_some_and(|until| until > now)
            || now.saturating_sub(record.last_failure_at) < lockout_duration_secs
    });
    if lockouts.len() <= max_entries {
        return;
    }
    let mut candidates: Vec<(IpAddr, u64, bool)> = lockouts
        .iter()
        .map(|(ip, record)| {
            (
                *ip,
                record.last_failure_at,
                record.locked_until.is_some_and(|until| until > now),
            )
        })
        .collect();
    candidates.sort_by_key(|(_, last_failure_at, locked)| (*locked, *last_failure_at));
    let excess = lockouts.len().saturating_sub(max_entries);
    for (ip, _, _) in candidates.into_iter().take(excess) {
        lockouts.remove(&ip);
    }
}

fn random_token_hex(num_bytes: usize) -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = vec![0u8; num_bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Failed to generate random token".to_string())?;
    Ok(hex::encode(bytes))
}

fn sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Every value of the `ai-toolbox-panel` cookie across all `Cookie` headers.
fn panel_cookie_values(headers: &HeaderMap) -> Vec<String> {
    let mut values = Vec::new();
    for header in headers.get_all(http::header::COOKIE).iter() {
        let Ok(raw) = header.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            let Some((name, value)) = part.trim().split_once('=') else {
                continue;
            };
            if name.trim() != PANEL_COOKIE_NAME {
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

pub fn extract_access_token(headers: &HeaderMap) -> Option<String> {
    collect_access_tokens(headers).into_iter().next()
}

fn collect_access_tokens(headers: &HeaderMap) -> Vec<String> {
    let mut tokens = Vec::new();
    for cookie_value in panel_cookie_values(headers) {
        let access = cookie_value
            .split_once('.')
            .map(|(access, _)| access.to_string())
            .unwrap_or(cookie_value);
        if !access.is_empty() && !tokens.contains(&access) {
            tokens.push(access);
        }
    }
    if let Some(header_token) = headers
        .get(ACCESS_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !tokens.iter().any(|token| token == header_token) {
            tokens.push(header_token.to_string());
        }
    }
    if let Some(bearer) = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !tokens.iter().any(|token| token == bearer) {
            tokens.push(bearer.to_string());
        }
    }
    tokens
}

pub fn extract_refresh_token(headers: &HeaderMap) -> Option<String> {
    for cookie_value in panel_cookie_values(headers) {
        if let Some((_, refresh)) = cookie_value.split_once('.') {
            let refresh = refresh.trim();
            if !refresh.is_empty() {
                return Some(refresh.to_string());
            }
        }
    }
    headers
        .get(REFRESH_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

pub fn build_session_cookie(access_token: &str, refresh_token: &str, secure: bool) -> String {
    let secure_suffix = if secure { "; Secure" } else { "" };
    format!(
        "{PANEL_COOKIE_NAME}={access_token}.{refresh_token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={REFRESH_TTL_SECS}{secure_suffix}"
    )
}

pub fn build_clear_cookie(secure: bool) -> String {
    let secure_suffix = if secure { "; Secure" } else { "" };
    format!(
        "{PANEL_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{secure_suffix}"
    )
}
