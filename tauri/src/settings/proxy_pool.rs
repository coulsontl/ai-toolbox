//! Named proxy pool persistence and proxy selection normalization.
//!
//! The pool lives in the SQLite `settings` table under its own record id
//! (`proxy_pool`), so no schema migration is required. Legacy single-proxy
//! configurations (`proxy_mode = "custom"` + `proxy_url`) are migrated on the
//! first read into a `"Default Proxy"` profile.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::helpers::{db_get, db_patch_fields, db_put};
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;

/// Record id of the proxy pool in the `settings` table.
pub const PROXY_POOL_SETTINGS_ID: &str = "proxy_pool";
/// Record id of the application settings row in the `settings` table.
const APP_SETTINGS_ID: &str = "app";
/// Default target used when testing a proxy profile.
pub const DEFAULT_PROXY_TEST_URL: &str = "https://www.google.com/generate_204";
/// Name given to the profile created from a legacy `proxy_url`.
pub const LEGACY_DEFAULT_PROXY_NAME: &str = "Default Proxy";

fn default_true() -> bool {
    true
}

fn default_proxy_selection_mode() -> String {
    "inherit".to_string()
}

/// Result of the last connectivity test performed on a proxy profile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyTestResult {
    pub ok: bool,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
    pub tested_at: String,
}

/// One named proxy endpoint stored in the pool.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyProfile {
    pub id: String,
    pub name: String,
    /// `"http" | "https" | "socks5"`
    pub protocol: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub last_test: Option<ProxyTestResult>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

impl ProxyProfile {
    /// Assemble the canonical proxy URL for this profile.
    ///
    /// Credentials are percent-encoded and IPv6 hosts are bracketed so the URL
    /// can be handed directly to reqwest and the local HTTP bridge.
    pub fn to_url(&self) -> String {
        let protocol = self.protocol.trim().to_ascii_lowercase();
        let raw_host = self.host.trim();
        let host = if raw_host.contains(':') && !raw_host.starts_with('[') {
            format!("[{raw_host}]")
        } else {
            raw_host.to_string()
        };
        let mut url = format!("{protocol}://");
        if let Some(username) = self.username.as_deref().filter(|value| !value.is_empty()) {
            url.push_str(&percent_encode_userinfo(username));
            if let Some(password) = self.password.as_deref() {
                url.push(':');
                url.push_str(&percent_encode_userinfo(password));
            }
            url.push('@');
        }
        url.push_str(&host);
        url.push(':');
        url.push_str(&self.port.to_string());
        url
    }
}

/// Snapshot returned to the settings page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPoolSnapshot {
    pub profiles: Vec<ProxyProfile>,
    pub test_url: String,
    pub default_test_url: String,
}

/// Create / update payload for one proxy profile.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveProxyProfileInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub protocol: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Per-channel / per-account proxy selection stored alongside channels and
/// plugin accounts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxySelection {
    /// "inherit" | "system" | "direct" | "profile"
    #[serde(default = "default_proxy_selection_mode")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_id: Option<String>,
}

impl ProxySelection {
    pub fn inherit() -> Self {
        Self {
            mode: "inherit".to_string(),
            proxy_id: None,
        }
    }

    pub fn direct() -> Self {
        Self {
            mode: "direct".to_string(),
            proxy_id: None,
        }
    }

    pub fn system() -> Self {
        Self {
            mode: "system".to_string(),
            proxy_id: None,
        }
    }

    pub fn profile(proxy_id: impl Into<String>) -> Self {
        Self {
            mode: "profile".to_string(),
            proxy_id: Some(proxy_id.into()),
        }
    }

    pub fn references_profile(&self, profile_id: &str) -> bool {
        self.mode.trim().eq_ignore_ascii_case("profile")
            && self.proxy_id.as_deref().map(str::trim) == Some(profile_id.trim())
    }
}

/// Normalize one stored proxy selection.
///
/// `None` and `"inherit"` collapse to `None` so defaults are never persisted;
/// `"system"` and `"direct"` drop any stray profile id; `"profile"` requires a
/// non-empty id.
pub fn normalize_proxy_selection(
    selection: Option<ProxySelection>,
) -> Result<Option<ProxySelection>, String> {
    let Some(selection) = selection else {
        return Ok(None);
    };
    let mode = selection.mode.trim().to_ascii_lowercase();
    if mode.is_empty() || mode == "inherit" {
        return Ok(None);
    }
    match mode.as_str() {
        "system" => Ok(Some(ProxySelection {
            mode: "system".to_string(),
            proxy_id: None,
        })),
        "direct" => Ok(Some(ProxySelection {
            mode: "direct".to_string(),
            proxy_id: None,
        })),
        "profile" => {
            let proxy_id = selection
                .proxy_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| "Proxy selection mode 'profile' requires a proxy id".to_string())?;
            Ok(Some(ProxySelection {
                mode: "profile".to_string(),
                proxy_id: Some(proxy_id.to_string()),
            }))
        }
        other => Err(format!("Invalid proxy selection mode '{other}'")),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StoredProxyPool {
    profiles: Vec<ProxyProfile>,
    test_url: String,
}

impl StoredProxyPool {
    fn snapshot(&self) -> ProxyPoolSnapshot {
        ProxyPoolSnapshot {
            profiles: self.profiles.clone(),
            test_url: effective_test_url(&self.test_url),
            default_test_url: DEFAULT_PROXY_TEST_URL.to_string(),
        }
    }
}

fn effective_test_url(stored: &str) -> String {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        DEFAULT_PROXY_TEST_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn read_pool_value(conn: &Connection) -> Result<Option<StoredProxyPool>, String> {
    let Some(value) = db_get(conn, DbTable::Settings, PROXY_POOL_SETTINGS_ID)? else {
        return Ok(None);
    };
    let pool = serde_json::from_value::<StoredProxyPool>(value).map_err(|error| {
        log::error!("Failed to parse stored proxy pool JSON: {error}");
        format!("Failed to parse stored proxy pool JSON: {error}")
    })?;
    Ok(Some(pool))
}

fn write_pool_value(conn: &Connection, pool: &StoredProxyPool) -> Result<(), String> {
    let value = serde_json::to_value(pool)
        .map_err(|error| format!("Failed to serialize proxy pool: {error}"))?;
    db_put(conn, DbTable::Settings, PROXY_POOL_SETTINGS_ID, &value)
}

/// Read the proxy pool through an open connection, migrating a legacy
/// single-proxy configuration on first access.
fn load_or_migrate_pool_from_conn(conn: &Connection) -> Result<StoredProxyPool, String> {
    if let Some(pool) = read_pool_value(conn)? {
        return Ok(pool);
    }
    let mut pool = StoredProxyPool::default();
    if let Some(app) = db_get(conn, DbTable::Settings, APP_SETTINGS_ID)? {
        let proxy_mode = app
            .get("proxy_mode")
            .and_then(Value::as_str)
            .unwrap_or("system");
        let proxy_url = app
            .get("proxy_url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if proxy_mode == "custom" && !proxy_url.trim().is_empty() {
            if let Some(profile) = parse_legacy_proxy_profile(proxy_url.trim()) {
                let profile_id = profile.id.clone();
                pool.profiles.push(profile);
                db_patch_fields(
                    conn,
                    DbTable::Settings,
                    APP_SETTINGS_ID,
                    &[
                        ("active_proxy_id", Value::String(profile_id)),
                        // The active profile is now authoritative; clearing the
                        // legacy URL prevents silent fallback when it is later
                        // disabled or deleted.
                        ("proxy_url", Value::String(String::new())),
                    ],
                )?;
            }
        }
    }
    write_pool_value(conn, &pool)?;
    Ok(pool)
}

fn normalize_protocol(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "http" => Ok("http"),
        "https" => Ok("https"),
        "socks5" | "socks5h" => Ok("socks5"),
        other => Err(format!(
            "Invalid proxy protocol '{other}': expected http, https or socks5"
        )),
    }
}

fn normalize_host(raw: &str) -> Result<String, String> {
    let host = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    if host.is_empty() {
        return Err("Proxy host cannot be empty".to_string());
    }
    if host.chars().any(char::is_whitespace) {
        return Err("Proxy host cannot contain whitespace".to_string());
    }
    Ok(host.to_string())
}

fn normalize_optional_secret(value: Option<&str>, trim: bool) -> Option<String> {
    let raw = value?;
    if raw.is_empty() {
        return None;
    }
    let normalized = if trim { raw.trim() } else { raw };
    (!normalized.is_empty()).then(|| normalized.to_string())
}

fn validate_profile_fields(
    protocol: &str,
    host: &str,
    port: u16,
) -> Result<(&'static str, String), String> {
    let protocol = normalize_protocol(protocol)?;
    let host = normalize_host(host)?;
    if port == 0 {
        return Err("Proxy port must be between 1 and 65535".to_string());
    }
    Ok((protocol, host))
}

fn profile_from_input(
    input: &SaveProxyProfileInput,
    existing: Option<&ProxyProfile>,
) -> Result<ProxyProfile, String> {
    let (protocol, host) = validate_profile_fields(&input.protocol, &input.host, input.port)?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err("Proxy profile name cannot be empty".to_string());
    }
    let now = now_rfc3339();
    let username = normalize_optional_secret(input.username.as_deref(), true);
    let password = if username.is_some() {
        normalize_optional_secret(input.password.as_deref(), false)
    } else {
        None
    };
    match existing {
        Some(existing) => {
            let endpoint_changed = protocol != existing.protocol.as_str()
                || host != existing.host
                || input.port != existing.port
                || username != existing.username
                || password != existing.password;
            Ok(ProxyProfile {
                id: existing.id.clone(),
                name: name.to_string(),
                protocol: protocol.to_string(),
                host,
                port: input.port,
                username,
                password,
                enabled: input.enabled.unwrap_or(existing.enabled),
                last_test: if endpoint_changed {
                    None
                } else {
                    existing.last_test.clone()
                },
                created_at: existing.created_at.clone(),
                updated_at: now,
            })
        }
        None => Ok(ProxyProfile {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            protocol: protocol.to_string(),
            host,
            port: input.port,
            username,
            password,
            enabled: input.enabled.unwrap_or(true),
            last_test: None,
            created_at: now.clone(),
            updated_at: now,
        }),
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = (bytes[index + 1] as char).to_digit(16);
            let low = (bytes[index + 2] as char).to_digit(16);
            if let (Some(high), Some(low)) = (high, low) {
                decoded.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn percent_encode_userinfo(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{:02X}", byte));
        }
    }
    encoded
}

fn parse_legacy_proxy_profile(raw_url: &str) -> Option<ProxyProfile> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    let parsed = url::Url::parse(&normalized).ok()?;
    let protocol = match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" => "http",
        "https" => "https",
        "socks5" | "socks5h" => "socks5",
        _ => return None,
    };
    let host = parsed
        .host_str()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .to_string();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port().unwrap_or(match protocol {
        "https" => 443,
        "socks5" => 1080,
        _ => 80,
    });
    if port == 0 {
        return None;
    }
    let username = {
        let raw = percent_decode(parsed.username());
        (!raw.is_empty()).then_some(raw)
    };
    let password = if username.is_some() {
        parsed.password().map(percent_decode)
    } else {
        None
    };
    let now = now_rfc3339();
    Some(ProxyProfile {
        id: uuid::Uuid::new_v4().to_string(),
        name: LEGACY_DEFAULT_PROXY_NAME.to_string(),
        protocol: protocol.to_string(),
        host,
        port,
        username,
        password,
        enabled: true,
        last_test: None,
        created_at: now.clone(),
        updated_at: now,
    })
}

/// Read the proxy pool snapshot (migrating legacy settings on first access).
pub fn list_proxy_profiles(db: &SqliteDbState) -> Result<ProxyPoolSnapshot, String> {
    let pool = db.with_conn(load_or_migrate_pool_from_conn)?;
    Ok(pool.snapshot())
}

/// Look up one profile by id without persisting anything.
pub fn find_proxy_profile_by_id(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<ProxyProfile>, String> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let pool = db.with_conn(load_or_migrate_pool_from_conn)?;
    Ok(pool.profiles.into_iter().find(|profile| profile.id == id))
}

/// Create a new proxy profile or update an existing one (when `input.id` is
/// set). Returns the saved profile.
pub fn save_proxy_profile(
    db: &SqliteDbState,
    input: SaveProxyProfileInput,
) -> Result<ProxyProfile, String> {
    db.with_conn(|conn| {
        let mut pool = load_or_migrate_pool_from_conn(conn)?;
        let requested_id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        let saved = if let Some(id) = requested_id.as_deref() {
            let existing = pool
                .profiles
                .iter()
                .find(|profile| profile.id == id)
                .ok_or_else(|| format!("Proxy profile '{id}' was not found"))?;
            profile_from_input(&input, Some(existing))?
        } else {
            profile_from_input(&input, None)?
        };
        if let Some(existing) = pool
            .profiles
            .iter_mut()
            .find(|profile| profile.id == saved.id)
        {
            *existing = saved.clone();
        } else {
            pool.profiles.push(saved.clone());
        }
        write_pool_value(conn, &pool)?;
        Ok(saved)
    })
}

/// Delete one profile and return the updated snapshot.
pub fn delete_proxy_profile(db: &SqliteDbState, id: &str) -> Result<ProxyPoolSnapshot, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Proxy profile id cannot be empty".to_string());
    }
    db.with_conn(|conn| {
        let mut pool = load_or_migrate_pool_from_conn(conn)?;
        let before = pool.profiles.len();
        pool.profiles.retain(|profile| profile.id != id);
        if pool.profiles.len() == before {
            return Err(format!("Proxy profile '{id}' was not found"));
        }
        write_pool_value(conn, &pool)?;
        let settings = crate::settings::store::load_settings_from_sqlite_conn(conn)?;
        if settings.proxy_mode == "custom"
            && settings.active_proxy_id.as_deref().map(str::trim) == Some(id)
        {
            db_patch_fields(
                conn,
                DbTable::Settings,
                APP_SETTINGS_ID,
                &[
                    ("proxy_mode", Value::String("system".to_string())),
                    ("active_proxy_id", Value::Null),
                    ("proxy_url", Value::String(String::new())),
                ],
            )?;
        }
        Ok(pool.snapshot())
    })
}

/// Enable or disable one profile and return the updated profile.
pub fn toggle_proxy_profile(
    db: &SqliteDbState,
    id: &str,
    enabled: bool,
) -> Result<ProxyProfile, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Proxy profile id cannot be empty".to_string());
    }
    db.with_conn(|conn| {
        let mut pool = load_or_migrate_pool_from_conn(conn)?;
        let profile = pool
            .profiles
            .iter_mut()
            .find(|profile| profile.id == id)
            .ok_or_else(|| format!("Proxy profile '{id}' was not found"))?;
        profile.enabled = enabled;
        profile.updated_at = now_rfc3339();
        let updated = profile.clone();
        write_pool_value(conn, &pool)?;
        Ok(updated)
    })
}

/// Store the test result on one profile and return the updated profile.
pub fn record_proxy_profile_test_result(
    db: &SqliteDbState,
    id: &str,
    result: ProxyTestResult,
) -> Result<ProxyProfile, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Proxy profile id cannot be empty".to_string());
    }
    db.with_conn(|conn| {
        let mut pool = load_or_migrate_pool_from_conn(conn)?;
        let profile = pool
            .profiles
            .iter_mut()
            .find(|profile| profile.id == id)
            .ok_or_else(|| format!("Proxy profile '{id}' was not found"))?;
        profile.last_test = Some(result);
        let updated = profile.clone();
        write_pool_value(conn, &pool)?;
        Ok(updated)
    })
}

/// Persist the test target URL. An empty string resets to the default.
pub fn save_proxy_test_url(db: &SqliteDbState, test_url: &str) -> Result<String, String> {
    let trimmed = test_url.trim();
    if !trimmed.is_empty() {
        let parsed = url::Url::parse(trimmed)
            .map_err(|error| format!("Invalid proxy test URL: {error}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("Proxy test URL must start with http:// or https://".to_string());
        }
        if parsed.host_str().unwrap_or_default().trim().is_empty() {
            return Err("Proxy test URL must include a host".to_string());
        }
    }
    db.with_conn(|conn| {
        let mut pool = load_or_migrate_pool_from_conn(conn)?;
        pool.test_url = trimmed.to_string();
        write_pool_value(conn, &pool)?;
        Ok(effective_test_url(&pool.test_url))
    })
}

/// Effective test URL (`DEFAULT_PROXY_TEST_URL` when not customized).
pub fn proxy_test_url(db: &SqliteDbState) -> Result<String, String> {
    let pool = db.with_conn(load_or_migrate_pool_from_conn)?;
    Ok(effective_test_url(&pool.test_url))
}

/// Build a transient profile from a save draft without persisting it.
pub fn draft_profile_from_input(input: &SaveProxyProfileInput) -> Result<ProxyProfile, String> {
    profile_from_input(
        input,
        Some(&ProxyProfile {
            id: input
                .id
                .clone()
                .unwrap_or_else(|| "draft".to_string()),
            name: String::new(),
            protocol: String::new(),
            host: String::new(),
            port: 0,
            username: None,
            password: None,
            enabled: true,
            last_test: None,
            created_at: String::new(),
            updated_at: String::new(),
        }),
    )
}

/// Names of every place that references the given proxy profile.
pub fn get_proxy_profile_references(
    db: &SqliteDbState,
    profile_id: &str,
) -> Result<Vec<String>, String> {
    let profile_id = profile_id.trim();
    if profile_id.is_empty() {
        return Ok(Vec::new());
    }
    let mut references = Vec::new();
    let settings = crate::settings::store::load_settings_from_sqlite_state(db)?;
    if settings.proxy_mode == "custom"
        && settings.active_proxy_id.as_deref().map(str::trim) == Some(profile_id)
    {
        references.push("Global settings".to_string());
    }
    for record in crate::plugins::custom_channels::list_custom_channel_records(db)? {
        if record
            .proxy
            .as_ref()
            .is_some_and(|selection| selection.references_profile(profile_id))
        {
            let label = record.name.trim();
            references.push(if label.is_empty() {
                record.id.clone()
            } else {
                label.to_string()
            });
        }
    }
    let plugin_settings = crate::plugins::store::get_plugin_settings(db)?;
    let mut provider_ids: Vec<&String> = plugin_settings.provider_proxies.keys().collect();
    provider_ids.sort();
    for provider_id in provider_ids {
        if plugin_settings
            .provider_proxies
            .get(provider_id)
            .is_some_and(|selection| selection.references_profile(profile_id))
        {
            references.push(provider_id.clone());
        }
    }
    for meta in crate::plugins::store::list_account_metas(db)? {
        if meta
            .proxy
            .as_ref()
            .is_some_and(|selection| selection.references_profile(profile_id))
        {
            let provider = crate::plugins::store::provider_id_for_meta(&meta);
            if provider.trim().is_empty() {
                references.push(meta.id.clone());
            } else {
                references.push(format!("{} / {}", provider, meta.id));
            }
        }
    }
    for task in crate::plugins::tasks::store::list_task_records(db)? {
        if task
            .proxy_selection
            .as_ref()
            .is_some_and(|selection| selection.references_profile(profile_id))
        {
            let label = task.name.trim();
            references.push(if label.is_empty() {
                task.id.clone()
            } else {
                label.to_string()
            });
        }
    }
    Ok(references)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::adapter;
    use crate::settings::store::{
        load_settings_from_sqlite_state, save_settings_to_sqlite_state,
    };
    use crate::settings::types::AppSettings;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn draft_input(name: &str, protocol: &str, host: &str, port: u16) -> SaveProxyProfileInput {
        SaveProxyProfileInput {
            id: None,
            name: name.to_string(),
            protocol: protocol.to_string(),
            host: host.to_string(),
            port,
            username: None,
            password: None,
            enabled: None,
        }
    }

    #[test]
    fn profile_url_encodes_credentials_and_brackets_ipv6() {
        let profile = ProxyProfile {
            id: "p1".to_string(),
            name: "Test".to_string(),
            protocol: "socks5".to_string(),
            host: "::1".to_string(),
            port: 1080,
            username: Some("user name".to_string()),
            password: Some("p@ss:word".to_string()),
            enabled: true,
            last_test: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(
            profile.to_url(),
            "socks5://user%20name:p%40ss%3Aword@[::1]:1080"
        );
        let plain = ProxyProfile {
            username: None,
            password: None,
            host: "proxy.example.test".to_string(),
            protocol: "http".to_string(),
            port: 8080,
            ..profile
        };
        assert_eq!(plain.to_url(), "http://proxy.example.test:8080");
    }

    #[test]
    fn normalize_proxy_selection_rules() {
        assert_eq!(normalize_proxy_selection(None).unwrap(), None);
        assert_eq!(
            normalize_proxy_selection(Some(ProxySelection::inherit())).unwrap(),
            None
        );
        assert_eq!(
            normalize_proxy_selection(Some(ProxySelection {
                mode: "system".to_string(),
                proxy_id: Some("stray".to_string()),
            }))
            .unwrap(),
            Some(ProxySelection::system())
        );
        assert_eq!(
            normalize_proxy_selection(Some(ProxySelection::direct())).unwrap(),
            Some(ProxySelection::direct())
        );
        assert_eq!(
            normalize_proxy_selection(Some(ProxySelection::profile("  p1 "))).unwrap(),
            Some(ProxySelection {
                mode: "profile".to_string(),
                proxy_id: Some("p1".to_string())
            })
        );
        assert!(normalize_proxy_selection(Some(ProxySelection {
            mode: "profile".to_string(),
            proxy_id: None
        }))
        .is_err());
        assert!(normalize_proxy_selection(Some(ProxySelection {
            mode: "bogus".to_string(),
            proxy_id: None
        }))
        .is_err());
    }

    #[test]
    fn legacy_custom_proxy_url_migrates_to_default_profile_once() {
        let db = test_db();
        let mut settings = AppSettings::default();
        settings.proxy_mode = "custom".to_string();
        settings.proxy_url = "http://alice:s3cret@proxy.example.test:8080".to_string();
        save_settings_to_sqlite_state(&db, &settings).unwrap();

        let snapshot = list_proxy_profiles(&db).unwrap();
        assert_eq!(snapshot.profiles.len(), 1);
        let profile = &snapshot.profiles[0];
        assert_eq!(profile.name, LEGACY_DEFAULT_PROXY_NAME);
        assert_eq!(profile.protocol, "http");
        assert_eq!(profile.host, "proxy.example.test");
        assert_eq!(profile.port, 8080);
        assert_eq!(profile.username.as_deref(), Some("alice"));
        assert_eq!(profile.password.as_deref(), Some("s3cret"));
        assert!(profile.enabled);
        assert_eq!(snapshot.default_test_url, DEFAULT_PROXY_TEST_URL);
        assert_eq!(snapshot.test_url, DEFAULT_PROXY_TEST_URL);

        let migrated = load_settings_from_sqlite_state(&db).unwrap();
        assert_eq!(migrated.active_proxy_id.as_deref(), Some(profile.id.as_str()));
        assert_eq!(migrated.proxy_url, "");

        // A second read must not create another profile.
        let again = list_proxy_profiles(&db).unwrap();
        assert_eq!(again.profiles.len(), 1);
        assert_eq!(again.profiles[0].id, profile.id);
        let raw = db
            .with_conn(|conn| {
                db_get(conn, DbTable::Settings, PROXY_POOL_SETTINGS_ID)
            })
            .unwrap()
            .unwrap();
        assert!(raw.get("profiles").is_some());
    }

    #[test]
    fn adapter_reads_missing_active_proxy_id_as_none() {
        let db = test_db();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::Settings,
                APP_SETTINGS_ID,
                &serde_json::json!({ "theme": "dark", "proxy_mode": "custom", "proxy_url": "http://127.0.0.1:8080" }),
            )
        })
        .unwrap();
        let loaded = load_settings_from_sqlite_state(&db).unwrap();
        assert_eq!(loaded.active_proxy_id, None);
        let converted = adapter::from_db_value(serde_json::json!({}));
        assert_eq!(converted.active_proxy_id, None);
        assert_eq!(AppSettings::default().active_proxy_id, None);
    }

    #[test]
    fn crud_round_trips_and_reports_references() {
        let db = test_db();
        let saved = save_proxy_profile(
            &db,
            SaveProxyProfileInput {
                id: None,
                name: "Office".to_string(),
                protocol: "https".to_string(),
                host: "proxy.office.test".to_string(),
                port: 8443,
                username: Some("bob".to_string()),
                password: Some("pw".to_string()),
                enabled: Some(true),
            },
        )
        .unwrap();
        assert_eq!(saved.name, "Office");
        assert!(!saved.created_at.is_empty());
        assert_eq!(saved.to_url(), "https://bob:pw@proxy.office.test:8443");

        // Update through the returned id.
        let updated = save_proxy_profile(
            &db,
            SaveProxyProfileInput {
                id: Some(saved.id.clone()),
                name: "Office 2".to_string(),
                protocol: "http".to_string(),
                host: "proxy2.office.test".to_string(),
                port: 8080,
                username: None,
                password: None,
                enabled: None,
            },
        )
        .unwrap();
        assert_eq!(updated.id, saved.id);
        assert_eq!(updated.name, "Office 2");
        assert_eq!(updated.created_at, saved.created_at);
        assert_eq!(updated.to_url(), "http://proxy2.office.test:8080");

        // References from global settings, custom channel, plugin provider and account.
        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        settings.proxy_mode = "custom".to_string();
        settings.active_proxy_id = Some(saved.id.clone());
        save_settings_to_sqlite_state(&db, &settings).unwrap();

        let channel = crate::plugins::custom_channels::create_custom_channel(
            &db,
            crate::plugins::custom_channels::CustomChannelCreateInput {
                name: "My Relay".to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://relay.example.test/v1".to_string(),
                api_key: "sk-test".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: vec![],
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: None,
                remark: None,
                proxy: Some(ProxySelection::profile(saved.id.clone())),
                rate_limit: None,
            },
        )
        .unwrap();
        assert_eq!(
            channel.proxy,
            Some(ProxySelection::profile(saved.id.clone()))
        );

        crate::plugins::store::set_provider_proxy(
            &db,
            "demo-provider",
            Some(ProxySelection::profile(saved.id.clone())),
        )
        .unwrap();
        crate::plugins::store::set_account_proxy(
            &db,
            "demo-provider",
            "demo-provider#2",
            Some(ProxySelection::profile(saved.id.clone())),
        )
        .unwrap();

        let references = get_proxy_profile_references(&db, &saved.id).unwrap();
        assert!(references.contains(&"Global settings".to_string()), "{references:?}");
        assert!(references.contains(&"My Relay".to_string()), "{references:?}");
        assert!(references.contains(&"demo-provider".to_string()), "{references:?}");
        assert!(
            references.contains(&"demo-provider / demo-provider#2".to_string()),
            "{references:?}"
        );

        // Scheduled tasks that select the profile are reported by display name.
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::plugins::paths::PluginPaths::new(temp.path());
        crate::plugins::tasks::store::upsert_script(
            &db,
            crate::plugins::tasks::types::TaskScriptRecord {
                id: "demo-script".to_string(),
                name: "Demo script".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        crate::plugins::tasks::store::save_task(
            &db,
            &paths,
            crate::plugins::tasks::types::ScheduledTaskUpsertInput {
                source: crate::plugins::tasks::types::TaskSource::Script,
                script_id: Some("demo-script".to_string()),
                name: "Nightly check-in".to_string(),
                proxy_selection: Some(ProxySelection::profile(saved.id.clone())),
                ..Default::default()
            },
        )
        .unwrap();
        crate::plugins::tasks::store::save_task(
            &db,
            &paths,
            crate::plugins::tasks::types::ScheduledTaskUpsertInput {
                source: crate::plugins::tasks::types::TaskSource::Script,
                script_id: Some("demo-script".to_string()),
                name: "Direct task".to_string(),
                proxy_selection: Some(ProxySelection::direct()),
                ..Default::default()
            },
        )
        .unwrap();
        let references = get_proxy_profile_references(&db, &saved.id).unwrap();
        assert!(
            references.contains(&"Nightly check-in".to_string()),
            "{references:?}"
        );
        assert!(!references.contains(&"Direct task".to_string()), "{references:?}");

        // Toggle and delete.
        let disabled = toggle_proxy_profile(&db, &saved.id, false).unwrap();
        assert!(!disabled.enabled);
        let snapshot = delete_proxy_profile(&db, &saved.id).unwrap();
        assert!(snapshot.profiles.is_empty());
        assert!(delete_proxy_profile(&db, &saved.id).is_err());
    }

    #[test]
    fn test_url_round_trips_and_validates() {
        let db = test_db();
        assert_eq!(save_proxy_test_url(&db, "").unwrap(), DEFAULT_PROXY_TEST_URL);
        let saved =
            save_proxy_test_url(&db, " https://example.test/generate_204 ").unwrap();
        assert_eq!(saved, "https://example.test/generate_204");
        assert_eq!(proxy_test_url(&db).unwrap(), saved);
        assert!(save_proxy_test_url(&db, "ftp://example.test").is_err());
        assert!(save_proxy_test_url(&db, "not a url").is_err());
        assert_eq!(save_proxy_test_url(&db, "").unwrap(), DEFAULT_PROXY_TEST_URL);
    }

    #[test]
    fn draft_profile_requires_valid_fields_but_skips_persistence() {
        let draft = draft_profile_from_input(&SaveProxyProfileInput {
            id: None,
            name: "Draft".to_string(),
            protocol: "socks5".to_string(),
            host: "127.0.0.1".to_string(),
            port: 1080,
            username: None,
            password: None,
            enabled: None,
        })
        .unwrap();
        assert_eq!(draft.to_url(), "socks5://127.0.0.1:1080");
        assert!(draft_profile_from_input(&draft_input("", "http", "127.0.0.1", 80)).is_err());
        assert!(draft_profile_from_input(&draft_input("x", "ftp", "127.0.0.1", 80)).is_err());
        assert!(draft_profile_from_input(&draft_input("x", "http", "127.0.0.1", 0)).is_err());
    }

    #[test]
    fn deleting_active_global_proxy_profile_resets_settings_to_system() {
        let db = test_db();
        let active = save_proxy_profile(
            &db,
            draft_input("Active", "http", "active.proxy.test", 8080),
        )
        .unwrap();
        let other = save_proxy_profile(
            &db,
            draft_input("Other", "http", "other.proxy.test", 8081),
        )
        .unwrap();

        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        settings.proxy_mode = "custom".to_string();
        settings.proxy_url = "http://legacy.proxy.test:3128".to_string();
        settings.active_proxy_id = Some(active.id.clone());
        save_settings_to_sqlite_state(&db, &settings).unwrap();

        // Deleting a different profile keeps the active global selection intact.
        delete_proxy_profile(&db, &other.id).unwrap();
        let unchanged = load_settings_from_sqlite_state(&db).unwrap();
        assert_eq!(unchanged.proxy_mode, "custom");
        assert_eq!(
            unchanged.active_proxy_id.as_deref(),
            Some(active.id.as_str())
        );
        assert_eq!(unchanged.proxy_url, "http://legacy.proxy.test:3128");

        // Deleting the active profile resets global settings instead of leaving
        // `custom` mode pointed at a dangling profile id.
        delete_proxy_profile(&db, &active.id).unwrap();
        let reset = load_settings_from_sqlite_state(&db).unwrap();
        assert_eq!(reset.proxy_mode, "system");
        assert_eq!(reset.active_proxy_id, None);
        assert_eq!(reset.proxy_url, "");
    }

    #[test]
    fn editing_proxy_endpoint_clears_last_test_while_renaming_preserves_it() {
        let db = test_db();
        let saved = save_proxy_profile(
            &db,
            draft_input("Office", "http", "proxy.test", 8080),
        )
        .unwrap();
        let test_result = ProxyTestResult {
            ok: true,
            latency_ms: Some(42),
            error: None,
            tested_at: now_rfc3339(),
        };
        let input_for = |name: &str,
                         protocol: &str,
                         host: &str,
                         port: u16,
                         username: Option<&str>,
                         password: Option<&str>| SaveProxyProfileInput {
            id: Some(saved.id.clone()),
            name: name.to_string(),
            protocol: protocol.to_string(),
            host: host.to_string(),
            port,
            username: username.map(str::to_string),
            password: password.map(str::to_string),
            enabled: None,
        };

        record_proxy_profile_test_result(&db, &saved.id, test_result.clone()).unwrap();
        let renamed = save_proxy_profile(
            &db,
            input_for("Office Renamed", "http", "proxy.test", 8080, None, None),
        )
        .unwrap();
        assert_eq!(renamed.last_test, Some(test_result.clone()));

        record_proxy_profile_test_result(&db, &saved.id, test_result.clone()).unwrap();
        let host_changed = save_proxy_profile(
            &db,
            input_for("Office Renamed", "http", "proxy2.test", 8080, None, None),
        )
        .unwrap();
        assert_eq!(host_changed.last_test, None);

        record_proxy_profile_test_result(&db, &saved.id, test_result.clone()).unwrap();
        let port_changed = save_proxy_profile(
            &db,
            input_for("Office Renamed", "http", "proxy2.test", 9090, None, None),
        )
        .unwrap();
        assert_eq!(port_changed.last_test, None);

        record_proxy_profile_test_result(&db, &saved.id, test_result.clone()).unwrap();
        let credentials_changed = save_proxy_profile(
            &db,
            input_for(
                "Office Renamed",
                "http",
                "proxy2.test",
                9090,
                Some("alice"),
                Some("secret"),
            ),
        )
        .unwrap();
        assert_eq!(credentials_changed.last_test, None);

        record_proxy_profile_test_result(&db, &saved.id, test_result.clone()).unwrap();
        let renamed_again = save_proxy_profile(
            &db,
            input_for(
                "Office Final",
                "http",
                "proxy2.test",
                9090,
                Some("alice"),
                Some("secret"),
            ),
        )
        .unwrap();
        assert_eq!(renamed_again.last_test, Some(test_result));
    }

    #[test]
    fn corrupt_proxy_pool_json_returns_error_instead_of_silent_empty_pool() {
        let db = test_db();
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::Settings,
                PROXY_POOL_SETTINGS_ID,
                &serde_json::json!({ "profiles": "not-an-array" }),
            )
        })
        .unwrap();

        let error = list_proxy_profiles(&db).unwrap_err();
        assert!(
            error.contains("Failed to parse stored proxy pool"),
            "{error}"
        );

        let stored = db
            .with_conn(|conn| db_get(conn, DbTable::Settings, PROXY_POOL_SETTINGS_ID))
            .unwrap()
            .unwrap();
        assert_eq!(stored["profiles"], "not-an-array");
    }
}
