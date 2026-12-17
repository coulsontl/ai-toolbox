use super::super::types::{AiProtocol, ConversionRoute};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossyConversionIssue {
    pub path: String,
    pub message: String,
}

pub fn check_lossy_conversion(route: ConversionRoute, value: &Value) -> Vec<LossyConversionIssue> {
    if route.identity() {
        return Vec::new();
    }
    let mut issues = Vec::new();
    if route.source == AiProtocol::OpenAiChat {
        check_openai_chat_lossy_items(route.target, value, &mut issues);
    }
    if route.source == AiProtocol::OpenAiResponses {
        check_openai_responses_lossy_items(route.target, value, &mut issues);
    }
    if route.source == AiProtocol::AnthropicMessages {
        check_anthropic_lossy_items(route.target, value, &mut issues);
    }
    if route.source == AiProtocol::GeminiNative {
        check_gemini_lossy_items(route.target, value, &mut issues);
    }
    check_target_specific_lossy_items(route.source, route.target, value, &mut issues);
    issues
}

/// Issues that depend on the source request fields being unsupported by the
/// target protocol (rather than on a source-only item/part).
fn check_target_specific_lossy_items(
    source: AiProtocol,
    target: AiProtocol,
    value: &Value,
    issues: &mut Vec<LossyConversionIssue>,
) {
    if target == AiProtocol::OpenAiResponses {
        if let Some((path, count)) = source_stop_sequence_path(source, value) {
            issues.push(LossyConversionIssue {
                path: path.to_string(),
                message: format!(
                    "OpenAI Responses does not support stop sequences; {count} value(s) will be dropped"
                ),
            });
        }
    }
    if target == AiProtocol::AnthropicMessages {
        if let Some(path) = source_response_format_path(source, value) {
            issues.push(LossyConversionIssue {
                path: path.to_string(),
                message:
                    "Anthropic Messages has no JSON response_format equivalent; the constraint will be dropped"
                        .to_string(),
            });
        }
    }
    if target == AiProtocol::GeminiNative {
        if let Some((path, count)) = source_stop_sequence_path(source, value) {
            if count > GEMINI_MAX_STOP_SEQUENCES {
                issues.push(LossyConversionIssue {
                    path: path.to_string(),
                    message: format!(
                        "Gemini Native supports at most {GEMINI_MAX_STOP_SEQUENCES} stop sequences; {} value(s) will be dropped",
                        count - GEMINI_MAX_STOP_SEQUENCES
                    ),
                });
            }
        }
    }
}

const GEMINI_MAX_STOP_SEQUENCES: usize = 5;

/// Returns the source field path and the number of non-empty stop sequences
/// the request carries. A string `stop` counts as one value.
fn source_stop_sequence_path(source: AiProtocol, value: &Value) -> Option<(&'static str, usize)> {
    let (path, count) = match source {
        AiProtocol::OpenAiChat | AiProtocol::OpenAiResponses => {
            ("/stop", non_empty_stop_count(value.get("stop")))
        }
        AiProtocol::AnthropicMessages => (
            "/stop_sequences",
            value
                .get("stop_sequences")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
                        .count()
                })
                .unwrap_or(0),
        ),
        AiProtocol::GeminiNative => (
            "/generationConfig/stopSequences",
            value
                .pointer("/generationConfig/stopSequences")
                .map(|stop| non_empty_stop_count(Some(stop)))
                .unwrap_or(0),
        ),
    };
    (count > 0).then_some((path, count))
}

fn non_empty_stop_count(stop: Option<&Value>) -> usize {
    match stop {
        Some(Value::String(text)) => usize::from(!text.trim().is_empty()),
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
            .count(),
        _ => 0,
    }
}

fn is_non_text_response_format(format: &Value) -> bool {
    if format.is_null() {
        return false;
    }
    !format
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("text"))
}

/// Source request fields that express a structured output constraint. Only
/// protocols that can carry one are considered; plain `"text"` formats are the
/// default no-op and not lossy.
fn source_response_format_path(source: AiProtocol, value: &Value) -> Option<&'static str> {
    match source {
        AiProtocol::OpenAiChat => value
            .get("response_format")
            .filter(|format| is_non_text_response_format(format))
            .map(|_| "/response_format"),
        AiProtocol::OpenAiResponses => value
            .pointer("/text/format")
            .filter(|format| is_non_text_response_format(format))
            .map(|_| "/text/format"),
        AiProtocol::GeminiNative => {
            let config = value.get("generationConfig")?;
            if config.get("responseJsonSchema").is_some_and(|v| !v.is_null()) {
                Some("/generationConfig/responseJsonSchema")
            } else if config.get("responseSchema").is_some_and(|v| !v.is_null()) {
                Some("/generationConfig/responseSchema")
            } else if config
                .get("responseMimeType")
                .and_then(Value::as_str)
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
            {
                Some("/generationConfig/responseMimeType")
            } else {
                None
            }
        }
        AiProtocol::AnthropicMessages => None,
    }
}

fn check_openai_chat_lossy_items(
    target: AiProtocol,
    value: &Value,
    issues: &mut Vec<LossyConversionIssue>,
) {
    if target == AiProtocol::OpenAiChat {
        return;
    }
    if let Some(modalities) = value.get("modalities").and_then(Value::as_array) {
        for (index, modality) in modalities.iter().enumerate() {
            if modality.as_str() != Some("text") {
                issues.push(LossyConversionIssue {
                    path: format!("/modalities/{index}"),
                    message: format!(
                        "OpenAI Chat modality '{}' cannot be represented in {target:?}",
                        modality.as_str().unwrap_or("<non-string>")
                    ),
                });
            }
        }
    }
    if value.get("audio").is_some() {
        issues.push(LossyConversionIssue {
            path: "/audio".to_string(),
            message: format!(
                "OpenAI Chat audio output options cannot be represented in {target:?}"
            ),
        });
    }
    if value.get("parallel_tool_calls").and_then(Value::as_bool) == Some(true)
        && !matches!(target, AiProtocol::OpenAiResponses)
    {
        issues.push(LossyConversionIssue {
            path: "/parallel_tool_calls".to_string(),
            message: format!("OpenAI Chat parallel_tool_calls cannot be represented in {target:?}"),
        });
    }
    let Some(messages) = value.get("messages").and_then(Value::as_array) else {
        return;
    };
    for (message_index, message) in messages.iter().enumerate() {
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for (part_index, part) in content.iter().enumerate() {
            let Some(part_type) = part.get("type").and_then(Value::as_str) else {
                continue;
            };
            if is_openai_chat_content_part_lossy_for_target(part_type, target) {
                issues.push(LossyConversionIssue {
                    path: format!("/messages/{message_index}/content/{part_index}"),
                    message: format!(
                        "OpenAI Chat content part type '{part_type}' cannot be represented in {target:?}"
                    ),
                });
            }
        }
    }
}

fn is_openai_chat_content_part_lossy_for_target(part_type: &str, target: AiProtocol) -> bool {
    if target == AiProtocol::OpenAiChat {
        return false;
    }
    !matches!(part_type, "text" | "image_url")
}

fn check_anthropic_lossy_items(
    target: AiProtocol,
    value: &Value,
    issues: &mut Vec<LossyConversionIssue>,
) {
    if target == AiProtocol::AnthropicMessages {
        return;
    }
    check_anthropic_lossy_tools(value.get("tools"), issues);
    let Some(messages) = value.get("messages").and_then(Value::as_array) else {
        return;
    };
    for (message_index, message) in messages.iter().enumerate() {
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        check_anthropic_content_blocks_lossy(
            content,
            target,
            &format!("/messages/{message_index}/content"),
            issues,
        );
    }
}

fn check_anthropic_content_blocks_lossy(
    parts: &[Value],
    target: AiProtocol,
    path_prefix: &str,
    issues: &mut Vec<LossyConversionIssue>,
) {
    for (index, part) in parts.iter().enumerate() {
        let Some(block_type) = part.get("type").and_then(Value::as_str) else {
            continue;
        };
        let part_path = format!("{path_prefix}/{index}");
        if is_anthropic_content_block_lossy_for_target(part, block_type, target) {
            issues.push(LossyConversionIssue {
                path: part_path.clone(),
                message: format!(
                    "Anthropic content block type '{block_type}' cannot be represented in {target:?}"
                ),
            });
        }
        if block_type == "tool_result" {
            if let Some(Value::Array(nested_parts)) = part.get("content") {
                check_anthropic_content_blocks_lossy(
                    nested_parts,
                    target,
                    &format!("{part_path}/content"),
                    issues,
                );
            }
        }
    }
}

fn check_anthropic_lossy_tools(value: Option<&Value>, issues: &mut Vec<LossyConversionIssue>) {
    let Some(Value::Array(tools)) = value else {
        return;
    };
    for (index, tool) in tools.iter().enumerate() {
        let Some(tool_type) = tool.get("type").and_then(Value::as_str) else {
            continue;
        };
        if is_anthropic_tool_lossy_for_non_anthropic(tool_type) {
            issues.push(LossyConversionIssue {
                path: format!("/tools/{index}"),
                message: format!(
                    "Anthropic native tool type '{tool_type}' cannot be represented outside Anthropic Messages"
                ),
            });
        }
    }
}

fn is_anthropic_content_block_lossy_for_target(
    part: &Value,
    block_type: &str,
    target: AiProtocol,
) -> bool {
    if block_type == "document" {
        let source_type = part.pointer("/source/type").and_then(Value::as_str);
        let plain_text_document = source_type == Some("text")
            && part
                .pointer("/source/data")
                .and_then(Value::as_str)
                .is_some();
        if plain_text_document {
            return false;
        }
        // Gemini native accepts base64 and URL documents as inlineData /
        // fileData, so those blocks are not lossy for that target.
        return !(target == AiProtocol::GeminiNative
            && matches!(source_type, Some("base64" | "url")));
    }
    matches!(
        block_type,
        "server_tool_use"
            | "web_search_tool_use"
            | "web_search_tool_result"
            | "mcp_tool_use"
            | "mcp_tool_result"
    )
}

fn is_anthropic_tool_lossy_for_non_anthropic(tool_type: &str) -> bool {
    matches!(tool_type, "web_search_20250305" | "mcp")
}

fn check_openai_responses_lossy_items(
    target: AiProtocol,
    value: &Value,
    issues: &mut Vec<LossyConversionIssue>,
) {
    check_openai_responses_lossy_item_array(target, value.get("input"), "/input", issues);
    check_openai_responses_lossy_item_array(target, value.get("output"), "/output", issues);
    check_openai_responses_lossy_tools(target, value.get("tools"), issues);
}

fn check_openai_responses_lossy_item_array(
    target: AiProtocol,
    value: Option<&Value>,
    path_prefix: &str,
    issues: &mut Vec<LossyConversionIssue>,
) {
    let Some(value) = value else {
        return;
    };
    let items = match value {
        Value::Array(items) => items.as_slice(),
        Value::Object(_) => std::slice::from_ref(value),
        _ => return,
    };
    for (index, item) in items.iter().enumerate() {
        let Some(item_type) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        if is_openai_responses_item_lossy_for_target(item_type, target) {
            issues.push(LossyConversionIssue {
                path: format!("{path_prefix}/{index}"),
                message: format!(
                    "OpenAI Responses item type '{item_type}' cannot be represented in {target:?}"
                ),
            });
        }
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for (part_index, part) in content.iter().enumerate() {
                let Some(part_type) = part.get("type").and_then(Value::as_str) else {
                    continue;
                };
                if is_openai_responses_item_lossy_for_target(part_type, target) {
                    issues.push(LossyConversionIssue {
                        path: format!("{path_prefix}/{index}/content/{part_index}"),
                        message: format!(
                            "OpenAI Responses content part type '{part_type}' cannot be represented in {target:?}"
                        ),
                    });
                }
            }
        }
        if let Some(output_parts) = item.get("output").and_then(Value::as_array) {
            for (part_index, part) in output_parts.iter().enumerate() {
                let Some(part_type) = part.get("type").and_then(Value::as_str) else {
                    continue;
                };
                if is_openai_responses_item_lossy_for_target(part_type, target) {
                    issues.push(LossyConversionIssue {
                        path: format!("{path_prefix}/{index}/output/{part_index}"),
                        message: format!(
                            "OpenAI Responses content part type '{part_type}' cannot be represented in {target:?}"
                        ),
                    });
                }
            }
        }
    }
}

fn check_openai_responses_lossy_tools(
    target: AiProtocol,
    value: Option<&Value>,
    issues: &mut Vec<LossyConversionIssue>,
) {
    let Some(Value::Array(tools)) = value else {
        return;
    };
    for (index, tool) in tools.iter().enumerate() {
        let Some(tool_type) = tool.get("type").and_then(Value::as_str) else {
            continue;
        };
        if is_openai_responses_tool_lossy_for_target(tool_type, target) {
            issues.push(LossyConversionIssue {
                path: format!("/tools/{index}"),
                message: format!(
                    "OpenAI Responses tool type '{tool_type}' cannot be represented in {target:?}"
                ),
            });
        }
    }
}

fn is_openai_responses_item_lossy_for_target(item_type: &str, target: AiProtocol) -> bool {
    if target == AiProtocol::OpenAiResponses {
        return false;
    }
    match item_type {
        "code_interpreter_call"
        | "computer_call"
        | "local_shell_call"
        | "file_search_call"
        | "web_search_call"
        | "image_generation_call"
        | "mcp_call"
        | "mcp_list_tools"
        | "mcp_approval_request"
        | "input_file"
        | "input_audio"
        | "compaction"
        | "compaction_summary" => true,
        _ => false,
    }
}

fn is_openai_responses_tool_lossy_for_target(tool_type: &str, target: AiProtocol) -> bool {
    if target == AiProtocol::OpenAiResponses {
        return false;
    }
    match tool_type {
        "code_interpreter" | "computer_use_preview" | "file_search" | "mcp" => true,
        _ => false,
    }
}

fn check_gemini_lossy_items(
    target: AiProtocol,
    value: &Value,
    issues: &mut Vec<LossyConversionIssue>,
) {
    if target == AiProtocol::GeminiNative {
        return;
    }
    check_gemini_generation_config_lossy(target, value.get("generationConfig"), issues);
    if value.get("cachedContent").is_some() {
        issues.push(LossyConversionIssue {
            path: "/cachedContent".to_string(),
            message: format!("Gemini cachedContent cannot be represented in {target:?}"),
        });
    }
    if value.get("safetySettings").is_some() {
        issues.push(LossyConversionIssue {
            path: "/safetySettings".to_string(),
            message: format!("Gemini safetySettings cannot be represented in {target:?}"),
        });
    }
    check_gemini_tools_lossy(target, value.get("tools"), issues);
    let Some(contents) = value.get("contents").and_then(Value::as_array) else {
        return;
    };
    for (content_index, content) in contents.iter().enumerate() {
        let Some(parts) = content.get("parts").and_then(Value::as_array) else {
            continue;
        };
        for (part_index, part) in parts.iter().enumerate() {
            if let Some(inline_data) = part.get("inlineData").or_else(|| part.get("inline_data")) {
                check_gemini_media_part_lossy(
                    target,
                    inline_data,
                    &format!("/contents/{content_index}/parts/{part_index}/inlineData"),
                    issues,
                );
            }
            if let Some(file_data) = part.get("fileData").or_else(|| part.get("file_data")) {
                check_gemini_media_part_lossy(
                    target,
                    file_data,
                    &format!("/contents/{content_index}/parts/{part_index}/fileData"),
                    issues,
                );
            }
        }
    }
}

fn check_gemini_generation_config_lossy(
    target: AiProtocol,
    value: Option<&Value>,
    issues: &mut Vec<LossyConversionIssue>,
) {
    let Some(config) = value.and_then(Value::as_object) else {
        return;
    };
    for key in [
        "topK",
        "responseLogprobs",
        "logprobs",
        "responseModalities",
        "imageConfig",
    ] {
        if config.contains_key(key) {
            issues.push(LossyConversionIssue {
                path: format!("/generationConfig/{key}"),
                message: format!(
                    "Gemini generationConfig.{key} cannot be represented in {target:?}"
                ),
            });
        }
    }
}

fn check_gemini_tools_lossy(
    target: AiProtocol,
    value: Option<&Value>,
    issues: &mut Vec<LossyConversionIssue>,
) {
    let Some(Value::Array(tools)) = value else {
        return;
    };
    for (index, tool) in tools.iter().enumerate() {
        for key in ["googleSearch", "codeExecution", "urlContext"] {
            if tool.get(key).is_some() {
                issues.push(LossyConversionIssue {
                    path: format!("/tools/{index}/{key}"),
                    message: format!(
                        "Gemini native tool '{key}' cannot be represented in {target:?}"
                    ),
                });
            }
        }
    }
}

fn check_gemini_media_part_lossy(
    target: AiProtocol,
    value: &Value,
    path: &str,
    issues: &mut Vec<LossyConversionIssue>,
) {
    let mime = value
        .get("mimeType")
        .or_else(|| value.get("mime_type"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if mime.starts_with("image/") {
        return;
    }
    issues.push(LossyConversionIssue {
        path: path.to_string(),
        message: format!(
            "Gemini media MIME '{}' cannot be represented in {target:?}",
            if mime.is_empty() { "<missing>" } else { &mime }
        ),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_responses_code_interpreter_to_anthropic_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-5",
                "input": [{
                    "type": "code_interpreter_call",
                    "code": "print(1)"
                }]
            }),
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "/input/0");
    }

    #[test]
    fn detects_responses_compaction_output_and_tool_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            &json!({
                "model": "gpt-5",
                "input": [{
                    "type": "message",
                    "role": "assistant",
                    "content": [{
                        "type": "compaction",
                        "id": "cmp_1",
                        "encrypted_content": "encrypted"
                    }]
                }],
                "output": [{
                    "type": "compaction_summary",
                    "id": "cmp_summary_1",
                    "encrypted_content": "encrypted_summary"
                }],
                "tools": [{
                    "type": "code_interpreter"
                }]
            }),
        );
        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/input/0/content/0", "/output/0", "/tools/0"]
        );
    }

    #[test]
    fn responses_hosted_tool_declarations_are_not_blocking_lossy_to_chat() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            &json!({
                "model": "gpt-5",
                "input": "draw and search if needed",
                "tools": [
                    {"type": "web_search"},
                    {"type": "web_search_preview"},
                    {"type": "image_generation"}
                ]
            }),
        );

        assert!(issues.is_empty());
    }

    #[test]
    fn responses_hosted_tool_call_items_remain_lossy_to_chat() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            &json!({
                "model": "gpt-5",
                "input": [
                    {"type": "web_search_call", "id": "ws_1", "status": "completed"},
                    {"type": "image_generation_call", "id": "ig_1", "status": "completed"}
                ]
            }),
        );

        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/input/0", "/input/1"]
        );
    }

    #[test]
    fn responses_function_and_custom_items_are_not_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            &json!({
                "model": "gpt-5",
                "input": [
                    {"type": "function_call", "call_id": "call_1", "name": "tool", "arguments": "{}"},
                    {"type": "custom_tool_call", "call_id": "call_2", "name": "custom", "input": "raw"},
                    {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
                ],
                "tools": [
                    {"type": "function", "name": "tool", "parameters": {"type": "object"}},
                    {"type": "custom", "name": "custom"}
                ]
            }),
        );
        assert!(issues.is_empty());
    }

    #[test]
    fn detects_responses_input_audio_for_non_responses_targets() {
        let request = json!({
            "model": "gpt-5",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "transcribe"},
                        {
                            "type": "input_audio",
                            "input_audio": {"data": "abc", "format": "wav"}
                        }
                    ]
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": [
                        {
                            "type": "input_audio",
                            "input_audio": {"data": "def", "format": "mp3"}
                        }
                    ]
                }
            ]
        });
        for target in [
            AiProtocol::OpenAiChat,
            AiProtocol::AnthropicMessages,
            AiProtocol::GeminiNative,
        ] {
            let issues = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::OpenAiResponses, target),
                &request,
            );
            assert_eq!(
                issues
                    .iter()
                    .map(|issue| issue.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["/input/0/content/1", "/input/1/output/0"],
                "{target:?}"
            );
            assert!(issues
                .iter()
                .all(|issue| issue.message.contains("input_audio")));
        }
        let identity = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
            &request,
        );
        assert!(identity.is_empty(), "{identity:?}");
    }

    #[test]
    fn detects_responses_input_file_to_anthropic_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-5",
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": "read this"},
                            {"type": "input_file", "file_id": "file_1"}
                        ]
                    },
                    {
                        "type": "input_file",
                        "file_data": "ZGF0YQ==",
                        "filename": "notes.pdf"
                    }
                ]
            }),
        );

        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/input/0/content/1", "/input/1"]
        );
        assert!(issues[0].message.contains("input_file"));
    }

    #[test]
    fn detects_anthropic_document_blocks_outside_anthropic_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
            &json!({
                "model": "claude-sonnet",
                "messages": [{
                    "role": "user",
                    "content": [
                        {
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": "ZGF0YQ=="
                            }
                        },
                        {"type": "text", "text": "summarize"}
                    ]
                }]
            }),
        );

        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "/messages/0/content/0");
        assert!(issues[0].message.contains("document"));
    }

    #[test]
    fn allows_anthropic_plain_text_document_blocks_outside_anthropic() {
        let plain_text_request = json!({
            "model": "claude-sonnet",
            "messages": [{
                "role": "user",
                "content": [
                    {
                        "type": "document",
                        "title": "app.log",
                        "source": {
                            "type": "text",
                            "media_type": "text/plain",
                            "data": "boot ok"
                        }
                    },
                    {"type": "text", "text": "summarize"}
                ]
            }]
        });
        for target in [
            AiProtocol::OpenAiChat,
            AiProtocol::OpenAiResponses,
            AiProtocol::GeminiNative,
        ] {
            let issues = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::AnthropicMessages, target),
                &plain_text_request,
            );
            assert!(issues.is_empty(), "{target:?}: {issues:?}");
        }

        for source in [
            json!({"type": "base64", "media_type": "application/pdf", "data": "ZGF0YQ=="}),
            json!({"type": "url", "url": "https://example.com/manual.pdf"}),
            json!({"type": "text", "media_type": "text/plain"}),
        ] {
            let request = json!({
                "model": "claude-sonnet",
                "messages": [{
                    "role": "user",
                    "content": [{"type": "document", "source": source}]
                }]
            });
            let source_type = source["type"].as_str().unwrap();
            for target in [
                AiProtocol::OpenAiChat,
                AiProtocol::OpenAiResponses,
                AiProtocol::GeminiNative,
            ] {
                let issues = check_lossy_conversion(
                    ConversionRoute::new(AiProtocol::AnthropicMessages, target),
                    &request,
                );
                let is_lossless_for_target = target == AiProtocol::GeminiNative
                    && matches!(source_type, "base64" | "url");
                if is_lossless_for_target {
                    assert!(issues.is_empty(), "{source} -> {target:?}: {issues:?}");
                } else {
                    assert_eq!(issues.len(), 1, "{source} -> {target:?}");
                    assert_eq!(issues[0].path, "/messages/0/content/0");
                    assert!(issues[0].message.contains("document"));
                }
            }
        }
    }

    #[test]
    fn allows_anthropic_base64_and_url_documents_for_gemini_native_only() {
        let request = json!({
            "model": "claude-sonnet",
            "messages": [{
                "role": "user",
                "content": [
                    {
                        "type": "document",
                        "source": {
                            "type": "base64",
                            "media_type": "application/pdf",
                            "data": "ZGF0YQ=="
                        }
                    },
                    {
                        "type": "document",
                        "source": {
                            "type": "url",
                            "url": "https://example.com/manual.pdf"
                        }
                    }
                ]
            }]
        });
        let gemini_issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
            &request,
        );
        assert!(gemini_issues.is_empty(), "{gemini_issues:?}");
        for target in [AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses] {
            let issues = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::AnthropicMessages, target),
                &request,
            );
            assert_eq!(
                issues
                    .iter()
                    .map(|issue| issue.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["/messages/0/content/0", "/messages/0/content/1"],
                "{target:?}"
            );
        }
    }

    #[test]
    fn detects_nested_tool_result_documents_for_non_gemini_targets() {
        let request = json!({
            "model": "claude-sonnet",
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "call_1",
                    "content": [
                        {"type": "text", "text": "read this"},
                        {
                            "type": "document",
                            "source": {
                                "type": "base64",
                                "media_type": "application/pdf",
                                "data": "ZGF0YQ=="
                            }
                        },
                        {
                            "type": "document",
                            "source": {
                                "type": "url",
                                "url": "https://example.com/manual.pdf"
                            }
                        }
                    ]
                }]
            }]
        });
        let gemini_issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
            &request,
        );
        assert!(gemini_issues.is_empty(), "{gemini_issues:?}");
        for target in [AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses] {
            let issues = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::AnthropicMessages, target),
                &request,
            );
            assert_eq!(
                issues
                    .iter()
                    .map(|issue| issue.path.as_str())
                    .collect::<Vec<_>>(),
                vec![
                    "/messages/0/content/0/content/1",
                    "/messages/0/content/0/content/2"
                ],
                "{target:?}"
            );
        }

        let text_document_request = json!({
            "model": "claude-sonnet",
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "call_1",
                    "content": [{
                        "type": "document",
                        "source": {
                            "type": "text",
                            "media_type": "text/plain",
                            "data": "plain tool output"
                        }
                    }]
                }]
            }]
        });
        for target in [
            AiProtocol::OpenAiChat,
            AiProtocol::OpenAiResponses,
            AiProtocol::GeminiNative,
        ] {
            let issues = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::AnthropicMessages, target),
                &text_document_request,
            );
            assert!(issues.is_empty(), "{target:?}: {issues:?}");
        }
    }

    #[test]
    fn detects_anthropic_server_tool_blocks_to_chat_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            &json!({
                "model": "claude-sonnet",
                "max_tokens": 1024,
                "tools": [{
                    "type": "web_search_20250305",
                    "name": "web_search"
                }],
                "messages": [{
                    "role": "assistant",
                    "content": [{
                        "type": "server_tool_use",
                        "id": "srv_1",
                        "name": "web_search",
                        "input": {"query": "rust"}
                    }, {
                        "type": "text",
                        "text": "done"
                    }]
                }, {
                    "role": "user",
                    "content": [{
                        "type": "mcp_tool_result",
                        "tool_use_id": "mcp_1",
                        "content": "ok"
                    }]
                }]
            }),
        );
        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/tools/0", "/messages/0/content/0", "/messages/1/content/0"]
        );
    }

    #[test]
    fn anthropic_function_tools_and_normal_content_are_not_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            &json!({
                "model": "claude-sonnet",
                "max_tokens": 1024,
                "tools": [{
                    "name": "Read",
                    "input_schema": {"type": "object"}
                }],
                "messages": [{
                    "role": "user",
                    "content": [{
                        "type": "text",
                        "text": "hello"
                    }]
                }]
            }),
        );
        assert!(issues.is_empty());
    }

    #[test]
    fn detects_openai_chat_audio_unknown_parts_and_parallel_tools_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-4o-audio-preview",
                "modalities": ["text", "audio"],
                "audio": {"voice": "alloy", "format": "wav"},
                "parallel_tool_calls": true,
                "messages": [{
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "transcribe"},
                        {"type": "input_audio", "input_audio": {"data": "abc", "format": "wav"}}
                    ]
                }]
            }),
        );

        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "/modalities/1",
                "/audio",
                "/parallel_tool_calls",
                "/messages/0/content/1"
            ]
        );
    }

    #[test]
    fn openai_chat_text_and_image_are_not_lossy_to_gemini() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            &json!({
                "model": "gpt-4o",
                "messages": [{
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "describe"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,abc"}}
                    ]
                }]
            }),
        );

        assert!(issues.is_empty());
    }

    #[test]
    fn detects_gemini_native_tools_config_and_document_media_as_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
            &json!({
                "generationConfig": {
                    "topK": 40,
                    "responseModalities": ["TEXT", "IMAGE"]
                },
                "cachedContent": "cachedContents/abc",
                "safetySettings": [{"category": "HARM_CATEGORY_DANGEROUS_CONTENT"}],
                "tools": [{
                    "googleSearch": {}
                }, {
                    "functionDeclarations": [{"name": "lookup", "parameters": {"type": "object"}}]
                }],
                "contents": [{
                    "role": "user",
                    "parts": [{
                        "text": "read"
                    }, {
                        "inlineData": {
                            "mimeType": "application/pdf",
                            "data": "abc"
                        }
                    }]
                }]
            }),
        );

        assert_eq!(
            issues
                .iter()
                .map(|issue| issue.path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "/generationConfig/topK",
                "/generationConfig/responseModalities",
                "/cachedContent",
                "/safetySettings",
                "/tools/0/googleSearch",
                "/contents/0/parts/1/inlineData"
            ]
        );
    }

    #[test]
    fn stop_sequences_are_reported_lossy_for_responses_target() {
        let routes_and_values = [
            (
                ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
                json!({
                    "model": "gpt-5",
                    "messages": [{"role": "user", "content": "hi"}],
                    "stop": "END"
                }),
            ),
            (
                ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
                json!({
                    "model": "claude",
                    "max_tokens": 8,
                    "messages": [{"role": "user", "content": "hi"}],
                    "stop_sequences": ["END"]
                }),
            ),
            (
                ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
                json!({
                    "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                    "generationConfig": {"stopSequences": ["END"]}
                }),
            ),
        ];

        for (route, value) in routes_and_values {
            let issues = check_lossy_conversion(route, &value);
            assert_eq!(issues.len(), 1, "route={route:?}");
            assert!(issues[0]
                .message
                .contains("does not support stop sequences"));
        }
    }

    #[test]
    fn missing_empty_or_short_stop_sequences_are_not_lossy_for_responses() {
        for value in [
            json!({"model": "gpt-5", "messages": [{"role": "user", "content": "hi"}]}),
            json!({"model": "gpt-5", "messages": [{"role": "user", "content": "hi"}], "stop": ""}),
            json!({"model": "gpt-5", "messages": [{"role": "user", "content": "hi"}], "stop": []}),
        ] {
            let issues = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
                &value,
            );
            assert!(issues.is_empty(), "value={value}");
        }
    }

    #[test]
    fn response_format_is_reported_lossy_for_anthropic_target() {
        let chat = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-5",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": {"type": "json_object"}
            }),
        );
        assert_eq!(chat.len(), 1);
        assert_eq!(chat[0].path, "/response_format");

        let responses = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-5",
                "input": "hi",
                "text": {"format": {"type": "json_schema", "name": "x", "schema": {}}}
            }),
        );
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].path, "/text/format");

        for (key, value) in [
            (
                "responseSchema",
                json!({"type": "OBJECT", "properties": {"ok": {"type": "STRING"}}}),
            ),
            (
                "responseJsonSchema",
                json!({"type": "object", "properties": {"ok": {"type": "string"}}}),
            ),
            ("responseMimeType", json!("application/json")),
        ] {
            let gemini = check_lossy_conversion(
                ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::AnthropicMessages),
                &json!({
                    "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                    "generationConfig": {key: value}
                }),
            );
            assert_eq!(gemini.len(), 1, "{key}");
            assert_eq!(gemini[0].path, format!("/generationConfig/{key}"));
        }

        // Plain `{"type": "text"}` is the default no-op and must not trigger
        // strict lossy rejection.
        let text_chat = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}],
                "response_format": {"type": "text"}
            }),
        );
        assert!(text_chat.is_empty());
        let text_responses = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            &json!({
                "model": "gpt-5",
                "input": "hi",
                "text": {"format": {"type": "text"}}
            }),
        );
        assert!(text_responses.is_empty());
    }

    #[test]
    fn more_than_five_stop_sequences_are_reported_lossy_for_gemini() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            &json!({
                "model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}],
                "stop": ["a", "b", "c", "d", "e", "f"]
            }),
        );
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].path, "/stop");
        assert!(issues[0].message.contains("at most 5"));

        let exactly_five = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            &json!({
                "model": "gpt-4o",
                "messages": [{"role": "user", "content": "hi"}],
                "stop": ["a", "b", "c", "d", "e"]
            }),
        );
        assert!(exactly_five.is_empty());
    }

    #[test]
    fn gemini_text_function_tools_and_images_are_not_lossy() {
        let issues = check_lossy_conversion(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
            &json!({
                "tools": [{
                    "functionDeclarations": [{"name": "lookup", "parameters": {"type": "object"}}]
                }],
                "contents": [{
                    "role": "user",
                    "parts": [{
                        "text": "describe"
                    }, {
                        "inlineData": {
                            "mimeType": "image/png",
                            "data": "abc"
                        }
                    }]
                }]
            }),
        );

        assert!(issues.is_empty());
    }
}
