//! In-memory API key table and the gateway authentication hot path.
//!
//! The runtime caches the global switch and every key record. When the switch
//! is off the gateway pays exactly one atomic load and ignores credentials, so
//! existing installations keep their old behavior by default. Enabling the
//! switch, or changing any key, must call [`ApiKeyRuntime::refresh`].

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;

use ring::rand::{SecureRandom, SystemRandom};

use crate::db::SqliteDbState;

use super::ip_filter::IpAllowlist;
use super::store;
use super::types::{ApiKeyAccessScope, API_KEY_PREFIX, API_KEY_RANDOM_LENGTH};

const KEY_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Why a request that must present a key was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeyAuthError {
    /// No key was supplied, the key is unknown, or its record is disabled.
    InvalidOrMissing,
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
}

/// The API key subset of the plugin manager's runtime state.
pub struct ApiKeyRuntime {
    auth_enabled: AtomicBool,
    /// Whether non-local connections are accepted at all.
    allow_remote: AtomicBool,
    /// Global source allowlist for non-local connections. Empty allows any.
    global_allowed_ips: RwLock<IpAllowlist>,
    keys_by_secret: RwLock<HashMap<String, AuthenticatedApiKey>>,
}

impl Default for ApiKeyRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl ApiKeyRuntime {
    pub fn new() -> Self {
        Self {
            auth_enabled: AtomicBool::new(false),
            allow_remote: AtomicBool::new(false),
            global_allowed_ips: RwLock::new(IpAllowlist::default()),
            keys_by_secret: RwLock::new(HashMap::new()),
        }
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
                if let Ok(mut guard) = self.keys_by_secret.write() {
                    *guard = keys;
                }
                if let Ok(mut guard) = self.global_allowed_ips.write() {
                    *guard = global_allowed_ips;
                }
                self.auth_enabled.store(enabled, Ordering::Release);
                self.allow_remote.store(allow_remote, Ordering::Release);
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
        let Ok(guard) = self.keys_by_secret.read() else {
            return Err(ApiKeyAuthError::InvalidOrMissing);
        };
        match guard.get(&secret) {
            Some(key) if key.enabled => Ok(key.clone()),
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
}
