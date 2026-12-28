//! Hardened HTTP transport for usage queries.
//!
//! Every request built here:
//! - honors the application proxy settings (unless the caller forces direct),
//! - never follows redirects (`Policy::none()`),
//! - refuses to target the local proxy-gateway listener,
//! - streams the response with a hard 2 MiB ceiling,
//! - classifies failures as transient (retryable) or definitive,
//! - keeps URLs and credentials out of logs and error messages.

use std::net::SocketAddr;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::Policy;
use reqwest::Method;
use serde_json::Value;

use crate::coding::proxy_gateway::self_loop;
use crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state;
use crate::db::SqliteDbState;
use crate::http_client::{self, ProxyMode};
use crate::settings::proxy_pool::ProxySelection;

pub const MAX_USAGE_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TEST_RAW_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageError {
    pub transient: bool,
    pub message: String,
}

impl UsageError {
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            transient: true,
            message: message.into(),
        }
    }

    pub fn definitive(message: impl Into<String>) -> Self {
        Self {
            transient: false,
            message: message.into(),
        }
    }

    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = message.into();
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct KnownSecrets {
    values: Vec<String>,
}

impl KnownSecrets {
    pub fn from_options(candidates: &[Option<&str>]) -> Self {
        let mut secrets = Self::default();
        for candidate in candidates {
            secrets.push(*candidate);
        }
        secrets
    }

    pub fn push(&mut self, value: Option<&str>) {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return;
        };
        if !self.values.iter().any(|existing| existing == value) {
            self.values.push(value.to_string());
        }
    }

    pub fn extend(&mut self, other: &KnownSecrets) {
        for value in &other.values {
            if !self.values.contains(value) {
                self.values.push(value.clone());
            }
        }
    }

    /// Replace every exact occurrence of a known secret with `***`.
    pub fn redact(&self, text: &str) -> String {
        if self.values.is_empty() {
            return text.to_string();
        }
        let mut ordered: Vec<&String> = self.values.iter().collect();
        ordered.sort_by_key(|value| std::cmp::Reverse(value.len()));
        let mut redacted = text.to_string();
        for secret in ordered {
            if !secret.is_empty() {
                redacted = redacted.replace(secret.as_str(), "***");
            }
        }
        redacted
    }

    /// Redaction for raw response previews: known credentials plus the generic
    /// secret-shaped patterns used elsewhere in the plugin host, extended with
    /// credential field names like `access_token` / `apiKey`.
    pub fn redact_for_preview(&self, text: &str) -> String {
        static JSON_CREDENTIAL_PATTERN: std::sync::OnceLock<regex::Regex> =
            std::sync::OnceLock::new();
        let pattern = JSON_CREDENTIAL_PATTERN.get_or_init(|| {
            regex::Regex::new(
                r#"(?i)("(?:access[_-]?token|refresh[_-]?token|id[_-]?token|token|api[_-]?key|apikey|api-key|secret|password|authorization|key)"\s*:\s*")[^"]*(")"#,
            )
            .expect("valid credential redaction regex")
        });
        let redacted = self.redact(text);
        let redacted = crate::plugins::bun_host::redact_secrets(&redacted);
        pattern.replace_all(&redacted, "$1***$2").into_owned()
    }
}

pub fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    const SUFFIX: &str = "\n...[truncated]";
    if max_bytes <= SUFFIX.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_string();
    }
    let budget = max_bytes - SUFFIX.len();
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], SUFFIX)
}

fn normalize_proxy_url(proxy_url: &str) -> String {
    let trimmed = proxy_url.trim();
    let lower = trimmed.to_lowercase();
    let with_scheme = if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("socks5://")
        || lower.starts_with("socks5h://")
    {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    http_client::with_socks5_remote_dns(&with_scheme)
}

fn build_usage_http_client(proxy_mode: ProxyMode, proxy_url: &str) -> Result<reqwest::Client, String> {
    let mut builder = reqwest::Client::builder()
        .use_rustls_tls()
        .http1_title_case_headers()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate();
    match proxy_mode {
        ProxyMode::Direct => {
            builder = builder.no_proxy();
        }
        ProxyMode::Custom => {
            if proxy_url.trim().is_empty() {
                return Err("Custom proxy mode requires a proxy URL".to_string());
            }
            let normalized = normalize_proxy_url(proxy_url);
            let proxy = reqwest::Proxy::all(&normalized)
                .map_err(|error| format!("Invalid proxy URL: {}", error.without_url()))?;
            builder = builder.proxy(proxy);
        }
        ProxyMode::System => {}
    }
    builder
        .build()
        .map_err(|error| format!("Failed to create usage HTTP client: {}", error.without_url()))
}

#[derive(Clone)]
pub struct UsageHttpClient {
    client: reqwest::Client,
    gateway_addrs: Vec<SocketAddr>,
}

impl UsageHttpClient {
    /// Build a client from the application proxy settings and refuse requests
    /// aimed at the configured local proxy gateway.
    pub async fn from_db(db: &SqliteDbState) -> Result<Self, String> {
        Self::from_db_with_selection(db, None).await
    }

    /// Build a client honoring a channel-level proxy selection override.
    pub async fn from_db_with_selection(
        db: &SqliteDbState,
        selection: Option<&ProxySelection>,
    ) -> Result<Self, String> {
        let (proxy_mode, proxy_url) =
            http_client::resolve_proxy_selection(db, selection, None).await?;
        let client = build_usage_http_client(proxy_mode, &proxy_url)?;
        let gateway_addrs = load_settings_from_sqlite_state(db)
            .map(|settings| self_loop::gateway_addrs_from_status_and_settings(None, Some(&settings)))?;
        Ok(Self {
            client,
            gateway_addrs,
        })
    }

    /// Build a client from an explicit proxy hint.
    ///
    /// `None` keeps reqwest's system/environment proxy discovery, `Some("")`
    /// forces a direct connection, and a non-empty URL selects that proxy.
    pub fn from_proxy_hint(proxy_url: Option<&str>) -> Result<Self, String> {
        let (mode, url) = match proxy_url {
            None => (ProxyMode::System, ""),
            Some(value) if value.trim().is_empty() => (ProxyMode::Direct, ""),
            Some(value) => (ProxyMode::Custom, value),
        };
        let client = build_usage_http_client(mode, url)?;
        Ok(Self {
            client,
            gateway_addrs: Vec::new(),
        })
    }

    pub fn with_client_and_gateway_addrs(
        client: reqwest::Client,
        gateway_addrs: Vec<SocketAddr>,
    ) -> Self {
        Self {
            client,
            gateway_addrs,
        }
    }

    pub fn gateway_addrs(&self) -> &[SocketAddr] {
        &self.gateway_addrs
    }

    pub async fn send(
        &self,
        spec: &UsageRequestSpec,
        timeout_secs: u64,
    ) -> Result<HttpReply, UsageError> {
        let parsed_url = validate_usage_url(&spec.url, &self.gateway_addrs)?;
        let origin = parsed_url.origin().ascii_serialization();
        let method = Method::from_bytes(spec.method.as_bytes())
            .map_err(|_| UsageError::definitive("Invalid HTTP method for usage request"))?;
        let headers = build_headers(&spec.headers)?;
        let mut request = self
            .client
            .request(method, parsed_url)
            .headers(headers)
            .timeout(Duration::from_secs(super::types::clamp_timeout_secs(timeout_secs)));
        if let Some(body) = &spec.body {
            request = request.body(body.clone());
        }
        log::debug!(
            "channel usage request origin={} method={}",
            origin,
            spec.method
        );
        let response = request.send().await.map_err(|error| {
            if error.is_builder() {
                UsageError::definitive(format!(
                    "Failed to build usage request for {origin}: {}",
                    error.without_url()
                ))
            } else {
                UsageError::transient(format!(
                    "Usage request to {origin} failed: {}",
                    error.without_url()
                ))
            }
        })?;
        let status = response.status().as_u16();
        let mut response = response;
        let mut body: Vec<u8> = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len().saturating_add(chunk.len()) > MAX_USAGE_RESPONSE_BYTES {
                        return Err(UsageError::definitive(format!(
                            "Response from {origin} exceeds the 2 MiB limit"
                        )));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(error) => {
                    return Err(UsageError::transient(format!(
                        "Reading usage response from {origin} failed: {}",
                        error.without_url()
                    )));
                }
            }
        }
        log::debug!("channel usage response origin={} status={}", origin, status);
        Ok(HttpReply {
            status,
            body: String::from_utf8_lossy(&body).to_string(),
            origin,
        })
    }
}

#[derive(Clone, Debug)]
pub struct UsageRequestSpec {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl UsageRequestSpec {
    pub fn get(url: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Self {
            method: "GET".to_string(),
            url: url.into(),
            headers,
            body: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HttpReply {
    pub status: u16,
    pub body: String,
    pub origin: String,
}

impl HttpReply {
    pub fn ensure_success(&self) -> Result<(), UsageError> {
        if (200..=299).contains(&self.status) {
            return Ok(());
        }
        if self.status == 429 {
            return Err(UsageError::transient(format!(
                "HTTP 429 from {}",
                self.origin
            )));
        }
        let reason = match self.status {
            401 | 403 => "authentication rejected",
            _ => "request failed",
        };
        Err(UsageError::definitive(format!(
            "HTTP {} from {} ({})",
            self.status, self.origin, reason
        )))
    }

    pub fn parse_json(&self) -> Result<Value, UsageError> {
        serde_json::from_str::<Value>(&self.body).map_err(|_| {
            UsageError::definitive(format!("Invalid JSON response from {}", self.origin))
        })
    }
}

pub(crate) fn validate_usage_url(
    raw_url: &str,
    gateway_addrs: &[SocketAddr],
) -> Result<reqwest::Url, UsageError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(UsageError::definitive("Usage request URL is empty"));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| UsageError::definitive("Usage request URL is invalid"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(UsageError::definitive(
            "Usage request URL must start with http:// or https://",
        ));
    }
    if parsed.host_str().unwrap_or_default().trim().is_empty() {
        return Err(UsageError::definitive(
            "Usage request URL must include a host",
        ));
    }
    for &addr in gateway_addrs {
        self_loop::ensure_url_not_self_loopback(&parsed, addr)
            .map_err(|_| UsageError::definitive("Usage request URL targets the local proxy gateway"))?;
    }
    Ok(parsed)
}

fn build_headers(headers: &[(String, String)]) -> Result<HeaderMap, UsageError> {
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let header_name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| UsageError::definitive("Invalid header name for usage request"))?;
        let header_value = HeaderValue::from_str(value.trim())
            .map_err(|_| UsageError::definitive("Invalid header value for usage request"))?;
        map.insert(header_name, header_value);
    }
    Ok(map)
}

/// Extract the `scheme://host[:port]` origin of a URL, or an empty string.
pub fn url_origin(raw_url: &str) -> String {
    reqwest::Url::parse(raw_url.trim())
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default()
}

/// Host portion of a URL, lower-cased with a trailing dot removed.
pub fn url_host(raw_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw_url.trim()).ok()?;
    let host = parsed
        .host_str()?
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_lowercase();
    (!host.is_empty()).then_some(host)
}

pub fn is_https_url(raw_url: &str) -> bool {
    reqwest::Url::parse(raw_url.trim())
        .map(|url| url.scheme() == "https")
        .unwrap_or(false)
}

/// Match a host against a domain suffix using DNS label boundaries:
/// `api.example.com` matches `example.com`, but `example.com.evil.test` and
/// `notexample.com` do not.
pub fn host_matches_domain(host: &str, domain: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_lowercase();
    let domain = domain.trim().trim_start_matches('.').trim_end_matches('.').to_lowercase();
    if host.is_empty() || domain.is_empty() {
        return false;
    }
    host == domain || host.ends_with(&format!(".{domain}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_urls_upgrade_socks5_to_remote_dns() {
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

    #[test]
    fn host_matching_respects_label_boundaries() {
        assert!(host_matches_domain("api.deepseek.com", "api.deepseek.com"));
        assert!(host_matches_domain("eu.api.deepseek.com", "deepseek.com"));
        assert!(host_matches_domain("88api.ai", "88api.ai"));
        assert!(host_matches_domain("sub.88api.net", "88api.net"));
        assert!(!host_matches_domain("api.deepseek.com.evil.test", "api.deepseek.com"));
        assert!(!host_matches_domain("notdeepseek.com", "deepseek.com"));
        assert!(!host_matches_domain("evil88api.ai", "88api.ai"));
    }

    #[test]
    fn known_secrets_redacts_longest_first() {
        let mut secrets = KnownSecrets::default();
        secrets.push(Some("sk-abc"));
        secrets.push(Some("sk-abcdef"));
        let redacted = secrets.redact("token=sk-abcdef other=sk-abc");
        assert_eq!(redacted, "token=*** other=***");
    }

    #[test]
    fn known_secrets_preview_redacts_generic_keys() {
        let secrets = KnownSecrets::from_options(&[Some("sk-custom-secret")]);
        let redacted = secrets.redact_for_preview(
            r#"{"api_key":"sk-custom-secret","access_token":"plain-token-value"}"#,
        );
        assert!(!redacted.contains("sk-custom-secret"));
        assert!(!redacted.contains("plain-token-value"));
    }

    #[test]
    fn truncation_respects_utf8_and_byte_limit() {
        let text = "额度".repeat(10000);
        let truncated = truncate_utf8_bytes(&text, MAX_TEST_RAW_RESPONSE_BYTES);
        assert!(truncated.len() <= MAX_TEST_RAW_RESPONSE_BYTES);
        assert!(truncated.ends_with("[truncated]"));
        assert!(truncated.is_char_boundary(truncated.len()));
    }

    #[test]
    fn rejects_non_http_schemes() {
        let error = validate_usage_url("file:///etc/passwd", &[]).unwrap_err();
        assert!(!error.transient);
        let error = validate_usage_url("not a url", &[]).unwrap_err();
        assert!(!error.transient);
    }

    #[test]
    fn rejects_gateway_self_loop() {
        let addr: SocketAddr = "127.0.0.1:8317".parse().unwrap();
        let error = validate_usage_url("http://127.0.0.1:8317/v1/usage", &[addr]).unwrap_err();
        assert!(!error.transient);
        assert!(!error.message.contains("/v1/usage"));
        assert!(validate_usage_url("https://api.example.com/v1/usage", &[addr]).is_ok());
    }

    #[test]
    fn status_classification_marks_429_transient() {
        let reply = HttpReply {
            status: 429,
            body: String::new(),
            origin: "https://api.example.com".to_string(),
        };
        let error = reply.ensure_success().unwrap_err();
        assert!(error.transient);
        assert_eq!(error.message, "HTTP 429 from https://api.example.com");

        let reply = HttpReply {
            status: 401,
            body: String::new(),
            origin: "https://api.example.com".to_string(),
        };
        let error = reply.ensure_success().unwrap_err();
        assert!(!error.transient);
        assert!(!error.message.contains('?'));
    }

    #[test]
    fn url_origin_strips_path_and_query() {
        assert_eq!(
            url_origin("https://relay.example.com:8443/api/usage?key=secret"),
            "https://relay.example.com:8443"
        );
        assert_eq!(url_host("https://API.Example.com./x"), Some("api.example.com".to_string()));
    }

    #[tokio::test]
    async fn from_db_propagates_settings_load_failure() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        db.with_conn(|conn| {
            crate::db::helpers::db_put(
                conn,
                crate::db::schema::DbTable::ProxyGatewaySettings,
                "gateway",
                &serde_json::json!({"retryable_status_codes": "abc"}),
            )
        })
        .expect("seed invalid gateway settings");
        let error = UsageHttpClient::from_db(&db)
            .await
            .err()
            .expect("invalid gateway settings must fail client construction");
        assert!(!error.is_empty());
    }
}
