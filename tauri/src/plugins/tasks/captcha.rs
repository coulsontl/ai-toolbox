//! Client for the external CF auto-solve (captcha) service.
//!
//! The service exposes Turnstile token solving and full-page Cloudflare
//! `cf_clearance` cookie solving. Tasks are submitted with `POST /turnstile`
//! or `POST /cf_clearance`, then polled with `GET /result?id=<taskId>` until
//! ready or until the configured deadline expires. `GET /balance` returns the
//! account quota snapshot.
//!
//! The caller supplies the HTTP client (so the app's rustls/proxy rules stay in
//! one place). The API key is only ever sent as an `Authorization: Bearer`
//! header; response tokens, cookies and the key itself are never logged or
//! embedded in error messages.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::ACCEPT;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::db::SqliteDbState;
use crate::http_client::ProxyMode;
use crate::plugins::bun_host::redact_secrets;
use crate::settings::proxy_pool::find_proxy_profile_by_id;

use super::types::{TaskCaptchaBalance, TaskCaptchaSettingsRecord};

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);
const MAX_ERROR_DESCRIPTION_CHARS: usize = 300;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CfClearanceCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnstileSolution {
    pub token: String,
    pub user_agent: Option<String>,
    pub cf_clearance: Option<CfClearanceCookie>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CfClearanceSolution {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
    pub user_agent: Option<String>,
    pub proxy: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptchaError {
    pub code: Option<String>,
    pub message: String,
}

impl std::fmt::Display for CaptchaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CaptchaError {}

impl CaptchaError {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            code: None,
            message: message.into(),
        }
    }

    fn timeout() -> Self {
        Self {
            code: Some("ERROR_TIMEOUT".to_string()),
            message: describe_error_code("ERROR_TIMEOUT", None),
        }
    }

    fn cancelled() -> Self {
        Self::plain("The task was stopped")
    }
}

#[derive(Clone)]
pub struct CaptchaCancel {
    pub flag: Arc<AtomicBool>,
    pub notify: Arc<Notify>,
}

#[derive(Clone, Copy, Debug)]
struct CaptchaTiming {
    poll_interval: Duration,
    timeout: Option<Duration>,
}

impl CaptchaTiming {
    fn from_settings(settings: &TaskCaptchaSettingsRecord) -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
            timeout: Some(Duration::from_secs(
                u64::from(settings.timeout_secs.clamp(1, 3600)),
            )),
        }
    }

    fn timeout_duration(&self, settings: &TaskCaptchaSettingsRecord) -> Duration {
        self.timeout
            .unwrap_or_else(|| Duration::from_secs(u64::from(settings.timeout_secs.clamp(1, 3600))))
    }
}

/// Fetch the account balance snapshot.
///
/// The service documents this endpoint with only the bearer token: it must
/// stay `GET {baseUrl}/balance` with no extra query parameters.
pub async fn fetch_balance(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    api_key: &str,
) -> Result<TaskCaptchaBalance, CaptchaError> {
    let timing = CaptchaTiming::from_settings(settings);
    fetch_balance_with_timing(client, settings, api_key, timing).await
}

async fn fetch_balance_with_timing(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    api_key: &str,
    timing: CaptchaTiming,
) -> Result<TaskCaptchaBalance, CaptchaError> {
    let base = service_base_url(settings)?;
    let url = format!("{base}/balance");
    let request = client
        .get(url)
        .bearer_auth(api_key)
        .header(ACCEPT, "application/json");
    let remaining = timing.timeout_duration(settings);
    let (status, parsed) = run_request(request, None, remaining).await?;
    if let Some(error) = envelope_error(status, parsed.as_ref()) {
        return Err(error);
    }
    let value = parsed.ok_or_else(|| CaptchaError::plain("captcha service returned an invalid JSON response"))?;
    Ok(TaskCaptchaBalance {
        balance: number_field(&value, &["balance"]),
        quota_total: number_field(&value, &["quota_total", "quotaTotal"]),
        quota_used: number_field(&value, &["quota_used", "quotaUsed"]),
        daily_limit: number_field(&value, &["daily_limit", "dailyLimit"]),
        daily_used: number_field(&value, &["daily_used", "dailyUsed"]),
    })
}

/// Submit a Turnstile task and wait for its token.
pub async fn solve_turnstile(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    api_key: &str,
    proxy_url: Option<&str>,
    url: &str,
    sitekey: &str,
    action: Option<&str>,
    cdata: Option<&str>,
    cancel: Option<CaptchaCancel>,
) -> Result<TurnstileSolution, CaptchaError> {
    let timing = CaptchaTiming::from_settings(settings);
    solve_turnstile_with_timing(
        client, settings, api_key, proxy_url, url, sitekey, action, cdata, cancel, timing,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn solve_turnstile_with_timing(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    api_key: &str,
    proxy_url: Option<&str>,
    url: &str,
    sitekey: &str,
    action: Option<&str>,
    cdata: Option<&str>,
    cancel: Option<CaptchaCancel>,
    timing: CaptchaTiming,
) -> Result<TurnstileSolution, CaptchaError> {
    let base = service_base_url(settings)?;
    let mut body = json!({
        "url": url,
        "sitekey": sitekey,
        "timeout": settings.timeout_secs,
    });
    if let Some(action) = action.map(str::trim).filter(|value| !value.is_empty()) {
        body["action"] = Value::String(action.to_string());
    }
    if let Some(cdata) = cdata.map(str::trim).filter(|value| !value.is_empty()) {
        body["cdata"] = Value::String(cdata.to_string());
    }
    if let Some(proxy_url) = proxy_url.map(str::trim).filter(|value| !value.is_empty()) {
        body["proxy"] = Value::String(proxy_url.to_string());
    }
    let payload = submit_and_poll(
        client,
        settings,
        timing,
        api_key,
        &base,
        "/turnstile",
        body,
        cancel.as_ref(),
    )
    .await?;
    parse_turnstile_payload(&payload)
}

/// Submit a full-page Cloudflare clearance task and wait for its cookie.
pub async fn solve_cf_clearance(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    api_key: &str,
    proxy_url: Option<&str>,
    url: &str,
    cancel: Option<CaptchaCancel>,
) -> Result<CfClearanceSolution, CaptchaError> {
    let timing = CaptchaTiming::from_settings(settings);
    solve_cf_clearance_with_timing(client, settings, api_key, proxy_url, url, cancel, timing).await
}

async fn solve_cf_clearance_with_timing(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    api_key: &str,
    proxy_url: Option<&str>,
    url: &str,
    cancel: Option<CaptchaCancel>,
    timing: CaptchaTiming,
) -> Result<CfClearanceSolution, CaptchaError> {
    let base = service_base_url(settings)?;
    let mut body = json!({
        "url": url,
        "timeout": settings.timeout_secs,
    });
    if let Some(proxy_url) = proxy_url.map(str::trim).filter(|value| !value.is_empty()) {
        body["proxy"] = Value::String(proxy_url.to_string());
    }
    let payload = submit_and_poll(
        client,
        settings,
        timing,
        api_key,
        &base,
        "/cf_clearance",
        body,
        cancel.as_ref(),
    )
    .await?;
    parse_cf_clearance_payload(&payload)
}

/// Resolve the CF auto-solve egress proxy.
///
/// `None` and `inherit` follow the global app proxy (custom URL only),
/// `direct` yields no proxy, and `profile` requires an existing enabled
/// HTTP(S) profile from the named proxy pool.
pub async fn resolve_captcha_proxy_url(
    db: &SqliteDbState,
    settings: &TaskCaptchaSettingsRecord,
) -> Result<Option<String>, String> {
    let mode = settings
        .proxy_selection
        .as_ref()
        .map(|selection| selection.mode.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match mode.as_str() {
        "" | "inherit" => {
            let (proxy_mode, proxy_url) = crate::http_client::get_proxy_from_settings(db).await?;
            if proxy_mode == ProxyMode::Custom {
                let proxy_url = proxy_url.trim();
                if !proxy_url.is_empty() {
                    return Ok(Some(proxy_url.to_string()));
                }
            }
            Ok(None)
        }
        "direct" => Ok(None),
        "profile" => {
            let proxy_id = settings
                .proxy_selection
                .as_ref()
                .and_then(|selection| selection.proxy_id.as_deref())
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    "CF auto-solve proxy mode 'profile' requires a proxyId".to_string()
                })?;
            let profile = find_proxy_profile_by_id(db, proxy_id)?.ok_or_else(|| {
                format!("Selected CF auto-solve proxy profile '{proxy_id}' was not found")
            })?;
            if !profile.enabled {
                return Err(format!(
                    "Selected CF auto-solve proxy profile '{proxy_id}' is disabled"
                ));
            }
            let protocol = profile.protocol.trim().to_ascii_lowercase();
            if !matches!(protocol.as_str(), "http" | "https") {
                return Err(format!(
                    "Selected CF auto-solve proxy profile '{proxy_id}' uses '{protocol}'; only HTTP and HTTPS proxies are supported (SOCKS5 cannot be used)"
                ));
            }
            Ok(Some(profile.to_url()))
        }
        "system" => Err(
            "CF auto-solve does not support the system proxy mode; choose inherit, direct or a proxy profile"
                .to_string(),
        ),
        other => Err(format!(
            "Invalid CF auto-solve proxy mode '{other}'; expected inherit, direct or profile"
        )),
    }
}

fn service_base_url(settings: &TaskCaptchaSettingsRecord) -> Result<String, CaptchaError> {
    let base = settings
        .base_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    if base.is_empty() {
        return Err(CaptchaError::plain(
            "CF auto-solve service URL is not configured",
        ));
    }
    Ok(base)
}

/// Submit a task and poll `/result` until it is ready or the deadline passes.
///
/// Returns the final result payload (or the submit payload when the service
/// already included a `solution`).
async fn submit_and_poll(
    client: &Client,
    settings: &TaskCaptchaSettingsRecord,
    timing: CaptchaTiming,
    api_key: &str,
    base: &str,
    endpoint: &str,
    body: Value,
    cancel: Option<&CaptchaCancel>,
) -> Result<Value, CaptchaError> {
    let deadline = Instant::now() + timing.timeout_duration(settings);
    let remaining = remaining_until(deadline)?;
    let submit_url = format!("{base}{endpoint}");
    let request = client.post(&submit_url).bearer_auth(api_key).json(&body);
    let (status, parsed) = run_request(request, cancel, remaining).await?;
    if let Some(error) = envelope_error(status, parsed.as_ref()) {
        return Err(error);
    }
    let value = parsed
        .ok_or_else(|| CaptchaError::plain("captcha service returned an invalid JSON response"))?;
    if value.get("solution").is_some_and(Value::is_object) {
        return Ok(value);
    }
    let task_id = task_id_of(&value)
        .ok_or_else(|| CaptchaError::plain("captcha service did not return a task ID"))?;
    poll_result(client, timing, api_key, base, &task_id, deadline, cancel).await
}

async fn poll_result(
    client: &Client,
    timing: CaptchaTiming,
    api_key: &str,
    base: &str,
    task_id: &str,
    deadline: Instant,
    cancel: Option<&CaptchaCancel>,
) -> Result<Value, CaptchaError> {
    let result_url = build_result_url(base, task_id)?;
    loop {
        let remaining = remaining_until(deadline)?;
        let sleep_for = timing.poll_interval.min(remaining);
        wait_cancel_or_sleep(cancel, sleep_for).await?;
        let remaining = remaining_until(deadline)?;
        let request = client
            .get(result_url.clone())
            .bearer_auth(api_key)
            .header(ACCEPT, "application/json");
        let (status, parsed) = run_request(request, cancel, remaining).await?;
        if let Some(error) = envelope_error(status, parsed.as_ref()) {
            return Err(error);
        }
        let value = parsed.ok_or_else(|| CaptchaError::plain("captcha service returned an invalid JSON response"))?;
        let state = value
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        match state.to_ascii_lowercase().as_str() {
            "ready" | "success" | "completed" => return Ok(value),
            "failed" | "error" => {
                return Err(CaptchaError::plain(match value.get("errorDescription").and_then(Value::as_str) {
                    Some(description) if !description.trim().is_empty() => {
                        sanitize_description(description)
                    }
                    _ => "captcha task failed".to_string(),
                }));
            }
            "" if value.get("solution").is_some_and(Value::is_object) => return Ok(value),
            _ => continue,
        }
    }
}

fn remaining_until(deadline: Instant) -> Result<Duration, CaptchaError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(CaptchaError::timeout())
    } else {
        Ok(remaining)
    }
}

fn build_result_url(base: &str, task_id: &str) -> Result<String, CaptchaError> {
    let mut url = url::Url::parse(&format!("{base}/result"))
        .map_err(|_| CaptchaError::plain("CF auto-solve service URL is not a valid URL"))?;
    url.query_pairs_mut().append_pair("id", task_id);
    Ok(url.to_string())
}

fn task_id_of(value: &Value) -> Option<String> {
    match value.get("taskId") {
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

async fn run_request(
    request: RequestBuilder,
    cancel: Option<&CaptchaCancel>,
    remaining: Duration,
) -> Result<(StatusCode, Option<Value>), CaptchaError> {
    let future = async {
        let response = request.send().await.map_err(|error| {
            CaptchaError::plain(format!(
                "captcha service request failed: {}",
                describe_reqwest_error(&error)
            ))
        })?;
        let status = response.status();
        let text = response.text().await.map_err(|error| {
            CaptchaError::plain(format!(
                "captcha service response could not be read: {}",
                describe_reqwest_error(&error)
            ))
        })?;
        Ok::<_, CaptchaError>((status, serde_json::from_str::<Value>(&text).ok()))
    };
    let outcome = tokio::time::timeout(remaining, wait_cancel_or(cancel, future)).await;
    match outcome {
        Ok(Ok(inner)) => inner,
        Ok(Err(cancel_error)) => Err(cancel_error),
        Err(_) => Err(CaptchaError::timeout()),
    }
}

/// Race one future against the task cancellation signal.
async fn wait_cancel_or<F: Future>(
    cancel: Option<&CaptchaCancel>,
    future: F,
) -> Result<F::Output, CaptchaError> {
    let Some(cancel) = cancel else {
        return Ok(future.await);
    };
    let notified = cancel.notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if cancel.flag.load(Ordering::SeqCst) {
        return Err(CaptchaError::cancelled());
    }
    tokio::select! {
        biased;
        _ = &mut notified => Err(CaptchaError::cancelled()),
        output = future => {
            if cancel.flag.load(Ordering::SeqCst) {
                Err(CaptchaError::cancelled())
            } else {
                Ok(output)
            }
        }
    }
}

async fn wait_cancel_or_sleep(
    cancel: Option<&CaptchaCancel>,
    duration: Duration,
) -> Result<(), CaptchaError> {
    if let Some(cancel) = cancel {
        if cancel.flag.load(Ordering::SeqCst) {
            return Err(CaptchaError::cancelled());
        }
    }
    let sleep = tokio::time::sleep(duration);
    match wait_cancel_or(cancel, sleep).await {
        Ok(()) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Never format a reqwest error directly: its `Display` includes the request
/// URL, which may carry a task id or query token.
fn describe_reqwest_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "request timed out"
    } else if error.is_connect() {
        "connection failed"
    } else if error.is_request() {
        "request could not be built or sent"
    } else if error.is_body() || error.is_decode() {
        "response body could not be read"
    } else {
        "network error"
    }
}

/// Removes `user:pass@` userinfo from every `scheme://...` occurrence in a
/// free-form description, leaving the rest of the text untouched.
fn redact_description_url_userinfo(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(relative) = text[cursor..].find("://") {
        let authority_start = cursor + relative + 3;
        output.push_str(&text[cursor..authority_start]);
        let rest = &text[authority_start..];
        let authority_len = rest
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '/' | '?' | '#')
            })
            .unwrap_or(rest.len());
        let authority = &rest[..authority_len];
        match authority.rfind('@') {
            Some(at) => output.push_str(&authority[at + 1..]),
            None => output.push_str(authority),
        }
        cursor = authority_start + authority_len;
    }
    output.push_str(&text[cursor..]);
    output
}

fn sanitize_description(description: &str) -> String {
    redact_description_url_userinfo(&redact_secrets(description))
        .trim()
        .chars()
        .take(MAX_ERROR_DESCRIPTION_CHARS)
        .collect()
}

fn error_id_nonzero(value: &Value) -> bool {
    match value.get("errorId") {
        Some(Value::Number(number)) => number
            .as_i64()
            .map(|id| id != 0)
            .or_else(|| number.as_f64().map(|id| id != 0.0))
            .unwrap_or(false),
        Some(Value::Bool(flag)) => *flag,
        _ => false,
    }
}

/// Map a non-success service payload to an error, or `None` when it succeeded.
fn error_from_payload(status: StatusCode, value: &Value) -> Option<CaptchaError> {
    let code = value
        .get("errorCode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|code| !code.is_empty());
    let description = value
        .get("errorDescription")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty());
    if let Some(code) = code {
        return Some(CaptchaError {
            code: Some(code.to_string()),
            message: describe_error_code(code, description),
        });
    }
    let failed = !status.is_success() || error_id_nonzero(value);
    if !failed {
        return None;
    }
    let message = match description {
        Some(description) if status.is_success() => sanitize_description(description),
        Some(description) => format!(
            "{} (HTTP {})",
            sanitize_description(description),
            status.as_u16()
        ),
        None => format!(
            "captcha service request failed with HTTP {}",
            status.as_u16()
        ),
    };
    Some(CaptchaError {
        code: None,
        message,
    })
}

fn envelope_error(status: StatusCode, parsed: Option<&Value>) -> Option<CaptchaError> {
    match parsed {
        Some(value) => error_from_payload(status, value),
        None if status.is_success() => Some(CaptchaError::plain(
            "captcha service returned an invalid JSON response",
        )),
        None => Some(CaptchaError::plain(format!(
            "captcha service request failed with HTTP {}",
            status.as_u16()
        ))),
    }
}

/// English description for a service error code, formatted as
/// `"<description> (<CODE>)"`. Unknown codes fall back to the server's
/// `errorDescription`, then to the raw code.
fn describe_error_code(code: &str, server_description: Option<&str>) -> String {
    let known = match code {
        "ERROR_KEY_DOES_NOT_EXIST" => Some("API key does not exist, is disabled or expired"),
        "ERROR_KEY_DENIED_ACCESS" => Some("API key's account is disabled"),
        "ERROR_ACCOUNT_EXPIRED" => Some("captcha account has expired"),
        "ERROR_ZERO_BALANCE" => Some("captcha account balance is insufficient"),
        "ERROR_DAILY_LIMIT" => Some("daily solving limit reached"),
        "ERROR_RATE_LIMIT" => Some("rate limit exceeded"),
        "ERROR_CONCURRENCY_LIMIT" => Some("concurrency limit exceeded"),
        "ERROR_NO_SLOT_AVAILABLE" => Some("no solving slot is available"),
        "ERROR_SERVICE_UNAVAILABLE" => Some("captcha service is temporarily unavailable"),
        "ERROR_WRONG_PAGEURL" => Some("invalid captcha page URL"),
        "ERROR_WRONG_CAPTCHA_ID" => {
            Some("captcha task ID does not exist or does not belong to this account")
        }
        "ERROR_PROXY_REQUIRED" => Some("a proxy is required for this captcha task"),
        "ERROR_CF_CLEARANCE_FAILED" => Some("Cloudflare clearance solving failed"),
        "ERROR_TIMEOUT" => Some("the captcha task timed out"),
        "ERROR_CAPTCHA_UNSOLVABLE" => Some("the captcha could not be solved"),
        _ => None,
    };
    if let Some(description) = known {
        return format!("{description} ({code})");
    }
    let fallback = server_description
        .map(sanitize_description)
        .filter(|description| !description.is_empty())
        .unwrap_or_else(|| code.to_string());
    if fallback == code {
        code.to_string()
    } else {
        format!("{fallback} ({code})")
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn bool_field(value: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|key| value.get(*key).and_then(Value::as_bool))
}

fn number_field(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| match value.get(*key) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
        _ => None,
    })
}

fn parse_cf_clearance_cookie(value: &Value) -> Option<CfClearanceCookie> {
    if !value.is_object() {
        return None;
    }
    let cookie_value = string_field(value, "value")?;
    let name = string_field(value, "name").unwrap_or_else(|| "cf_clearance".to_string());
    let domain = string_field(value, "domain").unwrap_or_default();
    let path = string_field(value, "path").unwrap_or_else(|| "/".to_string());
    let http_only = bool_field(value, &["httpOnly", "http_only"]).unwrap_or(false);
    let secure = bool_field(value, &["secure"]).unwrap_or(true);
    Some(CfClearanceCookie {
        name,
        value: cookie_value,
        domain,
        path,
        http_only,
        secure,
    })
}

fn user_agent_from(payload: &Value, solution: Option<&Value>) -> Option<String> {
    solution
        .and_then(|value| {
            string_field(value, "userAgent").or_else(|| string_field(value, "user_agent"))
        })
        .or_else(|| string_field(payload, "user_agent"))
        .or_else(|| string_field(payload, "userAgent"))
}

fn parse_turnstile_payload(payload: &Value) -> Result<TurnstileSolution, CaptchaError> {
    let solution = payload
        .get("solution")
        .filter(|value| value.is_object())
        .ok_or_else(|| CaptchaError::plain("captcha service returned no Turnstile solution"))?;
    let token = string_field(solution, "token")
        .or_else(|| string_field(solution, "value"))
        .ok_or_else(|| CaptchaError::plain("captcha service returned an empty Turnstile token"))?;
    let user_agent = user_agent_from(payload, Some(solution));
    let cf_clearance = solution
        .get("cf_clearance")
        .and_then(parse_cf_clearance_cookie);
    Ok(TurnstileSolution {
        token,
        user_agent,
        cf_clearance,
    })
}

fn parse_cf_clearance_payload(payload: &Value) -> Result<CfClearanceSolution, CaptchaError> {
    let solution = payload
        .get("solution")
        .filter(|value| value.is_object())
        .ok_or_else(|| CaptchaError::plain("captcha service returned no Cloudflare clearance solution"))?;
    let cookie_source = solution
        .get("cf_clearance")
        .filter(|value| value.is_object())
        .unwrap_or(solution);
    let cookie = parse_cf_clearance_cookie(cookie_source)
        .ok_or_else(|| CaptchaError::plain("captcha service returned an empty cf_clearance cookie"))?;
    let user_agent = string_field(payload, "user_agent")
        .or_else(|| string_field(payload, "userAgent"))
        .or_else(|| user_agent_from(payload, Some(solution)));
    let proxy = payload
        .get("proxy")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            solution
                .get("proxy")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        });
    Ok(CfClearanceSolution {
        name: cookie.name,
        value: cookie.value,
        domain: cookie.domain,
        path: cookie.path,
        http_only: cookie.http_only,
        secure: cookie.secure,
        user_agent,
        proxy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use tokio::sync::Notify;

    #[derive(Clone, Debug)]
    struct RecordedRequest {
        method: String,
        path: String,
        authorization: Option<String>,
        body: Option<Value>,
    }

    struct MockServer {
        base_url: String,
        requests: Arc<Mutex<Vec<RecordedRequest>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    /// Serve HTTP/1.1 requests on a loopback port, choosing each reply by the
    /// zero-based request index. Uses `std::net` so tests add no dependencies.
    fn spawn_mock_server<F>(handler: F) -> MockServer
    where
        F: Fn(usize, &RecordedRequest) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let address = listener.local_addr().expect("mock address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let requests_for_thread = requests.clone();
        let stop_for_thread = stop.clone();
        let handler = Arc::new(handler);
        let handle = std::thread::spawn(move || {
            let mut index = 0usize;
            while !stop_for_thread.load(Ordering::SeqCst) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => break,
                };
                // The nonblocking listener makes accepted sockets nonblocking
                // on Windows too; switch back so blocking reads wait for the
                // full request instead of failing with `WouldBlock`.
                if stream.set_nonblocking(false).is_err() {
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                while header_end.is_none() {
                    let read = match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => read,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    buffer.extend_from_slice(&chunk[..read]);
                    header_end = buffer
                        .windows(4)
                        .position(|window| window == b"\r\n\r\n")
                        .map(|position| position + 4);
                }
                let Some(header_end) = header_end else {
                    continue;
                };
                let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or("");
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let mut content_length = 0usize;
                let mut authorization = None;
                for line in lines {
                    if let Some((name, value)) = line.split_once(':') {
                        let name = name.trim().to_ascii_lowercase();
                        let value = value.trim();
                        if name == "content-length" {
                            content_length = value.parse().unwrap_or(0);
                        } else if name == "authorization" {
                            authorization = Some(value.to_string());
                        }
                    }
                }
                while buffer.len() < header_end + content_length {
                    let read = match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(read) => read,
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    buffer.extend_from_slice(&chunk[..read]);
                }
                let body_bytes = &buffer[header_end..buffer.len().min(header_end + content_length)];
                let body = serde_json::from_slice::<Value>(body_bytes).ok();
                let recorded = RecordedRequest {
                    method,
                    path,
                    authorization,
                    body,
                };
                requests_for_thread
                    .lock()
                    .expect("request log")
                    .push(recorded.clone());
                let (status, response_body) = handler(index, &recorded);
                index += 1;
                let reason = if status == 200 { "OK" } else { "Error" };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });
        MockServer {
            base_url: format!("http://{address}"),
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn settings_for(base_url: &str) -> TaskCaptchaSettingsRecord {
        TaskCaptchaSettingsRecord {
            enabled: true,
            base_url: base_url.to_string(),
            api_key_enc: String::new(),
            timeout_secs: 60,
            proxy_selection: None,
        }
    }

    fn fast_timing() -> CaptchaTiming {
        CaptchaTiming {
            poll_interval: Duration::from_millis(5),
            timeout: Some(Duration::from_secs(2)),
        }
    }

    #[test]
    fn error_codes_map_to_english_descriptions() {
        assert_eq!(
            describe_error_code("ERROR_KEY_DENIED_ACCESS", None),
            "API key's account is disabled (ERROR_KEY_DENIED_ACCESS)"
        );
        assert_eq!(
            describe_error_code("ERROR_ACCOUNT_EXPIRED", None),
            "captcha account has expired (ERROR_ACCOUNT_EXPIRED)"
        );
        assert_eq!(
            describe_error_code("ERROR_KEY_DOES_NOT_EXIST", None),
            "API key does not exist, is disabled or expired (ERROR_KEY_DOES_NOT_EXIST)"
        );
        assert_eq!(
            describe_error_code("ERROR_ZERO_BALANCE", None),
            "captcha account balance is insufficient (ERROR_ZERO_BALANCE)"
        );
        assert!(describe_error_code("ERROR_DAILY_LIMIT", None).contains("(ERROR_DAILY_LIMIT)"));
        assert!(
            describe_error_code("ERROR_WRONG_CAPTCHA_ID", None)
                .contains("does not exist or does not belong to this account")
        );
        assert!(describe_error_code("ERROR_TIMEOUT", None).contains("timed out"));

        // Unknown codes fall back to the server description, then the code.
        assert_eq!(
            describe_error_code("ERROR_CUSTOM", Some("upstream rejected the task")),
            "upstream rejected the task (ERROR_CUSTOM)"
        );
        assert_eq!(describe_error_code("ERROR_CUSTOM", None), "ERROR_CUSTOM");
        let long = "x".repeat(MAX_ERROR_DESCRIPTION_CHARS + 50);
        assert!(!describe_error_code("ERROR_CUSTOM", Some(&long)).contains(&long));
    }

    #[test]
    fn payload_errors_are_detected_for_http_and_business_failures() {
        let unauthorized = json!({
            "errorId": 1,
            "errorCode": "ERROR_KEY_DOES_NOT_EXIST",
            "errorDescription": "ignored for known codes"
        });
        let error = error_from_payload(StatusCode::UNAUTHORIZED, &unauthorized).unwrap();
        assert_eq!(error.code.as_deref(), Some("ERROR_KEY_DOES_NOT_EXIST"));
        assert_eq!(
            error.message,
            "API key does not exist, is disabled or expired (ERROR_KEY_DOES_NOT_EXIST)"
        );

        let business = json!({ "errorId": 1, "errorCode": "ERROR_RATE_LIMIT" });
        assert!(error_from_payload(StatusCode::OK, &business).is_some());

        let error = error_from_payload(StatusCode::OK, &json!({ "errorId": 1 })).unwrap();
        assert!(error.message.contains("HTTP 200"), "{}", error.message);

        let error = error_from_payload(
            StatusCode::BAD_GATEWAY,
            &json!({ "errorDescription": "bad gateway" }),
        )
        .unwrap();
        assert!(error.code.is_none());
        assert!(error.message.contains("bad gateway"), "{}", error.message);

        let error = error_from_payload(StatusCode::INTERNAL_SERVER_ERROR, &json!({})).unwrap();
        assert_eq!(
            error.message,
            "captcha service request failed with HTTP 500"
        );

        // Successful payloads yield no error.
        assert!(error_from_payload(
            StatusCode::OK,
            &json!({ "errorId": 0, "taskId": "abc" })
        )
        .is_none());
        assert!(error_from_payload(StatusCode::OK, &json!({ "status": "processing" })).is_none());

        // Non-JSON error bodies report the HTTP status.
        let error = envelope_error(StatusCode::NOT_FOUND, None).unwrap();
        assert_eq!(
            error.message,
            "captcha service request failed with HTTP 404"
        );
        let error = envelope_error(StatusCode::OK, None).unwrap();
        assert!(error.message.contains("invalid JSON"), "{}", error.message);
    }

    #[test]
    fn turnstile_and_cf_clearance_payloads_are_parsed_leniently() {
        let turnstile = parse_turnstile_payload(&json!({
            "errorId": 0,
            "status": "ready",
            "solution": { "token": "tok-1", "cf_clearance": {
                "value": "cookie-1",
                "domain": ".example.com",
                "httpOnly": true
            } },
            "user_agent": "Mozilla/5.0"
        }))
        .unwrap();
        assert_eq!(turnstile.token, "tok-1");
        assert_eq!(turnstile.user_agent.as_deref(), Some("Mozilla/5.0"));
        let cookie = turnstile.cf_clearance.expect("cf_clearance");
        assert_eq!(cookie.name, "cf_clearance");
        assert_eq!(cookie.value, "cookie-1");
        assert_eq!(cookie.domain, ".example.com");
        assert_eq!(cookie.path, "/");
        assert!(cookie.http_only);
        assert!(cookie.secure);

        // `solution.value` is accepted as a token fallback; no clearance stays None.
        let fallback = parse_turnstile_payload(&json!({
            "solution": { "value": "tok-2", "userAgent": "UA-2" }
        }))
        .unwrap();
        assert_eq!(fallback.token, "tok-2");
        assert_eq!(fallback.user_agent.as_deref(), Some("UA-2"));
        assert!(fallback.cf_clearance.is_none());

        assert!(parse_turnstile_payload(&json!({ "solution": {} })).is_err());
        assert!(parse_turnstile_payload(&json!({ "status": "ready" })).is_err());

        let clearance = parse_cf_clearance_payload(&json!({
            "errorId": 0,
            "status": "ready",
            "solution": {
                "cf_clearance": {
                    "name": "__cf_bm",
                    "value": "clear-val",
                    "domain": ".example.org",
                    "path": "/app",
                    "httpOnly": false,
                    "secure": false
                },
                "user_agent": "UA-3",
                "proxy": "http://proxy:8080"
            }
        }))
        .unwrap();
        assert_eq!(clearance.name, "__cf_bm");
        assert_eq!(clearance.value, "clear-val");
        assert_eq!(clearance.domain, ".example.org");
        assert_eq!(clearance.path, "/app");
        assert!(!clearance.http_only);
        assert!(!clearance.secure);
        assert_eq!(clearance.user_agent.as_deref(), Some("UA-3"));
        assert_eq!(clearance.proxy.as_deref(), Some("http://proxy:8080"));

        assert!(parse_cf_clearance_payload(&json!({ "solution": {} })).is_err());
    }

    #[tokio::test]
    async fn turnstile_submit_polls_until_ready_and_sends_auth_and_body() {
        let server = spawn_mock_server(|index, _| match index {
            0 => (200, json!({ "errorId": 0, "taskId": "task-1" }).to_string()),
            1 => (200, json!({ "status": "processing" }).to_string()),
            _ => (
                200,
                json!({
                    "errorId": 0,
                    "status": "ready",
                    "solution": { "token": "solved-token" },
                    "user_agent": "Mozilla/5.0"
                })
                .to_string(),
            ),
        });
        let settings = settings_for(&server.base_url);
        let client = Client::new();

        let solution = solve_turnstile_with_timing(
            &client,
            &settings,
            "secret-key",
            Some("http://proxy.example.com:8080"),
            "https://target.example.com/checkin",
            "site-key",
            Some("checkin"),
            Some("cdata-value"),
            None,
            fast_timing(),
        )
        .await
        .expect("solve turnstile");

        assert_eq!(solution.token, "solved-token");
        assert_eq!(solution.user_agent.as_deref(), Some("Mozilla/5.0"));
        assert!(solution.cf_clearance.is_none());

        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/turnstile");
        assert_eq!(
            requests[0].authorization.as_deref(),
            Some("Bearer secret-key")
        );
        let body = requests[0].body.as_ref().expect("submit body");
        assert_eq!(body["url"], "https://target.example.com/checkin");
        assert_eq!(body["sitekey"], "site-key");
        assert_eq!(body["timeout"], 60);
        assert_eq!(body["action"], "checkin");
        assert_eq!(body["cdata"], "cdata-value");
        assert_eq!(body["proxy"], "http://proxy.example.com:8080");

        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].path, "/result?id=task-1");
        assert_eq!(
            requests[1].authorization.as_deref(),
            Some("Bearer secret-key")
        );
    }

    #[tokio::test]
    async fn turnstile_accepts_an_immediate_solution_and_omits_empty_options() {
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 0,
                    "solution": { "token": "direct-token" }
                })
                .to_string(),
            )
        });
        let settings = settings_for(&server.base_url);
        let solution = solve_turnstile_with_timing(
            &Client::new(),
            &settings,
            "secret-key",
            None,
            "https://example.com",
            "site-key",
            None,
            Some("   "),
            None,
            fast_timing(),
        )
        .await
        .expect("direct solution");
        assert_eq!(solution.token, "direct-token");

        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        let body = requests[0].body.as_ref().unwrap();
        assert!(body.get("action").is_none());
        assert!(body.get("cdata").is_none());
        assert!(body.get("proxy").is_none());
    }

    #[tokio::test]
    async fn cf_clearance_submit_polls_and_returns_cookie_and_metadata() {
        let server = spawn_mock_server(|index, _| match index {
            0 => (200, json!({ "errorId": 0, "taskId": "task-2" }).to_string()),
            _ => (
                200,
                json!({
                    "errorId": 0,
                    "status": "ready",
                    "solution": {
                        "cf_clearance": {
                            "value": "clearance-value",
                            "domain": ".example.com",
                            "path": "/",
                            "httpOnly": true,
                            "secure": true
                        }
                    },
                    "user_agent": "UA-cf",
                    "proxy": "http://proxy.example.com:8080"
                })
                .to_string(),
            ),
        });
        let settings = settings_for(&server.base_url);
        let solution = solve_cf_clearance_with_timing(
            &Client::new(),
            &settings,
            "secret-key",
            None,
            "https://example.com/page",
            None,
            fast_timing(),
        )
        .await
        .expect("solve cf_clearance");

        assert_eq!(solution.name, "cf_clearance");
        assert_eq!(solution.value, "clearance-value");
        assert_eq!(solution.domain, ".example.com");
        assert_eq!(solution.path, "/");
        assert!(solution.http_only);
        assert!(solution.secure);
        assert_eq!(solution.user_agent.as_deref(), Some("UA-cf"));
        assert_eq!(
            solution.proxy.as_deref(),
            Some("http://proxy.example.com:8080")
        );

        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].path, "/cf_clearance");
        let body = requests[0].body.as_ref().unwrap();
        assert_eq!(body["url"], "https://example.com/page");
        assert_eq!(body["timeout"], 60);
        assert!(body.get("proxy").is_none());
        assert_eq!(requests[1].path, "/result?id=task-2");
    }

    #[tokio::test]
    async fn balance_returns_quota_fields_and_surfaces_business_errors() {
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 0,
                    "balance": 12.5,
                    "quota_total": 100,
                    "quota_used": 87.5,
                    "daily_limit": 50,
                    "daily_used": 3
                })
                .to_string(),
            )
        });
        let settings = settings_for(&server.base_url);
        let balance = fetch_balance_with_timing(
            &Client::new(),
            &settings,
            "secret-key",
            fast_timing(),
        )
        .await
        .expect("balance");
        assert_eq!(
            balance,
            TaskCaptchaBalance {
                balance: Some(12.5),
                quota_total: Some(100.0),
                quota_used: Some(87.5),
                daily_limit: Some(50.0),
                daily_used: Some(3.0),
            }
        );
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests[0].path, "/balance");
        assert_eq!(requests[0].method, "GET");
        assert_eq!(
            requests[0].authorization.as_deref(),
            Some("Bearer secret-key")
        );

        let failing = spawn_mock_server(|_, _| {
            (
                401,
                json!({
                    "errorId": 1,
                    "errorCode": "ERROR_KEY_DENIED_ACCESS",
                    "errorDescription": "disabled"
                })
                .to_string(),
            )
        });
        let error = fetch_balance_with_timing(
            &Client::new(),
            &settings_for(&failing.base_url),
            "secret-key",
            fast_timing(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code.as_deref(), Some("ERROR_KEY_DENIED_ACCESS"));
        assert_eq!(
            error.message,
            "API key's account is disabled (ERROR_KEY_DENIED_ACCESS)"
        );
    }

    #[tokio::test]
    async fn submit_failures_surface_the_service_error_code() {
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 1,
                    "errorCode": "ERROR_ZERO_BALANCE",
                    "errorDescription": "no credit"
                })
                .to_string(),
            )
        });
        let error = solve_turnstile_with_timing(
            &Client::new(),
            &settings_for(&server.base_url),
            "secret-key",
            None,
            "https://example.com",
            "site-key",
            None,
            None,
            None,
            fast_timing(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code.as_deref(), Some("ERROR_ZERO_BALANCE"));
        assert!(error.message.contains("ERROR_ZERO_BALANCE"));
        assert!(!error.message.contains("secret-key"));
    }

    #[tokio::test]
    async fn non_json_http_failures_report_the_status_only() {
        let server = spawn_mock_server(|_, _| (503, "service unavailable".to_string()));
        let error = fetch_balance_with_timing(
            &Client::new(),
            &settings_for(&server.base_url),
            "secret-key",
            fast_timing(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, None);
        assert_eq!(
            error.message,
            "captcha service request failed with HTTP 503"
        );
    }

    #[tokio::test]
    async fn polling_times_out_at_the_deadline() {
        let server = spawn_mock_server(|index, _| {
            if index == 0 {
                (200, json!({ "errorId": 0, "taskId": "task-slow" }).to_string())
            } else {
                (200, json!({ "status": "processing" }).to_string())
            }
        });
        let settings = settings_for(&server.base_url);
        let started = Instant::now();
        let error = solve_turnstile_with_timing(
            &Client::new(),
            &settings,
            "secret-key",
            None,
            "https://example.com",
            "site-key",
            None,
            None,
            None,
            CaptchaTiming {
                poll_interval: Duration::from_millis(10),
                timeout: Some(Duration::from_millis(120)),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code.as_deref(), Some("ERROR_TIMEOUT"));
        assert!(error.message.contains("timed out"), "{}", error.message);
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn polling_stops_when_the_task_is_cancelled() {
        let server = spawn_mock_server(|index, _| {
            if index == 0 {
                (200, json!({ "errorId": 0, "taskId": "task-cancel" }).to_string())
            } else {
                (200, json!({ "status": "processing" }).to_string())
            }
        });
        let settings = settings_for(&server.base_url);
        let flag = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        let cancel = CaptchaCancel {
            flag: flag.clone(),
            notify: notify.clone(),
        };
        let stopper_flag = flag.clone();
        let stopper_notify = notify.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            stopper_flag.store(true, Ordering::SeqCst);
            stopper_notify.notify_waiters();
        });
        let error = solve_turnstile_with_timing(
            &Client::new(),
            &settings,
            "secret-key",
            None,
            "https://example.com",
            "site-key",
            None,
            None,
            Some(cancel),
            CaptchaTiming {
                poll_interval: Duration::from_millis(10),
                timeout: Some(Duration::from_secs(5)),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, None);
        assert_eq!(error.message, "The task was stopped");
    }

    #[tokio::test]
    async fn balance_stays_plain_without_undocumented_query_parameters() {
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({ "errorId": 0, "balance": 1.0 }).to_string(),
            )
        });
        let settings = settings_for(&server.base_url);
        fetch_balance(&Client::new(), &settings, "secret-key")
            .await
            .expect("balance");

        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/balance");
        assert_eq!(
            requests[0].authorization.as_deref(),
            Some("Bearer secret-key")
        );
    }

    fn profile_input(name: &str, protocol: &str, enabled: bool) -> crate::settings::proxy_pool::SaveProxyProfileInput {
        crate::settings::proxy_pool::SaveProxyProfileInput {
            id: None,
            name: name.to_string(),
            protocol: protocol.to_string(),
            host: "127.0.0.1".to_string(),
            port: 8080,
            username: Some("user".to_string()),
            password: Some("pass word".to_string()),
            enabled: Some(enabled),
        }
    }

    #[tokio::test]
    async fn resolve_captcha_proxy_url_follows_inherit_direct_and_profiles() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let http_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            profile_input("HTTP", "http", true),
        )
        .unwrap();
        let https_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            profile_input("HTTPS", "https", true),
        )
        .unwrap();
        let disabled_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            profile_input("Disabled", "http", false),
        )
        .unwrap();
        let socks_profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            profile_input("SOCKS", "socks5", true),
        )
        .unwrap();

        // Default global app proxy mode is `system`: inherit resolves to None.
        let inherit = TaskCaptchaSettingsRecord::default();
        assert_eq!(resolve_captcha_proxy_url(&db, &inherit).await.unwrap(), None);

        // Point the global app proxy at the HTTP profile.
        let mut app_settings =
            crate::settings::store::load_settings_from_sqlite_state(&db).unwrap();
        app_settings.proxy_mode = "custom".to_string();
        app_settings.active_proxy_id = Some(http_profile.id.clone());
        crate::settings::store::save_settings_to_sqlite_state(&db, &app_settings).unwrap();
        assert_eq!(
            resolve_captcha_proxy_url(&db, &inherit).await.unwrap(),
            Some(http_profile.to_url())
        );
        assert_eq!(http_profile.to_url(), "http://user:pass%20word@127.0.0.1:8080");

        // direct ignores the global proxy and any selection.
        let direct = TaskCaptchaSettingsRecord {
            proxy_selection: Some(crate::settings::proxy_pool::ProxySelection::direct()),
            ..TaskCaptchaSettingsRecord::default()
        };
        assert_eq!(resolve_captcha_proxy_url(&db, &direct).await.unwrap(), None);

        // profile resolves an enabled HTTP(S) profile.
        let by_profile = |profile_id: &str| TaskCaptchaSettingsRecord {
            proxy_selection: Some(crate::settings::proxy_pool::ProxySelection::profile(
                profile_id,
            )),
            ..TaskCaptchaSettingsRecord::default()
        };
        assert_eq!(
            resolve_captcha_proxy_url(&db, &by_profile(&https_profile.id))
                .await
                .unwrap(),
            Some(https_profile.to_url())
        );

        let error = resolve_captcha_proxy_url(&db, &by_profile(&disabled_profile.id))
            .await
            .unwrap_err();
        assert!(error.contains("is disabled"), "{error}");
        let error = resolve_captcha_proxy_url(&db, &by_profile(&socks_profile.id))
            .await
            .unwrap_err();
        assert!(error.contains("SOCKS5"), "{error}");
        let error = resolve_captcha_proxy_url(&db, &by_profile("missing"))
            .await
            .unwrap_err();
        assert!(error.contains("was not found"), "{error}");

        let system = TaskCaptchaSettingsRecord {
            proxy_selection: Some(crate::settings::proxy_pool::ProxySelection::system()),
            ..TaskCaptchaSettingsRecord::default()
        };
        let error = resolve_captcha_proxy_url(&db, &system).await.unwrap_err();
        assert!(error.contains("system proxy mode"), "{error}");

        // Global mode `direct` yields no inherited proxy either.
        app_settings.proxy_mode = "direct".to_string();
        app_settings.active_proxy_id = None;
        crate::settings::store::save_settings_to_sqlite_state(&db, &app_settings).unwrap();
        assert_eq!(resolve_captcha_proxy_url(&db, &inherit).await.unwrap(), None);
    }

    #[test]
    fn sanitize_description_removes_embedded_url_userinfo() {
        let sanitized = sanitize_description(
            "  upstream https://user:test-pass@captcha.example.com:8443/api?token=test-key failed; https://other:test-pass2@second.example/path  ",
        );
        assert_eq!(
            sanitized,
            "upstream https://captcha.example.com:8443/api?token=test-key failed; https://second.example/path"
        );
        assert!(!sanitized.contains("test-pass"));
        assert!(!sanitized.contains("test-pass2"));
    }
}
