use base64::Engine;
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tempfile::NamedTempFile;
use tokio::sync::{watch, Mutex as AsyncMutex};

use super::adapter;
use super::commands::{
    apply_config_internal, get_codex_root_dir_from_db_async, get_codex_root_dir_without_db,
};
use super::constants::CODEX_LOCAL_PROVIDER_ID;
use super::login_stash;
use super::types::{
    CodexCredits, CodexOfficialAccount, CodexOfficialAccountContent, CodexProvider,
};
use crate::coding::db_id::db_new_id;
use crate::db::helpers::{
    db_delete, db_get, db_list, db_patch_fields, db_put, db_query_by_field,
    db_update_applied_status,
};
use crate::db::schema::{Cli, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec};
use crate::db::SqliteDbState;
use crate::host::{Emitter, Manager};

const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CODEX_OAUTH_AUTH_URL: &str = "https://auth.openai.com/oauth/authorize";
const CODEX_OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const CODEX_RESET_CREDITS_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const CODEX_OAUTH_DEFAULT_PORT: u16 = 1455;
const CODEX_OAUTH_CALLBACK_PATH: &str = "/auth/callback";
const CODEX_DEVICE_USER_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const CODEX_DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const CODEX_DEVICE_VERIFICATION_URL: &str = "https://auth.openai.com/codex/device";
const CODEX_DEVICE_REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
const LOCAL_OFFICIAL_ACCOUNT_ID: &str = CODEX_LOCAL_PROVIDER_ID;
const FIVE_HOUR_WINDOW_SECONDS: i64 = 18_000;
const WEEK_WINDOW_SECONDS: i64 = 604_800;
const MONTH_WINDOW_MIN_SECONDS: i64 = 28 * 24 * 60 * 60;
const MONTH_WINDOW_MAX_SECONDS: i64 = 31 * 24 * 60 * 60;
const AUTH_REFRESH_LEAD_SECONDS: i64 = 3 * 24 * 60 * 60;
static OAUTH_REFRESH_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));
static OAUTH_REFRESH_CACHE: LazyLock<
    AsyncMutex<HashMap<String, (std::time::Instant, OAuthTokenResponse)>>,
> = LazyLock::new(|| AsyncMutex::new(HashMap::new()));
static DEVICE_AUTH_SESSIONS: LazyLock<Mutex<HashMap<String, watch::Sender<bool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static BROWSER_OAUTH_SESSIONS: LazyLock<Mutex<HashMap<String, watch::Sender<bool>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Test-only endpoint override so the OAuth exchange and usage request can be
/// pointed at a local mock server.
#[cfg(test)]
static TEST_ENDPOINTS: LazyLock<Mutex<Option<(String, String)>>> =
    LazyLock::new(|| Mutex::new(None));

/// Separate test-only override for the reset-credits endpoint. It stays unset
/// by `set_test_endpoints` so tests that only mock usage never reach the real
/// chatgpt.com reset-credits endpoint.
#[cfg(test)]
static TEST_RESET_CREDITS_ENDPOINT: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

#[cfg(test)]
fn set_test_endpoints(usage_url: &str, token_url: &str) {
    *TEST_ENDPOINTS.lock().expect("test endpoint lock") =
        Some((usage_url.to_string(), token_url.to_string()));
}

#[cfg(test)]
fn set_test_reset_credits_endpoint(reset_credits_url: &str) {
    *TEST_RESET_CREDITS_ENDPOINT
        .lock()
        .expect("test reset credits endpoint lock") = Some(reset_credits_url.to_string());
}

#[cfg(test)]
fn clear_test_endpoints() {
    *TEST_ENDPOINTS.lock().expect("test endpoint lock") = None;
    *TEST_RESET_CREDITS_ENDPOINT
        .lock()
        .expect("test reset credits endpoint lock") = None;
}

fn codex_reset_credits_url() -> Option<String> {
    #[cfg(test)]
    if let Some(reset_credits_url) = TEST_RESET_CREDITS_ENDPOINT
        .lock()
        .expect("test reset credits endpoint lock")
        .clone()
    {
        return Some(reset_credits_url);
    }
    #[cfg(test)]
    if TEST_ENDPOINTS.lock().expect("test endpoint lock").is_some() {
        // Once a test redirects the usage endpoint it must stay offline unless
        // it explicitly configures a mock reset-credits endpoint too.
        return None;
    }
    Some(CODEX_RESET_CREDITS_URL.to_string())
}

fn codex_usage_url() -> String {
    #[cfg(test)]
    if let Some((usage_url, _)) = TEST_ENDPOINTS.lock().expect("test endpoint lock").as_ref() {
        return usage_url.clone();
    }
    CODEX_USAGE_URL.to_string()
}

fn codex_oauth_token_url() -> String {
    #[cfg(test)]
    if let Some((_, token_url)) = TEST_ENDPOINTS.lock().expect("test endpoint lock").as_ref() {
        return token_url.clone();
    }
    CODEX_OAUTH_TOKEN_URL.to_string()
}

/// Machine-readable marker for "this account cannot be recovered; the user must
/// authorize again". The frontend matches this prefix and shows localized copy,
/// so the trailing English text is only a fallback for logs and older builds.
const CODEX_REAUTH_REQUIRED_MARKER: &str = "codex_reauth_required:";

/// Every unrecoverable credential problem ends up here so the UI can offer
/// "sign in again" instead of replaying a generic HTTP error.
fn codex_reauth_error(reason: &str) -> String {
    format!(
        "{CODEX_REAUTH_REQUIRED_MARKER} Codex official account authorization expired ({reason}). Sign in again with OAuth."
    )
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexOfficialAccountTokenCopyInput {
    pub provider_id: String,
    pub account_id: String,
    pub token_kind: String,
}

#[derive(Debug, Clone, Serialize)]
struct OAuthTokenRequest<'a> {
    grant_type: &'a str,
    client_id: &'a str,
    code: &'a str,
    redirect_uri: &'a str,
    code_verifier: &'a str,
}

#[derive(Debug, Clone, Serialize)]
struct OAuthRefreshRequest<'a> {
    grant_type: &'a str,
    client_id: &'a str,
    refresh_token: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexDeviceAuthStartResult {
    pub session_id: String,
    pub verification_uri: String,
    pub user_code: String,
    pub expires_at: i64,
    pub poll_interval_seconds: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexBrowserOAuthStartResult {
    pub session_id: String,
    pub authorize_url: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexAuthStatusEvent {
    session_id: String,
    status: String,
    message: Option<String>,
    account_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CodexDeviceUserCodeResponse {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(default)]
    interval: Value,
}

#[derive(Debug, Deserialize)]
struct CodexDeviceTokenResponse {
    authorization_code: String,
    code_verifier: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct JwtAuthClaims {
    #[serde(default)]
    chatgpt_plan_type: Option<String>,
    #[serde(default)]
    chatgpt_user_id: Option<String>,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    chatgpt_account_id: Option<String>,
    #[serde(default)]
    chatgpt_account_is_fedramp: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct JwtProfileClaims {
    #[serde(default)]
    email: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct JwtClaims {
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(rename = "https://api.openai.com/profile", default)]
    profile: Option<JwtProfileClaims>,
    #[serde(rename = "https://api.openai.com/auth", default)]
    auth: Option<JwtAuthClaims>,
}

#[derive(Debug, Clone, Default)]
struct ParsedIdToken {
    email: Option<String>,
    plan_type: Option<String>,
    account_id: Option<String>,
    chatgpt_user_id: Option<String>,
    chatgpt_account_is_fedramp: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UsageSnapshot {
    pub(crate) limit_short_label: Option<String>,
    pub(crate) limit_5h_text: Option<String>,
    pub(crate) limit_weekly_text: Option<String>,
    limit_monthly_text: Option<String>,
    pub(crate) limit_5h_reset_at: Option<i64>,
    pub(crate) limit_weekly_reset_at: Option<i64>,
    limit_monthly_reset_at: Option<i64>,
    reset_credits_available: Option<i64>,
    reset_credits_expires_at: Option<Vec<Option<String>>>,
    credits: Option<CodexCredits>,
}

fn oauth_scopes() -> &'static str {
    "openid profile email offline_access api.connectors.read api.connectors.invoke"
}

fn ensure_persisted_provider_id(provider_id: &str) -> Result<(), String> {
    if provider_id == CODEX_LOCAL_PROVIDER_ID {
        Err("The local Codex provider cannot manage official accounts".to_string())
    } else {
        Ok(())
    }
}

fn encode_url_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{:02X}", byte)),
        }
    }
    encoded
}

fn generate_random_urlsafe(bytes_len: usize) -> String {
    let mut random_bytes = Vec::with_capacity(bytes_len);
    while random_bytes.len() < bytes_len {
        random_bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    random_bytes.truncate(bytes_len);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes)
}

fn generate_pkce_pair() -> (String, String) {
    let code_verifier = generate_random_urlsafe(32);
    let challenge_hash = Sha256::digest(code_verifier.as_bytes());
    let code_challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(challenge_hash);
    (code_verifier, code_challenge)
}

fn build_oauth_redirect_uri(port: u16) -> String {
    format!("http://localhost:{port}{CODEX_OAUTH_CALLBACK_PATH}")
}

fn build_codex_authorize_url(redirect_uri: &str, state: &str, code_challenge: &str) -> String {
    let mut authorize_url = format!(
        "{CODEX_OAUTH_AUTH_URL}?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        encode_url_component(CODEX_OAUTH_CLIENT_ID),
        encode_url_component(redirect_uri),
        encode_url_component(oauth_scopes()),
        encode_url_component(state),
        encode_url_component(code_challenge),
    );
    let extra_params = [
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("originator", "codex_cli_rs"),
    ];
    for (key, value) in extra_params {
        authorize_url.push('&');
        authorize_url.push_str(&encode_url_component(key));
        authorize_url.push('=');
        authorize_url.push_str(&encode_url_component(value));
    }
    authorize_url
}

fn bind_oauth_listener() -> Result<(TcpListener, u16), String> {
    let listener = TcpListener::bind(("127.0.0.1", CODEX_OAUTH_DEFAULT_PORT))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .map_err(|error| format!("Failed to bind Codex OAuth callback listener: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("Failed to resolve Codex OAuth callback port: {error}"))?
        .port();
    Ok((listener, port))
}

fn wait_for_oauth_callback_with_cancel(
    listener: TcpListener,
    state: &str,
    timeout: Duration,
    cancel_receiver: watch::Receiver<bool>,
) -> Result<String, String> {
    wait_for_oauth_callback_inner(listener, state, timeout, Some(cancel_receiver))
}

fn wait_for_oauth_callback_inner(
    listener: TcpListener,
    state: &str,
    timeout: Duration,
    cancel_receiver: Option<watch::Receiver<bool>>,
) -> Result<String, String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("Failed to configure OAuth listener: {error}"))?;
    listener
        .set_ttl(64)
        .map_err(|error| format!("Failed to configure OAuth listener ttl: {error}"))?;
    let start = std::time::Instant::now();
    let (mut stream, _) = loop {
        // Polling every 100ms keeps cancellation responsive while still
        // dropping the listener (and releasing its port) immediately.
        if cancel_receiver
            .as_ref()
            .is_some_and(|receiver| *receiver.borrow())
        {
            return Err("cancelled".to_string());
        }
        match listener.accept() {
            Ok(connection) => break connection,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if start.elapsed() >= timeout {
                    return Err("expired".to_string());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(format!("Failed to receive OAuth callback: {error}")),
        }
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|error| format!("Failed to set OAuth callback stream timeout: {error}"))?;

    let mut request_buffer = [0u8; 8192];
    let read_size = stream
        .read(&mut request_buffer)
        .map_err(|error| format!("Failed to read OAuth callback request: {error}"))?;
    let request = String::from_utf8_lossy(&request_buffer[..read_size]);
    let request_line = request
        .lines()
        .next()
        .ok_or_else(|| "OAuth callback request is empty".to_string())?;
    let request_path = request_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| "OAuth callback request line is invalid".to_string())?;
    let query_string = request_path
        .split_once('?')
        .map(|(_, query)| query)
        .ok_or_else(|| "OAuth callback is missing query string".to_string())?;
    let query_params = parse_query_string(query_string);

    let response_body = if let Some(error) = query_params.get("error") {
        format!("OAuth login failed: {error}")
    } else {
        "OAuth login completed. You can return to AI Toolbox.".to_string()
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response_body.len(),
        response_body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();

    if let Some(error) = query_params.get("error") {
        return Err(format!("OAuth authorize failed: {error}"));
    }

    let returned_state = query_params
        .get("state")
        .ok_or_else(|| "OAuth callback missing state".to_string())?;
    if returned_state != state {
        return Err("OAuth callback state mismatch".to_string());
    }

    query_params
        .get("code")
        .cloned()
        .ok_or_else(|| "OAuth callback missing authorization code".to_string())
}

fn parse_query_string(query: &str) -> BTreeMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            Some((url_decode(key), url_decode(value)))
        })
        .collect()
}

fn url_decode(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut chars = value.as_bytes().iter().copied().peekable();
    while let Some(byte) = chars.next() {
        match byte {
            b'+' => bytes.push(b' '),
            b'%' => {
                let high = chars.next();
                let low = chars.next();
                if let (Some(high), Some(low)) = (high, low) {
                    if let Ok(decoded) =
                        u8::from_str_radix(&String::from_utf8_lossy(&[high, low]), 16)
                    {
                        bytes.push(decoded);
                    }
                }
            }
            _ => bytes.push(byte),
        }
    }
    String::from_utf8_lossy(&bytes).to_string()
}

async fn exchange_authorization_code(
    db: &SqliteDbState,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<OAuthTokenResponse, String> {
    let client = crate::http_client::client_with_timeout(db, 20).await?;

    client
        .post(CODEX_OAUTH_TOKEN_URL)
        .form(&OAuthTokenRequest {
            grant_type: "authorization_code",
            client_id: CODEX_OAUTH_CLIENT_ID,
            code,
            redirect_uri,
            code_verifier,
        })
        .send()
        .await
        .map_err(|error| format!("Failed to exchange authorization code: {error}"))?
        .error_for_status()
        .map_err(|error| format!("OAuth token exchange failed: {error}"))?
        .json::<OAuthTokenResponse>()
        .await
        .map_err(|error| format!("Failed to parse OAuth token response: {error}"))
}

async fn refresh_oauth_token(
    db: &SqliteDbState,
    refresh_token: &str,
) -> Result<OAuthTokenResponse, String> {
    let client = crate::http_client::client_with_timeout(db, 20).await?;
    let response = client
        .post(codex_oauth_token_url())
        .form(&OAuthRefreshRequest {
            grant_type: "refresh_token",
            client_id: CODEX_OAUTH_CLIENT_ID,
            refresh_token,
        })
        .send()
        .await
        .map_err(|error| format!("Failed to refresh OAuth token: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("Failed to read OAuth refresh response: {error}"))?;
    if !status.is_success() {
        let error_code = serde_json::from_str::<Value>(&body).ok().and_then(|value| {
            value
                .get("code")
                .or_else(|| value.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        if matches!(
            error_code.as_deref(),
            Some("refresh_token_reused" | "invalid_grant")
        ) || body.contains("refresh_token_reused")
            || body.contains("invalid_grant")
        {
            return Err(codex_reauth_error(
                "the refresh token was rotated, revoked, or rejected",
            ));
        }
        return Err(format!("OAuth token refresh failed ({status}): {body}"));
    }
    serde_json::from_str::<OAuthTokenResponse>(&body)
        .map_err(|error| format!("Failed to parse refreshed OAuth token response: {error}"))
}

fn decode_jwt_payload(value: &str) -> Result<JwtClaims, String> {
    let parts: Vec<&str> = value.split('.').collect();
    if parts.len() != 3 {
        return Err("Invalid JWT format".to_string());
    }
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .map_err(|error| format!("Failed to decode JWT payload: {error}"))?;
    serde_json::from_slice::<JwtClaims>(&payload)
        .map_err(|error| format!("Failed to parse JWT payload: {error}"))
}

fn parse_id_token(id_token: &str) -> ParsedIdToken {
    let claims = decode_jwt_payload(id_token).unwrap_or_default();
    let auth = claims.auth.unwrap_or_default();

    ParsedIdToken {
        email: claims
            .email
            .or_else(|| claims.profile.and_then(|profile| profile.email)),
        plan_type: auth.chatgpt_plan_type,
        account_id: auth.chatgpt_account_id,
        chatgpt_user_id: auth.chatgpt_user_id.or(auth.user_id),
        chatgpt_account_is_fedramp: auth.chatgpt_account_is_fedramp,
    }
}

fn build_auth_snapshot(
    token_response: &OAuthTokenResponse,
    existing_auth: Option<&Value>,
) -> Result<Value, String> {
    let existing_tokens = existing_auth.and_then(|value| value.get("tokens"));
    let id_token = token_response
        .id_token
        .as_deref()
        .or_else(|| {
            existing_tokens
                .and_then(|tokens| tokens.get("id_token"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| "OAuth response missing id_token".to_string())?;
    let parsed = parse_id_token(id_token);
    let account_id = parsed
        .account_id
        .clone()
        .ok_or_else(|| "OAuth response missing ChatGPT account id".to_string())?;

    let mut auth_object = existing_auth
        .and_then(|value| value.as_object())
        .cloned()
        .unwrap_or_default();

    auth_object.insert(
        "auth_mode".to_string(),
        Value::String("chatgpt".to_string()),
    );
    auth_object.insert(
        "tokens".to_string(),
        serde_json::json!({
            "id_token": id_token,
            "access_token": token_response.access_token,
            "refresh_token": token_response.refresh_token.clone().or_else(|| {
                existing_tokens
                    .and_then(|tokens| tokens.get("refresh_token"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }).unwrap_or_default(),
            "account_id": account_id,
        }),
    );
    auth_object.insert(
        "last_refresh".to_string(),
        Value::String(Local::now().to_rfc3339()),
    );
    auth_object.remove("OPENAI_API_KEY");
    auth_object.remove("agent_identity");
    let _ = parsed.chatgpt_user_id;
    let _ = parsed.chatgpt_account_is_fedramp;

    Ok(Value::Object(auth_object))
}

pub(super) fn auth_has_official_runtime(auth: &Value) -> bool {
    let auth_mode = auth
        .get("auth_mode")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let access_token = auth
        .pointer("/tokens/access_token")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let refresh_token = auth
        .pointer("/tokens/refresh_token")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());

    auth_mode.is_some() && access_token.is_some() && refresh_token.is_some()
}

fn token_expiration_unix(token: &str) -> Option<i64> {
    decode_jwt_payload(token).ok()?.exp
}

fn access_token_expiration(auth: &Value) -> Option<i64> {
    auth.pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .and_then(token_expiration_unix)
}

fn official_auth_needs_refresh(auth: &Value) -> bool {
    let now = chrono::Utc::now().timestamp();
    let expiration = access_token_expiration(auth).or_else(|| {
        auth.pointer("/tokens/id_token")
            .and_then(|value| value.as_str())
            .and_then(token_expiration_unix)
    });

    matches!(expiration, Some(expiration) if expiration <= now + AUTH_REFRESH_LEAD_SECONDS)
}

fn auth_refresh_token(auth: &Value) -> Option<&str> {
    auth.pointer("/tokens/refresh_token")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn auth_email(auth: &Value) -> Option<String> {
    auth.pointer("/tokens/id_token")
        .and_then(|value| value.as_str())
        .map(parse_id_token)
        .and_then(|parsed| parsed.email)
        .map(|email| email.trim().to_ascii_lowercase())
        .filter(|email| !email.is_empty())
}

fn auth_workspace_id(auth: &Value) -> Option<String> {
    usage_account_id_from_auth(auth)
        .map(|workspace| workspace.trim().to_string())
        .filter(|workspace| !workspace.is_empty())
}

/// Two credentials belong to the same ChatGPT login *and* workspace.
///
/// The `chatgpt_account_id` / `tokens.account_id` workspace id wins whenever
/// either side carries one: the same email can own several workspaces and
/// Codex keeps the refresh token when switching between them, so neither email
/// nor refresh token may override a workspace mismatch. Only legacy snapshots
/// without any workspace id fall back to email/refresh token, and refresh
/// tokens are compared last because rotation legitimately changes them.
fn auth_identities_match(left: &Value, right: &Value) -> bool {
    match (
        usage_account_id_from_auth(left),
        usage_account_id_from_auth(right),
    ) {
        (Some(left_id), Some(right_id)) => return left_id == right_id,
        // One side has a workspace id and the other does not: we cannot prove
        // they are the same workspace, so never treat them as the same login.
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }
    if let (Some(left_email), Some(right_email)) = (auth_email(left), auth_email(right)) {
        return left_email == right_email;
    }
    match (auth_refresh_token(left), auth_refresh_token(right)) {
        (Some(left_token), Some(right_token)) => left_token == right_token,
        _ => false,
    }
}

/// Whether the live Codex `auth.json` is signed in with the same refresh token
/// but has moved to another workspace. Codex's workspace switch replaces the
/// access token and `account_id` while keeping the refresh token.
async fn live_login_uses_other_workspace(
    db: &SqliteDbState,
    refresh_token: &str,
    workspace: &str,
) -> bool {
    let refresh_token = refresh_token.trim();
    let workspace = workspace.trim();
    if refresh_token.is_empty() || workspace.is_empty() {
        return false;
    }
    let Ok(live_auth) = read_auth_json_from_disk(Some(db)).await else {
        return false;
    };
    if !auth_has_official_runtime(&live_auth) {
        return false;
    }
    auth_refresh_token(&live_auth) == Some(refresh_token)
        && auth_workspace_id(&live_auth).is_some_and(|live_workspace| live_workspace != workspace)
}

fn workspace_switched_error() -> String {
    codex_reauth_error(
        "the login was switched to another ChatGPT workspace; sign in again for the original workspace or add the other workspace as a new account",
    )
}

fn refreshed_response_switched_workspace(
    existing_auth: &Value,
    response: &OAuthTokenResponse,
) -> bool {
    let Some(expected_workspace) = auth_workspace_id(existing_auth) else {
        return false;
    };
    response
        .id_token
        .as_deref()
        .map(parse_id_token)
        .and_then(|parsed| parsed.account_id)
        .is_some_and(|refreshed_workspace| refreshed_workspace != expected_workspace)
}

/// A runtime credential is adopted only when it provably outlives the stored
/// one. "Different" is not "newer": the stored value may be the fresh one.
fn runtime_credential_is_newer(runtime: &Value, stored: &Value) -> bool {
    match (
        access_token_expiration(runtime),
        access_token_expiration(stored),
    ) {
        (Some(runtime_expiration), Some(stored_expiration)) => {
            runtime_expiration > stored_expiration
        }
        _ => false,
    }
}

/// Exchange the refresh token for a new credential. The caller must already
/// hold `OAUTH_REFRESH_LOCK`, and must have re-read the stored credential
/// inside the lock so a concurrently rotated refresh token is not consumed
/// twice. `force` skips the expiry check, which is what a 401 with an
/// unexpired token needs.
async fn exchange_official_auth_locked(
    db: &SqliteDbState,
    auth: &Value,
    force: bool,
) -> Result<Value, String> {
    if !force && !official_auth_needs_refresh(auth) {
        return Ok(auth.clone());
    }
    let refresh_token = auth_refresh_token(auth)
        .ok_or_else(|| codex_reauth_error("the account has no usable refresh token"))?;
    if let Some(workspace) = auth_workspace_id(auth) {
        if live_login_uses_other_workspace(db, refresh_token, &workspace).await {
            return Err(workspace_switched_error());
        }
    }
    if !force {
        let cached_response = OAUTH_REFRESH_CACHE
            .lock()
            .await
            .get(refresh_token)
            .filter(|(created_at, _)| created_at.elapsed() <= Duration::from_secs(30))
            .map(|(_, response)| response.clone());
        if let Some(response) = cached_response {
            if refreshed_response_switched_workspace(auth, &response) {
                return Err(workspace_switched_error());
            }
            return build_auth_snapshot(&response, Some(auth));
        }
    }
    let response = refresh_oauth_token(db, refresh_token).await?;
    if refreshed_response_switched_workspace(auth, &response) {
        return Err(workspace_switched_error());
    }
    OAUTH_REFRESH_CACHE.lock().await.insert(
        refresh_token.to_string(),
        (std::time::Instant::now(), response.clone()),
    );
    build_auth_snapshot(&response, Some(auth))
}

async fn ensure_fresh_official_runtime_auth(
    db: &SqliteDbState,
    auth: &Value,
) -> Result<Value, String> {
    if !official_auth_needs_refresh(auth) {
        return Ok(auth.clone());
    }
    let _refresh_guard = OAUTH_REFRESH_LOCK.lock().await;
    exchange_official_auth_locked(db, auth, false).await
}

/// The runtime credential when it belongs to the same login and is newer than
/// `stored_auth`. Never borrows another account's login.
async fn newer_runtime_credential(
    db: &SqliteDbState,
    stored_auth: &Value,
) -> Result<Option<Value>, String> {
    let runtime_auth = read_auth_json_from_disk(Some(db)).await?;
    if !auth_has_official_runtime(&runtime_auth)
        || !auth_identities_match(stored_auth, &runtime_auth)
        || !runtime_credential_is_newer(&runtime_auth, stored_auth)
    {
        return Ok(None);
    }
    Ok(Some(runtime_auth))
}

/// Credential a usage request should use, plus the account row it belongs to.
struct PreparedOfficialCredential {
    account: CodexOfficialAccount,
    auth: Value,
    /// A rotated credential was written back to the runtime `auth.json`.
    runtime_written: bool,
}

/// Picks the newest credential this account may use, without exchanging.
///
/// Applied accounts may adopt the runtime `auth.json` credential, but only
/// when it is provably the same login *and* outlives the stored token. The
/// adopted credential is persisted immediately, so the database stops
/// lagging behind the runtime.
async fn newest_account_credential(
    db: &SqliteDbState,
    account: &CodexOfficialAccount,
) -> Result<(CodexOfficialAccount, Value), String> {
    let stored = stored_auth_from_account(account)?;
    if !account.is_applied {
        return Ok((account.clone(), stored));
    }
    let Some(runtime_auth) = newer_runtime_credential(db, &stored).await? else {
        return Ok((account.clone(), stored));
    };
    let updated = persist_refreshed_account_snapshot(db, account, &runtime_auth).await?;
    Ok((updated, runtime_auth))
}

/// Fresh credential for an account. Any rotation is persisted before this
/// returns, so a later usage failure can never discard a rotated refresh token.
///
/// A runtime-derived credential needs no exchange (it is the newest thing we
/// have); otherwise the stored snapshot is re-read under the OAuth lock before
/// the expiry check, so a concurrent refresh is not exchanged twice.
async fn prepare_persisted_account_credential(
    db: &SqliteDbState,
    account_id: &str,
) -> Result<PreparedOfficialCredential, String> {
    let (account, auth) =
        newest_account_credential(db, &load_official_account(db, account_id).await?).await?;
    if !official_auth_needs_refresh(&auth) {
        return Ok(PreparedOfficialCredential {
            account,
            auth,
            runtime_written: false,
        });
    }

    let _refresh_guard = OAUTH_REFRESH_LOCK.lock().await;
    // Re-read inside the lock: the account may have been refreshed by the
    // background pass or another click while we were waiting.
    let (latest, base) =
        newest_account_credential(db, &load_official_account(db, account_id).await?).await?;
    if !official_auth_needs_refresh(&base) {
        return Ok(PreparedOfficialCredential {
            account: latest,
            auth: base,
            runtime_written: false,
        });
    }
    let next = exchange_official_auth_locked(db, &base, false).await?;
    let account = persist_refreshed_account_snapshot(db, &latest, &next).await?;
    let runtime_written = write_runtime_credential_if_still_applied(db, account_id, &next).await?;
    Ok(PreparedOfficialCredential {
        account,
        auth: next,
        runtime_written,
    })
}

/// One controlled recovery after the usage endpoint rejected a credential:
/// prefer a newer same-account runtime credential, otherwise force exactly one
/// OAuth exchange. The exchange itself reports "sign in again" when the
/// refresh token is gone or rejected.
async fn recover_persisted_account_credential(
    db: &SqliteDbState,
    account_id: &str,
    attempted_auth: &Value,
) -> Result<PreparedOfficialCredential, String> {
    let account = load_official_account(db, account_id).await?;
    if account.is_applied {
        if let Some(runtime_auth) = newer_runtime_credential(db, attempted_auth).await? {
            let updated = persist_refreshed_account_snapshot(db, &account, &runtime_auth).await?;
            return Ok(PreparedOfficialCredential {
                account: updated,
                auth: runtime_auth,
                runtime_written: false,
            });
        }
    }

    let _refresh_guard = OAUTH_REFRESH_LOCK.lock().await;
    let (latest, base) =
        newest_account_credential(db, &load_official_account(db, account_id).await?).await?;
    let next = exchange_official_auth_locked(db, &base, true).await?;
    let updated = persist_refreshed_account_snapshot(db, &latest, &next).await?;
    let runtime_written = write_runtime_credential_if_still_applied(db, account_id, &next).await?;
    Ok(PreparedOfficialCredential {
        account: updated,
        auth: next,
        runtime_written,
    })
}

fn stored_auth_from_account(account: &CodexOfficialAccount) -> Result<Value, String> {
    let snapshot = account
        .auth_snapshot
        .as_deref()
        .filter(|snapshot| !snapshot.trim().is_empty())
        .ok_or_else(|| "Official account snapshot is missing".to_string())?;
    auth_json_from_snapshot(snapshot)
}

/// Protect the live official login before `auth.json` is overwritten.
///
/// Two cases, in this order:
/// 1. The live login belongs to a managed account: persist its rotated
///    credential back into SQLite, but only when it provably outlives the
///    stored one (`runtime_credential_is_newer`). A managed login never goes
///    into the local stash.
/// 2. Nobody manages this login yet: when `stash_unmanaged` is true, copy it
///    to the local-only stash. A corrupt or unwritable stash aborts the switch
///    before `auth.json` is touched.
pub(crate) async fn protect_live_official_auth_before_overwrite(
    db: &SqliteDbState,
    stash_path: &std::path::Path,
    live_auth: &Value,
    stash_unmanaged: bool,
) -> Result<(), String> {
    if !auth_has_official_runtime(live_auth) {
        return Ok(());
    }

    let accounts = db.with_conn(|conn| {
        Ok(
            db_list(conn, DbTable::CliOfficialAccount(Cli::Codex), None)?
                .into_iter()
                .map(adapter::from_db_value_official_account)
                .collect::<Vec<_>>(),
        )
    })?;
    let managed = accounts
        .iter()
        .find(|account| official_account_identity_matches_auth(account, live_auth));

    if let Some(account) = managed {
        match stored_auth_from_account(account) {
            Ok(stored) => {
                if runtime_credential_is_newer(live_auth, &stored) {
                    persist_refreshed_account_snapshot(db, account, live_auth).await?;
                }
            }
            Err(error) => {
                // Never put a managed login into the stash just because its
                // snapshot is broken; the row itself still owns the identity.
                log::warn!(
                    "Codex official account '{}' has no usable snapshot: {error}",
                    account.id
                );
            }
        }
        return Ok(());
    }

    if stash_unmanaged {
        login_stash::stash_put(stash_path, live_auth)?;
    }
    Ok(())
}

/// Writes a rotated credential into the runtime `auth.json`, but only while
/// this account is still the applied one and the file still holds the same
/// login. A concurrent account switch therefore never gets overwritten.
async fn write_runtime_credential_if_still_applied(
    db: &SqliteDbState,
    account_id: &str,
    next_auth: &Value,
) -> Result<bool, String> {
    let current_account = load_official_account(db, account_id).await?;
    if !current_account.is_applied {
        return Ok(false);
    }
    let current_auth = read_auth_json_from_disk(Some(db)).await?;
    if !auth_has_official_runtime(&current_auth) || !auth_identities_match(&current_auth, next_auth)
    {
        return Ok(false);
    }
    let merged = merge_official_runtime_auth(&current_auth, next_auth);
    write_auth_json_to_disk(db, &merged).await?;
    Ok(true)
}

/// Same guard for the `__local__` virtual account, whose runtime file *is* the
/// credential. `previous_auth` identifies the login the read started from.
async fn write_local_runtime_credential(
    db: &SqliteDbState,
    previous_auth: &Value,
    next_auth: &Value,
) -> Result<bool, String> {
    let current_auth = read_auth_json_from_disk(Some(db)).await?;
    if !auth_has_official_runtime(&current_auth)
        || !auth_identities_match(previous_auth, &current_auth)
    {
        return Ok(false);
    }
    let merged = merge_official_runtime_auth(&current_auth, next_auth);
    write_auth_json_to_disk(db, &merged).await?;
    Ok(true)
}

fn auth_json_from_snapshot(snapshot: &str) -> Result<Value, String> {
    serde_json::from_str(snapshot)
        .map_err(|error| format!("Failed to parse account snapshot: {error}"))
}

fn parse_imported_auth_json(content: &str) -> Result<Value, String> {
    let content = content.trim();
    if content.is_empty() {
        return Err("Codex auth.json content is empty".to_string());
    }
    let auth = serde_json::from_str::<Value>(content)
        .map_err(|error| format!("Failed to parse auth.json: {error}"))?;
    if !auth.is_object() {
        return Err("Codex auth.json must be a JSON object".to_string());
    }
    if !auth_has_official_runtime(&auth) {
        return Err("auth.json does not contain an official Codex login".to_string());
    }
    Ok(auth)
}

/// Test-only root override so credential flows can run against a temp dir
/// without touching the global runtime-location cache.
#[cfg(test)]
static TEST_AUTH_ROOT: LazyLock<Mutex<Option<std::path::PathBuf>>> =
    LazyLock::new(|| Mutex::new(None));

async fn codex_auth_root(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<std::path::PathBuf, String> {
    #[cfg(test)]
    if let Some(root) = TEST_AUTH_ROOT.lock().expect("test auth root lock").clone() {
        return Ok(root);
    }
    match db {
        Some(db) => get_codex_root_dir_from_db_async(db).await,
        None => get_codex_root_dir_without_db(),
    }
}

/// Test-only stash path override, mirroring [`TEST_AUTH_ROOT`]. Unit tests
/// that exercise production call sites must set this so they never read or
/// write the real app data directory.
#[cfg(test)]
static TEST_STASH_PATH: LazyLock<Mutex<Option<std::path::PathBuf>>> =
    LazyLock::new(|| Mutex::new(None));

pub(crate) fn codex_login_stash_path() -> std::path::PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_STASH_PATH
        .lock()
        .expect("test stash path lock")
        .clone()
    {
        return path;
    }
    login_stash::default_stash_path()
}

async fn read_auth_json_from_disk(db: Option<&crate::db::SqliteDbState>) -> Result<Value, String> {
    let root_dir = codex_auth_root(db).await?;
    let auth_path = root_dir.join("auth.json");
    if !auth_path.exists() {
        return Ok(serde_json::json!({}));
    }
    let content = fs::read_to_string(&auth_path)
        .map_err(|error| format!("Failed to read auth.json: {error}"))?;
    serde_json::from_str(&content).map_err(|error| format!("Failed to parse auth.json: {error}"))
}

async fn write_auth_json_to_disk(
    db: &crate::db::SqliteDbState,
    auth: &Value,
) -> Result<(), String> {
    let root_dir = codex_auth_root(Some(db)).await?;
    if !root_dir.exists() {
        fs::create_dir_all(&root_dir)
            .map_err(|error| format!("Failed to create Codex root directory: {error}"))?;
    }
    let auth_path = root_dir.join("auth.json");
    write_auth_json_atomic(&auth_path, auth)
}

fn write_auth_json_atomic(auth_path: &std::path::Path, auth: &Value) -> Result<(), String> {
    let root_dir = auth_path
        .parent()
        .ok_or_else(|| "Codex auth.json path has no parent directory".to_string())?;
    let mut temporary = NamedTempFile::new_in(&root_dir)
        .map_err(|error| format!("Failed to create temporary auth.json: {error}"))?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), auth)
        .map_err(|error| format!("Failed to serialize auth.json: {error}"))?;
    temporary
        .write_all(b"\n")
        .map_err(|error| format!("Failed to finalize auth.json: {error}"))?;
    temporary
        .persist(&auth_path)
        .map_err(|error| format!("Failed to replace auth.json: {}", error.error))?;
    set_codex_auth_permissions(&auth_path)
}

#[cfg(unix)]
fn set_codex_auth_permissions(path: &std::path::Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("Failed to set auth.json permissions: {error}"))
}

#[cfg(not(unix))]
fn set_codex_auth_permissions(_path: &std::path::Path) -> Result<(), String> {
    Ok(())
}

async fn query_provider(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<CodexProvider, String> {
    db.with_conn(|conn| db_get(conn, DbTable::CliProvider(Cli::Codex), provider_id))?
        .map(adapter::from_db_value_provider)
        .ok_or_else(|| format!("Codex provider '{}' not found", provider_id))
}

async fn list_persisted_official_accounts(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<Vec<CodexOfficialAccount>, String> {
    let provider_id_value = Value::String(provider_id.to_string());
    let provider_id_path = JsonFieldPath::new("provider_id")?;
    let order = OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("created_at", OrderDirection::Asc)?,
    ]);
    db.with_conn(|conn| {
        Ok(db_query_by_field(
            conn,
            DbTable::CliOfficialAccount(Cli::Codex),
            &provider_id_path,
            &provider_id_value,
            Some(&order),
            None,
        )?
        .into_iter()
        .map(adapter::from_db_value_official_account)
        .collect())
    })
}

fn build_virtual_local_account(auth: &Value) -> CodexOfficialAccount {
    let parsed = auth
        .pointer("/tokens/id_token")
        .and_then(|value| value.as_str())
        .map(parse_id_token)
        .unwrap_or_default();
    let now = Local::now().to_rfc3339();

    CodexOfficialAccount {
        id: LOCAL_OFFICIAL_ACCOUNT_ID.to_string(),
        provider_id: String::new(),
        name: LOCAL_OFFICIAL_ACCOUNT_ID.to_string(),
        kind: "local".to_string(),
        email: parsed.email.clone(),
        auth_snapshot: Some(auth.to_string()),
        auth_mode: auth
            .get("auth_mode")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        account_id: auth
            .pointer("/tokens/account_id")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string())
            .or(parsed.account_id.clone()),
        plan_type: parsed.plan_type.clone(),
        last_refresh: auth
            .get("last_refresh")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        token_expires_at: auth
            .pointer("/tokens/access_token")
            .and_then(|value| value.as_str())
            .and_then(token_expiration_unix)
            .or_else(|| {
                auth.pointer("/tokens/id_token")
                    .and_then(|value| value.as_str())
                    .and_then(token_expiration_unix)
            }),
        access_token_preview: auth
            .pointer("/tokens/access_token")
            .and_then(|value| value.as_str())
            .and_then(|value| {
                let trimmed = value.trim();
                let char_count = trimmed.chars().count();
                if trimmed.is_empty() {
                    None
                } else if char_count <= 12 {
                    Some(trimmed.to_string())
                } else {
                    let head: String = trimmed.chars().take(6).collect();
                    let tail: String = trimmed
                        .chars()
                        .rev()
                        .take(6)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    Some(format!("{head}...{tail}"))
                }
            }),
        refresh_token_preview: auth
            .pointer("/tokens/refresh_token")
            .and_then(|value| value.as_str())
            .and_then(|value| {
                let trimmed = value.trim();
                let char_count = trimmed.chars().count();
                if trimmed.is_empty() {
                    None
                } else if char_count <= 12 {
                    Some(trimmed.to_string())
                } else {
                    let head: String = trimmed.chars().take(6).collect();
                    let tail: String = trimmed
                        .chars()
                        .rev()
                        .take(6)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    Some(format!("{head}...{tail}"))
                }
            }),
        limit_short_label: None,
        limit_5h_text: None,
        limit_weekly_text: None,
        limit_monthly_text: None,
        limit_5h_reset_at: None,
        limit_weekly_reset_at: None,
        limit_monthly_reset_at: None,
        reset_credits_available: None,
        reset_credits_expires_at: None,
        credits: None,
        last_limits_fetched_at: None,
        last_error: None,
        sort_index: None,
        is_applied: false,
        is_virtual: true,
        created_at: now.clone(),
        updated_at: now,
    }
}

fn account_workspace_id(account: &CodexOfficialAccount) -> Option<String> {
    account
        .account_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            account
                .auth_snapshot
                .as_deref()
                .and_then(|snapshot| serde_json::from_str::<Value>(snapshot).ok())
                .and_then(|snapshot| auth_workspace_id(&snapshot))
        })
}

fn official_account_identity_matches_auth(account: &CodexOfficialAccount, auth: &Value) -> bool {
    let local_account_id = usage_account_id_from_auth(auth);
    let account_account_id = account_workspace_id(account);
    match (local_account_id.as_deref(), account_account_id.as_deref()) {
        (Some(local), Some(account)) => return local == account,
        // One side carries a workspace id and the other does not: we cannot
        // prove they are the same ChatGPT workspace, so never merge them.
        (Some(_), None) | (None, Some(_)) => return false,
        (None, None) => {}
    }

    let local_refresh_token = auth_refresh_token(auth);
    let local_email = auth_email(auth);
    let account_refresh_token = account
        .auth_snapshot
        .as_deref()
        .and_then(|snapshot| serde_json::from_str::<Value>(snapshot).ok())
        .and_then(|snapshot| auth_refresh_token(&snapshot).map(str::to_string));

    // Legacy snapshots without any workspace id: fall back to the refresh
    // token, then email.
    if let (Some(local_refresh_token), Some(account_refresh_token)) =
        (local_refresh_token, account_refresh_token.as_deref())
    {
        if local_refresh_token == account_refresh_token {
            return true;
        }
    }

    if let (Some(local_email), Some(account_email)) =
        (local_email.as_deref(), account.email.as_deref())
    {
        if local_email == account_email.trim().to_ascii_lowercase() {
            return true;
        }
    }

    false
}

fn should_show_virtual_local_account(
    persisted_accounts: &[CodexOfficialAccount],
    local_auth: &Value,
) -> bool {
    if !auth_has_official_runtime(local_auth) {
        return false;
    }

    !persisted_accounts
        .iter()
        .any(|account| official_account_identity_matches_auth(account, local_auth))
}

fn parse_remaining_percent_from_window(window: &Value) -> Option<f64> {
    if !window.is_object() {
        return None;
    }
    if let Some(used_percent) = window
        .get("used_percent")
        .and_then(Value::as_f64)
        .or_else(|| window.get("usedPercent").and_then(Value::as_f64))
    {
        return Some((100.0 - used_percent).clamp(0.0, 100.0));
    }

    let remaining = window
        .get("remaining_count")
        .and_then(Value::as_f64)
        .or_else(|| window.get("remainingCount").and_then(Value::as_f64));
    let total = window
        .get("total_count")
        .and_then(Value::as_f64)
        .or_else(|| window.get("totalCount").and_then(Value::as_f64));
    match (remaining, total) {
        (Some(remaining), Some(total)) if total > 0.0 => {
            Some((remaining / total * 100.0).clamp(0.0, 100.0))
        }
        _ => None,
    }
}

fn parse_remaining_percent_from_rate_window(window: RateWindowRef<'_>) -> Option<f64> {
    parse_remaining_percent_from_window(window.value).or_else(|| {
        let exhausted = window.limit_reached.unwrap_or(false) || window.allowed == Some(false);
        if exhausted && extract_reset_timestamp(window.value).is_some() {
            Some(0.0)
        } else {
            None
        }
    })
}

fn format_percent_label(value: f64) -> String {
    format!("{:.0}%", value.clamp(0.0, 100.0))
}

#[derive(Debug, Default)]
struct ResolvedRateWindows<'a> {
    primary: Option<RateWindowRef<'a>>,
    secondary: Option<RateWindowRef<'a>>,
    monthly: Option<RateWindowRef<'a>>,
    all: Vec<RateWindowRef<'a>>,
}

#[derive(Debug, Clone, Copy)]
struct RateLimitSource<'a> {
    value: &'a Value,
    limit_reached: Option<bool>,
    allowed: Option<bool>,
}

#[derive(Debug, Clone, Copy)]
struct RateWindowRef<'a> {
    value: &'a Value,
    limit_reached: Option<bool>,
    allowed: Option<bool>,
}

fn looks_like_rate_window(value: &Value) -> bool {
    if !value.is_object() {
        return false;
    }

    extract_limit_window_seconds(value).is_some()
        || value.get("used_percent").is_some()
        || value.get("usedPercent").is_some()
        || value.get("remaining_count").is_some()
        || value.get("remainingCount").is_some()
        || value.get("total_count").is_some()
        || value.get("totalCount").is_some()
        || value.get("reset_at").is_some()
        || value.get("resetAt").is_some()
        || value.get("resets_at").is_some()
        || value.get("resetsAt").is_some()
        || value.get("reset_after_seconds").is_some()
        || value.get("resetAfterSeconds").is_some()
        || value.get("resets_in_seconds").is_some()
        || value.get("resetsInSeconds").is_some()
}

fn json_bool(value: Option<&Value>) -> Option<bool> {
    match value {
        Some(Value::Bool(value)) => Some(*value),
        Some(Value::String(value)) => match value.trim().to_ascii_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn rate_limit_source_from_value(value: &Value) -> RateLimitSource<'_> {
    RateLimitSource {
        value,
        limit_reached: json_bool(
            value
                .get("limit_reached")
                .or_else(|| value.get("limitReached")),
        ),
        allowed: json_bool(value.get("allowed")),
    }
}

fn push_unique_rate_limit_source<'a>(
    sources: &mut Vec<RateLimitSource<'a>>,
    source: Option<&'a Value>,
) {
    if let Some(source) = source.filter(|value| value.is_object()) {
        if !sources
            .iter()
            .any(|existing| std::ptr::eq(existing.value, source))
        {
            sources.push(rate_limit_source_from_value(source));
        }
    }
}

fn first_rate_window_with_aliases<'a>(
    source: RateLimitSource<'a>,
    aliases: &[&str],
) -> Option<RateWindowRef<'a>> {
    aliases
        .iter()
        .find_map(|key| source.value.get(*key))
        .filter(|value| looks_like_rate_window(value))
        .map(|value| RateWindowRef {
            value,
            limit_reached: source.limit_reached,
            allowed: source.allowed,
        })
}

fn push_unique_rate_window<'a>(
    windows: &mut Vec<RateWindowRef<'a>>,
    window: Option<RateWindowRef<'a>>,
) {
    if let Some(window) = window.filter(|window| looks_like_rate_window(window.value)) {
        if !windows
            .iter()
            .any(|existing| std::ptr::eq(existing.value, window.value))
        {
            windows.push(window);
        }
    }
}

fn resolve_rate_windows(body: &Value) -> ResolvedRateWindows<'_> {
    let rate_limit = body
        .get("rate_limit")
        .or_else(|| body.get("rateLimit"))
        .unwrap_or(body);
    let mut sources = Vec::new();
    push_unique_rate_limit_source(&mut sources, Some(rate_limit));
    if !std::ptr::eq(rate_limit, body) {
        push_unique_rate_limit_source(&mut sources, Some(body));
    }
    if let Some(additional_rate_limits) = body
        .get("additional_rate_limits")
        .or_else(|| body.get("additionalRateLimits"))
        .and_then(Value::as_array)
    {
        for entry in additional_rate_limits {
            if let Some(entry_rate_limit) = entry
                .get("rate_limit")
                .or_else(|| entry.get("rateLimit"))
                .filter(|value| value.is_object())
            {
                push_unique_rate_limit_source(&mut sources, Some(entry_rate_limit));
            } else {
                push_unique_rate_limit_source(&mut sources, Some(entry));
            }
        }
    }

    let primary_aliases = [
        "primary_window",
        "primaryWindow",
        "five_hour",
        "5_hour_window",
        "fiveHourWindow",
    ];
    let secondary_aliases = [
        "secondary_window",
        "secondaryWindow",
        "seven_day",
        "weekly_window",
        "weeklyWindow",
    ];
    let monthly_aliases = [
        "monthly_window",
        "monthlyWindow",
        "month_window",
        "monthWindow",
        "thirty_day",
        "thirtyDay",
        "thirty_day_window",
        "thirtyDayWindow",
    ];
    let all_aliases = [
        "primary_window",
        "primaryWindow",
        "secondary_window",
        "secondaryWindow",
        "five_hour",
        "5_hour_window",
        "fiveHourWindow",
        "seven_day",
        "weekly_window",
        "weeklyWindow",
        "monthly_window",
        "monthlyWindow",
        "month_window",
        "monthWindow",
        "thirty_day",
        "thirtyDay",
        "thirty_day_window",
        "thirtyDayWindow",
    ];

    let primary = sources
        .iter()
        .find_map(|source| first_rate_window_with_aliases(*source, &primary_aliases));
    let secondary = sources
        .iter()
        .find_map(|source| first_rate_window_with_aliases(*source, &secondary_aliases));
    let monthly = sources
        .iter()
        .find_map(|source| first_rate_window_with_aliases(*source, &monthly_aliases));

    let mut all = Vec::new();
    push_unique_rate_window(&mut all, primary);
    push_unique_rate_window(&mut all, secondary);
    push_unique_rate_window(&mut all, monthly);
    for source in sources {
        for key in all_aliases {
            push_unique_rate_window(
                &mut all,
                source.value.get(key).map(|value| RateWindowRef {
                    value,
                    limit_reached: source.limit_reached,
                    allowed: source.allowed,
                }),
            );
        }
        if let Some(object) = source.value.as_object() {
            for value in object.values() {
                push_unique_rate_window(
                    &mut all,
                    Some(RateWindowRef {
                        value,
                        limit_reached: source.limit_reached,
                        allowed: source.allowed,
                    }),
                );
            }
        }
    }

    ResolvedRateWindows {
        primary,
        secondary,
        monthly,
        all,
    }
}

fn extract_limit_window_seconds(window: &Value) -> Option<i64> {
    window
        .get("limit_window_seconds")
        .or_else(|| window.get("limitWindowSeconds"))
        .and_then(Value::as_i64)
}

fn is_month_window_seconds(seconds: i64) -> bool {
    (MONTH_WINDOW_MIN_SECONDS..=MONTH_WINDOW_MAX_SECONDS).contains(&seconds)
}

fn is_selected_window(candidate: RateWindowRef<'_>, selected: Option<RateWindowRef<'_>>) -> bool {
    match selected {
        Some(selected) => std::ptr::eq(candidate.value, selected.value),
        None => false,
    }
}

fn classify_rate_windows(
    body: &Value,
) -> (
    Option<RateWindowRef<'_>>,
    Option<RateWindowRef<'_>>,
    Option<RateWindowRef<'_>>,
) {
    let resolved_windows = resolve_rate_windows(body);
    let mut short_window = None;
    let mut weekly_window = None;
    let mut monthly_window = None;

    for window in resolved_windows.all.iter().copied() {
        match extract_limit_window_seconds(window.value) {
            Some(FIVE_HOUR_WINDOW_SECONDS) if short_window.is_none() => {
                short_window = Some(window);
            }
            Some(WEEK_WINDOW_SECONDS) if weekly_window.is_none() => {
                weekly_window = Some(window);
            }
            Some(seconds) if is_month_window_seconds(seconds) && monthly_window.is_none() => {
                monthly_window = Some(window);
            }
            _ => {}
        }
    }

    if monthly_window.is_none() {
        monthly_window = resolved_windows.monthly;
    }
    if short_window.is_none() {
        short_window = resolved_windows.primary.filter(|window| {
            !is_selected_window(*window, weekly_window)
                && !is_selected_window(*window, monthly_window)
        });
    }
    if weekly_window.is_none() {
        weekly_window = resolved_windows.secondary.filter(|window| {
            !is_selected_window(*window, short_window)
                && !is_selected_window(*window, monthly_window)
        });
    }

    (short_window, weekly_window, monthly_window)
}

fn extract_reset_timestamp_at(window: &Value, now_timestamp: i64) -> Option<i64> {
    if let Some(reset_at) = window
        .get("reset_at")
        .or_else(|| window.get("resetAt"))
        .or_else(|| window.get("resets_at"))
        .or_else(|| window.get("resetsAt"))
        .and_then(Value::as_i64)
    {
        return Some(reset_at);
    }

    window
        .get("reset_after_seconds")
        .or_else(|| window.get("resetAfterSeconds"))
        .or_else(|| window.get("resets_in_seconds"))
        .or_else(|| window.get("resetsInSeconds"))
        .and_then(Value::as_i64)
        .filter(|seconds| *seconds > 0)
        .and_then(|seconds| now_timestamp.checked_add(seconds))
}

fn extract_reset_timestamp(window: &Value) -> Option<i64> {
    extract_reset_timestamp_at(window, Local::now().timestamp())
}

fn plan_type_has_short_window(plan_type: Option<&str>) -> bool {
    !matches!(
        plan_type
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("free" | "pro" | "prolite" | "pro_lite")
    )
}

fn usage_plan_type_from_auth(auth_snapshot: &Value) -> Option<String> {
    auth_snapshot
        .pointer("/tokens/id_token")
        .and_then(|value| value.as_str())
        .map(parse_id_token)
        .and_then(|parsed| parsed.plan_type)
}

fn usage_account_id_from_auth(auth_snapshot: &Value) -> Option<String> {
    auth_snapshot
        .pointer("/tokens/account_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            auth_snapshot
                .pointer("/tokens/id_token")
                .and_then(|value| value.as_str())
                .map(parse_id_token)
                .and_then(|parsed| parsed.account_id)
        })
}

fn extract_reset_credits_available(body: &Value) -> Option<i64> {
    let container = body
        .get("rate_limit_reset_credits")
        .or_else(|| body.get("rateLimitResetCredits"))
        .or_else(|| {
            body.get("data").and_then(|data| {
                data.get("rate_limit_reset_credits")
                    .or_else(|| data.get("rateLimitResetCredits"))
            })
        })?;

    container
        .get("available_count")
        .or_else(|| container.get("availableCount"))
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_u64().and_then(|raw| i64::try_from(raw).ok()))
        })
        .filter(|count| *count >= 0)
}

#[derive(Debug, Deserialize)]
struct CodexResetCreditsResponse {
    #[serde(default)]
    credits: Vec<CodexResetCreditEntry>,
}

#[derive(Debug, Deserialize)]
struct CodexResetCreditEntry {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
}

/// Parse `wham/rate-limit-reset-credits`. `available_count` is not trusted:
/// only entries with `status == "available"` and an unexpired expiry count.
/// Earliest expiry sorts first and entries without an expiry sort last.
fn parse_codex_reset_credits(
    raw: &[u8],
    now: chrono::DateTime<chrono::Utc>,
) -> Option<Vec<Option<String>>> {
    let body: CodexResetCreditsResponse = serde_json::from_slice(raw).ok()?;
    let mut expiries: Vec<Option<chrono::DateTime<chrono::Utc>>> = body
        .credits
        .into_iter()
        .filter(|credit| credit.status.as_deref() == Some("available"))
        .filter_map(|credit| match credit.expires_at {
            None => Some(None),
            // An unparseable expiry is shown as "no expiry" instead of being
            // dropped: showing a credit once too often beats hiding it.
            Some(raw) => match chrono::DateTime::parse_from_rfc3339(&raw) {
                Ok(at) => {
                    let at = at.with_timezone(&chrono::Utc);
                    (at > now).then_some(Some(at))
                }
                Err(_) => Some(None),
            },
        })
        .collect();
    expiries.sort_by_key(|at| (at.is_none(), *at));
    Some(
        expiries
            .into_iter()
            .map(|at| at.map(|at| at.to_rfc3339()))
            .collect(),
    )
}

/// Best-effort fetch of reset-card expiries. Any failure returns `None` so it
/// never breaks the main usage request.
async fn query_codex_reset_credits(
    db: &crate::db::SqliteDbState,
    access_token: &str,
    account_id: Option<&str>,
) -> Option<Vec<Option<String>>> {
    let url = codex_reset_credits_url()?;
    let client = crate::http_client::client_with_timeout(db, 8).await.ok()?;
    let mut request = client
        .get(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AI-Toolbox Codex OAuth",
        )
        .header("Accept", "application/json")
        .header("OpenAI-Beta", "codex-1");
    if let Some(account_id) = account_id
        .map(str::trim)
        .filter(|account_id| !account_id.is_empty())
    {
        request = request.header("Chatgpt-Account-Id", account_id);
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            log::debug!("Codex reset credits query failed: {error}");
            return None;
        }
    };
    let status = response.status();
    if !status.is_success() {
        log::debug!("Codex reset credits query failed: HTTP status {status}");
        return None;
    }
    let raw = match response.bytes().await {
        Ok(raw) => raw,
        Err(error) => {
            log::debug!("Failed to read Codex reset credits response: {error}");
            return None;
        }
    };
    let parsed = parse_codex_reset_credits(&raw, chrono::Utc::now());
    if parsed.is_none() {
        log::debug!("Failed to parse Codex reset credits response");
    }
    parsed
}

fn extract_codex_credits(body: &Value) -> Option<CodexCredits> {
    // Same tolerance as extract_reset_credits_available: the field can arrive
    // top-level or under a `data` wrapper, in either naming style. Narrowness
    // here is not harmless — a successful read that parses to None clears the
    // stored balance.
    let credits = body
        .get("credits")
        .or_else(|| body.get("data").and_then(|data| data.get("credits")))?
        .as_object()?;
    let has_credits = credits
        .get("has_credits")
        .or_else(|| credits.get("hasCredits"))
        .and_then(Value::as_bool);
    let unlimited = credits.get("unlimited").and_then(Value::as_bool);
    let balance = credits
        .get("balance")
        .and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
        })
        .filter(|balance| balance.is_finite());
    // Do not turn an absent/malformed response into zero. Negative balances are
    // valid: concurrent Codex tasks can temporarily spend beyond the balance.
    (has_credits.is_some() || unlimited.is_some() || balance.is_some()).then_some(CodexCredits {
        has_credits,
        unlimited,
        balance,
    })
}

fn parse_usage_snapshot(body: &Value, plan_type: Option<&str>) -> UsageSnapshot {
    let (short_window, weekly_window, monthly_window) = classify_rate_windows(body);
    // Usage reports the current tier; native credential metadata can be stale.
    let plan_type = body
        .get("plan_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|plan| !plan.is_empty())
        .or(plan_type);
    let has_short_window = plan_type_has_short_window(plan_type);
    let effective_weekly_window = if has_short_window {
        weekly_window
    } else {
        // Legacy primary windows without durations are weekly for no-5h tiers.
        // Never relabel an explicitly timed 5h window as weekly.
        weekly_window
            .or(short_window.filter(|window| extract_limit_window_seconds(window.value).is_none()))
    };

    UsageSnapshot {
        limit_short_label: has_short_window.then(|| "5h".to_string()),
        limit_5h_text: if has_short_window {
            short_window
                .and_then(parse_remaining_percent_from_rate_window)
                .map(format_percent_label)
        } else {
            None
        },
        limit_weekly_text: effective_weekly_window
            .and_then(parse_remaining_percent_from_rate_window)
            .map(format_percent_label),
        limit_monthly_text: monthly_window
            .and_then(parse_remaining_percent_from_rate_window)
            .map(format_percent_label),
        limit_5h_reset_at: if has_short_window {
            short_window.and_then(extract_reset_timestamp_unless_unused)
        } else {
            None
        },
        limit_weekly_reset_at: effective_weekly_window
            .and_then(extract_reset_timestamp_unless_unused),
        limit_monthly_reset_at: monthly_window.and_then(extract_reset_timestamp_unless_unused),
        reset_credits_available: extract_reset_credits_available(body),
        reset_credits_expires_at: None,
        credits: extract_codex_credits(body),
    }
}

/// Upstream fills `reset_at` with "now + window length" for windows with zero
/// usage, which would render a bogus countdown. Hide that placeholder only when
/// the window explicitly reports `used_percent == 0.0`; windows whose zero
/// usage was inferred (limit reached hints / remaining counts) keep theirs.
fn extract_reset_timestamp_unless_unused(window: RateWindowRef<'_>) -> Option<i64> {
    let reported_used_percent = window
        .value
        .get("used_percent")
        .or_else(|| window.value.get("usedPercent"))
        .and_then(Value::as_f64);
    if reported_used_percent == Some(0.0) {
        return None;
    }
    extract_reset_timestamp(window.value)
}

/// Outcome of one usage request. The HTTP status is kept so the caller can
/// distinguish "the token was rejected" from timeouts, rate limits and 5xx.
struct UsageRequestError {
    status: Option<u16>,
    message: String,
}

impl UsageRequestError {
    fn is_unauthorized(&self) -> bool {
        self.status == Some(reqwest::StatusCode::UNAUTHORIZED.as_u16())
    }
}

async fn request_usage_body_snapshot(
    db: &crate::db::SqliteDbState,
    access_token: &str,
    account_id: Option<&str>,
    plan_type: Option<&str>,
) -> Result<UsageSnapshot, UsageRequestError> {
    let client = crate::http_client::client_with_timeout(db, 20)
        .await
        .map_err(|message| UsageRequestError {
            status: None,
            message,
        })?;

    let mut request = client
        .get(codex_usage_url())
        .header("Authorization", format!("Bearer {access_token}"))
        .header(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AI-Toolbox Codex OAuth",
        )
        .header("Content-Type", "application/json");
    if let Some(account_id) = account_id
        .map(str::trim)
        .filter(|account_id| !account_id.is_empty())
    {
        request = request.header("Chatgpt-Account-Id", account_id);
    }

    let response = request.send().await.map_err(|error| UsageRequestError {
        status: None,
        message: format!("Failed to fetch usage: {error}"),
    })?;
    let status = response.status();
    if !status.is_success() {
        return Err(UsageRequestError {
            status: Some(status.as_u16()),
            message: format!("Codex usage request failed: HTTP status {status}"),
        });
    }

    let body = response
        .json::<Value>()
        .await
        .map_err(|error| UsageRequestError {
            status: Some(status.as_u16()),
            message: format!("Failed to parse usage response: {error}"),
        })?;
    Ok(parse_usage_snapshot(&body, plan_type))
}

async fn request_usage_snapshot(
    db: &crate::db::SqliteDbState,
    access_token: &str,
    account_id: Option<&str>,
    plan_type: Option<&str>,
) -> Result<UsageSnapshot, UsageRequestError> {
    let (usage_result, reset_credits) = tokio::join!(
        request_usage_body_snapshot(db, access_token, account_id, plan_type),
        query_codex_reset_credits(db, access_token, account_id)
    );
    let mut snapshot = usage_result?;
    match reset_credits {
        Some(expires_at) => {
            snapshot.reset_credits_available = Some(expires_at.len() as i64);
            snapshot.reset_credits_expires_at = Some(expires_at);
        }
        None => {
            // Keep the `wham/usage.rate_limit_reset_credits.available_count`
            // fallback parsed above when the dedicated endpoint fails.
            snapshot.reset_credits_expires_at = None;
        }
    }
    Ok(snapshot)
}

pub(crate) async fn fetch_usage_snapshot(
    db: &crate::db::SqliteDbState,
    access_token: &str,
    account_id: Option<&str>,
    plan_type: Option<&str>,
) -> Result<UsageSnapshot, String> {
    request_usage_snapshot(db, access_token, account_id, plan_type)
        .await
        .map_err(|error| error.message)
}

fn build_account_content_from_auth_snapshot(
    provider_id: &str,
    auth_snapshot: &Value,
    usage_snapshot: Option<&UsageSnapshot>,
    name_override: Option<&str>,
) -> Result<CodexOfficialAccountContent, String> {
    let parsed = auth_snapshot
        .pointer("/tokens/id_token")
        .and_then(|value| value.as_str())
        .map(parse_id_token)
        .unwrap_or_default();
    let now = Local::now().to_rfc3339();
    let account_id = auth_snapshot
        .pointer("/tokens/account_id")
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
        .or(parsed.account_id.clone());
    let email = parsed.email.clone();
    let display_name = name_override
        .map(|value| value.to_string())
        .or_else(|| email.clone())
        .or_else(|| account_id.clone())
        .unwrap_or_else(|| "official-account".to_string());

    Ok(CodexOfficialAccountContent {
        provider_id: provider_id.to_string(),
        name: display_name,
        kind: "oauth".to_string(),
        email,
        auth_snapshot: serde_json::to_string(auth_snapshot)
            .map_err(|error| format!("Failed to serialize account auth snapshot: {error}"))?,
        auth_mode: auth_snapshot
            .get("auth_mode")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        account_id,
        plan_type: parsed.plan_type,
        last_refresh: auth_snapshot
            .get("last_refresh")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        limit_short_label: usage_snapshot.and_then(|snapshot| snapshot.limit_short_label.clone()),
        limit_5h_text: usage_snapshot.and_then(|snapshot| snapshot.limit_5h_text.clone()),
        limit_weekly_text: usage_snapshot.and_then(|snapshot| snapshot.limit_weekly_text.clone()),
        limit_monthly_text: usage_snapshot.and_then(|snapshot| snapshot.limit_monthly_text.clone()),
        limit_5h_reset_at: usage_snapshot.and_then(|snapshot| snapshot.limit_5h_reset_at),
        limit_weekly_reset_at: usage_snapshot.and_then(|snapshot| snapshot.limit_weekly_reset_at),
        limit_monthly_reset_at: usage_snapshot.and_then(|snapshot| snapshot.limit_monthly_reset_at),
        reset_credits_available: usage_snapshot
            .and_then(|snapshot| snapshot.reset_credits_available),
        reset_credits_expires_at: usage_snapshot
            .and_then(|snapshot| snapshot.reset_credits_expires_at.clone()),
        credits: usage_snapshot.and_then(|snapshot| snapshot.credits.clone()),
        last_limits_fetched_at: usage_snapshot.map(|_| now.clone()),
        last_error: None,
        sort_index: None,
        is_applied: false,
        created_at: now.clone(),
        updated_at: now,
    })
}

async fn save_official_account(
    db: &crate::db::SqliteDbState,
    content: &CodexOfficialAccountContent,
) -> Result<CodexOfficialAccount, String> {
    let account_id = db_new_id();
    let payload = adapter::to_db_value_official_account(content);
    db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliOfficialAccount(Cli::Codex),
            &account_id,
            &payload,
        )
    })?;
    load_official_account(db, &account_id).await
}

async fn find_matching_official_account(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
    auth: &Value,
) -> Result<Option<CodexOfficialAccount>, String> {
    let accounts = list_persisted_official_accounts(db, provider_id).await?;
    Ok(accounts
        .into_iter()
        .find(|account| official_account_identity_matches_auth(account, auth)))
}

async fn update_official_account_apply_status(
    db: &crate::db::SqliteDbState,
    account_id: Option<&str>,
) -> Result<(), String> {
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(
            conn,
            DbTable::CliOfficialAccount(Cli::Codex),
            account_id,
            &now,
        )
    })?;

    Ok(())
}

async fn load_official_account(
    db: &crate::db::SqliteDbState,
    account_id: &str,
) -> Result<CodexOfficialAccount, String> {
    db.with_conn(|conn| db_get(conn, DbTable::CliOfficialAccount(Cli::Codex), account_id))?
        .map(adapter::from_db_value_official_account)
        .ok_or_else(|| format!("Official account '{}' not found", account_id))
}

async fn persist_usage_snapshot(
    db: &crate::db::SqliteDbState,
    account_id: &str,
    usage_snapshot: &UsageSnapshot,
    last_error: Option<&str>,
) -> Result<CodexOfficialAccount, String> {
    let now = Local::now().to_rfc3339();
    db.with_conn(|conn| {
        db_patch_fields(
            conn,
            DbTable::CliOfficialAccount(Cli::Codex),
            account_id,
            &[
                (
                    "limit_short_label",
                    usage_snapshot
                        .limit_short_label
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                (
                    "limit_5h_text",
                    usage_snapshot
                        .limit_5h_text
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                (
                    "limit_weekly_text",
                    usage_snapshot
                        .limit_weekly_text
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                (
                    "limit_monthly_text",
                    usage_snapshot
                        .limit_monthly_text
                        .clone()
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                ),
                (
                    "limit_5h_reset_at",
                    usage_snapshot
                        .limit_5h_reset_at
                        .map(|value| serde_json::json!(value))
                        .unwrap_or(Value::Null),
                ),
                (
                    "limit_weekly_reset_at",
                    usage_snapshot
                        .limit_weekly_reset_at
                        .map(|value| serde_json::json!(value))
                        .unwrap_or(Value::Null),
                ),
                (
                    "limit_monthly_reset_at",
                    usage_snapshot
                        .limit_monthly_reset_at
                        .map(|value| serde_json::json!(value))
                        .unwrap_or(Value::Null),
                ),
                (
                    "reset_credits_available",
                    usage_snapshot
                        .reset_credits_available
                        .map(|value| serde_json::json!(value))
                        .unwrap_or(Value::Null),
                ),
                (
                    "reset_credits_expires_at",
                    match &usage_snapshot.reset_credits_expires_at {
                        Some(expires_at) => serde_json::to_value(expires_at).map_err(|error| {
                            format!("Failed to serialize Codex reset credits: {error}")
                        })?,
                        None => Value::Null,
                    },
                ),
                (
                    "credits",
                    serde_json::to_value(&usage_snapshot.credits)
                        .map_err(|error| format!("Failed to serialize Codex credits: {error}"))?,
                ),
                ("last_limits_fetched_at", Value::String(now.clone())),
                (
                    "last_error",
                    last_error
                        .map(|value| Value::String(value.to_string()))
                        .unwrap_or(Value::Null),
                ),
                ("updated_at", Value::String(now)),
            ],
        )
        .map(|_| ())
    })?;

    load_official_account(db, account_id).await
}

async fn persist_refreshed_account_snapshot(
    db: &crate::db::SqliteDbState,
    account: &CodexOfficialAccount,
    refreshed_snapshot: &Value,
) -> Result<CodexOfficialAccount, String> {
    let parsed_content = build_account_content_from_auth_snapshot(
        &account.provider_id,
        refreshed_snapshot,
        None,
        Some(&account.name),
    )?;
    let payload = adapter::to_db_value_official_account(&parsed_content);
    db.with_conn(|conn| {
        let fields = [
            "email",
            "auth_snapshot",
            "auth_mode",
            "account_id",
            "plan_type",
            "last_refresh",
            "updated_at",
        ]
        .map(|key| (key, payload.get(key).cloned().unwrap_or(Value::Null)));
        db_patch_fields(
            conn,
            DbTable::CliOfficialAccount(Cli::Codex),
            &account.id,
            &fields,
        )
        .map(|_| ())
    })?;

    load_official_account(db, &account.id).await
}

async fn persist_usage_result(
    db: &SqliteDbState,
    account_id: &str,
    result: Result<UsageSnapshot, String>,
) -> Result<CodexOfficialAccount, String> {
    match result {
        Ok(snapshot) => persist_usage_snapshot(db, account_id, &snapshot, None).await,
        Err(error) => {
            // A failed read is neither a zero balance nor a successful refresh.
            // Keep the old success timestamp, but do not display cached credits.
            db.with_conn(|conn| {
                db_patch_fields(
                    conn,
                    DbTable::CliOfficialAccount(Cli::Codex),
                    account_id,
                    &[
                        ("credits", Value::Null),
                        ("last_error", Value::String(error.clone())),
                        ("updated_at", Value::String(Local::now().to_rfc3339())),
                    ],
                )
                .map(|_| ())
            })
            .map_err(|storage_error| {
                format!("{error}; failed to save usage error: {storage_error}")
            })?;
            Err(error)
        }
    }
}

fn merge_official_runtime_auth(existing_auth: &Value, next_auth: &Value) -> Value {
    let mut merged = existing_auth.as_object().cloned().unwrap_or_default();
    merged.remove("OPENAI_API_KEY");

    for key in ["auth_mode", "last_refresh", "agent_identity"] {
        if let Some(value) = next_auth.get(key) {
            merged.insert(key.to_string(), value.clone());
        }
    }

    if let Some(next_tokens) = next_auth.get("tokens").and_then(Value::as_object) {
        let mut tokens = existing_auth
            .get("tokens")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in next_tokens {
            tokens.insert(key.clone(), value.clone());
        }
        merged.insert("tokens".to_string(), Value::Object(tokens));
    }

    Value::Object(merged)
}

fn extract_token_from_auth_snapshot(auth: &Value, token_kind: &str) -> Result<String, String> {
    let token_pointer = match token_kind {
        "access" => "/tokens/access_token",
        "refresh" => "/tokens/refresh_token",
        _ => return Err("Unsupported official account token kind".to_string()),
    };
    auth.pointer(token_pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("Official account {} token is missing", token_kind))
}

fn copy_text_to_clipboard(value: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let mut clipboard = arboard::Clipboard::new()
            .map_err(|error| format!("Failed to access system clipboard: {error}"))?;
        clipboard
            .set_text(value.to_string())
            .map_err(|error| format!("Failed to copy token to clipboard: {error}"))
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = value;
        Err("unsupported_in_headless: system clipboard is not available in headless mode".to_string())
    }
}

fn assign_provider_id(
    mut account: CodexOfficialAccount,
    provider_id: &str,
) -> CodexOfficialAccount {
    account.provider_id = provider_id.to_string();
    account
}

/// Make `is_applied` follow the live `auth.json`, the only source of truth
/// while an official provider is applied. The flags can drift when an external
/// Codex process rotates credentials or the user signs in outside AI Toolbox.
///
/// The in-memory rows are rewritten first; SQLite is synced best-effort so a
/// read-only list still returns the live truth. A newer runtime credential for
/// the matched account is absorbed into its snapshot, mirroring
/// [`protect_live_official_auth_before_overwrite`].
async fn reconcile_official_accounts_with_live_auth(
    db: &crate::db::SqliteDbState,
    accounts: &mut [CodexOfficialAccount],
    local_auth: &Value,
) {
    let matched_idx = if auth_has_official_runtime(local_auth) {
        accounts
            .iter()
            .position(|account| official_account_identity_matches_auth(account, local_auth))
    } else {
        None
    };

    if let Some(index) = matched_idx {
        if let Ok(stored_auth) = stored_auth_from_account(&accounts[index]) {
            if runtime_credential_is_newer(local_auth, &stored_auth) {
                let persisted =
                    persist_refreshed_account_snapshot(db, &accounts[index], local_auth).await;
                match persisted {
                    Ok(updated) => accounts[index] = updated,
                    Err(error) => log::debug!(
                        "Failed to absorb the rotated Codex credential for account '{}': {error}",
                        accounts[index].id
                    ),
                }
            }
        }
    }

    let is_consistent = accounts
        .iter()
        .enumerate()
        .all(|(index, account)| account.is_applied == (matched_idx == Some(index)));
    let matched_id = matched_idx.map(|index| accounts[index].id.clone());
    for (index, account) in accounts.iter_mut().enumerate() {
        account.is_applied = matched_idx == Some(index);
    }
    if is_consistent {
        return;
    }
    if let Err(error) = update_official_account_apply_status(db, matched_id.as_deref()).await {
        log::debug!(
            "Failed to sync the Codex official account applied state from auth.json: {error}"
        );
    }
}

pub async fn list_codex_official_accounts_for_provider(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<Vec<CodexOfficialAccount>, String> {
    ensure_persisted_provider_id(provider_id)?;
    let provider = query_provider(db, provider_id).await?;
    let mut accounts = list_persisted_official_accounts(db, provider_id).await?;
    let local_auth = match read_auth_json_from_disk(Some(db)).await {
        Ok(local_auth) => local_auth,
        Err(error) => {
            // An unreadable or corrupt auth.json cannot prove which account is
            // live, so keep the persisted flags instead of clearing them.
            log::debug!("Failed to read Codex auth.json while listing official accounts: {error}");
            return Ok(accounts);
        }
    };
    if provider.category != "official" {
        return Ok(accounts);
    }
    // Only an applied official provider may own account `is_applied` flags.
    // A third-party provider keeps any preserved official login in auth.json
    // for the virtual-row display, but must never mark a saved account.
    if provider.is_applied {
        reconcile_official_accounts_with_live_auth(db, &mut accounts, &local_auth).await;
    }
    if should_show_virtual_local_account(&accounts, &local_auth) {
        accounts.push(assign_provider_id(
            build_virtual_local_account(&local_auth),
            provider_id,
        ));
    }
    Ok(accounts)
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_codex_official_accounts(
    state: crate::host::State<'_, SqliteDbState>,
    provider_id: String,
) -> Result<Vec<CodexOfficialAccount>, String> {
    let db = state.db();
    list_codex_official_accounts_for_provider(&db, &provider_id).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn start_codex_official_account_device_auth(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
) -> Result<CodexDeviceAuthStartResult, String> {
    ensure_persisted_provider_id(&provider_id)?;
    let provider = query_provider(state.db(), &provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can add official accounts".to_string());
    }
    if !DEVICE_AUTH_SESSIONS
        .lock()
        .map_err(|_| "Codex device auth session lock is poisoned".to_string())?
        .is_empty()
    {
        return Err("A Codex device authorization session is already active".to_string());
    }

    let client = crate::http_client::client_with_timeout(state.db(), 30).await?;
    let response = client
        .post(CODEX_DEVICE_USER_CODE_URL)
        .json(&serde_json::json!({ "client_id": CODEX_OAUTH_CLIENT_ID }))
        .send()
        .await
        .map_err(|error| format!("Failed to request Codex device code: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("Failed to read Codex device code response: {error}"))?;
    if !status.is_success() {
        return Err(format!(
            "Codex device code request failed ({status}): {body}"
        ));
    }
    let device: CodexDeviceUserCodeResponse = serde_json::from_str(&body)
        .map_err(|error| format!("Failed to parse Codex device code response: {error}"))?;
    if device.device_auth_id.trim().is_empty() || device.user_code.trim().is_empty() {
        return Err("Codex device code response is incomplete".to_string());
    }
    let poll_interval_seconds = match &device.interval {
        Value::Number(value) => value.as_u64().unwrap_or(5),
        Value::String(value) => value.parse::<u64>().unwrap_or(5),
        _ => 5,
    }
    .max(1);
    let session_id = db_new_id();
    let expires_at = chrono::Utc::now().timestamp() + 15 * 60;
    let (cancel_sender, cancel_receiver) = watch::channel(false);
    DEVICE_AUTH_SESSIONS
        .lock()
        .map_err(|_| "Codex device auth session lock is poisoned".to_string())?
        .insert(session_id.clone(), cancel_sender);

    emit_codex_auth_status(&app, &session_id, "waiting_for_user", None, None);
    let poll_session_id = session_id.clone();
    let poll_user_code = device.user_code.clone();
    crate::host::async_runtime::spawn(async move {
        poll_codex_device_auth(
            app,
            poll_session_id,
            provider_id,
            device.device_auth_id,
            poll_user_code,
            poll_interval_seconds,
            expires_at,
            cancel_receiver,
        )
        .await;
    });

    Ok(CodexDeviceAuthStartResult {
        session_id,
        verification_uri: CODEX_DEVICE_VERIFICATION_URL.to_string(),
        user_code: device.user_code,
        expires_at,
        poll_interval_seconds,
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn cancel_codex_official_account_device_auth(session_id: String) -> Result<(), String> {
    if let Some(sender) = DEVICE_AUTH_SESSIONS
        .lock()
        .map_err(|_| "Codex device auth session lock is poisoned".to_string())?
        .remove(&session_id)
    {
        let _ = sender.send(true);
    }
    Ok(())
}

async fn poll_codex_device_auth(
    app: crate::host::AppHandle,
    session_id: String,
    provider_id: String,
    device_auth_id: String,
    user_code: String,
    poll_interval_seconds: u64,
    expires_at: i64,
    mut cancel_receiver: watch::Receiver<bool>,
) {
    let result = async {
        let db_state = app.state::<SqliteDbState>();
        let db = db_state.db();
        let client = crate::http_client::client_with_timeout(db, 30).await?;
        loop {
            if *cancel_receiver.borrow() {
                return Err("cancelled".to_string());
            }
            if chrono::Utc::now().timestamp() >= expires_at {
                return Err("expired".to_string());
            }
            let response = client
                .post(CODEX_DEVICE_TOKEN_URL)
                .json(&serde_json::json!({
                    "device_auth_id": device_auth_id,
                    "user_code": user_code,
                }))
                .send()
                .await
                .map_err(|error| format!("Failed to poll Codex device authorization: {error}"))?;
            let status = response.status();
            let body = response
                .text()
                .await
                .map_err(|error| format!("Failed to read Codex device authorization: {error}"))?;
            if status.is_success() {
                let token: CodexDeviceTokenResponse = serde_json::from_str(&body)
                    .map_err(|error| format!("Invalid Codex device token response: {error}"))?;
                if token.authorization_code.trim().is_empty()
                    || token.code_verifier.trim().is_empty()
                {
                    return Err("Codex device token response is incomplete".to_string());
                }
                let existing_auth = read_auth_json_from_disk(Some(&db)).await?;
                let token_response = exchange_authorization_code(
                    db,
                    &token.authorization_code,
                    CODEX_DEVICE_REDIRECT_URI,
                    &token.code_verifier,
                )
                .await?;
                let auth_snapshot = build_auth_snapshot(&token_response, Some(&existing_auth))?;
                let content = build_account_content_from_auth_snapshot(
                    &provider_id,
                    &auth_snapshot,
                    None,
                    None,
                )?;
                let account = save_official_account(db, &content).await?;
                login_stash::stash_forget(&codex_login_stash_path(), &auth_snapshot);
                return Ok(account.id);
            }
            if status.as_u16() != 403 && status.as_u16() != 404 {
                return Err(format!(
                    "Codex device authorization failed ({status}): {body}"
                ));
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(poll_interval_seconds)) => {}
                changed = cancel_receiver.changed() => {
                    if changed.is_ok() && *cancel_receiver.borrow() {
                        return Err("cancelled".to_string());
                    }
                }
            }
        }
    }
    .await;

    DEVICE_AUTH_SESSIONS
        .lock()
        .ok()
        .and_then(|mut sessions| sessions.remove(&session_id));
    match result {
        Ok(account_id) => {
            emit_codex_auth_status(&app, &session_id, "authorized", None, Some(account_id));
            let _ = app.emit("config-changed", "window");
        }
        Err(error) if error == "cancelled" || error == "expired" => {
            emit_codex_auth_status(&app, &session_id, &error, None, None);
        }
        Err(error) => emit_codex_auth_status(&app, &session_id, "error", Some(error), None),
    }
}

fn emit_codex_auth_status(
    app: &crate::host::AppHandle,
    session_id: &str,
    status: &str,
    message: Option<String>,
    account_id: Option<String>,
) {
    let _ = app.emit(
        "codex-auth-status",
        CodexAuthStatusEvent {
            session_id: session_id.to_string(),
            status: status.to_string(),
            message,
            account_id,
        },
    );
}

#[ai_toolbox_rpc_macros::command]
pub async fn start_codex_official_account_oauth(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
) -> Result<CodexBrowserOAuthStartResult, String> {
    let db = state.db();
    ensure_persisted_provider_id(&provider_id)?;
    let provider = query_provider(&db, &provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can add official accounts".to_string());
    }

    // Only one browser session may own the callback listener. An abandoned
    // session would otherwise keep stealing the OAuth redirect (and its
    // listener can pin port 1455 for the whole timeout).
    let previous_senders: Vec<_> = BROWSER_OAUTH_SESSIONS
        .lock()
        .map_err(|_| "Codex browser OAuth session lock is poisoned".to_string())?
        .drain()
        .map(|(_, sender)| sender)
        .collect();
    let had_previous_session = !previous_senders.is_empty();
    for cancel_sender in previous_senders {
        let _ = cancel_sender.send(true);
    }
    if had_previous_session {
        // Give the blocking accept loop one polling cycle to drop the old
        // listener before trying the default port again.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let oauth_state = generate_random_urlsafe(32);
    let (code_verifier, code_challenge) = generate_pkce_pair();
    let (oauth_listener, callback_port) = bind_oauth_listener()?;
    let redirect_uri = build_oauth_redirect_uri(callback_port);
    let authorize_url = build_codex_authorize_url(&redirect_uri, &oauth_state, &code_challenge);
    let session_id = db_new_id();
    let expires_at = chrono::Utc::now().timestamp() + 300;
    let (cancel_sender, cancel_receiver) = watch::channel(false);
    BROWSER_OAUTH_SESSIONS
        .lock()
        .map_err(|_| "Codex browser OAuth session lock is poisoned".to_string())?
        .insert(session_id.clone(), cancel_sender);
    crate::coding::oauth_relay::register_oauth_callback(
        &oauth_state,
        "codex",
        callback_port,
        CODEX_OAUTH_CALLBACK_PATH,
    );

    // The front end offers "open browser" and "copy authorization link"; the
    // backend must not force a popup (incognito / multi-profile windows).
    emit_codex_auth_status(&app, &session_id, "waiting_for_user", None, None);

    let flow_session_id = session_id.clone();
    crate::host::async_runtime::spawn(async move {
        run_codex_browser_oauth(
            app,
            flow_session_id,
            provider_id,
            oauth_state,
            code_verifier,
            redirect_uri,
            oauth_listener,
            expires_at,
            cancel_receiver,
        )
        .await;
    });

    Ok(CodexBrowserOAuthStartResult {
        session_id,
        authorize_url,
        expires_at,
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn cancel_codex_official_account_oauth(session_id: String) -> Result<(), String> {
    if let Some(cancel_sender) = BROWSER_OAUTH_SESSIONS
        .lock()
        .map_err(|_| "Codex browser OAuth session lock is poisoned".to_string())?
        .remove(&session_id)
    {
        let _ = cancel_sender.send(true);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_codex_browser_oauth(
    app: crate::host::AppHandle,
    session_id: String,
    provider_id: String,
    oauth_state: String,
    code_verifier: String,
    redirect_uri: String,
    oauth_listener: TcpListener,
    expires_at: i64,
    cancel_receiver: watch::Receiver<bool>,
) {
    let remaining_seconds = (expires_at - chrono::Utc::now().timestamp()).max(0) as u64;
    let result: Result<String, String> = async {
        let db_state = app.state::<SqliteDbState>();
        let db = db_state.db();
        let callback_state = oauth_state.clone();
        let callback_result = tokio::task::spawn_blocking(move || {
            wait_for_oauth_callback_with_cancel(
                oauth_listener,
                &oauth_state,
                Duration::from_secs(remaining_seconds),
                cancel_receiver,
            )
        })
        .await
        .map_err(|error| format!("OAuth callback task failed: {error}"));
        crate::coding::oauth_relay::unregister_oauth_callback(&callback_state);
        let authorization_code = callback_result??;

        let existing_auth = read_auth_json_from_disk(Some(&db)).await?;
        let token_response =
            exchange_authorization_code(&db, &authorization_code, &redirect_uri, &code_verifier)
                .await?;
        let auth_snapshot = build_auth_snapshot(&token_response, Some(&existing_auth))?;
        let plan_type = usage_plan_type_from_auth(&auth_snapshot);
        let usage_account_id = usage_account_id_from_auth(&auth_snapshot);
        let usage_snapshot = fetch_usage_snapshot(
            &db,
            &token_response.access_token,
            usage_account_id.as_deref(),
            plan_type.as_deref(),
        )
        .await
        .ok();
        let content = build_account_content_from_auth_snapshot(
            &provider_id,
            &auth_snapshot,
            usage_snapshot.as_ref(),
            None,
        )?;
        let account = save_official_account(&db, &content).await?;
        login_stash::stash_forget(&codex_login_stash_path(), &auth_snapshot);
        Ok(account.id)
    }
    .await;

    let _ = BROWSER_OAUTH_SESSIONS
        .lock()
        .ok()
        .and_then(|mut sessions| sessions.remove(&session_id));
    match result {
        Ok(account_id) => {
            emit_codex_auth_status(&app, &session_id, "authorized", None, Some(account_id));
            let _ = app.emit("config-changed", "window");
        }
        Err(error) if error == "cancelled" || error == "expired" => {
            emit_codex_auth_status(&app, &session_id, &error, None, None);
        }
        Err(error) => emit_codex_auth_status(&app, &session_id, "error", Some(error), None),
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn save_codex_official_local_account(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
) -> Result<CodexOfficialAccount, String> {
    let db = state.db();
    ensure_persisted_provider_id(&provider_id)?;
    let provider = query_provider(&db, &provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can save local official accounts".to_string());
    }

    let local_auth = read_auth_json_from_disk(Some(&db)).await?;
    if !auth_has_official_runtime(&local_auth) {
        return Err("Current local auth.json does not contain an official Codex login".to_string());
    }

    if let Some(existing_account) =
        find_matching_official_account(&db, &provider_id, &local_auth).await?
    {
        if provider.is_applied {
            update_official_account_apply_status(&db, Some(&existing_account.id)).await?;
        }
        login_stash::stash_forget(&codex_login_stash_path(), &local_auth);
        let _ = app.emit("config-changed", "window");
        return load_official_account(&db, &existing_account.id).await;
    }

    let usage_plan_type = usage_plan_type_from_auth(&local_auth);
    let usage_account_id = usage_account_id_from_auth(&local_auth);
    let usage_snapshot = local_auth
        .pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|access_token| async {
            fetch_usage_snapshot(
                &db,
                access_token,
                usage_account_id.as_deref(),
                usage_plan_type.as_deref(),
            )
            .await
        });

    let usage_snapshot = match usage_snapshot {
        Some(request) => request.await.ok(),
        None => None,
    };

    let mut content = build_account_content_from_auth_snapshot(
        &provider_id,
        &local_auth,
        usage_snapshot.as_ref(),
        None,
    )?;
    content.is_applied = provider.is_applied;

    let account = save_official_account(&db, &content).await?;
    if provider.is_applied {
        update_official_account_apply_status(&db, Some(&account.id)).await?;
    }
    login_stash::stash_forget(&codex_login_stash_path(), &local_auth);

    let _ = app.emit("config-changed", "window");
    load_official_account(&db, &account.id).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn import_codex_official_account_auth_json(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
    auth_json: String,
) -> Result<CodexOfficialAccount, String> {
    let db = state.db();
    ensure_persisted_provider_id(&provider_id)?;
    let provider = query_provider(&db, &provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can import official accounts".to_string());
    }

    let auth = parse_imported_auth_json(&auth_json)?;
    if let Some(existing_account) = find_matching_official_account(&db, &provider_id, &auth).await?
    {
        login_stash::stash_forget(&codex_login_stash_path(), &auth);
        let _ = app.emit("config-changed", "window");
        return load_official_account(&db, &existing_account.id).await;
    }

    let usage_plan_type = usage_plan_type_from_auth(&auth);
    let usage_account_id = usage_account_id_from_auth(&auth);
    let usage_snapshot = auth
        .pointer("/tokens/access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|access_token| async {
            fetch_usage_snapshot(
                &db,
                access_token,
                usage_account_id.as_deref(),
                usage_plan_type.as_deref(),
            )
            .await
        });
    let usage_snapshot = match usage_snapshot {
        Some(request) => request.await.ok(),
        None => None,
    };

    let content = build_account_content_from_auth_snapshot(
        &provider_id,
        &auth,
        usage_snapshot.as_ref(),
        None,
    )?;
    let account = save_official_account(&db, &content).await?;
    login_stash::stash_forget(&codex_login_stash_path(), &auth);
    let _ = app.emit("config-changed", "window");
    Ok(account)
}

#[ai_toolbox_rpc_macros::command]
pub async fn apply_codex_official_account(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
    account_id: String,
) -> Result<(), String> {
    let db = state.db();
    ensure_persisted_provider_id(&provider_id)?;
    let provider = query_provider(&db, &provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can apply official accounts".to_string());
    }
    if provider.is_disabled {
        return Err(format!(
            "Provider '{}' is disabled and cannot be applied",
            provider_id
        ));
    }

    if account_id == LOCAL_OFFICIAL_ACCOUNT_ID {
        let local_auth = read_auth_json_from_disk(Some(&db)).await?;
        if !auth_has_official_runtime(&local_auth) {
            return Err(
                "Current local auth.json does not contain an official Codex login".to_string(),
            );
        }
        let refreshed_auth = ensure_fresh_official_runtime_auth(&db, &local_auth).await?;
        let merged_auth = merge_official_runtime_auth(&local_auth, &refreshed_auth);
        apply_config_internal(&db, &app, &provider_id, false).await?;
        write_auth_json_to_disk(&db, &merged_auth).await?;
        update_official_account_apply_status(&db, None).await?;
    } else {
        let mut account = load_official_account(&db, &account_id).await?;
        if account.provider_id != provider_id {
            return Err("Official account does not belong to the selected provider".to_string());
        }
        let current_auth = read_auth_json_from_disk(Some(&db)).await?;
        // Recycle a runtime-rotated credential into SQLite (or stash an
        // unmanaged local login) before this switch overwrites auth.json.
        protect_live_official_auth_before_overwrite(
            &db,
            &codex_login_stash_path(),
            &current_auth,
            true,
        )
        .await?;
        if official_account_identity_matches_auth(&account, &current_auth) {
            // The live login was just written back into this row. Reload so
            // the stale in-memory snapshot cannot overwrite the new token.
            account = load_official_account(&db, &account_id).await?;
        }
        let snapshot_auth = stored_auth_from_account(&account)?;
        let refreshed_snapshot = ensure_fresh_official_runtime_auth(&db, &snapshot_auth).await?;
        if refreshed_snapshot != snapshot_auth {
            let _ = persist_refreshed_account_snapshot(&db, &account, &refreshed_snapshot).await?;
        }
        let merged_auth = merge_official_runtime_auth(&current_auth, &refreshed_snapshot);
        apply_config_internal(&db, &app, &provider_id, false).await?;
        write_auth_json_to_disk(&db, &merged_auth).await?;
        update_official_account_apply_status(&db, Some(&account_id)).await?;
    }

    let _ = app.emit("config-changed", "window");
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn delete_codex_official_account(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
    account_id: String,
) -> Result<(), String> {
    let db = state.db();
    ensure_persisted_provider_id(&provider_id)?;
    if account_id == LOCAL_OFFICIAL_ACCOUNT_ID {
        return Err("The local official account cannot be deleted".to_string());
    }

    let account = load_official_account(&db, &account_id).await?;
    if account.provider_id != provider_id {
        return Err("Official account does not belong to the selected provider".to_string());
    }
    if account.is_applied {
        return Err("The applied official account cannot be deleted".to_string());
    }

    db.with_conn(|conn| {
        db_delete(conn, DbTable::CliOfficialAccount(Cli::Codex), &account_id).map(|_| ())
    })?;

    let _ = app.emit("config-changed", "window");
    Ok(())
}

/// Background / startup pass: ensure_fresh for every persisted Codex official account.
///
/// Non-applied accounts still refresh OAuth into SQLite so login-only tokens do not die.
/// Live `auth.json` is rewritten only for applied accounts.
pub async fn refresh_applied_codex_accounts_if_needed(
    db: &SqliteDbState,
    app: &crate::host::AppHandle,
) -> Result<(), String> {
    let accounts = db.with_conn(|conn| {
        Ok(
            db_list(conn, DbTable::CliOfficialAccount(Cli::Codex), None)?
                .into_iter()
                .map(adapter::from_db_value_official_account)
                .filter(|account| account.id != LOCAL_OFFICIAL_ACCOUNT_ID)
                .collect::<Vec<_>>(),
        )
    })?;

    let mut wrote_runtime = false;
    for account in accounts {
        // The same preparation path a manual refresh uses: adopt a newer
        // same-account runtime credential first, then exchange only when the
        // chosen credential is inside the refresh window. Without this the pass
        // would spend an older (possibly already rotated) refresh token and
        // leave the database permanently behind the runtime.
        match prepare_persisted_account_credential(db, &account.id).await {
            Ok(prepared) => wrote_runtime |= prepared.runtime_written,
            Err(error) => {
                log::debug!(
                    "Codex official account '{}' refresh failed: {error}",
                    account.id
                );
            }
        }
    }

    if wrote_runtime {
        let _ = app.emit("config-changed", "window");
        // Align with apply_config_internal: host auth.json change should sync to WSL.
        #[cfg(target_os = "windows")]
        let _ = app.emit("wsl-sync-request-codex", ());
    }
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn refresh_codex_official_account_limits(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
    account_id: String,
) -> Result<CodexOfficialAccount, String> {
    let db = state.db();
    ensure_persisted_provider_id(&provider_id)?;
    let provider = query_provider(&db, &provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can refresh official account usage".to_string());
    }

    if account_id == LOCAL_OFFICIAL_ACCOUNT_ID {
        let prepared = refresh_local_account_usage(&db).await?;
        // Built from the credential that answered the request: re-reading the
        // file could pick up a login the user switched to mid-refresh.
        let mut account = assign_provider_id(
            build_virtual_local_account(&prepared.credential),
            &provider_id,
        );
        apply_usage_snapshot_to_account(&mut account, &prepared.usage);
        account.last_limits_fetched_at = Some(Local::now().to_rfc3339());
        if prepared.runtime_written {
            emit_runtime_credential_changed(&app);
        }
        return Ok(account);
    }

    let account = load_official_account(&db, &account_id).await?;
    if account.provider_id != provider_id {
        return Err("Official account does not belong to the selected provider".to_string());
    }
    let (refreshed, runtime_written) = refresh_persisted_account_usage(&db, &account.id).await?;
    if runtime_written {
        emit_runtime_credential_changed(&app);
    }
    Ok(refreshed)
}

/// The live `auth.json` now holds a rotated credential, so the same consumers
/// as apply need to be told (tray + WSL sync target).
fn emit_runtime_credential_changed(app: &crate::host::AppHandle) {
    let _ = app.emit("config-changed", "window");
    #[cfg(target_os = "windows")]
    let _ = app.emit("wsl-sync-request-codex", ());
}

fn apply_usage_snapshot_to_account(account: &mut CodexOfficialAccount, usage: &UsageSnapshot) {
    account.limit_short_label = usage.limit_short_label.clone();
    account.limit_5h_text = usage.limit_5h_text.clone();
    account.limit_weekly_text = usage.limit_weekly_text.clone();
    account.limit_monthly_text = usage.limit_monthly_text.clone();
    account.limit_5h_reset_at = usage.limit_5h_reset_at;
    account.limit_weekly_reset_at = usage.limit_weekly_reset_at;
    account.limit_monthly_reset_at = usage.limit_monthly_reset_at;
    account.reset_credits_available = usage.reset_credits_available;
    account.reset_credits_expires_at = usage.reset_credits_expires_at.clone();
    account.credits = usage.credits.clone();
}

/// What a `__local__` refresh produced: the credential that answered, its
/// usage, and whether the runtime file was rewritten.
struct LocalUsageResult {
    credential: Value,
    usage: UsageSnapshot,
    runtime_written: bool,
}

/// Usage for the `__local__` virtual account. The runtime credential is rotated
/// and written back like any applied account: it *is* the login.
async fn refresh_local_account_usage(db: &SqliteDbState) -> Result<LocalUsageResult, String> {
    let auth = read_auth_json_from_disk(Some(db)).await?;
    if !auth_has_official_runtime(&auth) {
        return Err("Current local auth.json does not contain an official Codex login".to_string());
    }
    let (mut credential, mut runtime_written) = prepare_local_credential(db, &auth, false).await?;
    match request_usage_from_local(db, &credential).await {
        Ok(usage) => Ok(LocalUsageResult {
            credential,
            usage,
            runtime_written,
        }),
        // A 401 on an unexpired token still deserves one forced exchange: the
        // server may have revoked it early. Any other status keeps its meaning.
        Err(error) if error.is_unauthorized() => {
            let (next, forced_written) = prepare_local_credential(db, &credential, true).await?;
            credential = next;
            runtime_written |= forced_written;
            request_usage_from_local(db, &credential)
                .await
                .map(|usage| LocalUsageResult {
                    credential,
                    usage,
                    runtime_written,
                })
                .map_err(|error| {
                    if error.is_unauthorized() {
                        codex_reauth_error("the usage endpoint keeps rejecting the credential")
                    } else {
                        error.message
                    }
                })
        }
        Err(error) => Err(error.message),
    }
}

async fn request_usage_from_local(
    db: &SqliteDbState,
    credential: &Value,
) -> Result<UsageSnapshot, UsageRequestError> {
    let access_token = access_token_from_auth(credential).map_err(|message| UsageRequestError {
        status: None,
        message,
    })?;
    request_usage_snapshot(
        db,
        access_token,
        usage_account_id_from_auth(credential).as_deref(),
        usage_plan_type_from_auth(credential).as_deref(),
    )
    .await
}

/// Local runtime credential, refreshed when due (or forced after a 401) and
/// written back before any usage request. Returns it with the write flag.
async fn prepare_local_credential(
    db: &SqliteDbState,
    auth: &Value,
    force: bool,
) -> Result<(Value, bool), String> {
    if !force && !official_auth_needs_refresh(auth) {
        return Ok((auth.clone(), false));
    }
    let _refresh_guard = OAUTH_REFRESH_LOCK.lock().await;
    let latest = read_auth_json_from_disk(Some(db)).await?;
    // Re-read under the lock so a concurrent rotation is not consumed twice.
    if !auth_has_official_runtime(&latest) || !auth_identities_match(auth, &latest) {
        // The user switched the runtime login while we were working. Rotating
        // the old account's refresh token now would invalidate it for nothing
        // and the answer would belong to a row that is no longer on screen.
        return Err("The local Codex login changed during the refresh; retry".to_string());
    }
    let next = exchange_official_auth_locked(db, &latest, force).await?;
    let written = if next != latest {
        write_local_runtime_credential(db, &latest, &next).await?
    } else {
        false
    };
    Ok((next, written))
}

fn access_token_from_auth(auth: &Value) -> Result<&str, String> {
    auth.pointer("/tokens/access_token")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Official account is missing access token".to_string())
}

/// One manual refresh for a stored account.
///
/// Credential preparation runs first, so the request never carries the stale
/// SQLite token while the runtime already holds a newer one. A 401 gets exactly
/// one recovery attempt (adopt a newer same-account credential, otherwise force
/// one OAuth exchange) and then one retry — never a loop.
/// Returns the refreshed row and whether the runtime `auth.json` was rewritten
/// (the caller then emits the same sync events as apply).
async fn refresh_persisted_account_usage(
    db: &SqliteDbState,
    account_id: &str,
) -> Result<(CodexOfficialAccount, bool), String> {
    // Preparation errors invalidate cached credits just like HTTP errors do.
    let (result, runtime_written) = refresh_account_usage_inner(db, account_id).await;
    let account = persist_usage_result(db, account_id, result).await?;
    Ok((account, runtime_written))
}

async fn refresh_account_usage_inner(
    db: &SqliteDbState,
    account_id: &str,
) -> (Result<UsageSnapshot, String>, bool) {
    let prepared = match prepare_persisted_account_credential(db, account_id).await {
        Ok(prepared) => prepared,
        Err(error) => return (Err(error), false),
    };
    let mut runtime_written = prepared.runtime_written;
    let result = match request_usage_from_prepared(db, &prepared).await {
        Ok(snapshot) => Ok(snapshot),
        Err(error) if error.is_unauthorized() => {
            match recover_persisted_account_credential(db, account_id, &prepared.auth).await {
                Ok(recovered) => {
                    runtime_written |= recovered.runtime_written;
                    request_usage_from_prepared(db, &recovered)
                        .await
                        .map_err(|retry| {
                            if retry.is_unauthorized() {
                                codex_reauth_error(
                                    "the usage endpoint keeps rejecting the credential",
                                )
                            } else {
                                retry.message
                            }
                        })
                }
                Err(error) => Err(error),
            }
        }
        Err(error) => Err(error.message),
    };
    (result, runtime_written)
}

async fn request_usage_from_prepared(
    db: &SqliteDbState,
    prepared: &PreparedOfficialCredential,
) -> Result<UsageSnapshot, UsageRequestError> {
    // Account id and plan type come from the credential actually used, so a
    // recovered token never travels with the previous login's context.
    let usage_account_id =
        usage_account_id_from_auth(&prepared.auth).or_else(|| prepared.account.account_id.clone());
    let plan_type =
        usage_plan_type_from_auth(&prepared.auth).or_else(|| prepared.account.plan_type.clone());
    let access_token =
        access_token_from_auth(&prepared.auth).map_err(|message| UsageRequestError {
            status: None,
            message,
        })?;
    request_usage_snapshot(
        db,
        access_token,
        usage_account_id.as_deref(),
        plan_type.as_deref(),
    )
    .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn copy_codex_official_account_token(
    state: crate::host::State<'_, SqliteDbState>,
    input: CodexOfficialAccountTokenCopyInput,
) -> Result<(), String> {
    let db = state.db();
    ensure_persisted_provider_id(&input.provider_id)?;
    let provider = query_provider(&db, &input.provider_id).await?;
    if provider.category != "official" {
        return Err("Only official Codex providers can copy official account tokens".to_string());
    }

    let auth = if input.account_id == LOCAL_OFFICIAL_ACCOUNT_ID {
        let local_auth = read_auth_json_from_disk(Some(&db)).await?;
        if !auth_has_official_runtime(&local_auth) {
            return Err(
                "Current local auth.json does not contain an official Codex login".to_string(),
            );
        }
        local_auth
    } else {
        let account = load_official_account(&db, &input.account_id).await?;
        if account.provider_id != input.provider_id {
            return Err("Official account does not belong to the selected provider".to_string());
        }
        let snapshot = account
            .auth_snapshot
            .as_deref()
            .ok_or_else(|| "Official account snapshot is missing".to_string())?;
        auth_json_from_snapshot(snapshot)?
    };

    let token = extract_token_from_auth_snapshot(&auth, input.token_kind.trim())?;
    copy_text_to_clipboard(&token)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_credits_parse_strings_numbers_and_preserve_subscription_windows() {
        for balance in [serde_json::json!("62500.25"), serde_json::json!(62500.25)] {
            let snapshot = parse_usage_snapshot(
                &serde_json::json!({
                    "rate_limit": {"primary_window": {
                        "used_percent": 25, "limit_window_seconds": WEEK_WINDOW_SECONDS
                    }},
                    "rate_limit_reset_credits": {"available_count": 2},
                    "credits": {"has_credits": true, "unlimited": false, "balance": balance}
                }),
                Some("pro"),
            );
            assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("75%"));
            assert_eq!(snapshot.reset_credits_available, Some(2));
            assert_eq!(
                snapshot.credits,
                Some(CodexCredits {
                    has_credits: Some(true),
                    unlimited: Some(false),
                    balance: Some(62500.25)
                })
            );
        }
    }

    #[test]
    fn codex_credits_preserve_zero_negative_and_conflicting_availability() {
        for balance in ["0", "-0.25", " 12.5 "] {
            for has_credits in [false, true] {
                let snapshot = parse_usage_snapshot(
                    &serde_json::json!({
                        "credits": {"has_credits": has_credits, "unlimited": true, "balance": balance}
                    }),
                    None,
                );
                let credits = snapshot.credits.expect("credits without rate windows");
                assert_eq!(
                    credits.balance,
                    Some(balance.trim().parse::<f64>().unwrap())
                );
                assert_eq!(credits.has_credits, Some(has_credits));
                assert_eq!(credits.unlimited, Some(true));
            }
        }
    }

    #[test]
    fn codex_credits_malformed_fields_do_not_fail_or_invent_a_balance() {
        for body in [
            serde_json::json!({}),
            serde_json::json!({"credits": null}),
            serde_json::json!({"credits": []}),
            serde_json::json!({"credits": "bad"}),
            serde_json::json!({"credits": {"has_credits": "true", "unlimited": 1}}),
        ] {
            assert_eq!(parse_usage_snapshot(&body, None).credits, None);
        }
        for balance in [
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!({}),
            serde_json::json!(""),
            serde_json::json!("NaN"),
            serde_json::json!("Infinity"),
            serde_json::json!("1e999"),
            serde_json::json!("not-a-number"),
        ] {
            let snapshot = parse_usage_snapshot(
                &serde_json::json!({
                    "credits": {"has_credits": true, "balance": balance},
                    "rate_limit": {"primary_window": {
                        "used_percent": 25, "limit_window_seconds": WEEK_WINDOW_SECONDS
                    }}
                }),
                Some("pro"),
            );
            assert_eq!(snapshot.credits.unwrap().balance, None);
            assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("75%"));
        }
    }

    #[tokio::test]
    async fn codex_credits_round_trip_refresh_clear_and_failure_are_account_scoped() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let auth = serde_json::json!({"tokens": {"account_id": "synthetic-account"}});
        let snapshot = parse_usage_snapshot(
            &serde_json::json!({
                "credits": {"has_credits": true, "unlimited": false, "balance": "42.5"},
                "rate_limit": {"primary_window": {
                    "used_percent": 25, "limit_window_seconds": WEEK_WINDOW_SECONDS
                }}
            }),
            Some("pro"),
        );
        let content =
            build_account_content_from_auth_snapshot("provider-a", &auth, Some(&snapshot), None)
                .unwrap();
        let first = save_official_account(&db, &content).await.unwrap();
        let second = save_official_account(&db, &content).await.unwrap();
        assert_eq!(first.credits.as_ref().unwrap().balance, Some(42.5));
        let wire = serde_json::to_value(&first).unwrap();
        assert_eq!(wire["credits"]["hasCredits"], true);
        assert_eq!(wire["credits"]["balance"], 42.5);
        assert!(wire.get("authSnapshot").is_none());

        // The row keeps snake_case keys; the wire keeps camelCase.
        let stored = db
            .with_conn(|conn| db_get(conn, DbTable::CliOfficialAccount(Cli::Codex), &first.id))
            .unwrap()
            .unwrap();
        assert_eq!(stored["credits"]["has_credits"], true);
        assert!(stored["credits"].get("hasCredits").is_none());

        let refreshed = persist_refreshed_account_snapshot(&db, &first, &auth)
            .await
            .unwrap();
        assert_eq!(refreshed.credits, first.credits);
        assert_eq!(
            refreshed.last_limits_fetched_at,
            first.last_limits_fetched_at
        );

        let error =
            persist_usage_result(&db, &first.id, Err("synthetic usage failure".to_string())).await;
        assert_eq!(error.unwrap_err(), "synthetic usage failure");
        let failed = load_official_account(&db, &first.id).await.unwrap();
        assert_eq!(failed.credits, None);
        assert_eq!(failed.last_limits_fetched_at, first.last_limits_fetched_at);
        assert_eq!(failed.limit_weekly_text.as_deref(), Some("75%"));
        assert_eq!(
            failed.last_error.as_deref(),
            Some("synthetic usage failure")
        );
        assert_eq!(
            load_official_account(&db, &second.id)
                .await
                .unwrap()
                .credits,
            second.credits
        );

        let recovered = persist_usage_result(&db, &first.id, Ok(snapshot))
            .await
            .unwrap();
        assert_eq!(recovered.credits, first.credits);
        assert_eq!(recovered.last_error, None);
        let omitted = parse_usage_snapshot(&serde_json::json!({}), None);
        let cleared = persist_usage_result(&db, &first.id, Ok(omitted))
            .await
            .unwrap();
        assert_eq!(cleared.credits, None);
        assert_eq!(
            load_official_account(&db, &first.id).await.unwrap().credits,
            None
        );
    }

    #[test]
    fn codex_credits_old_records_and_virtual_logins_have_no_invented_balance() {
        let old = adapter::from_db_value_official_account(serde_json::json!({
            "id": "legacy-account", "auth_snapshot": "{}", "limit_weekly_text": "75%"
        }));
        assert_eq!(old.credits, None);
        assert_eq!(old.limit_weekly_text.as_deref(), Some("75%"));
        assert_eq!(
            build_virtual_local_account(&serde_json::json!({})).credits,
            None
        );
    }

    #[test]
    fn codex_credits_accept_the_same_wrappers_as_reset_credits() {
        let expected = Some(CodexCredits {
            has_credits: Some(true),
            unlimited: Some(false),
            balance: Some(42.5),
        });
        for body in [
            serde_json::json!({"credits": {"has_credits": true, "unlimited": false, "balance": 42.5}}),
            serde_json::json!({"credits": {"hasCredits": true, "unlimited": false, "balance": 42.5}}),
            serde_json::json!({"data": {"credits": {"has_credits": true, "unlimited": false, "balance": 42.5}}}),
        ] {
            assert_eq!(parse_usage_snapshot(&body, None).credits, expected);
        }
    }

    #[test]
    fn codex_credits_read_both_stored_spellings() {
        let read = |credits: serde_json::Value| {
            adapter::from_db_value_official_account(serde_json::json!({
                "id": "account", "auth_snapshot": "{}", "credits": credits
            }))
            .credits
        };
        // Rows written by the current build use snake_case.
        assert_eq!(
            read(serde_json::json!({
                "has_credits": true, "unlimited": false, "balance": 42.5
            })),
            Some(CodexCredits {
                has_credits: Some(true),
                unlimited: Some(false),
                balance: Some(42.5)
            })
        );
        // Rows written by the first build of this field stay readable.
        assert_eq!(
            read(serde_json::json!({
                "hasCredits": true, "unlimited": false, "balance": 42.5
            })),
            read(serde_json::json!({
                "has_credits": true, "unlimited": false, "balance": 42.5
            }))
        );
        assert_eq!(read(serde_json::json!(null)), None);
        assert_eq!(read(serde_json::json!({"balance": "nope"})), None);
    }

    #[tokio::test]
    async fn codex_credits_preparation_failure_clears_persisted_balance() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let auth = serde_json::json!({"tokens": {"account_id": "synthetic-account"}});
        let snapshot = parse_usage_snapshot(
            &serde_json::json!({
                "credits": {"has_credits": true, "balance": "42"}
            }),
            None,
        );
        for auth_snapshot in [
            None,
            Some("not-json"),
            Some("{}"),
            Some(r#"{"tokens":{"access_token":" "}}"#),
        ] {
            let content = build_account_content_from_auth_snapshot(
                "provider-a",
                &auth,
                Some(&snapshot),
                None,
            )
            .unwrap();
            let account = save_official_account(&db, &content).await.unwrap();
            // The refresh path re-reads the row, so the bad snapshot must be stored.
            db.with_conn(|conn| {
                db_patch_fields(
                    conn,
                    DbTable::CliOfficialAccount(Cli::Codex),
                    &account.id,
                    &[(
                        "auth_snapshot",
                        auth_snapshot
                            .map(|value| Value::String(value.to_string()))
                            .unwrap_or(Value::Null),
                    )],
                )
                .map(|_| ())
            })
            .unwrap();
            assert!(refresh_persisted_account_usage(&db, &account.id)
                .await
                .is_err());
            let stored = load_official_account(&db, &account.id).await.unwrap();
            assert_eq!(stored.credits, None);
            assert!(stored.last_error.is_some());
            assert_eq!(
                stored.last_limits_fetched_at,
                account.last_limits_fetched_at
            );
        }
    }

    #[tokio::test]
    async fn codex_credits_oauth_refresh_does_not_restore_an_older_usage_snapshot() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let auth = serde_json::json!({"tokens": {"account_id": "synthetic-account"}});
        let old_usage = parse_usage_snapshot(
            &serde_json::json!({
                "credits": {"has_credits": true, "balance": "42"}
            }),
            None,
        );
        let content =
            build_account_content_from_auth_snapshot("provider-a", &auth, Some(&old_usage), None)
                .unwrap();
        let old_account = save_official_account(&db, &content).await.unwrap();
        let new_usage = parse_usage_snapshot(
            &serde_json::json!({
                "credits": {"has_credits": false, "balance": "-1.5"}
            }),
            None,
        );
        let latest = persist_usage_result(&db, &old_account.id, Ok(new_usage))
            .await
            .unwrap();
        let refreshed = persist_refreshed_account_snapshot(&db, &old_account, &auth)
            .await
            .unwrap();
        assert_eq!(refreshed.credits, latest.credits);
        assert_eq!(
            refreshed.last_limits_fetched_at,
            latest.last_limits_fetched_at
        );
        assert_eq!(refreshed.last_error, latest.last_error);
    }

    fn test_id_token(account_id: &str) -> String {
        let payload = serde_json::json!({
            "email": "user@example.com",
            "https://api.openai.com/auth": {
                "chatgpt_account_id": account_id
            }
        });
        format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).expect("serialize JWT payload"))
        )
    }

    #[test]
    fn auth_has_official_runtime_requires_auth_mode_and_both_tokens() {
        assert!(auth_has_official_runtime(&serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "access-token",
                "refresh_token": "refresh-token"
            }
        })));

        assert!(!auth_has_official_runtime(&serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "access-token"
            }
        })));
        assert!(!auth_has_official_runtime(&serde_json::json!({
            "OPENAI_API_KEY": "sk-test",
            "auth_mode": "apikey"
        })));
        assert!(!auth_has_official_runtime(&serde_json::json!({})));
    }

    #[test]
    fn imported_auth_json_requires_a_valid_official_login_object() {
        let valid = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "access-token",
                "refresh_token": "refresh-token"
            }
        })
        .to_string();

        let parsed = parse_imported_auth_json(&format!("\n {valid} \n"))
            .expect("valid auth.json should parse");
        assert_eq!(parsed["auth_mode"], "chatgpt");
        assert!(parse_imported_auth_json("").is_err());
        assert!(parse_imported_auth_json("[]").is_err());
        assert!(parse_imported_auth_json("not-json").is_err());
        assert!(parse_imported_auth_json(
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"only"}}"#
        )
        .is_err());
    }

    #[test]
    fn refreshed_auth_preserves_rotated_fields_omitted_by_server() {
        let existing_id_token = test_id_token("account-1");
        let existing = serde_json::json!({
            "auth_mode": "chatgpt",
            "runtime_owned": true,
            "tokens": {
                "id_token": existing_id_token,
                "access_token": "old-access",
                "refresh_token": "old-refresh",
                "account_id": "account-1"
            }
        });
        let response = OAuthTokenResponse {
            access_token: "new-access".to_string(),
            refresh_token: None,
            id_token: None,
        };

        let merged = build_auth_snapshot(&response, Some(&existing)).expect("build auth snapshot");

        assert_eq!(
            merged
                .pointer("/tokens/access_token")
                .and_then(Value::as_str),
            Some("new-access")
        );
        assert_eq!(
            merged
                .pointer("/tokens/refresh_token")
                .and_then(Value::as_str),
            Some("old-refresh")
        );
        assert_eq!(
            merged.pointer("/tokens/id_token").and_then(Value::as_str),
            Some(existing_id_token.as_str())
        );
        assert_eq!(
            merged.get("runtime_owned").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn browser_oauth_authorize_url_uses_actual_callback_port_and_official_scopes() {
        let redirect_uri = build_oauth_redirect_uri(24680);
        let authorize_url = build_codex_authorize_url(&redirect_uri, "state-value", "challenge");

        assert_eq!(redirect_uri, "http://localhost:24680/auth/callback");
        assert!(
            authorize_url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A24680%2Fauth%2Fcallback")
        );
        assert!(authorize_url.contains(
            "scope=openid%20profile%20email%20offline_access%20api.connectors.read%20api.connectors.invoke"
        ));
        assert!(authorize_url.contains("code_challenge_method=S256"));
        assert!(authorize_url.contains("codex_cli_simplified_flow=true"));
        assert!(authorize_url.contains("originator=codex_cli_rs"));
    }

    #[test]
    fn browser_oauth_falls_back_when_default_port_is_occupied() {
        let occupied_listener = TcpListener::bind(("127.0.0.1", CODEX_OAUTH_DEFAULT_PORT)).ok();
        let (_callback_listener, callback_port) = bind_oauth_listener().expect("bind callback");

        if occupied_listener.is_some() {
            assert_ne!(callback_port, CODEX_OAUTH_DEFAULT_PORT);
        }
        assert_ne!(callback_port, 0);
    }

    #[test]
    fn browser_oauth_callback_rejects_invalid_state() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind callback listener");
        let address = listener.local_addr().expect("callback address");
        let callback_thread = std::thread::spawn(move || {
            wait_for_oauth_callback_inner(
                listener,
                "expected-state",
                Duration::from_secs(300),
                None,
            )
        });

        let mut stream = std::net::TcpStream::connect(address).expect("connect callback");
        stream
            .write_all(
                b"GET /auth/callback?code=auth-code&state=wrong-state HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .expect("write callback request");
        let error = callback_thread
            .join()
            .expect("callback thread")
            .expect_err("invalid state must fail");
        assert!(error.contains("state mismatch"));
    }

    #[test]
    fn browser_oauth_callback_times_out_without_connection() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind callback listener");
        let error = wait_for_oauth_callback_inner(
            listener,
            "expected-state",
            Duration::from_millis(10),
            None,
        )
        .expect_err("callback must time out");
        assert!(error.contains("expired"), "{error}");
    }

    #[test]
    fn browser_oauth_callback_cancel_releases_the_listener() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind callback listener");
        let address = listener.local_addr().expect("callback address");
        let (cancel_sender, cancel_receiver) = watch::channel(false);
        let callback_thread = std::thread::spawn(move || {
            wait_for_oauth_callback_with_cancel(
                listener,
                "expected-state",
                Duration::from_secs(300),
                cancel_receiver,
            )
        });

        // Let the accept loop enter its 100ms polling cycle first.
        std::thread::sleep(Duration::from_millis(150));
        cancel_sender.send(true).expect("signal cancel");
        let error = callback_thread
            .join()
            .expect("callback thread")
            .expect_err("cancelled callback must fail");
        assert!(error.contains("cancelled"), "{error}");
        // Dropping the listener inside the callback thread must free the port.
        TcpListener::bind(address).expect("the callback listener must be released");
    }

    #[test]
    fn browser_oauth_cancel_signals_and_removes_session() {
        let session_id = format!("test-browser-session-{}", uuid::Uuid::new_v4());
        let (cancel_sender, cancel_receiver) = watch::channel(false);
        BROWSER_OAUTH_SESSIONS
            .lock()
            .expect("browser session lock")
            .insert(session_id.clone(), cancel_sender);

        cancel_codex_official_account_oauth(session_id.clone()).expect("cancel browser oauth");

        assert!(*cancel_receiver.borrow());
        assert!(!BROWSER_OAUTH_SESSIONS
            .lock()
            .expect("browser session lock")
            .contains_key(&session_id));
    }

    #[test]
    fn device_auth_cancel_signals_and_removes_session() {
        let session_id = format!("test-device-session-{}", uuid::Uuid::new_v4());
        let (cancel_sender, cancel_receiver) = watch::channel(false);
        DEVICE_AUTH_SESSIONS
            .lock()
            .expect("device session lock")
            .insert(session_id.clone(), cancel_sender);

        cancel_codex_official_account_device_auth(session_id.clone()).expect("cancel device auth");

        assert!(*cancel_receiver.borrow());
        assert!(!DEVICE_AUTH_SESSIONS
            .lock()
            .expect("device session lock")
            .contains_key(&session_id));
    }

    #[test]
    fn official_runtime_merge_preserves_unknown_runtime_fields() {
        let existing = serde_json::json!({
            "OPENAI_API_KEY": "remove-me",
            "auth_mode": "chatgpt",
            "last_refresh": "runtime-refresh",
            "runtime_root": { "keep": true },
            "tokens": {
                "access_token": "old-access",
                "refresh_token": "old-refresh",
                "runtime_token_metadata": { "keep": true }
            }
        });
        let next = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "new-access",
                "refresh_token": "new-refresh",
                "id_token": "new-id"
            }
        });

        let merged = merge_official_runtime_auth(&existing, &next);
        assert!(merged.get("OPENAI_API_KEY").is_none());
        assert_eq!(merged["runtime_root"]["keep"], true);
        assert_eq!(merged["last_refresh"], "runtime-refresh");
        assert_eq!(merged["tokens"]["access_token"], "new-access");
        assert_eq!(merged["tokens"]["runtime_token_metadata"]["keep"], true);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_auth_writer_replaces_content_and_sets_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let auth_path = temp_dir.path().join("auth.json");
        fs::write(&auth_path, "{\"old\":true}\n").expect("write old auth");

        write_auth_json_atomic(
            &auth_path,
            &serde_json::json!({
                "auth_mode": "chatgpt",
                "tokens": { "access_token": "new-access" },
                "runtime_owned": true
            }),
        )
        .expect("write auth atomically");

        let written: Value =
            serde_json::from_str(&fs::read_to_string(&auth_path).expect("read written auth"))
                .expect("parse written auth");
        assert_eq!(written["runtime_owned"], true);
        assert!(written.get("old").is_none());
        assert_eq!(
            fs::metadata(&auth_path)
                .expect("auth metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn parse_usage_snapshot_free_treats_primary_week_window_as_weekly_limit() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 25.0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 12345
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("free"));

        assert_eq!(snapshot.limit_short_label, None);
        assert_eq!(snapshot.limit_5h_text, None);
        assert_eq!(snapshot.limit_5h_reset_at, None);
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("75%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(12345));
        assert_eq!(snapshot.limit_monthly_text, None);
        assert_eq!(snapshot.limit_monthly_reset_at, None);
    }

    #[test]
    fn parse_usage_snapshot_free_falls_back_to_primary_window_as_weekly_limit() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "remaining_count": 3.0,
                    "total_count": 4.0,
                    "reset_at": 67890
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("free"));

        assert_eq!(snapshot.limit_short_label, None);
        assert_eq!(snapshot.limit_5h_text, None);
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("75%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(67890));
        assert_eq!(snapshot.limit_monthly_text, None);
        assert_eq!(snapshot.limit_monthly_reset_at, None);
    }

    #[test]
    fn parse_usage_snapshot_pro_family_has_no_five_hour_limit() {
        let mut body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 25, "limit_window_seconds": WEEK_WINDOW_SECONDS, "reset_at": 12345
                },
                "secondary_window": {
                    "used_percent": 40, "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS, "reset_at": 23456
                }
            }
        });
        // Native usage source recognizes both spellings of Pro Lite.
        for plan in ["pro", "prolite", "pro_lite", " PRO "] {
            let snapshot = parse_usage_snapshot(&body, Some(plan));
            assert_eq!(snapshot.limit_short_label, None);
            assert_eq!(snapshot.limit_5h_text, None);
            assert_eq!(snapshot.limit_5h_reset_at, None);
            assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("75%"));
            assert_eq!(snapshot.limit_weekly_reset_at, Some(12345));
        }
        body["plan_type"] = serde_json::json!("prolite");
        assert_eq!(
            parse_usage_snapshot(&body, Some("plus")).limit_5h_text,
            None
        );
        body["plan_type"] = serde_json::json!("plus");
        let snapshot = parse_usage_snapshot(&body, Some("pro"));
        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("60%"));
        assert_eq!(snapshot.limit_5h_reset_at, Some(23456));
    }

    #[test]
    fn parse_usage_snapshot_pro_does_not_relabel_timed_five_hour_window_as_weekly() {
        let body = serde_json::json!({
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {
                    "used_percent": 10, "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS, "reset_at": 12345
                }
            }
        });
        let snapshot = parse_usage_snapshot(&body, None);
        assert_eq!(snapshot.limit_short_label, None);
        assert_eq!(snapshot.limit_5h_text, None);
        assert_eq!(snapshot.limit_weekly_text, None);
        assert_eq!(snapshot.limit_weekly_reset_at, None);
    }

    #[test]
    fn parse_usage_snapshot_non_free_uses_window_duration_before_order() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 10.0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 111
                },
                "secondary_window": {
                    "used_percent": 40.0,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 222
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.limit_short_label.as_deref(), Some("5h"));
        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("60%"));
        assert_eq!(snapshot.limit_5h_reset_at, Some(222));
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("90%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(111));
        assert_eq!(snapshot.limit_monthly_text, None);
        assert_eq!(snapshot.limit_monthly_reset_at, None);
    }

    #[test]
    fn parse_usage_snapshot_detects_monthly_window() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 10.0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 111
                },
                "secondary_window": {
                    "used_percent": 40.0,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 222
                },
                "monthly_window": {
                    "used_percent": 70.0,
                    "limit_window_seconds": 30 * 24 * 60 * 60,
                    "reset_at": 333
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.limit_short_label.as_deref(), Some("5h"));
        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("60%"));
        assert_eq!(snapshot.limit_5h_reset_at, Some(222));
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("90%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(111));
        assert_eq!(snapshot.limit_monthly_text.as_deref(), Some("30%"));
        assert_eq!(snapshot.limit_monthly_reset_at, Some(333));
    }

    #[test]
    fn parse_usage_snapshot_detects_monthly_window_from_additional_rate_limits() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 10.0,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 111
                },
                "secondary_window": {
                    "used_percent": 40.0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 222
                }
            },
            "additional_rate_limits": [
                {
                    "limit_name": "monthly",
                    "rate_limit": {
                        "primary_window": {
                            "used_percent": 70.0,
                            "limit_window_seconds": 30 * 24 * 60 * 60,
                            "reset_at": 333
                        }
                    }
                }
            ]
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("90%"));
        assert_eq!(snapshot.limit_5h_reset_at, Some(111));
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("60%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(222));
        assert_eq!(snapshot.limit_monthly_text.as_deref(), Some("30%"));
        assert_eq!(snapshot.limit_monthly_reset_at, Some(333));
    }

    #[test]
    fn extract_reset_timestamp_uses_relative_seconds_when_absolute_timestamp_is_missing() {
        let window = serde_json::json!({
            "reset_after_seconds": 90
        });

        assert_eq!(extract_reset_timestamp_at(&window, 1_000), Some(1_090));
    }

    #[test]
    fn parse_usage_snapshot_reads_reset_credit_count() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 10.0,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 111
                }
            },
            "rate_limit_reset_credits": { "available_count": 2 }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.reset_credits_available, Some(2));
    }

    #[test]
    fn parse_usage_snapshot_keeps_zero_reset_credit_count_and_camel_case_alias() {
        let body = serde_json::json!({
            "rateLimitResetCredits": { "availableCount": 0 }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.reset_credits_available, Some(0));
    }

    #[test]
    fn parse_usage_snapshot_leaves_reset_credit_count_absent_when_missing() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 10.0,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 111
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.reset_credits_available, None);
    }

    #[test]
    fn parse_codex_reset_credits_filters_and_sorts_expiries() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-04T00:00:00Z")
            .expect("parse now")
            .with_timezone(&chrono::Utc);
        let raw = br#"{
            "available_count": 9,
            "credits": [
                {"id":"a","status":"available","expires_at":"2026-10-20T00:00:00Z"},
                {"id":"b","status":"available","expires_at":"2026-10-03T00:00:00Z"},
                {"id":"c","status":"redeemed","expires_at":"2026-10-30T00:00:00Z"},
                {"id":"d","status":"available","expires_at":null},
                {"id":"e","status":"available","expires_at":"not-a-timestamp"},
                {"id":"f","status":"available","expires_at":"2026-10-08T12:00:00.123+08:00"},
                {"id":"g","status":null,"expires_at":"2026-10-10T00:00:00Z"}
            ]
        }"#;

        let expires_at = parse_codex_reset_credits(raw, now).expect("parse reset credits");

        // b is expired, c is redeemed, g has no available status. d/e sort last;
        // f (2026-10-08T04:00:00.123Z) expires before a.
        assert_eq!(expires_at.len(), 4);
        assert!(expires_at[0]
            .as_deref()
            .expect("first expiry")
            .starts_with("2026-10-08T04:00:00.123"));
        assert!(expires_at[1]
            .as_deref()
            .expect("second expiry")
            .starts_with("2026-10-20T00:00:00"));
        assert_eq!(expires_at[2], None);
        assert_eq!(expires_at[3], None);
    }

    #[test]
    fn parse_codex_reset_credits_handles_empty_and_malformed_payloads() {
        let now = chrono::Utc::now();
        assert_eq!(
            parse_codex_reset_credits(br#"{"available_count":0,"credits":[]}"#, now),
            Some(Vec::new())
        );
        assert_eq!(parse_codex_reset_credits(br#"{"credits":[]}"#, now), Some(Vec::new()));
        assert_eq!(parse_codex_reset_credits(b"<html>not json", now), None);
        assert_eq!(parse_codex_reset_credits(br#"{"credits":"bad"}"#, now), None);
    }

    #[test]
    fn parse_usage_snapshot_hides_placeholder_reset_for_zero_used_percent() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 0.0,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 111
                },
                "secondary_window": {
                    "usedPercent": 0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 222
                }
            },
            "additional_rate_limits": [{
                "rate_limit": {
                    "monthly_window": {
                        "used_percent": 0.0,
                        "limit_window_seconds": 30 * 24 * 60 * 60,
                        "reset_at": 333
                    }
                }
            }]
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("100%"));
        assert_eq!(snapshot.limit_5h_reset_at, None);
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("100%"));
        assert_eq!(snapshot.limit_weekly_reset_at, None);
        assert_eq!(snapshot.limit_monthly_text.as_deref(), Some("100%"));
        assert_eq!(snapshot.limit_monthly_reset_at, None);
    }

    #[test]
    fn parse_usage_snapshot_keeps_reset_for_small_nonzero_used_percent() {
        let body = serde_json::json!({
            "rate_limit": {
                "primary_window": {
                    "used_percent": 0.1,
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 111
                },
                "secondary_window": {
                    "used_percent": 0.4,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 222
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        // Both round to a 100% remaining label, but the raw usage is non-zero.
        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("100%"));
        assert_eq!(snapshot.limit_5h_reset_at, Some(111));
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("100%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(222));
    }

    #[test]
    fn parse_usage_snapshot_uses_limit_reached_hint_when_percent_is_missing() {
        let body = serde_json::json!({
            "rate_limit": {
                "limitReached": "true",
                "primary_window": {
                    "limit_window_seconds": FIVE_HOUR_WINDOW_SECONDS,
                    "reset_at": 111
                },
                "secondary_window": {
                    "used_percent": 40.0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS,
                    "reset_at": 222
                }
            }
        });

        let snapshot = parse_usage_snapshot(&body, Some("plus"));

        assert_eq!(snapshot.limit_5h_text.as_deref(), Some("0%"));
        assert_eq!(snapshot.limit_5h_reset_at, Some(111));
        assert_eq!(snapshot.limit_weekly_text.as_deref(), Some("60%"));
        assert_eq!(snapshot.limit_weekly_reset_at, Some(222));
    }

    #[test]
    fn should_hide_virtual_local_account_when_refresh_token_matches_saved_account() {
        let local_auth = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "local-access",
                "refresh_token": "same-refresh",
                "account_id": "acc-1",
                "id_token": "header.payload.sig"
            }
        });
        let persisted_account = CodexOfficialAccount {
            id: "saved-1".to_string(),
            provider_id: "provider-1".to_string(),
            name: "saved".to_string(),
            kind: "oauth".to_string(),
            email: Some("saved@example.com".to_string()),
            auth_snapshot: Some(
                serde_json::json!({
                    "auth_mode": "chatgpt",
                    "tokens": {
                        "access_token": "saved-access",
                        "refresh_token": "same-refresh",
                        "account_id": "acc-1",
                    }
                })
                .to_string(),
            ),
            auth_mode: Some("chatgpt".to_string()),
            account_id: Some("acc-1".to_string()),
            plan_type: None,
            last_refresh: None,
            token_expires_at: None,
            access_token_preview: None,
            refresh_token_preview: None,
            limit_short_label: None,
            limit_5h_text: None,
            limit_weekly_text: None,
            limit_monthly_text: None,
            limit_5h_reset_at: None,
            limit_weekly_reset_at: None,
            limit_monthly_reset_at: None,
            reset_credits_available: None,
            reset_credits_expires_at: None,
            credits: None,
            last_limits_fetched_at: None,
            last_error: None,
            sort_index: None,
            is_applied: false,
            is_virtual: false,
            created_at: String::new(),
            updated_at: String::new(),
        };

        assert!(!should_show_virtual_local_account(
            &[persisted_account],
            &local_auth
        ));
    }

    #[test]
    fn should_show_virtual_local_account_when_local_auth_is_not_saved() {
        let local_auth = serde_json::json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "access_token": "local-access",
                "refresh_token": "local-refresh",
                "account_id": "acc-local"
            }
        });
        let persisted_account = CodexOfficialAccount {
            id: "saved-1".to_string(),
            provider_id: "provider-1".to_string(),
            name: "saved".to_string(),
            kind: "oauth".to_string(),
            email: Some("saved@example.com".to_string()),
            auth_snapshot: Some(
                serde_json::json!({
                    "auth_mode": "chatgpt",
                    "tokens": {
                        "access_token": "saved-access",
                        "refresh_token": "saved-refresh",
                        "account_id": "acc-saved"
                    }
                })
                .to_string(),
            ),
            auth_mode: Some("chatgpt".to_string()),
            account_id: Some("acc-saved".to_string()),
            plan_type: None,
            last_refresh: None,
            token_expires_at: None,
            access_token_preview: None,
            refresh_token_preview: None,
            limit_short_label: None,
            limit_5h_text: None,
            limit_weekly_text: None,
            limit_monthly_text: None,
            limit_5h_reset_at: None,
            limit_weekly_reset_at: None,
            limit_monthly_reset_at: None,
            reset_credits_available: None,
            reset_credits_expires_at: None,
            credits: None,
            last_limits_fetched_at: None,
            last_error: None,
            sort_index: None,
            is_applied: false,
            is_virtual: false,
            created_at: String::new(),
            updated_at: String::new(),
        };

        assert!(should_show_virtual_local_account(
            &[persisted_account],
            &local_auth
        ));
    }
}

pub async fn ensure_codex_provider_has_no_official_accounts(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    if codex_provider_has_official_accounts(db, provider_id).await? {
        return Err(
            "Please delete all official accounts under this provider before deleting the provider"
                .to_string(),
        );
    }
    Ok(())
}

pub async fn codex_provider_has_official_accounts(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<bool, String> {
    Ok(!list_persisted_official_accounts(db, provider_id)
        .await?
        .is_empty())
}

pub async fn clear_all_codex_official_account_apply_status(
    db: &crate::db::SqliteDbState,
) -> Result<(), String> {
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, DbTable::CliOfficialAccount(Cli::Codex), None, &now)
    })?;
    Ok(())
}

pub async fn sync_codex_official_account_apply_status(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    let local_auth = read_auth_json_from_disk(Some(db)).await?;
    if !auth_has_official_runtime(&local_auth) {
        return update_official_account_apply_status(db, None).await;
    }

    let accounts = list_persisted_official_accounts(db, provider_id).await?;
    let matched_account_id = accounts
        .iter()
        .find(|account| official_account_identity_matches_auth(account, &local_auth))
        .map(|account| account.id.clone());

    update_official_account_apply_status(db, matched_account_id.as_deref()).await
}

/// Regression suite for issue #440: credential selection, rotation persistence
/// and the bounded 401 recovery of Codex usage refreshes.
///
/// Everything runs against a local mock server plus a temp Codex root, so no
/// real account or network is involved. `TEST_GUARD` serializes the tests
/// because `TEST_ENDPOINTS` and `TEST_AUTH_ROOT` are process-wide.
#[cfg(test)]
mod usage_credential_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    static TEST_GUARD: LazyLock<tokio::sync::Mutex<()>> =
        LazyLock::new(|| tokio::sync::Mutex::new(()));

    /// One captured HTTP request against the mock server.
    #[derive(Debug, Clone)]
    struct MockRequest {
        path: String,
        headers: String,
        body: String,
    }

    impl MockRequest {
        fn header(&self, name: &str) -> Option<String> {
            let needle = format!("{}:", name.to_ascii_lowercase());
            self.headers.lines().find_map(|line| {
                line.to_ascii_lowercase().starts_with(&needle).then(|| {
                    line.split_once(':')
                        .map(|(_, value)| value.trim().to_string())
                        .unwrap_or_default()
                })
            })
        }
    }

    struct MockReply {
        status: u16,
        body: String,
    }

    /// Distinct email per account id keeps the identity checks meaningful: with
    /// a shared address every synthetic account would "match" every other one.
    fn test_id_token(account_id: &str) -> String {
        let payload = serde_json::json!({
            "email": format!("{account_id}@example.com"),
            "https://api.openai.com/auth": { "chatgpt_account_id": account_id }
        });
        format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).expect("serialize JWT payload"))
        )
    }

    fn id_token_with_email(email: &str, account_id: &str) -> String {
        let payload = serde_json::json!({
            "email": email,
            "https://api.openai.com/auth": { "chatgpt_account_id": account_id }
        });
        format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).expect("serialize JWT payload"))
        )
    }

    fn id_token_without_workspace(email: &str) -> String {
        let payload = serde_json::json!({ "email": email });
        format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).expect("serialize JWT payload"))
        )
    }

    fn auth_with_email(
        access_token: &str,
        refresh_token: &str,
        email: &str,
        account_id: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "auth_mode": "chatgpt",
            "last_refresh": "2026-01-01T00:00:00Z",
            "tokens": {
                "access_token": access_token,
                "refresh_token": refresh_token,
                "id_token": id_token_with_email(email, account_id),
                "account_id": account_id,
            }
        })
    }

    fn legacy_auth_without_workspace(
        access_token: &str,
        refresh_token: &str,
        email: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "auth_mode": "chatgpt",
            "last_refresh": "2026-01-01T00:00:00Z",
            "tokens": {
                "access_token": access_token,
                "refresh_token": refresh_token,
                "id_token": id_token_without_workspace(email),
            }
        })
    }

    fn usage_body(used_percent: f64) -> String {
        serde_json::json!({
            "rate_limit": {"primary_window": {
                "used_percent": used_percent, "limit_window_seconds": WEEK_WINDOW_SECONDS
            }},
            "credits": {"has_credits": true, "balance": "12"}
        })
        .to_string()
    }

    fn token_body(access: &str, refresh: &str) -> String {
        serde_json::json!({
            "access_token": access,
            "refresh_token": refresh,
            "id_token": test_id_token("account-a")
        })
        .to_string()
    }

    /// Serves `replies.len()` requests in order on a background thread.
    struct MockServer {
        usage_url: String,
        token_url: String,
        reset_credits_url: String,
        requests: Arc<std::sync::Mutex<Vec<MockRequest>>>,
        usage_count: Arc<AtomicUsize>,
        token_count: Arc<AtomicUsize>,
        reset_credits_count: Arc<AtomicUsize>,
        stopped: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl MockServer {
        fn start(usage_replies: Vec<MockReply>, token_replies: Vec<MockReply>) -> Self {
            Self::start_with_reset_credits(usage_replies, token_replies, Vec::new())
        }

        fn start_with_reset_credits(
            usage_replies: Vec<MockReply>,
            token_replies: Vec<MockReply>,
            reset_credits_replies: Vec<MockReply>,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
            let address = listener.local_addr().expect("mock address");
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let usage_count = Arc::new(AtomicUsize::new(0));
            let token_count = Arc::new(AtomicUsize::new(0));
            let reset_credits_count = Arc::new(AtomicUsize::new(0));
            let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let expected =
                usage_replies.len() + token_replies.len() + reset_credits_replies.len();
            let requests_thread = requests.clone();
            let usage_thread = usage_count.clone();
            let token_thread = token_count.clone();
            let reset_credits_thread = reset_credits_count.clone();
            let stopped_thread = stopped.clone();
            let handle = std::thread::spawn(move || {
                listener
                    .set_nonblocking(true)
                    .expect("mock listener nonblocking");
                // A client making fewer calls than budgeted must fail its own
                // assertion instead of hanging teardown, so the wait is bounded
                // and teardown can stop the loop early.
                let deadline = std::time::Instant::now() + Duration::from_secs(20);
                let mut served = 0;
                while served < expected
                    && !stopped_thread.load(Ordering::SeqCst)
                    && std::time::Instant::now() < deadline
                {
                    let Ok((mut socket, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    // Accepted sockets inherit the listener's nonblocking mode on
                    // Windows; reads must block or the request looks empty.
                    socket.set_nonblocking(false).expect("mock socket blocking");
                    socket
                        .set_read_timeout(Some(Duration::from_secs(10)))
                        .expect("mock read timeout");
                    let Some(request) = read_http_request(&mut socket) else {
                        continue;
                    };
                    let (status, body) = if request.path.contains("/oauth/token") {
                        let index = token_thread.fetch_add(1, Ordering::SeqCst);
                        token_replies
                            .get(index)
                            .map(|reply| (reply.status, reply.body.clone()))
                            .unwrap_or((500, "{}".to_string()))
                    } else if request.path.contains("rate-limit-reset-credits") {
                        let index = reset_credits_thread.fetch_add(1, Ordering::SeqCst);
                        reset_credits_replies
                            .get(index)
                            .map(|reply| (reply.status, reply.body.clone()))
                            .unwrap_or((500, "{}".to_string()))
                    } else {
                        let index = usage_thread.fetch_add(1, Ordering::SeqCst);
                        usage_replies
                            .get(index)
                            .map(|reply| (reply.status, reply.body.clone()))
                            .unwrap_or((500, "{}".to_string()))
                    };
                    requests_thread.lock().expect("requests lock").push(request);
                    served += 1;
                    let _ = write!(
                        socket,
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            Self {
                usage_url: format!("http://{address}/backend-api/wham/usage"),
                token_url: format!("http://{address}/oauth/token"),
                reset_credits_url: format!(
                    "http://{address}/backend-api/wham/rate-limit-reset-credits"
                ),
                requests,
                usage_count,
                token_count,
                reset_credits_count,
                stopped,
                handle: Some(handle),
            }
        }

        fn requests(&self) -> Vec<MockRequest> {
            self.requests.lock().expect("requests lock").clone()
        }

        fn usage_calls(&self) -> usize {
            self.usage_count.load(Ordering::SeqCst)
        }

        fn token_calls(&self) -> usize {
            self.token_count.load(Ordering::SeqCst)
        }

        fn reset_credits_calls(&self) -> usize {
            self.reset_credits_count.load(Ordering::SeqCst)
        }

        fn authorization_headers(&self) -> Vec<String> {
            self.requests()
                .into_iter()
                .filter(|request| !request.path.contains("/oauth/token"))
                .filter_map(|request| request.header("Authorization"))
                .collect()
        }

        /// Form bodies of the OAuth exchange requests, in order.
        fn token_request_bodies(&self) -> Vec<String> {
            self.requests()
                .into_iter()
                .filter(|request| request.path.contains("/oauth/token"))
                .map(|request| request.body)
                .collect()
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                // The listener lives inside the thread, so the signal plus the
                // short sleep in the accept loop is what releases it.
                let _ = handle.join();
            }
        }
    }

    fn read_http_request(socket: &mut std::net::TcpStream) -> Option<MockRequest> {
        let mut bytes = Vec::new();
        let mut buffer = [0u8; 4096];
        let header_end = loop {
            let count = socket.read(&mut buffer).ok()?;
            if count == 0 {
                return None;
            }
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(index) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                break index + 4;
            }
        };
        let headers = String::from_utf8_lossy(&bytes[..header_end]).to_string();
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length:")
                    .map(|value| value.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        while bytes.len() < header_end + length {
            let count = socket.read(&mut buffer).ok()?;
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        let path = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or_default()
            .to_string();
        Some(MockRequest {
            path,
            headers,
            body: String::from_utf8_lossy(&bytes[header_end..]).to_string(),
        })
    }

    fn reply(status: u16, body: impl Into<String>) -> MockReply {
        MockReply {
            status,
            body: body.into(),
        }
    }

    fn ok_usage(used_percent: f64) -> MockReply {
        reply(200, usage_body(used_percent))
    }

    /// JWT-shaped token whose `exp` is `offset_seconds` from now.
    fn token(suffix: &str, offset_seconds: i64) -> String {
        let expiration = chrono::Utc::now().timestamp() + offset_seconds;
        let payload = serde_json::json!({ "exp": expiration, "sub": suffix });
        format!(
            "e30.{}.{suffix}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(&payload).unwrap())
        )
    }

    fn auth_with(access_token: &str, refresh_token: &str, account_id: &str) -> serde_json::Value {
        serde_json::json!({
            "auth_mode": "chatgpt",
            "last_refresh": "2026-01-01T00:00:00Z",
            "tokens": {
                "access_token": access_token,
                "refresh_token": refresh_token,
                "id_token": test_id_token(account_id),
                "account_id": account_id,
            }
        })
    }

    struct TestEnv {
        _root: tempfile::TempDir,
        db: SqliteDbState,
        provider_id: String,
    }

    impl TestEnv {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("temp codex root");
            *TEST_AUTH_ROOT.lock().expect("test auth root lock") = Some(root.path().to_path_buf());
            *TEST_STASH_PATH.lock().expect("test stash path lock") =
                Some(root.path().join("codex-login-stash.json"));
            let db = SqliteDbState::in_memory_for_test().expect("in-memory db");
            // A direct proxy keeps reqwest from picking up env proxies for the
            // loopback mock server.
            db.with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::Settings,
                    "app",
                    &serde_json::json!({"proxy_mode": "direct"}),
                )
            })
            .expect("settings");
            let provider_id = "provider-a".to_string();
            db.with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::CliProvider(Cli::Codex),
                    &provider_id,
                    &serde_json::json!({"category": "official", "name": "Official"}),
                )
            })
            .expect("provider");
            Self {
                _root: root,
                db,
                provider_id,
            }
        }

        fn write_runtime_auth(&self, auth: &serde_json::Value) {
            std::fs::write(
                self._root.path().join("auth.json"),
                serde_json::to_string_pretty(auth).unwrap(),
            )
            .expect("write runtime auth");
        }

        fn read_runtime_auth(&self) -> serde_json::Value {
            std::fs::read_to_string(self._root.path().join("auth.json"))
                .ok()
                .and_then(|content| serde_json::from_str(&content).ok())
                .unwrap_or_else(|| serde_json::json!({}))
        }

        async fn save_account(
            &self,
            auth: &serde_json::Value,
            applied: bool,
        ) -> CodexOfficialAccount {
            let mut content =
                build_account_content_from_auth_snapshot(&self.provider_id, auth, None, None)
                    .expect("account content");
            content.is_applied = applied;
            save_official_account(&self.db, &content)
                .await
                .expect("save account")
        }

        async fn refresh(&self, account_id: &str) -> Result<CodexOfficialAccount, String> {
            refresh_persisted_account_usage(&self.db, account_id)
                .await
                .map(|(account, _)| account)
        }

        async fn stored_snapshot(&self, account_id: &str) -> serde_json::Value {
            let account = load_official_account(&self.db, account_id)
                .await
                .expect("load account");
            auth_json_from_snapshot(account.auth_snapshot.as_deref().unwrap()).expect("snapshot")
        }

        fn set_provider_applied(&self, applied: bool) {
            self.db
                .with_conn(|conn| {
                    db_patch_fields(
                        conn,
                        DbTable::CliProvider(Cli::Codex),
                        &self.provider_id,
                        &[("is_applied", serde_json::Value::Bool(applied))],
                    )
                    .map(|_| ())
                })
                .expect("set provider applied");
        }

        async fn list_accounts(&self) -> Vec<CodexOfficialAccount> {
            list_codex_official_accounts_for_provider(&self.db, &self.provider_id)
                .await
                .expect("list official accounts")
        }

        fn write_raw_runtime_auth(&self, content: &str) {
            std::fs::write(self._root.path().join("auth.json"), content)
                .expect("write raw runtime auth");
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            *TEST_AUTH_ROOT.lock().expect("test auth root lock") = None;
            *TEST_STASH_PATH.lock().expect("test stash path lock") = None;
            clear_test_endpoints();
            // The 30s refresh cache is keyed by refresh token and process-wide;
            // a leftover entry would let a later test skip its OAuth exchange.
            if let Ok(mut cache) = OAUTH_REFRESH_CACHE.try_lock() {
                cache.clear();
            }
        }
    }

    /// Reset-card expiries are fetched alongside `wham/usage` in one refresh.
    #[tokio::test]
    async fn usage_and_reset_credits_are_fetched_together_and_persisted() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let future_expiry = (chrono::Utc::now() + chrono::Duration::days(7)).to_rfc3339();
        let reset_credits_body = serde_json::json!({
            "available_count": 99,
            "credits": [
                {"id": "a", "status": "available", "expires_at": future_expiry},
                {"id": "b", "status": "redeemed", "expires_at": future_expiry},
                {"id": "c", "status": "available", "expires_at": null}
            ]
        })
        .to_string();
        let usage_with_fallback_count = serde_json::json!({
            "rate_limit": {"primary_window": {
                "used_percent": 25.0,
                "limit_window_seconds": WEEK_WINDOW_SECONDS,
                "reset_at": 111
            }},
            "rate_limit_reset_credits": {"available_count": 1}
        })
        .to_string();
        let server = MockServer::start_with_reset_credits(
            vec![reply(200, usage_with_fallback_count)],
            Vec::new(),
            vec![reply(200, reset_credits_body)],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);
        set_test_reset_credits_endpoint(&server.reset_credits_url);

        let access = token("access-a", 30 * 24 * 60 * 60);
        let account = env
            .save_account(&auth_with(&access, "refresh-a", "account-reset"), false)
            .await;
        let refreshed = env.refresh(&account.id).await.expect("refresh");

        assert_eq!(server.usage_calls(), 1);
        assert_eq!(server.reset_credits_calls(), 1);
        assert_eq!(refreshed.limit_weekly_text.as_deref(), Some("75%"));
        assert_eq!(refreshed.reset_credits_available, Some(2));
        assert_eq!(
            refreshed.reset_credits_expires_at,
            Some(vec![Some(future_expiry), None])
        );

        let reset_request = server
            .requests()
            .into_iter()
            .find(|request| request.path.contains("rate-limit-reset-credits"))
            .expect("reset credits request");
        assert_eq!(
            reset_request.header("OpenAI-Beta").as_deref(),
            Some("codex-1")
        );
        assert_eq!(
            reset_request.header("Chatgpt-Account-Id").as_deref(),
            Some("account-reset")
        );
        let expected_authorization = format!("Bearer {access}");
        assert_eq!(
            reset_request.header("Authorization").as_deref(),
            Some(expected_authorization.as_str())
        );
    }

    /// A failed reset-card query must not fail usage; the usage count remains.
    #[tokio::test]
    async fn reset_credits_failure_falls_back_to_usage_available_count() {
        let _guard = TEST_GUARD.lock().await;
        for reset_reply in [reply(500, "{}"), reply(200, "<html>not json")] {
            let env = TestEnv::new();
            let usage_with_count = serde_json::json!({
                "rate_limit": {"primary_window": {
                    "used_percent": 25.0,
                    "limit_window_seconds": WEEK_WINDOW_SECONDS
                }},
                "rate_limit_reset_credits": {"available_count": 2}
            })
            .to_string();
            let server = MockServer::start_with_reset_credits(
                vec![reply(200, usage_with_count)],
                Vec::new(),
                vec![reset_reply],
            );
            set_test_endpoints(&server.usage_url, &server.token_url);
            set_test_reset_credits_endpoint(&server.reset_credits_url);

            let access = token("access-a", 30 * 24 * 60 * 60);
            let account = env
                .save_account(&auth_with(&access, "refresh-a", "account-a"), false)
                .await;
            let refreshed = env
                .refresh(&account.id)
                .await
                .expect("usage succeeds despite reset credits failure");

            assert_eq!(server.usage_calls(), 1);
            assert_eq!(server.reset_credits_calls(), 1);
            assert_eq!(refreshed.limit_weekly_text.as_deref(), Some("75%"));
            assert_eq!(refreshed.reset_credits_available, Some(2));
            assert_eq!(refreshed.reset_credits_expires_at, None);
            assert_eq!(refreshed.last_error, None);
        }
    }

    /// Scenario 1: usable stored credential, outside the refresh window.
    #[tokio::test]
    async fn usable_stored_credential_skips_exchange_and_persists_usage() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(vec![ok_usage(25.0)], Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);

        let access = token("access-a", 30 * 24 * 60 * 60);
        let account = env
            .save_account(&auth_with(&access, "refresh-a", "account-a"), false)
            .await;
        let refreshed = env.refresh(&account.id).await.expect("refresh");

        assert_eq!(server.usage_calls(), 1);
        assert_eq!(
            server.token_calls(),
            0,
            "no OAuth exchange when the token is fresh"
        );
        assert_eq!(
            server.authorization_headers(),
            vec![format!("Bearer {access}")]
        );
        assert_eq!(refreshed.limit_weekly_text.as_deref(), Some("75%"));
        assert_eq!(refreshed.last_error, None);
        assert!(refreshed.last_limits_fetched_at.is_some());
    }

    /// Scenario 2: stored token expired; usage must wait for the rotation.
    #[tokio::test]
    async fn expired_stored_credential_is_rotated_before_usage() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let fresh_access = token("access-new", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            vec![ok_usage(10.0)],
            vec![reply(200, token_body(&fresh_access, "refresh-new"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);

        let expired = token("access-old", -3600);
        let account = env
            .save_account(&auth_with(&expired, "refresh-old", "account-a"), false)
            .await;
        env.refresh(&account.id).await.expect("refresh");

        assert_eq!(server.token_calls(), 1);
        // The exchange must consume the stored refresh token, not a stale one.
        assert!(server.token_request_bodies()[0].contains("refresh-old"));
        assert_eq!(server.usage_calls(), 1);
        assert_eq!(
            server.authorization_headers(),
            vec![format!("Bearer {fresh_access}")]
        );
        let stored = env.stored_snapshot(&account.id).await;
        assert_eq!(stored["tokens"]["access_token"], fresh_access);
        assert_eq!(stored["tokens"]["refresh_token"], "refresh-new");
        // Not applied: the runtime file must stay untouched.
        assert_eq!(env.read_runtime_auth(), serde_json::json!({}));
    }

    /// Scenario 3: stored token expired, same-account runtime token still valid.
    #[tokio::test]
    async fn applied_account_adopts_newer_same_account_runtime_credential() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(vec![ok_usage(20.0)], Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);

        let runtime_access = token("access-runtime", 10 * 24 * 60 * 60);
        let runtime_auth = auth_with(&runtime_access, "refresh-runtime", "account-a");
        let account = env
            .save_account(
                &auth_with(
                    &token("access-stored", -3600),
                    "refresh-stored",
                    "account-a",
                ),
                true,
            )
            .await;
        env.write_runtime_auth(&runtime_auth);

        env.refresh(&account.id).await.expect("refresh");

        assert_eq!(
            server.token_calls(),
            0,
            "the runtime credential is used as-is"
        );
        assert_eq!(
            server.authorization_headers(),
            vec![format!("Bearer {runtime_access}")]
        );
        let stored = env.stored_snapshot(&account.id).await;
        assert_eq!(stored["tokens"]["access_token"], runtime_access);
        assert_eq!(stored["tokens"]["refresh_token"], "refresh-runtime");
    }

    /// Scenario 4: the runtime file belongs to a different login.
    #[tokio::test]
    async fn runtime_credential_of_another_account_is_never_borrowed() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(vec![ok_usage(30.0)], Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);

        let other_access = token("access-other", 20 * 24 * 60 * 60);
        let other_auth = auth_with(&other_access, "refresh-other", "account-b");
        let target_access = token("access-target", 20 * 24 * 60 * 60);
        let account = env
            .save_account(
                &auth_with(&target_access, "refresh-target", "account-a"),
                true,
            )
            .await;
        env.write_runtime_auth(&other_auth);

        env.refresh(&account.id).await.expect("refresh");

        assert_eq!(
            server.authorization_headers(),
            vec![format!("Bearer {target_access}")]
        );
        assert_eq!(server.token_calls(), 0);
        assert_eq!(
            env.read_runtime_auth(),
            other_auth,
            "another account's runtime login must be left alone"
        );
        assert_eq!(
            env.stored_snapshot(&account.id).await["tokens"]["access_token"],
            target_access
        );
    }

    /// Scenario 5: refreshing an unapplied account must not touch live state.
    #[tokio::test]
    async fn refreshing_unapplied_account_leaves_runtime_login_untouched() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(vec![ok_usage(40.0)], Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);

        let live_auth = auth_with(
            &token("access-live", 20 * 24 * 60 * 60),
            "refresh-live",
            "account-a",
        );
        env.write_runtime_auth(&live_auth);
        // Build the stored token once: `token()` stamps a fresh `exp` from
        // `Utc::now()`, so calling it again for the assertion yields a
        // different string whenever a whole second elapses in between.
        let stored_access = token("access-stored", 20 * 24 * 60 * 60);
        let account = env
            .save_account(
                &auth_with(&stored_access, "refresh-stored", "account-a"),
                false,
            )
            .await;

        env.refresh(&account.id).await.expect("refresh");

        assert_eq!(server.token_calls(), 0);
        assert_eq!(env.read_runtime_auth(), live_auth);
        assert_eq!(
            env.stored_snapshot(&account.id).await["tokens"]["access_token"],
            stored_access
        );
    }

    /// Scenario 6: unexpired token rejected once — force exactly one exchange.
    #[tokio::test]
    async fn unexpired_token_rejected_with_401_triggers_one_forced_recovery() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let rotated_access = token("access-rotated", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            vec![reply(401, "{}"), ok_usage(15.0)],
            vec![reply(200, token_body(&rotated_access, "refresh-rotated"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);

        let original_access = token("access-original", 20 * 24 * 60 * 60);
        let account = env
            .save_account(
                &auth_with(&original_access, "refresh-original", "account-a"),
                false,
            )
            .await;

        env.refresh(&account.id)
            .await
            .expect("refresh after recovery");

        assert_eq!(server.usage_calls(), 2, "one retry, not a loop");
        assert_eq!(server.token_calls(), 1);
        assert_eq!(
            server.authorization_headers(),
            vec![
                format!("Bearer {original_access}"),
                format!("Bearer {rotated_access}")
            ]
        );
        let stored = env.stored_snapshot(&account.id).await;
        assert_eq!(stored["tokens"]["access_token"], rotated_access);
        assert_eq!(stored["tokens"]["refresh_token"], "refresh-rotated");
    }

    /// Scenario 7: recovery is bounded; the second 401 asks for reauth.
    #[tokio::test]
    async fn second_401_after_recovery_reports_reauth_without_looping() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let rotated_access = token("access-rotated", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            vec![reply(401, "{}"), reply(401, "{}")],
            vec![reply(200, token_body(&rotated_access, "refresh-rotated"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);

        let account = env
            .save_account(
                &auth_with(
                    &token("access-original", 20 * 24 * 60 * 60),
                    "refresh-original",
                    "account-a",
                ),
                false,
            )
            .await;

        let error = env
            .refresh(&account.id)
            .await
            .expect_err("still unauthorized");

        assert!(error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert_eq!(server.usage_calls(), 2);
        assert_eq!(server.token_calls(), 1);
        let stored = load_official_account(&env.db, &account.id).await.unwrap();
        assert_eq!(stored.last_error.as_deref(), Some(error.as_str()));
        // Neither a success nor a new balance: the usage windows stay as they were.
        assert_eq!(stored.credits, None);
        assert_eq!(stored.limit_weekly_text, None);
    }

    /// Scenario 8: the refresh token itself is rejected.
    #[tokio::test]
    async fn rejected_refresh_token_reports_reauth_and_keeps_the_account() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(
            vec![reply(401, "{}")],
            vec![reply(400, r#"{"error":"invalid_grant"}"#)],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);

        let original = auth_with(
            &token("access-original", 20 * 24 * 60 * 60),
            "refresh-original",
            "account-a",
        );
        let account = env.save_account(&original, false).await;

        let error = env.refresh(&account.id).await.expect_err("reauth required");

        assert!(error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert_eq!(server.usage_calls(), 1);
        assert_eq!(server.token_calls(), 1);
        let stored = load_official_account(&env.db, &account.id).await.unwrap();
        assert_eq!(
            stored.auth_snapshot.as_deref().map(auth_json_from_snapshot),
            Some(Ok(original)),
            "the account record survives a reauth error"
        );
        assert!(stored.last_error.is_some());
    }

    /// Scenario 8b: an account stored without a refresh token.
    #[tokio::test]
    async fn missing_refresh_token_reports_reauth_without_any_request() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(Vec::new(), Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);
        let mut auth = auth_with(&token("access-a", -3600), "", "account-a");
        auth["tokens"]
            .as_object_mut()
            .unwrap()
            .remove("refresh_token");

        let account = env.save_account(&auth, false).await;
        let error = env
            .refresh(&account.id)
            .await
            .expect_err("no refresh token");

        assert!(error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert_eq!(server.usage_calls(), 0);
        assert_eq!(server.token_calls(), 0);
    }

    /// Scenario 8c: an unapplied account is refreshed by the background pass too.
    #[tokio::test]
    async fn background_pass_persists_a_non_applied_account_rotation() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let fresh_access = token("access-new", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            Vec::new(),
            vec![reply(200, token_body(&fresh_access, "refresh-new"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);
        let account = env
            .save_account(
                &auth_with(&token("access-old", -3600), "refresh-old", "account-a"),
                false,
            )
            .await;

        let prepared = prepare_persisted_account_credential(&env.db, &account.id)
            .await
            .expect("background preparation");

        assert_eq!(server.token_calls(), 1);
        assert_eq!(prepared.auth["tokens"]["refresh_token"], "refresh-new");
        assert!(!prepared.runtime_written);
        assert_eq!(
            env.stored_snapshot(&account.id).await["tokens"]["refresh_token"],
            "refresh-new"
        );
    }

    /// Scenario 9: rotation persists even when the usage call afterwards fails.
    #[tokio::test]
    async fn rotated_credential_is_persisted_before_a_failing_usage_call() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let fresh_access = token("access-new", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            vec![reply(500, "{}")],
            vec![reply(200, token_body(&fresh_access, "refresh-new"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);

        let account = env
            .save_account(
                &auth_with(&token("access-old", -3600), "refresh-old", "account-a"),
                false,
            )
            .await;

        let error = env.refresh(&account.id).await.expect_err("usage failed");
        assert!(!error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert!(error.contains("500"), "{error}");

        let stored = env.stored_snapshot(&account.id).await;
        assert_eq!(stored["tokens"]["refresh_token"], "refresh-new");
        assert_eq!(stored["tokens"]["access_token"], fresh_access);
        let row = load_official_account(&env.db, &account.id).await.unwrap();
        assert_eq!(row.credits, None);
        assert_eq!(row.last_limits_fetched_at, None);
    }

    /// Scenario 10: transient errors keep their meaning and never rotate.
    #[tokio::test]
    async fn transient_usage_errors_do_not_trigger_a_token_exchange() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        for (status, expected) in [(429u16, "429"), (500, "500"), (503, "503")] {
            let server = MockServer::start(vec![reply(status, "{}")], Vec::new());
            set_test_endpoints(&server.usage_url, &server.token_url);
            let account = env
                .save_account(
                    &auth_with(
                        &token("access-a", 20 * 24 * 60 * 60),
                        "refresh-a",
                        "account-a",
                    ),
                    false,
                )
                .await;

            let error = env.refresh(&account.id).await.expect_err("usage failed");

            assert!(error.contains(expected), "{error}");
            assert!(!error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
            assert_eq!(server.usage_calls(), 1);
            assert_eq!(server.token_calls(), 0);
        }
    }

    /// Scenario 11: the `__local__` virtual account expires and refreshes in place.
    #[tokio::test]
    async fn local_virtual_account_refreshes_its_expired_runtime_credential() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let fresh_access = token("access-new", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            vec![ok_usage(12.0)],
            vec![reply(200, token_body(&fresh_access, "refresh-new"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);
        env.write_runtime_auth(&auth_with(
            &token("access-old", -3600),
            "refresh-old",
            "account-a",
        ));

        let result = refresh_local_account_usage(&env.db)
            .await
            .expect("local usage");

        assert_eq!(result.usage.limit_weekly_text.as_deref(), Some("88%"));
        // The returned credential is the one that answered, not a later read.
        assert_eq!(result.credential["tokens"]["access_token"], fresh_access);
        assert!(result.runtime_written);
        assert_eq!(server.token_calls(), 1);
        assert_eq!(
            server.authorization_headers(),
            vec![format!("Bearer {fresh_access}")]
        );
        let runtime = env.read_runtime_auth();
        assert_eq!(runtime["tokens"]["access_token"], fresh_access);
        assert_eq!(runtime["tokens"]["refresh_token"], "refresh-new");
        // No persisted account was created as a side effect.
        assert!(list_persisted_official_accounts(&env.db, &env.provider_id)
            .await
            .unwrap()
            .is_empty());
    }

    /// Scenario 12: a concurrent rotation must not consume the old token twice.
    #[tokio::test]
    async fn credential_is_reread_after_waiting_for_the_oauth_lock() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(vec![ok_usage(18.0)], Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);
        let account = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                false,
            )
            .await;

        // Simulate another writer rotating the row while this refresh waits.
        let rotated_access = token("access-rotated", 30 * 24 * 60 * 60);
        let rotated = auth_with(&rotated_access, "refresh-rotated", "account-a");
        let row = load_official_account(&env.db, &account.id).await.unwrap();
        persist_refreshed_account_snapshot(&env.db, &row, &rotated)
            .await
            .expect("simulated concurrent rotation");

        env.refresh(&account.id).await.expect("refresh");

        assert_eq!(
            server.token_calls(),
            0,
            "the rotated credential is still fresh"
        );
        assert_eq!(
            server.authorization_headers(),
            vec![format!("Bearer {rotated_access}")]
        );
    }

    /// Scenario 11b: the `__local__` account also recovers from a 401.
    #[tokio::test]
    async fn local_virtual_account_recovers_from_401_with_a_forced_exchange() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let rotated_access = token("access-rotated", 30 * 24 * 60 * 60);
        let server = MockServer::start(
            vec![reply(401, "{}"), ok_usage(8.0)],
            vec![reply(200, token_body(&rotated_access, "refresh-rotated"))],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);
        let original_access = token("access-original", 20 * 24 * 60 * 60);
        let mut initial = auth_with(&original_access, "refresh-original", "account-a");
        // A field Codex itself owns and AI Toolbox must keep verbatim.
        initial["runtime_owned"] = serde_json::json!({ "keep": true });
        env.write_runtime_auth(&initial);

        let result = refresh_local_account_usage(&env.db)
            .await
            .expect("local usage after recovery");

        assert_eq!(server.usage_calls(), 2);
        assert_eq!(server.token_calls(), 1);
        assert_eq!(result.usage.limit_weekly_text.as_deref(), Some("92%"));
        assert!(result.runtime_written);
        let runtime = env.read_runtime_auth();
        assert_eq!(runtime["tokens"]["access_token"], rotated_access);
        assert_eq!(runtime["tokens"]["refresh_token"], "refresh-rotated");
        assert_eq!(runtime["runtime_owned"]["keep"], true);
    }

    /// Scenario 13: a late response cannot overwrite the newly applied account.
    #[tokio::test]
    async fn runtime_write_is_skipped_when_the_account_was_switched_away() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let switched_auth = auth_with(
            &token("access-switched", 25 * 24 * 60 * 60),
            "refresh-switched",
            "account-b",
        );
        env.write_runtime_auth(&switched_auth);
        let rotated = auth_with(
            &token("access-rotated", 30 * 24 * 60 * 60),
            "refresh-rotated",
            "account-a",
        );

        // The row was applied when the request started but is no longer applied.
        let account = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                false,
            )
            .await;
        let wrote = write_runtime_credential_if_still_applied(&env.db, &account.id, &rotated)
            .await
            .expect("write check");

        assert!(!wrote);
        assert_eq!(env.read_runtime_auth(), switched_auth);
    }

    /// Scenario 14: a missing or broken snapshot never sends a usage request.
    #[tokio::test]
    async fn missing_or_broken_snapshot_sends_no_usage_request() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(Vec::new(), Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);

        for snapshot in [
            serde_json::Value::Null,
            serde_json::Value::String("not-json".to_string()),
            serde_json::json!(r#"{"tokens":{"access_token":" "}}"#),
        ] {
            let account = env
                .save_account(
                    &auth_with(
                        &token("access-a", 20 * 24 * 60 * 60),
                        "refresh-a",
                        "account-a",
                    ),
                    false,
                )
                .await;
            env.db
                .with_conn(|conn| {
                    db_patch_fields(
                        conn,
                        DbTable::CliOfficialAccount(Cli::Codex),
                        &account.id,
                        &[("auth_snapshot", snapshot.clone())],
                    )
                    .map(|_| ())
                })
                .unwrap();

            let error = env
                .refresh(&account.id)
                .await
                .expect_err("unusable snapshot");
            assert!(!error.is_empty());
        }

        assert_eq!(server.usage_calls(), 0);
        assert_eq!(server.token_calls(), 0);
    }

    /// Scenario 15: header account id follows the credential actually used.
    #[tokio::test]
    async fn account_header_comes_from_the_recovered_credential() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(
            vec![reply(401, "{}"), ok_usage(22.0)],
            vec![reply(
                200,
                serde_json::json!({
                    "access_token": token("access-a-rotated", 30 * 24 * 60 * 60),
                    "refresh_token": "refresh-a-rotated",
                    "id_token": test_id_token("account-a"),
                })
                .to_string(),
            )],
        );
        set_test_endpoints(&server.usage_url, &server.token_url);
        let account = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                false,
            )
            .await;

        env.refresh(&account.id).await.expect("refresh");

        let headers: Vec<String> = server
            .requests()
            .into_iter()
            .filter(|request| !request.path.contains("/oauth/token"))
            .filter_map(|request| request.header("Chatgpt-Account-Id"))
            .collect();
        assert_eq!(
            headers,
            vec!["account-a".to_string(), "account-a".to_string()]
        );
    }

    /// Scenario 16: a failed refresh stays a failure on the stored row.
    #[tokio::test]
    async fn failed_refresh_keeps_previous_usage_and_records_the_error() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let success = MockServer::start(vec![ok_usage(35.0)], Vec::new());
        set_test_endpoints(&success.usage_url, &success.token_url);
        let account = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                false,
            )
            .await;
        let first = env.refresh(&account.id).await.expect("first refresh");
        assert_eq!(first.limit_weekly_text.as_deref(), Some("65%"));
        let first_fetched_at = first.last_limits_fetched_at.clone();

        let failing = MockServer::start(vec![reply(503, "{}")], Vec::new());
        set_test_endpoints(&failing.usage_url, &failing.token_url);
        let error = env
            .refresh(&account.id)
            .await
            .expect_err("second refresh fails");

        let stored = load_official_account(&env.db, &account.id).await.unwrap();
        assert_eq!(stored.last_error.as_deref(), Some(error.as_str()));
        // Windows and the last success time are not rewritten by a failure.
        assert_eq!(stored.limit_weekly_text.as_deref(), Some("65%"));
        assert_eq!(stored.last_limits_fetched_at, first_fetched_at);
        // Credits are the exception: the cached balance is invalidated.
        assert_eq!(stored.credits, None);
    }

    fn stash_path() -> std::path::PathBuf {
        codex_login_stash_path()
    }

    /// A managed account adopts a provably newer runtime credential and never
    /// goes into the local stash.
    #[tokio::test]
    async fn overwrite_protection_recycles_a_newer_runtime_credential() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let account = env
            .save_account(
                &auth_with(
                    &token("access-stored", -3600),
                    "refresh-stored",
                    "account-a",
                ),
                false,
            )
            .await;
        let runtime = auth_with(
            &token("access-runtime", 30 * 24 * 60 * 60),
            "refresh-runtime",
            "account-a",
        );
        let stash_path = stash_path();

        protect_live_official_auth_before_overwrite(&env.db, &stash_path, &runtime, true)
            .await
            .expect("protect live auth");

        let stored = env.stored_snapshot(&account.id).await;
        assert_eq!(
            stored["tokens"]["access_token"],
            runtime["tokens"]["access_token"]
        );
        assert_eq!(stored["tokens"]["refresh_token"], "refresh-runtime");
        assert!(!stash_path.exists(), "managed logins never enter the stash");
    }

    /// An older runtime credential must not roll the stored row backwards.
    #[tokio::test]
    async fn overwrite_protection_keeps_the_stored_credential_when_runtime_is_older() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let account = env
            .save_account(
                &auth_with(
                    &token("access-stored", 30 * 24 * 60 * 60),
                    "refresh-stored",
                    "account-a",
                ),
                false,
            )
            .await;
        let runtime = auth_with(
            &token("access-runtime", 10 * 24 * 60 * 60),
            "refresh-runtime",
            "account-a",
        );
        let stash_path = stash_path();

        protect_live_official_auth_before_overwrite(&env.db, &stash_path, &runtime, true)
            .await
            .expect("protect live auth");

        let stored = env.stored_snapshot(&account.id).await;
        assert_eq!(stored["tokens"]["refresh_token"], "refresh-stored");
        assert!(!stash_path.exists());
    }

    /// An unmanaged local login is stashed verbatim while `stash_unmanaged`
    /// is true, without touching any managed row.
    #[tokio::test]
    async fn overwrite_protection_stashes_an_unmanaged_login() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let managed = env
            .save_account(
                &auth_with(
                    &token("access-managed", 20 * 24 * 60 * 60),
                    "refresh-managed",
                    "account-a",
                ),
                false,
            )
            .await;
        let unmanaged = auth_with(
            &token("access-local", 20 * 24 * 60 * 60),
            "refresh-local",
            "account-b",
        );
        let stash_path = stash_path();

        protect_live_official_auth_before_overwrite(&env.db, &stash_path, &unmanaged, true)
            .await
            .expect("protect live auth");

        let stash = login_stash::read_stash(&stash_path).expect("read stash");
        let key = login_stash::stash_identity_key(&unmanaged);
        assert_eq!(stash.logins.get(&key), Some(&unmanaged));
        assert_eq!(stash.last.as_deref(), Some(key.as_str()));
        assert_eq!(
            env.stored_snapshot(&managed.id).await["tokens"]["refresh_token"],
            "refresh-managed",
            "an unrelated managed row is left alone"
        );
    }

    /// A corrupt stash blocks the switch instead of silently losing logins.
    #[tokio::test]
    async fn overwrite_protection_refuses_a_corrupt_stash() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let unmanaged = auth_with(
            &token("access-local", 20 * 24 * 60 * 60),
            "refresh-local",
            "account-b",
        );
        let stash_path = stash_path();
        std::fs::write(&stash_path, b"{not json").expect("write corrupt stash");

        let error =
            protect_live_official_auth_before_overwrite(&env.db, &stash_path, &unmanaged, true)
                .await
                .expect_err("corrupt stash must abort");
        assert!(error.contains("cannot be parsed"), "{error}");
        assert_eq!(std::fs::read(&stash_path).unwrap(), b"{not json");
    }

    /// Without the stash permission the unmanaged login is simply left alone.
    #[tokio::test]
    async fn overwrite_protection_does_not_stash_when_disabled() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let unmanaged = auth_with(
            &token("access-local", 20 * 24 * 60 * 60),
            "refresh-local",
            "account-b",
        );
        let stash_path = stash_path();

        protect_live_official_auth_before_overwrite(&env.db, &stash_path, &unmanaged, false)
            .await
            .expect("protect live auth");

        assert!(!stash_path.exists());
    }

    /// A non-official live auth (API key mode) is never stashed.
    #[tokio::test]
    async fn overwrite_protection_ignores_non_official_runtime_auth() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let stash_path = stash_path();

        protect_live_official_auth_before_overwrite(
            &env.db,
            &stash_path,
            &serde_json::json!({"OPENAI_API_KEY": "sk-test", "auth_mode": "apikey"}),
            true,
        )
        .await
        .expect("protect live auth");

        assert!(!stash_path.exists());
    }

    /// Listing an applied official provider follows the live auth.json: a drift
    /// to another saved account moves the applied flag and absorbs the newer
    /// runtime credential.
    #[tokio::test]
    async fn applied_official_list_follows_a_drifted_runtime_account() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        env.set_provider_applied(true);

        let account_a = env
            .save_account(
                &auth_with(
                    &token("access-a", 10 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                true,
            )
            .await;
        let account_b = env
            .save_account(
                &auth_with(
                    &token("access-b-old", 20 * 24 * 60 * 60),
                    "refresh-b-old",
                    "account-b",
                ),
                false,
            )
            .await;
        let runtime_access = token("access-b-new", 30 * 24 * 60 * 60);
        env.write_runtime_auth(&auth_with(&runtime_access, "refresh-b-new", "account-b"));

        let accounts = env.list_accounts().await;

        assert_eq!(
            accounts.len(),
            2,
            "no virtual row while a saved account is live"
        );
        let listed_a = accounts
            .iter()
            .find(|account| account.id == account_a.id)
            .expect("account a");
        let listed_b = accounts
            .iter()
            .find(|account| account.id == account_b.id)
            .expect("account b");
        assert!(!listed_a.is_applied);
        assert!(listed_b.is_applied);

        let stored_b = env.stored_snapshot(&account_b.id).await;
        assert_eq!(stored_b["tokens"]["access_token"], runtime_access);
        assert_eq!(stored_b["tokens"]["refresh_token"], "refresh-b-new");

        assert!(
            !load_official_account(&env.db, &account_a.id)
                .await
                .unwrap()
                .is_applied
        );
        assert!(
            load_official_account(&env.db, &account_b.id)
                .await
                .unwrap()
                .is_applied
        );
    }

    /// An unmanaged login in auth.json clears every saved flag and shows the
    /// virtual `__local__` row.
    #[tokio::test]
    async fn applied_official_list_clears_flags_for_an_unmanaged_runtime_login() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        env.set_provider_applied(true);
        let account_a = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                true,
            )
            .await;
        env.write_runtime_auth(&auth_with(
            &token("access-c", 20 * 24 * 60 * 60),
            "refresh-c",
            "account-c",
        ));

        let accounts = env.list_accounts().await;

        let listed_a = accounts
            .iter()
            .find(|account| account.id == account_a.id)
            .expect("account a");
        assert!(!listed_a.is_applied);
        let virtual_row = accounts.last().expect("virtual row");
        assert_eq!(virtual_row.id, LOCAL_OFFICIAL_ACCOUNT_ID);
        assert!(virtual_row.is_virtual);
        assert!(!virtual_row.is_applied);
        assert!(
            !load_official_account(&env.db, &account_a.id)
                .await
                .unwrap()
                .is_applied
        );
    }

    /// A logged-out runtime clears every saved flag and shows no virtual row.
    #[tokio::test]
    async fn applied_official_list_clears_flags_after_runtime_logout() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        env.set_provider_applied(true);
        let account_a = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                true,
            )
            .await;
        env.write_runtime_auth(&serde_json::json!({}));

        let accounts = env.list_accounts().await;

        assert_eq!(accounts.len(), 1);
        assert!(!accounts[0].is_applied);
        assert!(
            !load_official_account(&env.db, &account_a.id)
                .await
                .unwrap()
                .is_applied
        );
    }

    /// A third-party applied provider keeps the preserved official login in
    /// auth.json without ever claiming a saved account is applied.
    #[tokio::test]
    async fn third_party_applied_provider_never_marks_saved_accounts_applied() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        env.set_provider_applied(false);
        let account_a = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                false,
            )
            .await;
        env.write_runtime_auth(&auth_with(
            &token("access-a-new", 30 * 24 * 60 * 60),
            "refresh-a-new",
            "account-a",
        ));

        let accounts = env.list_accounts().await;

        assert_eq!(accounts.len(), 1);
        assert!(!accounts[0].is_applied);
        assert!(
            !load_official_account(&env.db, &account_a.id)
                .await
                .unwrap()
                .is_applied
        );
        // The whole reconciliation is gated on the official provider being
        // applied, so the preserved runtime snapshot is not absorbed either.
        assert_eq!(
            env.stored_snapshot(&account_a.id).await["tokens"]["refresh_token"],
            "refresh-a"
        );
    }

    /// A corrupt auth.json downgrades to the persisted flags instead of
    /// clearing them.
    #[tokio::test]
    async fn corrupt_runtime_auth_keeps_the_persisted_applied_flag() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        env.set_provider_applied(true);
        let account_a = env
            .save_account(
                &auth_with(
                    &token("access-a", 20 * 24 * 60 * 60),
                    "refresh-a",
                    "account-a",
                ),
                true,
            )
            .await;
        env.write_raw_runtime_auth("{not json");

        let accounts = env.list_accounts().await;

        assert_eq!(accounts.len(), 1);
        assert!(accounts[0].is_applied);
        assert!(
            load_official_account(&env.db, &account_a.id)
                .await
                .unwrap()
                .is_applied
        );
    }

    #[test]
    fn workspace_identity_never_falls_back_to_same_email_or_refresh_token() {
        let team_a = auth_with_email(
            &token("access-a", 30 * 24 * 60 * 60),
            "shared-refresh",
            "shared@example.com",
            "team-a",
        );
        let team_b = auth_with_email(
            &token("access-b", 30 * 24 * 60 * 60),
            "shared-refresh",
            "shared@example.com",
            "team-b",
        );

        assert!(
            !auth_identities_match(&team_a, &team_b),
            "the same email and refresh token must not match two workspaces"
        );
        assert!(auth_identities_match(&team_a, &team_a));

        let rotated_same_workspace = auth_with_email(
            &token("access-a-new", 30 * 24 * 60 * 60),
            "rotated-refresh",
            "shared@example.com",
            "team-a",
        );
        assert!(
            auth_identities_match(&team_a, &rotated_same_workspace),
            "workspace id wins over refresh token rotation"
        );

        let missing_workspace = legacy_auth_without_workspace(
            &token("access-legacy", 30 * 24 * 60 * 60),
            "shared-refresh",
            "shared@example.com",
        );
        assert!(
            !auth_identities_match(&team_a, &missing_workspace),
            "one side with a workspace id cannot prove equality with a legacy login"
        );
        assert!(
            auth_identities_match(&missing_workspace, &missing_workspace),
            "legacy logins without workspace ids still compare by email"
        );
    }

    #[tokio::test]
    async fn refresh_rejects_token_response_from_another_workspace() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let refreshed_access = token("access-refreshed", 20 * 24 * 60 * 60);
        let switched_response = serde_json::json!({
            "access_token": refreshed_access,
            "refresh_token": "refresh-rotated",
            "id_token": id_token_with_email("shared@example.com", "account-b")
        })
        .to_string();
        let server = MockServer::start(Vec::new(), vec![reply(200, switched_response)]);
        set_test_endpoints(&server.usage_url, &server.token_url);

        let stored_access = token("access-stored", -3600);
        let account = env
            .save_account(
                &auth_with_email(
                    &stored_access,
                    "refresh-a",
                    "shared@example.com",
                    "account-a",
                ),
                false,
            )
            .await;

        let error = env
            .refresh(&account.id)
            .await
            .expect_err("a refresh response for another workspace must be rejected");
        assert!(error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert!(error.contains("workspace"), "{error}");
        assert_eq!(server.token_calls(), 1);
        assert_eq!(server.usage_calls(), 0);

        let snapshot = env.stored_snapshot(&account.id).await;
        assert_eq!(snapshot["tokens"]["account_id"], "account-a");
        assert_eq!(snapshot["tokens"]["refresh_token"], "refresh-a");
        assert_eq!(snapshot["tokens"]["access_token"], stored_access);
        let stored = load_official_account(&env.db, &account.id).await.unwrap();
        assert_eq!(stored.account_id.as_deref(), Some("account-a"));
        assert!(
            !OAUTH_REFRESH_CACHE
                .lock()
                .await
                .contains_key("refresh-a"),
            "a rejected workspace response must not enter the refresh cache"
        );
    }

    #[tokio::test]
    async fn refresh_rejects_cached_token_response_from_another_workspace() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let server = MockServer::start(Vec::new(), Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);
        OAUTH_REFRESH_CACHE.lock().await.insert(
            "refresh-cached".to_string(),
            (
                std::time::Instant::now(),
                OAuthTokenResponse {
                    access_token: token("access-switched", 30 * 24 * 60 * 60),
                    refresh_token: Some("refresh-cached-rotated".to_string()),
                    id_token: Some(id_token_with_email("shared@example.com", "account-b")),
                },
            ),
        );

        let stored_access = token("access-stored", -3600);
        let account = env
            .save_account(
                &auth_with_email(
                    &stored_access,
                    "refresh-cached",
                    "shared@example.com",
                    "account-a",
                ),
                false,
            )
            .await;

        let error = env
            .refresh(&account.id)
            .await
            .expect_err("a cached response for another workspace must be rejected");
        assert!(error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert!(error.contains("workspace"), "{error}");
        assert_eq!(server.token_calls(), 0);

        let snapshot = env.stored_snapshot(&account.id).await;
        assert_eq!(snapshot["tokens"]["account_id"], "account-a");
        assert_eq!(snapshot["tokens"]["refresh_token"], "refresh-cached");
        assert_eq!(snapshot["tokens"]["access_token"], stored_access);
    }

    #[tokio::test]
    async fn refresh_does_not_consume_refresh_token_after_live_workspace_switch() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        env.set_provider_applied(true);
        let stored_access = token("access-stored", -3600);
        let account = env
            .save_account(
                &auth_with_email(
                    &stored_access,
                    "shared-refresh",
                    "shared@example.com",
                    "account-a",
                ),
                true,
            )
            .await;
        let live_auth = auth_with_email(
            &token("access-live", 30 * 24 * 60 * 60),
            "shared-refresh",
            "shared@example.com",
            "account-b",
        );
        env.write_runtime_auth(&live_auth);
        let server = MockServer::start(Vec::new(), Vec::new());
        set_test_endpoints(&server.usage_url, &server.token_url);

        let error = env
            .refresh(&account.id)
            .await
            .expect_err("a live workspace switch must block the stored account refresh");
        assert!(error.contains(CODEX_REAUTH_REQUIRED_MARKER), "{error}");
        assert!(error.contains("workspace"), "{error}");
        assert_eq!(server.token_calls(), 0);
        assert_eq!(server.usage_calls(), 0);

        let snapshot = env.stored_snapshot(&account.id).await;
        assert_eq!(snapshot["tokens"]["account_id"], "account-a");
        assert_eq!(snapshot["tokens"]["refresh_token"], "shared-refresh");
        assert_eq!(snapshot["tokens"]["access_token"], stored_access);
        assert_eq!(
            env.read_runtime_auth(),
            live_auth,
            "the live auth.json must stay on the switched workspace"
        );

        let accounts = env.list_accounts().await;
        let listed_a = accounts
            .iter()
            .find(|listed| listed.id == account.id)
            .expect("account a");
        assert!(!listed_a.is_applied);
        let virtual_row = accounts.last().expect("virtual row");
        assert_eq!(virtual_row.id, LOCAL_OFFICIAL_ACCOUNT_ID);
        assert!(virtual_row.is_virtual);
        assert_eq!(virtual_row.account_id.as_deref(), Some("account-b"));
        assert_eq!(
            env.stored_snapshot(&account.id).await["tokens"]["access_token"],
            stored_access,
            "listing must not absorb the other workspace's newer token"
        );
    }

    #[tokio::test]
    async fn matching_and_overwrite_protection_keep_same_email_workspaces_apart() {
        let _guard = TEST_GUARD.lock().await;
        let env = TestEnv::new();
        let stored_access = token("access-a", -3600);
        let account_a = env
            .save_account(
                &auth_with_email(
                    &stored_access,
                    "shared-refresh",
                    "shared@example.com",
                    "account-a",
                ),
                false,
            )
            .await;
        let legacy_account = env
            .save_account(
                &legacy_auth_without_workspace(
                    &token("access-legacy", 30 * 24 * 60 * 60),
                    "legacy-refresh",
                    "shared@example.com",
                ),
                false,
            )
            .await;
        let other_workspace = auth_with_email(
            &token("access-b", 30 * 24 * 60 * 60),
            "shared-refresh",
            "shared@example.com",
            "account-b",
        );

        let matched = find_matching_official_account(&env.db, &env.provider_id, &other_workspace)
            .await
            .expect("find matching account");
        assert!(
            matched.is_none(),
            "another workspace sharing the email and refresh token must not match"
        );

        let same_workspace = auth_with_email(
            &token("access-a-new", 30 * 24 * 60 * 60),
            "shared-refresh-rotated",
            "shared@example.com",
            "account-a",
        );
        let matched = find_matching_official_account(&env.db, &env.provider_id, &same_workspace)
            .await
            .expect("find matching account")
            .expect("same workspace must match even after refresh token rotation");
        assert_eq!(matched.id, account_a.id);

        let legacy_login = legacy_auth_without_workspace(
            &token("access-legacy-new", 30 * 24 * 60 * 60),
            "legacy-refresh-rotated",
            "shared@example.com",
        );
        let matched = find_matching_official_account(&env.db, &env.provider_id, &legacy_login)
            .await
            .expect("find matching account")
            .expect("legacy logins without workspace ids still match by email");
        assert_eq!(matched.id, legacy_account.id);

        let stash_path = stash_path();
        protect_live_official_auth_before_overwrite(
            &env.db,
            &stash_path,
            &other_workspace,
            false,
        )
        .await
        .expect("protect live auth");
        assert_eq!(
            env.stored_snapshot(&account_a.id).await["tokens"]["access_token"],
            stored_access
        );
        assert!(!stash_path.exists());

        protect_live_official_auth_before_overwrite(&env.db, &stash_path, &other_workspace, true)
            .await
            .expect("protect live auth");
        let stash = login_stash::read_stash(&stash_path).expect("read stash");
        let key = login_stash::stash_identity_key(&other_workspace);
        assert_eq!(stash.logins.get(&key), Some(&other_workspace));
        assert_eq!(
            env.stored_snapshot(&account_a.id).await["tokens"]["access_token"],
            stored_access,
            "the managed workspace row must stay untouched"
        );
        assert_eq!(
            env.stored_snapshot(&legacy_account.id).await["tokens"]["refresh_token"],
            "legacy-refresh"
        );
    }
}
