use super::super::llm::{
    ApiFormat, Choice, DocumentUrl, Function, FunctionCall, GoogleTools, ImageUrl, Message,
    MessageContent, MessageContentPart, Request, RequestType, Response, Stop, Tool, ToolCall,
    ToolChoice, Usage, TOOL_TYPE_FUNCTION, TOOL_TYPE_GOOGLE_CODE_EXECUTION,
    TOOL_TYPE_GOOGLE_SEARCH, TOOL_TYPE_GOOGLE_URL_CONTEXT, TOOL_TYPE_RESPONSES_CUSTOM_TOOL,
};
use super::super::shared::signature::{
    decode_signature_for, encode_signature, metadata_signature, metadata_signature_raw,
    SignatureProvider, DEFAULT_GEMINI_THOUGHT_SIGNATURE, GEMINI_THOUGHT_SIGNATURE_METADATA_KEY,
};
use super::super::shared::tool_media::{
    cleaned_tool_result_text, inline_image_data, plan_tool_result_images, ToolImageScope,
    ToolResultMediaPlan, TOOL_RESULT_MEDIA_ATTACHED_MARKER,
};
use super::super::shared::tool_schema::sanitize_schema_required_null_recursive;
use super::super::shared::{
    budget_tokens_to_reasoning_effort, extract_error_code, extract_error_message,
    extract_error_type, instruction_hoist_plan, json_string, normalize_function_parameters_owned,
    placement_for_api_format, reasoning_effort_to_budget_tokens,
    standalone_in_place_developer_notice, stop_from_value, tool_arguments_value,
    tool_choice_from_gemini,
};
use super::super::types::AiProtocol;
use super::{synthesize_gemini_tool_id, SYNTHETIC_GEMINI_TOOL_ID_PREFIX};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GeminiToolSchemaHint {
    pub expected_keys: Vec<String>,
    pub required_keys: Vec<String>,
}

/// Extract tool parameter-shape hints from the source request for Gemini
/// response rectification. Supports the three request shapes that can target
/// Gemini Native:
/// - Anthropic Messages: `tools[].name` + `tools[].input_schema`
/// - OpenAI Chat: `tools[].function.name` + `tools[].function.parameters`
/// - OpenAI Responses: `tools[].name` + `tools[].parameters` (top-level or
///   nested under a `function` object)
pub(crate) fn extract_gemini_tool_schema_hints(
    source: AiProtocol,
    body: &Value,
) -> HashMap<String, GeminiToolSchemaHint> {
    body.get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            let (name, input_schema) = match source {
                AiProtocol::AnthropicMessages => (
                    tool.get("name").and_then(Value::as_str)?,
                    tool.get("input_schema")?,
                ),
                AiProtocol::OpenAiChat => {
                    let function = tool.get("function")?;
                    (
                        function.get("name").and_then(Value::as_str)?,
                        function.get("parameters")?,
                    )
                }
                AiProtocol::OpenAiResponses => {
                    let nested_function = tool.get("function");
                    let name = tool
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            nested_function
                                .and_then(|function| function.get("name"))
                                .and_then(Value::as_str)
                        })?;
                    let parameters = tool.get("parameters").or_else(|| {
                        nested_function.and_then(|function| function.get("parameters"))
                    })?;
                    (name, parameters)
                }
                AiProtocol::GeminiNative => return None,
            };
            let input_schema = input_schema.as_object()?;
            let properties = input_schema.get("properties").and_then(Value::as_object)?;
            if properties.is_empty() {
                return None;
            }
            let expected_keys = properties.keys().cloned().collect::<Vec<_>>();
            let required_keys = input_schema
                .get("required")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_str().map(ToString::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Some((
                name.to_string(),
                GeminiToolSchemaHint {
                    expected_keys,
                    required_keys,
                },
            ))
        })
        .collect()
}

/// Repair Gemini tool arguments that were emitted against a slightly wrong
/// view of the Anthropic tool schema (cc-switch `rectify_tool_call_args`).
pub(crate) fn rectify_gemini_tool_call_args(
    name: &str,
    args: &mut Value,
    hints: &HashMap<String, GeminiToolSchemaHint>,
) -> bool {
    let Some(hint) = hints.get(name) else {
        return false;
    };
    let Some(args_object) = args.as_object_mut() else {
        return false;
    };
    if args_object.is_empty() || hint.expected_keys.is_empty() {
        return false;
    }
    let mut changed = false;

    if hint.expected_keys.iter().any(|key| key == "skill")
        && !args_object.contains_key("skill")
    {
        if let Some(value) = args_object.remove("name") {
            args_object.insert("skill".to_string(), value);
            changed = true;
        }
    }

    let expects_parameters_key = hint
        .expected_keys
        .iter()
        .any(|key| key == "parameters");
    if !expects_parameters_key {
        let parameters_object = args_object
            .get("parameters")
            .and_then(Value::as_object)
            .cloned();
        if let Some(parameters_object) = parameters_object {
            let extracted_parameters = hint
                .expected_keys
                .iter()
                .filter_map(|expected_key| {
                    if args_object.contains_key(expected_key) {
                        return None;
                    }
                    let value = parameters_object.get(expected_key)?;
                    let normalized_value = match value {
                        Value::Array(values) if values.len() == 1 => values[0].clone(),
                        _ => value.clone(),
                    };
                    Some((expected_key.clone(), normalized_value))
                })
                .collect::<Vec<_>>();
            if !extracted_parameters.is_empty() {
                for (expected_key, normalized_value) in extracted_parameters {
                    args_object.insert(expected_key, normalized_value);
                }
                args_object.remove("parameters");
                changed = true;
            }
        }
    }

    if hint
        .required_keys
        .iter()
        .all(|key| args_object.contains_key(key.as_str()))
    {
        return changed;
    }

    let expected_key_set = hint
        .expected_keys
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let unexpected_keys = args_object
        .keys()
        .filter(|key| !expected_key_set.contains(key.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    if unexpected_keys.len() != 1 {
        return false;
    }

    let target_key = hint
        .required_keys
        .iter()
        .find(|key| !args_object.contains_key(key.as_str()))
        .cloned()
        .or_else(|| {
            if hint.expected_keys.len() == 1 && args_object.len() == 1 {
                hint.expected_keys.first().cloned()
            } else {
                None
            }
        });
    let Some(target_key) = target_key else {
        return false;
    };
    if args_object.contains_key(&target_key) {
        return false;
    }

    let source_key = &unexpected_keys[0];
    let Some(value) = args_object.remove(source_key) else {
        return false;
    };
    args_object.insert(target_key, value);
    true
}

pub fn gemini_request_to_llm(mut body: Value) -> Request {
    let mut request = Request {
        model: body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        stream: body.get("stream").and_then(Value::as_bool),
        request_type: Some(RequestType::Chat),
        api_format: Some(ApiFormat::GeminiContents),
        ..Default::default()
    };
    if let Some(config) = body.get("generationConfig") {
        request.max_tokens = config.get("maxOutputTokens").and_then(Value::as_i64);
        request.temperature = config.get("temperature").and_then(Value::as_f64);
        request.top_p = config.get("topP").and_then(Value::as_f64);
        request.presence_penalty = config.get("presencePenalty").and_then(Value::as_f64);
        request.frequency_penalty = config.get("frequencyPenalty").and_then(Value::as_f64);
        request.seed = config.get("seed").and_then(Value::as_i64);
        request.stop = stop_from_value(config.get("stopSequences"));
        request.response_format = gemini_response_format(config);
        request.reasoning_effort = config
            .get("thinkingConfig")
            .and_then(reasoning_effort_from_gemini_thinking_config);
    }
    request.tool_choice =
        tool_choice_from_gemini(body.pointer("/toolConfig/functionCallingConfig"));
    if let Some(system) = gemini_parts_text(
        body.pointer("/systemInstruction/parts")
            .or_else(|| body.pointer("/system_instruction/parts")),
    ) {
        request.messages.push(Message {
            role: "system".to_string(),
            content: MessageContent::Text(system),
            ..Default::default()
        });
    }
    if let Some(contents) = body.get_mut("contents").and_then(Value::as_array_mut) {
        resolve_gemini_request_tool_ids(contents);
        for content in contents {
            request
                .messages
                .extend(gemini_request_content_to_llm_messages(content));
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        request.tools = tools.iter().flat_map(gemini_tool_to_llm).collect();
    }
    request
}

fn resolve_gemini_request_tool_ids(contents: &mut [Value]) {
    let mut pending_calls: Vec<(String, String)> = Vec::new();
    for content in contents {
        let is_model_turn = content.get("role").and_then(Value::as_str) == Some("model");
        let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) else {
            pending_calls.clear();
            continue;
        };
        if is_model_turn
            || !parts
                .iter()
                .any(|part| part.get("functionResponse").is_some())
        {
            pending_calls.clear();
        }
        for part in parts.iter_mut() {
            let Some(call) = part.get_mut("functionCall").and_then(Value::as_object_mut) else {
                continue;
            };
            let call_id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| {
                    let id = synthesize_gemini_tool_id();
                    call.insert("id".to_string(), json!(id));
                    id
                });
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
            pending_calls.push((name.to_string(), call_id));
        }

        // Native IDs take precedence even when a later result is explicit and
        // an earlier result omits its ID. Never let name matching consume it.
        for part in parts.iter() {
            if let Some(id) = part
                .pointer("/functionResponse/id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                pending_calls.retain(|(_, call_id)| call_id != id);
            }
        }
        for part in parts.iter_mut() {
            let Some(response) = part
                .get_mut("functionResponse")
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            if response
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty())
            {
                continue;
            }
            let name = response
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(index) = pending_calls
                .iter()
                .position(|(call_name, _)| call_name == name)
            {
                // Older Gemini history may have no IDs. Match each occurrence
                // once, in call order, rather than reusing the last same-name ID.
                let (_, call_id) = pending_calls.remove(index);
                response.insert("id".to_string(), json!(call_id));
            }
        }
    }
}

fn reasoning_effort_from_gemini_thinking_config(config: &Value) -> Option<String> {
    // `includeThoughts` only controls whether thought summaries are returned;
    // it does not turn thinking on or off, so it must never map to `none`.
    if let Some(level) = config.get("thinkingLevel").and_then(Value::as_str) {
        return match level.trim().to_ascii_lowercase().as_str() {
            "none" | "off" => Some("none".to_string()),
            "minimal" | "low" => Some("low".to_string()),
            "medium" => Some("medium".to_string()),
            "high" => Some("high".to_string()),
            "persistent" => Some("persistent".to_string()),
            _ => None,
        };
    }
    let budget = config.get("thinkingBudget").and_then(Value::as_i64)?;
    if budget == 0 {
        return Some("none".to_string());
    }
    if budget < 0 {
        // Negative budgets (e.g. `-1`) mean dynamic thinking on Gemini 2.5;
        // keep downstream defaults instead of turning thinking off.
        return None;
    }
    Some(budget_tokens_to_reasoning_effort(budget).to_string())
}

fn gemini_tool_to_llm(tool: &Value) -> Vec<Tool> {
    let mut tools = Vec::new();
    if let Some(declarations) = tool.get("functionDeclarations").and_then(Value::as_array) {
        tools.extend(declarations.iter().filter_map(|declaration| {
            let name = declaration.get("name").and_then(Value::as_str)?;
            Some(Tool {
                tool_type: TOOL_TYPE_FUNCTION.to_string(),
                function: Some(Function {
                    name: name.to_string(),
                    description: declaration
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    parameters: declaration
                        .get("parametersJsonSchema")
                        .or_else(|| declaration.get("parameters"))
                        .cloned()
                        .map(normalize_gemini_schema),
                    ..Default::default()
                }),
                ..Default::default()
            })
        }));
    }
    if let Some(search) = tool.get("googleSearch") {
        tools.push(Tool {
            tool_type: TOOL_TYPE_GOOGLE_SEARCH.to_string(),
            google: Some(GoogleTools {
                search: Some(search.clone()),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    if let Some(code_execution) = tool.get("codeExecution") {
        tools.push(Tool {
            tool_type: TOOL_TYPE_GOOGLE_CODE_EXECUTION.to_string(),
            google: Some(GoogleTools {
                code_execution: Some(code_execution.clone()),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    if let Some(url_context) = tool.get("urlContext") {
        tools.push(Tool {
            tool_type: TOOL_TYPE_GOOGLE_URL_CONTEXT.to_string(),
            google: Some(GoogleTools {
                url_context: Some(url_context.clone()),
                ..Default::default()
            }),
            ..Default::default()
        });
    }
    tools
}

fn normalize_gemini_schema(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(normalize_gemini_schema)
                .collect::<Vec<_>>(),
        ),
        Value::Object(object) => Value::Object(
            object
                .into_iter()
                .map(|(key, value)| {
                    let normalized = if key == "type" {
                        value
                            .as_str()
                            .map(|text| json!(text.to_ascii_lowercase()))
                            .unwrap_or_else(|| normalize_gemini_schema(value))
                    } else {
                        normalize_gemini_schema(value)
                    };
                    (key, normalized)
                })
                .collect(),
        ),
        other => other,
    }
}

fn gemini_parts_text(parts: Option<&Value>) -> Option<String> {
    let text = parts
        .and_then(Value::as_array)?
        .iter()
        .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    (!text.is_empty()).then_some(text)
}

fn gemini_request_content_to_llm_messages(content: &Value) -> Vec<Message> {
    let Some(parts) = content.get("parts").and_then(Value::as_array) else {
        return vec![gemini_content_to_llm(content)];
    };
    let function_response_count = parts
        .iter()
        .filter(|part| part.get("functionResponse").is_some())
        .count();
    if function_response_count <= 1 {
        return vec![gemini_content_to_llm(content)];
    }

    let mut messages = Vec::with_capacity(function_response_count);
    let mut segment_parts = Vec::new();
    for part in parts {
        if part.get("functionResponse").is_some() {
            if !segment_parts.is_empty() {
                messages.push(gemini_content_segment_to_llm(
                    content,
                    std::mem::take(&mut segment_parts),
                ));
            }
        }
        segment_parts.push(part.clone());
    }
    if !segment_parts.is_empty() {
        messages.push(gemini_content_segment_to_llm(content, segment_parts));
    }
    messages
}

fn gemini_content_segment_to_llm(content: &Value, parts: Vec<Value>) -> Message {
    let mut segment = content.clone();
    if let Some(object) = segment.as_object_mut() {
        object.insert("parts".to_string(), Value::Array(parts));
    }
    gemini_content_to_llm(&segment)
}

fn gemini_content_to_llm(content: &Value) -> Message {
    gemini_content_to_llm_with_hints(content, None)
}

fn gemini_content_to_llm_with_hints(
    content: &Value,
    tool_schema_hints: Option<&HashMap<String, GeminiToolSchemaHint>>,
) -> Message {
    let role = match content.get("role").and_then(Value::as_str) {
        Some("model") => "assistant",
        _ => "user",
    }
    .to_string();
    let mut parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut tool_result: Option<Message> = None;
    let mut reasoning_chunks = Vec::new();
    let mut reasoning_signature = None;
    if let Some(gemini_parts) = content.get("parts").and_then(Value::as_array) {
        for (index, part) in gemini_parts.iter().enumerate() {
            if part.get("thought").and_then(Value::as_bool) == Some(true) {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !text.is_empty() {
                        reasoning_chunks.push(text.to_string());
                    }
                }
                if let Some(signature) = gemini_part_thought_signature(part) {
                    reasoning_signature =
                        Some(encode_signature(SignatureProvider::Gemini, signature));
                }
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                parts.push(MessageContentPart {
                    part_type: "text".to_string(),
                    text: Some(text.to_string()),
                    ..Default::default()
                });
            }
            if let Some(inline_data) = part.get("inlineData").or_else(|| part.get("inline_data")) {
                let mime = inline_data
                    .get("mimeType")
                    .or_else(|| inline_data.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                let data = inline_data
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                parts.push(gemini_media_part_to_llm(
                    mime,
                    format!("data:{mime};base64,{data}"),
                ));
            }
            if let Some(file_data) = part.get("fileData").or_else(|| part.get("file_data")) {
                let uri = file_data
                    .get("fileUri")
                    .or_else(|| file_data.get("file_uri"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !uri.is_empty() {
                    let mime = file_data
                        .get("mimeType")
                        .or_else(|| file_data.get("mime_type"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    parts.push(gemini_media_part_to_llm(mime, uri.to_string()));
                }
            }
            if let Some(function_call) = part.get("functionCall") {
                let mut transformer_metadata = HashMap::new();
                if let Some(signature) = gemini_part_thought_signature(part) {
                    let encoded = encode_signature(SignatureProvider::Gemini, signature);
                    transformer_metadata.insert(
                        GEMINI_THOUGHT_SIGNATURE_METADATA_KEY.to_string(),
                        metadata_signature(&encoded),
                    );
                    if reasoning_signature.is_none() && tool_calls.is_empty() {
                        reasoning_signature = Some(encoded);
                    }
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
                if let Some(hints) = tool_schema_hints {
                    rectify_gemini_tool_call_args(&function_name, &mut arguments, hints);
                }
                tool_calls.push(ToolCall {
                    id: function_call
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(synthesize_gemini_tool_id),
                    tool_type: TOOL_TYPE_FUNCTION.to_string(),
                    function: FunctionCall {
                        name: function_name,
                        arguments: json_string(&arguments),
                    },
                    index,
                    transformer_metadata,
                    ..Default::default()
                });
            }
            if let Some(function_response) = part.get("functionResponse") {
                let function_name = function_response
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let tool_call_id = function_response
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(ToString::to_string)
                    .or_else(|| (!function_name.is_empty()).then(|| function_name.clone()));
                tool_result = Some(Message {
                    role: "tool".to_string(),
                    tool_call_id,
                    tool_call_name: (!function_name.is_empty()).then_some(function_name),
                    content: gemini_function_response_content(function_response),
                    ..Default::default()
                });
            }
        }
    }
    let reasoning = (!reasoning_chunks.is_empty()).then(|| reasoning_chunks.join(""));
    if let Some(mut tool_result) = tool_result {
        if !parts.is_empty() {
            let mut combined = match tool_result.content {
                MessageContent::Text(text) if !text.is_empty() => vec![MessageContentPart {
                    part_type: "text".to_string(),
                    text: Some(text),
                    ..Default::default()
                }],
                MessageContent::Parts(parts) => parts,
                _ => Vec::new(),
            };
            combined.extend(parts);
            tool_result.content = MessageContent::Parts(combined);
        }
        return tool_result;
    }
    Message {
        role,
        content: MessageContent::Parts(parts),
        tool_calls,
        reasoning_content: reasoning.clone(),
        reasoning,
        reasoning_signature,
        ..Default::default()
    }
}

fn gemini_part_thought_signature(part: &Value) -> Option<&str> {
    part.get("thoughtSignature")
        .or_else(|| part.get("thought_signature"))
        .and_then(Value::as_str)
        .filter(|signature| !signature.is_empty())
}

fn gemini_media_part_to_llm(mime: &str, url: String) -> MessageContentPart {
    if is_gemini_document_mime(mime) {
        return MessageContentPart {
            part_type: "document".to_string(),
            document: Some(DocumentUrl {
                url,
                mime_type: mime.to_string(),
            }),
            ..Default::default()
        };
    }

    MessageContentPart {
        part_type: "image_url".to_string(),
        image_url: Some(ImageUrl { url, detail: None }),
        ..Default::default()
    }
}

fn is_gemini_document_mime(mime: &str) -> bool {
    let normalized = mime.to_ascii_lowercase();
    normalized.starts_with("application/pdf")
        || normalized.starts_with("application/msword")
        || normalized.starts_with("application/vnd.openxmlformats-officedocument")
        || normalized.starts_with("application/vnd.ms-")
        || normalized.starts_with("text/")
}

/// Infer an image MIME type from a remote URL's path extension. Gemini
/// `fileData` for images needs `mimeType`; unknown extensions stay unset
/// rather than guessing a wrong value (AxonHub 833853eb / cbe84256).
fn gemini_image_mime_from_url(url: &str) -> Option<&'static str> {
    // Only the last path segment's extension counts. Strip query/fragment
    // first so a pathless URL (`https://example.com?next=https://.../a.png`)
    // never splits on a `/` inside the query, then strip `scheme://authority`
    // so a domain like `example.png` or an earlier segment (`/v1.png/raw`) is
    // never mistaken for a file extension.
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let path = match without_query.split_once("://") {
        Some((_, authority_and_path)) => authority_and_path.split_once('/')?.1,
        None => without_query,
    };
    let file_name = path.rsplit('/').next()?;
    let (_, extension) = file_name.rsplit_once('.')?;
    match extension.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "avif" => Some("image/avif"),
        "heic" => Some("image/heic"),
        "heif" => Some("image/heif"),
        _ => None,
    }
}

fn gemini_function_response_text(response: Option<&Value>) -> String {
    match response {
        Some(Value::String(text)) => text.clone(),
        Some(value) => value
            .get("content")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| serde_json::to_string(value).unwrap_or_default()),
        None => String::new(),
    }
}

fn gemini_function_response_content(function_response: &Value) -> MessageContent {
    let response_text = gemini_function_response_text(function_response.get("response"));
    let Some(media_parts) = function_response.get("parts").and_then(Value::as_array) else {
        return MessageContent::Text(response_text);
    };

    let mut parts = Vec::new();
    if !response_text.is_empty() {
        parts.push(MessageContentPart {
            part_type: "text".to_string(),
            text: Some(response_text.clone()),
            ..Default::default()
        });
    }
    for part in media_parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            parts.push(MessageContentPart {
                part_type: "text".to_string(),
                text: Some(text.to_string()),
                ..Default::default()
            });
            continue;
        }
        if let Some(inline_data) = part.get("inlineData").or_else(|| part.get("inline_data")) {
            let mime = inline_data
                .get("mimeType")
                .or_else(|| inline_data.get("mime_type"))
                .and_then(Value::as_str)
                .unwrap_or("image/png");
            let data = inline_data
                .get("data")
                .and_then(Value::as_str)
                .unwrap_or_default();
            parts.push(gemini_media_part_to_llm(
                mime,
                format!("data:{mime};base64,{data}"),
            ));
            continue;
        }
        if let Some(file_data) = part.get("fileData").or_else(|| part.get("file_data")) {
            let uri = file_data
                .get("fileUri")
                .or_else(|| file_data.get("file_uri"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !uri.is_empty() {
                let mime = file_data
                    .get("mimeType")
                    .or_else(|| file_data.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                parts.push(gemini_media_part_to_llm(mime, uri.to_string()));
            }
        }
    }

    if parts.is_empty() {
        MessageContent::Text(response_text)
    } else {
        MessageContent::Parts(parts)
    }
}

pub fn llm_request_to_gemini(request: Request) -> Value {
    let mut system_chunks = Vec::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut tool_names_by_id = HashMap::new();
    let mut tool_call_order = HashMap::new();
    let mut pending_tool_results = Vec::new();
    let mut deferred_mid_system_messages: Vec<String> = Vec::new();
    let supports_multimodal_function_response = is_gemini_3_or_newer_model(&request.model);
    let placement = placement_for_api_format(request.api_format);
    let hoist_plan = instruction_hoist_plan(&request.messages, placement);
    let mut awaiting_tool_responses = false;
    for (msg_index, message) in request.messages.into_iter().enumerate() {
        if message.role == "tool" {
            pending_tool_results.push(message);
            continue;
        }
        if message.role == "system" || message.role == "developer" {
            let text = match &message.content {
                MessageContent::Empty => String::new(),
                MessageContent::Text(text) => text.clone(),
                MessageContent::Parts(parts) => parts
                    .iter()
                    .filter_map(|part| part.text.as_deref())
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
            };
            if text.is_empty() {
                continue;
            }
            if hoist_plan.get(msg_index).copied().unwrap_or(true) {
                // A standalone developer notice (<command_sessions>,
                // <current_time_reminder>) keeps its history position instead
                // of rewriting systemInstruction and the cached prefix.
                // Never split a functionCall from its functionResponse, and
                // never rewrite an older user turn: flush pending tool results
                // as their own turn, then append a fresh user turn.
                if !(awaiting_tool_responses && pending_tool_results.is_empty()) {
                    if let Some(notice) =
                        standalone_in_place_developer_notice(&message.content)
                    {
                        if !pending_tool_results.is_empty() {
                            append_gemini_tool_result_batch(
                                &mut contents,
                                &mut pending_tool_results,
                                &tool_names_by_id,
                                &tool_call_order,
                                supports_multimodal_function_response,
                            );
                        }
                        if !contents.is_empty() {
                            contents.push(json!({
                                "role": "user",
                                "parts": [{ "text": notice }]
                            }));
                            awaiting_tool_responses = false;
                            continue;
                        }
                    }
                }
                system_chunks.push(text);
            } else if awaiting_tool_responses || !pending_tool_results.is_empty() {
                // Keep mid-conversation system reminders after functionResponse
                // so model(functionCall) -> user(functionResponse) stays adjacent
                // even when a reminder appears between parallel tool results
                // (cc-switch da830bfd).
                deferred_mid_system_messages.push(text);
            } else {
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": text }]
                }));
            }
            continue;
        }
        if !pending_tool_results.is_empty() {
            append_gemini_tool_result_batch(
                &mut contents,
                &mut pending_tool_results,
                &tool_names_by_id,
                &tool_call_order,
                supports_multimodal_function_response,
            );
            for text in deferred_mid_system_messages.drain(..) {
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": text }]
                }));
            }
        }
        if !deferred_mid_system_messages.is_empty() {
            for text in deferred_mid_system_messages.drain(..) {
                contents.push(json!({
                    "role": "user",
                    "parts": [{ "text": text }]
                }));
            }
        }
        awaiting_tool_responses = !message.tool_calls.is_empty();
        for (index, tool_call) in message.tool_calls.iter().enumerate() {
            if !tool_call.id.is_empty() && !tool_call.function.name.is_empty() {
                tool_names_by_id.insert(tool_call.id.clone(), tool_call.function.name.clone());
                tool_call_order.insert(tool_call.id.clone(), index);
            }
        }
        contents.push(llm_message_to_gemini_content(message));
    }
    append_gemini_tool_result_batch(
        &mut contents,
        &mut pending_tool_results,
        &tool_names_by_id,
        &tool_call_order,
        supports_multimodal_function_response,
    );
    for text in deferred_mid_system_messages.drain(..) {
        contents.push(json!({
            "role": "user",
            "parts": [{ "text": text }]
        }));
    }
    let mut body = json!({
        "contents": contents
    });
    if !system_chunks.is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": system_chunks.join("\n\n") }]
        });
    }
    let mut generation_config = Map::new();
    let resolved_max_tokens = request.max_tokens.or(request.max_completion_tokens);
    if let Some(max_tokens) = resolved_max_tokens {
        generation_config.insert("maxOutputTokens".to_string(), json!(max_tokens));
    }
    if let Some(temperature) = request.temperature {
        generation_config.insert("temperature".to_string(), json!(temperature));
    }
    if let Some(top_p) = request.top_p {
        generation_config.insert("topP".to_string(), json!(top_p));
    }
    if let Some(presence_penalty) = request.presence_penalty {
        generation_config.insert("presencePenalty".to_string(), json!(presence_penalty));
    }
    if let Some(frequency_penalty) = request.frequency_penalty {
        generation_config.insert("frequencyPenalty".to_string(), json!(frequency_penalty));
    }
    if let Some(seed) = request.seed {
        generation_config.insert("seed".to_string(), json!(seed));
    }
    if let Some(reasoning_effort) = &request.reasoning_effort {
        if let Some(thinking_config) =
            gemini_thinking_config(&request.model, reasoning_effort, resolved_max_tokens)
        {
            generation_config.insert("thinkingConfig".to_string(), thinking_config);
        }
    }
    if let Some(stop_sequences) = gemini_stop_sequences(request.stop) {
        generation_config.insert("stopSequences".to_string(), json!(stop_sequences));
    }
    if let Some(response_format) = request.response_format {
        match response_format.get("type").and_then(Value::as_str) {
            Some("json_schema") => {
                generation_config.insert("responseMimeType".to_string(), json!("application/json"));
                if let Some(schema) = response_format_schema_for_gemini(&response_format) {
                    generation_config.insert("responseJsonSchema".to_string(), schema);
                }
            }
            Some("json_object") => {
                generation_config.insert("responseMimeType".to_string(), json!("application/json"));
            }
            _ => {}
        }
    }
    if !generation_config.is_empty() {
        body["generationConfig"] = Value::Object(generation_config);
    }
    let has_strict_function_tool = request
        .tools
        .iter()
        .any(|tool| tool.function.as_ref().and_then(|function| function.strict) == Some(true));
    let mut tool_config = gemini_tool_config(request.tool_choice);
    if has_strict_function_tool {
        apply_gemini_strict_tool_mode(&mut tool_config);
    }
    if let Some(tool_config) = tool_config {
        body["toolConfig"] = tool_config;
    }
    if !request.tools.is_empty() {
        let mut tools = Vec::new();
        let function_declarations = request
            .tools
            .iter()
            .filter_map(|tool| {
                let (name, description, parameters) = match tool.function.as_ref() {
                    Some(function) => (
                        function.name.clone(),
                        function.description.clone(),
                        function
                            .parameters_json_schema
                            .clone()
                            .or_else(|| function.parameters.clone()),
                    ),
                    None => {
                        // Responses custom tools carry no `function`; declare
                        // them as a function taking the raw `input` string so
                        // the model can call them and `tool_choice` names
                        // resolve to a declared tool. Chat-compatible custom
                        // tools already have `function` and keep their shape.
                        let custom = tool.response_custom_tool.as_ref()?;
                        if custom.name.trim().is_empty() {
                            return None;
                        }
                        (
                            custom.name.clone(),
                            custom.description.clone(),
                            Some(gemini_custom_tool_parameters()),
                        )
                    }
                };
                let parameters = parameters
                    .map(gemini_function_parameters_value)
                    .unwrap_or_else(|| {
                        GeminiFunctionParameters::Schema(empty_gemini_function_parameters())
                    });
                let mut declaration = Map::new();
                declaration.insert("name".to_string(), json!(name));
                declaration.insert("description".to_string(), json!(description));
                match parameters {
                    GeminiFunctionParameters::Schema(schema) => {
                        declaration.insert("parameters".to_string(), schema);
                    }
                    GeminiFunctionParameters::JsonSchema(schema) => {
                        declaration.insert("parametersJsonSchema".to_string(), schema);
                    }
                }
                Some(Value::Object(declaration))
            })
            .collect::<Vec<_>>();
        if !function_declarations.is_empty() {
            tools.push(json!({ "functionDeclarations": function_declarations }));
        }
        for tool in request.tools {
            match tool.tool_type.as_str() {
                TOOL_TYPE_GOOGLE_SEARCH => tools.push(json!({
                    "googleSearch": tool
                        .google
                        .and_then(|google| google.search)
                        .unwrap_or_else(|| json!({}))
                })),
                TOOL_TYPE_GOOGLE_CODE_EXECUTION => tools.push(json!({
                    "codeExecution": tool
                        .google
                        .and_then(|google| google.code_execution)
                        .unwrap_or_else(|| json!({}))
                })),
                TOOL_TYPE_GOOGLE_URL_CONTEXT => tools.push(json!({
                    "urlContext": tool
                        .google
                        .and_then(|google| google.url_context)
                        .unwrap_or_else(|| json!({}))
                })),
                _ => {}
            }
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
    }
    body
}

enum GeminiFunctionParameters {
    Schema(Value),
    JsonSchema(Value),
}

fn gemini_function_parameters_value(parameters: Value) -> GeminiFunctionParameters {
    let Value::Object(_) = parameters else {
        return GeminiFunctionParameters::Schema(empty_gemini_function_parameters());
    };
    // Clean the schema before deciding the wire path: `parametersJsonSchema`
    // keeps the caller's structure (root `anyOf` / `oneOf` / `$ref`), so
    // forcing `type: "object"` + `properties: {}` first would destroy it.
    let mut schema = parameters;
    strip_gemini_json_schema_meta(&mut schema);
    sanitize_schema_required_null_recursive(&mut schema);
    // A root-level union or reference has no object shape the legacy Gemini
    // `Schema` message can express (its root must be an object), so it always
    // keeps the full JSON Schema instead of growing a synthetic root object.
    let root_union = schema.as_object().is_some_and(|object| {
        ["anyOf", "oneOf", "$ref"]
            .iter()
            .any(|key| object.contains_key(*key))
    });
    if root_union || requires_parameters_json_schema(&schema) {
        return GeminiFunctionParameters::JsonSchema(schema);
    }
    let mut schema = normalize_function_parameters_owned(Some(schema));
    if let Some(object) = schema.as_object_mut() {
        if object.get("type").and_then(Value::as_str) == Some("object")
            && !object.contains_key("properties")
        {
            object.insert("properties".to_string(), json!({}));
        }
    }
    GeminiFunctionParameters::Schema(schema)
}

fn empty_gemini_function_parameters() -> Value {
    json!({ "type": "object", "properties": {} })
}

fn gemini_custom_tool_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "input": { "type": "string" }
        },
        "required": ["input"]
    })
}

/// Legacy Gemini `Schema` keywords. Anything outside this set must use
/// `parametersJsonSchema` instead (AxonHub 81029467-compatible behavior).
const LEGACY_GEMINI_SCHEMA_KEYS: &[&str] = &[
    "type",
    "format",
    "title",
    "description",
    "nullable",
    "enum",
    "maxItems",
    "minItems",
    "properties",
    "required",
    "minProperties",
    "maxProperties",
    "minLength",
    "maxLength",
    "pattern",
    "example",
    "propertyOrdering",
    "default",
    "minimum",
    "maximum",
    "items",
    "anyOf",
];

fn requires_parameters_json_schema(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        // A schema must be an object; booleans/arrays/scalars cannot be
        // expressed in Gemini's legacy Schema message.
        return true;
    };
    match object.get("type") {
        // Missing `type` is valid in legacy schemas (e.g. `anyOf` branches);
        // an array or non-string `type` is not representable.
        None | Some(Value::String(_)) => {}
        Some(_) => return true,
    }
    if let Some(enum_values) = object.get("enum") {
        let Some(enum_items) = enum_values.as_array() else {
            return true;
        };
        if enum_items.iter().any(|item| !item.is_string()) {
            // Legacy Gemini Schema only supports string enums; boolean and
            // numeric enums need full JSON Schema.
            return true;
        }
    }
    for (key, child) in object {
        if !LEGACY_GEMINI_SCHEMA_KEYS.contains(&key.as_str()) {
            // Be conservative: unknown keywords may carry semantics the
            // legacy Schema message cannot express.
            return true;
        }
        match key.as_str() {
            "properties" => {
                let Some(properties) = child.as_object() else {
                    return true;
                };
                if properties.values().any(requires_parameters_json_schema) {
                    return true;
                }
            }
            "anyOf" => {
                let Some(branches) = child.as_array() else {
                    return true;
                };
                if branches.is_empty() || branches.iter().any(requires_parameters_json_schema) {
                    return true;
                }
            }
            "items" => {
                if requires_parameters_json_schema(child) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Remove `$schema` / `$id` only where a schema is expected. Data-valued keys
/// (`default`, `examples`, `const`, `enum`, …) keep their literal payloads so
/// property names and data objects are never rewritten.
fn strip_gemini_json_schema_meta(value: &mut Value) {
    let Value::Object(object) = value else {
        return;
    };
    object.remove("$schema");
    object.remove("$id");
    for (key, child) in object.iter_mut() {
        match key.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                if let Some(map) = child.as_object_mut() {
                    for schema in map.values_mut() {
                        strip_gemini_json_schema_meta(schema);
                    }
                }
            }
            "dependencies" => {
                // Values are either a schema or a property-name array; only
                // the schema form is traversed.
                if let Some(map) = child.as_object_mut() {
                    for schema in map.values_mut() {
                        strip_gemini_json_schema_meta(schema);
                    }
                }
            }
            "items" | "prefixItems" | "allOf" | "anyOf" | "oneOf" => match child {
                Value::Array(schemas) => {
                    for schema in schemas {
                        strip_gemini_json_schema_meta(schema);
                    }
                }
                schema => strip_gemini_json_schema_meta(schema),
            },
            "additionalItems"
            | "contains"
            | "propertyNames"
            | "additionalProperties"
            | "unevaluatedItems"
            | "unevaluatedProperties"
            | "contentSchema"
            | "not"
            | "if"
            | "then"
            | "else" => strip_gemini_json_schema_meta(child),
            _ => {}
        }
    }
}

enum GeminiThinkingControl {
    Budget { off: i64 },
    Level {
        minimal: bool,
        medium: bool,
        xhigh: bool,
    },
}

fn gemini_thinking_config(
    model: &str,
    reasoning_effort: &str,
    max_tokens: Option<i64>,
) -> Option<Value> {
    let control = gemini_thinking_control(model)?;
    let budget_tokens = reasoning_effort_to_budget_tokens(reasoning_effort, max_tokens)?;
    match control {
        GeminiThinkingControl::Level {
            minimal,
            medium,
            xhigh,
        } => Some(json!({
            "includeThoughts": budget_tokens > 0,
            "thinkingLevel": gemini_3_thinking_level(
                reasoning_effort,
                budget_tokens,
                minimal,
                medium,
                xhigh,
            )
        })),
        GeminiThinkingControl::Budget { off } => {
            let mut effective_budget = budget_tokens.min(24576);
            if off > 0 {
                // Gemini 2.5 Pro cannot disable thinking and rejects
                // thinkingBudget < 128 (cc-switch 93d0bf18).
                effective_budget = effective_budget.max(off);
            }
            Some(json!({
                "includeThoughts": budget_tokens > 0,
                "thinkingBudget": effective_budget
            }))
        }
    }
}

fn normalized_gemini_model_tail(model: &str) -> String {
    model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .trim()
        .to_ascii_lowercase()
}

fn parse_gemini_model_version_and_family(model: &str) -> Option<(u32, u32, String)> {
    let tail = normalized_gemini_model_tail(model);
    let (version, family) = tail.strip_prefix("gemini-")?.split_once('-')?;
    let (major, minor) = match version.split_once('.') {
        Some((major, minor)) => (major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?),
        None => (version.parse::<u32>().ok()?, 0),
    };
    Some((major, minor, family.to_string()))
}

fn gemini_thinking_control(model: &str) -> Option<GeminiThinkingControl> {
    const NON_CHAT_SEGMENTS: [&str; 8] = [
        "image",
        "tts",
        "live",
        "audio",
        "transcribe",
        "translate",
        "embedding",
        "imagen",
    ];
    let tail = normalized_gemini_model_tail(model);
    if tail
        .split('-')
        .any(|segment| NON_CHAT_SEGMENTS.contains(&segment))
    {
        return None;
    }
    // Relay aliases that already bake a thinking level into the model ID
    // (e.g. `gemini-3-pro-high`, `gemini-2.5-pro-low`) must not also receive
    // an overriding `thinkingConfig` (cc-switch 93d0bf18).
    if [
        "-minimal",
        "-low",
        "-medium",
        "-high",
        "-xhigh",
        "-max",
        "-none",
        "-off",
        "-nothinking",
        "-no-thinking",
    ]
    .iter()
    .any(|suffix| tail.ends_with(suffix))
    {
        return None;
    }
    let (major, minor, family) = parse_gemini_model_version_and_family(&tail)?;
    if major >= 3 {
        let minimal = family.starts_with("flash-lite")
            || (family.starts_with("flash") && matches!((major, minor), (3, 0) | (3, 6)));
        let medium = !((major, minor) == (3, 0) && family.starts_with("pro"));
        let xhigh =
            major >= 4 && (family.starts_with("neon") || family.starts_with("hydrogen"));
        return Some(GeminiThinkingControl::Level {
            minimal,
            medium,
            xhigh,
        });
    }
    if (major, minor) == (2, 5) {
        if family.starts_with("pro") {
            return Some(GeminiThinkingControl::Budget { off: 128 });
        }
        if family.starts_with("flash") {
            return Some(GeminiThinkingControl::Budget { off: 0 });
        }
    }
    None
}

fn is_gemini_3_or_newer_model(model: &str) -> bool {
    parse_gemini_model_version_and_family(model).is_some_and(|(major, _, _)| major >= 3)
}

fn gemini_3_thinking_level(
    reasoning_effort: &str,
    budget_tokens: i64,
    accepts_minimal: bool,
    accepts_medium: bool,
    accepts_xhigh: bool,
) -> &'static str {
    match reasoning_effort.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" | "minimal" | "min" => {
            if accepts_minimal {
                "minimal"
            } else {
                "low"
            }
        }
        "low" => "low",
        "medium" => {
            if accepts_medium {
                "medium"
            } else {
                "high"
            }
        }
        "xhigh" | "extra_high" => {
            if accepts_xhigh {
                "xhigh"
            } else {
                "high"
            }
        }
        "high" | "max" | "ultra" | "persistent" => "high",
        _ if budget_tokens <= 0 => {
            if accepts_minimal {
                "minimal"
            } else {
                "low"
            }
        }
        _ if budget_tokens <= 4096 => "low",
        _ if budget_tokens <= 10240 => {
            if accepts_medium {
                "medium"
            } else {
                "high"
            }
        }
        _ => "high",
    }
}

const GEMINI_RESPONSE_SCHEMA_NAME: &str = "gemini_response";

fn gemini_response_format(config: &Value) -> Option<Value> {
    // `responseJsonSchema` is already standard JSON Schema; `responseSchema`
    // is Gemini/OpenAPI 3.0 dialect and must be normalized before any OpenAI
    // target consumes it. Both need a stable `name`, which OpenAI json_schema
    // targets require (AxonHub inbound_convert.go 312-325).
    if let Some(schema) = config.get("responseJsonSchema").cloned() {
        return Some(gemini_json_schema_response_format(schema));
    }
    if let Some(schema) = config.get("responseSchema").cloned() {
        return Some(gemini_json_schema_response_format(
            normalize_gemini_response_schema(schema),
        ));
    }

    let mime = config.get("responseMimeType").and_then(Value::as_str)?;
    (mime == "application/json").then(|| json!({ "type": "json_object" }))
}

fn gemini_json_schema_response_format(schema: Value) -> Value {
    json!({
        "type": "json_schema",
        "json_schema": {
            "name": GEMINI_RESPONSE_SCHEMA_NAME,
            "schema": schema
        }
    })
}

/// Normalize a Gemini `responseSchema` (an OpenAPI 3.0 / Gemini Schema
/// subset) into standard JSON Schema:
///
/// - schema `type` strings are lower-cased (`OBJECT` -> `object`);
/// - `nullable: true` widens `type` with `"null"` and the keyword is removed;
/// - Gemini-only `propertyOrdering` is removed.
///
/// Only schema-bearing keywords are recursed into, so literal values inside
/// `default` / `example` / `enum` / `const` are never rewritten.
fn normalize_gemini_response_schema(value: Value) -> Value {
    match value {
        Value::Object(mut object) => {
            let nullable = object
                .remove("nullable")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            object.remove("propertyOrdering");
            let normalized_type = match object.remove("type") {
                Some(Value::String(text)) => Some(json!(text.to_ascii_lowercase())),
                Some(Value::Array(items)) => Some(Value::Array(
                    items
                        .into_iter()
                        .map(|item| match item {
                            Value::String(text) => json!(text.to_ascii_lowercase()),
                            other => other,
                        })
                        .collect(),
                )),
                Some(other) => Some(other),
                None => None,
            };
            if let Some(mut normalized_type) = normalized_type {
                if nullable {
                    normalized_type = match normalized_type {
                        Value::Array(mut items) => {
                            if !items.iter().any(|item| item.as_str() == Some("null")) {
                                items.push(json!("null"));
                            }
                            Value::Array(items)
                        }
                        Value::String(text) => json!([text, "null"]),
                        other => other,
                    };
                }
                object.insert("type".to_string(), normalized_type);
            }

            for key in [
                "properties",
                "patternProperties",
                "$defs",
                "definitions",
                "dependentSchemas",
            ] {
                if let Some(Value::Object(map)) = object.get_mut(key) {
                    for node in map.values_mut() {
                        *node = normalize_gemini_response_schema(std::mem::take(node));
                    }
                }
            }
            for key in [
                "items",
                "additionalProperties",
                "not",
                "if",
                "then",
                "else",
                "contains",
                "propertyNames",
            ] {
                if let Some(node) = object.get_mut(key) {
                    *node = normalize_gemini_response_schema(std::mem::take(node));
                }
            }
            for key in ["anyOf", "oneOf", "allOf", "prefixItems"] {
                if let Some(Value::Array(items)) = object.get_mut(key) {
                    for node in items.iter_mut() {
                        *node = normalize_gemini_response_schema(std::mem::take(node));
                    }
                }
            }
            Value::Object(object)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(normalize_gemini_response_schema)
                .collect(),
        ),
        other => other,
    }
}

fn response_format_schema_for_gemini(response_format: &Value) -> Option<Value> {
    response_format
        .pointer("/json_schema/schema")
        .or_else(|| response_format.get("schema"))
        .or_else(|| response_format.get("json_schema"))
        .cloned()
}

fn llm_message_to_gemini_content(message: Message) -> Value {
    let role = if message.role == "assistant" {
        "model"
    } else {
        "user"
    };
    let mut parts = Vec::new();
    if message.role == "tool" {
        return llm_tool_message_to_gemini_content(message, &HashMap::new(), false);
    }
    let message_signature = message
        .reasoning_signature
        .as_deref()
        .and_then(|signature| decode_signature_for(SignatureProvider::Gemini, signature));
    let has_tool_calls = !message.tool_calls.is_empty();
    let mut emitted_signature = false;

    if let Some(reasoning) = message
        .reasoning_content
        .as_deref()
        .or(message.reasoning.as_deref())
    {
        if !reasoning.is_empty() {
            let mut part = json!({ "text": reasoning, "thought": true });
            if !has_tool_calls {
                let signature = message_signature
                    .clone()
                    .unwrap_or_else(|| DEFAULT_GEMINI_THOUGHT_SIGNATURE.to_string());
                part["thoughtSignature"] = json!(signature);
                emitted_signature = true;
            }
            parts.push(part);
        }
    }
    match message.content {
        MessageContent::Text(text) => {
            if !text.is_empty() {
                parts.push(json!({ "text": text }));
            }
        }
        MessageContent::Parts(llm_parts) => {
            for part in llm_parts {
                match part.part_type.as_str() {
                    "text" | "input_text" | "output_text" => {
                        if let Some(text) = part.text {
                            parts.push(json!({ "text": text }));
                        }
                    }
                    "image_url" | "input_image" => {
                        if let Some(image) = part.image_url {
                            if let Some((mime, data)) = image
                                .url
                                .strip_prefix("data:")
                                .and_then(|rest| rest.split_once(";base64,"))
                            {
                                parts.push(json!({
                                    "inlineData": {
                                        "mimeType": mime,
                                        "data": data
                                    }
                                }));
                            } else if !image.url.is_empty() {
                                let mut file_data = json!({ "fileUri": image.url });
                                if let Some(mime_type) = gemini_image_mime_from_url(&image.url) {
                                    file_data["mimeType"] = json!(mime_type);
                                }
                                parts.push(json!({ "fileData": file_data }));
                            }
                        }
                    }
                    "document" => {
                        if let Some(document) = part.document {
                            if let Some(media_part) = gemini_document_media_part(&document) {
                                parts.push(media_part);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        MessageContent::Empty => {}
    }
    let tool_calls = message.tool_calls;
    let has_valid_tool_signature = tool_calls.iter().any(|tool_call| {
        metadata_signature_raw(
            tool_call
                .transformer_metadata
                .get(GEMINI_THOUGHT_SIGNATURE_METADATA_KEY),
        )
        .and_then(|signature| decode_signature_for(SignatureProvider::Gemini, &signature))
        .is_some()
    });
    for (tool_position, tool_call) in tool_calls.into_iter().enumerate() {
        let mut function_call = json!({
            "name": tool_call.function.name,
            "args": gemini_function_call_arguments_value(
                &tool_call.tool_type,
                &tool_call.function.arguments
            )
        });
        if !tool_call.id.starts_with(SYNTHETIC_GEMINI_TOOL_ID_PREFIX) && !tool_call.id.is_empty() {
            function_call["id"] = json!(tool_call.id);
        }
        let mut part = json!({ "functionCall": function_call });
        let tool_signature = metadata_signature_raw(
            tool_call
                .transformer_metadata
                .get(GEMINI_THOUGHT_SIGNATURE_METADATA_KEY),
        )
        .and_then(|signature| decode_signature_for(SignatureProvider::Gemini, &signature));
        let fallback_signature =
            (tool_position == 0 && !emitted_signature && !has_valid_tool_signature).then(|| {
                message_signature
                    .clone()
                    .unwrap_or_else(|| DEFAULT_GEMINI_THOUGHT_SIGNATURE.to_string())
            });
        if let Some(signature) = tool_signature.or(fallback_signature) {
            part["thoughtSignature"] = json!(signature);
            emitted_signature = true;
        }
        parts.push(part);
    }
    if !message.refusal.is_empty() {
        // Gemini has no refusal part; keep the refusal text instead of
        // emitting an empty `parts` array (or dropping it from responses).
        parts.push(json!({ "text": message.refusal }));
    }
    json!({ "role": role, "parts": parts })
}

/// Shape a tool call's raw arguments into Gemini `functionCall.args`, which is
/// `google.protobuf.Struct` and therefore must always be a JSON object.
pub(crate) fn gemini_function_call_arguments_value(tool_type: &str, raw_arguments: &str) -> Value {
    if tool_type == TOOL_TYPE_RESPONSES_CUSTOM_TOOL {
        // Responses custom tools stream raw text, not JSON. Expose it through
        // the same single `input` field used by the synthesized declaration.
        if raw_arguments.trim().is_empty() {
            return json!({});
        }
        return json!({ "input": raw_arguments });
    }
    gemini_object_arguments_value(tool_arguments_value(raw_arguments))
}

pub(crate) fn gemini_object_arguments_value(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        Value::String(text) => json!({ "input": text }),
        other => json!({ "value": other }),
    }
}

fn append_gemini_tool_result_batch(
    contents: &mut Vec<Value>,
    pending_results: &mut Vec<Message>,
    tool_names_by_id: &HashMap<String, String>,
    tool_call_order: &HashMap<String, usize>,
    supports_multimodal_function_response: bool,
) {
    if pending_results.is_empty() {
        return;
    }
    if pending_results.iter().any(|message| {
        message
            .tool_call_id
            .as_deref()
            .is_some_and(|id| id.starts_with(SYNTHETIC_GEMINI_TOOL_ID_PREFIX))
    }) {
        // IDs synthesized for older Gemini calls must be removed on replay.
        // Restore call order before removing them, or reversed completions of
        // the same function would silently exchange their results upstream.
        pending_results.sort_by_key(|message| {
            message
                .tool_call_id
                .as_ref()
                .and_then(|id| tool_call_order.get(id))
                .copied()
                .unwrap_or(usize::MAX)
        });
    }
    let mut parts = Vec::new();
    for message in pending_results.drain(..) {
        let mut content = llm_tool_message_to_gemini_content(
            message,
            tool_names_by_id,
            supports_multimodal_function_response,
        );
        if let Value::Array(result_parts) = content["parts"].take() {
            parts.extend(result_parts);
        }
    }
    contents.push(json!({"role": "user", "parts": parts}));
}

fn gemini_document_media_part(document: &DocumentUrl) -> Option<Value> {
    if let Some((mime, data)) = document
        .url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
    {
        return Some(json!({
            "inlineData": {
                "mimeType": mime,
                "data": data
            }
        }));
    }
    if !document.url.is_empty() {
        return Some(json!({
            "fileData": {
                "mimeType": document.mime_type,
                "fileUri": document.url
            }
        }));
    }
    None
}

fn strip_gemini_document_parts(content: MessageContent) -> (MessageContent, Vec<Value>) {
    let MessageContent::Parts(parts) = content else {
        return (content, Vec::new());
    };
    let mut kept = Vec::with_capacity(parts.len());
    let mut documents = Vec::new();
    for part in parts {
        if part.part_type == "document" {
            if let Some(media_part) = part
                .document
                .as_ref()
                .and_then(gemini_document_media_part)
            {
                documents.push(media_part);
            }
            continue;
        }
        kept.push(part);
    }
    (MessageContent::Parts(kept), documents)
}

fn llm_tool_message_to_gemini_content(
    message: Message,
    tool_names_by_id: &HashMap<String, String>,
    supports_multimodal_function_response: bool,
) -> Value {
    let tool_call_id = message.tool_call_id.clone().unwrap_or_default();
    let tool_call_name = message
        .tool_call_name
        .clone()
        .or_else(|| tool_names_by_id.get(&tool_call_id).cloned())
        .unwrap_or_else(|| tool_call_id.clone());
    let (content_without_documents, mut media_parts) =
        strip_gemini_document_parts(message.content);
    let media_plan = plan_tool_result_images(
        &content_without_documents,
        ToolImageScope::InlineImage,
        TOOL_RESULT_MEDIA_ATTACHED_MARKER,
    );
    let (response, image_parts) = match media_plan {
        Some(plan) => {
            let response = gemini_function_response_value_from_media(&plan);
            let image_parts = plan
                .images
                .into_iter()
                .filter_map(|image| {
                    inline_image_data(&image.url).map(|(media_type, data)| {
                        json!({
                            "inlineData": {
                                "mimeType": media_type,
                                "data": data
                            }
                        })
                    })
                })
                .collect::<Vec<_>>();
            (response, image_parts)
        }
        None => {
            let response_content = if content_without_documents.is_empty()
                && !media_parts.is_empty()
            {
                MessageContent::Text(TOOL_RESULT_MEDIA_ATTACHED_MARKER.to_string())
            } else {
                content_without_documents
            };
            (gemini_function_response_value(response_content), Vec::new())
        }
    };
    media_parts.extend(image_parts);
    let mut function_response = json!({
        "name": tool_call_name,
        "response": response
    });
    if !tool_call_id.is_empty() && !tool_call_id.starts_with(SYNTHETIC_GEMINI_TOOL_ID_PREFIX) {
        function_response["id"] = json!(tool_call_id);
    }
    let mut parts = Vec::new();
    if supports_multimodal_function_response && !media_parts.is_empty() {
        function_response["parts"] = Value::Array(media_parts);
        parts.push(json!({ "functionResponse": function_response }));
    } else {
        parts.push(json!({ "functionResponse": function_response }));
        if !media_parts.is_empty() {
            parts.push(json!({
                "text": format!("[ai-toolbox: media output of tool call {tool_call_id}]")
            }));
            parts.extend(media_parts);
        }
    }
    json!({ "role": "user", "parts": parts })
}

fn gemini_function_response_value(content: MessageContent) -> Value {
    let text = match content {
        MessageContent::Text(text) => text,
        other => serde_json::to_string(&other).unwrap_or_default(),
    };
    if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text) {
        let candidate = Value::Object(object);
        // Gemini interprets `$ref` keys anywhere inside `functionResponse.response`
        // as multimodal part pointers and rejects JSON Schema/OpenAPI payloads
        // with HTTP 400 (AxonHub 59bb6734). Wrap as raw text instead.
        if !value_contains_json_ref_key(&candidate) {
            return candidate;
        }
    }
    json!({ "result": text })
}

fn gemini_function_response_value_from_media(plan: &ToolResultMediaPlan) -> Value {
    let text = cleaned_tool_result_text(plan);
    if let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text) {
        let candidate = Value::Object(object);
        if !value_contains_json_ref_key(&candidate) {
            return candidate;
        }
    }
    json!({ "result": text })
}

fn value_contains_json_ref_key(value: &Value) -> bool {
    match value {
        Value::Object(object) => object
            .iter()
            .any(|(key, child)| key == "$ref" || value_contains_json_ref_key(child)),
        Value::Array(items) => items.iter().any(value_contains_json_ref_key),
        _ => false,
    }
}

fn gemini_stop_sequences(stop: Option<Stop>) -> Option<Vec<String>> {
    match stop {
        Some(Stop::String(text)) if !text.is_empty() => Some(vec![text]),
        // Gemini accepts at most 5 stop sequences.
        Some(Stop::Multiple(items)) if !items.is_empty() => {
            Some(items.into_iter().take(5).collect())
        }
        _ => None,
    }
}

/// Extract a function name from an allowed-tools selector. Chat uses the
/// nested `{type:"function", function:{name}}` shape, Responses uses the flat
/// `{type:"function", name}` shape; non-function selectors (e.g. MCP) are not
/// pinned as function names.
fn gemini_allowed_function_name(tool: &Value) -> Option<&str> {
    if tool.get("type").and_then(Value::as_str) != Some("function") {
        return None;
    }
    tool.get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            tool.pointer("/function/name")
                .and_then(Value::as_str)
                .filter(|name| !name.trim().is_empty())
        })
}

fn gemini_tool_config(choice: Option<ToolChoice>) -> Option<Value> {
    match choice {
        Some(ToolChoice::String(choice)) => Some(json!({
            "functionCallingConfig": {
                "mode": match choice.as_str() {
                    "none" => "NONE",
                    "required" | "any" => "ANY",
                    _ => "AUTO",
                }
            }
        })),
        // Gemini pins the permitted subset through `allowedFunctionNames`
        // when the mode is ANY (AxonHub 81029467). AUTO/NONE cannot name
        // functions, so they keep the mode only. A subset without a mode
        // behaves like a type-only choice: ANY constrained to the subset.
        Some(ToolChoice::AllowedTools(allowed)) => {
            let mode = match allowed.mode.as_deref() {
                Some("none") => "NONE",
                Some("required") | Some("any") => "ANY",
                Some("auto") => "AUTO",
                _ => "ANY",
            };
            let mut function_calling_config = json!({ "mode": mode });
            if mode == "ANY" {
                let allowed_names = allowed
                    .tools
                    .iter()
                    .filter_map(gemini_allowed_function_name)
                    .collect::<Vec<_>>();
                if !allowed_names.is_empty() {
                    function_calling_config["allowedFunctionNames"] = json!(allowed_names);
                }
            }
            Some(json!({ "functionCallingConfig": function_calling_config }))
        }
        // A type-only tool choice (e.g. "image_generation") has no function
        // name to constrain; emit ANY so Gemini still requires a tool call
        // without pinning to an empty/invalid function name.
        Some(ToolChoice::Named(named)) if named.function.name.is_empty() => Some(json!({
            "functionCallingConfig": {"mode": "ANY"}
        })),
        Some(ToolChoice::Named(named)) => Some(json!({
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": [named.function.name]
            }
        })),
        None => None,
    }
}

/// Strict function tools request schema-validated arguments (AxonHub
/// 81029467). Gemini has no per-tool strict flag, so promote an AUTO or absent
/// function-calling mode to VALIDATED while explicit NONE/ANY/named choices
/// keep their mode.
fn apply_gemini_strict_tool_mode(tool_config: &mut Option<Value>) {
    let Some(config) = tool_config.as_mut() else {
        *tool_config = Some(json!({
            "functionCallingConfig": {"mode": "VALIDATED"}
        }));
        return;
    };
    if config
        .pointer("/functionCallingConfig/mode")
        .and_then(Value::as_str)
        == Some("AUTO")
    {
        config["functionCallingConfig"]["mode"] = json!("VALIDATED");
    }
}

pub fn gemini_response_to_llm(body: Value) -> Response {
    gemini_response_to_llm_with_hints(body, None)
}

pub(crate) fn gemini_response_to_llm_with_hints(
    body: Value,
    tool_schema_hints: Option<&HashMap<String, GeminiToolSchemaHint>>,
) -> Response {
    if let Some(block_reason) = body
        .pointer("/promptFeedback/blockReason")
        .and_then(Value::as_str)
    {
        let message = Message {
            role: "assistant".to_string(),
            content: MessageContent::Text(format!(
                "Request blocked by Gemini safety filters: {block_reason}"
            )),
            ..Default::default()
        };
        return Response {
            id: body
                .get("responseId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            model: body
                .get("modelVersion")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            choices: vec![Choice {
                index: 0,
                message,
                finish_reason: Some("refusal".to_string()),
                ..Default::default()
            }],
            usage: Some(gemini_usage_to_llm(body.get("usageMetadata"))),
            ..Default::default()
        };
    }

    let candidates = body
        .get("candidates")
        .and_then(Value::as_array)
        .filter(|candidates| !candidates.is_empty())
        .map(|candidates| {
            candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| {
                    let message = gemini_content_to_llm_with_hints(
                        candidate.get("content").unwrap_or(&json!({})),
                        tool_schema_hints,
                    );
                    let has_tool = !message.tool_calls.is_empty();
                    Choice {
                        index,
                        message,
                        finish_reason: gemini_finish_to_openai_finish(
                            candidate.get("finishReason").and_then(Value::as_str),
                            has_tool,
                        ),
                        ..Default::default()
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| {
            vec![Choice {
                message: gemini_content_to_llm(&json!({})),
                finish_reason: Some("stop".to_string()),
                ..Default::default()
            }]
        });
    Response {
        id: body
            .get("responseId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        model: body
            .get("modelVersion")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        choices: candidates,
        usage: Some(gemini_usage_to_llm(body.get("usageMetadata"))),
        ..Default::default()
    }
}

pub fn llm_response_to_gemini(response: Response) -> Value {
    if let Some(error) = response.error.as_ref() {
        let code =
            error.code.as_ref().map(|code| json!(code)).or_else(|| {
                (!error.error_type.is_empty()).then(|| json!(error.error_type.clone()))
            });
        let kind = (!error.error_type.is_empty()).then(|| error.error_type.clone());
        return gemini_error_from_parts(error.message.clone(), kind, code);
    }
    let is_error_finish = response
        .choices
        .first()
        .and_then(|choice| choice.finish_reason.as_deref())
        == Some("error");
    if is_error_finish {
        return gemini_error_from_parts(
            "Response failed".to_string(),
            Some("api_error".to_string()),
            Some(json!("response_error")),
        );
    }

    let choices = if response.choices.is_empty() {
        vec![Choice::default()]
    } else {
        response.choices
    };
    let mut body = json!({
        "candidates": choices
            .into_iter()
            .map(|choice| {
                json!({
                    "content": llm_message_to_gemini_content(choice.message),
                    "finishReason": openai_finish_to_gemini_finish(choice.finish_reason.as_deref())
                })
            })
            .collect::<Vec<_>>(),
        "usageMetadata": llm_usage_to_gemini(response.usage.as_ref())
    });
    // Omit empty identifiers instead of serializing `""`; Gemini clients treat
    // an empty responseId as invalid.
    if !response.id.trim().is_empty() {
        body["responseId"] = json!(response.id);
    }
    if !response.model.trim().is_empty() {
        body["modelVersion"] = json!(response.model);
    }
    body
}

fn gemini_u64_field(usage: &Value, field: &str) -> Option<u64> {
    let value = usage.get(field)?;
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok())
}

pub(crate) fn gemini_usage_to_llm(usage: Option<&Value>) -> Usage {
    let usage = usage.unwrap_or(&Value::Null);
    let base_prompt = gemini_u64_field(usage, "promptTokenCount").unwrap_or(0);
    // Include server-side tool retrieval tokens (`toolUsePromptTokenCount`,
    // AxonHub 84533aba) and accept Vertex AI protobuf stringified int64 values.
    let tool_use_prompt = gemini_u64_field(usage, "toolUsePromptTokenCount").unwrap_or(0);
    let prompt = base_prompt.saturating_add(tool_use_prompt);
    let cached = gemini_u64_field(usage, "cachedContentTokenCount").unwrap_or(0);
    let candidate_tokens = gemini_u64_field(usage, "candidatesTokenCount")
        .or_else(|| {
            gemini_u64_field(usage, "totalTokenCount").map(|total| total.saturating_sub(prompt))
        })
        .unwrap_or(0);
    let reasoning = gemini_u64_field(usage, "thoughtsTokenCount").unwrap_or(0);
    let completion = candidate_tokens.saturating_add(reasoning);
    Usage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: gemini_u64_field(usage, "totalTokenCount")
            .unwrap_or_else(|| prompt.saturating_add(completion)),
        cached_tokens: cached,
        cache_write_tokens: 0,
        reasoning_tokens: reasoning,
    }
}

pub(crate) fn llm_usage_to_gemini(usage: Option<&Usage>) -> Value {
    let usage = usage.cloned().unwrap_or_default();
    json!({
        "promptTokenCount": usage.prompt_tokens,
        "cachedContentTokenCount": usage.cached_tokens,
        "candidatesTokenCount": usage.completion_tokens.saturating_sub(usage.reasoning_tokens),
        "totalTokenCount": if usage.total_tokens == 0 {
            usage.prompt_tokens.saturating_add(usage.completion_tokens)
        } else {
            usage.total_tokens
        },
        "thoughtsTokenCount": usage.reasoning_tokens
    })
}

pub(crate) fn gemini_finish_to_openai_finish(
    reason: Option<&str>,
    has_tool: bool,
) -> Option<String> {
    let reason = reason.filter(|reason| !reason.trim().is_empty())?;
    match reason {
        "MAX_TOKENS" => Some("length".to_string()),
        "SAFETY"
        | "RECITATION"
        | "SPII"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "LANGUAGE"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION" => Some("refusal".to_string()),
        _ if has_tool => Some("tool_calls".to_string()),
        _ => Some("stop".to_string()),
    }
}

fn openai_finish_to_gemini_finish(reason: Option<&str>) -> &'static str {
    match reason {
        Some("length") | Some("max_tokens") | Some("model_context_window_exceeded") => "MAX_TOKENS",
        Some("refusal") | Some("content_filter") | Some("sensitive") => "SAFETY",
        _ => "STOP",
    }
}

pub(super) fn gemini_error(error: Value) -> Value {
    let message =
        extract_error_message(&error).unwrap_or_else(|| "Protocol conversion error".to_string());
    gemini_error_from_parts(
        message,
        extract_error_type(&error),
        extract_error_code(&error),
    )
}

pub(super) fn gemini_error_from_parts(
    message: String,
    kind: Option<String>,
    code: Option<Value>,
) -> Value {
    let status_code = gemini_error_status_code(code.as_ref(), kind.as_deref());
    let status = gemini_error_status(status_code, kind.as_deref());
    json!({
        "error": {
            "code": status_code,
            "message": message,
            "status": status
        }
    })
}

pub(super) fn gemini_error_status_code(code: Option<&Value>, kind: Option<&str>) -> u16 {
    if let Some(code) = code {
        if let Some(code) = code.as_u64().and_then(|code| u16::try_from(code).ok()) {
            return code;
        }
        if let Some(code_text) = code.as_str() {
            if let Ok(code) = code_text.parse::<u16>() {
                return code;
            }
            if let Some(code) = common_error_code_to_http_status(code_text) {
                return code;
            }
        }
    }
    kind.and_then(common_error_code_to_http_status)
        .unwrap_or(500)
}

pub(super) fn gemini_error_status(status_code: u16, kind: Option<&str>) -> &'static str {
    if let Some(kind) = kind.and_then(gemini_status_from_text) {
        return kind;
    }
    match status_code {
        400 => "INVALID_ARGUMENT",
        401 => "UNAUTHENTICATED",
        403 => "PERMISSION_DENIED",
        404 => "NOT_FOUND",
        409 => "ALREADY_EXISTS",
        429 => "RESOURCE_EXHAUSTED",
        500 => "INTERNAL",
        501 => "UNIMPLEMENTED",
        503 => "UNAVAILABLE",
        _ => "UNKNOWN",
    }
}

pub(super) fn common_error_code_to_http_status(code: &str) -> Option<u16> {
    match code {
        "INVALID_ARGUMENT" | "invalid_request_error" | "bad_request" => Some(400),
        "UNAUTHENTICATED" | "authentication_error" | "unauthorized" => Some(401),
        "PERMISSION_DENIED" | "permission_denied" | "forbidden" => Some(403),
        "NOT_FOUND" | "not_found" | "invalid_model_error" => Some(404),
        "ALREADY_EXISTS" | "already_exists" => Some(409),
        "RESOURCE_EXHAUSTED" | "rate_limit_error" | "rate_limit_exceeded" => Some(429),
        "INTERNAL" | "internal_error" | "internal_server_error" | "api_error" | "stream_error" => {
            Some(500)
        }
        "UNIMPLEMENTED" | "not_implemented" => Some(501),
        "UNAVAILABLE" | "service_unavailable" => Some(503),
        _ => None,
    }
}

pub(super) fn gemini_status_from_text(text: &str) -> Option<&'static str> {
    match text {
        "INVALID_ARGUMENT" => Some("INVALID_ARGUMENT"),
        "UNAUTHENTICATED" => Some("UNAUTHENTICATED"),
        "PERMISSION_DENIED" => Some("PERMISSION_DENIED"),
        "NOT_FOUND" => Some("NOT_FOUND"),
        "ALREADY_EXISTS" => Some("ALREADY_EXISTS"),
        "RESOURCE_EXHAUSTED" => Some("RESOURCE_EXHAUSTED"),
        "INTERNAL" => Some("INTERNAL"),
        "UNIMPLEMENTED" => Some("UNIMPLEMENTED"),
        "UNAVAILABLE" => Some("UNAVAILABLE"),
        "UNKNOWN" => Some("UNKNOWN"),
        _ => None,
    }
}
