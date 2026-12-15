//! Remote OAuth callback completion via loopback replay.
//!
//! In a Docker/server deployment the user's browser runs on another machine,
//! so a provider redirect to `http://localhost:<port>/...` never reaches the
//! server process. The user can paste the failed callback URL; this module
//! validates it strictly and replays the GET against the loopback OAuth
//! listener that is already waiting inside this process.
//!
//! Validation is deliberately narrow to avoid turning the endpoint into an
//! SSRF primitive:
//! - only `http://localhost:<port>/...` or `http://127.0.0.1:<port>/...`;
//! - no credentials, fragments, backslashes, NULs or `..` path segments;
//! - gateway, control API and other reserved local ports are rejected;
//! - redirects are disabled and the request times out after 15 seconds.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;

const CALLBACK_TIMEOUT_SECS: u64 = 15;
const PENDING_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_CALLBACK_RESPONSE_BYTES: usize = 64 * 1024;

/// One OAuth flow waiting for a loopback callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOAuthCallback {
    pub state: String,
    pub channel: String,
    pub loopback_port: u16,
    pub callback_path: String,
    pub registered_at: Instant,
}

fn pending_registry() -> &'static Mutex<HashMap<String, PendingOAuthCallback>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, PendingOAuthCallback>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn reserved_ports() -> &'static Mutex<HashSet<u16>> {
    static PORTS: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
    PORTS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn lock_registry() -> std::sync::MutexGuard<'static, HashMap<String, PendingOAuthCallback>> {
    pending_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn lock_reserved_ports() -> std::sync::MutexGuard<'static, HashSet<u16>> {
    reserved_ports()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn prune_expired_locked(registry: &mut HashMap<String, PendingOAuthCallback>) {
    registry.retain(|_, entry| entry.registered_at.elapsed() <= PENDING_TTL);
}

/// Process-wide registry of OAuth flows currently waiting for a loopback
/// callback. Shared by the desktop and headless builds.
pub struct OAuthCallbackRegistry;

impl OAuthCallbackRegistry {
    /// Register one pending OAuth flow. Re-registering the same state replaces
    /// the previous entry.
    pub fn register(state: &str, channel: &str, loopback_port: u16, callback_path: &str) {
        let state = state.trim();
        if state.is_empty() {
            return;
        }
        let callback_path = if callback_path.is_empty() {
            "/".to_string()
        } else if callback_path.starts_with('/') {
            callback_path.to_string()
        } else {
            format!("/{callback_path}")
        };
        let mut registry = lock_registry();
        prune_expired_locked(&mut registry);
        registry.insert(
            state.to_string(),
            PendingOAuthCallback {
                state: state.to_string(),
                channel: channel.to_string(),
                loopback_port,
                callback_path,
                registered_at: Instant::now(),
            },
        );
    }

    /// Forget one pending flow after it completed or was cancelled.
    pub fn unregister(state: &str) {
        let state = state.trim();
        if state.is_empty() {
            return;
        }
        let mut registry = lock_registry();
        registry.remove(state);
    }

    /// Look up a pending flow by its OAuth `state`.
    pub fn lookup(state: &str) -> Option<PendingOAuthCallback> {
        let state = state.trim();
        if state.is_empty() {
            return None;
        }
        let mut registry = lock_registry();
        prune_expired_locked(&mut registry);
        registry.get(state).cloned()
    }

    /// Every currently pending flow, expired entries removed.
    pub fn list_pending() -> Vec<PendingOAuthCallback> {
        let mut registry = lock_registry();
        prune_expired_locked(&mut registry);
        registry.values().cloned().collect()
    }

    /// Remove every pending flow (used by tests).
    pub fn clear() {
        lock_registry().clear();
    }

    /// Reserve a local port that callback replay must never contact (gateway,
    /// control API, admin panel, or other host services).
    pub fn reserve_port(port: u16) {
        lock_reserved_ports().insert(port);
    }

    /// Replace the full set of reserved local ports.
    pub fn set_reserved_ports(ports: impl IntoIterator<Item = u16>) {
        let mut guard = lock_reserved_ports();
        guard.clear();
        guard.extend(ports);
    }

    /// Remove a previously reserved port.
    pub fn release_port(port: u16) {
        lock_reserved_ports().remove(&port);
    }

    /// Whether `port` is reserved and therefore refused by callback replay.
    pub fn is_port_reserved(port: u16) -> bool {
        if lock_reserved_ports().contains(&port) {
            return true;
        }
        if crate::control_api::server::running_port() == Some(port) {
            return true;
        }
        crate::plugins::running_gateway_addr().is_some_and(|addr| addr.port() == port)
    }
}

/// Register a pending OAuth callback flow.
pub fn register_oauth_callback(
    state: &str,
    channel: &str,
    loopback_port: u16,
    callback_path: &str,
) {
    OAuthCallbackRegistry::register(state, channel, loopback_port, callback_path);
}

/// Forget a pending OAuth callback flow.
pub fn unregister_oauth_callback(state: &str) {
    OAuthCallbackRegistry::unregister(state);
}

struct ValidatedCallback {
    port: u16,
    path: String,
    query: Option<String>,
    state: Option<String>,
}

fn validate_callback_url(callback_url: &str) -> Result<ValidatedCallback, String> {
    let trimmed = callback_url.trim();
    if trimmed.is_empty() {
        return Err("callback URL is empty".to_string());
    }
    if trimmed.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("callback URL contains whitespace or control characters".to_string());
    }
    if trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("callback URL contains forbidden characters".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|error| format!("Invalid callback URL: {error}"))?;
    if parsed.scheme() != "http" {
        return Err("callback URL must use http://".to_string());
    }
    if parsed.fragment().is_some() {
        return Err("callback URL must not contain a fragment".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("callback URL must not contain credentials".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "callback URL is missing a host".to_string())?;
    if !host.eq_ignore_ascii_case("localhost") && host != "127.0.0.1" {
        return Err("callback URL must target localhost or 127.0.0.1".to_string());
    }
    let port = parsed
        .port()
        .ok_or_else(|| "callback URL must include an explicit port".to_string())?;
    if port == 0 {
        return Err("callback URL port is invalid".to_string());
    }
    if OAuthCallbackRegistry::is_port_reserved(port) {
        return Err(format!(
            "callback URL port {port} is reserved for a gateway or control service"
        ));
    }
    let raw_path = raw_url_path(trimmed);
    if !raw_path.starts_with('/') {
        return Err("callback URL path must be absolute".to_string());
    }
    if raw_path.contains('\\') || raw_path.contains('\0') {
        return Err("callback URL path contains forbidden characters".to_string());
    }
    let decoded_path = percent_decode(raw_path)
        .ok_or_else(|| "callback URL path contains invalid percent encoding".to_string())?;
    if decoded_path.contains('\\')
        || decoded_path.contains('\0')
        || decoded_path
            .split('/')
            .any(|segment| segment == ".." || segment == ".")
    {
        return Err("callback URL path must not contain traversal segments".to_string());
    }
    let normalized_path = parsed.path();
    if !normalized_path.starts_with('/') {
        return Err("callback URL path must be absolute".to_string());
    }
    let query = parsed.query().map(str::to_string);
    if let Some(raw_query) = &query {
        if raw_query.contains('\\') || raw_query.contains('\0') {
            return Err("callback URL query contains forbidden characters".to_string());
        }
    }
    let state = query.as_deref().and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "state")
            .map(|(_, value)| value.into_owned())
    });
    Ok(ValidatedCallback {
        port,
        path: raw_path.to_string(),
        query,
        state,
    })
}

/// Extract the raw path from a URL string before `url::Url` normalizes dot
/// segments away, so `..` and `%2e%2e` traversal attempts remain visible.
fn raw_url_path(url: &str) -> &str {
    let Some(scheme_end) = url.find("://") else {
        return "/";
    };
    let after_scheme = &url[scheme_end + 3..];
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    if !after_scheme[authority_end..].starts_with('/') {
        return "/";
    }
    let path_and_rest = &after_scheme[authority_end..];
    let path_end = path_and_rest
        .find(['?', '#'])
        .unwrap_or(path_and_rest.len());
    &path_and_rest[..path_end]
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let high = hex_value(*bytes.get(index + 1)?)?;
                let low = hex_value(*bytes.get(index + 2)?)?;
                decoded.push((high << 4) | low);
                index += 3;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Replay a pasted OAuth callback URL against the loopback listener waiting in
/// this process and return the callback server's response body.
///
/// This is the generic remote-OAuth completion path used by
/// `POST /api/oauth/complete-url`: it works for Codex, Gemini CLI, Antigravity
/// and plugin-hosted OAuth servers alike, as long as they listen on loopback.
pub async fn complete_oauth_callback_url(callback_url: &str) -> Result<String, String> {
    let validated = validate_callback_url(callback_url)?;
    if let Some(state) = validated.state.as_deref() {
        if let Some(pending) = OAuthCallbackRegistry::lookup(state) {
            if pending.loopback_port != 0 && pending.loopback_port != validated.port {
                return Err(format!(
                    "callback port {} does not match the pending OAuth flow on port {}",
                    validated.port, pending.loopback_port
                ));
            }
            if pending.callback_path != "/" && pending.callback_path != validated.path {
                return Err(format!(
                    "callback path '{}' does not match the pending OAuth flow path '{}'",
                    validated.path, pending.callback_path
                ));
            }
        }
    }

    let mut target = format!("http://127.0.0.1:{}{}", validated.port, validated.path);
    if let Some(query) = &validated.query {
        target.push('?');
        target.push_str(query);
    }

    let client = crate::http_client::create_client_no_proxy_no_redirect(CALLBACK_TIMEOUT_SECS)?;
    let response = client
        .get(&target)
        .timeout(Duration::from_secs(CALLBACK_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|error| format!("Failed to replay OAuth callback on loopback: {error}"))?;
    let status = response.status();
    let mut body_bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| format!("Failed to read OAuth callback response: {error}"))?;
        let remaining = MAX_CALLBACK_RESPONSE_BYTES.saturating_sub(body_bytes.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        body_bytes.extend_from_slice(&chunk[..take]);
        if body_bytes.len() >= MAX_CALLBACK_RESPONSE_BYTES {
            break;
        }
    }
    let body = String::from_utf8_lossy(&body_bytes).to_string();
    if !status.is_success() {
        return Err(format!(
            "OAuth callback server returned HTTP {}{}",
            status.as_u16(),
            if body.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", body.trim())
            }
        ));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct RegistryGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Drop for RegistryGuard {
        fn drop(&mut self) {
            OAuthCallbackRegistry::clear();
            OAuthCallbackRegistry::set_reserved_ports(Vec::<u16>::new());
        }
    }

    fn lock_registry_tests() -> RegistryGuard {
        let lock = TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        OAuthCallbackRegistry::clear();
        OAuthCallbackRegistry::set_reserved_ports(Vec::<u16>::new());
        RegistryGuard { _lock: lock }
    }

    async fn spawn_callback_server(response: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 4096];
            let read = stream.read(&mut buffer).await.unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            stream.write_all(response.as_bytes()).await.unwrap();
            request
        });
        (port, handle)
    }

    #[test]
    fn registers_looks_up_and_unregisters_pending_flows() {
        let _guard = lock_registry_tests();
        register_oauth_callback("state-1", "codex", 1455, "/auth/callback");
        let pending = OAuthCallbackRegistry::lookup("state-1").expect("pending flow");
        assert_eq!(pending.loopback_port, 1455);
        assert_eq!(pending.callback_path, "/auth/callback");
        assert_eq!(pending.channel, "codex");
        assert_eq!(OAuthCallbackRegistry::list_pending().len(), 1);

        unregister_oauth_callback("state-1");
        assert!(OAuthCallbackRegistry::lookup("state-1").is_none());
    }

    #[test]
    fn rejects_non_loopback_or_dangerous_callback_urls() {
        let _guard = lock_registry_tests();
        OAuthCallbackRegistry::reserve_port(37123);

        for bad in [
            "",
            "https://localhost:1455/auth/callback?code=a&state=b",
            "http://evil.example:1455/auth/callback?code=a&state=b",
            "http://localhost/auth/callback?code=a&state=b",
            "http://user:pass@localhost:1455/auth/callback?code=a",
            "http://localhost:1455/../secret?code=a",
            "http://localhost:1455/%2e%2e/secret?code=a",
            "http://localhost:1455/auth\\callback?code=a",
            "http://localhost:1455/auth/callback?code=a#fragment",
            "http://localhost:37123/auth/callback?code=a",
            "http://127.0.0.1:37123/auth/callback?code=a",
        ] {
            assert!(
                validate_callback_url(bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert!(validate_callback_url("http://127.0.0.1:1455/auth/callback?code=a&state=b").is_ok());
        assert!(validate_callback_url("http://localhost:1456/oauth2callback?code=a").is_ok());
    }

    #[tokio::test]
    async fn replays_the_callback_url_against_the_loopback_listener() {
        let _guard = lock_registry_tests();
        let (port, server) = spawn_callback_server(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 9\r\n\r\nsigned-in",
        )
        .await;
        register_oauth_callback("state-ok", "codex", port, "/auth/callback");
        let url = format!("http://localhost:{port}/auth/callback?code=abc&state=state-ok");
        let body = complete_oauth_callback_url(&url).await.expect("callback");
        assert_eq!(body, "signed-in");
        let request = server.await.unwrap();
        assert!(request.starts_with("GET /auth/callback?code=abc&state=state-ok HTTP/1.1"));
    }

    #[tokio::test]
    async fn rejects_state_bound_to_a_different_port() {
        let _guard = lock_registry_tests();
        register_oauth_callback("state-other", "codex", 1455, "/auth/callback");
        let error = complete_oauth_callback_url(
            "http://localhost:1456/auth/callback?code=abc&state=state-other",
        )
        .await
        .unwrap_err();
        assert!(error.contains("does not match the pending OAuth flow"));
    }

    #[tokio::test]
    async fn rejects_state_bound_to_a_different_path() {
        let _guard = lock_registry_tests();
        register_oauth_callback("state-path", "antigravity", 0, "/oauth-callback");
        let error = complete_oauth_callback_url(
            "http://localhost:1455/other-callback?code=abc&state=state-path",
        )
        .await
        .unwrap_err();
        assert!(error.contains("does not match the pending OAuth flow"));
    }

    #[tokio::test]
    async fn caps_large_callback_responses_while_streaming() {
        let _guard = lock_registry_tests();
        let large_body = "x".repeat(MAX_CALLBACK_RESPONSE_BYTES * 2);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 4096];
            let _ = stream.read(&mut buffer).await.unwrap();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n",
                large_body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            for chunk in large_body.as_bytes().chunks(8 * 1024) {
                if stream.write_all(chunk).await.is_err() {
                    break;
                }
            }
        });
        register_oauth_callback("state-large", "codex", port, "/callback");
        let url = format!("http://localhost:{port}/callback?state=state-large");
        let body = complete_oauth_callback_url(&url).await.expect("callback");
        assert_eq!(body.len(), MAX_CALLBACK_RESPONSE_BYTES);
        server.abort();
    }
}
