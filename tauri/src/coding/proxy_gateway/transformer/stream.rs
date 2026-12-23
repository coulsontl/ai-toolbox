use super::gemini::{
    gemini_finish_to_openai_finish, gemini_object_arguments_value, gemini_stream_error,
    gemini_usage_to_llm, llm_usage_to_gemini, merge_gemini_function_call_part,
    rectify_gemini_tool_call_args, synthesize_gemini_tool_id, GeminiToolSchemaHint,
};
use super::kernel::ConversionContext;
use super::llm::Usage;
use super::llm::{TOOL_TYPE_FUNCTION, TOOL_TYPE_RESPONSES_CUSTOM_TOOL};
use super::openai::chat::gemini_thought_signature_extra_content;
use super::openai::codex_tools::{
    custom_tool_input_from_chat_arguments, is_custom_tool_chat_name, is_tool_search_chat_name,
    response_tool_added_item_from_chat_name, response_tool_done_item_from_chat_name,
    response_tool_item_id_from_chat_name, CodexToolContext,
};
use super::openai::responses::shared::sanitize_responses_function_arguments;
use super::shared::messages::{tool_call_extra_content, InlineThinkSplitter};
use super::shared::signature::{
    decode_signature_for, encode_responses_reasoning_item, encode_signature,
    responses_encrypted_content_from_signature, SignatureProvider, DEFAULT_GEMINI_THOUGHT_SIGNATURE,
};
use super::shared::extract_reasoning_field_text;
use super::sse::{parse_sse_block, sse_done, sse_event, SseBuffer, MAX_SSE_EVENT_BYTES};
use super::types::{AiProtocol, ConversionRoute};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone)]
pub enum UnifiedStreamEvent {
    Start {
        id: String,
        model: String,
    },
    TextDelta(String),
    ReasoningDelta(String),
    ReasoningSignature {
        signature: String,
    },
    /// Versioned OpenAI Responses `reasoning` item envelope for lossless
    /// transport through an Anthropic target's thinking signature. Other
    /// targets ignore it.
    ReasoningEnvelope {
        envelope: String,
        encrypted: bool,
    },
    ToolCallSignature {
        index: usize,
        signature: String,
    },
    ToolCall {
        index: usize,
        id: String,
        tool_type: String,
        name: String,
        arguments: String,
        extra_content: Option<Value>,
    },
    RawAnthropicContentBlock {
        block: Value,
    },
    StreamError {
        code: String,
        message: String,
        /// Upstream-reported `error.type`, when the source dialect carried one.
        /// A Responses target renders it verbatim instead of hardcoding
        /// `server_error`; gateway-synthesized errors leave it `None`.
        error_type: Option<String>,
    },
    Finish {
        reason: Option<String>,
        usage: Option<Value>,
        /// Service tier the upstream confirmed in its terminal stream event.
        /// Carried across the IR so the client-facing stream still reveals it
        /// after conversion — the gateway's usage collector reads the tier off
        /// the converted stream, and the IR `Response` has no tier field.
        service_tier: Option<String>,
        /// Chat tool calls whose function name was empty/whitespace and were
        /// therefore dropped instead of emitted.
        dropped_tool_calls: usize,
    },
}

#[derive(Debug)]
pub struct StreamKernel {
    route: ConversionRoute,
    source: SourceStreamState,
    target: TargetStreamState,
    sse_buffer: SseBuffer,
    terminated_by_error: bool,
    done_received: bool,
    /// Last service tier the upstream confirmed in a source stream event
    /// (last-wins, mirroring `SseUsageCollector`). Captured here because the
    /// tier never passes through the IR, and the client-facing stream is what
    /// the collector observes after conversion.
    confirmed_service_tier: Option<String>,
    /// Monotonic `sequence_number` stamped onto synthesized Responses events.
    responses_sequence_number: u64,
}

impl StreamKernel {
    #[allow(dead_code)]
    pub fn new(route: ConversionRoute) -> Self {
        Self::with_context(route, ConversionContext::default())
    }

    pub fn with_context(route: ConversionRoute, context: ConversionContext) -> Self {
        let gemini_tool_schema_hints = context.gemini_tool_schema_hints.clone();
        let mut target = TargetStreamState::with_conversion_context(context);
        target.chat_to_responses = route.source == AiProtocol::OpenAiChat
            && route.target == AiProtocol::OpenAiResponses;
        Self {
            route,
            source: SourceStreamState {
                gemini_tool_schema_hints,
                ..SourceStreamState::default()
            },
            target,
            sse_buffer: SseBuffer::new(),
            terminated_by_error: false,
            done_received: false,
            confirmed_service_tier: None,
            responses_sequence_number: 0,
        }
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        if self.terminated_by_error || self.done_received {
            return Vec::new();
        }
        self.sse_buffer.push_bytes(chunk);
        let mut out = Vec::new();
        while let Some(block) = self.sse_buffer.next_block().map(str::to_owned) {
            out.extend(self.convert_block(&block));
            if self.terminated_by_error || self.done_received {
                self.sse_buffer.clear();
                break;
            }
        }
        // A single event that never terminates must not grow the buffer without
        // bound. Complete events were drained above, so this measures only the
        // unfinished tail.
        if !self.terminated_by_error && self.sse_buffer.pending_bytes() > MAX_SSE_EVENT_BYTES {
            self.sse_buffer.clear();
            out.extend(self.fail_unstamped(&format!(
                "Upstream SSE event exceeds {MAX_SSE_EVENT_BYTES} bytes"
            )));
        }
        self.stamp_responses_frames(out)
    }

    pub fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.done_received {
            self.sse_buffer.clear();
            return Vec::new();
        }
        let tail = self.sse_buffer.take_tail();
        let out = if tail.trim().is_empty() {
            self.finish_after_source()
        } else {
            let mut out = self.convert_block(&tail);
            if !self.done_received {
                out.extend(self.finish_after_source());
            }
            out
        };
        self.stamp_responses_frames(out)
    }

    /// Finalizes after the source bytes are exhausted. An Anthropic source
    /// that ends without `message_stop`/`stop_reason` is truncated; report it
    /// as incomplete instead of letting the target writer default to `stop`.
    fn finish_after_source(&mut self) -> Vec<Vec<u8>> {
        let target = self.target_protocol();
        if target == AiProtocol::OpenAiResponses
            && self.source_protocol() == AiProtocol::OpenAiChat
            && !self.source.terminal_seen
            && !self.target.finished
            && !self.terminated_by_error
            && !self.done_received
        {
            return self.finish_chat_truncated_responses();
        }
        if target != AiProtocol::OpenAiResponses
            || self.source_protocol() != AiProtocol::AnthropicMessages
            || self.source.terminal_seen
            || self.target.finished
            || self.terminated_by_error
        {
            let mut out = self.finish_source();
            out.extend(self.target.finish(target));
            return out;
        }

        let has_output = self.target.has_substantive_responses_output()
            || !self.source.anthropic_tool_by_block.is_empty();
        if !has_output {
            return self.target.write(
                target,
                UnifiedStreamEvent::StreamError {
                    code: "stream_truncated".to_string(),
                    message: "Upstream Anthropic stream ended before a terminal event".to_string(),
                    error_type: None,
                },
            );
        }

        let open_tools = Some(
            self.source
                .anthropic_tool_by_block
                .keys()
                .copied()
                .collect::<HashSet<_>>(),
        );
        let mut out = self.finish_source();
        out.extend(self.target.finish_truncated(target, open_tools));
        out
    }

    fn finish_chat_truncated_responses(&mut self) -> Vec<Vec<u8>> {
        let target = AiProtocol::OpenAiResponses;
        let confirmed_service_tier = self.confirmed_service_tier.clone();
        let (events, usage, _dropped_tool_calls) = self.source.flush_chat_chunks();
        self.target.pending_responses_service_tier = confirmed_service_tier;
        let mut out = Vec::new();
        for event in events {
            out.extend(self.target.write(target, event));
        }
        if self.target.has_actionable_responses_output() {
            out.extend(self.target.finish_responses_response(
                Some("length".to_string()),
                usage,
                true,
            ));
            return out;
        }
        out.extend(self.target.ensure_responses_start());
        self.target.responses_failed_usage =
            usage.as_ref().map(|usage| chat_usage_to_responses(Some(usage)));
        out.extend(self.target.write(
            target,
            UnifiedStreamEvent::StreamError {
                code: "stream_truncated".to_string(),
                message: "Upstream Chat Completions stream ended before sending finish_reason"
                    .to_string(),
                error_type: None,
            },
        ));
        out
    }

    pub fn fail(&mut self, message: &str) -> Vec<Vec<u8>> {
        let out = self.fail_unstamped(message);
        self.stamp_responses_frames(out)
    }

    fn fail_unstamped(&mut self, message: &str) -> Vec<Vec<u8>> {
        self.terminated_by_error = true;
        self.target.write(
            self.target_protocol(),
            UnifiedStreamEvent::StreamError {
                code: "stream_error".to_string(),
                message: if message.is_empty() {
                    "stream error".to_string()
                } else {
                    message.to_string()
                },
                error_type: None,
            },
        )
    }

    /// Synthesized Responses streams must carry a monotonically increasing
    /// `sequence_number` on every JSON event object. Native Responses passthrough
    /// never enters `StreamKernel`; identity routes return the inner stream
    /// directly.
    fn stamp_responses_frames(&mut self, frames: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        if self.route.target != AiProtocol::OpenAiResponses
            || self.route.source == AiProtocol::OpenAiResponses
        {
            return frames;
        }
        frames
            .into_iter()
            .map(|frame| self.stamp_responses_frame(frame))
            .collect()
    }

    fn stamp_responses_frame(&mut self, frame: Vec<u8>) -> Vec<u8> {
        let Ok(text) = std::str::from_utf8(&frame) else {
            return frame;
        };
        let parsed = parse_sse_block(text);
        if parsed.data.trim().is_empty() || parsed.data.trim() == "[DONE]" {
            return frame;
        }
        let Ok(mut value) = serde_json::from_str::<Value>(&parsed.data) else {
            return frame;
        };
        let Some(object) = value.as_object_mut() else {
            return frame;
        };
        match object.get("sequence_number").and_then(Value::as_u64) {
            Some(sequence_number) => {
                self.responses_sequence_number = sequence_number.saturating_add(1);
            }
            None => {
                object.insert(
                    "sequence_number".to_string(),
                    json!(self.responses_sequence_number),
                );
                self.responses_sequence_number = self.responses_sequence_number.saturating_add(1);
            }
        }
        sse_event(parsed.event.as_deref(), &value)
    }

    fn convert_block(&mut self, block: &str) -> Vec<Vec<u8>> {
        if self.terminated_by_error || self.done_received {
            return Vec::new();
        }
        let parsed = parse_sse_block(block);
        let target = self.target_protocol();
        if parsed.data.trim().is_empty() {
            if parsed.event.as_deref() == Some("error") {
                self.terminated_by_error = true;
                return self.target.write(
                    target,
                    UnifiedStreamEvent::StreamError {
                        code: "stream_error".to_string(),
                        message: "stream error".to_string(),
                        error_type: None,
                    },
                );
            }
            return Vec::new();
        }
        if parsed.data.trim() == "[DONE]" {
            return self.handle_done();
        }
        if let Ok(value) = serde_json::from_str::<Value>(&parsed.data) {
            return self.convert_json_value(parsed.event.as_deref(), value);
        }
        // Issue #487: some upstreams omit the blank line between the final
        // usage chunk and `data: [DONE]`, so the block's joined payload is
        // `"{...}\n[DONE]"` and fails to parse as one JSON value. Replay each
        // `data:` line only when the standard whole-block parse failed, which
        // keeps multi-line pretty-printed JSON on the normal path.
        if parsed.data_lines.len() > 1 {
            let mut out = Vec::new();
            for line in &parsed.data_lines {
                if line.trim().is_empty() {
                    continue;
                }
                if line.trim() == "[DONE]" {
                    out.extend(self.handle_done());
                    break;
                }
                let Ok(value) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                out.extend(self.convert_json_value(parsed.event.as_deref(), value));
                if self.terminated_by_error || self.done_received {
                    break;
                }
            }
            return out;
        }
        Vec::new()
    }

    /// `[DONE]` / EOF-equivalent source terminator. Split out so a glued
    /// multi-`data:` block can terminate mid-block.
    fn handle_done(&mut self) -> Vec<Vec<u8>> {
        self.done_received = true;
        let target = self.target_protocol();
        let mut out = self.finish_source();
        out.extend(self.target.finish(target));
        out
    }

    fn convert_json_value(&mut self, event_name: Option<&str>, value: Value) -> Vec<Vec<u8>> {
        let target = self.target_protocol();
        if let Some((code, message, error_type)) = stream_error_from_value(event_name, &value) {
            self.terminated_by_error = true;
            return self.target.write(
                target,
                UnifiedStreamEvent::StreamError {
                    code,
                    message,
                    error_type,
                },
            );
        }
        // Last-wins, same policy as `SseUsageCollector`: the terminal snapshot
        // is the upstream's final word on the served tier. Captured before the
        // source parse consumes the value.
        if let Some(tier) = confirmed_service_tier_from_value(&value) {
            self.confirmed_service_tier = Some(tier.to_string());
        }
        let source = self.source_protocol();
        let events = self.source.parse(source, event_name, value);
        if events
            .iter()
            .any(|event| matches!(event, UnifiedStreamEvent::Finish { .. }))
        {
            self.source.terminal_seen = true;
        }
        if events
            .iter()
            .any(|event| matches!(event, UnifiedStreamEvent::StreamError { .. }))
        {
            self.terminated_by_error = true;
        }
        let confirmed_service_tier = self.confirmed_service_tier.clone();
        events
            .into_iter()
            .map(|mut event| {
                if let UnifiedStreamEvent::Finish { service_tier, .. } = &mut event {
                    *service_tier = confirmed_service_tier.clone();
                }
                event
            })
            .flat_map(|event| self.target.write(target, event))
            .collect()
    }

    fn source_protocol(&self) -> AiProtocol {
        self.route.source
    }

    fn target_protocol(&self) -> AiProtocol {
        self.route.target
    }

    fn finish_source(&mut self) -> Vec<Vec<u8>> {
        if self.terminated_by_error || self.target.finished {
            return Vec::new();
        }
        let target = self.target_protocol();
        let confirmed_service_tier = self.confirmed_service_tier.clone();
        self.source
            .finish(self.source_protocol())
            .into_iter()
            .map(|mut event| {
                if let UnifiedStreamEvent::Finish { service_tier, .. } = &mut event {
                    *service_tier = confirmed_service_tier.clone();
                }
                event
            })
            .flat_map(|event| self.target.write(target, event))
            .collect()
    }
}

#[derive(Debug, Default)]
struct SourceStreamState {
    chat_tool_names: HashMap<usize, String>,
    chat_tool_ids: HashMap<usize, String>,
    /// Accumulated arguments per tool index (for ordered flush / late identity).
    chat_tool_arguments: HashMap<usize, String>,
    chat_tool_types: HashMap<usize, String>,
    /// Tracks synthesized indices when upstream Chat SSE omits `tool_calls[].index`.
    chat_tool_next_index: usize,
    chat_tool_last_index: Option<usize>,
    chat_tool_index_by_id: HashMap<String, usize>,
    /// Next tool index that may be first-emitted (CS#5310 ordered flush).
    next_tool_index_to_add: usize,
    /// Tools whose id/name are ready but waiting for earlier indices.
    ready_tool_indices: BTreeSet<usize>,
    /// Tools that already had their identity-open ToolCall emitted.
    chat_tool_opened: HashSet<usize>,
    chat_tool_extra_content: HashMap<usize, Value>,
    chat_seen_tool_call: bool,
    chat_inline_think: InlineThinkSplitter,
    anthropic_tool_by_block: HashMap<usize, SourceToolState>,
    responses_tool_by_item: HashMap<String, SourceToolState>,
    /// Responses tool item keys whose `extra_content` was already forwarded
    /// downstream, so a late done/terminal snapshot never repeats it.
    responses_extra_forwarded: HashSet<String>,
    /// Emitted text/reasoning keyed by streamed Responses item/part aliases,
    /// used to recover missing suffixes from `.done`/terminal snapshots.
    responses_streamed_parts: HashMap<String, String>,
    responses_seen_output: bool,
    gemini_accumulated_text: String,
    gemini_accumulated_reasoning: String,
    gemini_seen_tool_call: bool,
    gemini_next_tool_index: usize,
    gemini_pending_tool_parts: Vec<Value>,
    gemini_tool_schema_hints: HashMap<String, GeminiToolSchemaHint>,
    pending_chat_finish_reason: Option<String>,
    /// Real Chat usage seen before any `finish_reason` (or without a staged
    /// reason). Held for `finish_chat` instead of ending the stream early; a
    /// later trusted usage tail replaces it (last-wins).
    last_chat_usage: Option<Value>,
    chat_emitted_finish: bool,
    pending_anthropic_usage: Option<Value>,
    /// Input/cache usage keys whose `message_start` value was absent, null, or
    /// numeric zero. These placeholders may be filled by any later positive
    /// `message_delta` snapshot; keys the start reported with a positive value
    /// only accept a smaller correction.
    anthropic_replaceable_usage_keys: BTreeSet<String>,
    /// Set once a `message_delta` input count replaced an authoritative
    /// `message_start` count. A later delta repeating that same input is then
    /// allowed to bring the final cache counters instead of being dropped as a
    /// stale duplicate.
    anthropic_usage_input_corrected: bool,
    /// True after the source emitted a protocol terminal event (`Finish` or
    /// Anthropic `message_stop`). EOF without it is a truncation, not a normal
    /// completion.
    terminal_seen: bool,
}

#[derive(Debug, Clone, Default)]
struct SourceToolState {
    index: usize,
    id: String,
    tool_type: String,
    name: String,
    arguments: String,
    /// Bytes of `arguments` already emitted as ToolCall fragments.
    emitted_arguments_len: usize,
    /// True after arguments.done / output_item.done flushed this tool.
    arguments_done: bool,
    /// Anthropic `content_block_start` already carried the complete tool input,
    /// so later `partial_json` deltas (if any) must not be appended.
    arguments_from_start: bool,
    /// Provider `extra_content` carried by the source tool item (Responses
    /// `function_call` / `custom_tool_call`), forwarded to Chat-target chunks.
    extra_content: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResponsesStreamedPartKind {
    Text,
    Summary,
    Reasoning,
}

impl ResponsesStreamedPartKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Summary => "summary",
            Self::Reasoning => "reasoning",
        }
    }
}

fn responses_streamed_aliases(
    kind: ResponsesStreamedPartKind,
    item_id: Option<&str>,
    output_index: Option<u64>,
    part_index: u64,
) -> Vec<String> {
    let kind = kind.as_str();
    let mut aliases = Vec::new();
    if let Some(output_index) = output_index {
        aliases.push(format!("{kind}:out:{output_index}:{part_index}"));
    }
    if let Some(item_id) = item_id.filter(|id| !id.is_empty()) {
        aliases.push(format!("{kind}:item:{item_id}:{part_index}"));
    }
    if aliases.is_empty() {
        aliases.push(format!("{kind}:legacy:{part_index}"));
    }
    aliases
}

fn append_responses_streamed_part(
    streamed: &mut HashMap<String, String>,
    aliases: &[String],
    delta: &str,
) {
    let existing = aliases
        .iter()
        .find_map(|alias| streamed.get(alias))
        .cloned()
        .unwrap_or_default();
    let updated = format!("{existing}{delta}");
    for alias in aliases {
        streamed.insert(alias.clone(), updated.clone());
    }
}

fn recover_responses_streamed_part(
    streamed: &mut HashMap<String, String>,
    aliases: &[String],
    complete: &str,
) -> String {
    let emitted = aliases
        .iter()
        .find_map(|alias| streamed.get(alias))
        .cloned()
        .unwrap_or_default();
    let missing = complete
        .strip_prefix(emitted.as_str())
        .map(ToString::to_string)
        .unwrap_or_default();
    let updated = if missing.is_empty() {
        emitted
    } else {
        format!("{emitted}{missing}")
    };
    for alias in aliases {
        streamed.insert(alias.clone(), updated.clone());
    }
    missing
}

fn is_anthropic_provider_local_stream_block(block_type: &str) -> bool {
    matches!(
        block_type,
        "server_tool_use"
            | "web_search_tool_use"
            | "web_search_tool_result"
            | "mcp_tool_use"
            | "mcp_tool_result"
    )
}

/// Return the still-unsent suffix of tool arguments.
///
/// Third-party Responses-compatible upstreams may send a done snapshot that does
/// not equal the concatenated deltas. A raw `arguments[emitted_len..]` slice can
/// then land mid multi-byte character and panic (fatal under `panic = "abort"`).
/// When the offset is not a char boundary, re-emit the full current snapshot.
fn safe_unsent_argument_suffix(arguments: &str, emitted_len: usize) -> String {
    if emitted_len == 0 {
        return arguments.to_string();
    }
    if emitted_len >= arguments.len() {
        return String::new();
    }
    if arguments.is_char_boundary(emitted_len) {
        return arguments[emitted_len..].to_string();
    }
    // Mid-char offset after a diverged done snapshot: re-send full arguments.
    arguments.to_string()
}

/// Rank a finish reason so a generic `stop` never overwrites a more specific
/// reason already staged before the upstream's usage tail arrives.
fn chat_finish_reason_specificity(reason: Option<&str>) -> u8 {
    match reason {
        Some(
            "tool_calls"
            | "length"
            | "max_tokens"
            | "model_context_window_exceeded"
            | "content_filter"
            | "sensitive"
            | "refusal"
            | "cancelled"
            | "canceled"
            | "pause_turn"
            | "stop_sequence"
            | "tool_use"
            | "function_call",
        ) => 2,
        Some("stop") | Some("end_turn") | None => 0,
        Some(_) => 1,
    }
}

fn merge_chat_finish_reason(pending: Option<String>, incoming: Option<String>) -> Option<String> {
    match (pending, incoming) {
        (Some(pending), Some(incoming)) => {
            if chat_finish_reason_specificity(Some(&incoming))
                > chat_finish_reason_specificity(Some(&pending))
            {
                Some(incoming)
            } else {
                Some(pending)
            }
        }
        (Some(pending), None) => Some(pending),
        (None, incoming) => incoming,
    }
}

impl SourceStreamState {
    fn parse(
        &mut self,
        source: AiProtocol,
        event_name: Option<&str>,
        value: Value,
    ) -> Vec<UnifiedStreamEvent> {
        match source {
            AiProtocol::OpenAiChat => self.parse_chat(value),
            AiProtocol::OpenAiResponses => self.parse_responses(event_name, value),
            AiProtocol::AnthropicMessages => self.parse_anthropic(event_name, value),
            AiProtocol::GeminiNative => self.parse_gemini(value),
        }
    }

    fn parse_chat(&mut self, value: Value) -> Vec<UnifiedStreamEvent> {
        let mut out = Vec::new();
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("chatcmpl_gateway")
            .to_string();
        let model = value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let choices = value
            .get("choices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        // Some OpenAI-compatible upstreams (LiteLLM, relays) send their final
        // usage chunk with a non-empty `choices` array (e.g.
        // `[{"index":0,"delta":{}}]`) instead of `choices: []`. Handle both
        // shapes through the same tail path.
        let usage = trusted_chat_stream_usage(&value);
        let mut emitted_finish_in_chunk = false;

        for choice in choices {
            let delta = choice.get("delta").unwrap_or(&Value::Null);
            if delta.get("role").and_then(Value::as_str) == Some("assistant") {
                out.push(UnifiedStreamEvent::Start {
                    id: id.clone(),
                    model: model.clone(),
                });
            }
            match delta.get("content") {
                Some(Value::String(text)) if !text.is_empty() => {
                    out.extend(self.parse_chat_content_delta(text));
                }
                Some(Value::Array(parts)) => {
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) == Some("thinking") {
                            let thinking = extract_mistral_thinking_part_text(part);
                            if !thinking.is_empty() {
                                out.push(UnifiedStreamEvent::ReasoningDelta(thinking));
                            }
                        } else if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                out.extend(self.parse_chat_content_delta(text));
                            }
                        }
                    }
                }
                _ => {}
            }
            if let Some(reasoning) = extract_reasoning_field_text(delta) {
                if !reasoning.is_empty() {
                    out.push(UnifiedStreamEvent::ReasoningDelta(reasoning));
                }
            }
            if let Some(signature) = delta
                .get("reasoning_signature")
                .and_then(Value::as_str)
                .filter(|signature| !signature.is_empty())
            {
                out.push(UnifiedStreamEvent::ReasoningSignature {
                    signature: signature.to_string(),
                });
            }
            if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
                out.extend(self.flush_chat_inline_think_at_boundary());
                for tool_call in tool_calls {
                    let index = self.resolve_chat_tool_call_index(tool_call);
                    if tool_call.get("type").and_then(Value::as_str)
                        == Some(TOOL_TYPE_RESPONSES_CUSTOM_TOOL)
                    {
                        let custom = tool_call
                            .get("response_custom_tool_call")
                            .unwrap_or(&Value::Null);
                        if let Some(id) = custom
                            .get("call_id")
                            .or_else(|| tool_call.get("id"))
                            .and_then(Value::as_str)
                        {
                            self.chat_tool_ids.insert(index, id.to_string());
                        }
                        if let Some(name) = custom.get("name").and_then(Value::as_str) {
                            self.chat_tool_names.insert(index, name.to_string());
                        }
                        if let Some(extra) = tool_call_extra_content(tool_call) {
                            self.chat_tool_extra_content.insert(index, extra);
                        }
                        let input = custom
                            .get("input")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if !input.is_empty() {
                            self.chat_tool_arguments
                                .entry(index)
                                .or_default()
                                .push_str(input);
                        }
                        self.chat_tool_types
                            .insert(index, TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string());
                        self.mark_chat_tool_ready(index);
                        out.extend(self.flush_ready_tool_calls());
                        self.chat_seen_tool_call = true;
                        continue;
                    }
                    let function = tool_call.get("function").unwrap_or(tool_call);
                    if let Some(id) = tool_call.get("id").and_then(Value::as_str) {
                        self.chat_tool_ids.insert(index, id.to_string());
                    }
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        self.chat_tool_names.insert(index, name.to_string());
                    }
                    if let Some(extra) = tool_call_extra_content(tool_call) {
                        self.chat_tool_extra_content.insert(index, extra);
                    }
                    let arguments = function
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if !arguments.is_empty() {
                        self.chat_tool_arguments
                            .entry(index)
                            .or_default()
                            .push_str(arguments);
                    }
                    self.chat_tool_types
                        .insert(index, TOOL_TYPE_FUNCTION.to_string());
                    self.mark_chat_tool_ready(index);
                    out.extend(self.flush_ready_tool_calls());
                    self.chat_seen_tool_call = true;
                }
            }
            if let Some(function_call) = delta.get("function_call") {
                out.extend(self.flush_chat_inline_think_at_boundary());
                let index = 0;
                if let Some(id) = function_call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    self.chat_tool_ids.insert(index, id.to_string());
                }
                if let Some(name) = function_call
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                {
                    self.chat_tool_names.insert(index, name.to_string());
                }
                if let Some(extra) = tool_call_extra_content(function_call) {
                    self.chat_tool_extra_content.insert(index, extra);
                }
                let arguments = function_call
                    .get("arguments")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !arguments.is_empty() {
                    self.chat_tool_arguments
                        .entry(index)
                        .or_default()
                        .push_str(arguments);
                }
                self.chat_tool_types
                    .insert(index, TOOL_TYPE_FUNCTION.to_string());
                self.mark_chat_tool_ready(index);
                out.extend(self.flush_ready_tool_calls());
                if !self
                    .chat_tool_names
                    .get(&index)
                    .map(|name| name.trim().is_empty())
                    .unwrap_or(true)
                    || !arguments.is_empty()
                {
                    self.chat_seen_tool_call = true;
                }
            }
            if let Some(finish_reason) = choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.trim().is_empty())
                .map(|reason| match reason {
                    "function_call" => "tool_calls",
                    "stop" if self.chat_seen_tool_call => "tool_calls",
                    "sensitive" => "content_filter",
                    other => other,
                })
                .map(ToString::to_string)
            {
                out.extend(self.flush_chat_inline_think_at_boundary());
                // Flush any remaining ready tools in order before finish.
                out.extend(self.flush_ready_tool_calls_force());
                let dropped_tool_calls = self.dropped_chat_tool_calls();
                // Merge with a reason staged by an earlier finish chunk so a
                // later generic `stop` cannot overwrite `tool_calls`/`length`.
                let reason = merge_chat_finish_reason(
                    self.pending_chat_finish_reason.take(),
                    Some(finish_reason),
                );
                if let Some(usage) = usage.clone() {
                    self.last_chat_usage = None;
                    self.pending_chat_finish_reason = None;
                    out.push(UnifiedStreamEvent::Finish {
                        reason,
                        usage: Some(usage),
                        service_tier: None,
                        dropped_tool_calls,
                    });
                } else {
                    // Wait for a possible final usage tail; do not consume an
                    // earlier `last_chat_usage` yet.
                    self.pending_chat_finish_reason = reason.clone();
                    out.push(UnifiedStreamEvent::Finish {
                        reason,
                        usage: None,
                        service_tier: None,
                        dropped_tool_calls,
                    });
                }
                emitted_finish_in_chunk = true;
                self.chat_emitted_finish = true;
            }
        }
        if !emitted_finish_in_chunk {
            if let Some(usage) = usage {
                if let Some(reason) = self.pending_chat_finish_reason.take() {
                    out.extend(self.flush_chat_inline_think_at_boundary());
                    out.extend(self.flush_ready_tool_calls_force());
                    let dropped_tool_calls = self.dropped_chat_tool_calls();
                    self.last_chat_usage = None;
                    self.chat_emitted_finish = true;
                    out.push(UnifiedStreamEvent::Finish {
                        reason: Some(reason),
                        usage: Some(usage),
                        service_tier: None,
                        dropped_tool_calls,
                    });
                } else {
                    self.last_chat_usage = Some(usage);
                }
            }
        }
        out
    }

    fn finish(&mut self, source: AiProtocol) -> Vec<UnifiedStreamEvent> {
        match source {
            AiProtocol::OpenAiChat => self.finish_chat(),
            AiProtocol::OpenAiResponses => self.finish_responses(),
            AiProtocol::GeminiNative => self.flush_gemini_tool_calls(),
            AiProtocol::AnthropicMessages => self.finish_anthropic(),
        }
    }

    /// Flush Anthropic tool blocks whose stream ended without
    /// `content_block_stop`. Tools that already emitted `partial_json` deltas
    /// are left to the target writer (it owns their accumulated state);
    /// complete-start-input and zero-argument tools need one event or they
    /// would disappear at EOF.
    fn finish_anthropic(&mut self) -> Vec<UnifiedStreamEvent> {
        let mut indices = self
            .anthropic_tool_by_block
            .keys()
            .copied()
            .collect::<Vec<_>>();
        indices.sort_unstable();
        let mut out = Vec::new();
        for index in indices {
            let Some(mut state) = self.anthropic_tool_by_block.remove(&index) else {
                continue;
            };
            if !state.arguments_from_start && !state.arguments.is_empty() {
                continue;
            }
            out.push(UnifiedStreamEvent::ToolCall {
                index: state.index,
                id: state.id,
                tool_type: state.tool_type,
                name: state.name,
                arguments: std::mem::take(&mut state.arguments),
                extra_content: None,
            });
        }
        out
    }

    fn finish_responses(&mut self) -> Vec<UnifiedStreamEvent> {
        // Only flush tools that never got arguments.done / output_item.done.
        // Dense streams already emitted deltas (+ optional done suffix); re-emitting
        // full arguments here would concatenate duplicates into Chat/Anthropic.
        let mut keys = self
            .responses_tool_by_item
            .iter()
            .filter(|(_, state)| !state.arguments_done)
            .map(|(key, state)| (key.clone(), state.index))
            .collect::<Vec<_>>();
        keys.sort_by_key(|(_, index)| *index);
        let mut out = Vec::new();
        for (key, _) in keys {
            out.extend(self.emit_responses_tool_arguments_progress(&key, true));
        }
        self.responses_tool_by_item
            .retain(|_, state| !state.arguments_done);
        out
    }

    fn emit_responses_tool_arguments_progress(
        &mut self,
        key: &str,
        mark_done: bool,
    ) -> Vec<UnifiedStreamEvent> {
        let Some(state) = self.responses_tool_by_item.get_mut(key) else {
            return Vec::new();
        };
        if state.arguments_done && !mark_done {
            return Vec::new();
        }
        // Third-party Responses-compatible upstreams may send a done snapshot that does
        // not equal the concatenated deltas. Never slice on a raw byte offset into that
        // snapshot — mid-char panics abort the whole process under panic=abort.
        let suffix = safe_unsent_argument_suffix(&state.arguments, state.emitted_arguments_len);
        state.emitted_arguments_len = state.arguments.len();
        if mark_done {
            state.arguments_done = true;
        }
        let extra_content = state.extra_content.take();
        let event = if suffix.is_empty() && extra_content.is_none() {
            None
        } else {
            Some(UnifiedStreamEvent::ToolCall {
                index: state.index,
                id: state.id.clone(),
                tool_type: state.tool_type.clone(),
                name: state.name.clone(),
                arguments: suffix,
                extra_content,
            })
        };
        if event
            .as_ref()
            .is_some_and(|event| matches!(event, UnifiedStreamEvent::ToolCall { extra_content: Some(_), .. }))
        {
            self.responses_extra_forwarded.insert(key.to_string());
        }
        if mark_done {
            self.responses_tool_by_item.remove(key);
        }
        event.into_iter().collect()
    }

    fn dropped_chat_tool_calls(&self) -> usize {
        self.chat_tool_types
            .keys()
            .filter(|index| !self.chat_tool_opened.contains(index))
            .filter(|index| {
                self.chat_tool_names
                    .get(index)
                    .is_none_or(|name| name.trim().is_empty())
            })
            .count()
    }

    fn flush_chat_chunks(&mut self) -> (Vec<UnifiedStreamEvent>, Option<Value>, usize) {
        let mut out = self.flush_chat_inline_think_at_boundary();
        out.extend(self.flush_ready_tool_calls_force());
        let dropped_tool_calls = self.dropped_chat_tool_calls();
        (out, self.last_chat_usage.take(), dropped_tool_calls)
    }

    fn finish_chat(&mut self) -> Vec<UnifiedStreamEvent> {
        let (mut out, usage, dropped_tool_calls) = self.flush_chat_chunks();
        if let Some(usage) = usage {
            // The upstream reported real usage before its `finish_reason` (or
            // never sent one). Emit it now so the terminal event still carries
            // the counts instead of losing them at EOF / `[DONE]`.
            let reason = self.pending_chat_finish_reason.take().unwrap_or_else(|| {
                if self.chat_seen_tool_call {
                    "tool_calls".to_string()
                } else {
                    "stop".to_string()
                }
            });
            self.chat_emitted_finish = true;
            out.push(UnifiedStreamEvent::Finish {
                reason: Some(reason),
                usage: Some(usage),
                service_tier: None,
                dropped_tool_calls,
            });
            return out;
        }
        if !self.chat_emitted_finish {
            self.chat_emitted_finish = true;
            out.push(UnifiedStreamEvent::Finish {
                reason: Some(if self.chat_seen_tool_call {
                    "tool_calls".to_string()
                } else {
                    "stop".to_string()
                }),
                usage: None,
                service_tier: None,
                dropped_tool_calls,
            });
        }
        out
    }

    fn resolve_chat_tool_call_index(&mut self, tool_call: &Value) -> usize {
        let id = tool_call
            .pointer("/response_custom_tool_call/call_id")
            .or_else(|| tool_call.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        if let Some(explicit) = tool_call.get("index").and_then(Value::as_u64) {
            let index = explicit as usize;
            self.chat_tool_next_index = self.chat_tool_next_index.max(index.saturating_add(1));
            self.chat_tool_last_index = Some(index);
            if let Some(id) = id {
                self.chat_tool_index_by_id.insert(id.to_string(), index);
            }
            return index;
        }
        if let Some(id) = id {
            if let Some(&existing) = self.chat_tool_index_by_id.get(id) {
                self.chat_tool_last_index = Some(existing);
                return existing;
            }
            let index = self.chat_tool_next_index;
            self.chat_tool_next_index = self.chat_tool_next_index.saturating_add(1);
            self.chat_tool_index_by_id.insert(id.to_string(), index);
            self.chat_tool_last_index = Some(index);
            return index;
        }
        let has_name = tool_call
            .pointer("/response_custom_tool_call/name")
            .or_else(|| tool_call.pointer("/function/name"))
            .or_else(|| tool_call.get("name"))
            .and_then(Value::as_str)
            .is_some_and(|name| !name.trim().is_empty());
        if let Some(last) = self.chat_tool_last_index {
            let last_has_name = self
                .chat_tool_names
                .get(&last)
                .is_some_and(|name| !name.trim().is_empty());
            if !has_name || !last_has_name {
                return last;
            }
        }
        let index = self.chat_tool_next_index;
        self.chat_tool_next_index = self.chat_tool_next_index.saturating_add(1);
        self.chat_tool_last_index = Some(index);
        index
    }

    fn mark_chat_tool_ready(&mut self, index: usize) {
        // Already opened: argument-only deltas emit immediately via flush path.
        if self.chat_tool_opened.contains(&index) {
            self.ready_tool_indices.insert(index);
            return;
        }
        // First emit must wait for both name and real id. Synthetic ids are
        // reserved for finish-time fallback when a legacy stream never sends id.
        let has_name = self
            .chat_tool_names
            .get(&index)
            .is_some_and(|name| !name.trim().is_empty());
        let has_id = self
            .chat_tool_ids
            .get(&index)
            .is_some_and(|id| !id.is_empty());
        if has_name && has_id {
            self.ready_tool_indices.insert(index);
        }
    }

    /// Emit tools with complete identity in ascending index order (CS#5310).
    /// After a tool is opened, further argument deltas for that index emit immediately.
    fn flush_ready_tool_calls(&mut self) -> Vec<UnifiedStreamEvent> {
        let mut out = Vec::new();
        loop {
            // Drain already-opened tools that have pending argument deltas (any order OK after open).
            let opened_pending: Vec<usize> = self
                .ready_tool_indices
                .iter()
                .copied()
                .filter(|index| self.chat_tool_opened.contains(index))
                .collect();
            for index in opened_pending {
                self.ready_tool_indices.remove(&index);
                if self
                    .chat_tool_arguments
                    .get(&index)
                    .is_some_and(|args| !args.is_empty())
                {
                    out.push(self.emit_chat_tool_call(index));
                }
            }

            if !self
                .ready_tool_indices
                .contains(&self.next_tool_index_to_add)
            {
                break;
            }
            let index = self.next_tool_index_to_add;
            self.ready_tool_indices.remove(&index);
            out.push(self.emit_chat_tool_call(index));
            self.chat_tool_opened.insert(index);
            self.next_tool_index_to_add = self.next_tool_index_to_add.saturating_add(1);
        }
        out
    }

    /// On finish: emit remaining ready tools sorted by index even if gaps remain.
    fn flush_ready_tool_calls_force(&mut self) -> Vec<UnifiedStreamEvent> {
        let mut out = self.flush_ready_tool_calls();
        for index in self.force_ready_chat_tool_indices() {
            self.ready_tool_indices.insert(index);
        }
        let remaining: Vec<usize> = self.ready_tool_indices.iter().copied().collect();
        for index in remaining {
            self.ready_tool_indices.remove(&index);
            out.push(self.emit_chat_tool_call(index));
            self.chat_tool_opened.insert(index);
            self.next_tool_index_to_add = self.next_tool_index_to_add.max(index.saturating_add(1));
        }
        out
    }

    fn force_ready_chat_tool_indices(&self) -> Vec<usize> {
        let mut indices = self
            .chat_tool_names
            .iter()
            .filter_map(|(index, name)| {
                (!name.trim().is_empty() && !self.chat_tool_opened.contains(index))
                    .then_some(*index)
            })
            .collect::<Vec<_>>();
        indices.sort_unstable();
        indices
    }

    fn emit_chat_tool_call(&mut self, index: usize) -> UnifiedStreamEvent {
        let arguments = self.chat_tool_arguments.remove(&index).unwrap_or_default();
        let extra_content = self.chat_tool_extra_content.remove(&index);
        UnifiedStreamEvent::ToolCall {
            index,
            id: self
                .chat_tool_ids
                .get(&index)
                .filter(|id| !id.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("call_{index}")),
            tool_type: self
                .chat_tool_types
                .get(&index)
                .cloned()
                .unwrap_or_else(|| TOOL_TYPE_FUNCTION.to_string()),
            name: self
                .chat_tool_names
                .get(&index)
                .cloned()
                .unwrap_or_default(),
            arguments,
            extra_content,
        }
    }

    fn parse_chat_content_delta(&mut self, delta: &str) -> Vec<UnifiedStreamEvent> {
        let (reasoning, text) = self.chat_inline_think.push(delta);
        inline_think_events(reasoning, text)
    }

    fn flush_chat_inline_think_at_boundary(&mut self) -> Vec<UnifiedStreamEvent> {
        let (reasoning, text) = self.chat_inline_think.flush();
        inline_think_events(reasoning, text)
    }

    fn parse_responses(
        &mut self,
        event_name: Option<&str>,
        value: Value,
    ) -> Vec<UnifiedStreamEvent> {
        let event_type = event_name
            .filter(|name| !name.is_empty())
            .or_else(|| value.get("type").and_then(Value::as_str))
            .unwrap_or_default();
        match event_type {
            "response.created" => {
                let response = value.get("response").unwrap_or(&value);
                vec![UnifiedStreamEvent::Start {
                    id: response
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("resp_gateway")
                        .to_string(),
                    model: response
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }]
            }
            "response.output_text.delta" => {
                let Some(text) = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                else {
                    return Vec::new();
                };
                let aliases = responses_streamed_aliases(
                    ResponsesStreamedPartKind::Text,
                    value.get("item_id").and_then(Value::as_str),
                    value.get("output_index").and_then(Value::as_u64),
                    value
                        .get("content_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                );
                append_responses_streamed_part(&mut self.responses_streamed_parts, &aliases, text);
                self.responses_seen_output = true;
                vec![UnifiedStreamEvent::TextDelta(text.to_string())]
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                let Some(text) = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                else {
                    return Vec::new();
                };
                let (kind, index_field) = if event_type == "response.reasoning_summary_text.delta" {
                    (ResponsesStreamedPartKind::Summary, "summary_index")
                } else {
                    (ResponsesStreamedPartKind::Reasoning, "content_index")
                };
                let aliases = responses_streamed_aliases(
                    kind,
                    value.get("item_id").and_then(Value::as_str),
                    value.get("output_index").and_then(Value::as_u64),
                    value.get(index_field).and_then(Value::as_u64).unwrap_or(0),
                );
                append_responses_streamed_part(&mut self.responses_streamed_parts, &aliases, text);
                self.responses_seen_output = true;
                vec![UnifiedStreamEvent::ReasoningDelta(text.to_string())]
            }
            "response.output_text.done" | "response.content_part.done" => {
                let complete = if event_type == "response.output_text.done" {
                    value.get("text").and_then(Value::as_str)
                } else {
                    let part = value.get("part").unwrap_or(&Value::Null);
                    match part.get("type").and_then(Value::as_str) {
                        Some("refusal") => part.get("refusal").and_then(Value::as_str),
                        _ => part.get("text").and_then(Value::as_str),
                    }
                };
                let Some(complete) = complete else {
                    return Vec::new();
                };
                let aliases = responses_streamed_aliases(
                    ResponsesStreamedPartKind::Text,
                    value.get("item_id").and_then(Value::as_str),
                    value.get("output_index").and_then(Value::as_u64),
                    value
                        .get("content_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                );
                let missing = recover_responses_streamed_part(
                    &mut self.responses_streamed_parts,
                    &aliases,
                    complete,
                );
                if missing.is_empty() {
                    Vec::new()
                } else {
                    self.responses_seen_output = true;
                    vec![UnifiedStreamEvent::TextDelta(missing)]
                }
            }
            "response.reasoning_summary_text.done" | "response.reasoning_text.done" => {
                let Some(complete) = value.get("text").and_then(Value::as_str) else {
                    return Vec::new();
                };
                let (kind, index_field) = if event_type == "response.reasoning_summary_text.done" {
                    (ResponsesStreamedPartKind::Summary, "summary_index")
                } else {
                    (ResponsesStreamedPartKind::Reasoning, "content_index")
                };
                let aliases = responses_streamed_aliases(
                    kind,
                    value.get("item_id").and_then(Value::as_str),
                    value.get("output_index").and_then(Value::as_u64),
                    value.get(index_field).and_then(Value::as_u64).unwrap_or(0),
                );
                let missing = recover_responses_streamed_part(
                    &mut self.responses_streamed_parts,
                    &aliases,
                    complete,
                );
                if missing.is_empty() {
                    Vec::new()
                } else {
                    self.responses_seen_output = true;
                    vec![UnifiedStreamEvent::ReasoningDelta(missing)]
                }
            }
            "response.output_item.added" => {
                let item = value.get("item").unwrap_or(&value);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                if item_type == "reasoning" {
                    return item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .filter(|signature| !signature.is_empty())
                        .map(|signature| {
                            self.responses_seen_output = true;
                            vec![UnifiedStreamEvent::ReasoningSignature {
                                signature: encode_signature(
                                    SignatureProvider::OpenAiResponses,
                                    signature,
                                ),
                            }]
                        })
                        .unwrap_or_default();
                }
                if item_type != "function_call" && item_type != "custom_tool_call" {
                    return Vec::new();
                }
                self.responses_seen_output = true;
                let key = item
                    .get("id")
                    .or_else(|| value.get("item_id"))
                    .or_else(|| item.get("call_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("call_0")
                    .to_string();
                let index = value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let extra_content = tool_call_extra_content(item);
                if extra_content.is_some() {
                    self.responses_extra_forwarded.insert(key.clone());
                }
                let state = SourceToolState {
                    index,
                    id: item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or(&key)
                        .to_string(),
                    tool_type: if item_type == "custom_tool_call" {
                        TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string()
                    } else {
                        TOOL_TYPE_FUNCTION.to_string()
                    },
                    name: item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    arguments: String::new(),
                    emitted_arguments_len: 0,
                    arguments_done: false,
                    arguments_from_start: false,
                    extra_content: None,
                };
                // Emit tool header (id+name) on added for both function and custom tools so
                // sparse streams without deltas still surface the call to target writers.
                let event = UnifiedStreamEvent::ToolCall {
                    index: state.index,
                    id: state.id.clone(),
                    tool_type: state.tool_type.clone(),
                    name: state.name.clone(),
                    arguments: String::new(),
                    extra_content,
                };
                self.responses_tool_by_item.insert(key, state);
                vec![event]
            }
            "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
                let key = value
                    .get("item_id")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("call_id").and_then(Value::as_str))
                    .unwrap_or("call_0")
                    .to_string();
                let delta = value
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                {
                    let state = self
                        .responses_tool_by_item
                        .entry(key.clone())
                        .or_insert_with(|| SourceToolState {
                            index: value
                                .get("output_index")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as usize,
                            id: key.clone(),
                            tool_type: if event_name.unwrap_or_default()
                                == "response.custom_tool_call_input.delta"
                            {
                                TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string()
                            } else {
                                TOOL_TYPE_FUNCTION.to_string()
                            },
                            ..Default::default()
                        });
                    if state.arguments_done {
                        return Vec::new();
                    }
                    if !delta.is_empty() {
                        self.responses_seen_output = true;
                    }
                    state.arguments.push_str(&delta);
                }
                self.emit_responses_tool_arguments_progress(&key, false)
            }
            "response.function_call_arguments.done" | "response.custom_tool_call_input.done" => {
                let key = value
                    .get("item_id")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("call_id").and_then(Value::as_str))
                    .unwrap_or("call_0")
                    .to_string();
                if let Some(state) = self.responses_tool_by_item.get_mut(&key) {
                    if let Some(arguments) = value
                        .get("arguments")
                        .or_else(|| value.get("input"))
                        .and_then(Value::as_str)
                        .filter(|arguments| !arguments.is_empty())
                    {
                        // Prefer the complete snapshot when non-empty; never let an empty
                        // done snapshot erase previously streamed deltas.
                        state.arguments = arguments.to_string();
                    }
                }
                self.emit_responses_tool_arguments_progress(&key, true)
            }
            "response.output_item.done" => {
                let item = value.get("item").unwrap_or(&value);
                let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                let item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("item_id").and_then(Value::as_str));
                let output_index = value.get("output_index").and_then(Value::as_u64);
                if item_type == "message" {
                    let Some(content) = item.get("content") else {
                        return Vec::new();
                    };
                    return self.recover_responses_message_content(content, item_id, output_index);
                }
                if item_type == "reasoning" {
                    let mut out =
                        self.recover_responses_reasoning_parts(item, item_id, output_index);
                    let has_encrypted_content = item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .is_some_and(|signature| !signature.is_empty());
                    if let Some(signature) = item
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .filter(|signature| !signature.is_empty())
                    {
                        self.responses_seen_output = true;
                        out.push(UnifiedStreamEvent::ReasoningSignature {
                            signature: encode_signature(
                                SignatureProvider::OpenAiResponses,
                                signature,
                            ),
                        });
                    }
                    let has_non_empty_content = item
                        .get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|content| !content.is_empty());
                    if has_encrypted_content || has_non_empty_content {
                        if let Some(envelope) = encode_responses_reasoning_item(item) {
                            self.responses_seen_output = true;
                            out.push(UnifiedStreamEvent::ReasoningEnvelope {
                                envelope,
                                encrypted: has_encrypted_content,
                            });
                        }
                    }
                    return out;
                }
                if item_type == "function_call" || item_type == "custom_tool_call" {
                    let key = item
                        .get("id")
                        .or_else(|| value.get("item_id"))
                        .or_else(|| item.get("call_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("call_0")
                        .to_string();
                    let pending_extra = if self.responses_extra_forwarded.contains(&key) {
                        None
                    } else {
                        tool_call_extra_content(item)
                    };
                    if let Some(state) = self.responses_tool_by_item.get_mut(&key) {
                        if let Some(arguments) = item
                            .get("arguments")
                            .or_else(|| item.get("input"))
                            .and_then(Value::as_str)
                        {
                            if !arguments.is_empty() {
                                state.arguments = arguments.to_string();
                            }
                        }
                        if let Some(name) = item.get("name").and_then(Value::as_str) {
                            if !name.is_empty() {
                                state.name = name.to_string();
                            }
                        }
                        if let Some(extra_content) = pending_extra {
                            if state.extra_content.is_none() {
                                state.extra_content = Some(extra_content);
                            }
                        }
                    } else if let Some(extra_content) = pending_extra {
                        // The tool was already closed by arguments.done; surface a
                        // late extra_content once without repeating arguments.
                        self.responses_extra_forwarded.insert(key.clone());
                        let tool_index = value
                            .get("output_index")
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as usize;
                        return vec![UnifiedStreamEvent::ToolCall {
                            index: tool_index,
                            id: item
                                .get("call_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                                .unwrap_or(&key)
                                .to_string(),
                            tool_type: if item_type == "custom_tool_call" {
                                TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string()
                            } else {
                                TOOL_TYPE_FUNCTION.to_string()
                            },
                            name: item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            arguments: String::new(),
                            extra_content: Some(extra_content),
                        }];
                    }
                    return self.emit_responses_tool_arguments_progress(&key, true);
                }
                Vec::new()
            }
            "response.failed" => {
                let response = value.get("response").unwrap_or(&value);
                let error = response
                    .get("error")
                    .filter(|error| !error.is_null())
                    .unwrap_or(response);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|message| !message.trim().is_empty())
                    .map(ToString::to_string)
                    .or_else(|| error.as_str().map(ToString::to_string))
                    .unwrap_or_else(|| "Response failed".to_string());
                let code = stream_code_from_explicit_or_type(
                    error.get("code"),
                    error.get("type"),
                    "response_error",
                );
                let error_type = error_type_from_payload(error);
                vec![UnifiedStreamEvent::StreamError {
                    code,
                    message,
                    error_type,
                }]
            }
            "response.completed"
            | "response.cancelled"
            | "response.canceled"
            | "response.incomplete" => {
                let response = value.get("response").unwrap_or(&value);
                let output_items = response.get("output").and_then(Value::as_array);
                let mut backfill = Vec::new();
                if let Some(items) = output_items {
                    for (array_index, item) in items.iter().enumerate() {
                        let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
                        let item_id = item.get("id").and_then(Value::as_str);
                        let output_index = item
                            .get("output_index")
                            .and_then(Value::as_u64)
                            .unwrap_or(array_index as u64);
                        match item_type {
                            "message" => {
                                if let Some(content) = item.get("content") {
                                    backfill.extend(self.recover_responses_message_content(
                                        content,
                                        item_id,
                                        Some(output_index),
                                    ));
                                }
                            }
                            "reasoning" => {
                                backfill.extend(self.recover_responses_reasoning_parts(
                                    item,
                                    item_id,
                                    Some(output_index),
                                ));
                            }
                            "function_call" | "custom_tool_call" => {
                                let key = item
                                    .get("id")
                                    .or_else(|| item.get("call_id"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("call_0")
                                    .to_string();
                                let pending_extra = if self.responses_extra_forwarded.contains(&key)
                                {
                                    None
                                } else {
                                    tool_call_extra_content(item)
                                };
                                if let Some(state) = self.responses_tool_by_item.get_mut(&key) {
                                    if let Some(extra_content) = pending_extra {
                                        if state.extra_content.is_none() {
                                            state.extra_content = Some(extra_content);
                                        }
                                        // The Chat target finishes on the following
                                        // terminal event with usage, so forward the late
                                        // extra_content before Finish instead of relying
                                        // on the EOF flush.
                                        backfill.extend(
                                            self.emit_responses_tool_arguments_progress(&key, true),
                                        );
                                    }
                                } else if let Some(extra_content) = pending_extra {
                                    // The tool was already closed by arguments.done; surface
                                    // a late extra_content once before Finish without
                                    // repeating arguments.
                                    self.responses_extra_forwarded.insert(key.clone());
                                    backfill.push(UnifiedStreamEvent::ToolCall {
                                        index: output_index as usize,
                                        id: item
                                            .get("call_id")
                                            .or_else(|| item.get("id"))
                                            .and_then(Value::as_str)
                                            .unwrap_or(&key)
                                            .to_string(),
                                        tool_type: if item_type == "custom_tool_call" {
                                            TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string()
                                        } else {
                                            TOOL_TYPE_FUNCTION.to_string()
                                        },
                                        name: item
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .to_string(),
                                        arguments: String::new(),
                                        extra_content: Some(extra_content),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let has_tool_call = !self.responses_tool_by_item.is_empty()
                    || output_items
                        .map(|items| {
                            items.iter().any(|item| {
                                matches!(
                                    item.get("type").and_then(Value::as_str),
                                    Some("function_call") | Some("custom_tool_call")
                                )
                            })
                        })
                        .unwrap_or(false);
                let incomplete_reason = response
                    .pointer("/incomplete_details/reason")
                    .and_then(Value::as_str);
                let is_incomplete = event_type == "response.incomplete"
                    || response.get("status").and_then(Value::as_str) == Some("incomplete");
                if is_incomplete && incomplete_reason != Some("content_filter") {
                    let has_zero_usage = response
                        .get("usage")
                        .is_some_and(is_zero_chat_usage_placeholder);
                    let output_is_empty = output_items.is_none_or(|items| items.is_empty());
                    if has_zero_usage
                        && !self.responses_seen_output
                        && !has_tool_call
                        && output_is_empty
                    {
                        return vec![UnifiedStreamEvent::StreamError {
                            code: "incomplete_empty_response".to_string(),
                            message: "Upstream returned an incomplete empty response with zero token usage"
                                .to_string(),
                            error_type: None,
                        }];
                    }
                }
                let reason = match event_type {
                    "response.cancelled" | "response.canceled" => Some("cancelled".to_string()),
                    "response.incomplete" => Some(if incomplete_reason == Some("content_filter") {
                        "content_filter".to_string()
                    } else {
                        "length".to_string()
                    }),
                    _ => response
                        .get("status")
                        .and_then(Value::as_str)
                        .map(|status| match status {
                            "failed" => "error",
                            "canceled" | "cancelled" => "cancelled",
                            "incomplete" => {
                                if incomplete_reason == Some("content_filter") {
                                    "content_filter"
                                } else {
                                    "length"
                                }
                            }
                            _ if has_tool_call => "tool_calls",
                            _ => "stop",
                        })
                        .map(ToString::to_string),
                };
                // completed + status=failed is still a protocol failure terminal.
                if reason.as_deref() == Some("error") {
                    let error = response
                        .get("error")
                        .filter(|error| !error.is_null())
                        .unwrap_or(response);
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .filter(|message| !message.trim().is_empty())
                        .map(ToString::to_string)
                        .or_else(|| error.as_str().map(ToString::to_string))
                        .unwrap_or_else(|| "Response failed".to_string());
                    let code = stream_code_from_explicit_or_type(
                        error.get("code"),
                        error.get("type"),
                        "response_error",
                    );
                    let error_type = error_type_from_payload(error);
                    return vec![UnifiedStreamEvent::StreamError {
                        code,
                        message,
                        error_type,
                    }];
                }
                backfill.push(UnifiedStreamEvent::Finish {
                    reason,
                    usage: response.get("usage").cloned(),
                    service_tier: None,
                    dropped_tool_calls: 0,
                });
                backfill
            }
            _ => Vec::new(),
        }
    }

    fn parse_anthropic(
        &mut self,
        event_name: Option<&str>,
        value: Value,
    ) -> Vec<UnifiedStreamEvent> {
        match event_name
            .or_else(|| value.get("type").and_then(Value::as_str))
            .unwrap_or_default()
        {
            "error" => {
                let error = value
                    .get("error")
                    .filter(|error| !error.is_null())
                    .unwrap_or(&value);
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|message| !message.trim().is_empty())
                    .map(ToString::to_string)
                    .or_else(|| error.as_str().map(ToString::to_string))
                    .unwrap_or_else(|| "stream error".to_string());
                let code = stream_code_from_explicit_or_type(
                    error.get("code"),
                    error.get("type"),
                    "stream_error",
                );
                let error_type = error_type_from_payload(error);
                vec![UnifiedStreamEvent::StreamError {
                    code,
                    message,
                    error_type,
                }]
            }
            "message_start" => {
                let message = value.get("message").unwrap_or(&value);
                if let Some(usage) = message.get("usage").cloned() {
                    self.anthropic_replaceable_usage_keys =
                        anthropic_replaceable_usage_keys(&usage);
                    self.pending_anthropic_usage = Some(usage);
                    self.anthropic_usage_input_corrected = false;
                }
                vec![UnifiedStreamEvent::Start {
                    id: message
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("msg_gateway")
                        .to_string(),
                    model: message
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                }]
            }
            "content_block_start" => {
                let block = value.get("content_block").unwrap_or(&Value::Null);
                if block
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(is_anthropic_provider_local_stream_block)
                {
                    return vec![UnifiedStreamEvent::RawAnthropicContentBlock {
                        block: block.clone(),
                    }];
                }
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    // Some Anthropic-compatible providers put the complete input
                    // in `content_block_start` and send no `partial_json` deltas;
                    // keep it so the call is not lost at `content_block_stop`.
                    let initial_arguments = block
                        .get("input")
                        .filter(|input| input.as_object().is_some_and(|object| !object.is_empty()))
                        .and_then(|input| serde_json::to_string(input).ok())
                        .unwrap_or_default();
                    let arguments_from_start = !initial_arguments.is_empty();
                    self.anthropic_tool_by_block.insert(
                        index,
                        SourceToolState {
                            index,
                            id: block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            tool_type: TOOL_TYPE_FUNCTION.to_string(),
                            name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_string(),
                            arguments: initial_arguments,
                            emitted_arguments_len: 0,
                            arguments_done: false,
                            arguments_from_start,
                            extra_content: None,
                        },
                    );
                }
                Vec::new()
            }
            "content_block_delta" => {
                if let Some(text) = value.pointer("/delta/text").and_then(Value::as_str) {
                    return vec![UnifiedStreamEvent::TextDelta(text.to_string())];
                }
                if let Some(thinking) = value.pointer("/delta/thinking").and_then(Value::as_str) {
                    return vec![UnifiedStreamEvent::ReasoningDelta(thinking.to_string())];
                }
                if let Some(signature) = value.pointer("/delta/signature").and_then(Value::as_str) {
                    return vec![UnifiedStreamEvent::ReasoningSignature {
                        signature: encode_signature(SignatureProvider::Anthropic, signature),
                    }];
                }
                if let Some(partial_json) =
                    value.pointer("/delta/partial_json").and_then(Value::as_str)
                {
                    let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                    if let Some(state) = self.anthropic_tool_by_block.get_mut(&index) {
                        if state.arguments_from_start {
                            return Vec::new();
                        }
                        state.arguments.push_str(partial_json);
                        return vec![UnifiedStreamEvent::ToolCall {
                            index: state.index,
                            id: state.id.clone(),
                            tool_type: state.tool_type.clone(),
                            name: state.name.clone(),
                            arguments: partial_json.to_string(),
                            extra_content: None,
                        }];
                    }
                }
                Vec::new()
            }
            "message_delta" => {
                if let Some(usage) = value.get("usage") {
                    let (merged, corrected_input) = merge_anthropic_stream_usage(
                        self.pending_anthropic_usage.as_ref(),
                        &self.anthropic_replaceable_usage_keys,
                        self.anthropic_usage_input_corrected,
                        usage,
                    );
                    self.pending_anthropic_usage = Some(merged);
                    self.anthropic_usage_input_corrected |= corrected_input;
                }
                let Some(reason) = value
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                    .filter(|reason| !reason.trim().is_empty())
                else {
                    return Vec::new();
                };
                let mapped_reason = match reason {
                    "max_tokens" | "model_context_window_exceeded" => "length",
                    "tool_use" => "tool_calls",
                    "refusal" => "refusal",
                    "pause_turn" => "pause_turn",
                    "stop_sequence" => "stop_sequence",
                    _ => "stop",
                };
                let usage = self
                    .pending_anthropic_usage
                    .take()
                    .map(|usage| anthropic_usage_value_to_unified(&usage));
                let mut out = self.finish_anthropic();
                out.push(UnifiedStreamEvent::Finish {
                    reason: Some(mapped_reason.to_string()),
                    usage,
                    service_tier: None,
                    dropped_tool_calls: 0,
                });
                out
            }
            "content_block_stop" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(mut state) = self.anthropic_tool_by_block.remove(&index) else {
                    return Vec::new();
                };
                // Deltas were already forwarded as ToolCall fragments; a
                // complete input from `content_block_start` (or a tool with no
                // arguments at all) still needs one event so the target writer
                // creates the tool item.
                if !state.arguments_from_start && !state.arguments.is_empty() {
                    return Vec::new();
                }
                vec![UnifiedStreamEvent::ToolCall {
                    index: state.index,
                    id: state.id,
                    tool_type: state.tool_type,
                    name: state.name,
                    arguments: std::mem::take(&mut state.arguments),
                    extra_content: None,
                }]
            }
            "message_stop" => {
                self.terminal_seen = true;
                let mut out = self.finish_anthropic();
                if let Some(usage) = self.pending_anthropic_usage.take() {
                    out.push(UnifiedStreamEvent::Finish {
                        reason: None,
                        usage: Some(anthropic_usage_value_to_unified(&usage)),
                        service_tier: None,
                        dropped_tool_calls: 0,
                    });
                }
                out
            }
            _ => Vec::new(),
        }
    }

    fn parse_gemini(&mut self, value: Value) -> Vec<UnifiedStreamEvent> {
        if value
            .get("responseId")
            .and_then(Value::as_str)
            .is_some_and(|response_id| response_id.trim().is_empty())
        {
            return vec![UnifiedStreamEvent::StreamError {
                code: "invalid_response".to_string(),
                message: "Gemini stream responseId is empty".to_string(),
                error_type: None,
            }];
        }

        let mut out = Vec::new();
        out.push(UnifiedStreamEvent::Start {
            id: value
                .get("responseId")
                .and_then(Value::as_str)
                .unwrap_or("gemini_gateway")
                .to_string(),
            model: value
                .get("modelVersion")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        });

        // Safety-only blocked streams: promptFeedback.blockReason without candidates.
        if let Some(block_reason) = value
            .pointer("/promptFeedback/blockReason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
        {
            let message = value
                .pointer("/promptFeedback/blockReasonMessage")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty())
                .unwrap_or("Response blocked by Gemini safety filters");
            out.push(UnifiedStreamEvent::TextDelta(format!(
                "[blocked:{block_reason}] {message}"
            )));
            out.push(UnifiedStreamEvent::Finish {
                reason: Some("refusal".to_string()),
                usage: gemini_stream_usage(value.get("usageMetadata")),
                service_tier: None,
                dropped_tool_calls: 0,
            });
            return out;
        }

        if let Some(candidate) = value
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
        {
            if let Some(parts) = candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
            {
                let visible_text = parts
                    .iter()
                    .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<String>();
                if !visible_text.is_empty() {
                    let delta = if visible_text.len() > self.gemini_accumulated_text.len()
                        && visible_text.starts_with(&self.gemini_accumulated_text)
                    {
                        visible_text[self.gemini_accumulated_text.len()..].to_string()
                    } else {
                        visible_text.clone()
                    };
                    if !delta.is_empty() {
                        out.push(UnifiedStreamEvent::TextDelta(delta));
                    }
                    self.gemini_accumulated_text = visible_text;
                }
                if let Some(signature) = parts
                    .iter()
                    .filter(|part| part.get("thought").and_then(Value::as_bool) == Some(true))
                    .find_map(gemini_part_thought_signature)
                {
                    out.push(UnifiedStreamEvent::ReasoningSignature {
                        signature: encode_signature(SignatureProvider::Gemini, signature),
                    });
                }
                let reasoning_text = parts
                    .iter()
                    .filter(|part| part.get("thought").and_then(Value::as_bool) == Some(true))
                    .filter_map(|part| part.get("text").and_then(Value::as_str))
                    .collect::<String>();
                if !reasoning_text.is_empty() {
                    let delta = if reasoning_text.len() > self.gemini_accumulated_reasoning.len()
                        && reasoning_text.starts_with(&self.gemini_accumulated_reasoning)
                    {
                        reasoning_text[self.gemini_accumulated_reasoning.len()..].to_string()
                    } else {
                        reasoning_text.clone()
                    };
                    if !delta.is_empty() {
                        out.push(UnifiedStreamEvent::ReasoningDelta(delta));
                    }
                    self.gemini_accumulated_reasoning = reasoning_text;
                }
                for part in parts {
                    if part.get("functionCall").is_none() {
                        continue;
                    }
                    self.gemini_seen_tool_call = true;
                    // Keep only tool snapshots until finish; text/reasoning
                    // continue streaming. Re-emitting a closed JSON args object
                    // would concatenate two objects in Chat/Responses clients.
                    merge_gemini_function_call_part(&mut self.gemini_pending_tool_parts, part);
                }
            }
            if let Some(finish_reason) = candidate
                .get("finishReason")
                .and_then(Value::as_str)
                .filter(|reason| !reason.trim().is_empty())
            {
                out.extend(self.flush_gemini_tool_calls());
                out.push(UnifiedStreamEvent::Finish {
                    reason: gemini_finish_to_openai_finish(
                        Some(finish_reason),
                        self.gemini_seen_tool_call,
                    ),
                    usage: gemini_stream_usage(value.get("usageMetadata")),
                    service_tier: None,
                    dropped_tool_calls: 0,
                });
            }
        }
        if (out.is_empty() || matches!(out.as_slice(), [UnifiedStreamEvent::Start { .. }]))
            && value.get("usageMetadata").is_some()
            && value
                .get("candidates")
                .and_then(Value::as_array)
                .is_none_or(|candidates| candidates.is_empty())
        {
            out.extend(self.flush_gemini_tool_calls());
            out.push(UnifiedStreamEvent::Finish {
                reason: Some(
                    if self.gemini_seen_tool_call {
                        "tool_calls"
                    } else {
                        "stop"
                    }
                    .to_string(),
                ),
                usage: gemini_stream_usage(value.get("usageMetadata")),
                service_tier: None,
                dropped_tool_calls: 0,
            });
        }
        out
    }

    fn recover_responses_message_content(
        &mut self,
        content: &Value,
        item_id: Option<&str>,
        output_index: Option<u64>,
    ) -> Vec<UnifiedStreamEvent> {
        let mut out = Vec::new();
        if let Some(complete) = content.as_str() {
            let aliases = responses_streamed_aliases(
                ResponsesStreamedPartKind::Text,
                item_id,
                output_index,
                0,
            );
            let missing = recover_responses_streamed_part(
                &mut self.responses_streamed_parts,
                &aliases,
                complete,
            );
            if !missing.is_empty() {
                self.responses_seen_output = true;
                out.push(UnifiedStreamEvent::TextDelta(missing));
            }
            return out;
        }
        let Some(parts) = content.as_array() else {
            return out;
        };
        for (part_index, part) in parts.iter().enumerate() {
            let part_type = part.get("type").and_then(Value::as_str).unwrap_or_default();
            let complete = match part_type {
                "output_text" | "text" => part.get("text").and_then(Value::as_str),
                "refusal" => part.get("refusal").and_then(Value::as_str),
                _ => None,
            };
            let Some(complete) = complete else {
                continue;
            };
            let aliases = responses_streamed_aliases(
                ResponsesStreamedPartKind::Text,
                item_id,
                output_index,
                part_index as u64,
            );
            let missing = recover_responses_streamed_part(
                &mut self.responses_streamed_parts,
                &aliases,
                complete,
            );
            if !missing.is_empty() {
                self.responses_seen_output = true;
                out.push(UnifiedStreamEvent::TextDelta(missing));
            }
        }
        out
    }

    fn recover_responses_reasoning_parts(
        &mut self,
        item: &Value,
        item_id: Option<&str>,
        output_index: Option<u64>,
    ) -> Vec<UnifiedStreamEvent> {
        let mut out = Vec::new();
        for (field, kind) in [
            ("summary", ResponsesStreamedPartKind::Summary),
            ("content", ResponsesStreamedPartKind::Reasoning),
        ] {
            let Some(value) = item.get(field) else {
                continue;
            };
            if let Some(complete) = value.as_str() {
                let aliases = responses_streamed_aliases(kind, item_id, output_index, 0);
                let missing = recover_responses_streamed_part(
                    &mut self.responses_streamed_parts,
                    &aliases,
                    complete,
                );
                if !missing.is_empty() {
                    self.responses_seen_output = true;
                    out.push(UnifiedStreamEvent::ReasoningDelta(missing));
                }
                continue;
            }
            let Some(parts) = value.as_array() else {
                continue;
            };
            for (part_index, part) in parts.iter().enumerate() {
                let complete = part
                    .get("text")
                    .and_then(Value::as_str)
                    .or_else(|| part.as_str());
                let Some(complete) = complete else {
                    continue;
                };
                let aliases = responses_streamed_aliases(
                    kind,
                    item_id,
                    output_index,
                    part_index as u64,
                );
                let missing = recover_responses_streamed_part(
                    &mut self.responses_streamed_parts,
                    &aliases,
                    complete,
                );
                if !missing.is_empty() {
                    self.responses_seen_output = true;
                    out.push(UnifiedStreamEvent::ReasoningDelta(missing));
                }
            }
        }
        out
    }

    fn flush_gemini_tool_calls(&mut self) -> Vec<UnifiedStreamEvent> {
        let mut events = Vec::new();
        for part in self.gemini_pending_tool_parts.drain(..) {
            let function_call = &part["functionCall"];
            let index = self.gemini_next_tool_index;
            self.gemini_next_tool_index += 1;
            if let Some(signature) = gemini_part_thought_signature(&part) {
                events.push(UnifiedStreamEvent::ToolCallSignature {
                    index,
                    signature: encode_signature(SignatureProvider::Gemini, signature),
                });
            }
            let function_name = function_call
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let mut arguments = function_call
                .get("args")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !self.gemini_tool_schema_hints.is_empty() {
                rectify_gemini_tool_call_args(
                    &function_name,
                    &mut arguments,
                    &self.gemini_tool_schema_hints,
                );
            }
            events.push(UnifiedStreamEvent::ToolCall {
                index,
                id: function_call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(synthesize_gemini_tool_id),
                tool_type: TOOL_TYPE_FUNCTION.to_string(),
                name: function_name,
                arguments: arguments.to_string(),
                extra_content: None,
            });
        }
        events
    }
}

fn gemini_stream_usage(usage_metadata: Option<&Value>) -> Option<Value> {
    usage_metadata.map(|usage| llm_usage_to_unified_value(&gemini_usage_to_llm(Some(usage))))
}

fn llm_usage_to_unified_value(usage: &Usage) -> Value {
    let mut value = json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": if usage.total_tokens == 0 {
            usage.prompt_tokens.saturating_add(usage.completion_tokens)
        } else {
            usage.total_tokens
        },
    });
    if usage.cached_tokens > 0 || usage.cache_write_tokens > 0 {
        let mut details = json!({});
        if usage.cached_tokens > 0 {
            details["cached_tokens"] = json!(usage.cached_tokens);
        }
        if usage.cache_write_tokens > 0 {
            details["cache_write_tokens"] = json!(usage.cache_write_tokens);
        }
        value["prompt_tokens_details"] = details;
    }
    if usage.reasoning_tokens > 0 {
        value["completion_tokens_details"] = json!({
            "reasoning_tokens": usage.reasoning_tokens
        });
    }
    value
}

const ANTHROPIC_INPUT_USAGE_KEYS: [&str; 4] = [
    "input_tokens",
    "cache_creation_input_tokens",
    "cache_read_input_tokens",
    "cache_creation",
];

fn is_anthropic_input_usage_key(key: &str) -> bool {
    ANTHROPIC_INPUT_USAGE_KEYS.contains(&key)
}

/// Input/cache keys whose `message_start` value carries no measurement yet:
/// absent, null, or numeric zero. Those placeholders accept any later positive
/// snapshot; a positive start value is the measurement and only accepts a
/// smaller correction (never a larger stale value).
fn anthropic_replaceable_usage_keys(usage: &Value) -> BTreeSet<String> {
    ANTHROPIC_INPUT_USAGE_KEYS
        .iter()
        .filter(|key| match usage.get(**key) {
            None | Some(Value::Null) => true,
            Some(value) => value.as_u64() == Some(0),
        })
        .map(|key| (*key).to_string())
        .collect()
}

/// Merge one `message_delta.usage` block into the accumulated snapshot.
///
/// Returns the merged usage and whether an authoritative `message_start` input
/// count was replaced by a smaller `message_delta` correction.
///
/// Anthropic defines `message_delta.usage` as the cumulative total, but
/// Anthropic-compatible providers disagree on what `message_start` carries:
/// some report the whole context window there (e.g. 26,161) and the
/// corrected fresh input only in `message_delta` (6,737 + 51,968 cached).
/// A block is treated atomically: its `input_tokens` decides whether the block
/// is adopted, so fresh and cached counts never come from two different
/// snapshots (cc-switch `from_claude_stream_events`).
fn merge_anthropic_stream_usage(
    start: Option<&Value>,
    replaceable_input_keys: &BTreeSet<String>,
    input_corrected_by_delta: bool,
    delta: &Value,
) -> (Value, bool) {
    let mut merged = start.cloned().unwrap_or_else(|| json!({}));
    let Some(merged_object) = merged.as_object_mut() else {
        return (delta.clone(), false);
    };
    let Some(delta_object) = delta.as_object() else {
        return (merged, false);
    };

    let current_input_tokens = merged_object
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let start_input_is_authoritative = start.is_some()
        && !replaceable_input_keys.contains("input_tokens")
        && current_input_tokens > 0;

    let block_input_tokens = delta_object.get("input_tokens").and_then(Value::as_u64);
    let adopted_input_tokens = match block_input_tokens {
        // No usable count in this block: input stays, output counters merge below.
        None | Some(0) => None,
        // Placeholder start (zero/absent) or no message_start at all: fill it.
        Some(tokens) if !start_input_is_authoritative => Some(tokens),
        // The correction: only a smaller positive count replaces an estimate.
        Some(tokens) if tokens < current_input_tokens => Some(tokens),
        // A repeat of the already-corrected count may still carry the final
        // cache counters; a larger count is stale noise.
        Some(tokens) if input_corrected_by_delta && tokens == current_input_tokens => Some(tokens),
        Some(_) => None,
    };
    // A positive count that lost the comparison is a stale block: its cache
    // counters belong to the same outdated snapshot and must not overwrite the
    // corrected ones. `input_tokens: 0` is not stale — a fully cached turn
    // reports no fresh input, and its cache counters are the real measurement.
    let block_rejected =
        block_input_tokens.is_some_and(|tokens| tokens > 0) && adopted_input_tokens.is_none();
    // Vertex reports cache counters only in a trailing block that repeats the
    // authoritative start input. Such a block is neither a correction nor
    // stale: it may fill cache buckets the start left empty, but never a real
    // start measurement.
    let equal_uncorrected_input = block_input_tokens == Some(current_input_tokens)
        && current_input_tokens > 0
        && adopted_input_tokens.is_none();

    for (key, value) in delta_object {
        if is_anthropic_input_usage_key(key) {
            if (block_rejected && !equal_uncorrected_input) || key == "input_tokens" {
                continue;
            }
            let replaceable = start.is_none() || replaceable_input_keys.contains(key);
            // `cache_creation` is the TTL breakdown object; the other cache keys
            // are non-negative integers. Anything else (null, negatives, strings)
            // is ignored instead of silently zeroing a valid start count.
            if key == "cache_creation" {
                let creation_tokens_replaceable = start.is_none()
                    || replaceable_input_keys.contains("cache_creation_input_tokens");
                let delta_reports_creation = delta_object
                    .get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .is_some_and(|tokens| tokens > 0)
                    || ["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"]
                        .iter()
                        .any(|field| {
                            value
                                .get(*field)
                                .and_then(Value::as_u64)
                                .is_some_and(|tokens| tokens > 0)
                        });
                let adopt = match adopted_input_tokens {
                    Some(_) => value.is_object(),
                    // Equal-input block: adopt the TTL breakdown only when the
                    // start had no write measurement and this block reports
                    // positive writes, so a stale or unrelated object cannot
                    // replace existing 1h detail.
                    None => {
                        equal_uncorrected_input
                            && value.is_object()
                            && creation_tokens_replaceable
                            && delta_reports_creation
                    }
                };
                if adopt {
                    merged_object.insert(key.clone(), value.clone());
                }
                continue;
            }
            let legal_snapshot_value = value.as_u64().is_some();
            let adopt = match adopted_input_tokens {
                Some(_) => legal_snapshot_value,
                // Block without a usable input count: keep the placeholder rule
                // and only fill what the start left empty with a positive value.
                None => replaceable && value.as_u64().is_some_and(|tokens| tokens > 0),
            };
            if adopt {
                merged_object.insert(key.clone(), value.clone());
            }
            continue;
        }
        // Output and provider-specific counters take the latest non-null value.
        if !value.is_null() {
            merged_object.insert(key.clone(), value.clone());
        }
    }
    if let Some(tokens) = adopted_input_tokens {
        merged_object.insert("input_tokens".to_string(), json!(tokens));
    }
    let corrected_authoritative_input = start_input_is_authoritative && adopted_input_tokens.is_some();
    (merged, corrected_authoritative_input)
}

fn anthropic_usage_value_to_unified(usage: &Value) -> Value {
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    // Thinking is a breakdown of `output_tokens`, never an extra output
    // count. Keep the total as reported and only carry the detail.
    let reasoning = usage
        .pointer("/output_tokens_details/thinking_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    llm_usage_to_unified_value(&Usage {
        prompt_tokens: input.saturating_add(cached).saturating_add(cache_creation),
        completion_tokens: output,
        total_tokens: input
            .saturating_add(cached)
            .saturating_add(cache_creation)
            .saturating_add(output),
        cached_tokens: cached,
        cache_write_tokens: cache_creation,
        reasoning_tokens: reasoning,
    })
}

fn unified_value_to_usage(usage: &Value) -> Usage {
    let prompt_tokens = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion_tokens = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));
    // Some relays hardcode the earlier cache fields to `0` while the real
    // count sits in a later slot (cc-switch #8041). Only fall through on
    // absent or non-positive values so a genuine `0` still wins when every
    // slot is zero.
    let positive = |path: &str| {
        usage
            .pointer(path)
            .and_then(Value::as_u64)
            .filter(|count| *count > 0)
    };
    let cached_tokens = positive("/prompt_tokens_details/cached_tokens")
        .or_else(|| positive("/input_tokens_details/cached_tokens"))
        .or_else(|| positive("/cache_read_input_tokens"))
        .or_else(|| positive("/cached_tokens"))
        .or_else(|| positive("/prompt_cache_hit_tokens"))
        .unwrap_or(0);
    let cache_write_tokens = positive("/prompt_tokens_details/cache_write_tokens")
        .or_else(|| positive("/input_tokens_details/cache_write_tokens"))
        .or_else(|| positive("/prompt_tokens_details/cache_creation_tokens"))
        .or_else(|| positive("/input_tokens_details/cache_creation_tokens"))
        .or_else(|| positive("/cache_creation_input_tokens"))
        .or_else(|| positive("/cache_write_tokens"))
        .unwrap_or(0);
    let reasoning_tokens = positive("/completion_tokens_details/reasoning_tokens")
        .or_else(|| positive("/output_tokens_details/reasoning_tokens"))
        .or_else(|| positive("/reasoning_tokens"))
        .unwrap_or(0);
    Usage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cached_tokens,
        cache_write_tokens,
        reasoning_tokens,
    }
}

fn unified_usage_to_gemini_metadata(usage: Option<Value>) -> Option<Value> {
    usage.map(|value| llm_usage_to_gemini(Some(&unified_value_to_usage(&value))))
}

fn inline_think_events(
    reasoning: Option<String>,
    text: Option<String>,
) -> Vec<UnifiedStreamEvent> {
    let mut out = Vec::new();
    if let Some(reasoning) = reasoning.filter(|text| !text.is_empty()) {
        out.push(UnifiedStreamEvent::ReasoningDelta(reasoning));
    }
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        out.push(UnifiedStreamEvent::TextDelta(text));
    }
    out
}

fn extract_mistral_thinking_part_text(part: &Value) -> String {
    if let Some(thinking) = part.get("thinking") {
        match thinking {
            Value::String(text) => return text.clone(),
            Value::Array(items) => {
                let mut out = String::new();
                for item in items {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        out.push_str(text);
                    } else if let Some(text) = item.as_str() {
                        out.push_str(text);
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
            _ => {}
        }
    }
    part.get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn gemini_part_thought_signature(part: &Value) -> Option<&str> {
    part.get("thoughtSignature")
        .or_else(|| part.get("thought_signature"))
        .and_then(Value::as_str)
        .filter(|signature| !signature.is_empty())
}

/// `message_start` usage. Anthropic clients read the prompt count from this
/// frame, which exists before an OpenAI-style upstream reports its trailing
/// usage, so a converted stream fills it with the request estimate instead of
/// the fixed `1` placeholder. The final `message_delta` still carries the
/// upstream's real counts.
fn anthropic_start_usage(estimated_prompt_tokens: Option<u64>) -> Value {
    json!({
        "input_tokens": estimated_prompt_tokens.unwrap_or(1),
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
        "output_tokens": 1
    })
}

fn chat_usage_to_anthropic(usage: Option<&Value>) -> Value {
    let usage = usage.unwrap_or(&Value::Null);
    let parsed = unified_value_to_usage(usage);
    let cache_write = parsed.cache_write_tokens;
    let cached_tokens = parsed.cached_tokens;
    let mut value = json!({
        "input_tokens": parsed.prompt_tokens.saturating_sub(cached_tokens).saturating_sub(cache_write),
        "cache_creation_input_tokens": cache_write,
        "cache_read_input_tokens": cached_tokens,
        "output_tokens": parsed.completion_tokens
    });
    // `completion_tokens` already contains thinking; the Anthropic details
    // block only breaks it down for consumers that read it.
    if parsed.reasoning_tokens > 0 {
        value["output_tokens_details"] = json!({
            "thinking_tokens": parsed.reasoning_tokens
        });
    }
    value
}

fn direct_custom_tool_item_id(call_id: &str) -> String {
    if call_id.starts_with("ctc") {
        call_id.to_string()
    } else if call_id.is_empty() {
        "ctc_0".to_string()
    } else {
        format!("ctc_{call_id}")
    }
}

fn direct_custom_tool_added_item(item_id: &str, status: &str, call_id: &str, name: &str) -> Value {
    json!({
        "id": item_id,
        "type": "custom_tool_call",
        "status": status,
        "call_id": call_id,
        "name": name,
        "input": ""
    })
}

fn direct_custom_tool_done_item(
    item_id: &str,
    status: &str,
    call_id: &str,
    name: &str,
    input: &str,
) -> Value {
    json!({
        "id": item_id,
        "type": "custom_tool_call",
        "status": status,
        "call_id": call_id,
        "name": name,
        "input": custom_tool_input_from_chat_arguments(input)
    })
}

/// Whether a Responses tool call's accumulated arguments look executable.
///
/// Only consulted when the stream ends on an explicit token limit: Anthropic
/// still sends `content_block_stop` after the model is cut mid-arguments, so
/// the EOF open-block rule cannot tell this case apart. Custom and tool-search
/// calls travel through JSON wrappers; both the wrapper and its required field
/// must survive the cut.
fn responses_tool_arguments_complete(
    tool_type: &str,
    tool_name: &str,
    arguments: &str,
    context: Option<&CodexToolContext>,
) -> bool {
    if is_custom_tool_chat_name(tool_name, context) {
        // Codex wrapping presents a custom tool as `{"input": string}` over the
        // Chat wire; an object without a string `input` (e.g. `{}`) is not
        // executable, so the required field must survive the cut too.
        return serde_json::from_str::<Value>(arguments)
            .ok()
            .is_some_and(|value| value.get("input").and_then(Value::as_str).is_some());
    }
    if tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
        // A direct Responses custom tool (Chat-compat `response_custom_tool_call`)
        // carries the model's raw free text, not a JSON wrapper. Any non-empty
        // input is executable; requiring a JSON object would reject every cut.
        return !arguments.trim().is_empty();
    }
    if is_tool_search_chat_name(tool_name, context) {
        return serde_json::from_str::<Value>(arguments)
            .ok()
            .and_then(|value| {
                value
                    .get("query")
                    .and_then(Value::as_str)
                    .map(|query| !query.trim().is_empty())
            })
            .unwrap_or(false);
    }
    arguments.trim().is_empty() || serde_json::from_str::<Value>(arguments).is_ok()
}

fn trusted_chat_stream_usage(value: &Value) -> Option<Value> {
    let usage = value.get("usage").filter(|usage| !usage.is_null())?;
    // Even a usage-only chunk can carry the all-zero, empty, or all-null
    // placeholder some providers (ModelScope) pad every frame with. Trusting
    // one would finalize the stream before the real counts arrive; a genuine
    // usage object has at least one positive counter.
    if !chat_usage_has_positive_counter(usage) {
        return None;
    }
    Some(usage.clone())
}

/// Whether a Chat usage object carries at least one positive token counter.
/// Unlike `is_zero_chat_usage_placeholder` (which keeps its blacklist
/// semantics for the incomplete-empty-response check), this is the positive
/// trust gate for final stream usage.
fn chat_usage_has_positive_counter(usage: &Value) -> bool {
    const TOKEN_PATHS: &[&str] = &[
        "/prompt_tokens",
        "/input_tokens",
        "/completion_tokens",
        "/output_tokens",
        "/total_tokens",
        "/cached_tokens",
        "/cache_read_tokens",
        "/cache_read_input_tokens",
        "/cache_creation_tokens",
        "/cache_creation_input_tokens",
        "/prompt_cache_hit_tokens",
        "/prompt_cache_miss_tokens",
        "/reasoning_tokens",
        "/cache_creation/ephemeral_5m_input_tokens",
        "/cache_creation/ephemeral_1h_input_tokens",
        "/prompt_tokens_details/audio_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/prompt_tokens_details/cache_write_tokens",
        "/prompt_tokens_details/cache_creation_tokens",
        "/input_tokens_details/audio_tokens",
        "/input_tokens_details/cached_tokens",
        "/input_tokens_details/cache_write_tokens",
        "/input_tokens_details/cache_creation_tokens",
        "/completion_tokens_details/audio_tokens",
        "/completion_tokens_details/reasoning_tokens",
        "/completion_tokens_details/accepted_prediction_tokens",
        "/completion_tokens_details/rejected_prediction_tokens",
        "/output_tokens_details/audio_tokens",
        "/output_tokens_details/reasoning_tokens",
        "/output_tokens_details/accepted_prediction_tokens",
        "/output_tokens_details/rejected_prediction_tokens",
    ];
    TOKEN_PATHS.iter().any(|path| {
        usage
            .pointer(path)
            .and_then(Value::as_u64)
            .is_some_and(|count| count > 0)
    })
}

fn is_zero_chat_usage_placeholder(usage: &Value) -> bool {
    let Some(object) = usage.as_object() else {
        return false;
    };
    if object.is_empty() {
        return false;
    }

    let known_token_paths = [
        "/prompt_tokens",
        "/input_tokens",
        "/completion_tokens",
        "/output_tokens",
        "/total_tokens",
        "/prompt_tokens_details/audio_tokens",
        "/prompt_tokens_details/cached_tokens",
        "/input_tokens_details/audio_tokens",
        "/input_tokens_details/cached_tokens",
        "/completion_tokens_details/audio_tokens",
        "/completion_tokens_details/reasoning_tokens",
        "/completion_tokens_details/accepted_prediction_tokens",
        "/completion_tokens_details/rejected_prediction_tokens",
        "/output_tokens_details/audio_tokens",
        "/output_tokens_details/reasoning_tokens",
        "/output_tokens_details/accepted_prediction_tokens",
        "/output_tokens_details/rejected_prediction_tokens",
    ];

    let mut saw_token_field = false;
    for path in known_token_paths {
        let Some(value) = usage.pointer(path) else {
            continue;
        };
        let Some(count) = value.as_u64() else {
            continue;
        };
        saw_token_field = true;
        if count > 0 {
            return false;
        }
    }

    saw_token_field
}

fn chat_usage_to_responses(usage: Option<&Value>) -> Value {
    let usage = usage.unwrap_or(&Value::Null);
    let input_tokens = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output_tokens = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| input_tokens.saturating_add(output_tokens));
    // Same positive-only fallback order as `unified_value_to_usage` so the
    // Responses target never bills a stubbed `0` over a real later slot.
    let positive = |path: &str| {
        usage
            .pointer(path)
            .and_then(Value::as_u64)
            .filter(|count| *count > 0)
    };
    let cached_tokens = positive("/prompt_tokens_details/cached_tokens")
        .or_else(|| positive("/input_tokens_details/cached_tokens"))
        .or_else(|| positive("/cache_read_input_tokens"))
        .or_else(|| positive("/cached_tokens"))
        .or_else(|| positive("/prompt_cache_hit_tokens"))
        .unwrap_or(0);
    let cache_write_tokens = positive("/prompt_tokens_details/cache_write_tokens")
        .or_else(|| positive("/input_tokens_details/cache_write_tokens"))
        .or_else(|| positive("/prompt_tokens_details/cache_creation_tokens"))
        .or_else(|| positive("/input_tokens_details/cache_creation_tokens"))
        .or_else(|| positive("/cache_creation_input_tokens"))
        .or_else(|| positive("/cache_write_tokens"))
        .unwrap_or(0);
    let reasoning_tokens = positive("/completion_tokens_details/reasoning_tokens")
        .or_else(|| positive("/output_tokens_details/reasoning_tokens"))
        .or_else(|| positive("/reasoning_tokens"))
        .unwrap_or(0);

    let mut input_details = json!({
        "cached_tokens": cached_tokens
    });
    if cache_write_tokens > 0 {
        input_details["cache_write_tokens"] = json!(cache_write_tokens);
    }
    json!({
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "total_tokens": total_tokens,
        "input_tokens_details": input_details,
        "output_tokens_details": {
            "reasoning_tokens": reasoning_tokens
        }
    })
}

fn anthropic_stop_reason(reason: &str) -> &'static str {
    match reason {
        "length" | "max_tokens" | "model_context_window_exceeded" => "max_tokens",
        "tool_calls" | "function_call" | "tool_use" => "tool_use",
        "refusal" | "content_filter" | "sensitive" => "refusal",
        "pause_turn" => "pause_turn",
        "stop_sequence" => "stop_sequence",
        _ => "end_turn",
    }
}

/// Canonical service tier a source-dialect stream event confirmed, if any.
///
/// Accepts the same spellings and shapes the gateway's own usage collector
/// reads (`/service_tier` bare Chat chunk, `/response/service_tier` Responses
/// event) but with a local normalization table: the transformer layer must not
/// depend on the runtime `types` module, and only OpenAI-family dialects carry
/// the field. `default` / unknown values yield `None` — an upstream that never
/// implements the echo is indistinguishable from one that served standard.
fn confirmed_service_tier_from_value(value: &Value) -> Option<&'static str> {
    let tier = ["/service_tier", "/response/service_tier"]
        .iter()
        .find_map(|path| value.pointer(path)?.as_str())?;
    match tier.trim() {
        "priority" | "fast" => Some("fast"),
        "ultrafast" => Some("ultrafast"),
        _ => None,
    }
}

fn stream_error_from_value(
    event_name: Option<&str>,
    value: &Value,
) -> Option<(String, String, Option<String>)> {
    let is_error_event = event_name == Some("error")
        || value.get("event").and_then(Value::as_str) == Some("error")
        || value.get("type").and_then(Value::as_str) == Some("error");
    let error = value
        .get("error")
        .filter(|error| !error.is_null())
        .or_else(|| {
            value
                .pointer("/data/error")
                .filter(|error| !error.is_null())
        });

    if !is_error_event && error.is_none() {
        return None;
    }

    let error = error.unwrap_or(value);
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.get("message").and_then(Value::as_str))
        .filter(|message| !message.is_empty())
        .map(ToString::to_string)
        .or_else(|| error.as_str().map(ToString::to_string))
        .unwrap_or_else(|| {
            if error.is_object() || error.is_array() {
                error.to_string()
            } else {
                "stream error".to_string()
            }
        });
    let scanned_code =
        stream_code_from_explicit_or_type(error.get("code"), error.get("type"), "");
    let code = if scanned_code.is_empty() {
        stream_error_code_from_value(value.get("code")).unwrap_or_else(|| "stream_error".to_string())
    } else {
        scanned_code
    };
    let error_type = error_type_from_payload(error);

    Some((code, message, error_type))
}

/// Upstream `error.type` when it names a concrete error kind. The generic
/// envelope literal `"error"` (Anthropic `{"type":"error","error":{...}}`
/// outer shape) is not a concrete type.
fn error_type_from_payload(error: &Value) -> Option<String> {
    error
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|error_type| !error_type.is_empty() && *error_type != "error")
        .map(ToString::to_string)
}

fn stream_error_code_from_value(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => {
            let code = text.trim();
            (!code.is_empty() && code != "error").then(|| code.to_string())
        }
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Internal marker for an error whose upstream had no explicit code and only
/// reported `type: "rate_limit_error"`. Responses targets normalize it to
/// `rate_limit_exceeded`; other targets keep `rate_limit_error`.
const RATE_LIMIT_TYPE_ONLY_CODE: &str = "gateway_internal_type_rate_limit_error";

fn stream_code_from_explicit_or_type(
    code: Option<&Value>,
    error_type: Option<&Value>,
    fallback: &str,
) -> String {
    if let Some(code) = stream_error_code_from_value(code) {
        return code;
    }
    match stream_error_code_from_value(error_type) {
        Some(error_type) if error_type == "rate_limit_error" => {
            RATE_LIMIT_TYPE_ONLY_CODE.to_string()
        }
        Some(error_type) => error_type,
        None => fallback.to_string(),
    }
}

fn normalize_responses_error_code(code: String) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return "proxy_error".to_string();
    }
    if trimmed == RATE_LIMIT_TYPE_ONLY_CODE {
        return "rate_limit_exceeded".to_string();
    }
    trimmed.to_string()
}

fn responses_message_content_has_actionable_text(content: &Value) -> bool {
    match content {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(parts) => parts.iter().any(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                Some("output_text" | "text" | "refusal")
            ) && ["text", "refusal"].iter().any(|key| {
                part.get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty())
            })
        }),
        _ => false,
    }
}

#[derive(Debug, Default)]
struct TargetStreamState {
    sent_start: bool,
    finished: bool,
    id: String,
    model: String,
    /// Prompt estimate from the client request, used only for the
    /// client-visible Anthropic `message_start` usage.
    estimated_prompt_tokens: Option<u64>,
    next_anthropic_index: usize,
    open_anthropic_text: Option<usize>,
    open_anthropic_reasoning: Option<usize>,
    pending_anthropic_reasoning_signature: Option<String>,
    open_anthropic_tools: HashMap<usize, TargetAnthropicToolState>,
    open_anthropic_current_tool_index: Option<usize>,
    pending_anthropic_stop_reason: Option<String>,
    /// Chat targets delay a usage-less finish (mirroring Anthropic/Responses/
    /// Gemini targets) so a later real usage tail can be carried on the single
    /// terminal choice chunk. The more specific reason wins: `tool_calls` /
    /// `length` must survive a later generic `stop`.
    pending_chat_finish_reason: Option<String>,
    pending_chat_service_tier: Option<String>,
    /// Tracks Chat target tool indices already opened (`value = name_emitted`)
    /// so subsequent argument deltas omit repeated `id`/`type`/`name`.
    emitted_chat_tools: HashMap<usize, bool>,
    /// Pending `extra_content` (e.g. synthesized from a Gemini
    /// `ToolCallSignature`) for the next Chat tool_call chunk of a source tool.
    pending_chat_tool_extra: HashMap<usize, Value>,
    /// Source tool indices whose Chat tool_call chunk already carried
    /// `extra_content`, so later chunks never repeat it.
    emitted_chat_tool_extra: HashSet<usize>,
    /// Maps source tool indices (Responses `output_index`, Anthropic
    /// content-block index, …) onto the contiguous `0..n-1` Chat
    /// `tool_calls[].index` values clients use to assemble the call array.
    chat_tool_index_by_source: HashMap<usize, usize>,
    next_chat_tool_index: usize,
    seen_response_tools: HashMap<usize, TargetResponseToolState>,
    /// Indices of tools whose first delta arrived while a message item was
    /// open, mapped to the tool name seen so far (drives `phase`).
    responses_tools_started_after_text: HashMap<usize, String>,
    responses_next_output_index: usize,
    responses_reasoning_started: bool,
    responses_reasoning_done: bool,
    responses_reasoning_output_index: Option<usize>,
    responses_reasoning_summary_part_started: bool,
    responses_reasoning_summary: String,
    responses_reasoning_encrypted_content: Option<String>,
    responses_message_output_index: Option<usize>,
    responses_message_done: bool,
    responses_message_text: String,
    /// Message items already closed. A tool call closes the current message,
    /// so text after the call must become a new item instead of appending to
    /// the closed one.
    responses_completed_messages: Vec<(usize, Value)>,
    /// Set at EOF when the stream ended without a terminal event. Unclosed
    /// tools are marked incomplete and their full-input done events are
    /// suppressed.
    responses_truncated: bool,
    responses_truncated_tool_indices: Option<HashSet<usize>>,
    pending_responses_finish_reason: Option<String>,
    pending_responses_encrypted_content: Option<String>,
    /// Service tier the source stream confirmed, staged for the terminal
    /// `response.completed` snapshot this target renders.
    pending_responses_service_tier: Option<String>,
    /// True only for the Chat -> Responses conversion route.
    chat_to_responses: bool,
    /// Chat tool calls dropped because their names were missing/blank.
    dropped_tool_calls: usize,
    /// Usage to preserve on a `response.failed` emitted by the truncation gate.
    responses_failed_usage: Option<Value>,
    pending_gemini_reasoning_signature: Option<String>,
    pending_gemini_tool_signatures: HashMap<usize, String>,
    pending_gemini_tools: HashMap<usize, TargetGeminiToolState>,
    pending_gemini_finish_reason: Option<String>,
    gemini_seen_reasoning: bool,
    gemini_seen_tool: bool,
    gemini_emitted_signature: bool,
    codex_tool_context: Option<CodexToolContext>,
}

#[derive(Debug, Clone, Default)]
struct TargetAnthropicToolState {
    block_index: usize,
}

#[derive(Debug, Clone, Default)]
struct TargetResponseToolState {
    id: String,
    output_index: usize,
    tool_type: String,
    name: String,
    response_item_id: String,
    response_item_name: String,
    arguments: String,
    reasoning_content: String,
    extra_content: Option<Value>,
    done: bool,
    /// The stream ended before this tool block closed; its arguments may be
    /// partial, so the item is reported as incomplete.
    truncated: bool,
}

#[derive(Debug, Clone, Default)]
struct TargetGeminiToolState {
    id: String,
    tool_type: String,
    name: String,
    arguments: String,
}

impl TargetStreamState {
    fn with_conversion_context(context: ConversionContext) -> Self {
        Self {
            codex_tool_context: context.codex_tool_context,
            estimated_prompt_tokens: context.estimated_prompt_tokens,
            ..Default::default()
        }
    }

    fn write(&mut self, target: AiProtocol, event: UnifiedStreamEvent) -> Vec<Vec<u8>> {
        if let UnifiedStreamEvent::StreamError {
            code,
            message,
            error_type,
        } = event
        {
            return self.write_stream_error(target, code, message, error_type);
        }
        match target {
            AiProtocol::AnthropicMessages => self.write_anthropic(event),
            AiProtocol::OpenAiChat => self.write_chat(event),
            AiProtocol::OpenAiResponses => self.write_responses(event),
            AiProtocol::GeminiNative => self.write_gemini(event),
        }
    }

    fn finish(&mut self, target: AiProtocol) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        if target == AiProtocol::AnthropicMessages {
            let reason = if self.pending_anthropic_stop_reason.is_some() {
                None
            } else {
                Some("stop".to_string())
            };
            return self.finish_anthropic_message(reason, None, true);
        }
        if target == AiProtocol::OpenAiResponses {
            let reason = if self.pending_responses_finish_reason.is_some() {
                None
            } else {
                Some("stop".to_string())
            };
            return self.finish_responses_response(reason, None, true);
        }
        if target == AiProtocol::GeminiNative {
            return self.finish_gemini_response(None, None, true);
        }
        if target == AiProtocol::OpenAiChat {
            // EOF force-finalizes even when the upstream never sent usage.
            return self.write_chat_finish(None, None, None, true);
        }
        self.write(
            target,
            UnifiedStreamEvent::Finish {
                reason: Some("stop".to_string()),
                usage: None,
                service_tier: None,
                dropped_tool_calls: 0,
            },
        )
    }

    fn has_substantive_responses_output(&self) -> bool {
        self.responses_message_output_index.is_some()
            || !self.responses_message_text.is_empty()
            || !self.responses_completed_messages.is_empty()
            || !self.seen_response_tools.is_empty()
            || self.responses_reasoning_output_index.is_some()
            || !self.responses_reasoning_summary.is_empty()
            || self.pending_responses_encrypted_content.is_some()
    }

    /// Closes a truncated Responses stream: the response is incomplete and
    /// tools still open at EOF are marked incomplete. Tools already closed by
    /// `content_block_stop` keep their completed status.
    fn finish_truncated(
        &mut self,
        target: AiProtocol,
        truncated_tool_indices: Option<HashSet<usize>>,
    ) -> Vec<Vec<u8>> {
        if target != AiProtocol::OpenAiResponses || self.finished {
            return self.finish(target);
        }
        self.responses_truncated = true;
        self.responses_truncated_tool_indices = truncated_tool_indices;
        self.pending_responses_finish_reason = Some("length".to_string());
        self.finish_responses_response(None, None, true)
    }

    fn write_stream_error(
        &mut self,
        target: AiProtocol,
        code: String,
        message: String,
        error_type: Option<String>,
    ) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;
        if target == AiProtocol::OpenAiResponses {
            return self.write_responses_stream_error(code, message, error_type);
        }
        let code = if code == RATE_LIMIT_TYPE_ONLY_CODE {
            "rate_limit_error".to_string()
        } else {
            code
        };
        match target {
            AiProtocol::OpenAiResponses => unreachable!("handled above"),
            AiProtocol::AnthropicMessages => vec![sse_event(
                Some("error"),
                &json!({
                    "type": "error",
                    "error": {
                        "type": code,
                        "message": message
                    }
                }),
            )],
            AiProtocol::OpenAiChat => vec![sse_event(
                None,
                &json!({
                    "error": {
                        "message": message,
                        "type": code,
                        "code": code
                    }
                }),
            )],
            AiProtocol::GeminiNative => {
                vec![sse_event(None, &gemini_stream_error(&code, &message))]
            }
        }
    }

    fn write_responses_stream_error(
        &mut self,
        code: String,
        message: String,
        error_type: Option<String>,
    ) -> Vec<Vec<u8>> {
        let code = normalize_responses_error_code(code);
        if !self.sent_start {
            return vec![sse_event(
                Some("error"),
                &json!({
                    "type": "error",
                    "code": code,
                    "message": message
                }),
            )];
        }
        let error_type = error_type
            .as_deref()
            .map(str::trim)
            .filter(|error_type| !error_type.is_empty())
            .unwrap_or("server_error");
        let mut response = json!({
            "id": self.id,
            "object": "response",
            "status": "failed",
            "model": self.model,
            "output": self.completed_responses_output(),
            "error": {
                "type": error_type,
                "code": code,
                "message": message
            }
        });
        if let Some(usage) = self.responses_failed_usage.take() {
            response["usage"] = usage;
        }
        vec![sse_event(
            Some("response.failed"),
            &json!({
                "type": "response.failed",
                "response": response
            }),
        )]
    }

    fn remember_start(&mut self, id: String, model: String) {
        if !id.is_empty() {
            self.id = id;
        }
        if !model.is_empty() {
            self.model = model;
        }
        self.sent_start = true;
    }

    fn ensure_anthropic_start(&mut self) -> Option<Vec<u8>> {
        if self.sent_start {
            return None;
        }
        self.remember_start(String::new(), String::new());
        Some(sse_event(
            Some("message_start"),
            &json!({
                "type": "message_start",
                "message": {
                    "id": self.id,
                    "type": "message",
                    "role": "assistant",
                    "model": self.model,
                    "content": [],
                    "stop_reason": Value::Null,
                    "stop_sequence": Value::Null,
                    "usage": anthropic_start_usage(self.estimated_prompt_tokens)
                }
            }),
        ))
    }

    fn ensure_chat_start(&mut self) -> Vec<Vec<u8>> {
        if self.sent_start {
            return Vec::new();
        }
        self.remember_start(String::new(), String::new());
        vec![self.chat_chunk(json!({"role": "assistant"}), None)]
    }

    fn responses_start_events(&self) -> Vec<Vec<u8>> {
        let response = json!({
            "id": self.id,
            "object": "response",
            "status": "in_progress",
            "model": self.model,
            "output": []
        });
        vec![
            sse_event(
                Some("response.created"),
                &json!({
                    "type": "response.created",
                    "response": response
                }),
            ),
            sse_event(
                Some("response.in_progress"),
                &json!({
                    "type": "response.in_progress",
                    "response": response
                }),
            ),
        ]
    }

    fn ensure_responses_start(&mut self) -> Vec<Vec<u8>> {
        if self.sent_start {
            return Vec::new();
        }
        self.remember_start(String::new(), String::new());
        self.responses_start_events()
    }

    fn next_responses_output_index(&mut self) -> usize {
        let output_index = self.responses_next_output_index;
        self.responses_next_output_index += 1;
        output_index
    }

    fn responses_reasoning_item_id(&self) -> String {
        format!(
            "reasoning_{}",
            self.responses_reasoning_output_index.unwrap_or_default()
        )
    }

    fn responses_message_item_id(&self) -> String {
        let output_index = self.responses_message_output_index.unwrap_or_default();
        if self.id.is_empty() {
            format!("msg_gateway_{output_index}")
        } else {
            format!("msg_{}_{output_index}", self.id)
        }
    }

    fn ensure_responses_reasoning_item(&mut self, out: &mut Vec<Vec<u8>>) {
        out.extend(self.ensure_responses_start());
        if self.responses_reasoning_output_index.is_some() {
            return;
        }
        let output_index = self.next_responses_output_index();
        self.responses_reasoning_output_index = Some(output_index);
        self.responses_reasoning_started = true;
        let item_id = self.responses_reasoning_item_id();
        out.push(sse_event(
            Some("response.output_item.added"),
            &json!({
                "type": "response.output_item.added",
                "output_index": output_index,
                "item": {
                    "id": item_id,
                    "type": "reasoning",
                    "status": "in_progress",
                    "summary": []
                }
            }),
        ));
    }

    fn finish_responses_reasoning_item(&mut self, out: &mut Vec<Vec<u8>>) {
        if self.responses_reasoning_done
            || (!self.responses_reasoning_started
                && self.pending_responses_encrypted_content.is_none())
        {
            return;
        }
        self.ensure_responses_reasoning_item(out);
        let summary = if self.responses_reasoning_summary.is_empty() {
            Vec::new()
        } else {
            vec![json!({
                "type": "summary_text",
                "text": self.responses_reasoning_summary
            })]
        };
        let mut item = json!({
            "id": self.responses_reasoning_item_id(),
            "type": "reasoning",
            "status": "completed",
            "summary": summary
        });
        if let Some(encrypted_content) = self.pending_responses_encrypted_content.take() {
            self.responses_reasoning_encrypted_content = Some(encrypted_content.clone());
            item["encrypted_content"] = json!(encrypted_content);
        } else if let Some(encrypted_content) = &self.responses_reasoning_encrypted_content {
            item["encrypted_content"] = json!(encrypted_content);
        }
        let output_index = self.responses_reasoning_output_index.unwrap_or_default();
        if self.responses_reasoning_summary_part_started {
            out.push(sse_event(
                Some("response.reasoning_summary_text.done"),
                &json!({
                    "type": "response.reasoning_summary_text.done",
                    "item_id": self.responses_reasoning_item_id(),
                    "output_index": output_index,
                    "summary_index": 0,
                    "text": self.responses_reasoning_summary
                }),
            ));
            out.push(sse_event(
                Some("response.reasoning_summary_part.done"),
                &json!({
                    "type": "response.reasoning_summary_part.done",
                    "item_id": self.responses_reasoning_item_id(),
                    "output_index": output_index,
                    "summary_index": 0,
                    "part": {
                        "type": "summary_text",
                        "text": self.responses_reasoning_summary
                    }
                }),
            ));
        }
        out.push(sse_event(
            Some("response.output_item.done"),
            &json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item
            }),
        ));
        self.responses_reasoning_done = true;
        self.responses_reasoning_summary_part_started = false;
    }

    fn ensure_responses_message_item(&mut self, out: &mut Vec<Vec<u8>>) -> (String, usize) {
        out.extend(self.ensure_responses_start());
        if self.responses_message_output_index.is_none() {
            let output_index = self.next_responses_output_index();
            self.responses_message_output_index = Some(output_index);
            self.responses_message_done = false;
            self.responses_message_text.clear();
            let item_id = self.responses_message_item_id();
            out.push(sse_event(
                Some("response.output_item.added"),
                &json!({
                    "type": "response.output_item.added",
                    "output_index": output_index,
                    "item": {
                        "id": item_id,
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": []
                    }
                }),
            ));
            out.push(sse_event(
                Some("response.content_part.added"),
                &json!({
                    "type": "response.content_part.added",
                    "item_id": item_id,
                    "output_index": output_index,
                    "content_index": 0,
                    "part": {
                        "type": "output_text",
                        "annotations": [],
                        "text": ""
                    }
                }),
            ));
        }
        (
            self.responses_message_item_id(),
            self.responses_message_output_index.unwrap_or_default(),
        )
    }

    fn finish_responses_message_item(&mut self, out: &mut Vec<Vec<u8>>) {
        if self.responses_message_done {
            return;
        }
        let Some(output_index) = self.responses_message_output_index else {
            return;
        };
        let item_id = self.responses_message_item_id();
        let text = self.responses_message_text.clone();
        let content_part = json!({
            "type": "output_text",
            "annotations": [],
            "text": text.clone()
        });
        let mut item = json!({
            "id": item_id.clone(),
            "type": "message",
            "status": "completed",
            "role": "assistant",
            "content": [content_part.clone()]
        });
        if let Some(phase) = self.responses_message_phase() {
            item["phase"] = json!(phase);
        }
        out.push(sse_event(
            Some("response.output_text.done"),
            &json!({
                "type": "response.output_text.done",
                "item_id": item_id.clone(),
                "output_index": output_index,
                "content_index": 0,
                "text": text
            }),
        ));
        out.push(sse_event(
            Some("response.content_part.done"),
            &json!({
                "type": "response.content_part.done",
                "item_id": item_id,
                "output_index": output_index,
                "content_index": 0,
                "part": content_part
            }),
        ));
        out.push(sse_event(
            Some("response.output_item.done"),
            &json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item.clone()
            }),
        ));
        self.responses_completed_messages.push((output_index, item));
        self.responses_message_output_index = None;
        self.responses_message_text.clear();
        self.responses_message_done = false;
    }

    fn finish_responses_tool_items(&mut self, out: &mut Vec<Vec<u8>>) {
        let mut tools = self
            .seen_response_tools
            .iter()
            .filter_map(|(index, tool)| (!tool.done).then_some((*index, tool.output_index)))
            .collect::<Vec<_>>();
        tools.sort_by_key(|(_, output_index)| *output_index);
        let explicit_token_limit = matches!(
            self.pending_responses_finish_reason.as_deref(),
            Some("length" | "max_tokens" | "model_context_window_exceeded")
        );

        for (index, _) in tools {
            let Some(tool) = self.seen_response_tools.get_mut(&index) else {
                continue;
            };
            let truncated = if self.responses_truncated {
                self.responses_truncated_tool_indices
                    .as_ref()
                    .is_none_or(|indices| indices.contains(&index))
            } else if explicit_token_limit {
                !responses_tool_arguments_complete(
                    &tool.tool_type,
                    &tool.name,
                    &tool.arguments,
                    self.codex_tool_context.as_ref(),
                )
            } else {
                false
            };
            tool.done = true;
            tool.truncated = truncated;
            if truncated {
                // Codex dispatches every tool from `response.output_item.done`
                // without checking `status`. A truncated call must not look
                // executable: emit no done event at all. The item still shows
                // up in the terminal response with `status: incomplete`.
                continue;
            }
            let tool_id = tool.id.clone();
            let output_index = tool.output_index;
            let tool_type = tool.tool_type.clone();
            let tool_name = tool.name.clone();
            // Claude sometimes emits `pages: ""` for `Read`; Codex rejects the
            // empty value on replay, so the finalized arguments drop it (the
            // streamed deltas stay verbatim, matching cc-switch).
            let tool_arguments = sanitize_responses_function_arguments(&tool_name, &tool.arguments);
            tool.arguments = tool_arguments.clone();
            let tool_reasoning_content = tool.reasoning_content.clone();
            let tool_extra_content = tool.extra_content.clone();
            let response_item_id = tool.response_item_id.clone();
            let mut done_item = if tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
                direct_custom_tool_done_item(
                    &response_item_id,
                    "completed",
                    &tool_id,
                    &tool_name,
                    &tool_arguments,
                )
            } else {
                response_tool_done_item_from_chat_name(
                    &response_item_id,
                    "completed",
                    &tool_id,
                    &tool_name,
                    &tool_arguments,
                    self.codex_tool_context.as_ref(),
                )
            };
            if !tool_reasoning_content.trim().is_empty() {
                done_item["reasoning_content"] = json!(tool_reasoning_content);
            }
            if let Some(extra_content) = tool_extra_content
                .as_ref()
                .filter(|value| value.as_object().is_some_and(|map| !map.is_empty()))
            {
                done_item["extra_content"] = extra_content.clone();
            }
            let is_custom_tool = tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL
                || is_custom_tool_chat_name(&tool_name, self.codex_tool_context.as_ref());
            if is_custom_tool {
                let tool_input = custom_tool_input_from_chat_arguments(&tool_arguments);
                // Emit one full-input delta then done (flush semantics; no per-fragment unpack).
                if !tool_input.is_empty() {
                    out.push(sse_event(
                        Some("response.custom_tool_call_input.delta"),
                        &json!({
                            "type": "response.custom_tool_call_input.delta",
                            "item_id": response_item_id.clone(),
                            "output_index": output_index,
                            "delta": tool_input
                        }),
                    ));
                }
                out.push(sse_event(
                    Some("response.custom_tool_call_input.done"),
                    &json!({
                        "type": "response.custom_tool_call_input.done",
                        "item_id": response_item_id.clone(),
                        "output_index": output_index,
                        "input": tool_input
                    }),
                ));
                out.push(sse_event(
                    Some("response.output_item.done"),
                    &json!({
                        "type": "response.output_item.done",
                        "output_index": output_index,
                        "item": done_item
                    }),
                ));
            } else {
                out.push(sse_event(
                    Some("response.function_call_arguments.done"),
                    &json!({
                        "type": "response.function_call_arguments.done",
                        "item_id": response_item_id.clone(),
                        "output_index": output_index,
                        "arguments": tool_arguments.clone()
                    }),
                ));
                out.push(sse_event(
                    Some("response.output_item.done"),
                    &json!({
                        "type": "response.output_item.done",
                        "output_index": output_index,
                        "item": done_item
                    }),
                ));
            }
        }
    }

    fn responses_message_phase(&self) -> Option<&'static str> {
        if !self.chat_to_responses {
            return None;
        }
        let pending = self
            .pending_responses_finish_reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty());
        if matches!(
            pending,
            Some(
                "length"
                    | "max_tokens"
                    | "model_context_window_exceeded"
                    | "content_filter"
                    | "refusal"
                    | "sensitive"
                    | "cancelled"
                    | "canceled"
                    | "error"
            )
        ) {
            return None;
        }
        if self.has_valid_named_responses_tool()
            || self
                .responses_tools_started_after_text
                .values()
                .any(|name| !name.trim().is_empty())
        {
            return Some("commentary");
        }
        if pending == Some("stop") {
            return Some("final_answer");
        }
        None
    }

    fn has_valid_named_responses_tool(&self) -> bool {
        self.seen_response_tools
            .values()
            .any(|tool| !tool.name.trim().is_empty())
    }

    fn has_actionable_responses_output(&self) -> bool {
        if self.has_valid_named_responses_tool() {
            return true;
        }
        if self.responses_completed_messages.iter().any(|(_, item)| {
            item.get("content")
                .is_some_and(responses_message_content_has_actionable_text)
        }) {
            return true;
        }
        self.responses_message_output_index.is_some()
            && !self.responses_message_text.trim().is_empty()
    }

    fn responses_failed_event(
        &mut self,
        out: &mut Vec<Vec<u8>>,
        code: &str,
        message: &str,
        error_type: Option<&str>,
        usage: Option<&Value>,
    ) {
        let error_type = error_type
            .map(str::trim)
            .filter(|error_type| !error_type.is_empty())
            .unwrap_or("server_error");
        let mut response = json!({
            "id": self.id,
            "object": "response",
            "status": "failed",
            "model": self.model,
            "output": self.completed_responses_output(),
            "error": {
                "type": error_type,
                "code": code,
                "message": message
            }
        });
        if let Some(usage) = usage {
            response["usage"] = chat_usage_to_responses(Some(usage));
        }
        if let Some(service_tier) = self.pending_responses_service_tier.as_ref() {
            response["service_tier"] = json!(service_tier);
        }
        out.push(sse_event(
            Some("response.failed"),
            &json!({
                "type": "response.failed",
                "response": response
            }),
        ));
    }

    fn finish_responses_response(
        &mut self,
        reason: Option<String>,
        usage: Option<Value>,
        force: bool,
    ) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }

        let mut out = Vec::new();
        out.extend(self.ensure_responses_start());
        if let Some(reason) = reason {
            self.pending_responses_finish_reason = Some(reason);
        }
        self.finish_responses_reasoning_item(&mut out);
        self.finish_responses_message_item(&mut out);
        self.finish_responses_tool_items(&mut out);

        if usage.is_none() && !force {
            return out;
        }

        self.finished = true;
        let finish_reason = self
            .pending_responses_finish_reason
            .take()
            .unwrap_or_else(|| "stop".to_string());
        let truncated_or_failed = matches!(
            finish_reason.as_str(),
            "length"
                | "max_tokens"
                | "model_context_window_exceeded"
                | "content_filter"
                | "refusal"
                | "sensitive"
                | "cancelled"
                | "canceled"
                | "error"
        );
        if self.chat_to_responses && !truncated_or_failed {
            if self.dropped_tool_calls > 0 && !self.has_valid_named_responses_tool() {
                let message = format!(
                    "Upstream returned {} tool call(s) without a function name, leaving no usable tool call in this turn",
                    self.dropped_tool_calls
                );
                self.responses_failed_event(
                    &mut out,
                    "upstream_tool_call_dropped",
                    &message,
                    None,
                    usage.as_ref(),
                );
                return out;
            }
            if self.responses_reasoning_output_index.is_some()
                && !self.has_actionable_responses_output()
            {
                self.responses_failed_event(
                    &mut out,
                    "upstream_reasoning_only_turn",
                    "Upstream returned reasoning without any assistant message or tool call",
                    None,
                    usage.as_ref(),
                );
                return out;
            }
        }
        if finish_reason == "error" {
            let mut response = json!({
                "id": self.id,
                "object": "response",
                "status": "failed",
                "model": self.model,
                "output": self.completed_responses_output(),
                "error": {
                    "type": "server_error",
                    "code": "response_error",
                    "message": "Response failed"
                }
            });
            if let Some(usage) = usage.as_ref() {
                response["usage"] = chat_usage_to_responses(Some(usage));
            }
            out.push(sse_event(
                Some("response.failed"),
                &json!({
                    "type": "response.failed",
                    "response": response
                }),
            ));
            return out;
        }
        if finish_reason == "cancelled" || finish_reason == "canceled" {
            let mut response = json!({
                "id": self.id,
                "object": "response",
                "status": "canceled",
                "model": self.model,
                "output": self.completed_responses_output()
            });
            if let Some(usage) = usage.as_ref() {
                response["usage"] = chat_usage_to_responses(Some(usage));
            }
            out.push(sse_event(
                Some("response.cancelled"),
                &json!({
                    "type": "response.cancelled",
                    "response": response
                }),
            ));
            return out;
        }
        let incomplete_reason = match finish_reason.as_str() {
            "length" | "max_tokens" | "model_context_window_exceeded" => Some("max_output_tokens"),
            "content_filter" | "refusal" | "sensitive" => Some("content_filter"),
            _ => None,
        };
        let mut response = json!({
            "id": self.id,
            "object": "response",
            "status": if incomplete_reason.is_some() { "incomplete" } else { "completed" },
            "model": self.model,
            "output": self.completed_responses_output()
        });
        if let Some(reason) = incomplete_reason.as_ref() {
            response["incomplete_details"] = json!({ "reason": reason });
        }
        if let Some(usage) = usage.as_ref() {
            response["usage"] = chat_usage_to_responses(Some(usage));
        }
        if let Some(service_tier) = self.pending_responses_service_tier.as_ref() {
            // Re-render the source dialect's tier echo so the gateway's usage
            // collector (which observes this converted stream) still bills the
            // confirmed tier.
            response["service_tier"] = json!(service_tier);
        }
        // OpenAI's Responses protocol reports truncated output as
        // `response.incomplete`; `response.completed` with `status:
        // "incomplete"` is treated as a normal finish by Codex.
        let terminal_event = if incomplete_reason.is_some() {
            "response.incomplete"
        } else {
            "response.completed"
        };
        out.push(sse_event(
            Some(terminal_event),
            &json!({
                "type": terminal_event,
                "response": response
            }),
        ));
        out
    }

    fn responses_reasoning_output_item(&self) -> Option<Value> {
        self.responses_reasoning_output_index.map(|_| {
            let summary = if self.responses_reasoning_summary.is_empty() {
                Vec::new()
            } else {
                vec![json!({
                    "type": "summary_text",
                    "text": self.responses_reasoning_summary
                })]
            };
            let mut item = json!({
                "id": self.responses_reasoning_item_id(),
                "type": "reasoning",
                "status": if self.responses_reasoning_done { "completed" } else { "in_progress" },
                "summary": summary
            });
            if let Some(encrypted_content) = &self.responses_reasoning_encrypted_content {
                item["encrypted_content"] = json!(encrypted_content);
            } else if let Some(encrypted_content) = &self.pending_responses_encrypted_content {
                item["encrypted_content"] = json!(encrypted_content);
            }
            item
        })
    }

    fn responses_message_output_item(&self) -> Value {
        json!({
            "id": self.responses_message_item_id(),
            "type": "message",
            "status": if self.responses_message_done { "completed" } else { "in_progress" },
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "annotations": [],
                "text": self.responses_message_text
            }]
        })
    }

    fn responses_tool_output_item(&self, tool: &TargetResponseToolState) -> Value {
        let arguments = sanitize_responses_function_arguments(&tool.name, &tool.arguments);
        let mut item = response_tool_done_item_from_chat_name(
            &tool.response_item_id,
            if tool.truncated {
                "incomplete"
            } else if tool.done {
                "completed"
            } else {
                "in_progress"
            },
            &tool.id,
            &tool.name,
            &arguments,
            self.codex_tool_context.as_ref(),
        );
        if !tool.reasoning_content.trim().is_empty() {
            item["reasoning_content"] = json!(tool.reasoning_content);
        }
        if let Some(extra_content) = tool
            .extra_content
            .as_ref()
            .filter(|value| value.as_object().is_some_and(|map| !map.is_empty()))
        {
            item["extra_content"] = extra_content.clone();
        }
        item
    }

    fn append_reasoning_to_active_response_tools(&mut self, text: &str) -> bool {
        if text.trim().is_empty() {
            return false;
        }
        let mut appended = false;
        for tool in self
            .seen_response_tools
            .values_mut()
            .filter(|tool| !tool.done)
        {
            if tool.reasoning_content.is_empty() {
                tool.reasoning_content = text.trim_start().to_string();
            } else {
                tool.reasoning_content.push_str(text);
            }
            appended = true;
        }
        appended
    }

    fn completed_responses_output(&self) -> Vec<Value> {
        let mut output_items = Vec::new();
        if let Some(output_index) = self.responses_reasoning_output_index {
            if let Some(item) = self.responses_reasoning_output_item() {
                output_items.push((output_index, item));
            }
        }
        output_items.extend(self.responses_completed_messages.iter().cloned());
        if let Some(output_index) = self.responses_message_output_index {
            output_items.push((output_index, self.responses_message_output_item()));
        }
        for tool in self.seen_response_tools.values() {
            output_items.push((tool.output_index, self.responses_tool_output_item(tool)));
        }
        output_items.sort_by_key(|(output_index, _)| *output_index);
        output_items
            .into_iter()
            .map(|(_, item)| item)
            .collect::<Vec<_>>()
    }

    fn close_anthropic_text_block(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(index) = self.open_anthropic_text.take() {
            out.push(sse_event(
                Some("content_block_stop"),
                &json!({"type": "content_block_stop", "index": index}),
            ));
        }
    }

    fn close_anthropic_reasoning_block(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(index) = self.open_anthropic_reasoning.take() {
            if let Some(signature) = self.pending_anthropic_reasoning_signature.take() {
                out.push(sse_event(
                    Some("content_block_delta"),
                    &json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": {"type": "signature_delta", "signature": signature}
                    }),
                ));
            }
            out.push(sse_event(
                Some("content_block_stop"),
                &json!({"type": "content_block_stop", "index": index}),
            ));
        }
    }

    fn close_anthropic_tool_block(&mut self, out: &mut Vec<Vec<u8>>) {
        let Some(index) = self.open_anthropic_current_tool_index.take() else {
            return;
        };
        if let Some(state) = self.open_anthropic_tools.remove(&index) {
            out.push(sse_event(
                Some("content_block_stop"),
                &json!({"type": "content_block_stop", "index": state.block_index}),
            ));
        }
    }

    fn close_all_anthropic_tool_blocks(&mut self, out: &mut Vec<Vec<u8>>) {
        self.open_anthropic_current_tool_index = None;
        if self.open_anthropic_tools.is_empty() {
            return;
        }
        let mut remaining = self
            .open_anthropic_tools
            .drain()
            .map(|(_, state)| state.block_index)
            .collect::<Vec<_>>();
        remaining.sort_unstable();
        for block_index in remaining {
            out.push(sse_event(
                Some("content_block_stop"),
                &json!({"type": "content_block_stop", "index": block_index}),
            ));
        }
    }

    fn finish_anthropic_message(
        &mut self,
        reason: Option<String>,
        usage: Option<Value>,
        force: bool,
    ) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }

        let mut out = Vec::new();
        if let Some(start) = self.ensure_anthropic_start() {
            out.push(start);
        }
        if let Some(reason) = reason.as_deref() {
            self.pending_anthropic_stop_reason = Some(anthropic_stop_reason(reason).to_string());
        }

        self.close_anthropic_reasoning_block(&mut out);
        self.close_anthropic_text_block(&mut out);
        self.close_all_anthropic_tool_blocks(&mut out);
        self.flush_pending_anthropic_signature_block(&mut out);

        if usage.is_none() && !force {
            return out;
        }

        self.finished = true;
        let stop_reason = self
            .pending_anthropic_stop_reason
            .take()
            .unwrap_or_else(|| "end_turn".to_string());
        out.push(sse_event(
            Some("message_delta"),
            &json!({
                "type": "message_delta",
                "delta": {
                    "stop_reason": stop_reason,
                    "stop_sequence": Value::Null
                },
                "usage": chat_usage_to_anthropic(usage.as_ref())
            }),
        ));
        out.push(sse_event(
            Some("message_stop"),
            &json!({"type": "message_stop"}),
        ));
        out
    }

    fn flush_pending_anthropic_signature_block(&mut self, out: &mut Vec<Vec<u8>>) {
        let Some(signature) = self.pending_anthropic_reasoning_signature.take() else {
            return;
        };
        let index = self.next_anthropic_index;
        self.next_anthropic_index += 1;
        out.push(sse_event(
            Some("content_block_start"),
            &json!({
                "type": "content_block_start",
                "index": index,
                "content_block": {"type": "thinking", "thinking": ""}
            }),
        ));
        out.push(sse_event(
            Some("content_block_delta"),
            &json!({
                "type": "content_block_delta",
                "index": index,
                "delta": {"type": "signature_delta", "signature": signature}
            }),
        ));
        out.push(sse_event(
            Some("content_block_stop"),
            &json!({"type": "content_block_stop", "index": index}),
        ));
    }

    fn write_anthropic(&mut self, event: UnifiedStreamEvent) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        match event {
            UnifiedStreamEvent::Start { id, model } => {
                if !self.sent_start {
                    self.remember_start(id, model);
                    out.push(sse_event(
                        Some("message_start"),
                        &json!({
                            "type": "message_start",
                            "message": {
                                "id": self.id,
                                "type": "message",
                                "role": "assistant",
                                "model": self.model,
                                "content": [],
                                "stop_reason": Value::Null,
                                "stop_sequence": Value::Null,
                                "usage": anthropic_start_usage(self.estimated_prompt_tokens)
                            }
                        }),
                    ));
                }
            }
            UnifiedStreamEvent::TextDelta(text) => {
                if let Some(start) = self.ensure_anthropic_start() {
                    out.push(start);
                }
                self.close_anthropic_tool_block(&mut out);
                self.close_anthropic_reasoning_block(&mut out);
                if self.open_anthropic_text.is_none() {
                    self.flush_pending_anthropic_signature_block(&mut out);
                }
                if self.open_anthropic_text.is_none() {
                    let index = self.next_anthropic_index;
                    self.next_anthropic_index += 1;
                    self.open_anthropic_text = Some(index);
                    out.push(sse_event(
                        Some("content_block_start"),
                        &json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": {"type": "text", "text": ""}
                        }),
                    ));
                }
                let index = self.open_anthropic_text.unwrap_or(0);
                out.push(sse_event(
                    Some("content_block_delta"),
                    &json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": {"type": "text_delta", "text": text}
                    }),
                ));
            }
            UnifiedStreamEvent::ReasoningDelta(text) => {
                if let Some(start) = self.ensure_anthropic_start() {
                    out.push(start);
                }
                self.close_anthropic_tool_block(&mut out);
                self.close_anthropic_text_block(&mut out);
                if self.open_anthropic_reasoning.is_none() {
                    let index = self.next_anthropic_index;
                    self.next_anthropic_index += 1;
                    self.open_anthropic_reasoning = Some(index);
                    out.push(sse_event(
                        Some("content_block_start"),
                        &json!({
                            "type": "content_block_start",
                            "index": index,
                            "content_block": {"type": "thinking", "thinking": ""}
                        }),
                    ));
                }
                let index = self.open_anthropic_reasoning.unwrap_or(0);
                out.push(sse_event(
                    Some("content_block_delta"),
                    &json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": {"type": "thinking_delta", "thinking": text}
                    }),
                ));
            }
            UnifiedStreamEvent::ReasoningSignature { signature } => {
                if let Some(signature) =
                    decode_signature_for(SignatureProvider::Anthropic, &signature)
                {
                    self.pending_anthropic_reasoning_signature = Some(signature);
                }
            }
            UnifiedStreamEvent::ReasoningEnvelope { envelope, encrypted } => {
                if self.pending_anthropic_reasoning_signature.is_none() {
                    if self.open_anthropic_reasoning.is_some() || encrypted {
                        self.pending_anthropic_reasoning_signature = Some(envelope);
                    }
                }
            }
            UnifiedStreamEvent::ToolCallSignature { .. }
            | UnifiedStreamEvent::StreamError { .. } => {}
            UnifiedStreamEvent::RawAnthropicContentBlock { block } => {
                if let Some(start) = self.ensure_anthropic_start() {
                    out.push(start);
                }
                self.close_anthropic_text_block(&mut out);
                self.close_anthropic_reasoning_block(&mut out);
                self.close_anthropic_tool_block(&mut out);
                self.flush_pending_anthropic_signature_block(&mut out);
                let index = self.next_anthropic_index;
                self.next_anthropic_index += 1;
                out.push(sse_event(
                    Some("content_block_start"),
                    &json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": block
                    }),
                ));
                out.push(sse_event(
                    Some("content_block_stop"),
                    &json!({"type": "content_block_stop", "index": index}),
                ));
            }
            UnifiedStreamEvent::ToolCall {
                index,
                id,
                tool_type: _,
                name,
                arguments,
                extra_content: _,
            } => {
                if let Some(start) = self.ensure_anthropic_start() {
                    out.push(start);
                }
                self.close_anthropic_text_block(&mut out);
                self.close_anthropic_reasoning_block(&mut out);
                let is_new_tool = !self.open_anthropic_tools.contains_key(&index);
                if is_new_tool {
                    self.close_anthropic_tool_block(&mut out);
                }
                self.flush_pending_anthropic_signature_block(&mut out);
                if is_new_tool {
                    let block_index = self.next_anthropic_index;
                    self.next_anthropic_index += 1;
                    self.open_anthropic_tools
                        .insert(index, TargetAnthropicToolState { block_index });
                    self.open_anthropic_current_tool_index = Some(index);
                    let normalized_id = super::anthropic::normalize_anthropic_tool_use_id(&id);
                    out.push(sse_event(
                        Some("content_block_start"),
                        &json!({
                            "type": "content_block_start",
                            "index": block_index,
                            "content_block": {"type": "tool_use", "id": normalized_id, "name": name, "input": {}}
                        }),
                    ));
                }
                let block_index = self
                    .open_anthropic_tools
                    .get(&index)
                    .map(|state| state.block_index)
                    .unwrap_or(0);
                if !arguments.is_empty() {
                    out.push(sse_event(
                        Some("content_block_delta"),
                        &json!({
                            "type": "content_block_delta",
                            "index": block_index,
                            "delta": {"type": "input_json_delta", "partial_json": arguments}
                        }),
                    ));
                }
            }
            UnifiedStreamEvent::Finish {
                reason,
                usage,
                service_tier: _,
                dropped_tool_calls: _,
            } => {
                if reason.as_deref() == Some("error") {
                    return self.write_stream_error(
                        AiProtocol::AnthropicMessages,
                        "response_error".to_string(),
                        "Response failed".to_string(),
                        None,
                    );
                }
                // Anthropic has no `service_tier` response field to render it
                // into; the tier is OpenAI-family only.
                return self.finish_anthropic_message(reason, usage, false);
            }
        }
        out
    }

    fn write_chat(&mut self, event: UnifiedStreamEvent) -> Vec<Vec<u8>> {
        match event {
            UnifiedStreamEvent::Start { id, model } => {
                if self.sent_start {
                    return Vec::new();
                }
                self.remember_start(id, model);
                vec![self.chat_chunk(json!({"role": "assistant"}), None)]
            }
            UnifiedStreamEvent::TextDelta(text) => {
                let mut out = self.ensure_chat_start();
                out.push(self.chat_chunk(json!({"content": text}), None));
                out
            }
            UnifiedStreamEvent::ReasoningDelta(text) => {
                let mut out = self.ensure_chat_start();
                out.push(self.chat_chunk(json!({"reasoning_content": text}), None));
                out
            }
            UnifiedStreamEvent::ReasoningSignature { .. }
            | UnifiedStreamEvent::ReasoningEnvelope { .. }
            | UnifiedStreamEvent::RawAnthropicContentBlock { .. }
            | UnifiedStreamEvent::StreamError { .. } => Vec::new(),
            UnifiedStreamEvent::ToolCallSignature { index, signature } => {
                if let Some(extra_content) =
                    gemini_thought_signature_extra_content(&signature)
                {
                    if !self.emitted_chat_tool_extra.contains(&index) {
                        self.pending_chat_tool_extra
                            .entry(index)
                            .or_insert(extra_content);
                    }
                }
                Vec::new()
            }
            UnifiedStreamEvent::ToolCall {
                index,
                id,
                tool_type,
                name,
                arguments,
                extra_content,
            } => {
                let mut out = self.ensure_chat_start();
                // The source index is only an internal correlation key (a
                // Responses `output_index` also counts the message item, so the
                // first tool can be 1 or 2). Chat clients assemble tool calls
                // by array position and require contiguous indices from 0.
                let chat_index = self.chat_tool_index(index);
                let extra_content = self.chat_tool_extra_for_chunk(index, extra_content);
                if tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
                    let mut custom = json!({
                        "call_id": id.clone(),
                        "name": name.clone()
                    });
                    if !arguments.is_empty() {
                        custom["input"] = json!(arguments);
                    }
                    let mut tool_call_entry = json!({
                        "index": chat_index,
                        "id": id,
                        "type": TOOL_TYPE_RESPONSES_CUSTOM_TOOL,
                        "function": {"name": ""},
                        "response_custom_tool_call": custom
                    });
                    if let Some(extra_content) = extra_content {
                        tool_call_entry["extra_content"] = extra_content;
                    }
                    out.push(self.chat_chunk(
                        json!({
                            "tool_calls": [tool_call_entry]
                        }),
                        None,
                    ));
                    return out;
                }
                let is_first_chunk = !self.emitted_chat_tools.contains_key(&index);
                let sent_name = self.emitted_chat_tools.entry(index).or_insert(false);
                let mut function = json!({"arguments": arguments});
                if !name.is_empty() && !*sent_name {
                    function["name"] = json!(name);
                    *sent_name = true;
                }
                let mut tool_call_entry = json!({
                    "index": chat_index,
                    "function": function
                });
                if is_first_chunk {
                    if !id.is_empty() {
                        tool_call_entry["id"] = json!(id);
                    }
                    tool_call_entry["type"] = json!("function");
                }
                if let Some(extra_content) = extra_content {
                    tool_call_entry["extra_content"] = extra_content;
                }
                out.push(self.chat_chunk(
                    json!({
                        "tool_calls": [tool_call_entry]
                    }),
                    None,
                ));
                out
            }
            UnifiedStreamEvent::Finish {
                reason,
                usage,
                service_tier,
                dropped_tool_calls: _,
            } => self.write_chat_finish(reason, usage, service_tier, false),
        }
    }

    fn write_chat_finish(
        &mut self,
        reason: Option<String>,
        usage: Option<Value>,
        service_tier: Option<String>,
        force: bool,
    ) -> Vec<Vec<u8>> {
        if reason.as_deref() == Some("error") {
            return self.write_stream_error(
                AiProtocol::OpenAiChat,
                "response_error".to_string(),
                "Response failed".to_string(),
                None,
            );
        }
        if self.finished {
            return Vec::new();
        }
        // A Chat provider may report finish_reason before its final usage
        // chunk. Keep the reason staged (and emit nothing) until real usage
        // arrives or EOF force-finalizes; otherwise the terminal choice would
        // lose the upstream usage entirely.
        if usage.is_none() && !force {
            self.pending_chat_finish_reason =
                merge_chat_finish_reason(self.pending_chat_finish_reason.take(), reason);
            if let Some(service_tier) = service_tier {
                self.pending_chat_service_tier = Some(service_tier);
            }
            return Vec::new();
        }

        let reason = merge_chat_finish_reason(self.pending_chat_finish_reason.take(), reason);
        let service_tier = service_tier.or_else(|| self.pending_chat_service_tier.take());
        let mut out = self.ensure_chat_start();
        self.finished = true;
        // Chat target contract: usage/service_tier are metadata on the
        // terminal choice chunk, never a separate `choices: []` frame.
        // The OpenAI include_usage spec allows that empty-choices tail,
        // but strict clients (Antigravity's hub parser) reject the
        // whole turn on it. Normalize source-protocol usage keys
        // (input_tokens/output_tokens) into Chat shape; the tier echo
        // stays top-level so the gateway's usage collector — which
        // observes the converted stream — still bills it.
        let finish_reason = match reason.as_deref() {
            Some("length") | Some("max_tokens") | Some("model_context_window_exceeded") => "length",
            Some("tool_calls") => "tool_calls",
            Some("refusal") | Some("content_filter") | Some("sensitive") => "content_filter",
            Some("cancelled") | Some("canceled") => "cancelled",
            _ => "stop",
        };
        let mut finish_chunk = self.chat_chunk_value(json!({}), Some(finish_reason));
        if let Some(usage) = usage.as_ref() {
            finish_chunk["usage"] = llm_usage_to_unified_value(&unified_value_to_usage(usage));
        }
        if let Some(service_tier) = service_tier.as_ref() {
            finish_chunk["service_tier"] = json!(service_tier);
        }
        out.push(sse_event(None, &finish_chunk));
        out.push(sse_done());
        out
    }

    fn chat_chunk(&self, delta: Value, finish_reason: Option<&str>) -> Vec<u8> {
        sse_event(None, &self.chat_chunk_value(delta, finish_reason))
    }

    fn chat_chunk_value(&self, delta: Value, finish_reason: Option<&str>) -> Value {
        json!({
            "id": if self.id.is_empty() { "chatcmpl_gateway" } else { &self.id },
            "object": "chat.completion.chunk",
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason
            }]
        })
    }

    fn chat_tool_index(&mut self, source_index: usize) -> usize {
        if let Some(index) = self.chat_tool_index_by_source.get(&source_index) {
            return *index;
        }
        let index = self.next_chat_tool_index;
        self.next_chat_tool_index += 1;
        self.chat_tool_index_by_source.insert(source_index, index);
        index
    }

    /// Attach `extra_content` to the first Chat chunk of a tool call only:
    /// explicit event extra wins over a pending signature-derived value, and
    /// once emitted the source index is suppressed for later chunks.
    fn chat_tool_extra_for_chunk(
        &mut self,
        source_index: usize,
        event_extra_content: Option<Value>,
    ) -> Option<Value> {
        if self.emitted_chat_tool_extra.contains(&source_index) {
            self.pending_chat_tool_extra.remove(&source_index);
            return None;
        }
        let extra_content = event_extra_content
            .filter(|value| value.as_object().is_some_and(|object| !object.is_empty()))
            .or_else(|| self.pending_chat_tool_extra.remove(&source_index));
        if extra_content.is_some() {
            self.emitted_chat_tool_extra.insert(source_index);
        }
        extra_content
    }

    fn write_responses(&mut self, event: UnifiedStreamEvent) -> Vec<Vec<u8>> {
        match event {
            UnifiedStreamEvent::Start { id, model } => {
                if self.sent_start {
                    return Vec::new();
                }
                self.remember_start(id, model);
                self.responses_start_events()
            }
            UnifiedStreamEvent::TextDelta(text) => {
                let mut out = Vec::new();
                self.finish_responses_reasoning_item(&mut out);
                let (item_id, output_index) = self.ensure_responses_message_item(&mut out);
                self.responses_message_text.push_str(&text);
                out.push(sse_event(
                    Some("response.output_text.delta"),
                    &json!({
                        "type": "response.output_text.delta",
                        "delta": text,
                        "item_id": item_id,
                        "output_index": output_index,
                        "content_index": 0
                    }),
                ));
                out
            }
            UnifiedStreamEvent::ReasoningDelta(text) => {
                if self.append_reasoning_to_active_response_tools(&text) {
                    return Vec::new();
                }
                let mut out = Vec::new();
                self.ensure_responses_reasoning_item(&mut out);
                self.responses_reasoning_summary.push_str(&text);
                let item_id = self.responses_reasoning_item_id();
                let output_index = self.responses_reasoning_output_index.unwrap_or_default();
                if !self.responses_reasoning_summary_part_started {
                    self.responses_reasoning_summary_part_started = true;
                    out.push(sse_event(
                        Some("response.reasoning_summary_part.added"),
                        &json!({
                            "type": "response.reasoning_summary_part.added",
                            "item_id": item_id,
                            "output_index": output_index,
                            "summary_index": 0,
                            "part": {
                                "type": "summary_text"
                            }
                        }),
                    ));
                }
                out.push(sse_event(
                    Some("response.reasoning_summary_text.delta"),
                    &json!({
                        "type": "response.reasoning_summary_text.delta",
                        "delta": text,
                        "item_id": item_id,
                        "output_index": output_index,
                        "summary_index": 0
                    }),
                ));
                out
            }
            UnifiedStreamEvent::ReasoningSignature { signature } => {
                let Some(encrypted_content) =
                    responses_encrypted_content_from_signature(&signature)
                else {
                    return Vec::new();
                };
                let mut out = Vec::new();
                self.pending_responses_encrypted_content = Some(encrypted_content);
                self.ensure_responses_reasoning_item(&mut out);
                out
            }
            UnifiedStreamEvent::ToolCallSignature { .. }
            | UnifiedStreamEvent::ReasoningEnvelope { .. }
            | UnifiedStreamEvent::RawAnthropicContentBlock { .. }
            | UnifiedStreamEvent::StreamError { .. } => Vec::new(),
            UnifiedStreamEvent::ToolCall {
                index,
                id,
                tool_type,
                name,
                arguments,
                extra_content,
            } => {
                let mut out = Vec::new();
                let reasoning_for_tool = self.responses_reasoning_summary.clone();
                self.finish_responses_reasoning_item(&mut out);
                let is_new_tool = !self.seen_response_tools.contains_key(&index);
                if is_new_tool {
                    let message_open =
                        self.responses_message_output_index.is_some() && !self.responses_message_done;
                    if message_open {
                        self.responses_tools_started_after_text
                            .insert(index, name.clone());
                    } else if let Some(existing_name) =
                        self.responses_tools_started_after_text.get_mut(&index)
                    {
                        if existing_name.trim().is_empty() && !name.trim().is_empty() {
                            *existing_name = name.clone();
                        }
                    }
                    self.finish_responses_message_item(&mut out);
                }
                out.extend(self.ensure_responses_start());
                let extra_for_tool = extra_content
                    .filter(|value| value.as_object().is_some_and(|map| !map.is_empty()));
                if is_new_tool {
                    let output_index = self.next_responses_output_index();
                    let response_item_id = if tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
                        direct_custom_tool_item_id(&id)
                    } else {
                        response_tool_item_id_from_chat_name(
                            &id,
                            &name,
                            self.codex_tool_context.as_ref(),
                        )
                    };
                    let response_item = if tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
                        direct_custom_tool_added_item(&response_item_id, "in_progress", &id, &name)
                    } else {
                        response_tool_added_item_from_chat_name(
                            &response_item_id,
                            "in_progress",
                            &id,
                            &name,
                            self.codex_tool_context.as_ref(),
                        )
                    };
                    self.seen_response_tools.insert(
                        index,
                        TargetResponseToolState {
                            id: id.clone(),
                            output_index,
                            tool_type: tool_type.clone(),
                            name: name.clone(),
                            response_item_id: response_item_id.clone(),
                            response_item_name: name.clone(),
                            arguments: String::new(),
                            reasoning_content: reasoning_for_tool,
                            extra_content: extra_for_tool.clone(),
                            done: false,
                            truncated: false,
                        },
                    );
                    out.push(sse_event(
                        Some("response.output_item.added"),
                        &json!({
                            "type": "response.output_item.added",
                            "output_index": output_index,
                            "item": response_item
                        }),
                    ));
                }
                let mut item_id = id.clone();
                let mut output_index = 0;
                let mut state_tool_type = tool_type.clone();
                let mut state_name = name.clone();
                if let Some(state) = self.seen_response_tools.get_mut(&index) {
                    if !id.is_empty() {
                        state.id = id.clone();
                    }
                    if !name.is_empty() {
                        state.name = name.clone();
                        state.response_item_name = name.clone();
                    }
                    if extra_for_tool.is_some() {
                        state.extra_content = extra_for_tool;
                    }
                    state.arguments.push_str(&arguments);
                    item_id = state.response_item_id.clone();
                    output_index = state.output_index;
                    state_tool_type = state.tool_type.clone();
                    state_name = state.response_item_name.clone();
                }
                if !arguments.is_empty() {
                    if state_tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL
                        || is_custom_tool_chat_name(&state_name, self.codex_tool_context.as_ref())
                    {
                        // Custom tool args need complete JSON to unpack. Accumulate only;
                        // emit a single delta+done from finish_responses_tool_items.
                        let _ = (item_id, output_index);
                    } else {
                        out.push(sse_event(
                            Some("response.function_call_arguments.delta"),
                            &json!({
                                "type": "response.function_call_arguments.delta",
                                "item_id": item_id,
                                "output_index": output_index,
                                "delta": arguments
                            }),
                        ));
                    }
                }
                out
            }
            UnifiedStreamEvent::Finish {
                reason,
                usage,
                service_tier,
                dropped_tool_calls,
            } => {
                self.pending_responses_service_tier = service_tier;
                self.dropped_tool_calls = dropped_tool_calls;
                self.finish_responses_response(reason, usage, false)
            }
        }
    }

    fn write_gemini(&mut self, event: UnifiedStreamEvent) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        match event {
            UnifiedStreamEvent::Start { id, model } => {
                if self.sent_start {
                    return Vec::new();
                }
                self.remember_start(id, model);
                Vec::new()
            }
            UnifiedStreamEvent::TextDelta(text) => {
                vec![self.gemini_chunk(vec![json!({"text": text})], None, None)]
            }
            UnifiedStreamEvent::ReasoningDelta(text) => {
                self.gemini_seen_reasoning = true;
                let mut part = json!({"text": text, "thought": true});
                if !self.gemini_seen_tool && !self.gemini_emitted_signature {
                    if let Some(signature) = self.pending_gemini_reasoning_signature.take() {
                        part["thoughtSignature"] = json!(signature);
                        self.gemini_emitted_signature = true;
                    }
                }
                vec![self.gemini_chunk(vec![part], None, None)]
            }
            UnifiedStreamEvent::ReasoningSignature { signature } => {
                if let Some(signature) = decode_signature_for(SignatureProvider::Gemini, &signature)
                {
                    self.pending_gemini_reasoning_signature = Some(signature);
                }
                Vec::new()
            }
            UnifiedStreamEvent::ToolCallSignature { index, signature } => {
                if let Some(signature) = decode_signature_for(SignatureProvider::Gemini, &signature)
                {
                    self.pending_gemini_tool_signatures.insert(index, signature);
                }
                Vec::new()
            }
            UnifiedStreamEvent::ReasoningEnvelope { .. }
            | UnifiedStreamEvent::RawAnthropicContentBlock { .. }
            | UnifiedStreamEvent::StreamError { .. } => Vec::new(),
            UnifiedStreamEvent::ToolCall {
                index,
                id,
                tool_type,
                name,
                arguments,
                extra_content: _,
            } => {
                let tool = self.pending_gemini_tools.entry(index).or_default();
                if !id.is_empty() {
                    tool.id = id;
                }
                if !tool_type.is_empty() {
                    tool.tool_type = tool_type;
                }
                if !name.is_empty() {
                    tool.name = name;
                }
                tool.arguments.push_str(&arguments);
                self.flush_gemini_tool_calls(false, false)
            }
            UnifiedStreamEvent::Finish {
                reason,
                usage,
                service_tier: _,
                dropped_tool_calls: _,
            } => {
                // Gemini has no `service_tier` response field to render it
                // into; the tier is OpenAI-family only.
                self.finish_gemini_response(reason, usage, false)
            }
        }
    }

    fn finish_gemini_response(
        &mut self,
        reason: Option<String>,
        usage: Option<Value>,
        force: bool,
    ) -> Vec<Vec<u8>> {
        if self.finished {
            return Vec::new();
        }
        if reason.as_deref() == Some("error") {
            return self.write_stream_error(
                AiProtocol::GeminiNative,
                "response_error".to_string(),
                "Response failed".to_string(),
                None,
            );
        }
        if reason.is_some() {
            self.pending_gemini_finish_reason = reason;
        }
        let mut out = self.flush_gemini_tool_calls(
            self.pending_gemini_finish_reason.as_deref() == Some("tool_calls"),
            true,
        );
        // Chat providers may send their final usage after finish_reason.
        if usage.is_none() && !force {
            return out;
        }
        self.finished = true;
        if self.gemini_seen_reasoning && !self.gemini_seen_tool && !self.gemini_emitted_signature {
            let signature = self
                .pending_gemini_reasoning_signature
                .take()
                .unwrap_or_else(|| DEFAULT_GEMINI_THOUGHT_SIGNATURE.to_string());
            out.push(self.gemini_chunk(
                vec![json!({
                    "text": "",
                    "thought": true,
                    "thoughtSignature": signature
                })],
                None,
                None,
            ));
            self.gemini_emitted_signature = true;
        }
        let finish_reason = match self.pending_gemini_finish_reason.take().as_deref() {
            Some("length") | Some("max_tokens") | Some("model_context_window_exceeded") => {
                "MAX_TOKENS"
            }
            Some("refusal") | Some("content_filter") | Some("sensitive") => "SAFETY",
            _ => "STOP",
        };
        out.push(self.gemini_chunk(
            Vec::new(),
            Some(finish_reason),
            unified_usage_to_gemini_metadata(usage),
        ));
        out
    }

    fn flush_gemini_tool_calls(&mut self, force_all: bool, terminal: bool) -> Vec<Vec<u8>> {
        let mut tool_indexes = self
            .pending_gemini_tools
            .iter()
            .filter_map(|(index, tool)| {
                self.gemini_tool_arguments_value(tool, force_all, terminal)
                    .map(|_| *index)
            })
            .collect::<Vec<_>>();
        tool_indexes.sort_unstable();

        let mut parts = Vec::new();
        for index in tool_indexes {
            let Some(tool) = self.pending_gemini_tools.remove(&index) else {
                continue;
            };
            let Some(args) = self.gemini_tool_arguments_value(&tool, force_all, terminal) else {
                continue;
            };
            let mut part = json!({
                "functionCall": {
                    "id": tool.id,
                    "name": tool.name,
                    "args": args
                }
            });
            let signature = self
                .pending_gemini_tool_signatures
                .remove(&index)
                .or_else(|| self.pending_gemini_reasoning_signature.take())
                .or_else(|| {
                    (!self.gemini_emitted_signature)
                        .then(|| DEFAULT_GEMINI_THOUGHT_SIGNATURE.to_string())
                });
            if let Some(signature) = signature {
                part["thoughtSignature"] = json!(signature);
                self.gemini_emitted_signature = true;
            }
            self.gemini_seen_tool = true;
            parts.push(part);
        }

        if parts.is_empty() {
            Vec::new()
        } else {
            vec![self.gemini_chunk(parts, None, None)]
        }
    }

    fn gemini_tool_arguments_value(
        &self,
        tool: &TargetGeminiToolState,
        force_all: bool,
        terminal: bool,
    ) -> Option<Value> {
        if tool.name.is_empty() {
            return None;
        }
        let arguments = tool.arguments.trim();
        if arguments.is_empty() {
            return force_all.then(|| json!({}));
        }
        if tool.tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
            // Custom tools stream raw text with no JSON-completeness signal, so
            // they are only flushed at the terminal point (or when the finish
            // reason forces it); Gemini clients expect each `functionCall`
            // part to carry complete arguments. Wrap under the same `input`
            // field the declaration exposes.
            return (force_all || terminal).then(|| json!({ "input": tool.arguments }));
        }
        serde_json::from_str::<Value>(arguments)
            .ok()
            .map(gemini_object_arguments_value)
            .or_else(|| force_all.then(|| json!({})))
    }

    fn gemini_chunk(
        &self,
        parts: Vec<Value>,
        finish_reason: Option<&str>,
        usage: Option<Value>,
    ) -> Vec<u8> {
        let mut candidate = json!({
            "content": {
                "role": "model",
                "parts": parts
            }
        });
        if let Some(finish_reason) = finish_reason {
            candidate["finishReason"] = json!(finish_reason);
        }
        let response_id = if self.id.is_empty() {
            "gemini_gateway"
        } else {
            self.id.as_str()
        };
        let mut payload = json!({
            "responseId": response_id,
            "candidates": [candidate]
        });
        // An empty `modelVersion` is meaningless to clients; omit it instead.
        if !self.model.is_empty() {
            payload["modelVersion"] = json!(self.model);
        }
        if let Some(usage) = usage {
            payload["usageMetadata"] = usage;
        }
        sse_event(None, &payload)
    }
}
