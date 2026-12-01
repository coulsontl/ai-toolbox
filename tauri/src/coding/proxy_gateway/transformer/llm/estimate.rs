//! Heuristic prompt-token estimate for the client-visible `message_start`.
//!
//! Anthropic clients read the prompt count from `message_start`, which a
//! gateway emitting a converted stream produces before an OpenAI-style
//! upstream reports its trailing usage. A fixed placeholder makes every
//! request show one input token (Claude Code keeps `message_start.usage`
//! verbatim and only overwrites the output count from `message_delta`), so
//! the writer fills that frame with this request-based estimate instead.
//!
//! The estimate is client-facing only: the final `message_delta` keeps the
//! upstream's real usage, and the usage collector does not record the
//! estimate. Mirrors AxonHub `EstimatePromptTokens`: CJK runes count 1/1.5,
//! other non-space characters 1/4, and every non-empty string counts at
//! least one token.

use super::model::{MessageContent, Request};
use super::tools::{Tool, ToolCall};
use serde_json::Value;

/// Estimated prompt tokens for the whole request (messages plus tool
/// definitions). Returns 0 only for an empty request.
pub fn estimate_prompt_tokens(request: &Request) -> u64 {
    let mut total = 0u64;
    for message in &request.messages {
        total += estimate_text_tokens(&message.role);
        total += message
            .name
            .as_deref()
            .map(estimate_text_tokens)
            .unwrap_or(0);
        total += estimate_content_tokens(&message.content);
        total += message
            .tool_call_id
            .as_deref()
            .map(estimate_text_tokens)
            .unwrap_or(0);
        total += message
            .tool_call_name
            .as_deref()
            .map(estimate_text_tokens)
            .unwrap_or(0);
        // Reasonings are duplicated across the two fields by some
        // transformers; count one of them, never both.
        total += message
            .reasoning_content
            .as_deref()
            .or(message.reasoning.as_deref())
            .map(estimate_text_tokens)
            .unwrap_or(0);
        for tool_call in &message.tool_calls {
            total += estimate_tool_call_tokens(tool_call);
        }
    }
    for tool in &request.tools {
        total += estimate_tool_tokens(tool);
    }
    total
}

/// CJK runes weight 1/1.5 tokens, other non-space characters 1/4, and a
/// non-empty string never counts as zero.
pub fn estimate_text_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut cjk_chars = 0u64;
    let mut other_chars = 0u64;
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk_chars += 1;
        } else if !ch.is_whitespace() {
            other_chars += 1;
        }
    }
    let tokens = (cjk_chars as f64 / 1.5 + other_chars as f64 / 4.0) as u64;
    tokens.max(1)
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF   // Hiragana + Katakana
            | 0x3400..=0x4DBF // CJK Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
    )
}

fn estimate_content_tokens(content: &MessageContent) -> u64 {
    match content {
        MessageContent::Empty => 0,
        MessageContent::Text(text) => estimate_text_tokens(text),
        MessageContent::Parts(parts) => parts
            .iter()
            .map(|part| {
                let mut total = estimate_text_tokens(&part.part_type);
                total += part.text.as_deref().map(estimate_text_tokens).unwrap_or(0);
                if let Some(image) = &part.image_url {
                    total += 128;
                    total += image
                        .detail
                        .as_deref()
                        .map(estimate_text_tokens)
                        .unwrap_or(0);
                }
                if let Some(document) = &part.document {
                    // Inline documents can carry a multi-megabyte base64 URL;
                    // stop scanning once the 512-token contribution is known.
                    total += estimate_text_tokens_capped(&document.url, 512);
                    total += estimate_text_tokens(&document.mime_type);
                }
                total
            })
            .sum(),
    }
}

/// Same weights as `estimate_text_tokens`, but stops once `cap` is reached.
/// Used for inline document URLs where the caller only needs the capped value.
fn estimate_text_tokens_capped(text: &str, cap: u64) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let mut cjk_chars = 0u64;
    let mut other_chars = 0u64;
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk_chars += 1;
        } else if !ch.is_whitespace() {
            other_chars += 1;
        }
        if (cjk_chars as f64 / 1.5 + other_chars as f64 / 4.0) as u64 >= cap {
            return cap;
        }
    }
    ((cjk_chars as f64 / 1.5 + other_chars as f64 / 4.0) as u64).max(1)
}

fn estimate_tool_call_tokens(tool_call: &ToolCall) -> u64 {
    let mut total = estimate_text_tokens(&tool_call.tool_type);
    total += estimate_text_tokens(&tool_call.function.name);
    total += estimate_text_tokens(&tool_call.function.arguments);
    if let Some(custom) = &tool_call.response_custom_tool_call {
        total += estimate_text_tokens(&custom.name);
        total += estimate_text_tokens(&custom.input);
    }
    total
}

fn estimate_tool_tokens(tool: &Tool) -> u64 {
    let mut total = estimate_text_tokens(&tool.tool_type);
    if let Some(function) = &tool.function {
        total += estimate_text_tokens(&function.name);
        total += estimate_text_tokens(&function.description);
        total += function
            .parameters
            .as_ref()
            .map(estimate_value_tokens)
            .unwrap_or(0);
        total += function
            .parameters_json_schema
            .as_ref()
            .map(estimate_value_tokens)
            .unwrap_or(0);
    }
    if let Some(custom) = &tool.response_custom_tool {
        total += estimate_text_tokens(&custom.name);
        total += estimate_text_tokens(&custom.description);
        if let Some(format) = &custom.format {
            total += estimate_text_tokens(&format.format_type);
            total += estimate_text_tokens(&format.syntax);
            total += estimate_text_tokens(&format.definition);
        }
    }
    total
}

fn estimate_value_tokens(value: &Value) -> u64 {
    estimate_text_tokens(&value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::transformer::llm::{
        Function, Message, MessageContentPart, Stop, Tool, ToolCall,
    };
    use serde_json::json;

    fn user_request(text: &str) -> Request {
        Request {
            model: "fixture-model".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Text(text.to_string()),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn cjk_text_weighs_more_than_ascii() {
        assert_eq!(estimate_text_tokens(""), 0);
        // Four CJK runes ≈ 2.67 tokens; four ASCII letters = 1 token.
        assert_eq!(estimate_text_tokens("你好世界"), 2);
        assert_eq!(estimate_text_tokens("abcd"), 1);
        // Spaces are free, but a non-empty string still counts one token.
        assert_eq!(estimate_text_tokens("   "), 1);
    }

    #[test]
    fn prompt_estimate_covers_messages_and_tools() {
        let mut request = user_request("Read the file");
        request.messages[0].tool_calls.push(ToolCall {
            tool_type: "function".to_string(),
            function: crate::coding::proxy_gateway::transformer::llm::FunctionCall {
                name: "read_file".to_string(),
                arguments: json!({"path": "a.txt"}).to_string(),
            },
            ..Default::default()
        });
        request.tools.push(Tool {
            tool_type: "function".to_string(),
            function: Some(Function {
                name: "read_file".to_string(),
                description: "Read a file from disk".to_string(),
                parameters: Some(json!({"type": "object"})),
                ..Default::default()
            }),
            ..Default::default()
        });

        let with_tools = estimate_prompt_tokens(&request);
        let mut without_tools = request.clone();
        without_tools.tools.clear();
        let without_tool_defs = estimate_prompt_tokens(&without_tools);
        assert!(with_tools > without_tool_defs);
        assert!(with_tools > 0);
    }

    #[test]
    fn prompt_estimate_counts_image_parts() {
        let request = Request {
            model: "fixture-model".to_string(),
            messages: vec![Message {
                role: "user".to_string(),
                content: MessageContent::Parts(vec![MessageContentPart {
                    part_type: "image_url".to_string(),
                    image_url: Some(crate::coding::proxy_gateway::transformer::llm::ImageUrl {
                        url: "data:image/png;base64,xxxx".to_string(),
                        detail: None,
                    }),
                    ..Default::default()
                }]),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(estimate_prompt_tokens(&request) >= 128);
    }

    #[test]
    fn capped_text_estimate_stops_at_the_document_limit() {
        assert_eq!(estimate_text_tokens_capped("", 512), 0);
        assert_eq!(estimate_text_tokens_capped("abcd", 512), 1);
        assert_eq!(
            estimate_text_tokens_capped(&"a".repeat(1_000_000), 512),
            512
        );
    }

    #[test]
    fn prompt_estimate_ignores_stop_and_sampling_fields() {
        let base = user_request("hello");
        let mut tuned = base.clone();
        tuned.stop = Some(Stop::String("END".to_string()));
        tuned.temperature = Some(1.0);
        assert_eq!(
            estimate_prompt_tokens(&base),
            estimate_prompt_tokens(&tuned)
        );
    }
}
