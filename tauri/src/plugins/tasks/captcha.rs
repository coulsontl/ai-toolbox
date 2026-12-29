//! Generic CF auto-solve (captcha) service client.
//!
//! Each configured service describes Turnstile token solving, full-page
//! Cloudflare `cf_clearance` solving and a connection probe as declarative
//! HTTP request templates plus JSONPath result extraction rules. Services are
//! tried in the user-configured order: the first success wins and later
//! services act as fallbacks.
//!
//! The caller supplies the HTTP client and the local proxy-gateway listener
//! addresses. Redirects are never followed, responses are capped at 2 MiB and
//! every error message is scrubbed of known credentials before leaving this
//! module.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, StatusCode};
use serde_json::Value;
use tokio::sync::Notify;
use url::Url;

use crate::db::SqliteDbState;
use crate::http_client::ProxyMode;
use crate::plugins::bun_host::redact_secrets;
use crate::plugins::channel_usage::http::KnownSecrets;
use crate::plugins::paths::PluginPaths;
use crate::settings::proxy_pool::ProxySelection;

use super::types::{
    TaskCaptchaActionConfig, TaskCaptchaBalance, TaskCaptchaBodyType, TaskCaptchaKeyValue,
    TaskCaptchaPollConfig, TaskCaptchaProbeConfig, TaskCaptchaProbeParseConfig,
    TaskCaptchaRequestTemplate, TaskCaptchaResultParseConfig, TaskCaptchaServicePreset,
    TaskCaptchaServiceRecord, TaskCaptchaSettingsRecord, TaskCaptchaTestResponse,
    DEFAULT_CAPTCHA_POLL_INTERVAL_MS, DEFAULT_CAPTCHA_TIMEOUT_SECS,
};

pub const MAX_CAPTCHA_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ERROR_DESCRIPTION_CHARS: usize = 300;
const CANCELLED_MESSAGE: &str = "The task was stopped";

const ALLOWED_CAPTCHA_VARIABLES: &[&str] = &[
    "baseUrl",
    "apiKey",
    "timeout",
    "timeoutMs",
    "proxy",
    "proxyOrigin",
    "proxyProtocol",
    "proxyHost",
    "proxyPort",
    "proxyUsername",
    "proxyPassword",
    "url",
    "sitekey",
    "action",
    "cdata",
    "taskId",
];

/// Headers the HTTP stack owns; a template may never set them.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "connection",
    "content-length",
    "transfer-encoding",
    "proxy-authorization",
    "te",
    "trailer",
    "upgrade",
];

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
        Self::plain(CANCELLED_MESSAGE)
    }

    fn is_cancelled(&self) -> bool {
        self.message == CANCELLED_MESSAGE
    }
}

#[derive(Clone)]
pub struct CaptchaCancel {
    pub flag: Arc<AtomicBool>,
    pub notify: Arc<Notify>,
}

// ---- Built-in service presets ----------------------------------------------

const TURNSTILE_SUBMIT_BODY: &str = r#"{
  "url": "{{url}}",
  "sitekey": "{{sitekey}}",
  "timeout": "{{timeout}}",
  "action": "{{action}}",
  "cdata": "{{cdata}}",
  "proxy": "{{proxy}}"
}"#;

const CF_CLEARANCE_SUBMIT_BODY: &str = r#"{
  "url": "{{url}}",
  "timeout": "{{timeout}}",
  "proxy": "{{proxy}}"
}"#;

fn key_value(name: &str, value: &str) -> TaskCaptchaKeyValue {
    TaskCaptchaKeyValue {
        name: name.to_string(),
        value: value.to_string(),
    }
}

fn accept_json_header() -> TaskCaptchaKeyValue {
    key_value("Accept", "application/json")
}

fn build_turnstile_submit() -> TaskCaptchaRequestTemplate {
    TaskCaptchaRequestTemplate {
        method: "POST".to_string(),
        url: "{{baseUrl}}/turnstile".to_string(),
        headers: Vec::new(),
        query: Vec::new(),
        body_type: TaskCaptchaBodyType::Json,
        body: TURNSTILE_SUBMIT_BODY.to_string(),
    }
}

fn build_cf_clearance_submit() -> TaskCaptchaRequestTemplate {
    TaskCaptchaRequestTemplate {
        method: "POST".to_string(),
        url: "{{baseUrl}}/cf_clearance".to_string(),
        headers: Vec::new(),
        query: Vec::new(),
        body_type: TaskCaptchaBodyType::Json,
        body: CF_CLEARANCE_SUBMIT_BODY.to_string(),
    }
}

fn build_result_poll_request() -> TaskCaptchaRequestTemplate {
    TaskCaptchaRequestTemplate {
        method: "GET".to_string(),
        url: "{{baseUrl}}/result".to_string(),
        headers: vec![accept_json_header()],
        query: vec![key_value("id", "{{taskId}}")],
        body_type: TaskCaptchaBodyType::None,
        body: String::new(),
    }
}

fn build_probe_request() -> TaskCaptchaRequestTemplate {
    TaskCaptchaRequestTemplate {
        method: "GET".to_string(),
        url: "{{baseUrl}}/balance".to_string(),
        headers: vec![accept_json_header()],
        query: Vec::new(),
        body_type: TaskCaptchaBodyType::None,
        body: String::new(),
    }
}

fn build_poll_config(request: TaskCaptchaRequestTemplate) -> TaskCaptchaPollConfig {
    TaskCaptchaPollConfig {
        enabled: true,
        interval_ms: DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
        request,
    }
}

fn build_turnstile_parse() -> TaskCaptchaResultParseConfig {
    TaskCaptchaResultParseConfig {
        task_id_paths: vec!["$.taskId".to_string()],
        status_paths: vec!["$.status".to_string()],
        success_status_values: vec![
            "ready".to_string(),
            "success".to_string(),
            "completed".to_string(),
        ],
        failure_status_values: vec!["failed".to_string(), "error".to_string()],
        error_flag_paths: vec!["$.errorId".to_string()],
        success_flag_paths: Vec::new(),
        success_flag_values: Vec::new(),
        error_code_paths: vec!["$.errorCode".to_string()],
        error_message_paths: vec!["$.errorDescription".to_string()],
        token_paths: vec!["$.solution.token".to_string(), "$.solution.value".to_string()],
        user_agent_paths: vec![
            "$.solution.userAgent".to_string(),
            "$.solution.user_agent".to_string(),
            "$.user_agent".to_string(),
            "$.userAgent".to_string(),
        ],
        cookie_value_paths: vec!["$.solution.cf_clearance.value".to_string()],
        cookie_name_paths: vec!["$.solution.cf_clearance.name".to_string()],
        cookie_domain_paths: vec!["$.solution.cf_clearance.domain".to_string()],
        cookie_path_paths: vec!["$.solution.cf_clearance.path".to_string()],
        cookie_http_only_paths: vec![
            "$.solution.cf_clearance.httpOnly".to_string(),
            "$.solution.cf_clearance.http_only".to_string(),
        ],
        cookie_secure_paths: vec!["$.solution.cf_clearance.secure".to_string()],
        proxy_paths: Vec::new(),
    }
}

fn build_cf_clearance_parse() -> TaskCaptchaResultParseConfig {
    TaskCaptchaResultParseConfig {
        task_id_paths: vec!["$.taskId".to_string()],
        status_paths: vec!["$.status".to_string()],
        success_status_values: vec![
            "ready".to_string(),
            "success".to_string(),
            "completed".to_string(),
        ],
        failure_status_values: vec!["failed".to_string(), "error".to_string()],
        error_flag_paths: vec!["$.errorId".to_string()],
        success_flag_paths: Vec::new(),
        success_flag_values: Vec::new(),
        error_code_paths: vec!["$.errorCode".to_string()],
        error_message_paths: vec!["$.errorDescription".to_string()],
        token_paths: Vec::new(),
        user_agent_paths: vec![
            "$.user_agent".to_string(),
            "$.userAgent".to_string(),
            "$.solution.userAgent".to_string(),
            "$.solution.user_agent".to_string(),
        ],
        cookie_value_paths: vec![
            "$.solution.cf_clearance.value".to_string(),
            "$.solution.value".to_string(),
        ],
        cookie_name_paths: vec![
            "$.solution.cf_clearance.name".to_string(),
            "$.solution.name".to_string(),
        ],
        cookie_domain_paths: vec![
            "$.solution.cf_clearance.domain".to_string(),
            "$.solution.domain".to_string(),
        ],
        cookie_path_paths: vec![
            "$.solution.cf_clearance.path".to_string(),
            "$.solution.path".to_string(),
        ],
        cookie_http_only_paths: vec![
            "$.solution.cf_clearance.httpOnly".to_string(),
            "$.solution.cf_clearance.http_only".to_string(),
            "$.solution.httpOnly".to_string(),
            "$.solution.http_only".to_string(),
        ],
        cookie_secure_paths: vec![
            "$.solution.cf_clearance.secure".to_string(),
            "$.solution.secure".to_string(),
        ],
        proxy_paths: vec!["$.proxy".to_string(), "$.solution.proxy".to_string()],
    }
}

fn build_probe_parse() -> TaskCaptchaProbeParseConfig {
    TaskCaptchaProbeParseConfig {
        error_flag_paths: vec!["$.errorId".to_string()],
        success_flag_paths: Vec::new(),
        success_flag_values: Vec::new(),
        error_code_paths: vec!["$.errorCode".to_string()],
        error_message_paths: vec!["$.errorDescription".to_string()],
        balance_paths: vec!["$.balance".to_string()],
        quota_total_paths: vec!["$.quota_total".to_string(), "$.quotaTotal".to_string()],
        quota_used_paths: vec!["$.quota_used".to_string(), "$.quotaUsed".to_string()],
        daily_limit_paths: vec!["$.daily_limit".to_string(), "$.dailyLimit".to_string()],
        daily_used_paths: vec!["$.daily_used".to_string(), "$.dailyUsed".to_string()],
    }
}

/// Clean custom-service skeleton (Turnstile enabled, CF clearance and probe off).
pub fn custom_service_template() -> TaskCaptchaServiceRecord {
    TaskCaptchaServiceRecord {
        id: String::new(),
        name: "自定义求解服务".to_string(),
        preset: TaskCaptchaServicePreset::Custom,
        enabled: true,
        base_url: String::new(),
        api_key_enc: String::new(),
        timeout_secs: DEFAULT_CAPTCHA_TIMEOUT_SECS,
        turnstile: TaskCaptchaActionConfig {
            enabled: true,
            submit: build_turnstile_submit(),
            poll: build_poll_config(build_result_poll_request()),
            parse: build_turnstile_parse(),
        },
        cf_clearance: TaskCaptchaActionConfig {
            enabled: false,
            submit: build_cf_clearance_submit(),
            poll: build_poll_config(build_result_poll_request()),
            parse: build_cf_clearance_parse(),
        },
        probe: TaskCaptchaProbeConfig {
            enabled: false,
            request: build_probe_request(),
            parse: build_probe_parse(),
        },
    }
}

const FLARESOLVERR_SUBMIT_BODY: &str = r#"{
  "cmd": "request.get",
  "url": "{{url}}",
  "maxTimeout": "{{timeoutMs}}",
  "returnOnlyCookies": true,
  "proxy": {
    "url": "{{proxyOrigin}}",
    "username": "{{proxyUsername}}",
    "password": "{{proxyPassword}}"
  }
}"#;

fn build_flaresolverr_submit() -> TaskCaptchaRequestTemplate {
    TaskCaptchaRequestTemplate {
        method: "POST".to_string(),
        url: "{{baseUrl}}/v1".to_string(),
        headers: Vec::new(),
        query: Vec::new(),
        body_type: TaskCaptchaBodyType::Json,
        body: FLARESOLVERR_SUBMIT_BODY.to_string(),
    }
}

fn build_disabled_poll() -> TaskCaptchaPollConfig {
    TaskCaptchaPollConfig {
        enabled: false,
        interval_ms: DEFAULT_CAPTCHA_POLL_INTERVAL_MS,
        request: TaskCaptchaRequestTemplate::default(),
    }
}

fn build_flaresolverr_parse(token_paths: Vec<String>) -> TaskCaptchaResultParseConfig {
    let cookie_value_paths =
        vec!["$.solution.cookies[?@.name=='cf_clearance'].value".to_string()];
    let cookie_name_paths =
        vec!["$.solution.cookies[?@.name=='cf_clearance'].name".to_string()];
    let cookie_domain_paths =
        vec!["$.solution.cookies[?@.name=='cf_clearance'].domain".to_string()];
    let cookie_path_paths =
        vec!["$.solution.cookies[?@.name=='cf_clearance'].path".to_string()];
    let cookie_http_only_paths =
        vec!["$.solution.cookies[?@.name=='cf_clearance'].httpOnly".to_string()];
    let cookie_secure_paths =
        vec!["$.solution.cookies[?@.name=='cf_clearance'].secure".to_string()];
    TaskCaptchaResultParseConfig {
        success_flag_paths: vec!["$.status".to_string()],
        success_flag_values: vec!["ok".to_string()],
        error_message_paths: vec!["$.message".to_string(), "$.error".to_string()],
        token_paths,
        user_agent_paths: vec!["$.solution.userAgent".to_string()],
        cookie_value_paths,
        cookie_name_paths,
        cookie_domain_paths,
        cookie_path_paths,
        cookie_http_only_paths,
        cookie_secure_paths,
        ..TaskCaptchaResultParseConfig::default()
    }
}

/// Built-in self-hosted FlareSolverr preset matching the plugin frontend.
pub fn flaresolverr_service_preset() -> TaskCaptchaServiceRecord {
    TaskCaptchaServiceRecord {
        id: String::new(),
        name: "FlareSolverr（自部署）".to_string(),
        preset: TaskCaptchaServicePreset::FlareSolverr,
        enabled: true,
        base_url: "http://127.0.0.1:8191".to_string(),
        api_key_enc: String::new(),
        timeout_secs: DEFAULT_CAPTCHA_TIMEOUT_SECS,
        turnstile: TaskCaptchaActionConfig {
            enabled: false,
            submit: build_flaresolverr_submit(),
            poll: build_disabled_poll(),
            parse: build_flaresolverr_parse(vec!["$.solution.turnstile_token".to_string()]),
        },
        cf_clearance: TaskCaptchaActionConfig {
            enabled: true,
            submit: build_flaresolverr_submit(),
            poll: build_disabled_poll(),
            parse: build_flaresolverr_parse(Vec::new()),
        },
        probe: TaskCaptchaProbeConfig {
            enabled: true,
            request: TaskCaptchaRequestTemplate {
                method: "GET".to_string(),
                url: "{{baseUrl}}/health".to_string(),
                headers: vec![accept_json_header()],
                query: Vec::new(),
                body_type: TaskCaptchaBodyType::None,
                body: String::new(),
            },
            parse: TaskCaptchaProbeParseConfig {
                success_flag_paths: vec!["$.status".to_string()],
                success_flag_values: vec!["ok".to_string()],
                error_message_paths: vec!["$.message".to_string(), "$.error".to_string()],
                ..TaskCaptchaProbeParseConfig::default()
            },
        },
    }
}

// ---- Connection proxy resolution --------------------------------------------

/// Resolve the local connection proxy used to reach the solver service URL.
///
/// The selection uses the same semantics as a task proxy: `None` / `inherit`
/// follows the plugin `followAppProxy` switch and then the global app proxy
/// (only `Custom` keeps its URL), `direct` connects directly, `system` uses
/// the OS/env system proxy, and `profile` resolves an existing enabled proxy
/// profile (HTTP, HTTPS or SOCKS5). This proxy only carries requests from the
/// local client to the solver service URL; it is unrelated to the `{{proxy}}`
/// template variable (the task's own egress proxy) and never overrides a task
/// proxy.
async fn resolve_captcha_connection_proxy(
    db: &SqliteDbState,
    selection: Option<&ProxySelection>,
) -> Result<(ProxyMode, String), String> {
    let follow_app_proxy = crate::plugins::store::get_plugin_settings(db)?.follow_app_proxy;
    super::scheduler::resolve_task_proxy(db, follow_app_proxy, selection).await
}

/// Hard upper bound (seconds) for one CF auto-solve HTTP call across every
/// enabled service.
pub fn max_captcha_timeout_secs(settings: &TaskCaptchaSettingsRecord) -> u32 {
    settings
        .services
        .iter()
        .filter(|service| service.enabled)
        .map(|service| service.timeout_secs.clamp(10, 180))
        .max()
        .unwrap_or(60)
}

// ---- JSONPath helpers -------------------------------------------------------

/// Normalize a user-entered JSONPath expression.
pub fn normalize_json_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('$') {
        trimmed.to_string()
    } else if trimmed.starts_with('[') {
        format!("${trimmed}")
    } else {
        format!("$.{trimmed}")
    }
}

/// Validate one JSONPath expression with `serde_json_path`.
pub fn validate_json_path(raw: &str) -> Result<(), String> {
    let normalized = normalize_json_path(raw);
    if normalized.is_empty() {
        return Err("JSONPath expressions cannot be empty".to_string());
    }
    serde_json_path::JsonPath::parse(&normalized)
        .map(|_| ())
        .map_err(|error| format!("Invalid JSONPath expression '{raw}': {error}"))
}

fn query_json_path<'a>(value: &'a Value, raw_path: &str) -> Vec<&'a Value> {
    let normalized = normalize_json_path(raw_path);
    if normalized.is_empty() {
        return Vec::new();
    }
    match serde_json_path::JsonPath::parse(&normalized) {
        Ok(path) => path.query(value).all(),
        Err(_) => Vec::new(),
    }
}

fn scalar_string_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// First non-empty scalar (string, number or bool) across the paths.
fn extract_scalar_string(value: &Value, paths: &[String]) -> Option<String> {
    for path in paths {
        for node in query_json_path(value, path) {
            if let Some(text) = scalar_string_of(node) {
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        }
    }
    None
}

/// First meaningful error code across the paths: a non-empty string or a
/// non-zero number. Numeric `0` / `0.0`, booleans and `null` are ignored so
/// services that always include `errorCode: 0` on success are not misread as
/// failures.
fn extract_error_code(value: &Value, paths: &[String]) -> Option<String> {
    for path in paths {
        for node in query_json_path(value, path) {
            match node {
                Value::String(text) => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
                Value::Number(number) => {
                    if number.as_f64().is_some_and(|number| number != 0.0) {
                        return Some(number.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// First non-empty string across the paths.
fn extract_string(value: &Value, paths: &[String]) -> Option<String> {
    for path in paths {
        for node in query_json_path(value, path) {
            if let Value::String(text) = node {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

fn extract_bool(value: &Value, paths: &[String]) -> Option<bool> {
    for path in paths {
        for node in query_json_path(value, path) {
            match node {
                Value::Bool(flag) => return Some(*flag),
                Value::Number(number) => {
                    if let Some(number) = number.as_f64() {
                        return Some(number != 0.0);
                    }
                }
                Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.eq_ignore_ascii_case("true") {
                        return Some(true);
                    }
                    if trimmed.eq_ignore_ascii_case("false") {
                        return Some(false);
                    }
                    if let Ok(number) = trimmed.parse::<f64>() {
                        return Some(number != 0.0);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn extract_f64(value: &Value, paths: &[String]) -> Option<f64> {
    for path in paths {
        for node in query_json_path(value, path) {
            match node {
                Value::Number(number) => {
                    if let Some(number) = number.as_f64() {
                        return Some(number);
                    }
                }
                Value::String(text) => {
                    if let Ok(number) = text.trim().parse::<f64>() {
                        return Some(number);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn error_flag_triggered(value: &Value, paths: &[String]) -> bool {
    for path in paths {
        for node in query_json_path(value, path) {
            match node {
                Value::Bool(flag) if *flag => return true,
                Value::Number(number) => {
                    if number.as_f64().map(|number| number != 0.0).unwrap_or(false) {
                        return true;
                    }
                }
                Value::String(text) => {
                    let trimmed = text.trim();
                    if trimmed.eq_ignore_ascii_case("true") {
                        return true;
                    }
                    if let Ok(number) = trimmed.parse::<f64>() {
                        if number != 0.0 {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    false
}

// ---- Template validation and rendering --------------------------------------

fn parse_captcha_method(raw: &str) -> Result<Method, String> {
    let method = raw.trim().to_ascii_uppercase();
    match method.as_str() {
        "GET" => Ok(Method::GET),
        "POST" => Ok(Method::POST),
        "PUT" => Ok(Method::PUT),
        "PATCH" => Ok(Method::PATCH),
        "DELETE" => Ok(Method::DELETE),
        "HEAD" => Ok(Method::HEAD),
        other => Err(format!("unsupported HTTP method '{other}'")),
    }
}

fn collect_template_variables(text: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut cursor = 0usize;
    while let Some(relative_start) = text[cursor..].find("{{") {
        let start = cursor + relative_start;
        let after_open = &text[start + 2..];
        let Some(relative_end) = after_open.find("}}") else {
            break;
        };
        let name = after_open[..relative_end].trim();
        if !name.is_empty() {
            if !ALLOWED_CAPTCHA_VARIABLES.contains(&name) {
                return Err(format!("Unknown template variable: {name}"));
            }
            names.push(name.to_string());
        }
        cursor = start + 2 + relative_end + 2;
    }
    Ok(names)
}

fn validate_template_variables(text: &str) -> Result<(), String> {
    collect_template_variables(text).map(|_| ())
}

fn text_contains_variable(text: &str, target: &str) -> bool {
    let mut cursor = 0usize;
    while let Some(relative_start) = text[cursor..].find("{{") {
        let start = cursor + relative_start;
        let after_open = &text[start + 2..];
        let Some(relative_end) = after_open.find("}}") else {
            break;
        };
        if after_open[..relative_end].trim() == target {
            return true;
        }
        cursor = start + 2 + relative_end + 2;
    }
    false
}

fn template_texts(template: &TaskCaptchaRequestTemplate) -> Vec<&str> {
    let mut texts = vec![template.url.as_str()];
    for header in &template.headers {
        texts.push(header.name.as_str());
        texts.push(header.value.as_str());
    }
    for entry in &template.query {
        texts.push(entry.name.as_str());
        texts.push(entry.value.as_str());
    }
    if template.body_type != TaskCaptchaBodyType::None {
        texts.push(template.body.as_str());
    }
    texts
}

/// Whether any template text references `{{apiKey}}`.
pub fn template_references_api_key(template: &TaskCaptchaRequestTemplate) -> bool {
    template_texts(template)
        .into_iter()
        .any(|text| text_contains_variable(text, "apiKey"))
}

/// Validate one request template (method, URL, variables, JSON body).
pub fn validate_request_template(
    template: &TaskCaptchaRequestTemplate,
    label: &str,
) -> Result<(), String> {
    parse_captcha_method(&template.method).map_err(|error| format!("{label}: {error}"))?;
    if template.url.trim().is_empty() {
        return Err(format!("{label}: request URL cannot be empty"));
    }
    for text in template_texts(template) {
        validate_template_variables(text).map_err(|error| format!("{label}: {error}"))?;
    }
    if template.body_type == TaskCaptchaBodyType::Json {
        let body = template.body.trim();
        if body.is_empty() {
            return Err(format!("{label}: JSON body cannot be empty"));
        }
        serde_json::from_str::<Value>(body)
            .map_err(|_| format!("{label}: body is not valid JSON"))?;
    }
    Ok(())
}

fn is_optional_variable(name: &str) -> bool {
    matches!(
        name,
        "action"
            | "cdata"
            | "proxy"
            | "proxyOrigin"
            | "proxyProtocol"
            | "proxyHost"
            | "proxyPort"
            | "proxyUsername"
            | "proxyPassword"
    )
}

fn is_numeric_variable(name: &str) -> bool {
    matches!(name, "timeout" | "timeoutMs" | "proxyPort")
}

#[derive(Clone, Debug, Default)]
struct ProxyInfo {
    full: String,
    origin: Option<String>,
    protocol: String,
    host: String,
    port: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_nibble(bytes[index + 1]), hex_nibble(bytes[index + 2])) {
                output.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn parse_proxy_info(raw: Option<&str>) -> Option<ProxyInfo> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    match Url::parse(trimmed) {
        Ok(parsed) => {
            let username = percent_decode(parsed.username());
            let username = (!username.trim().is_empty()).then_some(username);
            let password = parsed
                .password()
                .map(percent_decode)
                .filter(|password| !password.is_empty());
            let host = parsed.host_str().unwrap_or_default().to_string();
            let origin = if host.is_empty() {
                None
            } else {
                let bracketed_host = if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]")
                } else {
                    host.clone()
                };
                Some(match parsed.port() {
                    Some(port) => {
                        format!("{}://{}:{}", parsed.scheme(), bracketed_host, port)
                    }
                    None => format!("{}://{}", parsed.scheme(), bracketed_host),
                })
            };
            Some(ProxyInfo {
                full: trimmed.to_string(),
                origin,
                protocol: parsed.scheme().to_string(),
                host,
                port: parsed.port().map(|port| port.to_string()),
                username,
                password,
            })
        }
        Err(_) => Some(ProxyInfo {
            full: trimmed.to_string(),
            ..ProxyInfo::default()
        }),
    }
}

#[derive(Clone, Debug, Default)]
struct TemplateVariables {
    base_url: String,
    api_key: Option<String>,
    timeout: u32,
    proxy: Option<ProxyInfo>,
    url: String,
    sitekey: Option<String>,
    action: Option<String>,
    cdata: Option<String>,
    task_id: Option<String>,
}

impl TemplateVariables {
    #[allow(clippy::too_many_arguments)]
    fn new(
        service: &TaskCaptchaServiceRecord,
        api_key: Option<&str>,
        proxy_url: Option<&str>,
        url: &str,
        sitekey: Option<&str>,
        action: Option<&str>,
        cdata: Option<&str>,
        task_id: Option<&str>,
    ) -> Self {
        let clean = |value: Option<&str>| {
            value
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        Self {
            base_url: service
                .base_url
                .trim()
                .trim_end_matches('/')
                .to_string(),
            api_key: clean(api_key),
            timeout: service.timeout_secs,
            proxy: parse_proxy_info(proxy_url),
            url: url.to_string(),
            sitekey: clean(sitekey),
            action: clean(action),
            cdata: clean(cdata),
            task_id: clean(task_id),
        }
    }

    fn with_task_id(&self, task_id: &str) -> Self {
        let mut next = self.clone();
        next.task_id = Some(task_id.to_string());
        next
    }

    fn value(&self, name: &str) -> Option<String> {
        match name {
            "baseUrl" => Some(self.base_url.clone()),
            "apiKey" => self.api_key.clone(),
            "timeout" => Some(self.timeout.to_string()),
            "timeoutMs" => Some((u64::from(self.timeout) * 1000).to_string()),
            "proxy" => self.proxy.as_ref().map(|proxy| proxy.full.clone()),
            "proxyOrigin" => self.proxy.as_ref().and_then(|proxy| proxy.origin.clone()),
            "proxyProtocol" => self.proxy.as_ref().map(|proxy| proxy.protocol.clone()),
            "proxyHost" => self.proxy.as_ref().map(|proxy| proxy.host.clone()),
            "proxyPort" => self.proxy.as_ref().and_then(|proxy| proxy.port.clone()),
            "proxyUsername" => self
                .proxy
                .as_ref()
                .and_then(|proxy| proxy.username.clone()),
            "proxyPassword" => self
                .proxy
                .as_ref()
                .and_then(|proxy| proxy.password.clone()),
            "url" => Some(self.url.clone()),
            "sitekey" => self.sitekey.clone(),
            "action" => self.action.clone(),
            "cdata" => self.cdata.clone(),
            "taskId" => self.task_id.clone(),
            _ => None,
        }
    }

    fn optional_value_is_empty(&self, name: &str) -> bool {
        self.value(name)
            .map(|value| value.trim().is_empty())
            .unwrap_or(true)
    }
}

fn form_encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn render_template_text(
    text: &str,
    variables: &TemplateVariables,
    encode_values: bool,
) -> Result<String, String> {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(relative_start) = text[cursor..].find("{{") {
        let start = cursor + relative_start;
        let after_open = &text[start + 2..];
        let Some(relative_end) = after_open.find("}}") else {
            break;
        };
        output.push_str(&text[cursor..start]);
        let name = after_open[..relative_end].trim();
        if name.is_empty() {
            output.push_str(&text[start..start + 2 + relative_end + 2]);
        } else if !ALLOWED_CAPTCHA_VARIABLES.contains(&name) {
            return Err(format!("Unknown template variable: {name}"));
        } else {
            let rendered = match variables.value(name) {
                Some(value) => value,
                None if is_optional_variable(name) => String::new(),
                None => return Err(format!("Template variable '{name}' is not set")),
            };
            let rendered = if encode_values {
                form_encode(&rendered)
            } else {
                rendered
            };
            output.push_str(&rendered);
        }
        cursor = start + 2 + relative_end + 2;
    }
    output.push_str(&text[cursor..]);
    Ok(output)
}

fn single_template_variable(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let inner = trimmed.strip_prefix("{{")?.strip_suffix("}}")?;
    if inner.contains("{{") || inner.contains("}}") {
        return None;
    }
    let name = inner.trim();
    ALLOWED_CAPTCHA_VARIABLES.contains(&name).then_some(name)
}

fn json_number_for(variables: &TemplateVariables, name: &str) -> Option<serde_json::Number> {
    match name {
        "timeout" => Some(serde_json::Number::from(u64::from(variables.timeout))),
        "timeoutMs" => Some(serde_json::Number::from(
            u64::from(variables.timeout) * 1000,
        )),
        "proxyPort" => variables
            .proxy
            .as_ref()
            .and_then(|proxy| proxy.port.as_deref())
            .and_then(|port| port.trim().parse::<u64>().ok())
            .map(serde_json::Number::from),
        _ => None,
    }
}

fn render_json_value(value: &mut Value, variables: &TemplateVariables) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for key in keys {
                let remove_key = {
                    let Some(item) = map.get_mut(&key) else {
                        continue;
                    };
                    match item {
                        Value::String(text) => {
                            if let Some(name) = single_template_variable(text) {
                                if is_optional_variable(name) && variables.optional_value_is_empty(name) {
                                    true
                                } else if is_numeric_variable(name) {
                                    match json_number_for(variables, name) {
                                        Some(number) => {
                                            *item = Value::Number(number);
                                            false
                                        }
                                        None if is_optional_variable(name) => true,
                                        None => {
                                            *item = Value::String(render_template_text(text, variables, false)?);
                                            false
                                        }
                                    }
                                } else {
                                    *item = Value::String(render_template_text(text, variables, false)?);
                                    false
                                }
                            } else {
                                *item = Value::String(render_template_text(text, variables, false)?);
                                false
                            }
                        }
                        Value::Object(child_map) => {
                            let was_non_empty = !child_map.is_empty();
                            render_json_value(item, variables)?;
                            let became_empty = item
                                .as_object()
                                .is_some_and(|child_map| child_map.is_empty());
                            was_non_empty && became_empty
                        }
                        Value::Array(_) => {
                            render_json_value(item, variables)?;
                            false
                        }
                        _ => false,
                    }
                };
                if remove_key {
                    map.remove(&key);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                if let Value::String(text) = item {
                    let numeric = single_template_variable(text)
                        .filter(|name| is_numeric_variable(name))
                        .and_then(|name| json_number_for(variables, name))
                        .map(Value::Number);
                    if let Some(number) = numeric {
                        *item = number;
                        continue;
                    }
                    let rendered = render_template_text(text, variables, false)?;
                    *item = Value::String(rendered);
                } else if matches!(item, Value::Object(_) | Value::Array(_)) {
                    render_json_value(item, variables)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn render_json_body(body: &str, variables: &TemplateVariables) -> Result<String, String> {
    let mut value: Value =
        serde_json::from_str(body).map_err(|_| "JSON body template is not valid JSON".to_string())?;
    render_json_value(&mut value, variables)?;
    serde_json::to_string(&value)
        .map_err(|error| format!("Failed to serialize rendered JSON body: {error}"))
}

fn render_form_body(body: &str, variables: &TemplateVariables) -> Result<String, String> {
    let mut pairs = Vec::new();
    for line in body.split(|character| character == '&' || character == '\n') {
        let segment = line.trim().trim_end_matches('\r').trim();
        if segment.is_empty() {
            continue;
        }
        if let Some((key_template, value_template)) = segment.split_once('=') {
            let key = render_template_text(key_template.trim(), variables, true)?;
            let value = render_template_text(value_template.trim(), variables, true)?;
            pairs.push(format!("{key}={value}"));
        } else {
            pairs.push(render_template_text(segment, variables, true)?);
        }
    }
    Ok(pairs.join("&"))
}

struct RenderedRequest {
    method: Method,
    url: Url,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
}

fn build_rendered_request(
    template: &TaskCaptchaRequestTemplate,
    variables: &TemplateVariables,
) -> Result<RenderedRequest, CaptchaError> {
    let method = parse_captcha_method(&template.method).map_err(CaptchaError::plain)?;
    let rendered_url =
        render_template_text(&template.url, variables, false).map_err(CaptchaError::plain)?;
    let mut url = Url::parse(rendered_url.trim())
        .map_err(|_| CaptchaError::plain("CF auto-solve request URL is not a valid URL"))?;
    let has_host = url
        .host_str()
        .map(|host| !host.trim().is_empty())
        .unwrap_or(false);
    if !matches!(url.scheme(), "http" | "https") || !has_host {
        return Err(CaptchaError::plain(
            "CF auto-solve request URL must start with http:// or https:// and include a host",
        ));
    }
    let mut headers = HeaderMap::new();
    let mut has_content_type = false;
    for header in &template.headers {
        let name_text =
            render_template_text(&header.name, variables, false).map_err(CaptchaError::plain)?;
        let lower = name_text.trim().to_ascii_lowercase();
        if lower.is_empty() || FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        let value_text =
            render_template_text(&header.value, variables, false).map_err(CaptchaError::plain)?;
        let name = HeaderName::from_bytes(lower.as_bytes())
            .map_err(|_| CaptchaError::plain("Invalid header name in CF auto-solve request template"))?;
        let value = HeaderValue::from_str(&value_text).map_err(|_| {
            CaptchaError::plain("Invalid header value in CF auto-solve request template")
        })?;
        if lower == "content-type" {
            has_content_type = true;
        }
        headers.insert(name, value);
    }
    let mut body: Option<Vec<u8>> = None;
    match template.body_type {
        TaskCaptchaBodyType::None => {}
        TaskCaptchaBodyType::Json => {
            let rendered = render_json_body(&template.body, variables).map_err(CaptchaError::plain)?;
            if !has_content_type {
                headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            }
            body = Some(rendered.into_bytes());
        }
        TaskCaptchaBodyType::Form => {
            let rendered =
                render_form_body(&template.body, variables).map_err(CaptchaError::plain)?;
            if !has_content_type {
                headers.insert(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/x-www-form-urlencoded"),
                );
            }
            body = Some(rendered.into_bytes());
        }
        TaskCaptchaBodyType::Raw => {
            let rendered =
                render_template_text(&template.body, variables, false).map_err(CaptchaError::plain)?;
            body = Some(rendered.into_bytes());
        }
    }
    for entry in &template.query {
        let name = render_template_text(&entry.name, variables, false).map_err(CaptchaError::plain)?;
        if let Some(variable) = single_template_variable(&entry.value) {
            if is_optional_variable(variable) && variables.optional_value_is_empty(variable) {
                continue;
            }
        }
        let value =
            render_template_text(&entry.value, variables, false).map_err(CaptchaError::plain)?;
        url.query_pairs_mut().append_pair(&name, &value);
    }
    Ok(RenderedRequest {
        method,
        url,
        headers,
        body,
    })
}

// ---- HTTP client, self-loop guard and error scrubbing -----------------------

fn normalize_proxy_url(proxy_url: &str) -> String {
    let trimmed = proxy_url.trim();
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    crate::http_client::with_socks5_remote_dns(&with_scheme)
}

/// Build the HTTP client used for CF auto-solve service calls.
///
/// `selection` picks the local connection proxy used to reach the solver
/// service URL (see [`resolve_captcha_connection_proxy`]); `None` inherits the
/// app proxy while the plugin `followAppProxy` switch is on. The client never
/// follows redirects, keeps content-decompression enabled (solvers may return
/// gzip JSON), and returns the local proxy-gateway addresses so every request
/// can be checked for self-loop targets.
pub async fn build_captcha_http_client(
    db: &SqliteDbState,
    selection: Option<&ProxySelection>,
    timeout_secs: u64,
) -> Result<(Client, Vec<SocketAddr>), String> {
    let (proxy_mode, proxy_url) = resolve_captcha_connection_proxy(db, selection).await?;
    let mut builder = Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(timeout_secs.max(1)));
    match proxy_mode {
        ProxyMode::Direct => {
            builder = builder.no_proxy();
        }
        ProxyMode::Custom => {
            if proxy_url.trim().is_empty() {
                return Err("Custom proxy mode requires a proxy URL".to_string());
            }
            let normalized = normalize_proxy_url(&proxy_url);
            let proxy = reqwest::Proxy::all(&normalized).map_err(|error| {
                format!("Invalid CF auto-solve proxy URL: {}", error.without_url())
            })?;
            builder = builder.proxy(proxy);
        }
        ProxyMode::System => {}
    }
    let client = builder
        .build()
        .map_err(|error| format!("Failed to create CF auto-solve HTTP client: {}", error.without_url()))?;
    let gateway_addrs = crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(db)
        .map(|settings| {
            crate::coding::proxy_gateway::self_loop::gateway_addrs_from_status_and_settings(
                None,
                Some(&settings),
            )
        })?;
    Ok((client, gateway_addrs))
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

fn redact_error_text(message: &str, known_secrets: &KnownSecrets) -> String {
    let redacted = known_secrets.redact(message);
    let redacted = redact_secrets(&redacted);
    redact_description_url_userinfo(&redacted)
}

fn sanitize_error_message(message: &str, known_secrets: &KnownSecrets) -> String {
    redact_error_text(message, known_secrets)
        .trim()
        .chars()
        .take(MAX_ERROR_DESCRIPTION_CHARS)
        .collect()
}

fn push_proxy_known_secrets(known_secrets: &mut KnownSecrets, proxy_url: Option<&str>) {
    known_secrets.push(proxy_url);
    if let Some(proxy) = parse_proxy_info(proxy_url) {
        known_secrets.push(proxy.username.as_deref());
        known_secrets.push(proxy.password.as_deref());
    }
}

// ---- HTTP execution and envelope evaluation ---------------------------------

struct TemplateResponse {
    status: StatusCode,
    parsed: Option<Value>,
}

async fn remaining_until(deadline: Instant) -> Result<Duration, CaptchaError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(CaptchaError::timeout())
    } else {
        Ok(remaining)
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
    wait_cancel_or(cancel, sleep).await.map(|_| ())
}

fn cancel_requested(cancel: Option<&CaptchaCancel>) -> bool {
    cancel
        .map(|cancel| cancel.flag.load(Ordering::SeqCst))
        .unwrap_or(false)
}

#[allow(clippy::too_many_arguments)]
async fn send_template_request(
    client: &Client,
    gateway_addrs: &[SocketAddr],
    template: &TaskCaptchaRequestTemplate,
    variables: &TemplateVariables,
    cancel: Option<&CaptchaCancel>,
    deadline: Instant,
    known_secrets: &KnownSecrets,
) -> Result<TemplateResponse, CaptchaError> {
    let rendered = build_rendered_request(template, variables)?;
    for &addr in gateway_addrs {
        crate::coding::proxy_gateway::self_loop::ensure_url_not_self_loopback(&rendered.url, addr)
            .map_err(|_| {
                CaptchaError::plain("CF auto-solve request targets the local proxy gateway")
            })?;
    }
    let remaining = remaining_until(deadline).await?;
    let mut request = client.request(rendered.method, rendered.url).headers(rendered.headers);
    if let Some(body) = rendered.body {
        request = request.body(body);
    }
    let future = async {
        let mut response = request.send().await.map_err(|error| {
            CaptchaError::plain(format!(
                "CF auto-solve request failed: {}",
                describe_reqwest_error(&error)
            ))
        })?;
        let status = response.status();
        if let Some(length) = response.content_length() {
            if length > MAX_CAPTCHA_RESPONSE_BYTES as u64 {
                return Err(CaptchaError::plain(
                    "CF auto-solve response exceeds the 2 MiB limit",
                ));
            }
        }
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            let chunk = response.chunk().await.map_err(|error| {
                CaptchaError::plain(format!(
                    "CF auto-solve response could not be read: {}",
                    describe_reqwest_error(&error)
                ))
            })?;
            let Some(chunk) = chunk else {
                break;
            };
            if bytes.len().saturating_add(chunk.len()) > MAX_CAPTCHA_RESPONSE_BYTES {
                return Err(CaptchaError::plain(
                    "CF auto-solve response exceeds the 2 MiB limit",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let parsed = serde_json::from_slice::<Value>(&bytes).ok();
        Ok::<_, CaptchaError>(TemplateResponse { status, parsed })
    };
    let outcome = tokio::time::timeout(remaining, wait_cancel_or(cancel, future)).await;
    let result = match outcome {
        Ok(Ok(inner)) => inner,
        Ok(Err(cancel_error)) => Err(cancel_error),
        Err(_) => Err(CaptchaError::timeout()),
    };
    result.map_err(|error| CaptchaError {
        code: error.code,
        message: sanitize_error_message(&error.message, known_secrets),
    })
}

struct EnvelopePaths<'a> {
    error_code_paths: &'a [String],
    error_message_paths: &'a [String],
    error_flag_paths: &'a [String],
    success_flag_paths: &'a [String],
    success_flag_values: &'a [String],
}

impl<'a> EnvelopePaths<'a> {
    fn from_result(parse: &'a TaskCaptchaResultParseConfig) -> Self {
        Self {
            error_code_paths: &parse.error_code_paths,
            error_message_paths: &parse.error_message_paths,
            error_flag_paths: &parse.error_flag_paths,
            success_flag_paths: &parse.success_flag_paths,
            success_flag_values: &parse.success_flag_values,
        }
    }

    fn from_probe(parse: &'a TaskCaptchaProbeParseConfig) -> Self {
        Self {
            error_code_paths: &parse.error_code_paths,
            error_message_paths: &parse.error_message_paths,
            error_flag_paths: &parse.error_flag_paths,
            success_flag_paths: &parse.success_flag_paths,
            success_flag_values: &parse.success_flag_values,
        }
    }
}

/// Map a non-success service payload to an error, or `None` when it succeeded.
fn envelope_error(
    status: StatusCode,
    parsed: Option<&Value>,
    paths: &EnvelopePaths<'_>,
    known_secrets: &KnownSecrets,
) -> Option<CaptchaError> {
    let Some(value) = parsed else {
        if status.is_success() {
            return Some(CaptchaError::plain(
                "CF auto-solve service returned an invalid JSON response",
            ));
        }
        return Some(CaptchaError::plain(format!(
            "CF auto-solve request failed with HTTP {}",
            status.as_u16()
        )));
    };
    let error_message = extract_string(value, paths.error_message_paths)
        .map(|message| sanitize_error_message(&message, known_secrets))
        .filter(|message| !message.is_empty());
    if let Some(code) = extract_error_code(value, paths.error_code_paths) {
        return Some(CaptchaError {
            code: Some(code.clone()),
            message: describe_error_code_with_secrets(
                &code,
                error_message.as_deref(),
                known_secrets,
            ),
        });
    }
    if error_flag_triggered(value, paths.error_flag_paths) {
        return Some(CaptchaError::plain(
            error_message
                .clone()
                .unwrap_or_else(|| "CF auto-solve service rejected the request".to_string()),
        ));
    }
    if !paths.success_flag_paths.is_empty() {
        let flag_value = extract_scalar_string(value, paths.success_flag_paths);
        let success = match flag_value {
            Some(flag) => paths
                .success_flag_values
                .iter()
                .any(|expected| expected.trim().eq_ignore_ascii_case(flag.trim())),
            None => false,
        };
        if !success {
            return Some(CaptchaError::plain(
                error_message.clone().unwrap_or_else(|| {
                    "CF auto-solve service reported an unsuccessful response".to_string()
                }),
            ));
        }
    }
    if !status.is_success() {
        let message = error_message
            .map(|message| format!("{message} (HTTP {})", status.as_u16()))
            .unwrap_or_else(|| {
                format!("CF auto-solve request failed with HTTP {}", status.as_u16())
            });
        return Some(CaptchaError::plain(message));
    }
    None
}

fn known_error_code_description(code: &str) -> Option<&'static str> {
    match code {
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
    }
}

/// Human-readable description for a service error code.
///
/// The service's own `errorDescription` (scrubbed of secrets) takes priority
/// and is formatted as `"<description> (<CODE>)"`; a description that merely
/// repeats the code is returned as the raw code. Only when the server
/// description is missing or blank do known codes fall back to their built-in
/// English description, and unknown codes to the raw code.
fn describe_error_code_with_secrets(
    code: &str,
    server_description: Option<&str>,
    known_secrets: &KnownSecrets,
) -> String {
    let server_description = server_description
        .map(|description| sanitize_error_message(description, known_secrets))
        .map(|description| description.trim().to_string())
        .filter(|description| !description.is_empty());
    if let Some(description) = server_description {
        if description.eq_ignore_ascii_case(code) {
            return code.to_string();
        }
        return format!("{description} ({code})");
    }
    match known_error_code_description(code) {
        Some(description) => format!("{description} ({code})"),
        None => code.to_string(),
    }
}

fn describe_error_code(code: &str, server_description: Option<&str>) -> String {
    describe_error_code_with_secrets(code, server_description, &KnownSecrets::default())
}

// ---- Result parsing ---------------------------------------------------------

fn parse_turnstile_solution(
    payload: &Value,
    parse: &TaskCaptchaResultParseConfig,
) -> Option<TurnstileSolution> {
    let token = extract_string(payload, &parse.token_paths)?;
    let user_agent = extract_string(payload, &parse.user_agent_paths);
    let cf_clearance = extract_string(payload, &parse.cookie_value_paths).map(|value| {
        CfClearanceCookie {
            name: extract_string(payload, &parse.cookie_name_paths)
                .unwrap_or_else(|| "cf_clearance".to_string()),
            value,
            domain: extract_string(payload, &parse.cookie_domain_paths).unwrap_or_default(),
            path: extract_string(payload, &parse.cookie_path_paths)
                .unwrap_or_else(|| "/".to_string()),
            http_only: extract_bool(payload, &parse.cookie_http_only_paths).unwrap_or(false),
            secure: extract_bool(payload, &parse.cookie_secure_paths).unwrap_or(true),
        }
    });
    Some(TurnstileSolution {
        token,
        user_agent,
        cf_clearance,
    })
}

fn parse_cf_clearance_solution(
    payload: &Value,
    parse: &TaskCaptchaResultParseConfig,
) -> Option<CfClearanceSolution> {
    let value = extract_string(payload, &parse.cookie_value_paths)?;
    Some(CfClearanceSolution {
        name: extract_string(payload, &parse.cookie_name_paths)
            .unwrap_or_else(|| "cf_clearance".to_string()),
        value,
        domain: extract_string(payload, &parse.cookie_domain_paths).unwrap_or_default(),
        path: extract_string(payload, &parse.cookie_path_paths).unwrap_or_else(|| "/".to_string()),
        http_only: extract_bool(payload, &parse.cookie_http_only_paths).unwrap_or(false),
        secure: extract_bool(payload, &parse.cookie_secure_paths).unwrap_or(true),
        user_agent: extract_string(payload, &parse.user_agent_paths),
        proxy: extract_string(payload, &parse.proxy_paths),
    })
}

// ---- Single-service execution -----------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn solve_action<T>(
    client: &Client,
    gateway_addrs: &[SocketAddr],
    action: &TaskCaptchaActionConfig,
    capability_label: &str,
    parse_solution: fn(&Value, &TaskCaptchaResultParseConfig) -> Option<T>,
    variables: &TemplateVariables,
    cancel: Option<&CaptchaCancel>,
    deadline: Instant,
    known_secrets: &KnownSecrets,
) -> Result<T, CaptchaError> {
    let parse = &action.parse;
    let envelope = EnvelopePaths::from_result(parse);
    let submit = send_template_request(
        client,
        gateway_addrs,
        &action.submit,
        variables,
        cancel,
        deadline,
        known_secrets,
    )
    .await?;
    if let Some(error) = envelope_error(submit.status, submit.parsed.as_ref(), &envelope, known_secrets) {
        return Err(error);
    }
    let submit_value = submit.parsed.ok_or_else(|| {
        CaptchaError::plain("CF auto-solve service returned an invalid JSON response")
    })?;
    // Short-circuit: a synchronous response may already carry the solution
    // even when polling is enabled for asynchronous replies.
    if let Some(solution) = parse_solution(&submit_value, parse) {
        return Ok(solution);
    }
    if !action.poll.enabled {
        return Err(CaptchaError::plain(format!(
            "CF auto-solve service returned no {capability_label}"
        )));
    }
    let task_id = extract_scalar_string(&submit_value, &parse.task_id_paths)
        .ok_or_else(|| CaptchaError::plain("CF auto-solve service did not return a task ID"))?;
    let poll_variables = variables.with_task_id(&task_id);
    let interval = Duration::from_millis(u64::from(action.poll.interval_ms.clamp(1, 60_000)));
    loop {
        let remaining = remaining_until(deadline).await?;
        wait_cancel_or_sleep(cancel, interval.min(remaining)).await?;
        let response = send_template_request(
            client,
            gateway_addrs,
            &action.poll.request,
            &poll_variables,
            cancel,
            deadline,
            known_secrets,
        )
        .await?;
        if let Some(error) =
            envelope_error(response.status, response.parsed.as_ref(), &envelope, known_secrets)
        {
            return Err(error);
        }
        let value = response.parsed.ok_or_else(|| {
            CaptchaError::plain("CF auto-solve service returned an invalid JSON response")
        })?;
        let status = extract_scalar_string(&value, &parse.status_paths)
            .map(|status| status.trim().to_ascii_lowercase())
            .unwrap_or_default();
        if !status.is_empty()
            && parse
                .failure_status_values
                .iter()
                .any(|expected| expected.trim().eq_ignore_ascii_case(&status))
        {
            let message = extract_string(&value, &parse.error_message_paths)
                .map(|message| sanitize_error_message(&message, known_secrets))
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| "CF auto-solve task failed".to_string());
            return Err(CaptchaError::plain(message));
        }
        if status.is_empty()
            || parse
                .success_status_values
                .iter()
                .any(|expected| expected.trim().eq_ignore_ascii_case(&status))
        {
            match parse_solution(&value, parse) {
                Some(solution) => return Ok(solution),
                None if status.is_empty() => {}
                None => {
                    return Err(CaptchaError::plain(format!(
                        "CF auto-solve service returned an empty {capability_label}"
                    )))
                }
            }
        }
    }
}

fn service_display_name(service: &TaskCaptchaServiceRecord) -> String {
    let name = service.name.trim();
    if !name.is_empty() {
        name.to_string()
    } else if !service.id.trim().is_empty() {
        service.id.trim().to_string()
    } else {
        "CF auto-solve service".to_string()
    }
}

fn decrypt_service_api_key(
    paths: &PluginPaths,
    service: &TaskCaptchaServiceRecord,
) -> Result<Option<String>, String> {
    if service.api_key_enc.trim().is_empty() {
        return Ok(None);
    }
    super::store::decrypt_captcha_api_key(paths, &service.api_key_enc).map(Some)
}

fn resolve_service_deadline(
    service: &TaskCaptchaServiceRecord,
    task_deadline: Option<Instant>,
) -> Instant {
    let service_deadline =
        Instant::now() + Duration::from_secs(u64::from(service.timeout_secs.clamp(1, 3600)));
    match task_deadline {
        Some(task_deadline) => service_deadline.min(task_deadline),
        None => service_deadline,
    }
}

/// Submit a Turnstile task through the configured services in priority order.
#[allow(clippy::too_many_arguments)]
pub async fn solve_turnstile_with_services(
    client: &Client,
    gateway_addrs: &[SocketAddr],
    paths: &PluginPaths,
    settings: &TaskCaptchaSettingsRecord,
    proxy_url: Option<&str>,
    url: &str,
    sitekey: &str,
    action: Option<&str>,
    cdata: Option<&str>,
    cancel: Option<CaptchaCancel>,
    task_deadline: Option<Instant>,
) -> Result<TurnstileSolution, CaptchaError> {
    let services: Vec<&TaskCaptchaServiceRecord> = settings
        .services
        .iter()
        .filter(|service| service.enabled && service.turnstile.enabled)
        .collect();
    if services.is_empty() {
        return Err(CaptchaError::plain(
            "No enabled CF auto-solve service supports Turnstile",
        ));
    }
    let mut failures = Vec::new();
    let mut last_code = None;
    for service in services {
        if cancel_requested(cancel.as_ref()) {
            return Err(CaptchaError::cancelled());
        }
        let service_name = service_display_name(service);
        let mut known_secrets = KnownSecrets::default();
        let api_key = match decrypt_service_api_key(paths, service) {
            Ok(api_key) => api_key,
            Err(error) => {
                failures.push(format!("{service_name}: {error}"));
                continue;
            }
        };
        known_secrets.push(api_key.as_deref());
        push_proxy_known_secrets(&mut known_secrets, proxy_url);
        if (template_references_api_key(&service.turnstile.submit)
            || (service.turnstile.poll.enabled
                && template_references_api_key(&service.turnstile.poll.request)))
            && api_key.is_none()
        {
            failures.push(format!(
                "{service_name}: references {{{{apiKey}}}} but no API key is configured"
            ));
            continue;
        }
        let deadline = resolve_service_deadline(service, task_deadline);
        if Instant::now() >= deadline {
            let timeout = CaptchaError::timeout();
            last_code = Some("ERROR_TIMEOUT".to_string());
            failures.push(format!("{service_name}: {}", timeout.message));
            continue;
        }
        let variables = TemplateVariables::new(
            service,
            api_key.as_deref(),
            proxy_url,
            url,
            Some(sitekey),
            action,
            cdata,
            None,
        );
        match solve_action(
            client,
            gateway_addrs,
            &service.turnstile,
            "Turnstile token",
            parse_turnstile_solution,
            &variables,
            cancel.as_ref(),
            deadline,
            &known_secrets,
        )
        .await
        {
            Ok(solution) => return Ok(solution),
            Err(error) => {
                if error.is_cancelled() || cancel_requested(cancel.as_ref()) {
                    return Err(CaptchaError::cancelled());
                }
                if let Some(code) = &error.code {
                    last_code = Some(code.clone());
                }
                failures.push(format!(
                    "{service_name}: {}",
                    redact_error_text(&error.message, &known_secrets).trim()
                ));
                if task_deadline.is_some_and(|task_deadline| Instant::now() >= task_deadline) {
                    break;
                }
            }
        }
    }
    Err(CaptchaError {
        code: last_code,
        message: format!(
            "All CF auto-solve services failed: {}",
            failures.join("; ")
        ),
    })
}

/// Submit a full-page Cloudflare clearance task through the configured
/// services in priority order.
#[allow(clippy::too_many_arguments)]
pub async fn solve_cf_clearance_with_services(
    client: &Client,
    gateway_addrs: &[SocketAddr],
    paths: &PluginPaths,
    settings: &TaskCaptchaSettingsRecord,
    proxy_url: Option<&str>,
    url: &str,
    cancel: Option<CaptchaCancel>,
    task_deadline: Option<Instant>,
) -> Result<CfClearanceSolution, CaptchaError> {
    let services: Vec<&TaskCaptchaServiceRecord> = settings
        .services
        .iter()
        .filter(|service| service.enabled && service.cf_clearance.enabled)
        .collect();
    if services.is_empty() {
        return Err(CaptchaError::plain(
            "No enabled CF auto-solve service supports cf_clearance",
        ));
    }
    let mut failures = Vec::new();
    let mut last_code = None;
    for service in services {
        if cancel_requested(cancel.as_ref()) {
            return Err(CaptchaError::cancelled());
        }
        let service_name = service_display_name(service);
        let mut known_secrets = KnownSecrets::default();
        let api_key = match decrypt_service_api_key(paths, service) {
            Ok(api_key) => api_key,
            Err(error) => {
                failures.push(format!("{service_name}: {error}"));
                continue;
            }
        };
        known_secrets.push(api_key.as_deref());
        push_proxy_known_secrets(&mut known_secrets, proxy_url);
        if (template_references_api_key(&service.cf_clearance.submit)
            || (service.cf_clearance.poll.enabled
                && template_references_api_key(&service.cf_clearance.poll.request)))
            && api_key.is_none()
        {
            failures.push(format!(
                "{service_name}: references {{{{apiKey}}}} but no API key is configured"
            ));
            continue;
        }
        let deadline = resolve_service_deadline(service, task_deadline);
        if Instant::now() >= deadline {
            let timeout = CaptchaError::timeout();
            last_code = Some("ERROR_TIMEOUT".to_string());
            failures.push(format!("{service_name}: {}", timeout.message));
            continue;
        }
        let variables = TemplateVariables::new(
            service,
            api_key.as_deref(),
            proxy_url,
            url,
            None,
            None,
            None,
            None,
        );
        match solve_action(
            client,
            gateway_addrs,
            &service.cf_clearance,
            "cf_clearance cookie",
            parse_cf_clearance_solution,
            &variables,
            cancel.as_ref(),
            deadline,
            &known_secrets,
        )
        .await
        {
            Ok(solution) => return Ok(solution),
            Err(error) => {
                if error.is_cancelled() || cancel_requested(cancel.as_ref()) {
                    return Err(CaptchaError::cancelled());
                }
                if let Some(code) = &error.code {
                    last_code = Some(code.clone());
                }
                failures.push(format!(
                    "{service_name}: {}",
                    redact_error_text(&error.message, &known_secrets).trim()
                ));
                if task_deadline.is_some_and(|task_deadline| Instant::now() >= task_deadline) {
                    break;
                }
            }
        }
    }
    Err(CaptchaError {
        code: last_code,
        message: format!(
            "All CF auto-solve services failed: {}",
            failures.join("; ")
        ),
    })
}

/// Test one service: validate its templates/JSONPaths and, when its probe is
/// enabled, call the probe endpoint and parse the balance snapshot.
pub async fn test_service(
    client: &Client,
    gateway_addrs: &[SocketAddr],
    paths: &PluginPaths,
    service: &TaskCaptchaServiceRecord,
    proxy_url: Option<&str>,
) -> TaskCaptchaTestResponse {
    let failure = |error_code: Option<String>, message: String| TaskCaptchaTestResponse {
        ok: false,
        probe_skipped: false,
        service_id: Some(service.id.clone()),
        error_code,
        message: Some(message),
        balance: None,
    };
    if let Err(error) = super::store::validate_captcha_service(service) {
        return failure(None, error);
    }
    if !service.probe.enabled {
        return TaskCaptchaTestResponse {
            ok: true,
            probe_skipped: true,
            service_id: Some(service.id.clone()),
            error_code: None,
            message: Some(
                "No probe endpoint configured; template and JSONPath syntax validated".to_string(),
            ),
            balance: None,
        };
    }
    let api_key = match decrypt_service_api_key(paths, service) {
        Ok(api_key) => api_key,
        Err(error) => return failure(None, error),
    };
    if template_references_api_key(&service.probe.request) && api_key.is_none() {
        return failure(
            None,
            "CF auto-solve probe references {{apiKey}} but no API key is configured".to_string(),
        );
    }
    let mut known_secrets = KnownSecrets::default();
    known_secrets.push(api_key.as_deref());
    push_proxy_known_secrets(&mut known_secrets, proxy_url);
    let variables = TemplateVariables::new(
        service,
        api_key.as_deref(),
        proxy_url,
        "",
        None,
        None,
        None,
        None,
    );
    let deadline =
        Instant::now() + Duration::from_secs(u64::from(service.timeout_secs.clamp(1, 3600)));
    let response = match send_template_request(
        client,
        gateway_addrs,
        &service.probe.request,
        &variables,
        None,
        deadline,
        &known_secrets,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            return failure(
                error.code,
                redact_error_text(&error.message, &known_secrets)
                    .trim()
                    .to_string(),
            )
        }
    };
    let parse = &service.probe.parse;
    let envelope = EnvelopePaths::from_probe(parse);
    if let Some(error) = envelope_error(
        response.status,
        response.parsed.as_ref(),
        &envelope,
        &known_secrets,
    ) {
        return failure(
            error.code,
            redact_error_text(&error.message, &known_secrets)
                .trim()
                .to_string(),
        );
    }
    let Some(value) = response.parsed.as_ref() else {
        return failure(
            None,
            "CF auto-solve service returned an invalid JSON response".to_string(),
        );
    };
    let balance = TaskCaptchaBalance {
        balance: extract_f64(value, &parse.balance_paths),
        quota_total: extract_f64(value, &parse.quota_total_paths),
        quota_used: extract_f64(value, &parse.quota_used_paths),
        daily_limit: extract_f64(value, &parse.daily_limit_paths),
        daily_used: extract_f64(value, &parse.daily_used_paths),
    };
    TaskCaptchaTestResponse {
        ok: true,
        probe_skipped: false,
        service_id: Some(service.id.clone()),
        error_code: None,
        message: None,
        balance: Some(balance),
    }
}

// ---- Effective origins for control-plane approval summaries -----------------

fn substitute_base_url(template_url: &str, base_url: &str) -> String {
    let mut output = String::with_capacity(template_url.len());
    let mut rest = template_url;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            output.push_str(&rest[start..]);
            rest = "";
            break;
        };
        if after_open[..end].trim() == "baseUrl" {
            output.push_str(base_url);
        } else {
            output.push_str(&rest[start..start + 2 + end + 2]);
        }
        rest = &after_open[end + 2..];
    }
    output.push_str(rest);
    output
}

fn origin_of(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if parsed
        .host_str()
        .map(|host| host.trim().is_empty())
        .unwrap_or(true)
    {
        return None;
    }
    Some(parsed.origin().ascii_serialization())
}

/// Effective `scheme://host[:port]` origins targeted by one service, in order.
pub fn collect_service_effective_origins(service: &TaskCaptchaServiceRecord) -> Vec<String> {
    let base_url = service.base_url.trim().trim_end_matches('/');
    let mut urls: Vec<String> = Vec::new();
    if !base_url.is_empty() {
        urls.push(base_url.to_string());
    }
    for action in [&service.turnstile, &service.cf_clearance] {
        if !action.enabled {
            continue;
        }
        let rendered = substitute_base_url(action.submit.url.trim(), base_url);
        if !rendered.is_empty() {
            urls.push(rendered);
        }
        if action.poll.enabled {
            let rendered = substitute_base_url(action.poll.request.url.trim(), base_url);
            if !rendered.is_empty() {
                urls.push(rendered);
            }
        }
    }
    if service.probe.enabled {
        let rendered = substitute_base_url(service.probe.request.url.trim(), base_url);
        if !rendered.is_empty() {
            urls.push(rendered);
        }
    }
    let mut origins: Vec<String> = Vec::new();
    for raw in urls {
        let origin = origin_of(&raw).unwrap_or_else(|| "configured service".to_string());
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    if origins.is_empty() {
        origins.push("configured service".to_string());
    }
    origins
}

// Tests are appended below.

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread::JoinHandle;

    use serde_json::json;
    use tokio::sync::Notify;

    #[derive(Clone, Debug)]
    struct RecordedRequest {
        method: String,
        path: String,
        authorization: Option<String>,
        content_type: Option<String>,
        raw_body: String,
        json_body: Option<Value>,
    }

    struct MockServer {
        base_url: String,
        address: SocketAddr,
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
                let mut content_type = None;
                for line in lines {
                    if let Some((name, value)) = line.split_once(':') {
                        let name = name.trim().to_ascii_lowercase();
                        let value = value.trim();
                        if name == "content-length" {
                            content_length = value.parse().unwrap_or(0);
                        } else if name == "authorization" {
                            authorization = Some(value.to_string());
                        } else if name == "content-type" {
                            content_type = Some(value.to_string());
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
                let raw_body = String::from_utf8_lossy(body_bytes).to_string();
                let json_body = serde_json::from_slice::<Value>(body_bytes).ok();
                let recorded = RecordedRequest {
                    method,
                    path,
                    authorization,
                    content_type,
                    raw_body,
                    json_body,
                };
                requests_for_thread
                    .lock()
                    .expect("request log")
                    .push(recorded.clone());
                let (status, response_body) = handler(index, &recorded);
                index += 1;
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    401 => "Unauthorized",
                    404 => "Not Found",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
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
            address,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn test_paths() -> (tempfile::TempDir, PluginPaths) {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = PluginPaths::new(temp.path());
        (temp, paths)
    }

    fn custom_service(id: &str, name: &str, base_url: &str) -> TaskCaptchaServiceRecord {
        let mut service = custom_service_template();
        service.id = id.to_string();
        service.name = name.to_string();
        service.base_url = base_url.to_string();
        service.timeout_secs = 30;
        service.turnstile.poll.interval_ms = 100;
        service
    }

    fn settings_with(services: Vec<TaskCaptchaServiceRecord>) -> TaskCaptchaSettingsRecord {
        TaskCaptchaSettingsRecord {
            schema_version: super::super::types::CAPTCHA_SETTINGS_SCHEMA_VERSION,
            enabled: true,
            proxy_selection: None,
            services,
        }
    }

    fn no_cancel() -> Option<CaptchaCancel> {
        None
    }

    fn make_cancel() -> CaptchaCancel {
        CaptchaCancel {
            flag: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    // ---- Presets, origins, JSONPath and template validation ----

    #[test]
    fn presets_use_expected_endpoints_and_parse_rules() {
        let flare = flaresolverr_service_preset();
        assert_eq!(flare.base_url, "http://127.0.0.1:8191");
        assert_eq!(flare.preset, TaskCaptchaServicePreset::FlareSolverr);
        assert!(!flare.turnstile.enabled);
        assert!(flare.cf_clearance.enabled);
        assert!(!flare.cf_clearance.poll.enabled);
        assert_eq!(flare.cf_clearance.submit.url, "{{baseUrl}}/v1");
        assert_eq!(flare.probe.request.url, "{{baseUrl}}/health");
        assert!(validate_request_template(&flare.cf_clearance.submit, "submit").is_ok());
        assert!(validate_request_template(&flare.probe.request, "probe").is_ok());
        assert!(!template_references_api_key(&flare.cf_clearance.submit));
        assert!(!template_references_api_key(&flare.probe.request));

        let custom = custom_service_template();
        assert_eq!(custom.preset, TaskCaptchaServicePreset::Custom);
        assert_eq!(custom.turnstile.submit.url, "{{baseUrl}}/turnstile");
        assert_eq!(custom.cf_clearance.submit.url, "{{baseUrl}}/cf_clearance");
        assert_eq!(custom.turnstile.poll.request.url, "{{baseUrl}}/result");
        assert_eq!(custom.probe.request.url, "{{baseUrl}}/balance");
        assert_eq!(custom.turnstile.poll.request.query[0].value, "{{taskId}}");
        assert!(validate_request_template(&custom.turnstile.submit, "submit").is_ok());
        assert!(validate_request_template(&custom.cf_clearance.submit, "submit").is_ok());
        assert!(validate_request_template(&custom.turnstile.poll.request, "poll").is_ok());
        assert!(validate_request_template(&custom.probe.request, "probe").is_ok());
        assert!(!template_references_api_key(&custom.turnstile.submit));
        assert!(!custom.cf_clearance.enabled);
        assert!(!custom.probe.enabled);
    }

    #[test]
    fn effective_origins_cover_submit_poll_and_probe() {
        let mut service = custom_service_template();
        service.base_url = "https://solver.example.com/api/".to_string();
        service.turnstile.submit.url = "https://submit.example.com:8443/turnstile".to_string();
        service.probe.enabled = false;
        let origins = collect_service_effective_origins(&service);
        assert_eq!(
            origins,
            vec![
                "https://solver.example.com".to_string(),
                "https://submit.example.com:8443".to_string(),
            ]
        );

        let mut custom = custom_service_template();
        custom.base_url = String::new();
        custom.turnstile.submit.url = "{{url}}".to_string();
        custom.turnstile.poll.enabled = false;
        assert_eq!(
            collect_service_effective_origins(&custom),
            vec!["configured service".to_string()]
        );
    }

    #[test]
    fn json_path_helpers_normalize_validate_and_extract() {
        assert_eq!(normalize_json_path(" solution.token "), "$.solution.token");
        assert_eq!(normalize_json_path("[0].value"), "$[0].value");
        assert_eq!(normalize_json_path("$.a"), "$.a");
        assert_eq!(normalize_json_path("  "), "");

        assert!(validate_json_path("solution.token").is_ok());
        assert!(validate_json_path("$.items[0].name").is_ok());
        assert!(validate_json_path("$[").is_err());
        assert!(validate_json_path("  ").is_err());

        let value = json!({
            "solution": { "token": "tok", "flag": true },
            "balance": "12.5",
            "errorId": 0
        });
        let paths = vec!["$.missing".to_string(), "$.solution.token".to_string()];
        assert_eq!(extract_string(&value, &paths).as_deref(), Some("tok"));
        assert_eq!(
            extract_scalar_string(&value, &["$.errorId".to_string()]).as_deref(),
            Some("0")
        );
        assert_eq!(
            extract_f64(&value, &["$.balance".to_string()]),
            Some(12.5)
        );
        assert_eq!(
            extract_bool(&value, &["$.solution.flag".to_string()]),
            Some(true)
        );
        assert!(!error_flag_triggered(
            &value,
            &["$.errorId".to_string()]
        ));
        assert!(error_flag_triggered(
            &json!({ "errorId": 1 }),
            &["$.errorId".to_string()]
        ));
    }

    #[test]
    fn template_validation_rejects_unknown_variables_and_bad_json() {
        let mut service = custom_service_template();
        service.turnstile.submit.url = "{{baseUrl}}/{{bogus}}".to_string();
        let error = validate_request_template(&service.turnstile.submit, "Turnstile submit")
            .expect_err("unknown variable must fail");
        assert!(error.contains("Unknown template variable: bogus"));

        service.turnstile.submit.url = "{{baseUrl}}/turnstile".to_string();
        service.turnstile.submit.body = "{not json".to_string();
        assert!(validate_request_template(&service.turnstile.submit, "Turnstile submit").is_err());

        service.turnstile.submit.body = json!({ "url": "{{url}}" }).to_string();
        service.turnstile.submit.method = "TRACE".to_string();
        assert!(validate_request_template(&service.turnstile.submit, "Turnstile submit").is_err());
    }

    #[test]
    fn request_rendering_handles_json_types_query_headers_and_form() {
        let mut service = custom_service_template();
        service.base_url = "https://solver.example.com".to_string();
        let variables = TemplateVariables::new(
            &service,
            Some("sk-secret"),
            Some("socks5://user%40x:p%23ss@proxy.example.com:1080"),
            "https://target.example.com/app",
            Some("site-key"),
            None,
            None,
            Some("task-1"),
        );
        assert_eq!(variables.value("proxyProtocol").as_deref(), Some("socks5"));
        assert_eq!(
            variables.value("proxyHost").as_deref(),
            Some("proxy.example.com")
        );
        assert_eq!(variables.value("proxyPort").as_deref(), Some("1080"));
        assert_eq!(variables.value("proxyUsername").as_deref(), Some("user@x"));
        assert_eq!(variables.value("proxyPassword").as_deref(), Some("p#ss"));

        let mut template = service.turnstile.submit.clone();
        template.body = json!({
            "url": "{{url}}",
            "sitekey": "{{sitekey}}",
            "timeout": "{{timeout}}",
            "action": "{{action}}",
            "nested": { "drop": "{{cdata}}", "keep": "v {{timeout}}" },
            "list": ["{{timeout}}", "{{apiKey}}"]
        })
        .to_string();
        template.headers = vec![
            key_value("Authorization", "Bearer {{apiKey}}"),
            key_value("Host", "evil.example.com"),
            key_value("Connection", "close"),
            key_value("X-Echo", "{{baseUrl}}"),
        ];
        template.query = vec![
            key_value("id", "{{taskId}}"),
            key_value("a", "{{action}}"),
            key_value("q", "{{url}}"),
        ];
        template.body_type = TaskCaptchaBodyType::Json;
        let rendered = build_rendered_request(&template, &variables).expect("render");
        assert!(rendered.headers.get("host").is_none());
        assert!(rendered.headers.get("connection").is_none());
        assert_eq!(
            rendered.headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some("Bearer sk-secret")
        );
        assert_eq!(
            rendered.headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        assert!(rendered.url.as_str().contains("id=task-1"));
        assert!(!rendered.url.as_str().contains("a="));
        assert!(rendered.url.as_str().contains("q=https%3A%2F%2Ftarget.example.com%2Fapp"));
        let body: Value = serde_json::from_slice(&rendered.body.expect("json body")).expect("json");
        assert_eq!(body["url"], "https://target.example.com/app");
        assert_eq!(body["sitekey"], "site-key");
        assert_eq!(body["timeout"], 60);
        assert!(body.get("action").is_none());
        assert!(body["nested"].get("drop").is_none());
        assert_eq!(body["nested"]["keep"], "v 60");
        assert_eq!(body["list"][0], 60);
        assert_eq!(body["list"][1], "sk-secret");

        let mut form = TaskCaptchaRequestTemplate {
            method: "POST".to_string(),
            url: "{{baseUrl}}/form".to_string(),
            headers: Vec::new(),
            query: Vec::new(),
            body_type: TaskCaptchaBodyType::Form,
            body: "url={{url}}&empty={{action}}&sitekey={{sitekey}}".to_string(),
        };
        let form_rendered = build_rendered_request(&form, &variables).expect("form render");
        assert_eq!(
            form_rendered.headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(
            String::from_utf8(form_rendered.body.expect("form body")).unwrap(),
            "url=https%3A%2F%2Ftarget.example.com%2Fapp&empty=&sitekey=site-key"
        );

        form.body_type = TaskCaptchaBodyType::Raw;
        form.body = "{\"key\":\"{{apiKey}}\"}".to_string();
        let raw = build_rendered_request(&form, &variables).expect("raw render");
        assert_eq!(
            String::from_utf8(raw.body.expect("raw body")).unwrap(),
            "{\"key\":\"sk-secret\"}"
        );
    }

    #[test]
    fn envelope_error_handles_codes_flags_status_and_redaction() {
        let secrets = KnownSecrets::from_options(&[Some("sk-leak")]);
        let parse = build_probe_parse();
        let paths = EnvelopePaths::from_probe(&parse);

        // Known code: the server's own description wins and keeps the code suffix.
        let error = envelope_error(
            StatusCode::UNAUTHORIZED,
            Some(&json!({
                "errorId": 1,
                "errorCode": "ERROR_KEY_DOES_NOT_EXIST",
                "errorDescription": "ignored"
            })),
            &paths,
            &secrets,
        )
        .expect("error");
        assert_eq!(error.code.as_deref(), Some("ERROR_KEY_DOES_NOT_EXIST"));
        assert_eq!(error.message, "ignored (ERROR_KEY_DOES_NOT_EXIST)");

        // Known code with a non-empty server description keeps that wording,
        // redacts secrets, and appends the code.
        let wrong_page = envelope_error(
            StatusCode::OK,
            Some(&json!({
                "errorId": 1,
                "errorCode": "ERROR_WRONG_PAGEURL",
                "errorDescription": "proxy rejected sk-leak for this page"
            })),
            &paths,
            &secrets,
        )
        .expect("known code with server description");
        assert_eq!(wrong_page.code.as_deref(), Some("ERROR_WRONG_PAGEURL"));
        assert_eq!(
            wrong_page.message,
            "proxy rejected *** for this page (ERROR_WRONG_PAGEURL)"
        );
        assert!(!wrong_page.message.contains("sk-leak"));

        // Known code falls back to the built-in description only when the
        // server description is missing or blank.
        let missing_description = envelope_error(
            StatusCode::OK,
            Some(&json!({
                "errorId": 1,
                "errorCode": "ERROR_WRONG_PAGEURL"
            })),
            &paths,
            &secrets,
        )
        .expect("known code without description");
        assert_eq!(
            missing_description.message,
            "invalid captcha page URL (ERROR_WRONG_PAGEURL)"
        );
        let blank_description = envelope_error(
            StatusCode::OK,
            Some(&json!({
                "errorId": 1,
                "errorCode": "ERROR_KEY_DOES_NOT_EXIST",
                "errorDescription": "   "
            })),
            &paths,
            &secrets,
        )
        .expect("known code with blank description");
        assert_eq!(
            blank_description.message,
            "API key does not exist, is disabled or expired (ERROR_KEY_DOES_NOT_EXIST)"
        );

        // Known code whose server description merely repeats the code must not
        // duplicate the `(<CODE>)` suffix.
        let echoed = envelope_error(
            StatusCode::OK,
            Some(&json!({
                "errorId": 1,
                "errorCode": "ERROR_WRONG_PAGEURL",
                "errorDescription": "ERROR_WRONG_PAGEURL"
            })),
            &paths,
            &secrets,
        )
        .expect("known code echoed as description");
        assert_eq!(echoed.message, "ERROR_WRONG_PAGEURL");
        assert_eq!(
            describe_error_code_with_secrets(
                "ERROR_WRONG_PAGEURL",
                Some("error_wrong_pageurl"),
                &secrets,
            ),
            "ERROR_WRONG_PAGEURL"
        );

        // Unknown codes keep passing through the scrubbed server description.
        let custom = envelope_error(
            StatusCode::OK,
            Some(&json!({
                "errorId": 1,
                "errorCode": "ERROR_CUSTOM",
                "errorDescription": "failed with sk-leak"
            })),
            &paths,
            &secrets,
        )
        .expect("custom error");
        assert_eq!(custom.code.as_deref(), Some("ERROR_CUSTOM"));
        assert_eq!(custom.message, "failed with *** (ERROR_CUSTOM)");
        assert!(!custom.message.contains("sk-leak"));

        let flag = envelope_error(
            StatusCode::OK,
            Some(&json!({ "errorId": 2 })),
            &paths,
            &secrets,
        )
        .expect("flag error");
        assert!(flag.code.is_none());
        assert!(flag.message.contains("rejected"));

        let http = envelope_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(&json!({})),
            &paths,
            &secrets,
        )
        .expect("http error");
        assert!(http.message.contains("HTTP 500"));

        let invalid = envelope_error(StatusCode::OK, None, &paths, &secrets).expect("invalid");
        assert!(invalid.message.contains("invalid JSON"));

        let fallback_paths = EnvelopePaths {
            error_code_paths: &[],
            error_message_paths: &[],
            error_flag_paths: &[],
            success_flag_paths: &["$.success".to_string()],
            success_flag_values: &["ok".to_string()],
        };
        assert!(envelope_error(
            StatusCode::OK,
            Some(&json!({ "success": "OK" })),
            &fallback_paths,
            &secrets
        )
        .is_none());
        let rejected = envelope_error(
            StatusCode::OK,
            Some(&json!({ "success": "no" })),
            &fallback_paths,
            &secrets,
        )
        .expect("flag mismatch");
        assert!(rejected.message.contains("unsuccessful"));
        assert!(envelope_error(
            StatusCode::OK,
            Some(&json!({ "balance": 1 })),
            &fallback_paths,
            &secrets
        )
        .is_some());

        // Numeric zero / false are placeholders in success payloads, not error codes.
        for neutral in [
            json!({ "errorCode": 0, "solution": { "token": "tok-ok" } }),
            json!({ "errorCode": 0.0, "solution": { "token": "tok-ok" } }),
            json!({ "errorCode": false, "solution": { "token": "tok-ok" } }),
            json!({ "errorCode": null, "solution": { "token": "tok-ok" } }),
        ] {
            assert!(
                envelope_error(StatusCode::OK, Some(&neutral), &paths, &secrets).is_none(),
                "{neutral}"
            );
        }
        let rate_limit = envelope_error(
            StatusCode::OK,
            Some(&json!({ "errorCode": "ERROR_RATE_LIMIT" })),
            &paths,
            &secrets,
        )
        .expect("string error code");
        assert_eq!(rate_limit.code.as_deref(), Some("ERROR_RATE_LIMIT"));
        assert!(rate_limit.message.contains("ERROR_RATE_LIMIT"));
        let numeric = envelope_error(
            StatusCode::OK,
            Some(&json!({ "errorCode": 429 })),
            &paths,
            &secrets,
        )
        .expect("numeric error code");
        assert_eq!(numeric.code.as_deref(), Some("429"));
    }

    #[test]
    fn url_userinfo_is_removed_from_error_descriptions() {
        let text = "upstream http://user:pass@proxy.example.com:8080 failed http://host/path";
        assert_eq!(
            redact_description_url_userinfo(text),
            "upstream http://proxy.example.com:8080 failed http://host/path"
        );
    }

    // ---- HTTP execution through mock servers ----

    #[tokio::test]
    async fn sync_response_short_circuits_even_when_poll_is_enabled() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 0,
                    "solution": { "token": "sync-token" },
                    "user_agent": "UA-1"
                })
                .to_string(),
            )
        });
        let service = custom_service("svc-1", "Server A", &server.base_url);
        let settings = settings_with(vec![service]);
        let client = Client::new();
        let solution = solve_turnstile_with_services(
            &client,
            &[],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            "site-key",
            Some("managed"),
            Some("cdata-1"),
            no_cancel(),
            None,
        )
        .await
        .expect("solution");
        assert_eq!(solution.token, "sync-token");
        assert_eq!(solution.user_agent.as_deref(), Some("UA-1"));
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "poll must be skipped after sync result");
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/turnstile");
        let body = requests[0].json_body.as_ref().expect("json body");
        assert_eq!(body["url"], "https://target.example.com");
        assert_eq!(body["sitekey"], "site-key");
        assert_eq!(body["action"], "managed");
        assert_eq!(body["cdata"], "cdata-1");
        assert_eq!(body["timeout"], 30);
        assert!(body.get("proxy").is_none());
    }

    #[tokio::test]
    async fn submit_polls_until_ready_and_sends_query() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|index, _| match index {
            0 => (200, json!({ "errorId": 0, "taskId": "task-1" }).to_string()),
            1 => (200, json!({ "status": "processing" }).to_string()),
            _ => (
                200,
                json!({
                    "errorId": 0,
                    "status": "ready",
                    "solution": { "token": "polled-token" }
                })
                .to_string(),
            ),
        });
        let service = custom_service("svc-1", "Server A", &server.base_url);
        let settings = settings_with(vec![service]);
        let client = Client::new();
        let solution = solve_turnstile_with_services(
            &client,
            &[],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            "site-key",
            None,
            None,
            no_cancel(),
            None,
        )
        .await
        .expect("solution");
        assert_eq!(solution.token, "polled-token");
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[1].method, "GET");
        assert_eq!(requests[1].path, "/result?id=task-1");
        assert_eq!(requests[2].path, "/result?id=task-1");
    }

    #[tokio::test]
    async fn services_fall_back_in_order_and_preserve_error_codes() {
        let (_temp, paths) = test_paths();
        let failing = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 1,
                    "errorCode": "ERROR_ZERO_BALANCE",
                    "errorDescription": "no balance"
                })
                .to_string(),
            )
        });
        let succeeding = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 0,
                    "solution": { "token": "backup-token" }
                })
                .to_string(),
            )
        });
        let first = custom_service("svc-1", "Primary", &failing.base_url);
        let second = custom_service("svc-2", "Backup", &succeeding.base_url);
        let settings = settings_with(vec![first, second]);
        let client = Client::new();
        let solution = solve_turnstile_with_services(
            &client,
            &[],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            "site-key",
            None,
            None,
            no_cancel(),
            None,
        )
        .await
        .expect("fallback solution");
        assert_eq!(solution.token, "backup-token");
        assert_eq!(failing.requests.lock().unwrap().len(), 1);
        assert_eq!(succeeding.requests.lock().unwrap().len(), 1);

        // Both failing: aggregated message names both services and keeps codes.
        let other_failing = spawn_mock_server(|_, _| {
            (
                500,
                json!({
                    "errorId": 1,
                    "errorCode": "ERROR_TIMEOUT",
                    "errorDescription": "upstream timed out"
                })
                .to_string(),
            )
        });
        let mut only_failing = settings.clone();
        only_failing.services[1].base_url = other_failing.base_url.clone();
        let error = solve_turnstile_with_services(
            &client,
            &[],
            &paths,
            &only_failing,
            None,
            "https://target.example.com",
            "site-key",
            None,
            None,
            no_cancel(),
            None,
        )
        .await
        .expect_err("all failed");
        assert!(error.message.starts_with("All CF auto-solve services failed:"));
        assert!(error.message.contains("Primary:"));
        assert!(error.message.contains("ERROR_ZERO_BALANCE"));
        assert!(error.message.contains("Backup:"));
        assert!(error.message.contains("ERROR_TIMEOUT"));
        assert_eq!(error.code.as_deref(), Some("ERROR_TIMEOUT"));
    }

    #[tokio::test]
    async fn cf_clearance_uses_selected_action_and_parses_cookie() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|index, _| match index {
            0 => (200, json!({ "errorId": 0, "taskId": "cf-1" }).to_string()),
            _ => (
                200,
                json!({
                    "errorId": 0,
                    "status": "success",
                    "solution": {
                        "cf_clearance": {
                            "name": "__cf_bm",
                            "value": "clear-value",
                            "domain": ".example.com",
                            "path": "/app",
                            "httpOnly": true,
                            "secure": false
                        },
                        "user_agent": "UA-CF",
                        "proxy": "http://proxy:8080"
                    }
                })
                .to_string(),
            ),
        });
        let mut service = custom_service("svc-cf", "CF", &server.base_url);
        service.cf_clearance.enabled = true;
        service.cf_clearance.submit.url = "{{baseUrl}}/cf_clearance".to_string();
        service.cf_clearance.poll.interval_ms = 100;
        let settings = settings_with(vec![service]);
        let client = Client::new();
        let solution = solve_cf_clearance_with_services(
            &client,
            &[],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            no_cancel(),
            None,
        )
        .await
        .expect("cf solution");
        assert_eq!(solution.name, "__cf_bm");
        assert_eq!(solution.value, "clear-value");
        assert_eq!(solution.domain, ".example.com");
        assert_eq!(solution.path, "/app");
        assert!(solution.http_only);
        assert!(!solution.secure);
        assert_eq!(solution.user_agent.as_deref(), Some("UA-CF"));
        assert_eq!(solution.proxy.as_deref(), Some("http://proxy:8080"));
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests[0].path, "/cf_clearance");
        assert_eq!(requests[1].path, "/result?id=cf-1");
    }

    #[tokio::test]
    async fn cancellation_stops_polling_without_fallback() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|index, _| {
            if index == 0 {
                (200, json!({ "errorId": 0, "taskId": "task-cancel" }).to_string())
            } else {
                (
                    200,
                    json!({ "status": "processing" }).to_string(),
                )
            }
        });
        let mut service = custom_service("svc-1", "Primary", &server.base_url);
        service.turnstile.poll.interval_ms = 100;
        let backup = spawn_mock_server(|_, _| {
            (
                200,
                json!({ "errorId": 0, "solution": { "token": "must-not-run" } }).to_string(),
            )
        });
        let second = custom_service("svc-2", "Backup", &backup.base_url);
        let settings = settings_with(vec![service, second]);
        let cancel = make_cancel();
        let flag = cancel.flag.clone();
        let notify = cancel.notify.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            flag.store(true, Ordering::SeqCst);
            notify.notify_waiters();
        });
        let client = Client::new();
        let error = solve_turnstile_with_services(
            &client,
            &[],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            "site-key",
            None,
            None,
            Some(cancel),
            None,
        )
        .await
        .expect_err("cancelled");
        assert_eq!(error.message, "The task was stopped");
        assert!(backup.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn self_loop_gateway_target_is_rejected_without_sending() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({ "errorId": 0, "solution": { "token": "should-not-happen" } }).to_string(),
            )
        });
        let service = custom_service("svc-1", "Loop", &server.base_url);
        let settings = settings_with(vec![service]);
        let client = Client::new();
        let error = solve_turnstile_with_services(
            &client,
            &[server.address],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            "site-key",
            None,
            None,
            no_cancel(),
            None,
        )
        .await
        .expect_err("self loop must fail");
        assert!(error.message.contains("local proxy gateway"));
        assert!(server.requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn api_key_and_proxy_password_are_redacted_from_errors() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 1,
                    "errorCode": "ERROR_CUSTOM",
                    "errorDescription": "bad key sk-secret-value proxy pass p@ssword"
                })
                .to_string(),
            )
        });
        let mut service = custom_service_template();
        service.id = "svc-1".to_string();
        service.name = "Custom".to_string();
        service.base_url = server.base_url.clone();
        service.turnstile.submit.headers = vec![TaskCaptchaKeyValue {
            name: "Authorization".to_string(),
            value: "Bearer {{apiKey}}".to_string(),
        }];
        let sealed = crate::plugins::tasks::crypto::seal_bytes(&paths, b"sk-secret-value")
            .expect("seal api key");
        service.api_key_enc = sealed;
        let settings = settings_with(vec![service]);
        let client = Client::new();
        let error = solve_turnstile_with_services(
            &client,
            &[],
            &paths,
            &settings,
            Some("http://proxyuser:p%40ssword@proxy.example.com:8080"),
            "https://target.example.com",
            "site-key",
            None,
            None,
            no_cancel(),
            None,
        )
        .await
        .expect_err("error");
        assert!(!error.message.contains("sk-secret-value"), "{}", error.message);
        assert!(!error.message.contains("p@ssword"), "{}", error.message);
        assert!(!error.message.contains("p%40ssword"), "{}", error.message);
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(
            requests[0].authorization.as_deref(),
            Some("Bearer sk-secret-value")
        );
    }

    #[tokio::test]
    async fn test_service_skips_probe_and_reads_balance() {
        let (_temp, paths) = test_paths();
        let server = spawn_mock_server(|_, _| {
            (
                200,
                json!({
                    "errorId": 0,
                    "balance": 12.5,
                    "quota_total": "100",
                    "quota_used": 7,
                    "dailyLimit": 50,
                    "daily_used": 3.5
                })
                .to_string(),
            )
        });
        let client = Client::new();

        let mut skipped = custom_service("svc-skip", "No Probe", &server.base_url);
        skipped.probe.enabled = false;
        let response = test_service(&client, &[], &paths, &skipped, None).await;
        assert!(response.ok);
        assert!(response.probe_skipped);
        assert_eq!(response.service_id.as_deref(), Some("svc-skip"));
        assert!(server.requests.lock().unwrap().is_empty());

        let mut probed = custom_service("svc-probe", "Probe", &server.base_url);
        probed.probe.enabled = true;
        probed.probe.request.url = "{{baseUrl}}/balance".to_string();
        probed.probe.request.method = "GET".to_string();
        probed.probe.request.body_type = TaskCaptchaBodyType::None;
        probed.probe.request.body = String::new();
        let response = test_service(&client, &[], &paths, &probed, None).await;
        assert!(response.ok, "{:?}", response.message);
        assert!(!response.probe_skipped);
        let balance = response.balance.expect("balance");
        assert_eq!(balance.balance, Some(12.5));
        assert_eq!(balance.quota_total, Some(100.0));
        assert_eq!(balance.quota_used, Some(7.0));
        assert_eq!(balance.daily_limit, Some(50.0));
        assert_eq!(balance.daily_used, Some(3.5));
        assert_eq!(server.requests.lock().unwrap()[0].path, "/balance");
    }
    #[tokio::test]
    async fn flaresolverr_preset_solves_cf_clearance_with_and_without_proxy() {
        let (_temp, paths) = test_paths();
        let client = Client::new();
        let success_body = json!({
            "status": "ok",
            "solution": {
                "cookies": [
                    { "name": "other", "value": "x" },
                    {
                        "name": "cf_clearance",
                        "value": "cf-val-1",
                        "domain": ".example.com",
                        "path": "/",
                        "httpOnly": true,
                        "secure": true
                    }
                ],
                "userAgent": "Mozilla/5.0 Test"
            }
        })
        .to_string();
        let server = spawn_mock_server(move |_, request| {
            if request.path == "/health" {
                (200, json!({ "status": "ok" }).to_string())
            } else {
                (200, success_body.clone())
            }
        });
        let mut service = flaresolverr_service_preset();
        service.id = "flare-1".to_string();
        service.base_url = server.base_url.clone();
        crate::plugins::tasks::store::validate_captcha_service(&service)
            .expect("FlareSolverr preset must be valid");
        assert_eq!(service.name, "FlareSolverr（自部署）");
        assert_eq!(service.preset, TaskCaptchaServicePreset::FlareSolverr);
        assert_eq!(service.base_url, server.base_url);
        assert!(!service.turnstile.enabled);
        assert!(service.cf_clearance.enabled);
        assert!(!service.cf_clearance.poll.enabled);
        assert!(service.probe.enabled);
        let settings = settings_with(vec![service.clone()]);

        let solution = solve_cf_clearance_with_services(
            &client,
            &[],
            &paths,
            &settings,
            None,
            "https://target.example.com",
            no_cancel(),
            None,
        )
        .await
        .expect("FlareSolverr cf_clearance solution");
        assert_eq!(solution.name, "cf_clearance");
        assert_eq!(solution.value, "cf-val-1");
        assert_eq!(solution.domain, ".example.com");
        assert_eq!(solution.path, "/");
        assert!(solution.http_only);
        assert!(solution.secure);
        assert_eq!(solution.user_agent.as_deref(), Some("Mozilla/5.0 Test"));

        let _ = solve_cf_clearance_with_services(
            &client,
            &[],
            &paths,
            &settings,
            Some("http://user:p%40ss@1.2.3.4:8080"),
            "https://target.example.com",
            no_cancel(),
            None,
        )
        .await
        .expect("FlareSolverr cf_clearance solution with auth proxy");
        let _ = solve_cf_clearance_with_services(
            &client,
            &[],
            &paths,
            &settings,
            Some("http://1.2.3.4:8080"),
            "https://target.example.com",
            no_cancel(),
            None,
        )
        .await
        .expect("FlareSolverr cf_clearance solution with proxy");

        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, "/v1");
        let no_proxy_body = requests[0].json_body.as_ref().expect("JSON body");
        assert_eq!(no_proxy_body["cmd"], "request.get");
        assert_eq!(no_proxy_body["url"], "https://target.example.com");
        assert_eq!(no_proxy_body["maxTimeout"], 60000);
        assert_eq!(no_proxy_body["maxTimeout"].as_u64(), Some(60000));
        assert_eq!(no_proxy_body["returnOnlyCookies"], true);
        assert!(no_proxy_body.get("proxy").is_none(), "{no_proxy_body}");

        let auth_proxy_body = requests[1].json_body.as_ref().expect("JSON body");
        assert_eq!(
            auth_proxy_body["proxy"],
            json!({
                "url": "http://1.2.3.4:8080",
                "username": "user",
                "password": "p@ss"
            })
        );

        let proxy_only_body = requests[2].json_body.as_ref().expect("JSON body");
        assert_eq!(
            proxy_only_body["proxy"],
            json!({ "url": "http://1.2.3.4:8080" })
        );

        let failing = spawn_mock_server(|_, _| {
            (
                200,
                json!({ "status": "error", "message": "Challenge not solved" }).to_string(),
            )
        });
        let mut failing_service = flaresolverr_service_preset();
        failing_service.base_url = failing.base_url.clone();
        let failing_settings = settings_with(vec![failing_service]);
        let error = solve_cf_clearance_with_services(
            &client,
            &[],
            &paths,
            &failing_settings,
            None,
            "https://target.example.com",
            no_cancel(),
            None,
        )
        .await
        .expect_err("error status must fail");
        assert!(error.message.contains("Challenge not solved"), "{}", error.message);

        let probe = test_service(&client, &[], &paths, &service, None).await;
        assert!(probe.ok, "{:?}", probe.message);
        assert!(!probe.probe_skipped);
        assert_eq!(probe.service_id.as_deref(), Some("flare-1"));
        assert_eq!(server.requests.lock().unwrap().last().unwrap().path, "/health");

        let failing_health = spawn_mock_server(|_, _| {
            (200, json!({ "status": "error" }).to_string())
        });
        let mut unhealthy_service = flaresolverr_service_preset();
        unhealthy_service.base_url = failing_health.base_url.clone();
        let probe = test_service(&client, &[], &paths, &unhealthy_service, None).await;
        assert!(!probe.ok);
        assert!(!probe.probe_skipped);
        assert_eq!(failing_health.requests.lock().unwrap()[0].path, "/health");
    }

    #[test]
    fn captcha_proxy_urls_upgrade_socks5_to_remote_dns() {
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy_url("SOCKS5://user:pass@proxy.example.com:1080"),
            "socks5h://user:pass@proxy.example.com:1080"
        );
        assert_eq!(
            normalize_proxy_url("socks5h://127.0.0.1:1080"),
            "socks5h://127.0.0.1:1080"
        );
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );
    }

    #[tokio::test]
    async fn captcha_connection_proxy_supports_every_selection_mode() {
        use crate::settings::proxy_pool::{save_proxy_profile, SaveProxyProfileInput};
        use crate::settings::store::{
            load_settings_from_sqlite_state, save_settings_to_sqlite_state,
        };

        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let save_profile = |name: &str, protocol: &str, enabled: bool| {
            save_proxy_profile(
                &db,
                SaveProxyProfileInput {
                    id: None,
                    name: name.to_string(),
                    protocol: protocol.to_string(),
                    host: "proxy.captcha.test".to_string(),
                    port: 8080,
                    username: None,
                    password: None,
                    enabled: Some(enabled),
                },
            )
            .expect("profile")
        };
        let http_profile = save_profile("HTTP", "http", true);
        let https_profile = save_profile("HTTPS", "https", true);
        let socks_profile = save_profile("SOCKS5", "socks5", true);
        let disabled_profile = save_profile("Disabled", "http", false);

        // Default app settings are "system" and follow_app_proxy defaults to true.
        assert_eq!(
            resolve_captcha_connection_proxy(&db, None).await.unwrap(),
            (ProxyMode::System, String::new())
        );
        assert_eq!(
            resolve_captcha_connection_proxy(&db, Some(&ProxySelection::inherit()))
                .await
                .unwrap(),
            (ProxyMode::System, String::new())
        );
        assert_eq!(
            resolve_captcha_connection_proxy(&db, Some(&ProxySelection::direct()))
                .await
                .unwrap(),
            (ProxyMode::Direct, String::new())
        );
        assert_eq!(
            resolve_captcha_connection_proxy(&db, Some(&ProxySelection::system()))
                .await
                .unwrap(),
            (ProxyMode::System, String::new())
        );

        // Profiles resolve HTTP, HTTPS and SOCKS5 endpoints without protocol limits.
        for (profile, expected_url) in [
            (&http_profile, "http://proxy.captcha.test:8080"),
            (&https_profile, "https://proxy.captcha.test:8080"),
            (&socks_profile, "socks5://proxy.captcha.test:8080"),
        ] {
            let selection = ProxySelection::profile(&profile.id);
            assert_eq!(
                resolve_captcha_connection_proxy(&db, Some(&selection))
                    .await
                    .unwrap(),
                (ProxyMode::Custom, expected_url.to_string())
            );
            build_captcha_http_client(&db, Some(&selection), 10)
                .await
                .expect("profile client builds");
        }

        // Disabled/missing profiles fail instead of silently connecting directly.
        let disabled_selection = ProxySelection::profile(&disabled_profile.id);
        let error = resolve_captcha_connection_proxy(&db, Some(&disabled_selection))
            .await
            .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
        let error = build_captcha_http_client(&db, Some(&disabled_selection), 10)
            .await
            .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
        let missing_selection = ProxySelection::profile("missing");
        let error = resolve_captcha_connection_proxy(&db, Some(&missing_selection))
            .await
            .unwrap_err();
        assert!(error.contains("not found"), "{error}");
        let error = build_captcha_http_client(&db, Some(&missing_selection), 10)
            .await
            .unwrap_err();
        assert!(error.contains("not found"), "{error}");

        // inherit follows follow_app_proxy and the global app proxy.
        let mut settings = load_settings_from_sqlite_state(&db).unwrap();
        settings.proxy_mode = "custom".to_string();
        settings.active_proxy_id = Some(http_profile.id.clone());
        save_settings_to_sqlite_state(&db, &settings).unwrap();
        assert_eq!(
            resolve_captcha_connection_proxy(&db, None).await.unwrap(),
            (ProxyMode::Custom, "http://proxy.captcha.test:8080".to_string())
        );
        let mut plugin_settings = crate::plugins::store::get_plugin_settings(&db).unwrap();
        plugin_settings.follow_app_proxy = false;
        crate::plugins::store::save_plugin_settings(&db, &plugin_settings).unwrap();
        assert_eq!(
            resolve_captcha_connection_proxy(&db, None).await.unwrap(),
            (ProxyMode::Direct, String::new())
        );
        // Explicit selections win over follow_app_proxy=false.
        assert_eq!(
            resolve_captcha_connection_proxy(
                &db,
                Some(&ProxySelection::profile(&http_profile.id))
            )
            .await
            .unwrap(),
            (ProxyMode::Custom, "http://proxy.captcha.test:8080".to_string())
        );
        build_captcha_http_client(&db, None, 10)
            .await
            .expect("direct client builds");
    }

    #[tokio::test]
    async fn captcha_http_client_uses_the_selected_connection_proxy() {
        use crate::settings::proxy_pool::{save_proxy_profile, SaveProxyProfileInput};

        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let proxy_server = spawn_mock_server(|_, _| {
            (
                200,
                json!({ "errorId": 0, "balance": 1.0 }).to_string(),
            )
        });
        let profile = save_proxy_profile(
            &db,
            SaveProxyProfileInput {
                id: None,
                name: "Local proxy".to_string(),
                protocol: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: proxy_server.address.port(),
                username: None,
                password: None,
                enabled: Some(true),
            },
        )
        .expect("proxy profile");
        let selection = ProxySelection::profile(&profile.id);
        let (client, _gateway_addrs) = build_captcha_http_client(&db, Some(&selection), 10)
            .await
            .expect("client");
        let response = client
            .get("http://captcha.invalid/balance")
            .send()
            .await
            .expect("request through connection proxy");
        assert!(response.status().is_success());
        let requests = proxy_server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].path.contains("captcha.invalid/balance"),
            "proxy must receive the absolute request URL: {}",
            requests[0].path
        );
    }

}
