//! Manual usage-template detection.
//!
//! Detection is only ever invoked by the explicit detect command; nothing in
//! the background pass calls it. Official hosts and local/loopback hosts never
//! trigger a network request.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::builtins::{
    self, ResolvedUsageTarget, TEMPLATE_NEWAPI_TOKEN, TEMPLATE_SUB2API,
};
use super::http::{
    truncate_utf8_bytes, KnownSecrets, UsageHttpClient, MAX_TEST_RAW_RESPONSE_BYTES,
};
use super::types::{ChannelQuotaItem, BuiltinUsageTemplateMeta};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DetectPreview {
    pub ok: bool,
    pub plan: Option<String>,
    pub items: Vec<ChannelQuotaItem>,
    pub error: Option<String>,
    pub raw_response: Option<String>,
    pub origin: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DetectUsageTemplateResult {
    pub matched: bool,
    pub template_id: Option<String>,
    /// Machine-readable reason: `official_host`, `local_host_skipped`,
    /// `no_api_key`, `invalid_base_url`, `probe_sub2api`, `probe_newapi`,
    /// `not_detected` or `client_error`.
    pub reason: String,
    pub template: Option<BuiltinUsageTemplateMeta>,
    pub base_url: Option<String>,
    pub origin: Option<String>,
    pub preview: Option<DetectPreview>,
}

impl DetectUsageTemplateResult {
    fn skipped(reason: &str, base_url: Option<String>) -> Self {
        Self {
            matched: false,
            template_id: None,
            reason: reason.to_string(),
            template: None,
            base_url,
            origin: None,
            preview: None,
        }
    }
}

fn host_is_local(host: &str) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_lowercase();
    if normalized == "localhost" || normalized.ends_with(".localhost") {
        return true;
    }
    let unbracketed = normalized
        .trim_start_matches('[')
        .trim_end_matches(']');
    match unbracketed.parse::<IpAddr>() {
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| {
                    v4.is_loopback() || v4.is_unspecified()
                })
        }
        Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
        Err(_) => false,
    }
}

fn looks_like_sub2api(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    ["mode", "isValid", "quota", "remaining", "balance", "rate_limits"]
        .iter()
        .any(|key| object.contains_key(*key))
}

fn looks_like_newapi_token(body: &Value) -> bool {
    let Some(object) = body.as_object() else {
        return false;
    };
    if let Some(data) = object.get("data").and_then(Value::as_object) {
        if ["unlimited_quota", "total_available", "total_used", "user_quota"]
            .iter()
            .any(|key| data.contains_key(*key))
        {
            return true;
        }
    }
    object
        .get("data")
        .is_some_and(Value::is_object)
        && object.get("code").is_some_and(Value::is_boolean)
}

fn preview_from_reply(
    template_id: &str,
    base_url: &str,
    api_key: &str,
    body: &Value,
    raw_body: &str,
    origin: &str,
    secrets: &KnownSecrets,
) -> Option<DetectPreview> {
    let target = ResolvedUsageTarget {
        base_url,
        api_key: Some(api_key),
        access_token: None,
        user_id: None,
    };
    let parsed = builtins::parse_reply(template_id, body, &target);
    let matched = parsed.is_ok()
        || match template_id {
            TEMPLATE_SUB2API => looks_like_sub2api(body),
            TEMPLATE_NEWAPI_TOKEN => looks_like_newapi_token(body),
            _ => false,
        };
    if !matched {
        return None;
    }
    let raw_response = Some(truncate_utf8_bytes(
        &secrets.redact_for_preview(raw_body),
        MAX_TEST_RAW_RESPONSE_BYTES,
    ));
    match parsed {
        Ok(parsed) => Some(DetectPreview {
            ok: true,
            plan: parsed.plan,
            items: parsed.items,
            error: None,
            raw_response,
            origin: Some(origin.to_string()),
        }),
        Err(error) => Some(DetectPreview {
            ok: false,
            plan: None,
            items: Vec::new(),
            error: Some(secrets.redact(&error.message)),
            raw_response,
            origin: Some(origin.to_string()),
        }),
    }
}

async fn try_probe(
    client: &UsageHttpClient,
    base_url: &str,
    api_key: &str,
    template_id: &str,
    secrets: &KnownSecrets,
) -> Option<DetectPreview> {
    let target = ResolvedUsageTarget {
        base_url,
        api_key: Some(api_key),
        access_token: None,
        user_id: None,
    };
    let plan = builtins::build_request(template_id, &target).ok()?;
    let reply = client.send(&plan.spec, 10).await.ok()?;
    if !(200..=299).contains(&reply.status) {
        return None;
    }
    let body = reply.parse_json().ok()?;
    preview_from_reply(
        template_id,
        base_url,
        api_key,
        &body,
        &reply.body,
        &reply.origin,
        secrets,
    )
}

/// Probe relay templates (Sub2API first, then New API) against an external
/// origin. Exposed for tests; production callers go through
/// [`detect_usage_template_with_client`].
pub(crate) async fn probe_relay_templates(
    base_url: &str,
    api_key: &str,
    client: &UsageHttpClient,
) -> Option<(String, DetectPreview)> {
    let mut secrets = KnownSecrets::default();
    secrets.push(Some(api_key));
    if let Some(preview) =
        try_probe(client, base_url, api_key, TEMPLATE_SUB2API, &secrets).await
    {
        return Some((TEMPLATE_SUB2API.to_string(), preview));
    }
    if let Some(preview) =
        try_probe(client, base_url, api_key, TEMPLATE_NEWAPI_TOKEN, &secrets).await
    {
        return Some((TEMPLATE_NEWAPI_TOKEN.to_string(), preview));
    }
    None
}

/// Detect a usage template using an already-built hardened HTTP client.
pub async fn detect_usage_template_with_client(
    base_url: &str,
    api_key: Option<&str>,
    client: &UsageHttpClient,
) -> DetectUsageTemplateResult {
    let trimmed_base = base_url.trim().trim_end_matches('/');
    if trimmed_base.is_empty() {
        return DetectUsageTemplateResult::skipped("invalid_base_url", None);
    }
    let parsed = match reqwest::Url::parse(trimmed_base) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => parsed,
        _ => return DetectUsageTemplateResult::skipped("invalid_base_url", None),
    };
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim()
        .trim_end_matches('.')
        .to_lowercase();
    if host.is_empty() {
        return DetectUsageTemplateResult::skipped("invalid_base_url", None);
    }
    if host_is_local(&host) {
        return DetectUsageTemplateResult::skipped("local_host_skipped", Some(trimmed_base.to_string()));
    }
    if let Some(template_id) = builtins::template_for_base_url(trimmed_base) {
        let template = builtins::template_meta_by_id(&template_id);
        return DetectUsageTemplateResult {
            matched: true,
            template_id: Some(template_id),
            reason: "official_host".to_string(),
            template,
            base_url: Some(trimmed_base.to_string()),
            origin: Some(parsed.origin().ascii_serialization()),
            preview: None,
        };
    }
    let api_key = api_key.map(str::trim).filter(|value| !value.is_empty());
    let Some(api_key) = api_key else {
        return DetectUsageTemplateResult::skipped("no_api_key", Some(trimmed_base.to_string()));
    };
    match probe_relay_templates(trimmed_base, api_key, client).await {
        Some((template_id, preview)) => {
            let template = builtins::template_meta_by_id(&template_id);
            let origin = preview
                .origin
                .clone()
                .or_else(|| Some(parsed.origin().ascii_serialization()));
            DetectUsageTemplateResult {
                matched: true,
                template_id: Some(template_id.clone()),
                reason: format!("probe_{template_id}"),
                template,
                base_url: Some(trimmed_base.to_string()),
                origin,
                preview: Some(preview),
            }
        }
        None => DetectUsageTemplateResult {
            matched: false,
            template_id: None,
            reason: "not_detected".to_string(),
            template: None,
            base_url: Some(trimmed_base.to_string()),
            origin: Some(parsed.origin().ascii_serialization()),
            preview: None,
        },
    }
}

/// Detect a usage template.
///
/// `proxy_url` follows [`UsageHttpClient::from_proxy_hint`]: `None` uses
/// system/environment proxy discovery, `Some("")` forces direct, and a
/// non-empty URL selects that proxy.
pub async fn detect_usage_template(
    base_url: &str,
    api_key: Option<&str>,
    proxy_url: Option<&str>,
) -> DetectUsageTemplateResult {
    // Local and official hosts never need a client; skip building one so a
    // broken proxy configuration cannot turn a no-network check into an error.
    let parsed = reqwest::Url::parse(base_url.trim().trim_end_matches('/')).ok();
    let host = parsed
        .as_ref()
        .and_then(|url| url.host_str())
        .map(|host| host.trim().trim_end_matches('.').to_lowercase())
        .unwrap_or_default();
    if host.is_empty() {
        return DetectUsageTemplateResult::skipped("invalid_base_url", None);
    }
    if host_is_local(&host) {
        return DetectUsageTemplateResult::skipped(
            "local_host_skipped",
            Some(base_url.trim().trim_end_matches('/').to_string()),
        );
    }
    if let Some(template_id) = builtins::template_for_base_url(base_url.trim()) {
        let meta = builtins::template_meta_by_id(&template_id);
        return DetectUsageTemplateResult {
            matched: true,
            template_id: Some(template_id),
            reason: "official_host".to_string(),
            template: meta,
            base_url: Some(base_url.trim().trim_end_matches('/').to_string()),
            origin: parsed
                .as_ref()
                .map(|url| url.origin().ascii_serialization()),
            preview: None,
        };
    }
    let client = match UsageHttpClient::from_proxy_hint(proxy_url) {
        Ok(client) => client,
        Err(error) => {
            return DetectUsageTemplateResult {
                matched: false,
                template_id: None,
                reason: "client_error".to_string(),
                template: None,
                base_url: Some(base_url.trim().trim_end_matches('/').to_string()),
                origin: parsed
                    .as_ref()
                    .map(|url| url.origin().ascii_serialization()),
                preview: Some(DetectPreview {
                    ok: false,
                    plan: None,
                    items: Vec::new(),
                    error: Some(error),
                    raw_response: None,
                    origin: None,
                }),
            };
        }
    };
    detect_usage_template_with_client(base_url, api_key, &client).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn local_host_detection_covers_loopback_and_unspecified() {
        assert!(host_is_local("localhost"));
        assert!(host_is_local("app.localhost"));
        assert!(host_is_local("127.0.0.1"));
        assert!(host_is_local("127.2.3.4"));
        assert!(host_is_local("::1"));
        assert!(host_is_local("0.0.0.0"));
        assert!(host_is_local("::ffff:127.0.0.1"));
        assert!(host_is_local("[::ffff:127.0.0.1]"));
        assert!(host_is_local("::ffff:0.0.0.0"));
        assert!(!host_is_local("api.example.com"));
        assert!(!host_is_local("192.168.1.10"));
        assert!(!host_is_local("::ffff:8.8.8.8"));
    }

    #[tokio::test]
    async fn local_hosts_are_skipped_without_network() {
        for base in [
            "http://localhost:8787/v1",
            "http://127.0.0.1:8787/v1",
            "http://[::1]:8787/v1",
            "http://[::ffff:127.0.0.1]:8787/v1",
            "http://0.0.0.0:8787/v1",
        ] {
            let result = detect_usage_template(base, Some("sk-should-not-be-sent"), None).await;
            assert!(!result.matched, "{base}");
            assert_eq!(result.reason, "local_host_skipped", "{base}");
            assert!(result.preview.is_none());
        }
    }

    #[tokio::test]
    async fn official_hosts_skip_probing() {
        let result = detect_usage_template(
            "https://api.deepseek.com/v1",
            Some("sk-test"),
            None,
        )
        .await;
        assert!(result.matched);
        assert_eq!(result.template_id.as_deref(), Some("deepseek"));
        assert_eq!(result.reason, "official_host");
        assert!(result.preview.is_none());

        let result = detect_usage_template(
            "https://open.bigmodel.cn/api/coding/paas/v4",
            Some("sk-test"),
            None,
        )
        .await;
        assert_eq!(result.template_id.as_deref(), Some("glm_coding"));

        let result = detect_usage_template(
            "https://api.88api.ai/v1",
            Some("sk-test"),
            None,
        )
        .await;
        assert_eq!(result.template_id.as_deref(), Some("88api"));
    }

    #[tokio::test]
    async fn invalid_url_and_missing_key_do_not_probe() {
        let result = detect_usage_template("not a url", Some("sk"), None).await;
        assert_eq!(result.reason, "invalid_base_url");
        assert!(!result.matched);

        let result = detect_usage_template("https://unknown-relay.example.com/v1", None, None).await;
        assert_eq!(result.reason, "no_api_key");
        assert!(!result.matched);
    }

    async fn spawn_json_server(body: &'static str, status_line: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buffer = vec![0u8; 4096];
                    let _ = socket.read(&mut buffer).await;
                    let response = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn local_test_client() -> UsageHttpClient {
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("client");
        UsageHttpClient::with_client_and_gateway_addrs(client, Vec::new())
    }

    #[tokio::test]
    async fn probe_relay_prefers_sub2api_then_falls_back_to_newapi() {
        let sub2api_body = r#"{"mode":"unrestricted","isValid":true,"planName":"Wallet","remaining":7.25,"unit":"USD","balance":7.25}"#;
        let base = spawn_json_server(sub2api_body, "200 OK").await;
        let client = local_test_client();
        let (template_id, preview) =
            probe_relay_templates(&format!("{base}/v1"), "sk-secret-key", &client)
                .await
                .expect("matched");
        assert_eq!(template_id, "sub2api");
        assert!(preview.ok);
        assert_eq!(preview.items[0].remaining, Some(7.25));
        assert!(!preview.raw_response.as_deref().unwrap_or("").contains("sk-secret-key"));
    }

    #[tokio::test]
    async fn probe_relay_detects_newapi_unlimited_hint() {
        let body = r#"{"code":true,"message":"ok","data":{"unlimited_quota":true}}"#;
        let base = spawn_json_server(body, "200 OK").await;
        let client = local_test_client();
        let (template_id, preview) =
            probe_relay_templates(&format!("{base}/api"), "sk-secret-key", &client)
                .await
                .expect("matched");
        assert_eq!(template_id, "newapi_token");
        assert!(!preview.ok);
        assert!(preview
            .error
            .as_deref()
            .unwrap_or("")
            .contains("Allow querying user quota"));
    }

    #[tokio::test]
    async fn probe_relay_returns_none_for_unrelated_server() {
        let base = spawn_json_server(r#"{"hello":"world"}"#, "404 Not Found").await;
        let client = local_test_client();
        assert!(probe_relay_templates(&format!("{base}/v1"), "sk-test", &client)
            .await
            .is_none());
    }
}
