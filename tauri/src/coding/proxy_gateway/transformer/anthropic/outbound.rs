use super::super::error::ProtocolConversionError;
use super::super::llm::{Message, MessageContent, MessageContentPart, Request, ToolCall};
use super::super::llm::{
    TOOL_TYPE_ANTHROPIC_NATIVE, TOOL_TYPE_ANTHROPIC_WEB_SEARCH, TOOL_TYPE_FUNCTION,
    TOOL_TYPE_RESPONSES_CUSTOM_TOOL,
};
use super::super::shared::signature::{decode_signature_for, SignatureProvider};
use super::super::shared::thinking_config::{
    anthropic_accepts_unsigned_tool_history, anthropic_thinking_cannot_be_disabled,
    anthropic_thinking_plan, clamp_anthropic_thinking_plan, is_claude_model_id,
    AnthropicThinkingPlan,
};
use super::super::shared::tool_media::{
    inline_image_data, plan_tool_result_blocks, ToolImage, ToolImageScope, ToolResultBlock,
};
use super::super::shared::{
    normalize_function_parameters_owned, standalone_in_place_developer_notice,
    stop_to_anthropic_value, tool_arguments_value, tool_choice_to_anthropic,
};
use super::super::traits::OutboundTransformer;
use super::super::types::AiProtocol;
use super::inbound::{
    anthropic_request_to_llm, anthropic_response_to_llm, llm_response_to_anthropic,
    normalize_anthropic_tool_use_id, ANTHROPIC_ARRAY_INSTRUCTIONS_KEY, ANTHROPIC_MESSAGE_INDEX_KEY,
    ANTHROPIC_RAW_CONTENT_BLOCK_KEY, ANTHROPIC_RAW_TOOL_KEY,
};
use serde_json::{json, Value};
use std::collections::HashSet;

pub struct AnthropicOutbound;

impl OutboundTransformer for AnthropicOutbound {
    fn protocol(&self) -> AiProtocol {
        AiProtocol::AnthropicMessages
    }

    fn request_from_llm(&self, request: Request) -> Result<Value, ProtocolConversionError> {
        llm_request_to_anthropic(request)
    }

    fn response_to_llm(
        &self,
        body: Value,
    ) -> Result<super::super::llm::Response, ProtocolConversionError> {
        Ok(anthropic_response_to_llm(body))
    }

    fn error_to_llm(&self, error: Value) -> Value {
        error
    }
}

pub fn llm_request_to_anthropic(request: Request) -> Result<Value, ProtocolConversionError> {
    let mut system_chunks = Vec::new();
    let mut messages = Vec::new();
    let preserve_system_array = request
        .transformer_metadata
        .get(ANTHROPIC_ARRAY_INSTRUCTIONS_KEY)
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_claude_model = is_claude_model_id(&request.model);
    let request_messages = request.messages;
    let mut index = 0;
    while index < request_messages.len() {
        let message = &request_messages[index];
        // Every instruction message is merged into the top-level `system` field.
        // Anthropic Messages is never a conversion source here (same-protocol
        // requests pass through), so this path only serves Chat/Responses/Gemini
        // sources, whose instruction content is stable across turns.
        if message.role == "system" || message.role == "developer" {
            // A standalone in-place developer notice (command session snapshot
            // or current time reminder) stays where it appeared; hoisting it
            // into `system` rewrites the cached prefix.
            if let Some(notice) = standalone_in_place_developer_notice(&message.content) {
                if place_anthropic_in_place_developer_notice(&mut messages, notice) {
                    index += 1;
                    continue;
                }
            }
            match &message.content {
                MessageContent::Text(text) if !text.is_empty() => system_chunks.push(text.clone()),
                MessageContent::Parts(parts) => {
                    for part in parts {
                        if let Some(text) = &part.text {
                            if !text.is_empty() {
                                system_chunks.push(text.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
            index += 1;
            continue;
        }

        if message.role == "tool" {
            let mut content = Vec::new();
            let group_index = anthropic_message_index(message);
            index = append_tool_result_group(&request_messages, index, &mut content);
            index = append_same_anthropic_user_content(
                &request_messages,
                index,
                group_index,
                &mut content,
            );
            messages.push(json!({
                "role": "user",
                "content": content
            }));
            continue;
        }

        let mut content = message_content_to_anthropic(&message.content);
        let reasoning = message
            .reasoning_content
            .as_deref()
            .or(message.reasoning.as_deref());
        let signed_thinking = message
            .reasoning_signature
            .as_deref()
            .and_then(|signature| decode_signature_for(SignatureProvider::Anthropic, signature));
        if signed_thinking.is_some() {
            // Only a signature Anthropic can verify may be replayed. Unsigned
            // or foreign-provider reasoning is dropped instead of being sent
            // as a thinking block, because Anthropic rejects it and a
            // fabricated signature would be invalid. A signed block with
            // hidden text still has to precede the tool call; an empty
            // thinking body preserves the signature without inventing text.
            content.insert(
                0,
                anthropic_thinking_block(message, reasoning.unwrap_or("")),
            );
        } else if !is_claude_model {
            // DeepSeek/GLM/Kimi/MiMo `/anthropic` endpoints imitate the older
            // Messages API and accept unsigned thinking history, so keep the
            // reasoning text instead of dropping it for Claude-only signature
            // rules. Without a signature the block is still plain thinking.
            if let Some(reasoning) = reasoning.filter(|text| !text.is_empty()) {
                content.insert(0, anthropic_thinking_block(message, reasoning));
            }
        }
        if let Some(redacted) = message.redacted_reasoning_content.as_deref() {
            if !redacted.is_empty() {
                let insert_index = if content
                    .first()
                    .and_then(|part| part.get("type"))
                    .and_then(Value::as_str)
                    == Some("thinking")
                {
                    1
                } else {
                    0
                };
                content.insert(
                    insert_index,
                    json!({ "type": "redacted_thinking", "data": redacted }),
                );
            }
        }
        for tool_call in &message.tool_calls {
            content.push(tool_call_to_anthropic(tool_call));
        }
        // Dropping unsigned reasoning can leave a message with no representable
        // content at all. Anthropic rejects empty content arrays, so skip it.
        if content.is_empty() {
            index += 1;
            continue;
        }
        messages.push(json!({
            "role": if message.role == "assistant" { "assistant" } else { "user" },
            "content": content
        }));

        index += 1;
        if message.role == "assistant" && !message.tool_calls.is_empty() {
            let mut tool_result_content = Vec::new();
            let tool_result_start = index;
            index = append_tool_result_group(&request_messages, index, &mut tool_result_content);
            if index > tool_result_start {
                let group_index = request_messages
                    .get(tool_result_start)
                    .and_then(anthropic_message_index);
                index = append_same_anthropic_user_content(
                    &request_messages,
                    index,
                    group_index,
                    &mut tool_result_content,
                );
                messages.push(json!({
                    "role": "user",
                    "content": tool_result_content
                }));
            }
        }
    }

    let explicit_max_tokens = request
        .max_tokens
        .or(request.max_completion_tokens)
        .filter(|max_tokens| *max_tokens > 0);
    let resolved_max_tokens =
        explicit_max_tokens.unwrap_or_else(|| default_anthropic_max_tokens(&request.model));

    let mut body = json!({
        "model": request.model,
        "messages": messages
    });
    if !system_chunks.is_empty() {
        body["system"] = if preserve_system_array {
            Value::Array(
                system_chunks
                    .into_iter()
                    .map(|text| json!({ "type": "text", "text": text }))
                    .collect(),
            )
        } else {
            json!(system_chunks.join("\n\n"))
        };
    }
    body["max_tokens"] = json!(resolved_max_tokens);
    if let Some(user_id) = request
        .metadata
        .get("user_id")
        .filter(|user_id| !user_id.is_empty())
    {
        body["metadata"] = json!({ "user_id": user_id });
    }
    // Normalize before choosing the thinking fields: the trailing-turn check
    // must see the final message order (synthetic leading user, dropped empties).
    normalize_anthropic_history(&mut body)?;
    let thinking_plan = request
        .reasoning_effort
        .as_deref()
        .and_then(|effort| anthropic_thinking_plan(&request.model, effort, resolved_max_tokens))
        .map(|plan| clamp_anthropic_thinking_plan(plan, resolved_max_tokens));
    let thinking_plan =
        adjust_thinking_plan_for_unsigned_history(&request.model, thinking_plan, &body)?;
    // Anthropic rejects `temperature` / `top_p` alongside an enabled thinking
    // budget (cc-switch transform_codex_anthropic.rs). Disabled / EffortOnly
    // plans keep normal sampling, so the parameters still pass through.
    let thinking_enabled = matches!(
        thinking_plan,
        Some(AnthropicThinkingPlan::Budget { .. } | AnthropicThinkingPlan::Adaptive { .. })
    );
    apply_anthropic_thinking(&mut body, thinking_plan);
    if !thinking_enabled {
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if let Some(top_p) = request.top_p {
            body["top_p"] = json!(top_p);
        }
    }
    if let Some(stream) = request.stream {
        body["stream"] = json!(stream);
    }
    if let Some(stop) = stop_to_anthropic_value(request.stop) {
        body["stop_sequences"] = stop;
    }
    let tools = request
        .tools
        .into_iter()
        .filter_map(|tool| {
            if let Some(raw_tool) = tool.transformer_metadata.get(ANTHROPIC_RAW_TOOL_KEY) {
                return Some(raw_tool.clone());
            }
            if tool.tool_type == TOOL_TYPE_ANTHROPIC_WEB_SEARCH {
                let mut value = json!({
                    "type": "web_search_20250305",
                    "name": tool
                        .function
                        .as_ref()
                        .map(|function| function.name.as_str())
                        .filter(|name| !name.is_empty())
                        .unwrap_or("web_search")
                });
                if let Some(cache_control) = tool.cache_control {
                    value["cache_control"] = cache_control;
                }
                return Some(value);
            }
            if tool.tool_type == TOOL_TYPE_ANTHROPIC_NATIVE || tool.tool_type != TOOL_TYPE_FUNCTION
            {
                return None;
            }
            let function = tool.function?;
            if function.name.is_empty() {
                return None;
            }
            Some(json!({
                "name": function.name,
                "description": function.description,
                "input_schema": normalize_function_parameters_owned(function.parameters)
            }))
        })
        .collect::<Vec<_>>();
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    let mut tool_choice = tool_choice_to_anthropic(request.tool_choice);
    if request.parallel_tool_calls == Some(false) {
        if let Some(choice_obj) = tool_choice.as_mut().and_then(Value::as_object_mut) {
            if choice_obj.get("type").and_then(Value::as_str) != Some("none") {
                choice_obj.insert("disable_parallel_tool_use".to_string(), json!(true));
            }
        } else if body.get("tools").is_some() {
            tool_choice = Some(json!({
                "type": "auto",
                "disable_parallel_tool_use": true
            }));
        }
    }
    if let Some(tool_choice) = tool_choice {
        body["tool_choice"] = tool_choice;
    }
    Ok(body)
}

/// Keeps a standalone in-place developer notice (command session snapshot or
/// current time reminder) where it appeared and reports whether it was placed.
///
/// After a tool result it goes inside that result so the tool-use/tool-result
/// pair stays intact; otherwise it becomes a user text message. A notice
/// before any message or directly after a tool call is left to the caller.
fn place_anthropic_in_place_developer_notice(messages: &mut Vec<Value>, text: &str) -> bool {
    let Some(last) = messages.last_mut() else {
        return false;
    };
    if !anthropic_block_ids(last, "tool_use", "id").is_empty() {
        return false;
    }
    let last_is_tool_result = last
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.last())
        .and_then(|block| block.get("type"))
        .and_then(Value::as_str)
        == Some("tool_result");
    if last_is_tool_result {
        let Some(block) = last
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|blocks| blocks.last_mut())
        else {
            return false;
        };
        return match block.get_mut("content") {
            Some(Value::String(content)) => {
                if !content.is_empty() {
                    content.push_str("\n\n");
                }
                content.push_str(text);
                true
            }
            Some(Value::Array(content)) => {
                content.push(json!({ "type": "text", "text": text }));
                true
            }
            _ => false,
        };
    }
    messages.push(json!({
        "role": "user",
        "content": [{ "type": "text", "text": text }]
    }));
    true
}

/// A tool-result continuation may keep thinking enabled only when the
/// immediately preceding assistant turn replays a signed thinking /
/// redacted-thinking block. Unsigned or foreign reasoning is dropped earlier,
/// so without this check the request would ask for thinking while the last
/// assistant tool turn cannot legally carry a thinking block.
///
/// Mirrors cc-switch `trailing_turn_supports_thinking`:
/// - fresh user prompt → thinking allowed;
/// - trailing tool result without a signed thinking block → disable thinking
///   (or omit the legacy budget spelling);
/// - model cannot disable thinking → keep it only for models that accept
///   unsigned tool history, otherwise fail closed.
fn adjust_thinking_plan_for_unsigned_history(
    model: &str,
    plan: Option<AnthropicThinkingPlan>,
    body: &Value,
) -> Result<Option<AnthropicThinkingPlan>, ProtocolConversionError> {
    let Some(plan) = plan else {
        return Ok(None);
    };
    // Claude-only signature rules do not apply to `/anthropic` compatibility
    // relays (DeepSeek/GLM/Kimi/MiMo): their second tool round keeps thinking.
    if !is_claude_model_id(model) {
        return Ok(Some(plan));
    }
    // `EffortOnly` already means "do not write `thinking`"; rewriting it as
    // `disabled` would 400 on models that reject the disabled state.
    if matches!(
        plan,
        AnthropicThinkingPlan::Disabled | AnthropicThinkingPlan::EffortOnly { .. }
    ) {
        return Ok(Some(plan));
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return Ok(Some(plan));
    };
    if trailing_tool_turn_has_signed_thinking(messages) {
        return Ok(Some(plan));
    }
    if anthropic_thinking_cannot_be_disabled(model) {
        if anthropic_accepts_unsigned_tool_history(model) {
            return Ok(Some(plan));
        }
        return Err(ProtocolConversionError::Transform(format!(
            "Anthropic model {model:?} requires thinking, but the trailing tool turn has no signed thinking block to replay"
        )));
    }
    Ok(match plan {
        // Already disabled or effort-only; never rewrite as disabled.
        AnthropicThinkingPlan::Disabled | AnthropicThinkingPlan::EffortOnly { .. } => Some(plan),
        // Legacy `enabled + budget_tokens` models default to thinking off when
        // the field is omitted; writing `disabled` is unnecessary.
        AnthropicThinkingPlan::Budget { .. } => None,
        // Adaptive models need an explicit `disabled` to override an adaptive
        // default.
        AnthropicThinkingPlan::Adaptive { .. } => Some(AnthropicThinkingPlan::Disabled),
    })
}

fn trailing_tool_turn_has_signed_thinking(messages: &[Value]) -> bool {
    let Some(last) = messages.last() else {
        return false;
    };
    if last.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let mut tool_result_ids = Vec::new();
    if let Some(blocks) = last.get("content").and_then(Value::as_array) {
        for block in blocks {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(id) = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            else {
                return false;
            };
            tool_result_ids.push(id.to_string());
        }
    }
    if tool_result_ids.is_empty() {
        // A text-only user turn starts a new thinking turn.
        return true;
    }

    let Some(paired_assistant) = messages.get(messages.len().saturating_sub(2)) else {
        return false;
    };
    if paired_assistant.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    let Some(blocks) = paired_assistant.get("content").and_then(Value::as_array) else {
        return false;
    };
    let has_signed_thinking = blocks.iter().any(|block| {
        matches!(
            block.get("type").and_then(Value::as_str),
            Some("thinking" | "redacted_thinking")
        )
    });
    if !has_signed_thinking {
        return false;
    }
    let paired_tool_use_ids: HashSet<&str> = blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|block| block.get("id").and_then(Value::as_str))
        .collect();
    tool_result_ids
        .iter()
        .all(|id| paired_tool_use_ids.contains(id.as_str()))
}

/// Drops no-data messages, guarantees a user-first history, and fails closed
/// when tool calls and results do not pair exactly. Anthropic rejects all of
/// these shapes with a non-retryable 400; repairing them by dropping tool data
/// would silently change the conversation.
fn normalize_anthropic_history(body: &mut Value) -> Result<(), ProtocolConversionError> {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return Err(ProtocolConversionError::Transform(
            "Anthropic request has no messages array".to_string(),
        ));
    };
    for message in messages.iter_mut() {
        let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        content.retain(|block| {
            if block.get("type").and_then(Value::as_str) == Some("text") {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty())
            } else {
                true
            }
        });
    }
    messages.retain(|message| {
        message
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|content| !content.is_empty())
    });
    if messages.is_empty() {
        return Err(ProtocolConversionError::Transform(
            "Anthropic request has no non-empty messages".to_string(),
        ));
    }
    if messages
        .first()
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str)
        != Some("user")
    {
        messages.insert(
            0,
            json!({
                "role": "user",
                "content": [{ "type": "text", "text": "(continuing the conversation)" }]
            }),
        );
    }
    merge_adjacent_anthropic_messages(messages);
    trim_trailing_assistant_text(messages)?;
    validate_anthropic_tool_pairs(messages)
}

/// Collapses adjacent same-role messages.
///
/// Empty-message cleanup and the synthetic leading user can leave two user (or
/// two assistant) turns next to each other. Anthropic requires alternating
/// roles, and tool results in a merged user turn must precede its text/image
/// blocks; assistant thinking blocks must stay in front of a merged tool turn.
fn merge_adjacent_anthropic_messages(messages: &mut Vec<Value>) {
    let mut merged: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages.drain(..) {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut content = message
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(previous) = merged.last_mut() {
            if previous.get("role").and_then(Value::as_str) == Some(role.as_str()) {
                let previous_content = previous
                    .get_mut("content")
                    .and_then(Value::as_array_mut)
                    .expect("merged messages always carry a content array");
                previous_content.append(&mut content);
                order_merged_anthropic_blocks(previous_content, role.as_str());
                continue;
            }
        }
        let mut message = message;
        message["content"] = Value::Array(content);
        merged.push(message);
    }
    *messages = merged;
}

/// Stable partition keeping the role-specific ordering Anthropic validates.
fn order_merged_anthropic_blocks(content: &mut [Value], role: &str) {
    let priority = |block: &Value| -> u8 {
        let block_type = block.get("type").and_then(Value::as_str);
        match (role, block_type) {
            // Every tool_result block must precede text/image in a user turn.
            ("user", Some("tool_result")) => 0,
            ("user", _) => 1,
            // Thinking blocks must lead a merged assistant turn.
            ("assistant", Some("thinking" | "redacted_thinking")) => 0,
            ("assistant", _) => 1,
            _ => 0,
        }
    };
    content.sort_by_key(priority);
}

/// Anthropic rejects an assistant prefill whose final text ends in whitespace,
/// and whitespace-only text blocks are invalid at any position. Trim the very
/// last block of a trailing assistant turn; the caller drops the message when
/// no representable content is left.
fn trim_trailing_assistant_text(messages: &mut Vec<Value>) -> Result<(), ProtocolConversionError> {
    let Some(last) = messages.last_mut() else {
        return Ok(());
    };
    if last.get("role").and_then(Value::as_str) != Some("assistant") {
        return Ok(());
    }
    let Some(content) = last.get_mut("content").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    if let Some(block) = content.last_mut() {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            let trimmed = block
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim_end)
                .unwrap_or_default();
            if trimmed.is_empty() {
                content.pop();
            } else if block.get("text").and_then(Value::as_str) != Some(trimmed) {
                block["text"] = json!(trimmed);
            }
        }
    }
    let remaining_empty = content.is_empty();
    if remaining_empty {
        messages.pop();
    }
    if messages.is_empty() {
        return Err(ProtocolConversionError::Transform(
            "Anthropic request has no non-empty messages".to_string(),
        ));
    }
    Ok(())
}

fn validate_anthropic_tool_pairs(messages: &[Value]) -> Result<(), ProtocolConversionError> {
    for (index, message) in messages.iter().enumerate() {
        match message.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                let tool_use_ids = anthropic_block_ids(message, "tool_use", "id");
                if tool_use_ids.is_empty() {
                    continue;
                }
                let tool_result_ids = messages
                    .get(index + 1)
                    .filter(|next| next.get("role").and_then(Value::as_str) == Some("user"))
                    .map(|next| anthropic_block_ids(next, "tool_result", "tool_use_id"))
                    .unwrap_or_default();
                if !same_tool_ids(&tool_use_ids, &tool_result_ids) {
                    return Err(ProtocolConversionError::Transform(format!(
                        "tool_use/tool_result mismatch: tool_use=[{}] tool_result=[{}]",
                        tool_use_ids.join(", "),
                        tool_result_ids.join(", "),
                    )));
                }
            }
            Some("user") => {
                let tool_result_ids = anthropic_block_ids(message, "tool_result", "tool_use_id");
                if tool_result_ids.is_empty() {
                    continue;
                }
                let tool_use_ids = index
                    .checked_sub(1)
                    .and_then(|previous| messages.get(previous))
                    .filter(|previous| {
                        previous.get("role").and_then(Value::as_str) == Some("assistant")
                    })
                    .map(|previous| anthropic_block_ids(previous, "tool_use", "id"))
                    .unwrap_or_default();
                if !same_tool_ids(&tool_use_ids, &tool_result_ids) {
                    return Err(ProtocolConversionError::Transform(format!(
                        "tool_result without a matching preceding tool_use: tool_use=[{}] tool_result=[{}]",
                        tool_use_ids.join(", "),
                        tool_result_ids.join(", "),
                    )));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn anthropic_block_ids<'a>(message: &'a Value, block_type: &str, id_field: &str) -> Vec<&'a str> {
    message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(block_type))
        .map(|block| {
            block
                .get(id_field)
                .and_then(Value::as_str)
                .unwrap_or_default()
        })
        .collect()
}

fn same_tool_ids(tool_use_ids: &[&str], tool_result_ids: &[&str]) -> bool {
    if tool_use_ids.is_empty() || tool_result_ids.is_empty() {
        return false;
    }
    let tool_use_set = tool_use_ids.iter().copied().collect::<HashSet<_>>();
    let tool_result_set = tool_result_ids.iter().copied().collect::<HashSet<_>>();
    tool_use_set.len() == tool_use_ids.len()
        && tool_result_set.len() == tool_result_ids.len()
        && !tool_use_set.contains("")
        && tool_use_set == tool_result_set
}

/// Writes the thinking fields the model's generation actually accepts.
fn apply_anthropic_thinking(body: &mut Value, plan: Option<AnthropicThinkingPlan>) {
    match plan {
        Some(AnthropicThinkingPlan::Disabled) => {
            body["thinking"] = json!({ "type": "disabled" });
        }
        Some(AnthropicThinkingPlan::Budget { budget_tokens }) => {
            body["thinking"] = json!({
                "type": "enabled",
                "budget_tokens": budget_tokens
            });
        }
        Some(AnthropicThinkingPlan::Adaptive { effort }) => {
            body["thinking"] = json!({ "type": "adaptive", "display": "summarized" });
            body["output_config"]["effort"] = json!(effort);
        }
        Some(AnthropicThinkingPlan::EffortOnly { effort }) => {
            body["output_config"]["effort"] = json!(effort);
        }
        None => {}
    }
}

fn anthropic_thinking_block(message: &Message, reasoning: &str) -> Value {
    let mut block = json!({ "type": "thinking", "thinking": reasoning });
    if let Some(signature) = message
        .reasoning_signature
        .as_deref()
        .and_then(|signature| decode_signature_for(SignatureProvider::Anthropic, signature))
    {
        block["signature"] = json!(signature);
    }
    block
}

fn append_tool_result_group(
    messages: &[Message],
    mut index: usize,
    content: &mut Vec<Value>,
) -> usize {
    while let Some(message) = messages.get(index) {
        if message.role != "tool" {
            break;
        }
        content.push(tool_result_to_anthropic(message));
        index += 1;
    }
    index
}

fn append_same_anthropic_user_content(
    messages: &[Message],
    index: usize,
    group_index: Option<u64>,
    content: &mut Vec<Value>,
) -> usize {
    let Some(message) = messages.get(index) else {
        return index;
    };
    if message.role == "user"
        && group_index.is_some()
        && anthropic_message_index(message) == group_index
        && message.tool_calls.is_empty()
    {
        content.extend(message_content_to_anthropic(&message.content));
        return index + 1;
    }
    index
}

fn anthropic_message_index(message: &Message) -> Option<u64> {
    message
        .transformer_metadata
        .get(ANTHROPIC_MESSAGE_INDEX_KEY)
        .and_then(Value::as_u64)
}

fn default_anthropic_max_tokens(model: &str) -> i64 {
    let lower = model.trim().to_ascii_lowercase().replace(['.', '_'], "-");
    if lower.contains("claude-3-opus") {
        4_096
    } else if lower.contains("claude-3-5-") {
        8_192
    } else {
        32_000
    }
}

fn tool_result_to_anthropic(message: &Message) -> Value {
    let raw_id = message.tool_call_id.as_deref().unwrap_or_default();
    let mut result = json!({
        "type": "tool_result",
        "tool_use_id": normalize_anthropic_tool_use_id(raw_id),
        "content": tool_result_content_to_anthropic(&message.content)
    });
    if let Some(is_error) = message.tool_call_is_error {
        result["is_error"] = json!(is_error);
    }
    if let Some(cache_control) = &message.cache_control {
        result["cache_control"] = cache_control.clone();
    }
    result
}

fn tool_result_content_to_anthropic(content: &MessageContent) -> Value {
    // Anthropic `tool_result.content` accepts text and image blocks in order,
    // so keep the original sequence instead of moving media behind a marker.
    if let Some(blocks) = plan_tool_result_blocks(content, ToolImageScope::AnyImage) {
        return Value::Array(
            blocks
                .into_iter()
                .map(|block| match block {
                    ToolResultBlock::Text {
                        text,
                        cache_control,
                    } => {
                        let mut value = json!({ "type": "text", "text": text });
                        if let Some(cache_control) = cache_control {
                            value["cache_control"] = cache_control;
                        }
                        value
                    }
                    ToolResultBlock::Image(image) => anthropic_tool_image_block(&image),
                })
                .collect(),
        );
    }

    match content {
        MessageContent::Text(text) => Value::String(text.clone()),
        MessageContent::Parts(parts) => Value::Array(
            parts
                .iter()
                .filter_map(message_content_part_to_anthropic)
                .collect::<Vec<_>>(),
        ),
        MessageContent::Empty => Value::String(String::new()),
    }
}

fn anthropic_tool_image_block(image: &ToolImage) -> Value {
    if let Some((media_type, data)) = inline_image_data(&image.url) {
        return json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": media_type,
                "data": data
            }
        });
    }
    json!({
        "type": "image",
        "source": {
            "type": "url",
            "url": image.url
        }
    })
}

fn message_content_to_anthropic(content: &MessageContent) -> Vec<Value> {
    match content {
        MessageContent::Text(text) => {
            if text.is_empty() {
                Vec::new()
            } else {
                vec![json!({ "type": "text", "text": text })]
            }
        }
        MessageContent::Parts(parts) => parts
            .iter()
            .filter_map(message_content_part_to_anthropic)
            .collect(),
        MessageContent::Empty => Vec::new(),
    }
}

fn message_content_part_to_anthropic(part: &MessageContentPart) -> Option<Value> {
    if let Some(raw_block) = part
        .transformer_metadata
        .get(ANTHROPIC_RAW_CONTENT_BLOCK_KEY)
        .cloned()
    {
        return Some(raw_block);
    }
    match part.part_type.as_str() {
        "text" | "input_text" | "output_text" => {
            let text = part.text.as_deref()?;
            if text.is_empty() {
                return None;
            }
            let mut value = json!({ "type": "text", "text": text });
            if let Some(cache_control) = &part.cache_control {
                value["cache_control"] = cache_control.clone();
            }
            Some(value)
        }
        "image_url" | "input_image" => {
            let image = part.image_url.as_ref()?;
            let mut value = if let Some((media_type, data)) = image
                .url
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(";base64,"))
            {
                json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": data
                    }
                })
            } else if !image.url.is_empty() {
                json!({
                    "type": "image",
                    "source": {
                        "type": "url",
                        "url": image.url
                    }
                })
            } else {
                return None;
            };
            if let Some(cache_control) = &part.cache_control {
                value["cache_control"] = cache_control.clone();
            }
            Some(value)
        }
        _ => None,
    }
}

fn tool_call_to_anthropic(tool_call: &ToolCall) -> Value {
    // A Responses custom tool carries raw free-text input (for example an
    // `apply_patch` body) that is not JSON. Anthropic `tool_use.input` must be
    // a JSON object, so expose it under the same `input` field the wrapped tool
    // declaration uses. Ordinary function calls keep their existing
    // parse/repair/fallback contract through `tool_arguments_value`.
    let tool_input = if tool_call.tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL
        || tool_call.response_custom_tool_call.is_some()
    {
        let raw_input = tool_call
            .response_custom_tool_call
            .as_ref()
            .map(|custom| custom.input.as_str())
            .unwrap_or(tool_call.function.arguments.as_str());
        json!({ "input": raw_input })
    } else {
        tool_arguments_value(&tool_call.function.arguments)
    };
    let mut value = json!({
        "type": "tool_use",
        "id": normalize_anthropic_tool_use_id(&tool_call.id),
        "name": tool_call.function.name,
        "input": tool_input
    });
    if let Some(cache_control) = &tool_call.cache_control {
        value["cache_control"] = cache_control.clone();
    }
    value
}

#[allow(dead_code)]
pub fn roundtrip_request(body: Value) -> Value {
    llm_request_to_anthropic(anthropic_request_to_llm(body))
        .expect("roundtrip request should convert")
}

#[allow(dead_code)]
pub fn roundtrip_response(body: Value) -> Value {
    llm_response_to_anthropic(anthropic_response_to_llm(body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_roundtrip_preserves_anthropic_system_array_shape() {
        let source = json!({
            "model": "claude-sonnet",
            "max_tokens": 1024,
            "system": [
                {"type": "text", "text": "System A"},
                {"type": "text", "text": "System B"}
            ],
            "messages": [{"role": "user", "content": "Hello"}]
        });

        let roundtripped = roundtrip_request(source);

        assert!(roundtripped["system"].is_array());
        assert_eq!(roundtripped["system"][0]["text"], "System A");
        assert_eq!(roundtripped["system"][1]["text"], "System B");
    }

    #[test]
    fn request_roundtrip_keeps_anthropic_system_string_shape() {
        let source = json!({
            "model": "claude-sonnet",
            "max_tokens": 1024,
            "system": "System A",
            "messages": [{"role": "user", "content": "Hello"}]
        });

        let roundtripped = roundtrip_request(source);

        assert_eq!(roundtripped["system"], "System A");
    }

    #[test]
    fn request_roundtrip_preserves_anthropic_native_web_search_tool() {
        let source = json!({
            "model": "claude-sonnet",
            "max_tokens": 1024,
            "tools": [{
                "type": "web_search_20250305",
                "name": "web_search",
                "max_uses": 3,
                "allowed_domains": ["example.com"],
                "user_location": {
                    "type": "approximate",
                    "country": "US"
                }
            }],
            "messages": [{"role": "user", "content": "search"}]
        });

        let roundtripped = roundtrip_request(source);

        assert_eq!(roundtripped["tools"][0]["type"], "web_search_20250305");
        assert_eq!(roundtripped["tools"][0]["max_uses"], 3);
        assert_eq!(
            roundtripped["tools"][0]["allowed_domains"][0],
            "example.com"
        );
        assert_eq!(roundtripped["tools"][0]["user_location"]["country"], "US");
    }

    #[test]
    fn tool_call_to_anthropic_wraps_responses_custom_tool_input_as_object() {
        use super::super::super::llm::{FunctionCall, ResponseCustomToolCall};

        let raw_input = "*** Begin Patch\n*** End Patch";
        let custom_call = ToolCall {
            id: "call_patch".to_string(),
            tool_type: TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string(),
            function: FunctionCall {
                name: "apply_patch".to_string(),
                arguments: raw_input.to_string(),
            },
            response_custom_tool_call: Some(ResponseCustomToolCall {
                call_id: "call_patch".to_string(),
                name: "apply_patch".to_string(),
                input: raw_input.to_string(),
            }),
            index: 0,
            ..Default::default()
        };

        let block = tool_call_to_anthropic(&custom_call);
        assert_eq!(block["type"], "tool_use");
        assert_eq!(block["id"], "call_patch");
        assert_eq!(block["name"], "apply_patch");
        assert_eq!(block["input"], json!({"input": raw_input}));

        // A custom tool type without the native record falls back to the raw
        // function arguments, still wrapped so Anthropic receives an object.
        let custom_without_native = ToolCall {
            response_custom_tool_call: None,
            ..custom_call
        };
        let fallback = tool_call_to_anthropic(&custom_without_native);
        assert_eq!(fallback["input"], json!({"input": raw_input}));

        // Ordinary function calls keep parse/repair/fallback semantics.
        let malformed_function = ToolCall {
            id: "call_read".to_string(),
            tool_type: TOOL_TYPE_FUNCTION.to_string(),
            function: FunctionCall {
                name: "Read".to_string(),
                arguments: "{\"path\":\"a\"".to_string(),
            },
            response_custom_tool_call: None,
            index: 0,
            ..Default::default()
        };
        assert_eq!(
            tool_call_to_anthropic(&malformed_function)["input"],
            json!("{\"path\":\"a\"")
        );
        let numeric_custom = ToolCall {
            id: "call_numeric".to_string(),
            tool_type: TOOL_TYPE_RESPONSES_CUSTOM_TOOL.to_string(),
            function: FunctionCall {
                name: "apply_patch".to_string(),
                arguments: "123".to_string(),
            },
            response_custom_tool_call: Some(ResponseCustomToolCall {
                call_id: "call_numeric".to_string(),
                name: "apply_patch".to_string(),
                input: "123".to_string(),
            }),
            index: 0,
            ..Default::default()
        };
        assert_eq!(
            tool_call_to_anthropic(&numeric_custom)["input"],
            json!({"input": "123"})
        );
    }

    #[test]
    fn response_roundtrip_preserves_anthropic_server_tool_blocks() {
        let source = json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet",
            "content": [{
                "type": "server_tool_use",
                "id": "srv_1",
                "name": "web_search",
                "input": {"query": "rust"}
            }, {
                "type": "web_search_tool_result",
                "tool_use_id": "srv_1",
                "content": [{"type": "web_search_result", "title": "Rust"}]
            }, {
                "type": "text",
                "text": "done"
            }],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });

        let roundtripped = roundtrip_response(source);

        assert_eq!(roundtripped["content"][0]["type"], "server_tool_use");
        assert_eq!(roundtripped["content"][0]["input"]["query"], "rust");
        assert_eq!(roundtripped["content"][1]["type"], "web_search_tool_result");
        assert_eq!(roundtripped["content"][2]["text"], "done");
    }
}
