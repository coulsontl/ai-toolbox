//! Semantic first-output detection for proxy latency/TPS metrics.
//!
//! `first_token_ms` must mark the first event that actually carries model
//! output, not the first HTTP chunk: Anthropic opens with `message_start`,
//! Responses with `response.created`, and Chat may send a role-only delta.
//! Counting those as output understates TTFT and inflates TPS (cc-switch
//! d4290287 / #9952).
//!
//! The probe reads the client-facing protocol because the stream reaches the
//! client writer already converted (`source_protocol`), and applies the same
//! per-protocol rules for identity and converted streams. Converters in this
//! repository forward reasoning frames, so a content frame is also the first
//! point where generation time starts being observable.

use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::transformer::{
    append_utf8_safe, find_sse_block_delimiter_str, split_sse_lines, strip_sse_field,
};
use serde_json::Value;

/// A broken/hostile upstream can stream one event forever. Fall back to the
/// old first-chunk behavior instead of growing this probe without bound; the
/// response stream itself has its own event cap.
const MAX_PROBE_BUFFER_BYTES: usize = 1024 * 1024;

pub(crate) struct FirstOutputProbe {
    is_sse: bool,
    protocol: Option<AiProtocol>,
    buffer: String,
    utf8_remainder: Vec<u8>,
    emitted: bool,
}

impl FirstOutputProbe {
    pub(crate) fn new(is_sse: bool, protocol: Option<AiProtocol>) -> Self {
        Self {
            is_sse,
            protocol,
            buffer: String::new(),
            utf8_remainder: Vec::new(),
            emitted: false,
        }
    }

    /// Feed one non-empty forwarded chunk. Returns true exactly once: when the
    /// chunk (or an SSE event inside it) is the first semantic output.
    pub(crate) fn observe(&mut self, chunk: &[u8]) -> bool {
        if self.emitted {
            return false;
        }
        if !self.is_sse {
            self.emitted = true;
            return true;
        }
        append_utf8_safe(&mut self.buffer, &mut self.utf8_remainder, chunk);
        while let Some(block) = take_sse_block(&mut self.buffer) {
            if sse_block_starts_output(self.protocol, &block) {
                self.emitted = true;
                self.buffer.clear();
                return true;
            }
        }
        // Degenerate flattened relays have no blank-line delimiter. Fall back
        // to the pre-existing first-chunk behavior instead of buffering until
        // the size limit and reporting a late TTFT.
        if super::compat::codex_responses::is_degenerate_flattened_sse_line(&self.buffer) {
            self.emitted = true;
            self.buffer.clear();
            return true;
        }
        if self.buffer.len().saturating_add(self.utf8_remainder.len()) > MAX_PROBE_BUFFER_BYTES {
            self.emitted = true;
            self.buffer.clear();
            self.utf8_remainder.clear();
            return true;
        }
        false
    }
}

fn take_sse_block(buffer: &mut String) -> Option<String> {
    let (block_end, next_block_start) = find_sse_block_delimiter_str(buffer, false)?;
    let block = buffer[..block_end].to_string();
    buffer.replace_range(..next_block_start, "");
    Some(block)
}

fn sse_block_starts_output(protocol: Option<AiProtocol>, block: &str) -> bool {
    let mut event = None;
    let mut data = String::new();
    for line in split_sse_lines(block) {
        if let Some(value) = strip_sse_field(line, "event") {
            event = Some(value.trim().to_string());
        } else if let Some(value) = strip_sse_field(line, "data") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        }
    }
    let data = data.trim();
    if data.is_empty() || data == "[DONE]" {
        return false;
    }
    let Some(protocol) = protocol else {
        // Unknown client protocol: any non-empty data is the best available
        // signal (the pre-cc-switch behavior).
        return true;
    };
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return false;
    };
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .or(event.as_deref())
        .unwrap_or("");

    protocol_value_starts_output(protocol, &value, event_type)
}

/// Value-based equivalent for transports that deliver the event JSON directly
/// (WebSocket frames) instead of SSE blocks.
pub(crate) fn value_starts_output(protocol: AiProtocol, value: &Value) -> bool {
    let event_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    protocol_value_starts_output(protocol, value, event_type)
}

fn protocol_value_starts_output(protocol: AiProtocol, value: &Value, event_type: &str) -> bool {
    match protocol {
        AiProtocol::AnthropicMessages => match event_type {
            "content_block_delta" => {
                let Some(delta) = value.get("delta") else {
                    return false;
                };
                json_value_non_empty(delta.get("text"))
                    || json_value_non_empty(delta.get("thinking"))
                    || json_value_non_empty(delta.get("partial_json"))
            }
            "content_block_start" => {
                let Some(content_block) = value.get("content_block") else {
                    return false;
                };
                matches!(
                    content_block.get("type").and_then(Value::as_str),
                    Some("tool_use" | "server_tool_use" | "thinking" | "redacted_thinking")
                ) || json_value_non_empty(content_block.get("text"))
            }
            _ => false,
        },
        AiProtocol::OpenAiResponses => match event_type {
            "response.output_text.delta"
            | "response.refusal.delta"
            | "response.reasoning.delta"
            | "response.reasoning_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.function_call_arguments.delta"
            | "response.custom_tool_call_input.delta" => json_value_non_empty(value.get("delta")),
            "response.output_item.added" => matches!(
                value.pointer("/item/type").and_then(Value::as_str),
                Some("function_call" | "custom_tool_call" | "tool_search_call" | "reasoning")
            ),
            // Sparse relays may forward only the finalized item. A done tool
            // item still proves model output arrived, so it must not leave
            // `first_token_ms` unset.
            "response.output_item.done" => matches!(
                value.pointer("/item/type").and_then(Value::as_str),
                Some("function_call" | "custom_tool_call" | "tool_search_call" | "reasoning")
            ),
            _ => false,
        },
        AiProtocol::OpenAiChat => chat_delta_starts_output(&value),
        AiProtocol::GeminiNative => gemini_parts_start_output(&value),
    }
}

fn chat_delta_starts_output(value: &Value) -> bool {
    let Some(choices) = value.get("choices").and_then(Value::as_array) else {
        return false;
    };
    choices.iter().any(|choice| {
        let Some(delta) = choice.get("delta") else {
            return false;
        };
        // `role` counts: hidden-reasoning models send it before any visible
        // content, and the output-token total still includes that reasoning.
        json_value_non_empty(delta.get("role"))
            || json_value_non_empty(delta.get("content"))
            || json_value_non_empty(delta.get("refusal"))
            || json_value_non_empty(delta.get("reasoning_content"))
            || json_value_non_empty(delta.get("reasoning"))
            || json_value_non_empty(delta.get("tool_calls"))
            || json_value_non_empty(delta.get("function_call"))
    })
}

fn gemini_parts_start_output(value: &Value) -> bool {
    let Some(candidates) = value.get("candidates").and_then(Value::as_array) else {
        return false;
    };
    candidates.iter().any(|candidate| {
        candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts.iter().any(|part| {
                    json_value_non_empty(part.get("text"))
                        || json_value_non_empty(part.get("functionCall"))
                })
            })
    })
}

fn json_value_non_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn block(event: Option<&str>, data: Value) -> String {
        let mut block = String::new();
        if let Some(event) = event {
            block.push_str(&format!("event: {event}\n"));
        }
        block.push_str(&format!("data: {data}"));
        block
    }

    fn starts(protocol: AiProtocol, block: &str) -> bool {
        sse_block_starts_output(Some(protocol), block)
    }

    #[test]
    fn anthropic_skips_lifecycle_and_counts_content() {
        let anthropic = AiProtocol::AnthropicMessages;
        assert!(!starts(
            anthropic,
            &block(
                Some("message_start"),
                json!({"type":"message_start","message":{"model":"m"}})
            )
        ));
        assert!(!starts(
            anthropic,
            &block(
                Some("content_block_start"),
                json!({"type":"content_block_start","content_block":{"type":"text","text":""}})
            )
        ));
        assert!(starts(
            anthropic,
            &block(
                Some("content_block_delta"),
                json!({"type":"content_block_delta","delta":{"type":"text_delta","text":"Hi"}})
            )
        ));
        assert!(starts(
            anthropic,
            &block(
                Some("content_block_start"),
                json!({"type":"content_block_start","content_block":{"type":"tool_use","id":"t","name":"Read","input":{}}})
            )
        ));
    }

    #[test]
    fn responses_skips_lifecycle_and_counts_deltas_and_items() {
        let responses = AiProtocol::OpenAiResponses;
        assert!(!starts(
            responses,
            &block(Some("response.created"), json!({"type":"response.created"}))
        ));
        assert!(!starts(
            responses,
            &block(
                Some("response.output_item.added"),
                json!({"type":"response.output_item.added","item":{"type":"message"}})
            )
        ));
        assert!(starts(
            responses,
            &block(
                Some("response.output_text.delta"),
                json!({"type":"response.output_text.delta","delta":"Hi"})
            )
        ));
        assert!(starts(
            responses,
            &block(
                Some("response.output_item.added"),
                json!({"type":"response.output_item.added","item":{"type":"function_call"}})
            )
        ));
        assert!(starts(
            responses,
            &block(
                Some("response.output_item.added"),
                json!({"type":"response.output_item.added","item":{"type":"tool_search_call"}})
            )
        ));
    }

    #[test]
    fn responses_counts_tool_search_added_and_done_only_items() {
        let responses = AiProtocol::OpenAiResponses;
        assert!(starts(
            responses,
            &block(
                Some("response.output_item.added"),
                json!({"type":"response.output_item.added","item":{"type":"tool_search_call"}})
            )
        ));
        // A sparse relay that never sends `added` still carries model output
        // in the finalized item.
        assert!(starts(
            responses,
            &block(
                Some("response.output_item.done"),
                json!({"type":"response.output_item.done","item":{"type":"tool_search_call"}})
            )
        ));
        assert!(starts(
            responses,
            &block(
                Some("response.output_item.done"),
                json!({"type":"response.output_item.done","item":{"type":"custom_tool_call"}})
            )
        ));
        assert!(!starts(
            responses,
            &block(
                Some("response.output_item.done"),
                json!({"type":"response.output_item.done","item":{"type":"message"}})
            )
        ));
    }

    #[test]
    fn chat_counts_role_and_skips_usage_only_chunks() {
        let chat = AiProtocol::OpenAiChat;
        // Role-only first delta is intentionally output: hidden-reasoning
        // models send it before any visible content.
        assert!(starts(
            chat,
            &block(None, json!({"choices":[{"delta":{"role":"assistant"}}]}))
        ));
        assert!(!starts(
            chat,
            &block(None, json!({"choices":[],"usage":{"total_tokens":1}}))
        ));
        assert!(starts(
            chat,
            &block(None, json!({"choices":[{"delta":{"content":"Hi"}}]}))
        ));
    }

    #[test]
    fn gemini_counts_text_and_function_call_parts() {
        let gemini = AiProtocol::GeminiNative;
        assert!(!starts(
            gemini,
            &block(None, json!({"candidates":[{"content":{"parts":[]}}]}))
        ));
        assert!(starts(
            gemini,
            &block(
                None,
                json!({"candidates":[{"content":{"parts":[{"text":"Hi"}]}}]})
            )
        ));
        assert!(starts(
            gemini,
            &block(
                None,
                json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"t","args":{}}}]}}]})
            )
        ));
    }

    #[test]
    fn responses_values_count_only_semantic_output() {
        let responses = AiProtocol::OpenAiResponses;
        assert!(!value_starts_output(
            responses,
            &json!({"type": "response.created"})
        ));
        assert!(!value_starts_output(
            responses,
            &json!({"type": "response.output_item.added", "item": {"type": "message"}})
        ));
        assert!(value_starts_output(
            responses,
            &json!({"type": "response.output_text.delta", "delta": "Hi"})
        ));
        assert!(value_starts_output(
            responses,
            &json!({"type": "response.output_item.added", "item": {"type": "function_call"}})
        ));
        assert!(value_starts_output(
            responses,
            &json!({"type": "response.output_item.added", "item": {"type": "tool_search_call"}})
        ));
        assert!(value_starts_output(
            responses,
            &json!({"type": "response.output_item.done", "item": {"type": "tool_search_call"}})
        ));
    }

    #[test]
    fn degenerate_flattened_sse_falls_back_to_first_chunk() {
        let mut probe = FirstOutputProbe::new(true, Some(AiProtocol::OpenAiResponses));
        assert!(probe.observe(b"event: response.created data: {\"type\":\"response.created\"}"));
    }

    #[test]
    fn probe_crosses_chunk_boundaries_and_emits_once() {
        let mut probe = FirstOutputProbe::new(true, Some(AiProtocol::AnthropicMessages));
        assert!(!probe.observe(b"event: message_start\ndata: {\"type\":\"message_start\"}"));
        assert!(!probe
            .observe(b"\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\","));
        assert!(probe.observe(b"\"delta\":{\"text\":\"Hi\"}}\n\n"));
        assert!(!probe
            .observe(b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"!\"}}\n\n"));
    }

    #[test]
    fn non_sse_chunks_keep_the_old_first_chunk_behavior() {
        let mut probe = FirstOutputProbe::new(false, None);
        assert!(probe.observe(b"anything"));
        assert!(!probe.observe(b"more"));
    }

    #[test]
    fn bare_cr_and_mixed_delimiters_detect_first_output() {
        let mut probe = FirstOutputProbe::new(true, Some(AiProtocol::AnthropicMessages));
        assert!(!probe.observe(
            b"event: message_start\rdata: {\"type\":\"message_start\"}\r\r"
        ));
        assert!(probe.observe(
            b"event: content_block_delta\rdata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"Hi\"}}\r\r"
        ));

        let mut mixed_probe = FirstOutputProbe::new(true, Some(AiProtocol::OpenAiResponses));
        assert!(!mixed_probe.observe(
            b"event: response.created\r\ndata: {\"type\":\"response.created\"}\r\n\n"
        ));
        assert!(mixed_probe.observe(
            b"event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\r\n\n"
        ));
    }

    #[test]
    fn bare_cr_stream_keeps_dangling_cr_pending_until_next_chunk() {
        let mut probe = FirstOutputProbe::new(true, Some(AiProtocol::AnthropicMessages));
        assert!(!probe.observe(
            b"event: content_block_delta\rdata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"Hi\"}}\r"
        ));
        assert!(probe.observe(b"\r"));
    }
}
