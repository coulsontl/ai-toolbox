//! Plugin provider model connectivity probes.
//!
//! The channels page can test a plugin provider without adding the channel to
//! any CLI. The probe resolves the provider row from the Bun host listing,
//! builds the same minimal non-streaming request shape the custom-channel
//! probe uses, and sends it through `gateway_bridge::send_via_plugin_host` so
//! the host injects the signed-in account's own credentials.
//!
//! The probe bypasses the proxy gateway on purpose: it does not run protocol
//! conversion, middleware hooks, usage accounting or request logging. It is a
//! single "can this model answer one tiny prompt" check against the same
//! transport the gateway would use.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::host::State;

use crate::coding::open_code::models_api::{
    build_connectivity_url, build_default_body, ConnectivityTestRequest,
};
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::plugins::gateway_bridge::{
    self, model_supports_chat, model_supports_embedding, model_supports_rerank,
    PluginAccountStrategy, PluginModelInfo, PluginProviderRef,
};
use crate::plugins::test_runs::{append_test_run, TestRunRecord, TestRunRequest, TestRunResponse};
use crate::plugins::PluginManagerState;

const DEFAULT_PROBE_PROMPT: &str = "Reply with OK.";
const DEFAULT_TIMEOUT_SECS: u64 = 30;
/// Deep enough to carry an upstream error JSON; longer replies are drained
/// and dropped because only the status code decides success.
const RESPONSE_BODY_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestPluginProviderModelInput {
    pub provider_id: String,
    /// Disambiguates plugins that expose the same provider id.
    #[serde(default)]
    pub plugin_spec: Option<String>,
    pub model_id: String,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderModelTestResult {
    pub model_id: String,
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Which wire probe fits one plugin model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeCapability {
    Chat,
    Embedding,
    Rerank,
}

/// Pick the probe shape for one model. An explicit `serves` declaration wins;
/// otherwise chat models keep their historical probe and pure retrieval models
/// fall back to their embedding / rerank capability.
fn probe_capability(model: &PluginModelInfo) -> Option<ProbeCapability> {
    match model.serves.trim().to_ascii_lowercase().as_str() {
        "embedding" => return Some(ProbeCapability::Embedding),
        "rerank" => return Some(ProbeCapability::Rerank),
        _ => {}
    }
    if model_supports_chat(model) {
        Some(ProbeCapability::Chat)
    } else if model_supports_rerank(model) {
        Some(ProbeCapability::Rerank)
    } else if model_supports_embedding(model) {
        Some(ProbeCapability::Embedding)
    } else {
        None
    }
}

/// Test one model of a plugin provider through its Bun host transport.
///
/// Invalid input (unknown provider/model, non-chat model) returns `Err`; a
/// failed probe is a successful call with `success: false`, matching the
/// custom-channel probe so batch tests can render each row independently.
pub async fn test_plugin_provider_model(
    manager: &PluginManagerState,
    input: TestPluginProviderModelInput,
) -> Result<PluginProviderModelTestResult, String> {
    let model_id = input.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err("Model id cannot be empty".to_string());
    }
    let provider_id = input.provider_id.trim().to_string();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let plugin_spec = input
        .plugin_spec
        .as_deref()
        .map(str::trim)
        .filter(|spec| !spec.is_empty());

    let rows = gateway_bridge::list_plugin_provider_rows(manager, false).await?;
    let row = gateway_bridge::find_plugin_provider_row(&rows, plugin_spec, &provider_id)?;
    let model = row
        .models
        .iter()
        .find(|model| model.id == model_id)
        .ok_or_else(|| {
            format!("Plugin provider '{provider_id}' does not offer model '{model_id}'")
        })?;
    let capability = probe_capability(model).ok_or_else(|| {
        format!("Model '{model_id}' does not declare chat, embedding or rerank capability")
    })?;

    let reference = PluginProviderRef {
        plugin_spec: row.spec.clone(),
        provider_id: row.id.clone(),
        account_key: None,
        account_strategy: PluginAccountStrategy::AutoRotate,
    };
    let account = gateway_bridge::select_plugin_account(manager, &reference);
    let endpoint = gateway_bridge::resolve_plugin_provider_endpoint_for_account(
        manager,
        plugin_spec,
        &provider_id,
        &model_id,
        AiProtocol::OpenAiChat,
        Some(account.as_str()),
    )
    .await?;
    // The vendor's own id travels upstream; the public id is only a label.
    let upstream_model_id = endpoint
        .upstream_model_id
        .clone()
        .unwrap_or_else(|| model_id.clone());

    let prompt = input
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|prompt| !prompt.is_empty())
        .unwrap_or(DEFAULT_PROBE_PROMPT)
        .to_string();
    let request = ConnectivityTestRequest {
        npm: endpoint.npm.clone(),
        api_format: None,
        provider_id: Some(endpoint.provider_id.clone()),
        base_url: endpoint.base_url.clone(),
        custom_path: None,
        // The host injects the account's credential; never build one here.
        api_key: None,
        reasoning_effort: None,
        headers: None,
        prompt,
        temperature: None,
        max_tokens: None,
        max_output_tokens: None,
        stream: Some(false),
        body: None,
        model_ids: vec![upstream_model_id.clone()],
        timeout_secs: input.timeout_secs,
        config_value_mode: None,
        vision_probe: false,
    };
    let (url, mut body) = build_probe_request_for_capability(
        capability,
        &request,
        &endpoint.base_url,
        &upstream_model_id,
    )?;
    let overlays = match crate::plugins::store::get_provider_request_overlays(
        manager.db(),
        &provider_id,
    ) {
        Ok(overlays) => overlays,
        Err(error) => {
            log::warn!(
                "Failed to load request overlays for plugin provider '{}': {error}",
                provider_id
            );
            crate::plugins::types::PluginProviderRequestOverlays::default()
        }
    };
    let mut headers = probe_headers(endpoint.target_protocol);
    apply_probe_request_overlays(
        &mut body,
        &mut headers,
        endpoint.target_protocol,
        &overlays,
    );
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|error| format!("Failed to encode the probe body: {error}"))?;
    let request_headers = header_map_value(&headers);
    let request_body = serde_json::to_string(&body).unwrap_or_else(|_| body.to_string());
    let timeout = Duration::from_secs(input.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1));

    let started = Instant::now();
    let outcome = tokio::time::timeout(timeout, async {
        let reply = gateway_bridge::send_via_plugin_host(
            manager,
            &reference,
            &endpoint.npm,
            &upstream_model_id,
            &url,
            "POST",
            &headers,
            &body_bytes,
            None,
            &account,
        )
        .await?;
        let status = reply.status;
        let headers = reply.headers;
        let body = read_limited_body(reply.body, RESPONSE_BODY_LIMIT).await?;
        Ok::<_, String>((status, headers, body))
    })
    .await;

    let latency_ms = started.elapsed().as_millis() as u64;
    let (status_code, error, response_headers, response_body) = match outcome {
        Ok(Ok((status, headers, body))) => {
            let body_text = String::from_utf8_lossy(&body).to_string();
            let headers = Some(header_map_value(&headers));
            if (200..300).contains(&status) {
                (Some(status), None, headers, Some(body_text))
            } else {
                (
                    Some(status),
                    Some(probe_error_message(status, &body)),
                    headers,
                    Some(body_text),
                )
            }
        }
        Ok(Err(message)) => (
            None,
            Some(format!("Plugin upstream request failed: {message}")),
            None,
            None,
        ),
        Err(_) => (
            None,
            Some(format!("The probe timed out after {}s", timeout.as_secs())),
            None,
            None,
        ),
    };

    let mut run = TestRunRecord::new(
        "plugin-provider",
        provider_id,
        model_id.clone(),
        TestRunRequest {
            method: "POST".to_string(),
            url,
            headers: Some(request_headers),
            body: Some(request_body),
        },
        TestRunResponse {
            status_code,
            headers: response_headers,
            body: response_body,
        },
    );
    run.target_name = Some(row.name.clone()).filter(|name| !name.is_empty());
    run.plugin_spec = Some(endpoint.plugin_spec.clone());
    run.upstream_model_id = Some(upstream_model_id).filter(|id| id != &model_id);
    run.account_key = Some(account).filter(|key| !key.is_empty());
    run.success = error.is_none();
    run.status_code = status_code;
    run.latency_ms = Some(latency_ms);
    run.error = error.clone();
    append_test_run(manager.paths(), run);

    Ok(PluginProviderModelTestResult {
        model_id,
        success: error.is_none(),
        status_code,
        latency_ms: Some(latency_ms),
        error,
    })
}

/// Flatten the probe's minimal headers into the JSON shape the trace stores.
fn header_map_value(headers: &HeaderMap) -> Value {
    let mut map = serde_json::Map::new();
    for (name, value) in headers {
        if let Ok(text) = value.to_str() {
            map.insert(name.as_str().to_string(), Value::String(text.to_string()));
        }
    }
    Value::Object(map)
}

/// Build the probe URL and body with the same helpers the custom-channel
/// probe uses, so both paths exercise one request shape per wire protocol.
fn build_probe_request(
    request: &ConnectivityTestRequest,
    model_id: &str,
) -> Result<(String, Value), String> {
    if request.npm.trim().is_empty() {
        return Err("The plugin provider does not declare an npm package".to_string());
    }
    // No API key in the URL: plugin credentials live in the host.
    let url = build_connectivity_url(&request.npm, &request.base_url, model_id, None, false, None);
    let body = build_default_body(request, model_id, None);
    Ok((url, body))
}

/// Build the minimal probe request for the model's capability.
fn build_probe_request_for_capability(
    capability: ProbeCapability,
    request: &ConnectivityTestRequest,
    base_url: &str,
    model_id: &str,
) -> Result<(String, Value), String> {
    match capability {
        ProbeCapability::Chat => build_probe_request(request, model_id),
        ProbeCapability::Embedding => {
            let url = build_plugin_serves_url(base_url, "/v1/embeddings")?;
            let body = json!({
                "model": model_id,
                "input": "ping",
            });
            Ok((url, body))
        }
        ProbeCapability::Rerank => {
            let url = build_plugin_serves_url(base_url, "/v1/rerank")?;
            let body = json!({
                "model": model_id,
                "query": "ping",
                "documents": ["ping"],
            });
            Ok((url, body))
        }
    }
}

/// A plugin provider's base URL is its final API root (for example `.../v1`),
/// so a default non-chat path's leading `/v1` version segment is dropped
/// before joining it, matching the gateway's `build_plugin_non_chat_url`.
fn plugin_relative_non_chat_path(path: &str) -> &str {
    if path == "/v1" {
        return "";
    }
    match path.strip_prefix("/v1") {
        Some(rest) if rest.starts_with('/') => rest,
        _ => path,
    }
}

fn build_plugin_serves_url(base_url: &str, default_path: &str) -> Result<String, String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() {
        return Err("Plugin provider base URL is empty".to_string());
    }
    let mut url = reqwest::Url::parse(trimmed)
        .map_err(|error| format!("Invalid plugin upstream base URL '{trimmed}': {error}"))?;
    let base_path = url.path().trim_end_matches('/').to_string();
    let relative_path = plugin_relative_non_chat_path(default_path);
    let already_ends_with_relative = relative_path.len() > 1
        && relative_path.starts_with('/')
        && base_path
            .to_ascii_lowercase()
            .ends_with(&relative_path.to_ascii_lowercase());
    if !already_ends_with_relative {
        let mut combined_path = String::with_capacity(base_path.len() + relative_path.len());
        combined_path.push_str(&base_path);
        combined_path.push_str(relative_path);
        if combined_path.is_empty() {
            combined_path.push('/');
        }
        if !combined_path.starts_with('/') {
            combined_path.insert(0, '/');
        }
        url.set_path(&combined_path);
    }
    Ok(url.to_string())
}

/// Minimal headers the plugin fetch needs. Credentials are added by the host;
/// `gateway_bridge::header_map_to_json` drops any auth header anyway.
fn probe_headers(protocol: AiProtocol) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    if protocol == AiProtocol::AnthropicMessages {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    headers
}

/// Apply a plugin provider channel's stored transform options, body overrides
/// and header overrides to a probe request before it reaches the Bun host, so
/// the probe exercises the same shaped request the gateway forwards.
fn apply_probe_request_overlays(
    body: &mut Value,
    headers: &mut HeaderMap,
    target_protocol: AiProtocol,
    overlays: &crate::plugins::types::PluginProviderRequestOverlays,
) {
    if !overlays.transform_options.is_empty() {
        crate::plugins::custom_channels::apply_custom_transform_options(
            &overlays.transform_options,
            target_protocol,
            body,
        );
    }
    if !overlays.body_overrides.is_empty() {
        crate::plugins::custom_channels::apply_custom_body_overrides(
            &overlays.body_overrides,
            body,
        );
    }
    if !overlays.header_overrides.is_empty() {
        let mut pairs: Vec<(String, String)> = headers
            .iter()
            .filter_map(|(name, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (name.as_str().to_string(), value.to_string()))
            })
            .collect();
        crate::plugins::custom_channels::apply_header_overrides_to_vec(
            &mut pairs,
            &overlays.header_overrides,
        );
        *headers = probe_header_map(&pairs);
    }
}

fn probe_header_map(pairs: &[(String, String)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) else {
            continue;
        };
        headers.insert(name, value);
    }
    headers
}

/// Drain a plugin reply stream up to `limit` bytes.
///
/// Reading stops at the cap; dropping the stream aborts the host transfer,
/// which is what the gateway does when it cancels a reply early.
async fn read_limited_body(
    mut stream: gateway_bridge::PluginGatewayBody,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while body.len() < limit {
        let Some(chunk) = stream.next().await else {
            break;
        };
        let chunk = chunk?;
        let remaining = limit - body.len();
        body.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }
    Ok(body)
}

fn probe_error_message(status: u16, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body).trim().to_string();
    if text.is_empty() {
        return format!("API error: {status}");
    }
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        if let Some(message) = extract_error_message(&value) {
            return format!("API error: {status}: {message}");
        }
    }
    let excerpt = text.chars().take(500).collect::<String>();
    format!("API error: {status}: {excerpt}")
}

fn extract_error_message(value: &Value) -> Option<String> {
    value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| value.get("message").and_then(Value::as_str))
        .or_else(|| value.pointer("/error").and_then(Value::as_str))
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(str::to_string)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_test_provider_model(
    manager: State<'_, PluginManagerState>,
    input: TestPluginProviderModelInput,
) -> Result<PluginProviderModelTestResult, String> {
    let manager = manager.inner().clone();
    test_plugin_provider_model(&manager, input).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn probe_request(npm: &str) -> ConnectivityTestRequest {
        ConnectivityTestRequest {
            npm: npm.to_string(),
            api_format: None,
            provider_id: Some("qoder".to_string()),
            base_url: "https://example.test/v1".to_string(),
            custom_path: None,
            api_key: None,
            reasoning_effort: None,
            headers: None,
            prompt: DEFAULT_PROBE_PROMPT.to_string(),
            temperature: None,
            max_tokens: None,
            max_output_tokens: None,
            stream: Some(false),
            body: None,
            model_ids: vec!["qwen3-coder".to_string()],
            timeout_secs: None,
            config_value_mode: None,
            vision_probe: false,
        }
    }

    #[test]
    fn builds_chat_probe_url_and_body() {
        let (url, body) =
            build_probe_request(&probe_request("@ai-sdk/openai-compatible"), "qwen3-coder")
                .expect("probe request");
        assert_eq!(url, "https://example.test/v1/chat/completions");
        assert_eq!(body["model"], "qwen3-coder");
        assert_eq!(body["messages"][0]["content"], DEFAULT_PROBE_PROMPT);
        assert_eq!(body["stream"], false);
        assert!(body.get("api_key").is_none());
    }

    #[test]
    fn builds_responses_probe_url_and_body() {
        let (url, body) =
            build_probe_request(&probe_request("@ai-sdk/openai"), "gpt-5").expect("probe request");
        assert_eq!(url, "https://example.test/v1/responses");
        assert_eq!(body["model"], "gpt-5");
        assert_eq!(body["stream"], false);
    }

    #[test]
    fn builds_anthropic_probe_url_and_body() {
        let (url, body) = build_probe_request(&probe_request("@ai-sdk/anthropic"), "claude-x")
            .expect("probe request");
        assert_eq!(url, "https://example.test/v1/messages");
        assert_eq!(body["model"], "claude-x");
        assert_eq!(body["stream"], false);
        assert!(body["max_tokens"].as_i64().unwrap_or(0) > 0);
    }

    #[test]
    fn builds_gemini_probe_url_without_key() {
        let (url, _) = build_probe_request(&probe_request("@ai-sdk/google"), "gemini-3-pro")
            .expect("probe request");
        assert_eq!(
            url,
            "https://example.test/v1/models/gemini-3-pro:generateContent"
        );
        assert!(!url.contains("key="));
    }

    #[test]
    fn rejects_a_provider_without_an_npm_package() {
        let error =
            build_probe_request(&probe_request(""), "model-x").expect_err("npm is required");
        assert!(error.contains("npm"));
    }

    #[test]
    fn probe_headers_only_add_anthropic_version_for_anthropic() {
        let anthropic = probe_headers(AiProtocol::AnthropicMessages);
        assert_eq!(anthropic.get("anthropic-version").unwrap(), "2023-06-01");
        let chat = probe_headers(AiProtocol::OpenAiChat);
        assert!(chat.get("anthropic-version").is_none());
        assert_eq!(chat.get(CONTENT_TYPE).unwrap(), "application/json");
    }

    #[test]
    fn probe_overlays_apply_transform_body_and_headers() {
        use crate::coding::proxy_gateway::types::{
            CustomBodyOverride, CustomHeaderOverride, CustomTransformOptions,
            ReasoningEffortMappingRule,
        };
        use crate::plugins::types::PluginProviderRequestOverlays;

        let mut body = json!({
            "model": "qwen3-coder",
            "messages": [{"role": "developer", "content": "be brief"}],
            "stop": "END",
            "reasoning_effort": "high"
        });
        let mut headers = probe_headers(AiProtocol::OpenAiChat);
        headers.insert("x-session-id", HeaderValue::from_static("abc"));
        let overlays = PluginProviderRequestOverlays {
            header_overrides: vec![
                CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "Content-Type".to_string(),
                    value: "application/vnd.custom+json".to_string(),
                    ..CustomHeaderOverride::default()
                },
                CustomHeaderOverride {
                    op: "rename".to_string(),
                    from: "x-session-id".to_string(),
                    to: "x-mapped-session".to_string(),
                    ..CustomHeaderOverride::default()
                },
            ],
            body_overrides: vec![CustomBodyOverride {
                op: "set".to_string(),
                path: "metadata.tier".to_string(),
                value: Some(json!("gold")),
                ..CustomBodyOverride::default()
            }],
            transform_options: CustomTransformOptions {
                force_array_stop: true,
                replace_developer_role_with_system: true,
                reasoning_effort_mapping: vec![ReasoningEffortMappingRule {
                    from: "high".to_string(),
                    to: "medium".to_string(),
                }],
                ..CustomTransformOptions::default()
            },
        };
        apply_probe_request_overlays(&mut body, &mut headers, AiProtocol::OpenAiChat, &overlays);
        assert_eq!(body["stop"], json!(["END"]));
        assert_eq!(body["metadata"]["tier"], json!("gold"));
        assert_eq!(body["reasoning_effort"], json!("medium"));
        assert_eq!(body["messages"][0]["role"], json!("system"));
        assert_eq!(
            headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/vnd.custom+json")
        );
        assert_eq!(
            headers
                .get("x-mapped-session")
                .and_then(|value| value.to_str().ok()),
            Some("abc")
        );
        assert!(headers.get("x-session-id").is_none());

        // Empty overlays leave the probe request untouched.
        let original = body.clone();
        let mut untouched_headers = probe_headers(AiProtocol::OpenAiChat);
        let original_content_type = untouched_headers.get(CONTENT_TYPE).unwrap().clone();
        apply_probe_request_overlays(
            &mut body,
            &mut untouched_headers,
            AiProtocol::OpenAiChat,
            &PluginProviderRequestOverlays::default(),
        );
        assert_eq!(body, original);
        assert_eq!(
            untouched_headers.get(CONTENT_TYPE),
            Some(&original_content_type)
        );
    }

    #[test]
    fn extracts_nested_error_messages() {
        let body = br#"{"error":{"message":"quota exceeded","type":"rate_limit"}}"#;
        assert_eq!(
            probe_error_message(429, body),
            "API error: 429: quota exceeded"
        );
        let flat = br#"{"message":"bad request"}"#;
        assert_eq!(
            probe_error_message(400, flat),
            "API error: 400: bad request"
        );
        assert_eq!(probe_error_message(500, b""), "API error: 500");
    }

    #[test]
    fn falls_back_to_a_plain_text_excerpt() {
        let message = probe_error_message(502, b"<html>Bad Gateway</html>");
        assert!(message.starts_with("API error: 502: "));
        assert!(message.contains("Bad Gateway"));
    }

    fn plugin_model_with(
        id: &str,
        serves: &str,
        outputs_said: bool,
        outputs: &[&str],
    ) -> PluginModelInfo {
        PluginModelInfo {
            id: id.to_string(),
            name: id.to_string(),
            serves: serves.to_string(),
            outputs: outputs.iter().map(|output| output.to_string()).collect(),
            outputs_said,
            ..PluginModelInfo::default()
        }
    }

    #[test]
    fn probe_capability_uses_serves_then_falls_back_to_model_capabilities() {
        assert_eq!(
            probe_capability(&plugin_model_with("chat", "", false, &[])),
            Some(ProbeCapability::Chat)
        );
        assert_eq!(
            probe_capability(&plugin_model_with("embed", "embedding", false, &[])),
            Some(ProbeCapability::Embedding)
        );
        assert_eq!(
            probe_capability(&plugin_model_with("rank", "rerank", false, &[])),
            Some(ProbeCapability::Rerank)
        );
        // A pure retrieval model that declared no text output probes embeddings.
        assert_eq!(
            probe_capability(&plugin_model_with("retrieval-1", "", true, &[])),
            Some(ProbeCapability::Embedding)
        );
        // An image-only model has no supported probe shape.
        assert_eq!(
            probe_capability(&plugin_model_with("image-1", "", true, &["image"])),
            None
        );
    }

    #[test]
    fn builds_embedding_probe_url_and_body_with_version_dedupe() {
        let request = probe_request("@ai-sdk/openai-compatible");
        let (url, body) = build_probe_request_for_capability(
            ProbeCapability::Embedding,
            &request,
            "https://example.test/v1",
            "vendor-embed",
        )
        .expect("embedding probe");
        // The plugin base URL is the final API root: an existing `/v1` is kept
        // once, never appended a second time.
        assert_eq!(url, "https://example.test/v1/embeddings");
        assert_eq!(
            body,
            json!({ "model": "vendor-embed", "input": "ping" })
        );

        let (url, _) = build_probe_request_for_capability(
            ProbeCapability::Embedding,
            &request,
            "https://example.test/api/v2/",
            "vendor-embed",
        )
        .expect("embedding probe");
        assert_eq!(url, "https://example.test/api/v2/embeddings");

        // The plugin base URL is the final API root even without a version.
        let (url, _) = build_probe_request_for_capability(
            ProbeCapability::Embedding,
            &request,
            "https://example.test",
            "vendor-embed",
        )
        .expect("embedding probe");
        assert_eq!(url, "https://example.test/embeddings");

        // A base URL that is already the endpoint is not appended twice.
        let (url, _) = build_probe_request_for_capability(
            ProbeCapability::Embedding,
            &request,
            "https://example.test/v1/embeddings",
            "vendor-embed",
        )
        .expect("embedding probe");
        assert_eq!(url, "https://example.test/v1/embeddings");
    }

    #[test]
    fn builds_rerank_probe_url_and_body_with_version_dedupe() {
        let request = probe_request("@ai-sdk/openai-compatible");
        let (url, body) = build_probe_request_for_capability(
            ProbeCapability::Rerank,
            &request,
            "https://example.test/v1",
            "vendor-rerank",
        )
        .expect("rerank probe");
        assert_eq!(url, "https://example.test/v1/rerank");
        assert_eq!(
            body,
            json!({
                "model": "vendor-rerank",
                "query": "ping",
                "documents": ["ping"]
            })
        );
    }

    #[test]
    fn embedding_probe_does_not_require_an_npm_package() {
        let request = probe_request("");
        let (url, body) = build_probe_request_for_capability(
            ProbeCapability::Embedding,
            &request,
            "https://example.test/v2",
            "vendor-embed",
        )
        .expect("embedding probe");
        assert_eq!(url, "https://example.test/v2/embeddings");
        assert_eq!(body["model"], "vendor-embed");
    }
}
