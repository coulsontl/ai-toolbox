//! Magpie-style Claude Code Auto mode compatibility helpers.
//!
//! Claude Code's Auto mode can ask the provider to review dangerous tool
//! calls via the `safeguards` extension and the
//! `anthropic-beta: dangerous-tool-use-*` header. Only Anthropic's native API
//! understands both. For third-party targets the extension must be stripped,
//! while Claude Code's client-side local classifier request needs extra room
//! and low reasoning effort so reasoning models do not spend the whole token
//! budget on hidden thinking.

use super::provider_kind::ProviderBodyCompat;
use super::super::header_preserving_client::PreservedHeader;
use super::super::providers::UpstreamProvider;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::{json, Value};

pub(in crate::coding::proxy_gateway::runtime) const DANGEROUS_TOOL_USE_BETA_PREFIX: &str =
    "dangerous-tool-use-";
pub(in crate::coding::proxy_gateway::runtime) const SAFEGUARD_TYPE_DANGEROUS_TOOL_USE: &str =
    "dangerous_tool_use";
pub(in crate::coding::proxy_gateway::runtime) const CLASSIFIER_REASONING_ROOM: u64 = 2048;

pub(in crate::coding::proxy_gateway::runtime) fn is_dangerous_tool_use_beta(token: &str) -> bool {
    token
        .trim()
        .to_ascii_lowercase()
        .starts_with(DANGEROUS_TOOL_USE_BETA_PREFIX)
}

/// Remove `dangerous-tool-use-*` tokens from every `anthropic-beta` header
/// while keeping other beta tokens. A header whose tokens are all removed is
/// dropped entirely.
pub(in crate::coding::proxy_gateway::runtime) fn strip_dangerous_tool_use_beta_from_headers(
    headers: &mut Vec<(String, String)>,
) {
    let mut retained = Vec::with_capacity(headers.len());
    for (name, value) in headers.drain(..) {
        if !name.eq_ignore_ascii_case("anthropic-beta") {
            retained.push((name, value));
            continue;
        }
        let kept_tokens = value
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty() && !is_dangerous_tool_use_beta(token))
            .collect::<Vec<_>>();
        if kept_tokens.is_empty() {
            continue;
        }
        retained.push((name, kept_tokens.join(", ")));
    }
    *headers = retained;
}

/// HeaderMap + preserved-header equivalent of
/// [`strip_dangerous_tool_use_beta_from_headers`].
pub(in crate::coding::proxy_gateway::runtime) fn strip_dangerous_tool_use_beta_from_header_map(
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) {
    let mut retained = Vec::with_capacity(preserved.len());
    for mut header in preserved.drain(..) {
        if !header.name.eq_ignore_ascii_case("anthropic-beta") {
            retained.push(header);
            continue;
        }
        let Ok(value) = header.value.to_str() else {
            retained.push(header);
            continue;
        };
        let kept_tokens = value
            .split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty() && !is_dangerous_tool_use_beta(token))
            .collect::<Vec<_>>();
        if kept_tokens.is_empty() {
            continue;
        }
        let Ok(value) = HeaderValue::from_str(&kept_tokens.join(", ")) else {
            retained.push(header);
            continue;
        };
        header.value = value;
        retained.push(header);
    }
    *preserved = retained;

    if let Ok(name) = HeaderName::from_bytes(b"anthropic-beta") {
        headers.remove(&name);
        for header in preserved
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("anthropic-beta"))
        {
            headers.append(name.clone(), header.value.clone());
        }
    }
}

/// Remove only `dangerous_tool_use` entries from the top-level `safeguards`
/// array. Unknown safeguard types are preserved; an empty array removes the
/// top-level key. Returns whether at least one entry was removed.
pub(in crate::coding::proxy_gateway::runtime) fn strip_dangerous_tool_use_safeguards(
    body: &mut Value,
) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let Some(Value::Array(safeguards)) = object.get_mut("safeguards") else {
        return false;
    };
    let before = safeguards.len();
    safeguards.retain(|entry| {
        entry.get("type").and_then(Value::as_str) != Some(SAFEGUARD_TYPE_DANGEROUS_TOOL_USE)
    });
    let removed = safeguards.len() != before;
    if removed && safeguards.is_empty() {
        object.remove("safeguards");
    }
    removed
}

fn strip_one_m_context_marker(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    if trimmed.len() >= 4
        && trimmed
            .get(trimmed.len() - 4..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("[1m]"))
    {
        trimmed[..trimmed.len() - 4].trim()
    } else {
        trimmed
    }
}

/// Whether the model id names a Claude model. Provider prefixes and the
/// Claude Code `[1m]` context marker are ignored.
pub(in crate::coding::proxy_gateway::runtime) fn is_claude_model_id(model_id: &str) -> bool {
    let stripped = strip_one_m_context_marker(model_id);
    let tail = stripped.rsplit('/').next().unwrap_or(stripped).trim();
    let normalized = tail.to_ascii_lowercase().replace(['.', '_'], "-");
    normalized.contains("claude")
}

/// Whether server-side `safeguards` / `anthropic-beta` extensions must be
/// stripped before sending to this target. Native Anthropic endpoints serving
/// Claude models keep them untouched.
pub(in crate::coding::proxy_gateway::runtime) fn should_strip_server_safeguards_for_target(
    provider: &UpstreamProvider,
    target_protocol: AiProtocol,
    upstream_model_id: &str,
) -> bool {
    if target_protocol != AiProtocol::AnthropicMessages {
        return true;
    }
    if provider.plugin_provider.is_some() {
        return true;
    }
    if ProviderBodyCompat::from_provider_meta(Some(&provider.meta), target_protocol).is_some() {
        return true;
    }
    !is_claude_model_id(upstream_model_id)
}

fn system_contains_classifier_marker(system: &Value) -> bool {
    fn text_has_marker(text: &str) -> bool {
        text.contains("<block>") || text.contains("<severity>")
    }
    match system {
        Value::String(text) => text_has_marker(text),
        Value::Array(blocks) => blocks.iter().any(|block| {
            block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(text_has_marker)
        }),
        _ => false,
    }
}

fn user_message_starts_with_transcript(content: &Value) -> bool {
    fn is_transcript(text: &str) -> bool {
        text.trim_start().starts_with("<transcript>")
    }
    match content {
        Value::String(text) => is_transcript(text),
        Value::Array(blocks) => blocks.iter().any(|block| {
            block.get("type").and_then(Value::as_str) == Some("text")
                && block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(is_transcript)
        }),
        _ => false,
    }
}

/// Detect Claude Code's client-side local auto-mode classifier request.
///
/// Its shape is deliberately narrow: no tools, a system prompt asking for
/// `<block>` / `<severity>`, and a user turn starting with `<transcript>`.
pub(in crate::coding::proxy_gateway::runtime) fn is_claude_local_classifier_request(
    body: &Value,
) -> bool {
    match body.get("tools") {
        None | Some(Value::Null) => {}
        Some(Value::Array(tools)) if tools.is_empty() => {}
        _ => return false,
    }
    let Some(system) = body.get("system") else {
        return false;
    };
    if !system_contains_classifier_marker(system) {
        return false;
    }
    body.get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                message.get("role").and_then(Value::as_str) == Some("user")
                    && message
                        .get("content")
                        .is_some_and(user_message_starts_with_transcript)
            })
        })
}

fn has_explicit_reasoning_control(object: &serde_json::Map<String, Value>) -> bool {
    if object.get("thinking").is_some_and(|value| !value.is_null()) {
        return true;
    }
    if object
        .get("reasoning_effort")
        .is_some_and(|value| !value.is_null())
    {
        return true;
    }
    object
        .get("output_config")
        .and_then(Value::as_object)
        .and_then(|output_config| output_config.get("effort"))
        .is_some_and(|value| !value.is_null())
}

/// Adapt a Claude Code local classifier request for non-Claude or
/// cross-protocol targets: give reasoning models at least 2048 extra tokens
/// and disable thinking before a cross-protocol conversion unless the caller
/// set an explicit reasoning control.
pub(in crate::coding::proxy_gateway::runtime) fn adapt_claude_local_classifier_body(
    body: &mut Value,
    target_protocol: AiProtocol,
    upstream_model_id: &str,
) -> bool {
    let eligible_target = target_protocol != AiProtocol::AnthropicMessages
        || !is_claude_model_id(upstream_model_id);
    if !eligible_target || !is_claude_local_classifier_request(body) {
        return false;
    }
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(max_tokens) = object.get("max_tokens").and_then(Value::as_u64) {
        if max_tokens > 0 && max_tokens < CLASSIFIER_REASONING_ROOM {
            object.insert(
                "max_tokens".to_string(),
                Value::from(max_tokens + CLASSIFIER_REASONING_ROOM),
            );
            changed = true;
        }
    }
    if target_protocol != AiProtocol::AnthropicMessages
        && !has_explicit_reasoning_control(object)
    {
        object.insert("thinking".to_string(), json!({"type": "disabled"}));
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::types::{GatewayCliKey, ProviderGatewayMeta};
    use crate::coding::proxy_gateway::runtime::providers::{
        ProviderAuthStrategy, UpstreamModelMapping,
    };

    fn provider(target_protocol: AiProtocol) -> UpstreamProvider {
        UpstreamProvider {
            cli_key: GatewayCliKey::Claude,
            id: "p1".to_string(),
            name: "Provider".to_string(),
            base_url: "https://api.example.com".to_string(),
            api_key: "key".to_string(),
            target_protocol,
            supports_websockets: None,
            auth_strategy: ProviderAuthStrategy::AnthropicApiKey,
            is_full_url: false,
            custom_path: None,
            sort_index: Some(0),
            meta: ProviderGatewayMeta::default(),
            model_mapping: UpstreamModelMapping::default(),
            plugin_provider: None,
        }
    }

    fn classifier_body() -> Value {
        json!({
            "model": "glm-4.5",
            "max_tokens": 64,
            "system": [
                {"type": "text", "text": "Return <block>yes</block> and <severity>high</severity>"}
            ],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "  <transcript>\nhello\n</transcript>"}]}
            ]
        })
    }

    #[test]
    fn beta_token_matching_is_case_insensitive() {
        assert!(is_dangerous_tool_use_beta("dangerous-tool-use-2025-01-01"));
        assert!(is_dangerous_tool_use_beta("  DANGEROUS-TOOL-USE-beta  "));
        assert!(!is_dangerous_tool_use_beta("prompt-caching-2024-07-31"));
    }

    #[test]
    fn strip_beta_headers_keeps_other_tokens_and_drops_empty_header() {
        let mut headers = vec![
            (
                "Anthropic-Beta".to_string(),
                "prompt-caching-2024-07-31, dangerous-tool-use-2025-01-01, interleaved-thinking-2025-05-14".to_string(),
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ];
        strip_dangerous_tool_use_beta_from_headers(&mut headers);
        assert_eq!(
            headers,
            vec![
                (
                    "Anthropic-Beta".to_string(),
                    "prompt-caching-2024-07-31, interleaved-thinking-2025-05-14".to_string()
                ),
                ("Content-Type".to_string(), "application/json".to_string())
            ]
        );

        let mut only_dangerous = vec![
            (
                "anthropic-beta".to_string(),
                "dangerous-tool-use-2025-01-01".to_string(),
            ),
            ("anthropic-version".to_string(), "2023-06-01".to_string()),
        ];
        strip_dangerous_tool_use_beta_from_headers(&mut only_dangerous);
        assert_eq!(
            only_dangerous,
            vec![("anthropic-version".to_string(), "2023-06-01".to_string())]
        );
    }

    #[test]
    fn strip_beta_header_map_matches_vec_helper() {
        let mut headers = HeaderMap::new();
        let mut preserved = Vec::new();
        let raw = HeaderValue::from_static(
            "dangerous-tool-use-2025-01-01, prompt-caching-2024-07-31",
        );
        headers.insert("anthropic-beta", raw.clone());
        preserved.push(PreservedHeader {
            name: "anthropic-beta".to_string(),
            value: raw,
        });
        let mut preserved_only = HeaderMap::new();
        preserved_only.append(
            "anthropic-beta",
            HeaderValue::from_static("dangerous-tool-use-2025-01-01"),
        );
        strip_dangerous_tool_use_beta_from_header_map(&mut headers, &mut preserved);
        assert_eq!(
            headers
                .get("anthropic-beta")
                .and_then(|value| value.to_str().ok()),
            Some("prompt-caching-2024-07-31")
        );
        assert_eq!(preserved.len(), 1);

        let mut empty_preserved = vec![PreservedHeader {
            name: "anthropic-beta".to_string(),
            value: HeaderValue::from_static("dangerous-tool-use-2025-01-01"),
        }];
        strip_dangerous_tool_use_beta_from_header_map(&mut preserved_only, &mut empty_preserved);
        assert!(!preserved_only.contains_key("anthropic-beta"));
        assert!(empty_preserved.is_empty());
    }

    #[test]
    fn strip_safeguards_keeps_unknown_types_and_removes_empty_key() {
        let mut body = json!({
            "safeguards": [
                {"type": "dangerous_tool_use"},
                {"type": "future_extension", "value": 1}
            ]
        });
        assert!(strip_dangerous_tool_use_safeguards(&mut body));
        assert_eq!(
            body["safeguards"],
            json!([{"type": "future_extension", "value": 1}])
        );

        let mut only = json!({"safeguards": [{"type": "dangerous_tool_use"}]});
        assert!(strip_dangerous_tool_use_safeguards(&mut only));
        assert!(only.get("safeguards").is_none());

        let mut no_match = json!({"safeguards": [{"type": "future_extension"}]});
        assert!(!strip_dangerous_tool_use_safeguards(&mut no_match));
    }

    #[test]
    fn should_strip_for_non_compatible_targets_only() {
        let native = provider(AiProtocol::AnthropicMessages);
        assert!(!should_strip_server_safeguards_for_target(
            &native,
            AiProtocol::AnthropicMessages,
            "claude-sonnet-4-5"
        ));
        assert!(!should_strip_server_safeguards_for_target(
            &native,
            AiProtocol::AnthropicMessages,
            "anthropic/claude-sonnet-4-5[1m]"
        ));
        assert!(should_strip_server_safeguards_for_target(
            &native,
            AiProtocol::AnthropicMessages,
            "glm-4.5"
        ));
        assert!(should_strip_server_safeguards_for_target(
            &native,
            AiProtocol::OpenAiChat,
            "claude-sonnet-4-5"
        ));

        let mut plugin = provider(AiProtocol::AnthropicMessages);
        plugin.plugin_provider = Some(crate::plugins::gateway_bridge::PluginProviderRef {
            plugin_spec: "copilot".to_string(),
            provider_id: "p1".to_string(),
            account_key: None,
            account_strategy: crate::plugins::gateway_bridge::PluginAccountStrategy::AutoRotate,
        });
        assert!(should_strip_server_safeguards_for_target(
            &plugin,
            AiProtocol::AnthropicMessages,
            "claude-sonnet-4-5"
        ));

        let mut bedrock = provider(AiProtocol::AnthropicMessages);
        bedrock.meta.provider_type = Some("bedrock".to_string());
        assert!(should_strip_server_safeguards_for_target(
            &bedrock,
            AiProtocol::AnthropicMessages,
            "claude-sonnet-4-5"
        ));
    }

    #[test]
    fn detects_local_classifier_shape_only() {
        let body = classifier_body();
        assert!(is_claude_local_classifier_request(&body));

        let mut with_tools = classifier_body();
        with_tools["tools"] = json!([{"name": "Bash"}]);
        assert!(!is_claude_local_classifier_request(&with_tools));

        let mut without_marker = classifier_body();
        without_marker["system"] = json!("You are helpful");
        assert!(!is_claude_local_classifier_request(&without_marker));

        let mut wrong_user = classifier_body();
        wrong_user["messages"] = json!([{"role": "user", "content": "normal question"}]);
        assert!(!is_claude_local_classifier_request(&wrong_user));
    }

    #[test]
    fn adapts_max_tokens_only_for_non_claude_or_cross_protocol() {
        let mut native_claude = classifier_body();
        assert!(!adapt_claude_local_classifier_body(
            &mut native_claude,
            AiProtocol::AnthropicMessages,
            "claude-sonnet-4-5"
        ));
        assert_eq!(native_claude["max_tokens"], json!(64));

        let mut non_claude = classifier_body();
        assert!(adapt_claude_local_classifier_body(
            &mut non_claude,
            AiProtocol::AnthropicMessages,
            "glm-4.5"
        ));
        assert_eq!(non_claude["max_tokens"], json!(64 + CLASSIFIER_REASONING_ROOM));

        let mut chat = classifier_body();
        assert!(adapt_claude_local_classifier_body(
            &mut chat,
            AiProtocol::OpenAiChat,
            "claude-sonnet-4-5"
        ));
        assert_eq!(chat["max_tokens"], json!(64 + CLASSIFIER_REASONING_ROOM));
        assert_eq!(chat["thinking"], json!({"type": "disabled"}));

        let mut already_large = classifier_body();
        already_large["max_tokens"] = json!(2048);
        assert!(!adapt_claude_local_classifier_body(
            &mut already_large,
            AiProtocol::AnthropicMessages,
            "glm-4.5"
        ));
        assert_eq!(already_large["max_tokens"], json!(2048));

        let mut ordinary = json!({
            "model": "glm-4.5",
            "max_tokens": 64,
            "system": "You are helpful",
            "messages": [{"role": "user", "content": "hi"}]
        });
        assert!(!adapt_claude_local_classifier_body(
            &mut ordinary,
            AiProtocol::OpenAiChat,
            "glm-4.5"
        ));
        assert_eq!(ordinary["max_tokens"], json!(64));
        assert!(ordinary.get("thinking").is_none());
    }

    #[test]
    fn explicit_reasoning_control_is_not_overridden() {
        let mut body = classifier_body();
        body["thinking"] = json!({"type": "enabled", "budget_tokens": 1024});
        assert!(adapt_claude_local_classifier_body(
            &mut body,
            AiProtocol::OpenAiResponses,
            "claude-sonnet-4-5"
        ));
        assert_eq!(body["max_tokens"], json!(64 + CLASSIFIER_REASONING_ROOM));
        assert_eq!(body["thinking"], json!({"type": "enabled", "budget_tokens": 1024}));
    }
}
