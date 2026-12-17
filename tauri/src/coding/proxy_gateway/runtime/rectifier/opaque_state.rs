//! Detection and rewriting of opaque-state rejections in Responses requests.
//!
//! These helpers recognize provider-specific "I cannot read this encrypted
//! state" errors (reasoning ciphers, foreign item ids, opaque compaction
//! items) and rebuild the request so a single rectified retry can succeed.

use super::super::compat::codex_remote_compaction;
use super::super::compat::codex_responses_compact::CodexResponsesCompactCompat;
use super::super::http_io::DebugHttpResponse;
use super::super::observations::RequestObservations;
use super::super::providers::UpstreamProvider;
use super::super::routes::GatewayRoute;
use super::super::upstream::{
    buffered_gateway_response, provider_config_identity, CapturedUpstreamRequest,
    GatewayForwardError,
};
use super::super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::model_health::GatewayFailureKind;
use crate::coding::proxy_gateway::privacy::PrivacyRequest;
use crate::coding::proxy_gateway::transformer::{strip_sse_field, AiProtocol};
use crate::coding::proxy_gateway::usage_parser::for_each_flattened_sse_field;
use serde_json::{json, Value};

/// The explicit 400 returned when this turn's only unreadable state is the
/// sub-agent task itself. The original upstream rejection is kept for the
/// request log so the provider's own wording is still diagnosable.
pub(in crate::coding::proxy_gateway::runtime) fn unreadable_agent_task_response(
    provider: &UpstreamProvider,
    route: &GatewayRoute,
    upstream_body_snapshot: &[u8],
    upstream_response_body: Option<Vec<u8>>,
    upstream_url: String,
    observations: RequestObservations,
    captured_request: CapturedUpstreamRequest,
) -> DebugHttpResponse {
    buffered_gateway_response(
        400,
        "Bad Request".to_string(),
        vec![("content-type".to_string(), "application/json".to_string())],
        json!({
            "error": {
                "type": "invalid_request_error",
                "code": UNREADABLE_AGENT_TASK_CODE,
                "message": UNREADABLE_AGENT_TASK_MESSAGE,
            }
        })
        .to_string()
        .into_bytes(),
        provider,
        route,
        upstream_body_snapshot.to_vec(),
        upstream_response_body,
        upstream_url,
        None,
        observations,
        captured_request,
    )
}

/// Whether this response is the Gateway's own terminal `unreadable`
/// `agent_message` answer rather than an upstream failure. It is a local
/// compatibility verdict: retrying or failing over cannot change it, and it
/// must not cool the provider.
pub(in crate::coding::proxy_gateway::runtime) fn is_unreadable_agent_task_response(
    response: &DebugHttpResponse,
) -> bool {
    response.status_code == 400
        && response.body_stream.is_none()
        && body_declares_unreadable_agent_task(&response.body)
}

pub(in crate::coding::proxy_gateway::runtime) fn body_declares_unreadable_agent_task(
    body: &[u8],
) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/code")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .is_some_and(|code| code == UNREADABLE_AGENT_TASK_CODE)
}

/// Rebuilds the terminal 400 from an attempt whose streaming reply failed the
/// first-chunk probe. The already-collected attempt metadata (model, attempt
/// counters, failover flag, observations) travels with the terminal so the
/// request detail explains who answered and what was sent.
pub(in crate::coding::proxy_gateway::runtime) fn unreadable_agent_task_terminal_from_stream(
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    mut response: DebugHttpResponse,
    upstream_response_body: Option<Vec<u8>>,
) -> DebugHttpResponse {
    let upstream_request_body = response.upstream_request_body.clone().unwrap_or_default();
    let upstream_url = response.upstream_url.clone().unwrap_or_default();
    let captured_request = CapturedUpstreamRequest {
        upstream_url_override: None,
        request_headers: response.upstream_request_headers.clone(),
        plugin_body: response.plugin_request_body.clone(),
        plugin_body_bytes: response.plugin_request_body_bytes,
        plugin_body_truncated: response.plugin_request_body_truncated,
        plugin_rewrote: false,
    };
    let mut terminal = unreadable_agent_task_response(
        provider,
        route,
        &upstream_request_body,
        upstream_response_body,
        upstream_url,
        std::mem::take(&mut response.observations),
        captured_request,
    );
    terminal.requested_model = response.requested_model;
    terminal.upstream_model_id = response.upstream_model_id;
    terminal.target_protocol = response.target_protocol;
    terminal.attempt_count = response.attempt_count;
    terminal.provider_attempt_count = response.provider_attempt_count;
    terminal.failover = response.failover;
    terminal.aux_task = response.aux_task;
    terminal.aux_route_source = response.aux_route_source;
    terminal.auxiliary = response.auxiliary;
    terminal.privacy_skip = response.privacy_skip;
    terminal
}

/// Re-applies the request's privacy mask to a rectifier-rebuilt body.
///
/// A rebuilt body can contain plaintext the masked snapshot never carried:
/// decoding this Gateway's compaction capsule restores the summary verbatim,
/// including values the policy replaced before the first attempt was sent.
/// The retry must pass through `privacy.prepare` again for the same reason the
/// first attempt did; failing here is a local request-schema failure, matching
/// the thinking-signature rectifier.
pub(in crate::coding::proxy_gateway::runtime) fn prepare_rectified_retry_body(
    privacy: Option<&PrivacyRequest>,
    provider_id: &str,
    rectified_body: Vec<u8>,
) -> Result<Vec<u8>, GatewayForwardError> {
    match privacy {
        Some(privacy) => privacy
            .prepare(&rectified_body, provider_id)
            .map_err(|message| {
                privacy.fail();
                GatewayForwardError::new(message, GatewayFailureKind::RequestSchema)
            }),
        None => Ok(rectified_body),
    }
}

/// Whether a rectifier retry was refused for the same opaque state again.
///
/// RECT-023 (cc-switch `forwarder.rs:1168-1190`): when this turn's own input is
/// a sub-agent task encrypted by another provider, the task is the only
/// unreadable state the retry could not repair. A second rejection proves the
/// task itself cannot be read, so the caller must answer with the explicit
/// terminal 400 instead of cooling the provider and failing over.
pub(in crate::coding::proxy_gateway::runtime) fn unreadable_agent_task_after_retry(
    provider: &UpstreamProvider,
    route: &GatewayRoute,
    upstream_body_snapshot: &[u8],
    retry_response: &DebugHttpResponse,
    upstream_url: &str,
    captured_request: &CapturedUpstreamRequest,
) -> Option<DebugHttpResponse> {
    if !current_input_is_encrypted_agent_task(upstream_body_snapshot) {
        return None;
    }
    let status_code = retry_response.status_code;
    let still_rejected =
        detect_responses_encrypted_content_error(status_code, &retry_response.body).is_some()
            || detect_success_envelope_opaque_error(&retry_response.body).is_some();
    if !still_rejected {
        return None;
    }
    Some(unreadable_agent_task_response(
        provider,
        route,
        upstream_body_snapshot,
        Some(retry_response.body.clone()),
        upstream_url.to_string(),
        retry_response.observations.clone(),
        captured_request.clone(),
    ))
}

pub(in crate::coding::proxy_gateway::runtime) fn should_filter_known_invalid_responses_ciphers(
    enabled: bool,
    target_protocol: AiProtocol,
    compact_compat: CodexResponsesCompactCompat,
) -> bool {
    enabled && target_protocol == AiProtocol::OpenAiResponses && !compact_compat.is_compact()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::coding::proxy_gateway::runtime) struct ResponsesEncryptedContentError {
    pub(in crate::coding::proxy_gateway::runtime) message: Option<String>,
    /// True when replayed reasoning items should be removed. Self-identified
    /// rejections always remove them; the third-party compaction-only fallback
    /// keeps this provider's own reasoning chain (cc-switch `reasoning: false`).
    pub(in crate::coding::proxy_gateway::runtime) strip_reasoning: bool,
    /// True when the upstream rejected every item id because it belongs to a
    /// different Azure resource, so the retry must strip all non-`item_reference`
    /// top-level `id` fields and `previous_response_id`. Prefix-only rejections
    /// (`invalid_id_prefix`, `Expected an ID that begins with`) keep the
    /// conversation reference and drop only the mismatched ids.
    pub(in crate::coding::proxy_gateway::runtime) strip_item_ids: bool,
    /// True only when the error indicates rejected encrypted reasoning/cipher
    /// state that should be cached in `InvalidResponsesCipherStore`.
    pub(in crate::coding::proxy_gateway::runtime) should_cache_cipher: bool,
    /// True for `array_above_max_length` on reasoning content. The detector runs
    /// on the error body alone, so callers must also confirm that the request
    /// actually carries plaintext reasoning before treating it as a rejection
    /// (same request-side gate as cc-switch `carries_plaintext_reasoning`).
    pub(in crate::coding::proxy_gateway::runtime) requires_plaintext_reasoning: bool,
    /// True when opaque compaction items must be replaced with readable text
    /// (or dropped when they carry no payload). Set for self-identified
    /// rejections that name compaction, and always for third-party Responses
    /// targets, whose upstreams may reject an item type they do not implement.
    pub(in crate::coding::proxy_gateway::runtime) replace_compaction: bool,
}

/// Fixed wording the ChatGPT backend uses when a function output carries an
/// encrypted fragment it cannot decode (HTTP 502). No other 502 is evidence
/// that the request's opaque state is at fault.
pub(in crate::coding::proxy_gateway::runtime) const ENCRYPTED_FUNCTION_OUTPUT_REJECTION: &str =
    "encrypted function output content could not be decrypted or decoded";

/// Error returned when the turn's own sub-agent task is encrypted by another
/// provider. Dropping it would leave the sub-agent with no task, so the retry
/// is refused explicitly instead of silently sending an empty conversation.
pub(in crate::coding::proxy_gateway::runtime) const UNREADABLE_AGENT_TASK_CODE: &str =
    "unreadable_encrypted_agent_task";
pub(in crate::coding::proxy_gateway::runtime) const UNREADABLE_AGENT_TASK_MESSAGE: &str = "The sub-agent task was encrypted by the main agent's provider and this provider cannot read it. Use a provider shared by the main and sub agents.";

pub(in crate::coding::proxy_gateway::runtime) fn detect_responses_encrypted_content_error(
    status_code: u16,
    body: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    if matches!(status_code, 500 | 502) {
        // A generic 5xx says the upstream failed, not that the replayed state
        // was rejected; only a self-identifying encrypted-state rejection
        // licenses a rectifier retry. Narrow, non-self-evident 4xx shapes
        // (`invalid-argument`, `invalid_id_prefix`, `array_above_max_length`,
        // prefix/id wording, third-party compaction fallback) never qualify.
        return detect_responses_self_evident_encrypted_state_error(body);
    }
    if !(400..500).contains(&status_code) {
        return None;
    }
    detect_responses_opaque_state_error_body(body)
}

/// Detection for HTTP 500 / 502 self-identifying encrypted-state rejections.
///
/// Only structured encrypted-content evidence (or the fixed function-output
/// wording) counts: a generic server error must never trigger the rectifier.
fn detect_responses_self_evident_encrypted_state_error(
    body: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    let parsed_body = serde_json::from_slice::<Value>(body).ok();
    let message = parsed_body
        .as_ref()
        .and_then(extract_error_message_from_value)
        .or_else(|| extract_error_message_from_body(body));
    let error_code = parsed_body
        .as_ref()
        .and_then(|value| string_at_error_or_top_level(value, "code"));
    let error_param = parsed_body
        .as_ref()
        .and_then(|value| string_at_error_or_top_level(value, "param"));
    let replace_compaction = message.as_deref().is_some_and(message_names_compaction);
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("invalid_encrypted_content"))
        || error_param.is_some_and(|param| param.eq_ignore_ascii_case("encrypted_content"))
    {
        return Some(ResponsesEncryptedContentError {
            message,
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: true,
            requires_plaintext_reasoning: false,
            replace_compaction,
        });
    }
    let message = message?;
    let lower = message.to_ascii_lowercase();
    if lower.contains(ENCRYPTED_FUNCTION_OUTPUT_REJECTION) {
        return Some(ResponsesEncryptedContentError {
            message: Some(message),
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: false,
            requires_plaintext_reasoning: false,
            replace_compaction,
        });
    }
    message_reports_unreadable_encrypted_state(&lower).then_some(ResponsesEncryptedContentError {
        message: Some(message),
        strip_reasoning: true,
        strip_item_ids: false,
        should_cache_cipher: true,
        requires_plaintext_reasoning: false,
        replace_compaction,
    })
}

pub(in crate::coding::proxy_gateway::runtime) fn detect_responses_opaque_state_error_body(
    body: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    let mut rejection = detect_responses_opaque_state_error_body_inner(body)?;
    // A rejection that names compaction means the opaque item itself is the
    // problem; replace it even on the official target. Third-party targets get
    // this set by their caller regardless (their upstream may not implement
    // the item type at all, without naming it).
    rejection.replace_compaction = rejection
        .message
        .as_deref()
        .is_some_and(message_names_compaction);
    Some(rejection)
}

/// Whether a rejection message names compaction state: either by the item
/// type or by the `cmp_` id official OpenAI uses when it cannot verify a
/// compaction item carried over from another provider (cc-switch
/// `34b2d9603`).
fn message_names_compaction(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("compaction") || lower.contains("item cmp_")
}

pub(in crate::coding::proxy_gateway::runtime) fn detect_responses_opaque_state_error_body_inner(
    body: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    let parsed_body = serde_json::from_slice::<Value>(body).ok();
    let message = parsed_body
        .as_ref()
        .and_then(extract_error_message_from_value)
        .or_else(|| extract_error_message_from_body(body));
    let error_code = parsed_body
        .as_ref()
        .and_then(|value| string_at_error_or_top_level(value, "code"));
    let error_param = parsed_body
        .as_ref()
        .and_then(|value| string_at_error_or_top_level(value, "param"));
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("invalid_encrypted_content")) {
        return Some(ResponsesEncryptedContentError {
            message,
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: true,
            requires_plaintext_reasoning: false,
            replace_compaction: false,
        });
    }
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("invalid-argument")) {
        // xAI Responses reports unreadable state as
        // {"code":"invalid-argument","error":"Could not decode the compaction
        // blob ..."} or "...provided encrypted_content...". A generic
        // invalid-argument is not evidence that the replayed state was
        // rejected, so the pinned wording is required (cc-switch
        // `is_coded_rejection`).
        let reported_unreadable = message.as_deref().is_some_and(|message| {
            let lower = message.to_ascii_lowercase();
            lower.contains("could not decode the compaction blob")
                || lower.contains("could not decrypt the provided encrypted_content")
        });
        if reported_unreadable {
            return Some(ResponsesEncryptedContentError {
                message,
                strip_reasoning: true,
                strip_item_ids: false,
                should_cache_cipher: false,
                requires_plaintext_reasoning: false,
                replace_compaction: false,
            });
        }
    }
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("invalid_id_prefix")) {
        // A prefix rejection names malformed ids, not resource ownership:
        // keep `previous_response_id` and drop only the ids whose prefix does
        // not match their item type.
        return Some(ResponsesEncryptedContentError {
            message,
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: false,
            requires_plaintext_reasoning: false,
            replace_compaction: false,
        });
    }
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("array_above_max_length")) {
        let targets_input = error_param
            .is_some_and(|param| param.to_ascii_lowercase().contains("input"))
            || message.as_deref().is_some_and(|msg| {
                let lower = msg.to_ascii_lowercase();
                lower.contains("input") || lower.contains("encrypted")
            });
        if targets_input {
            return Some(ResponsesEncryptedContentError {
                message,
                // The rejection is about reasoning.content, not about foreign
                // item ids: keep ids and `previous_response_id` so the retry
                // does not silently drop server-side conversation state.
                strip_reasoning: true,
                strip_item_ids: false,
                should_cache_cipher: false,
                requires_plaintext_reasoning: true,
                replace_compaction: false,
            });
        }
    }
    if error_param.is_some_and(|param| param.eq_ignore_ascii_case("encrypted_content")) {
        return Some(ResponsesEncryptedContentError {
            message,
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: true,
            requires_plaintext_reasoning: false,
            replace_compaction: false,
        });
    }

    let message = message?;
    let lower = message.to_ascii_lowercase();
    // Some relays echo the structured code in the message but omit the `code`
    // field (or send a generic `invalid_request_error`). Match the same shape
    // cc-switch uses so the original array rejection still triggers.
    if lower.contains("invalid 'input[")
        && lower.contains(".content': array too long")
        && lower.contains("maximum length 0")
    {
        return Some(ResponsesEncryptedContentError {
            message: Some(message),
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: false,
            requires_plaintext_reasoning: true,
            replace_compaction: false,
        });
    }
    if lower.contains("different azure openai resource")
        || (lower.contains("created under a different") && lower.contains("resource"))
    {
        return Some(ResponsesEncryptedContentError {
            message: Some(message),
            strip_reasoning: true,
            strip_item_ids: true,
            should_cache_cipher: true,
            requires_plaintext_reasoning: false,
            replace_compaction: false,
        });
    }
    if lower.contains("expected an id that begins with") {
        return Some(ResponsesEncryptedContentError {
            message: Some(message),
            strip_reasoning: true,
            strip_item_ids: false,
            should_cache_cipher: false,
            requires_plaintext_reasoning: false,
            replace_compaction: false,
        });
    }
    message_reports_unreadable_encrypted_state(&lower).then_some(ResponsesEncryptedContentError {
        message: Some(message),
        strip_reasoning: true,
        strip_item_ids: false,
        should_cache_cipher: true,
        requires_plaintext_reasoning: false,
        replace_compaction: false,
    })
}

/// Self-evident wording that the upstream could not read the encrypted
/// reasoning/compaction state carried by the request. Shared by the Responses
/// cipher detector and the Anthropic thinking-signature rectifier, because a
/// Responses->Anthropic bridge reports the same failure in Anthropic terms.
pub(in crate::coding::proxy_gateway::runtime) fn message_reports_unreadable_encrypted_state(
    lower: &str,
) -> bool {
    let mentions_encrypted_content = lower.contains("encrypted content")
        || lower.contains("encrypted_content")
        || lower.contains("encrypted reasoning")
        || lower.contains("encrypted function output content");
    let verification_failed = lower.contains("could not be verified");
    let decryption_failed = lower.contains("could not be decrypted");
    (mentions_encrypted_content && (verification_failed || decryption_failed))
        // Bedrock rejects ciphertext issued by another provider with the bare
        // wording "invalid encrypted reasoning" under a generic
        // `validation_error` code. LiteLLM wraps the same body inside its own
        // JSON message or as plain text ("litellm.BadRequestError:
        // BedrockException - {...}").
        || lower.contains("invalid encrypted reasoning")
        // Cross-account/cross-provider rejections phrase the same unreadable
        // state as "created for/under a different account/provider". Azure's
        // "different ... resource" wording is matched earlier by the caller.
        || (mentions_encrypted_content
            && (lower.contains("created for a different")
                || lower.contains("created under a different")))
        // OpenAI rejects state signed for another caller. The wording names
        // `encrypted_content`/`reasoning` but not a verification failure.
        || (lower.contains("was not issued to this caller")
            && (lower.contains("encrypted_content") || lower.contains("reasoning")))
        // `store:false` item lookup: the reasoning item was never persisted.
        || (lower.contains("not found")
            && lower.contains("items are not persisted when"))
}

/// Whether the final upstream body carries a `reasoning` item with a non-empty
/// `content` array. `array_above_max_length` on `input[N].content` is only
/// evidence that the upstream rejects plaintext reasoning when such an item is
/// actually present; the same generic error string can come from an unrelated
/// input field (cc-switch `carries_plaintext_reasoning`, same gate).
pub(in crate::coding::proxy_gateway::runtime) fn body_carries_plaintext_reasoning(
    body: &[u8],
) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    value
        .get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("reasoning")
                    && item
                        .get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|content| !content.is_empty())
            })
        })
}

/// Whether a Responses request replays opaque state an upstream may reject:
/// reasoning items, compaction envelopes, encrypted function-output or
/// agent-message fragments, or foreign per-item ids. Requests without any
/// opaque state stay on the unbuffered WebSocket path.
pub(in crate::coding::proxy_gateway::runtime) fn body_carries_opaque_state(
    body: &[u8],
) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    value
        .get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(item_carries_opaque_state))
}

fn item_carries_opaque_state(item: &Value) -> bool {
    let item_type = item
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if item_type == "reasoning" || is_compaction_item_type(item_type) {
        return true;
    }
    let has_encrypted_field = ["encrypted_content", "encrypted_function_args"]
        .iter()
        .any(|field| {
            item.get(*field)
                .and_then(Value::as_str)
                .is_some_and(|content| !content.trim().is_empty())
        });
    if has_encrypted_field {
        return true;
    }
    if matches!(
        item_type,
        "function_call_output" | "custom_tool_call_output"
    ) && item
        .get("output")
        .and_then(Value::as_array)
        .is_some_and(|parts| parts.iter().any(is_encrypted_content_part))
    {
        return true;
    }
    if item_type == "agent_message"
        && item
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|parts| parts.iter().any(is_encrypted_content_part))
    {
        return true;
    }
    item_type != "item_reference" && item.get("id").is_some()
}

/// Whether a detected opaque-state rejection may be repaired for this request.
///
/// `array_above_max_length` is a generic param-shaped error; only a request
/// that actually replays plaintext reasoning is evidence that the upstream is
/// rejecting that state. A missing request snapshot cannot satisfy the request
/// side of the check, so the retry is skipped rather than guessing.
pub(in crate::coding::proxy_gateway::runtime) fn opaque_state_retry_allows_request(
    rejection: &ResponsesEncryptedContentError,
    request_body: Option<&[u8]>,
) -> bool {
    !rejection.requires_plaintext_reasoning
        || request_body.is_some_and(body_carries_plaintext_reasoning)
}

pub(in crate::coding::proxy_gateway::runtime) fn detect_responses_opaque_state_error_in_sse(
    sse_bytes: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    let text = std::str::from_utf8(sse_bytes).ok()?;
    let check_payload = |raw: &str| -> Option<ResponsesEncryptedContentError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return None;
        }
        let value = serde_json::from_str::<Value>(trimmed).ok()?;
        let candidate = value
            .pointer("/response/error")
            .filter(|v| !v.is_null())
            .or_else(|| value.get("error").filter(|v| !v.is_null()))
            .unwrap_or(&value);
        let bytes = serde_json::to_vec(candidate).ok()?;
        detect_responses_opaque_state_error_body(&bytes)
    };

    let mut remaining = text.to_string();
    let mut saw_block = false;
    while let Some(block) =
        crate::coding::proxy_gateway::transformer::take_sse_block(&mut remaining)
    {
        saw_block = true;
        let data_lines: Vec<&str> = block
            .lines()
            .filter_map(|line| strip_sse_field(line.trim(), "data"))
            .collect();
        if !data_lines.is_empty() {
            if let Some(found) = check_payload(&data_lines.join("\n")) {
                return Some(found);
            }
        }
    }
    if !remaining.trim().is_empty() {
        let data_lines: Vec<&str> = remaining
            .lines()
            .filter_map(|line| strip_sse_field(line.trim(), "data"))
            .collect();
        if !data_lines.is_empty() {
            if let Some(found) = check_payload(&data_lines.join("\n")) {
                return Some(found);
            }
        }
        if !saw_block {
            let mut found = None;
            for_each_flattened_sse_field(&remaining, |_event_name, data| {
                if let Some(err) = check_payload(data) {
                    found = Some(err);
                    return true;
                }
                false
            });
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

/// A 2xx Responses body that is really a failure envelope.
///
/// `status: failed` (or `cancelled`) and an `error` object are the shapes
/// ChatGPT-compatible gateways use when they answered with 200 but could not
/// run the turn. Only the opaque-state subset is a rectifier candidate; other
/// envelopes keep their existing handling.
pub(in crate::coding::proxy_gateway::runtime) fn detect_success_envelope_opaque_error(
    body: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    let value = serde_json::from_slice::<Value>(body).ok()?;
    let response = value.get("response").unwrap_or(&value);
    let status = response.get("status").and_then(Value::as_str);
    let has_error = response.get("error").is_some_and(|error| !error.is_null());
    if !matches!(status, Some("failed" | "cancelled")) && !has_error {
        return None;
    }
    let error = response
        .get("error")
        .filter(|error| !error.is_null())
        .unwrap_or(response);
    let bytes = serde_json::to_vec(error).ok()?;
    detect_responses_opaque_state_error_body(&bytes)
}

pub(in crate::coding::proxy_gateway::runtime) fn string_at_error_or_top_level<'a>(
    value: &'a Value,
    field: &str,
) -> Option<&'a str> {
    value
        .get("error")
        .and_then(|error| error.get(field))
        .or_else(|| value.get(field))
        .and_then(Value::as_str)
}

#[cfg(test)]
pub(in crate::coding::proxy_gateway::runtime) fn should_rectify_responses_encrypted_content(
    status_code: u16,
    body: &[u8],
) -> bool {
    detect_responses_encrypted_content_error(status_code, body).is_some()
}

#[cfg(test)]
pub(in crate::coding::proxy_gateway::runtime) fn test_rectifier_rejection(
    strip_reasoning: bool,
    strip_item_ids: bool,
    replace_compaction: bool,
) -> ResponsesEncryptedContentError {
    ResponsesEncryptedContentError {
        message: None,
        strip_reasoning,
        strip_item_ids,
        should_cache_cipher: false,
        requires_plaintext_reasoning: false,
        replace_compaction,
    }
}

/// Replaces encrypted fragments nested in a function output with readable text.
pub(in crate::coding::proxy_gateway::runtime) const ENCRYPTED_PART_PLACEHOLDER: &str =
    "[encrypted content omitted]";

pub(in crate::coding::proxy_gateway::runtime) fn replace_encrypted_content_parts(
    parts: Option<&mut Vec<Value>>,
) -> bool {
    let Some(parts) = parts else {
        return false;
    };
    let mut replaced = false;
    for part in parts {
        let is_encrypted = part.get("type").and_then(Value::as_str) == Some("encrypted_content")
            && part
                .get("encrypted_content")
                .and_then(Value::as_str)
                .is_some_and(|content| !content.is_empty());
        if is_encrypted {
            *part = json!({
                "type": "input_text",
                "text": ENCRYPTED_PART_PLACEHOLDER,
            });
            replaced = true;
        }
    }
    replaced
}

/// The id prefix OpenAI's Responses backend expects for each known item type.
pub(in crate::coding::proxy_gateway::runtime) fn expected_responses_item_id_prefix(
    item_type: &str,
) -> Option<&'static str> {
    Some(match item_type {
        "message" => "msg_",
        "agent_message" => "amsg_",
        "reasoning" => "rs_",
        "function_call" => "fc_",
        "custom_tool_call" => "ctc_",
        "tool_search_call" => "tsc_",
        "web_search_call" => "ws_",
        _ => return None,
    })
}

/// Drops an id whose prefix does not match the item type (ids minted by a
/// converter or another provider). The id is optional on input; calls and
/// their outputs pair through `call_id`, so nothing else needs rewriting.
pub(in crate::coding::proxy_gateway::runtime) fn strip_mismatched_responses_item_id(
    item_obj: &mut serde_json::Map<String, Value>,
    item_type: &str,
) -> bool {
    let Some(prefix) = expected_responses_item_id_prefix(item_type) else {
        return false;
    };
    let Some(id) = item_obj.get("id") else {
        return false;
    };
    let mismatched = match id.as_str() {
        Some(id) => id.is_empty() || !id.starts_with(prefix),
        // A non-string id is not something the Responses backend can match.
        None => true,
    };
    mismatched && item_obj.remove("id").is_some()
}

/// Whether an input item type is one Codex replays as an opaque compaction
/// envelope. This is the shared recognition rule from
/// `compat::codex_remote_compaction`, so the send-before-capsule expansion and
/// the opaque-state rectifier can never recognize different item types.
pub(in crate::coding::proxy_gateway::runtime) fn is_compaction_item_type(item_type: &str) -> bool {
    codex_remote_compaction::is_compaction_item_type(item_type)
}

/// The last item is the turn's new input; Codex appends control items after it.
pub(in crate::coding::proxy_gateway::runtime) fn current_input_index(
    items: &[Value],
) -> Option<usize> {
    items.iter().rposition(|item| {
        !matches!(
            item.get("type").and_then(Value::as_str),
            Some("compaction_trigger" | "additional_tools")
        )
    })
}

pub(in crate::coding::proxy_gateway::runtime) fn is_encrypted_content_part(part: &Value) -> bool {
    part.get("type").and_then(Value::as_str) == Some("encrypted_content")
        && part
            .get("encrypted_content")
            .and_then(Value::as_str)
            .is_some_and(|content| !content.trim().is_empty())
}

/// Text to replay for a compaction item. Delegates to the shared helper so the
/// rectifier and the send-before expansion replay identical text.
pub(in crate::coding::proxy_gateway::runtime) fn compaction_item_replay_text(
    item: &Value,
) -> Option<String> {
    codex_remote_compaction::compaction_item_replay_text(item)
}

/// Whether the turn's own new input is a sub-agent task whose content is
/// encrypted by another provider. Replacing it would leave the sub-agent with
/// an empty task, so the retry cannot be repaired.
pub(in crate::coding::proxy_gateway::runtime) fn current_input_is_encrypted_agent_task(
    body: &[u8],
) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let Some(items) = value.get("input").and_then(Value::as_array) else {
        return false;
    };
    current_input_index(items).is_some_and(|index| {
        items.get(index).is_some_and(|item| {
            item.get("type").and_then(Value::as_str) == Some("agent_message")
                && item
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| parts.iter().any(is_encrypted_content_part))
        })
    })
}

/// Whether a replayed compaction item belongs to another provider or carries
/// no payload at all, i.e. this Gateway cannot decode it.
pub(in crate::coding::proxy_gateway::runtime) fn is_unrecognized_compaction_item(
    item: &Value,
) -> bool {
    is_compaction_item_type(item.get("type").and_then(Value::as_str).unwrap_or_default())
        && item
            .get("encrypted_content")
            .and_then(Value::as_str)
            .and_then(codex_remote_compaction::open_compaction_summary)
            .is_none()
}

pub(in crate::coding::proxy_gateway::runtime) fn request_has_unrecognized_compaction(
    body: &[u8],
) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    value
        .get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(is_unrecognized_compaction_item))
}

pub(in crate::coding::proxy_gateway::runtime) fn build_responses_encrypted_content_rectified_body(
    body: &[u8],
    rejection: &ResponsesEncryptedContentError,
) -> Result<Option<Vec<u8>>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let mut changed = false;
    if rejection.strip_item_ids {
        if let Some(obj) = value.as_object_mut() {
            changed |= obj.remove("previous_response_id").is_some();
        }
    }
    if let Some(input) = value.get_mut("input").and_then(Value::as_array_mut) {
        let current_input = current_input_index(input);
        let mut rectified = Vec::with_capacity(input.len());
        for (index, mut item) in std::mem::take(input).into_iter().enumerate() {
            let item_type = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            // Drop the whole reasoning item, not only the field named in the
            // error. Two upstream families reject different parts of the same
            // item (`array_above_max_length` on plaintext `content`, Responses
            // ciphers on `encrypted_content`), and a retry that keeps the item
            // can still be refused for its id or summary. cc-switch's
            // rectifier uses the same all-or-nothing rule, which also keeps
            // the replayed prefix stable across retries.
            if rejection.strip_reasoning && item_type == "reasoning" {
                changed = true;
                continue;
            }
            // A compaction item is the only carrier of the earlier
            // conversation. When the target cannot read its envelope, replay
            // it as text (our own capsule) or an explanatory note (a foreign
            // ciphertext); a payload-less marker has nothing to replay.
            if rejection.replace_compaction && is_compaction_item_type(&item_type) {
                changed = true;
                if let Some(text) = compaction_item_replay_text(&item) {
                    rectified.push(codex_remote_compaction::compaction_context_message(&text));
                }
                continue;
            }
            if let Some(item_obj) = item.as_object_mut() {
                let is_item_reference = item_type == "item_reference";
                let is_compaction = is_compaction_item_type(&item_type);
                let has_non_empty_encrypted_content = item_obj
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                // The compaction-only fallback deliberately keeps the
                // provider's own reasoning chain, including its ciphertext.
                if rejection.strip_reasoning && !is_compaction && has_non_empty_encrypted_content {
                    changed |= item_obj.remove("encrypted_content").is_some();
                }
                // These repairs belong to the same rejection family as
                // reasoning: only touch them when the caller asked to clear
                // replayed reasoning state. The compaction-only fallback keeps
                // the provider's own tool output and ids intact.
                if rejection.strip_reasoning {
                    changed |= item_obj.remove("encrypted_function_args").is_some();
                    if matches!(
                        item_type.as_str(),
                        "function_call_output" | "custom_tool_call_output"
                    ) {
                        changed |= replace_encrypted_content_parts(
                            item_obj.get_mut("output").and_then(Value::as_array_mut),
                        );
                    }
                    // The trailing agent_message is this turn's sub-agent task;
                    // replacing its ciphertext would erase the task. Older
                    // agent_messages are history and can be rewritten.
                    if item_type == "agent_message" && Some(index) != current_input {
                        changed |= replace_encrypted_content_parts(
                            item_obj.get_mut("content").and_then(Value::as_array_mut),
                        );
                    }
                }
                if !is_item_reference {
                    if rejection.strip_item_ids {
                        // Keep `call_id` intact so function_call / function_call_output pairing survives.
                        changed |= item_obj.remove("id").is_some();
                    } else if rejection.strip_reasoning {
                        changed |= strip_mismatched_responses_item_id(item_obj, &item_type);
                    }
                }
            }
            rectified.push(item);
        }
        *input = rectified;
    }
    if !changed {
        return Ok(None);
    }

    serde_json::to_vec(&value)
        .map(Some)
        .map_err(|error| GatewayForwardError {
            message: format!(
                "Failed to serialize Responses encrypted-content rectified body: {error}"
            ),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })
}

pub(in crate::coding::proxy_gateway::runtime) fn strip_known_invalid_responses_ciphers(
    context: &GatewayRuntimeContext,
    provider: &UpstreamProvider,
    body: &mut Vec<u8>,
) -> Result<usize, GatewayForwardError> {
    let provider_config_identity = provider_config_identity(provider);
    if !context
        .side_stores
        .has_known_invalid_responses_ciphers(provider_config_identity)
    {
        return Ok(0);
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(0);
    };
    let removed = context
        .side_stores
        .strip_known_invalid_responses_ciphers(provider_config_identity, &mut value);
    if removed == 0 {
        return Ok(0);
    }
    *body = serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!(
            "Failed to serialize Responses body after filtering known invalid encrypted content: {error}"
        ),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })?;
    Ok(removed)
}

/// Identifies "the same upstream, as the user has configured it".
///
/// Every volatile side-store memory that must be invalidated by a configuration
/// change keys on this: rewriting the base URL, rotating the API key, switching
/// the profile or the provider id all produce a different digest, so a stale

pub(in crate::coding::proxy_gateway::runtime) fn extract_error_message_from_body(
    body: &[u8],
) -> Option<String> {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        return extract_error_message_from_value(&value)
            .or_else(|| Some(value.to_string()))
            .filter(|message| !message.trim().is_empty());
    }

    std::str::from_utf8(body)
        .ok()
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(ToString::to_string)
}

pub(in crate::coding::proxy_gateway::runtime) fn extract_error_message_from_value(
    value: &Value,
) -> Option<String> {
    if let Some(message) = value.as_str().filter(|message| !message.trim().is_empty()) {
        return Some(message.to_string());
    }

    for pointer in [
        "/error/message",
        "/message",
        "/detail",
        "/msg",
        "/status_msg",
        "/base_resp/status_msg",
    ] {
        if let Some(message) = value
            .pointer(pointer)
            .and_then(Value::as_str)
            .filter(|message| !message.trim().is_empty())
        {
            return Some(message.to_string());
        }
    }

    value
        .get("error")
        .and_then(Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .map(ToString::to_string)
}
