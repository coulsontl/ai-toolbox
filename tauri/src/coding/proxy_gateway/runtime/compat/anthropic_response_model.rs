//! Client-visible Anthropic `model` rewrite for Claude clients.
//!
//! The gateway may map the client's requested model to a provider model
//! (failover family/default mapping, `[1m]` stripping, user `modelRewrites`).
//! Claude Code ties replayed signed thinking blocks to the model it asked for,
//! so a response that echoes the provider model can make later turns drop the
//! signed history (cc-switch 50473613, #10108).
//!
//! Only the bytes returned to the client are rewritten; the outbound request
//! and usage/pricing keep the real upstream model (`requested_model` and
//! `upstream_model_id` are logged separately in `DebugHttpResponse`).

use super::super::http_io::DebugBodyStream;
use super::codex_responses::{
    rewrite_sse_block_data_preserving_framing, take_sse_block_preserving_delimiter,
};
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::transformer::{
    append_utf8_safe, split_sse_lines, MAX_SSE_EVENT_BYTES,
};
use crate::coding::proxy_gateway::types::GatewayCliKey;
use futures_util::StreamExt;
use serde_json::Value;
use std::collections::VecDeque;

/// Whether this response should echo the model the Claude client requested.
///
/// Gated to successful Anthropic Messages responses for the Claude clients,
/// matching cc-switch: Codex/Gemini clients read the served model itself, and a
/// failed response has no thinking block to protect. The gate deliberately does
/// not compare the forwarded upstream model: a relay can normalize or replace
/// the model without any gateway mapping, and the rewrite itself is
/// byte-preserving when the response already echoes the requested model.
pub(crate) fn should_rewrite_response_model(
    cli_key: Option<GatewayCliKey>,
    source_protocol: Option<AiProtocol>,
    status_code: u16,
    requested_model: Option<&str>,
) -> Option<String> {
    if !(200..300).contains(&status_code) {
        return None;
    }
    if !matches!(
        cli_key,
        Some(GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop)
    ) {
        return None;
    }
    if source_protocol != Some(AiProtocol::AnthropicMessages) {
        return None;
    }
    let requested_model = requested_model?.trim();
    if requested_model.is_empty() || requested_model.eq_ignore_ascii_case("unknown") {
        return None;
    }
    Some(requested_model.to_string())
}

/// Rewrite `model` (top-level) and `message.model` (SSE `message_start` or a
/// nested message object) to the client model. Returns whether anything
/// changed, so callers can keep the original bytes otherwise.
pub(crate) fn rewrite_anthropic_response_model(json: &mut Value, client_model: &str) -> bool {
    let client_model = client_model.trim();
    if client_model.is_empty() || client_model.eq_ignore_ascii_case("unknown") {
        return false;
    }

    let mut changed = false;
    if let Some(model) = json.get("model").and_then(Value::as_str) {
        if model != client_model {
            json["model"] = Value::String(client_model.to_string());
            changed = true;
        }
    }
    if let Some(message) = json.get_mut("message") {
        if let Some(model) = message.get("model").and_then(Value::as_str) {
            if model != client_model {
                message["model"] = Value::String(client_model.to_string());
                changed = true;
            }
        }
    }
    changed
}

/// Apply the rewrite to a non-streaming JSON body. Returns whether the body
/// changed; callers must drop a stale `Content-Length` header when it did.
pub(crate) fn rewrite_anthropic_response_body(body: &mut Vec<u8>, client_model: &str) -> bool {
    let Ok(mut json) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    if !rewrite_anthropic_response_model(&mut json, client_model) {
        return false;
    }
    match serde_json::to_vec(&json) {
        Ok(rewritten) => {
            *body = rewritten;
            true
        }
        Err(_) => false,
    }
}

fn rewrite_anthropic_sse_block(block: &str, delimiter: &str, client_model: &str) -> Vec<u8> {
    // Most events are deltas without a model; skip JSON parsing for them.
    if !block.contains("\"model\"") {
        return format!("{block}{delimiter}").into_bytes();
    }
    let mut data_parts = Vec::new();
    for line in split_sse_lines(block) {
        if let Some(data) = line
            .strip_prefix("data:")
            .map(|rest| rest.strip_prefix(' ').unwrap_or(rest))
        {
            data_parts.push(data);
        }
    }
    let Ok(mut json) = serde_json::from_str::<Value>(&data_parts.join("\n")) else {
        return format!("{block}{delimiter}").into_bytes();
    };
    if !rewrite_anthropic_response_model(&mut json, client_model) {
        return format!("{block}{delimiter}").into_bytes();
    }
    let Ok(serialized) = serde_json::to_string(&json) else {
        return format!("{block}{delimiter}").into_bytes();
    };
    rewrite_sse_block_data_preserving_framing(block, delimiter, &serialized)
}

/// Wrap a client-facing Anthropic SSE stream so every event's `model` field
/// echoes the client request model. Framing (event/id/retry/comments, LF vs
/// CRLF) is preserved; blocks without a changed `model` are forwarded verbatim.
pub(crate) fn wrap_anthropic_response_model_rewrite_sse_stream(
    stream: DebugBodyStream,
    client_model: String,
) -> DebugBodyStream {
    wrap_anthropic_response_model_rewrite_sse_stream_with_limit(
        stream,
        client_model,
        MAX_SSE_EVENT_BYTES,
    )
}

fn wrap_anthropic_response_model_rewrite_sse_stream_with_limit(
    stream: DebugBodyStream,
    client_model: String,
    max_event_bytes: usize,
) -> DebugBodyStream {
    struct State {
        inner: DebugBodyStream,
        buffer: String,
        utf8_remainder: Vec<u8>,
        client_model: String,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            buffer: String::new(),
            utf8_remainder: Vec::new(),
            client_model,
            pending: VecDeque::new(),
            finished: false,
        },
        move |mut state| async move {
            loop {
                if let Some(chunk) = state.pending.pop_front() {
                    return Some((chunk, state));
                }
                if state.finished {
                    return None;
                }
                match state.inner.next().await {
                    Some(Ok(bytes)) => {
                        append_utf8_safe(&mut state.buffer, &mut state.utf8_remainder, &bytes);
                        while let Some((block, delimiter)) =
                            take_sse_block_preserving_delimiter(&mut state.buffer)
                        {
                            state.pending.push_back(Ok(rewrite_anthropic_sse_block(
                                &block,
                                delimiter,
                                &state.client_model,
                            )));
                        }
                        // An unfinished event must not grow this buffer
                        // without bound (same cap as the other SSE writers).
                        if state
                            .buffer
                            .len()
                            .saturating_add(state.utf8_remainder.len())
                            > max_event_bytes
                        {
                            // Queue the failure after the complete blocks
                            // already parsed from this read: the consumer
                            // stops at the first error and would drop them.
                            state.finished = true;
                            state.pending.push_back(Err(format!(
                                "Upstream SSE event exceeds {max_event_bytes} bytes"
                            )));
                            continue;
                        }
                    }
                    Some(Err(error)) => return Some((Err(error), state)),
                    None => {
                        state.finished = true;
                        if !state.utf8_remainder.is_empty() {
                            state
                                .buffer
                                .push_str(&String::from_utf8_lossy(&state.utf8_remainder));
                            state.utf8_remainder.clear();
                        }
                        if !state.buffer.is_empty() {
                            let tail = std::mem::take(&mut state.buffer);
                            state.pending.push_back(Ok(tail.into_bytes()));
                        }
                    }
                }
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rewrites_top_level_and_message_model() {
        let mut json = json!({
            "id": "msg_1",
            "model": "provider-model",
            "message": {"model": "provider-model"}
        });
        assert!(rewrite_anthropic_response_model(
            &mut json,
            "claude-sonnet-5-5"
        ));
        assert_eq!(json["model"], "claude-sonnet-5-5");
        assert_eq!(json["message"]["model"], "claude-sonnet-5-5");
    }

    #[test]
    fn leaves_matching_or_absent_models_untouched() {
        let mut same = json!({"model": "claude-sonnet-5-5"});
        assert!(!rewrite_anthropic_response_model(
            &mut same,
            "claude-sonnet-5-5"
        ));
        let mut absent = json!({"id": "msg_1"});
        assert!(!rewrite_anthropic_response_model(
            &mut absent,
            "claude-sonnet-5-5"
        ));
    }

    #[test]
    fn sse_block_rewrite_preserves_event_framing() {
        let block = "event: message_start\nid: 7\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"provider-model\"}}";
        let rewritten = rewrite_anthropic_sse_block(block, "\n\n", "claude-opus-5-5");
        let text = String::from_utf8(rewritten).unwrap();
        assert!(text.starts_with("event: message_start\nid: 7\ndata: "));
        assert!(text.contains("\"model\":\"claude-opus-5-5\""));
        assert!(text.ends_with("\n\n"));
    }

    #[test]
    fn sse_block_without_model_is_byte_identical() {
        let block = "event: ping\ndata: {\"type\":\"ping\"}";
        assert_eq!(
            rewrite_anthropic_sse_block(block, "\n\n", "claude-opus-5-5"),
            format!("{block}\n\n").into_bytes()
        );
    }

    #[test]
    fn gate_only_rewrites_successful_claude_anthropic_responses() {
        let claude = Some(GatewayCliKey::Claude);
        let anthropic = Some(AiProtocol::AnthropicMessages);
        assert_eq!(
            should_rewrite_response_model(claude, anthropic, 200, Some("claude-sonnet-5-5")),
            Some("claude-sonnet-5-5".to_string())
        );
        assert_eq!(
            should_rewrite_response_model(claude, anthropic, 500, Some("a")),
            None
        );
        assert_eq!(
            should_rewrite_response_model(Some(GatewayCliKey::Codex), anthropic, 200, Some("a")),
            None
        );
        assert_eq!(
            should_rewrite_response_model(claude, Some(AiProtocol::OpenAiChat), 200, Some("a")),
            None
        );
        assert_eq!(
            should_rewrite_response_model(claude, anthropic, 200, Some("unknown")),
            None
        );
    }

    /// A relay may normalize or replace the model even when the gateway
    /// forwarded the requested id unchanged; the gate must not skip it.
    #[test]
    fn relay_normalized_response_is_still_rewritten() {
        assert_eq!(
            should_rewrite_response_model(
                Some(GatewayCliKey::Claude),
                Some(AiProtocol::AnthropicMessages),
                200,
                Some("claude-sonnet-5-5"),
            ),
            Some("claude-sonnet-5-5".to_string())
        );
        let mut json = json!({"model": "claude-3-7-sonnet-20250219"});
        assert!(rewrite_anthropic_response_model(
            &mut json,
            "claude-sonnet-5-5"
        ));
        assert_eq!(json["model"], "claude-sonnet-5-5");
    }

    /// An unfinished event above the configured limit terminates the wrapper
    /// instead of growing its buffer without bound.
    #[tokio::test]
    async fn sse_stream_fails_when_an_event_exceeds_the_limit() {
        let oversized = format!("data: {}", "x".repeat(32));
        let input: DebugBodyStream =
            Box::pin(futures_util::stream::iter(vec![Ok(oversized.into_bytes())]));
        let out = wrap_anthropic_response_model_rewrite_sse_stream_with_limit(
            input,
            "claude-sonnet-5-5".to_string(),
            16,
        );
        futures_util::pin_mut!(out);
        let error = out.next().await.unwrap().unwrap_err();
        assert!(
            error.contains("Upstream SSE event exceeds 16 bytes"),
            "{error}"
        );
        assert!(out.next().await.is_none());
    }

    /// Complete events parsed from the same read must reach the client before
    /// the limit error; the writer stops at the first `Err`.
    #[tokio::test]
    async fn sse_stream_delivers_parsed_events_before_the_limit_error() {
        let complete = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"upstream-model\"}}";
        let input = format!("{complete}\n\ndata: {}", "x".repeat(32));
        let input: DebugBodyStream =
            Box::pin(futures_util::stream::iter(vec![Ok(input.into_bytes())]));
        let out = wrap_anthropic_response_model_rewrite_sse_stream_with_limit(
            input,
            "claude-sonnet-5-5".to_string(),
            16,
        );
        futures_util::pin_mut!(out);
        let first = out.next().await.unwrap().unwrap();
        let first_text = String::from_utf8(first).unwrap();
        assert!(first_text.contains("claude-sonnet-5-5"), "{first_text}");
        let error = out.next().await.unwrap().unwrap_err();
        assert!(
            error.contains("Upstream SSE event exceeds 16 bytes"),
            "{error}"
        );
        assert!(out.next().await.is_none());
    }
}
