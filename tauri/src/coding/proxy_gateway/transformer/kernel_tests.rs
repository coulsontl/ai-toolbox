use super::*;
use crate::coding::proxy_gateway::transformer::anthropic::anthropic_request_to_llm;
use crate::coding::proxy_gateway::transformer::gemini::{
    gemini_request_to_llm, gemini_response_to_llm, llm_request_to_gemini, llm_response_to_gemini,
};
use crate::coding::proxy_gateway::transformer::llm::{
    ApiFormat, FunctionCall, Message, MessageContent, RequestType, ToolCall, TOOL_TYPE_FUNCTION,
    TOOL_TYPE_GOOGLE_CODE_EXECUTION, TOOL_TYPE_GOOGLE_SEARCH, TOOL_TYPE_GOOGLE_URL_CONTEXT,
    TOOL_TYPE_RESPONSES_CUSTOM_TOOL,
};
use crate::coding::proxy_gateway::transformer::openai::chat::{
    chat_request_to_llm, chat_response_to_llm, llm_response_to_chat,
};
use crate::coding::proxy_gateway::transformer::openai::responses::{
    llm_response_to_responses, responses_compact_request_to_llm, responses_request_to_llm,
    responses_response_to_llm,
};
use crate::coding::proxy_gateway::transformer::shared::signature::{
    decode_responses_reasoning_item, encode_responses_reasoning_item,
    OPENAI_RESPONSES_REASONING_ITEM_MARKER, OPENAI_RESPONSES_REASONING_ITEM_METADATA_KEY,
    DEFAULT_GEMINI_THOUGHT_SIGNATURE,
};
use futures_util::{stream, StreamExt};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

const PROTOCOLS: [AiProtocol; 4] = [
    AiProtocol::AnthropicMessages,
    AiProtocol::OpenAiChat,
    AiProtocol::OpenAiResponses,
    AiProtocol::GeminiNative,
];
const OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT: &str =
    "fixture-openai-responses-encrypted-content";

fn openai_responses_heuristic_signature() -> String {
    ["g", "AAAAABfixture-openai-responses-signature"].concat()
}

/// Builds a realistic Anthropic thinking-signature fixture: standard base64
/// whose decoded opaque bytes embed a Claude model marker, so
/// `guess_signature_provider` recognizes it as Anthropic without an explicit
/// marker. The `label` keeps parallel SSE tests distinguishable.
fn anthropic_signature_fixture(label: &str) -> String {
    use base64::Engine;
    let mut bytes = vec![0x12, 0xad, 0x02, 0x0a, 0x89, 0x01];
    bytes.extend_from_slice(b"claude-sonnet-5 ");
    bytes.extend_from_slice(label.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(&bytes)
}

fn request_fixture(protocol: AiProtocol) -> Value {
    match protocol {
        AiProtocol::AnthropicMessages => json!({
            "model": "model-a",
            "system": "system",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.txt"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "ok"}]}
            ],
            "tools": [{"name": "read_file", "input_schema": {"type": "object"}}],
            "max_tokens": 64,
            "stream": true
        }),
        AiProtocol::OpenAiChat => json!({
            "model": "model-a",
            "messages": [
                {"role": "system", "content": "system"},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
            ],
            "tools": [{"type": "function", "function": {"name": "read_file", "parameters": {"type": "object"}}}],
            "max_tokens": 64,
            "stream": true
        }),
        AiProtocol::OpenAiResponses => json!({
            "model": "model-a",
            "instructions": "system",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
            ],
            "tools": [{"type": "function", "name": "read_file", "parameters": {"type": "object"}}],
            "max_output_tokens": 64,
            "stream": true
        }),
        AiProtocol::GeminiNative => json!({
            "model": "model-a",
            "systemInstruction": {"parts": [{"text": "system"}]},
            "contents": [
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"functionCall": {"id": "call_1", "name": "read_file", "args": {"path": "a.txt"}}}]},
                {"role": "user", "parts": [{"functionResponse": {"id": "call_1", "name": "read_file", "response": {"content": "ok"}}}]}
            ],
            "tools": [{"functionDeclarations": [{"name": "read_file", "parameters": {"type": "object"}}]}],
            "generationConfig": {"maxOutputTokens": 64},
            "stream": true
        }),
    }
}

fn response_fixture(protocol: AiProtocol) -> Value {
    match protocol {
        AiProtocol::AnthropicMessages => json!({
            "id": "resp_1",
            "type": "message",
            "role": "assistant",
            "model": "model-a",
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.txt"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 8, "cache_read_input_tokens": 2, "output_tokens": 3}
        }),
        AiProtocol::OpenAiChat => json!({
            "id": "resp_1",
            "object": "chat.completion",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "hello",
                    "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 3, "total_tokens": 13, "prompt_tokens_details": {"cached_tokens": 2}}
        }),
        AiProtocol::OpenAiResponses => json!({
            "id": "resp_1",
            "object": "response",
            "model": "model-a",
            "status": "completed",
            "output": [
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hello"}]},
                {"type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}
            ],
            "usage": {"input_tokens": 10, "output_tokens": 3, "total_tokens": 13, "input_tokens_details": {"cached_tokens": 2}}
        }),
        AiProtocol::GeminiNative => json!({
            "responseId": "resp_1",
            "modelVersion": "model-a",
            "candidates": [{
                "content": {"role": "model", "parts": [
                    {"text": "hello"},
                    {"functionCall": {"id": "call_1", "name": "read_file", "args": {"path": "a.txt"}}}
                ]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 10, "cachedContentTokenCount": 2, "candidatesTokenCount": 3, "totalTokenCount": 13}
        }),
    }
}

fn assert_request_shape(protocol: AiProtocol, value: &Value) {
    match protocol {
        AiProtocol::AnthropicMessages => {
            assert!(value.get("messages").and_then(Value::as_array).is_some());
        }
        AiProtocol::OpenAiChat => {
            assert!(value.get("messages").and_then(Value::as_array).is_some());
        }
        AiProtocol::OpenAiResponses => {
            assert!(value.get("input").and_then(Value::as_array).is_some());
        }
        AiProtocol::GeminiNative => {
            assert!(value.get("contents").and_then(Value::as_array).is_some());
        }
    }
}

fn assert_response_shape(protocol: AiProtocol, value: &Value) {
    match protocol {
        AiProtocol::AnthropicMessages => {
            assert_eq!(value["type"], "message");
            assert!(value.get("content").and_then(Value::as_array).is_some());
        }
        AiProtocol::OpenAiChat => {
            assert_eq!(value["object"], "chat.completion");
            assert!(value.get("choices").and_then(Value::as_array).is_some());
        }
        AiProtocol::OpenAiResponses => {
            assert_eq!(value["object"], "response");
            assert!(value.get("output").and_then(Value::as_array).is_some());
        }
        AiProtocol::GeminiNative => {
            assert!(value.get("candidates").and_then(Value::as_array).is_some());
        }
    }
}

fn stream_fixture(protocol: AiProtocol) -> String {
    match protocol {
            AiProtocol::AnthropicMessages => [
                r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_1","model":"model-a","usage":{"input_tokens":11,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}

"#,
                r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}}

"#,
                r#"event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"thinking_delta","thinking":"think"}}

"#,
                r#"event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"call_1","name":"read_file"}}

"#,
                r#"event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}

"#,
                r#"event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}

"#,
                r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}

"#,
                r#"event: message_stop
data: {"type":"message_stop"}

"#,
            ]
            .concat(),
            AiProtocol::OpenAiChat => [
                r#"data: {"id":"chat_1","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_1","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#,
                r#"data: {"id":"chat_1","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"think"}}]}

"#,
                r#"data: {"id":"chat_1","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}

"#,
                r#"data: {"id":"chat_1","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"arguments":"\"a.txt\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_1","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":11,"completion_tokens":3,"total_tokens":14}}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
            AiProtocol::OpenAiResponses => [
                r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_1","model":"model-a"}}

"#,
                r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"hello","item_id":"msg_1","output_index":0,"content_index":0}

"#,
                r#"event: response.reasoning_summary_text.delta
data: {"type":"response.reasoning_summary_text.delta","delta":"think","item_id":"reasoning_1","output_index":1,"summary_index":0}

"#,
                r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":2,"item":{"id":"item_1","type":"function_call","call_id":"call_1","name":"read_file"}}

"#,
                r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_1","output_index":2,"delta":"{\"path\":"}

"#,
                r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_1","output_index":2,"delta":"\"a.txt\"}"}

"#,
                r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_1","model":"model-a","status":"completed","usage":{"input_tokens":11,"output_tokens":3,"total_tokens":14}}}

"#,
            ]
            .concat(),
            AiProtocol::GeminiNative => [
                r#"data: {"responseId":"gemini_1","modelVersion":"model-a","candidates":[{"content":{"role":"model","parts":[{"text":"hel"}]}}]}

"#,
                r#"data: {"responseId":"gemini_1","modelVersion":"model-a","candidates":[{"content":{"role":"model","parts":[{"text":"hello"},{"text":"think","thought":true}]}}]}

"#,
                r#"data: {"responseId":"gemini_1","modelVersion":"model-a","candidates":[{"content":{"role":"model","parts":[{"text":"hello"},{"text":"think","thought":true},{"functionCall":{"id":"call_1","name":"read_file","args":{"path":"a.txt"}}}]}}]}

"#,
                r#"data: {"responseId":"gemini_1","modelVersion":"model-a","candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":3,"totalTokenCount":14}}

"#,
            ]
            .concat(),
        }
}

fn collect_stream(route: ConversionRoute, input: String) -> String {
    let chunks = input
        .as_bytes()
        .chunks(11)
        .map(|chunk| Ok(chunk.to_vec()))
        .collect::<Vec<Result<Vec<u8>, String>>>();
    let mut output = convert_sse_stream(route, Box::pin(stream::iter(chunks)));
    let bytes = crate::host::async_runtime::block_on(async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = output.next().await {
            bytes.extend(chunk.expect("converted stream chunk"));
        }
        bytes
    });
    String::from_utf8(bytes).expect("converted stream should be utf8")
}

fn collect_stream_with_context(
    route: ConversionRoute,
    input: String,
    context: ConversionContext,
) -> String {
    let chunks = input
        .as_bytes()
        .chunks(11)
        .map(|chunk| Ok(chunk.to_vec()))
        .collect::<Vec<Result<Vec<u8>, String>>>();
    let mut output =
        convert_sse_stream_with_context(route, Box::pin(stream::iter(chunks)), Some(context));
    let bytes = crate::host::async_runtime::block_on(async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = output.next().await {
            bytes.extend(chunk.expect("converted stream chunk"));
        }
        bytes
    });
    String::from_utf8(bytes).expect("converted stream should be utf8")
}

fn collect_stream_chunks(
    route: ConversionRoute,
    chunks: Vec<Result<Vec<u8>, String>>,
) -> (String, Vec<String>) {
    let mut output = convert_sse_stream(route, Box::pin(stream::iter(chunks)));
    let (bytes, errors) = crate::host::async_runtime::block_on(async move {
        let mut bytes = Vec::new();
        let mut errors = Vec::new();
        while let Some(chunk) = output.next().await {
            match chunk {
                Ok(chunk) => bytes.extend(chunk),
                Err(error) => errors.push(error),
            }
        }
        (bytes, errors)
    });
    (
        String::from_utf8(bytes).expect("converted stream should be utf8"),
        errors,
    )
}

fn push_stream_chunk(kernel: &mut StreamKernel, chunk: &str) -> String {
    let bytes = kernel
        .push_chunk(chunk.as_bytes())
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    String::from_utf8(bytes).expect("converted stream should be utf8")
}

fn finish_stream(kernel: &mut StreamKernel) -> String {
    let bytes = kernel.finish().into_iter().flatten().collect::<Vec<_>>();
    String::from_utf8(bytes).expect("converted stream should be utf8")
}

fn sse_data_values(output: &str) -> Vec<Value> {
    output
        .split("\n\n")
        .filter_map(|block| {
            let data = block.lines().find_map(|line| line.strip_prefix("data: "))?;
            if data == "[DONE]" {
                return None;
            }
            serde_json::from_str::<Value>(data).ok()
        })
        .collect()
}

fn occurrence_count(haystack: &str, needle: &str) -> usize {
    haystack.match_indices(needle).count()
}

fn assert_stream_shape(protocol: AiProtocol, output: &str) {
    match protocol {
        AiProtocol::AnthropicMessages => {
            assert!(output.contains("event: message_start"));
            assert!(output.contains("text_delta"));
            assert!(output.contains("thinking_delta"));
            assert!(output.contains("tool_use"));
            assert!(output.contains("input_json_delta"));
            assert!(output.contains("event: message_stop"));
            // Usage must survive cross-protocol stream conversion.
            assert!(
                output.contains(r#""input_tokens":11"#) || output.contains(r#""input_tokens": 11"#),
                "Anthropic target must preserve input_tokens; output={output}"
            );
            assert!(
                output.contains(r#""output_tokens":3"#) || output.contains(r#""output_tokens": 3"#),
                "Anthropic target must preserve output_tokens; output={output}"
            );
        }
        AiProtocol::OpenAiChat => {
            assert!(output.contains("chat.completion.chunk"));
            assert!(output.contains(r#""content":"#));
            assert!(output.contains("reasoning_content"));
            assert!(output.contains("tool_calls"));
            assert!(output.contains("[DONE]"));
            assert!(
                output.contains(r#""prompt_tokens":11"#)
                    || output.contains(r#""prompt_tokens": 11"#),
                "Chat target must preserve prompt_tokens; output={output}"
            );
            assert!(
                output.contains(r#""completion_tokens":3"#)
                    || output.contains(r#""completion_tokens": 3"#),
                "Chat target must preserve completion_tokens; output={output}"
            );
        }
        AiProtocol::OpenAiResponses => {
            assert!(output.contains("event: response.created"));
            assert!(output.contains("response.output_text.delta"));
            assert!(output.contains("response.reasoning_summary_text.delta"));
            assert!(output.contains("response.output_item.added"));
            assert!(output.contains("response.function_call_arguments.done"));
            assert!(output.contains("event: response.completed"));
            assert!(
                output.contains(r#""input_tokens":11"#) || output.contains(r#""input_tokens": 11"#),
                "Responses target must preserve input_tokens; output={output}"
            );
            assert!(
                output.contains(r#""output_tokens":3"#) || output.contains(r#""output_tokens": 3"#),
                "Responses target must preserve output_tokens; output={output}"
            );
        }
        AiProtocol::GeminiNative => {
            assert!(output.contains("candidates"));
            assert!(output.contains(r#""text":"hello""#));
            assert!(output.contains("functionCall"));
            assert!(output.contains("finishReason"));
            assert!(
                output.contains(r#""promptTokenCount":11"#)
                    || output.contains(r#""promptTokenCount": 11"#),
                "Gemini target must preserve promptTokenCount; output={output}"
            );
            assert!(
                output.contains(r#""candidatesTokenCount":3"#)
                    || output.contains(r#""candidatesTokenCount": 3"#),
                "Gemini target must preserve candidatesTokenCount; output={output}"
            );
        }
    }
}

fn assert_stream_basic_shape(protocol: AiProtocol, output: &str) {
    match protocol {
        AiProtocol::AnthropicMessages => {
            let is_error = output.contains("event: error");
            assert!(is_error || output.contains("event: message_start"));
            assert!(is_error || output.contains("event: message_stop"));
        }
        AiProtocol::OpenAiChat => {
            let is_error = output.contains(r#""error""#);
            assert!(is_error || output.contains("chat.completion.chunk"));
            assert!(is_error || output.contains("[DONE]"));
        }
        AiProtocol::OpenAiResponses => {
            let is_error =
                output.contains("event: error") || output.contains("event: response.failed");
            assert!(is_error || output.contains("event: response.created"));
            assert!(is_error || output.contains("event: response.completed"));
        }
        AiProtocol::GeminiNative => {
            assert!(output.contains("candidates") || output.contains(r#""error""#));
        }
    }
}

fn fixture_path(relative_path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/coding/proxy_gateway/transformer/fixtures/reference")
        .join(relative_path)
}

fn read_fixture_json(relative_path: &str) -> Value {
    let text = fs::read_to_string(fixture_path(relative_path))
        .unwrap_or_else(|error| panic!("read fixture {relative_path}: {error}"));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parse fixture {relative_path}: {error}"))
}

fn read_reference_stream_fixture(relative_path: &str) -> String {
    let text = fs::read_to_string(fixture_path(relative_path))
        .unwrap_or_else(|error| panic!("read stream fixture {relative_path}: {error}"));
    stream_fixture_jsonl_to_sse(relative_path, &text)
}

fn live_provider_stream_fixture_path(relative_path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/coding/proxy_gateway/transformer/fixtures/live_provider")
        .join(relative_path)
}

fn read_live_provider_stream_fixture(relative_path: &str) -> String {
    let text = fs::read_to_string(live_provider_stream_fixture_path(relative_path))
        .unwrap_or_else(|error| panic!("read live stream fixture {relative_path}: {error}"));
    stream_fixture_jsonl_to_sse(relative_path, &text)
}

fn stream_fixture_jsonl_to_sse(relative_path: &str, text: &str) -> String {
    let mut sse = String::new();
    for (line_index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line).unwrap_or_else(|error| {
            panic!("parse stream fixture {relative_path}:{line_index}: {error}")
        });
        if let Some(event_type) = value.get("Type").and_then(Value::as_str) {
            if !event_type.is_empty() {
                sse.push_str("event: ");
                sse.push_str(event_type);
                sse.push('\n');
            }
        }
        let data = value
            .get("Data")
            .and_then(Value::as_str)
            .unwrap_or_default();
        sse.push_str("data: ");
        sse.push_str(data);
        sse.push_str("\n\n");
    }
    sse
}

fn reference_fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/coding/proxy_gateway/transformer/fixtures/reference")
}

fn collect_fixture_entries(dir: &Path, root: &Path, out: &mut Vec<String>) {
    let mut entries = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read fixture dir {}: {error}", dir.display()))
        .map(|entry| entry.expect("fixture dir entry"))
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.path());

    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_fixture_entries(&path, root, out);
        } else {
            let relative = path
                .strip_prefix(root)
                .expect("fixture path should be under root")
                .to_string_lossy()
                .replace('\\', "/");
            out.push(relative);
        }
    }
}

fn reference_fixture_entries() -> Vec<String> {
    let root = reference_fixture_root();
    let mut entries = Vec::new();
    collect_fixture_entries(&root, &root, &mut entries);
    entries
}

fn protocol_for_fixture(path: &str) -> AiProtocol {
    if path.starts_with("anthropic/") {
        AiProtocol::AnthropicMessages
    } else if path.starts_with("openai_chat/") {
        AiProtocol::OpenAiChat
    } else if path.starts_with("openai_responses/") {
        AiProtocol::OpenAiResponses
    } else if path.starts_with("gemini/") {
        AiProtocol::GeminiNative
    } else {
        panic!("unknown reference fixture protocol for {path}");
    }
}

fn is_request_fixture(path: &str) -> bool {
    path.ends_with(".request.json")
}

fn is_response_fixture(path: &str) -> bool {
    path.ends_with(".response.json") && !path.ends_with(".stream.response.json")
}

fn is_stream_fixture(path: &str) -> bool {
    path.ends_with(".stream.jsonl") || path.ends_with(".response.stream.jsonl")
}

fn is_auxiliary_fixture(path: &str) -> bool {
    path.ends_with(".aggregator.json")
        || path.ends_with(".stream.response.json")
        || path == "gemini/gemini-thought.jsonl"
}

fn is_out_of_scope_fixture(path: &str) -> bool {
    matches!(
        path,
        "openai_responses/compact.response.json" | "openai_responses/image-generation.request.json"
    )
}

fn is_classified_reference_fixture(path: &str) -> bool {
    is_request_fixture(path)
        || is_response_fixture(path)
        || is_stream_fixture(path)
        || is_auxiliary_fixture(path)
        || is_out_of_scope_fixture(path)
}

fn live_provider_fixture_path(protocol_dir: &str, file_name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/coding/proxy_gateway/transformer/fixtures/live_provider")
        .join(protocol_dir)
        .join(file_name)
}

fn read_live_provider_fixture_json(protocol_dir: &str, file_name: &str) -> Value {
    let path = live_provider_fixture_path(protocol_dir, file_name);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read live provider fixture {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parse live provider fixture {}: {error}", path.display()))
}

fn assert_live_provider_response_semantics(
    source: AiProtocol,
    target: AiProtocol,
    converted: &Value,
) {
    match (source, target) {
        (AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages) => {
            assert_eq!(
                anthropic_response_text(converted),
                Some("ai-toolbox protocol check")
            );
            assert!(anthropic_response_has_thinking(converted));
            assert_eq!(converted["stop_reason"], "end_turn");
        }
        (AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses) => {
            assert_eq!(converted["status"], "completed");
            assert_eq!(converted["output"][0]["summary"][0]["type"], "summary_text");
            assert_eq!(
                converted["output"][1]["content"][0]["text"],
                "ai-toolbox protocol check"
            );
        }
        (AiProtocol::OpenAiChat, AiProtocol::GeminiNative) => {
            assert_eq!(
                gemini_response_text(converted),
                Some("ai-toolbox protocol check")
            );
            assert_eq!(converted["candidates"][0]["finishReason"], "STOP");
        }
        (AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages) => {
            assert_eq!(converted["content"][0]["type"], "thinking");
            assert_eq!(converted["stop_reason"], "max_tokens");
        }
        (AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat) => {
            assert!(converted["choices"][0]["message"]["reasoning_content"]
                .as_str()
                .unwrap_or_default()
                .contains("ai-toolbox protocol check"));
            assert_eq!(converted["choices"][0]["finish_reason"], "length");
        }
        (AiProtocol::OpenAiResponses, AiProtocol::GeminiNative) => {
            assert!(gemini_response_any_text(converted)
                .unwrap_or_default()
                .contains("ai-toolbox protocol check"));
            assert_eq!(converted["candidates"][0]["finishReason"], "MAX_TOKENS");
        }
        (AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat) => {
            assert_eq!(
                openai_chat_response_text(converted),
                Some("ai-toolbox protocol check")
            );
            assert_eq!(converted["choices"][0]["finish_reason"], "stop");
        }
        (AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses) => {
            assert_eq!(converted["status"], "completed");
            assert_eq!(
                responses_output_text(converted),
                Some("ai-toolbox protocol check")
            );
        }
        (AiProtocol::AnthropicMessages, AiProtocol::GeminiNative) => {
            assert_eq!(
                gemini_response_text(converted),
                Some("ai-toolbox protocol check")
            );
            assert_eq!(converted["candidates"][0]["finishReason"], "STOP");
        }
        (AiProtocol::GeminiNative, AiProtocol::AnthropicMessages) => {
            assert_eq!(anthropic_response_text(converted), Some("ai-toolbox"));
            assert_eq!(converted["stop_reason"], "max_tokens");
        }
        (AiProtocol::GeminiNative, AiProtocol::OpenAiChat) => {
            assert_eq!(openai_chat_response_text(converted), Some("ai-toolbox"));
            assert_eq!(converted["choices"][0]["finish_reason"], "length");
        }
        (AiProtocol::GeminiNative, AiProtocol::OpenAiResponses) => {
            assert_eq!(converted["status"], "incomplete");
            assert_eq!(responses_output_text(converted), Some("ai-toolbox"));
        }
        _ => {}
    }
}

fn anthropic_response_text(value: &Value) -> Option<&str> {
    value
        .get("content")
        .and_then(Value::as_array)?
        .iter()
        .find(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|block| block.get("text").and_then(Value::as_str))
}

fn openai_chat_response_text(value: &Value) -> Option<&str> {
    let content = &value["choices"][0]["message"]["content"];
    if let Some(text) = content.as_str() {
        return Some(text);
    }
    content
        .as_array()?
        .iter()
        .find(|part| part.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|part| part.get("text").and_then(Value::as_str))
}

fn responses_output_text(value: &Value) -> Option<&str> {
    value
        .get("output")
        .and_then(Value::as_array)?
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("message"))
        .flat_map(|item| {
            item.get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .find_map(|content| content.get("text").and_then(Value::as_str))
}

fn anthropic_response_has_thinking(value: &Value) -> bool {
    value
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("thinking"))
        })
        .unwrap_or(false)
}

fn gemini_response_text(value: &Value) -> Option<&str> {
    value["candidates"][0]["content"]["parts"]
        .as_array()?
        .iter()
        .find(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
        .and_then(|part| part.get("text").and_then(Value::as_str))
}

fn gemini_response_any_text(value: &Value) -> Option<&str> {
    value["candidates"][0]["content"]["parts"]
        .as_array()?
        .iter()
        .find_map(|part| part.get("text").and_then(Value::as_str))
}

#[test]
fn request_matrix_gemini_to_responses_uses_new_kernel() {
    let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
            json!({
                "systemInstruction": {"parts": [{"text": "system"}]},
                "contents": [
                    {"role": "user", "parts": [{"text": "hi"}]},
                    {"role": "model", "parts": [{"functionCall": {"id": "call_1", "name": "read_file", "args": {"path": "a.txt"}}}]},
                    {"role": "user", "parts": [{"functionResponse": {"id": "call_1", "name": "read_file", "response": {"content": "ok"}}}]}
                ],
                "tools": [{"functionDeclarations": [{"name": "read_file", "parameters": {"type": "object"}}]}]
            }),
        )
        .unwrap();

    assert_eq!(converted["instructions"], "system");
    assert_eq!(converted["input"][0]["role"], "user");
    assert_eq!(converted["input"][1]["type"], "function_call");
    assert_eq!(converted["input"][2]["type"], "function_call_output");
    assert_eq!(converted["tools"][0]["name"], "read_file");
}

#[test]
fn request_conversion_covers_all_non_identity_protocol_routes() {
    for source in PROTOCOLS {
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted = convert_request_value(
                ConversionRoute::new(source, target),
                request_fixture(source),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "request route {} -> {} failed: {error}",
                    source.as_str(),
                    target.as_str()
                )
            });
            assert_request_shape(target, &converted);
        }
    }
}

#[test]
fn response_conversion_covers_all_non_identity_protocol_routes() {
    for source in PROTOCOLS {
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted = convert_response_value(
                ConversionRoute::new(source, target),
                response_fixture(source),
            )
            .unwrap_or_else(|error| {
                panic!(
                    "response route {} -> {} failed: {error}",
                    source.as_str(),
                    target.as_str()
                )
            });
            assert_response_shape(target, &converted);
        }
    }
}

#[test]
fn sse_conversion_covers_all_non_identity_protocol_routes() {
    for source in PROTOCOLS {
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let output =
                collect_stream(ConversionRoute::new(source, target), stream_fixture(source));
            assert_stream_shape(target, &output);
            assert_stream_usage_values(source, target, &output);
        }
    }
}

fn assert_stream_usage_values(source: AiProtocol, target: AiProtocol, output: &str) {
    // Gemini/Anthropic source fixtures now carry exact usage; lock the converted numbers.
    let expects_usage = matches!(
        source,
        AiProtocol::GeminiNative
            | AiProtocol::AnthropicMessages
            | AiProtocol::OpenAiChat
            | AiProtocol::OpenAiResponses
    );
    if !expects_usage {
        return;
    }
    match target {
        AiProtocol::OpenAiChat => {
            let values = sse_data_values(output);
            let usage = values
                .iter()
                .find_map(|value| value.get("usage"))
                .unwrap_or_else(|| {
                    panic!("Chat target from {source:?} missing usage; output={output}")
                });
            assert_eq!(
                usage.get("prompt_tokens").and_then(Value::as_u64),
                Some(11),
                "Chat usage prompt_tokens from {source:?}: {usage}"
            );
            assert_eq!(
                usage.get("completion_tokens").and_then(Value::as_u64),
                Some(3),
                "Chat usage completion_tokens from {source:?}: {usage}"
            );
        }
        AiProtocol::OpenAiResponses => {
            assert!(
                output.contains(r#""input_tokens":11"#) || output.contains(r#""input_tokens": 11"#),
                "Responses target from {source:?} missing input_tokens=11; output={output}"
            );
            assert!(
                output.contains(r#""output_tokens":3"#) || output.contains(r#""output_tokens": 3"#),
                "Responses target from {source:?} missing output_tokens=3; output={output}"
            );
        }
        AiProtocol::AnthropicMessages => {
            assert!(
                output.contains(r#""input_tokens":11"#) || output.contains(r#""input_tokens": 11"#),
                "Anthropic target from {source:?} missing input_tokens=11; output={output}"
            );
            assert!(
                output.contains(r#""output_tokens":3"#) || output.contains(r#""output_tokens": 3"#),
                "Anthropic target from {source:?} missing output_tokens=3; output={output}"
            );
        }
        AiProtocol::GeminiNative => {
            assert!(
                output.contains(r#""promptTokenCount":11"#)
                    || output.contains(r#""promptTokenCount": 11"#),
                "Gemini target from {source:?} missing promptTokenCount=11; output={output}"
            );
            assert!(
                output.contains(r#""candidatesTokenCount":3"#)
                    || output.contains(r#""candidatesTokenCount": 3"#),
                "Gemini target from {source:?} missing candidatesTokenCount=3; output={output}"
            );
        }
    }
}

#[test]
fn reference_request_fixtures_convert_to_all_targets() {
    let cases = [
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-simple-inbound.request.json",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-tool.request.json",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-thinking.request.json",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/openai-tool.request.json",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/tool.request.json",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/reasoning.request.json",
        ),
        (
            AiProtocol::GeminiNative,
            "gemini/gemini-simple.request.json",
        ),
        (AiProtocol::GeminiNative, "gemini/gemini-tools.request.json"),
        (
            AiProtocol::GeminiNative,
            "gemini/gemini-thinking.request.json",
        ),
    ];

    for (source, path) in cases {
        let value = read_fixture_json(path);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted =
                convert_request_value(ConversionRoute::new(source, target), value.clone())
                    .unwrap_or_else(|error| {
                        panic!(
                            "reference request fixture {path} route {} -> {} failed: {error}",
                            source.as_str(),
                            target.as_str()
                        )
                    });
            assert_request_shape(target, &converted);
        }
    }
}

#[test]
fn reference_response_fixtures_convert_to_all_targets() {
    let cases = [
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-stop.response.json",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-tool.response.json",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-think.response.json",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/openai-stop.response.json",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/openai-tool.response.json",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/deepseek-reasoning.response.json",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/simple.response.json",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/tool.response.json",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/stop.response.json",
        ),
        (
            AiProtocol::GeminiNative,
            "gemini/gemini-simple.response.json",
        ),
        (
            AiProtocol::GeminiNative,
            "gemini/gemini-tools.response.json",
        ),
        (
            AiProtocol::GeminiNative,
            "gemini/gemini-thinking.response.json",
        ),
    ];

    for (source, path) in cases {
        let value = read_fixture_json(path);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted =
                convert_response_value(ConversionRoute::new(source, target), value.clone())
                    .unwrap_or_else(|error| {
                        panic!(
                            "reference response fixture {path} route {} -> {} failed: {error}",
                            source.as_str(),
                            target.as_str()
                        )
                    });
            assert_response_shape(target, &converted);
        }
    }
}

#[test]
fn reference_stream_fixtures_convert_to_all_targets() {
    let cases = [
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-stop.stream.jsonl",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-tool.stream.jsonl",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic/anthropic-think.stream.jsonl",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/openai-stop.stream.jsonl",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/openai-tool.stream.jsonl",
        ),
        (
            AiProtocol::OpenAiChat,
            "openai_chat/deepseek-reasoninig.stream.jsonl",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/stop.response.stream.jsonl",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/tool-2.stream.jsonl",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses/llm-tool-2.stream.jsonl",
        ),
        (AiProtocol::GeminiNative, "gemini/gemini-stop.stream.jsonl"),
        (AiProtocol::GeminiNative, "gemini/gemini-tool.stream.jsonl"),
        (AiProtocol::GeminiNative, "gemini/gemini-think.stream.jsonl"),
    ];

    for (source, path) in cases {
        let input = read_reference_stream_fixture(path);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let output = collect_stream(ConversionRoute::new(source, target), input.clone());
            assert_stream_basic_shape(target, &output);
        }
    }
}

#[test]
fn reference_all_copied_fixtures_are_classified() {
    let entries = reference_fixture_entries();
    assert_eq!(entries.len(), 118, "reference fixture corpus size changed");

    let unclassified = entries
        .iter()
        .filter(|path| !is_classified_reference_fixture(path))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        unclassified.is_empty(),
        "unclassified reference fixtures: {unclassified:#?}"
    );
}

/// Reference fixtures that cannot produce a legal request for the target:
/// - the captured Gemini turn contains two parallel calls but one response;
/// - `llm-*` files are LLM-IR snapshots, not wire requests, so they carry no
///   `contents` (Gemini) and `openai_responses` snapshots use Chat-style
///   `messages`, which the Responses inbound does not read.
/// Anthropic and Gemini must fail closed instead of silently dropping data or
/// sending empty `messages` / `contents` arrays.
fn expected_request_conversion_error(
    path: &str,
    source: AiProtocol,
    target: AiProtocol,
) -> Option<&'static str> {
    if target == AiProtocol::GeminiNative
        && source == AiProtocol::OpenAiResponses
        && path.contains("/llm-")
        && path.ends_with(".request.json")
    {
        return Some("at least one user or model turn");
    }
    if target != AiProtocol::AnthropicMessages {
        return None;
    }
    if path == "gemini/gemini-tool-result.request.json" {
        return Some("tool_use/tool_result mismatch");
    }
    if path.contains("/llm-") && path.ends_with(".request.json") {
        return Some("no non-empty messages");
    }
    None
}

#[test]
fn reference_all_supported_request_fixtures_convert_to_all_targets() {
    let entries = reference_fixture_entries()
        .into_iter()
        .filter(|path| is_request_fixture(path))
        .filter(|path| !is_auxiliary_fixture(path) && !is_out_of_scope_fixture(path))
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 35, "supported request fixture count changed");

    for path in entries {
        let source = protocol_for_fixture(&path);
        let value = read_fixture_json(&path);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted =
                convert_request_value(ConversionRoute::new(source, target), value.clone());
            let converted = match converted {
                Ok(converted) => converted,
                Err(error) => match expected_request_conversion_error(&path, source, target) {
                    Some(expected) => {
                        assert!(
                            error.to_string().contains(expected),
                            "unexpected error for {path}: {error}"
                        );
                        continue;
                    }
                    None => panic!(
                        "reference request fixture {path} route {} -> {} failed: {error}",
                        source.as_str(),
                        target.as_str()
                    ),
                },
            };
            assert_request_shape(target, &converted);
        }
    }
}

#[test]
fn reference_all_supported_response_fixtures_convert_to_all_targets() {
    let entries = reference_fixture_entries()
        .into_iter()
        .filter(|path| is_response_fixture(path))
        .filter(|path| !is_auxiliary_fixture(path) && !is_out_of_scope_fixture(path))
        .collect::<Vec<_>>();
    assert_eq!(
        entries.len(),
        34,
        "supported response fixture count changed"
    );

    for path in entries {
        let source = protocol_for_fixture(&path);
        let value = read_fixture_json(&path);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted =
                convert_response_value(ConversionRoute::new(source, target), value.clone())
                    .unwrap_or_else(|error| {
                        panic!(
                            "reference response fixture {path} route {} -> {} failed: {error}",
                            source.as_str(),
                            target.as_str()
                        )
                    });
            assert_response_shape(target, &converted);
        }
    }
}

#[test]
fn reference_all_supported_stream_fixtures_convert_to_all_targets() {
    let entries = reference_fixture_entries()
        .into_iter()
        .filter(|path| is_stream_fixture(path))
        .filter(|path| !is_auxiliary_fixture(path) && !is_out_of_scope_fixture(path))
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 43, "supported stream fixture count changed");

    for path in entries {
        let source = protocol_for_fixture(&path);
        let input = read_reference_stream_fixture(&path);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let output = collect_stream(ConversionRoute::new(source, target), input.clone());
            assert_stream_basic_shape(target, &output);
        }
    }
}

#[test]
fn reference_anthropic_request_semantics_convert_exactly() {
    let source = json!({
        "model": "claude-3-sonnet-20240229",
        "max_tokens": 1024,
        "system": "You are a helpful assistant.",
        "temperature": 0.7,
        "top_p": 0.9,
        "stop_sequences": ["Human:", "Assistant:"],
        "tool_choice": {"type": "any"},
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "What's in this image?"},
                {
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": "image/jpeg",
                        "data": "/9j/4AAQSkZJRg..."
                    }
                }
            ]
        }],
        "tools": [{
            "name": "get_weather",
            "description": "Get weather information",
            "input_schema": {"type": "object", "properties": {"location": {"type": "string"}}}
        }]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    assert_eq!(chat["messages"][0]["role"], "system");
    assert_eq!(
        chat["messages"][0]["content"],
        "You are a helpful assistant."
    );
    assert_eq!(
        chat["messages"][1]["content"][0]["text"],
        "What's in this image?"
    );
    assert_eq!(
        chat["messages"][1]["content"][1]["image_url"]["url"],
        "data:image/jpeg;base64,/9j/4AAQSkZJRg..."
    );
    assert_eq!(chat["stop"], json!(["Human:", "Assistant:"]));
    assert_eq!(chat["tool_choice"], "required");
    assert_eq!(chat["tools"][0]["function"]["name"], "get_weather");

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    assert_eq!(responses["instructions"], "You are a helpful assistant.");
    assert_eq!(responses["input"][0]["content"][0]["type"], "input_text");
    assert_eq!(responses["input"][0]["content"][1]["type"], "input_image");
    // The Responses API has no `stop` parameter; the value is dropped and
    // reported by `check_lossy_conversion` instead.
    assert!(responses.get("stop").is_none());
    assert_eq!(responses["tool_choice"], "required");
    assert_eq!(responses["tools"][0]["name"], "get_weather");

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(
        gemini["systemInstruction"]["parts"][0]["text"],
        "You are a helpful assistant."
    );
    assert_eq!(
        gemini["contents"][0]["parts"][1]["inlineData"]["mimeType"],
        "image/jpeg"
    );
    assert_eq!(
        gemini["generationConfig"]["stopSequences"],
        json!(["Human:", "Assistant:"])
    );
    assert_eq!(gemini["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
}

#[test]
fn anthropic_probe_max_tokens_is_clamped_to_responses_floor() {
    // Claude Desktop probes model availability with `max_tokens=1`; the
    // Responses API rejects `max_output_tokens < 16`, so the Anthropic ->
    // Responses conversion clamps sub-floor budgets instead of failing the
    // probe (cc-switch 6e4b0e6e, #7103).
    for (budget, expected) in [(1_i64, 16_i64), (15, 16), (16, 16), (2048, 2048)] {
        let responses = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
            json!({
                "model": "claude-haiku-4-5",
                "max_tokens": budget,
                "messages": [{"role": "user", "content": "ping"}]
            }),
        )
        .unwrap();
        assert_eq!(
            responses["max_output_tokens"],
            json!(expected),
            "anthropic max_tokens {budget} must convert to {expected}"
        );
    }
}

#[test]
fn anthropic_url_image_source_converts_both_directions() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "claude-3-sonnet-20240229",
            "max_tokens": 1024,
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "image",
                    "source": {
                        "type": "url",
                        "url": "https://example.com/chart.png"
                    }
                }]
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        chat["messages"][0]["content"][0]["image_url"]["url"],
        "https://example.com/chart.png"
    );

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-3-sonnet-20240229",
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "image_url",
                    "image_url": {"url": "https://example.com/chart.png"}
                }]
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        anthropic["messages"][0]["content"][0]["source"]["type"],
        "url"
    );
    assert_eq!(
        anthropic["messages"][0]["content"][0]["source"]["url"],
        "https://example.com/chart.png"
    );
}

#[test]
fn anthropic_batch_tool_is_filtered_for_non_anthropic_targets() {
    let source = json!({
        "model": "claude-sonnet-4-5-20250929",
        "max_tokens": 100,
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [
            {
                "type": "BatchTool",
                "name": "BatchTool",
                "input_schema": {"type": "object"}
            },
            {
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object"}
            }
        ]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    assert_eq!(chat["tools"].as_array().unwrap().len(), 1);
    assert_eq!(chat["tools"][0]["function"]["name"], "read_file");

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    assert_eq!(responses["tools"].as_array().unwrap().len(), 1);
    assert_eq!(responses["tools"][0]["name"], "read_file");

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(
        gemini["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        gemini["tools"][0]["functionDeclarations"][0]["name"],
        "read_file"
    );
}

#[test]
fn anthropic_to_chat_uses_max_completion_tokens_for_reasoning_models() {
    for model in ["o3", "gpt-5", "gpt-5.1-codex-mini"] {
        let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            json!({
                "model": model,
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap();
        assert_eq!(converted["max_completion_tokens"], 100);
        assert!(converted.get("max_tokens").is_none());
    }

    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "gpt-4o",
            "max_tokens": 100,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(converted["max_tokens"], 100);
    assert!(converted.get("max_completion_tokens").is_none());
}

#[test]
fn anthropic_thinking_maps_to_openai_reasoning_effort() {
    let low = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "o3",
            "max_tokens": 100,
            "thinking": {"type": "enabled", "budget_tokens": 2000},
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(low["reasoning_effort"], "low");
    assert_eq!(low["max_completion_tokens"], 100);

    // Issue #452: Claude Desktop offers five effort levels and sends them as
    // `output_config.effort`. All five must keep their name; the Claude UI's
    // "Extra" is the `xhigh` wire value, and `max` must not collapse to `xhigh`.
    for (effort, expected) in [
        ("low", "low"),
        ("medium", "medium"),
        ("high", "high"),
        ("xhigh", "xhigh"),
        ("extra_high", "xhigh"),
        ("max", "max"),
    ] {
        let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
            json!({
                "model": "gpt-6-astra",
                "max_tokens": 100,
                "output_config": {"effort": effort},
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap();
        assert_eq!(converted["reasoning"]["effort"], expected, "{effort}");
    }
}

/// Converts a Codex Responses request carrying `effort` to Anthropic Messages.
fn responses_effort_to_anthropic(model: &str, effort: &str) -> Value {
    convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": model,
            "max_output_tokens": 20000,
            "reasoning": {"effort": effort},
            "input": "think"
        }),
    )
    .unwrap()
}

#[test]
fn openai_reasoning_effort_maps_to_anthropic_budget_tokens_on_legacy_models() {
    // The caller's 20_000 output ceiling reserves half for visible output.
    let medium = responses_effort_to_anthropic("claude-sonnet-4-5-20250929", "medium");
    assert_eq!(medium["thinking"]["type"], "enabled");
    assert_eq!(medium["thinking"]["budget_tokens"], 10_000);
    assert_eq!(medium["max_tokens"], 20_000);
    assert!(medium.get("output_config").is_none());

    let xhigh = responses_effort_to_anthropic("claude-sonnet-4-5-20250929", "xhigh");
    assert_eq!(xhigh["thinking"]["budget_tokens"], 10_000);
    assert_eq!(xhigh["max_tokens"], 20_000);
}

#[test]
fn explicit_output_ceiling_clamps_the_anthropic_thinking_budget() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 4096,
            "reasoning": {"effort": "high"},
            "input": "think"
        }),
    )
    .unwrap();

    // The explicit ceiling must survive untouched: the thinking budget is
    // clamped under it instead of max_tokens being raised to fit the budget.
    assert_eq!(converted["max_tokens"], 4096);
    assert_eq!(converted["thinking"]["type"], "enabled");
    assert_eq!(converted["thinking"]["budget_tokens"], 2048);
}

#[test]
fn tiny_output_ceiling_disables_anthropic_thinking_instead_of_conflicting() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "reasoning": {"effort": "high"},
            "input": "think"
        }),
    )
    .unwrap();

    assert_eq!(converted["max_tokens"], 1024);
    assert_eq!(converted["thinking"], json!({"type": "disabled"}));
}

#[test]
fn openai_reasoning_effort_maps_to_adaptive_thinking_on_claude_4_6_and_later() {
    // Issue #437: `enabled` + `budget_tokens` is a 400 on these models.
    let medium = responses_effort_to_anthropic("claude-opus-5-5", "medium");
    assert_eq!(medium["thinking"]["type"], "adaptive");
    assert_eq!(medium["thinking"]["display"], "summarized");
    assert!(medium["thinking"].get("budget_tokens").is_none());
    assert_eq!(medium["output_config"]["effort"], "medium");

    // 4.6 accepted adaptive but predates `xhigh`.
    let xhigh = responses_effort_to_anthropic("claude-sonnet-4-6", "xhigh");
    assert_eq!(xhigh["thinking"]["type"], "adaptive");
    assert_eq!(xhigh["output_config"]["effort"], "high");
}

#[test]
fn disabling_thinking_on_claude_5_omits_the_field_instead_of_sending_disabled() {
    let none = responses_effort_to_anthropic("claude-opus-5-5", "none");
    assert!(none.get("thinking").is_none());
    assert_eq!(none["output_config"]["effort"], "low");
}

#[test]
fn anthropic_system_strips_leading_billing_header_for_converted_targets() {
    let source = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 100,
        "system": [
            {
                "type": "text",
                "text": "x-anthropic-billing-header: cc_version=2.1.119; cch=rotating;\n\nStable prompt part 1"
            },
            {
                "type": "text",
                "text": "Stable prompt part 2"
            }
        ],
        "messages": [{"role": "user", "content": "hi"}]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    assert_eq!(chat["messages"][0]["role"], "system");
    assert_eq!(
        chat["messages"][0]["content"],
        "Stable prompt part 1\n\nStable prompt part 2"
    );
    assert!(!chat.to_string().contains("x-anthropic-billing-header"));

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    assert_eq!(
        responses["instructions"],
        "Stable prompt part 1\n\nStable prompt part 2"
    );
    assert!(!responses.to_string().contains("x-anthropic-billing-header"));

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(
        gemini["systemInstruction"]["parts"][0]["text"],
        "Stable prompt part 1\n\nStable prompt part 2"
    );
    assert!(!gemini.to_string().contains("x-anthropic-billing-header"));
}

/// Text of a converted Chat message, which is either a plain string or the
/// text-parts array shape Anthropic sources normalize to.
fn chat_message_text(message: &Value) -> String {
    match &message["content"] {
        Value::String(text) => text.clone(),
        other => other
            .as_array()
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default(),
    }
}

#[test]
fn openai_chat_target_merges_leading_instruction_run_to_head() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "gpt-5.1-codex-mini",
            "instructions": "Top instruction",
            "input": [
                {
                    "type": "message",
                    "role": "developer",
                    "content": [{"type": "input_text", "text": "Leading developer instruction"}]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}]
                }
            ]
        }),
    )
    .unwrap();

    assert_eq!(converted["messages"][0]["role"], "system");
    assert_eq!(
        converted["messages"][0]["content"],
        "Top instruction\n\nLeading developer instruction"
    );
    assert_eq!(converted["messages"][1]["role"], "user");
    assert_eq!(converted["messages"].as_array().unwrap().len(), 2);
}

#[test]
fn openai_chat_target_merges_late_codex_instructions_for_responses_source() {
    // Codex keeps its identity/instruction blocks in `developer` items, which are
    // stable across turns, so the Responses source must keep the historical
    // merge-everything-to-head behavior (same as cc-switch's codex chat transform,
    // which merges mid-stream `developer` instructions into the head as well).
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "gpt-5.1-codex-mini",
            "instructions": "Top instruction",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hi"}]
                },
                {
                    "type": "message",
                    "role": "developer",
                    "content": [{"type": "input_text", "text": "Collaboration Mode: Default"}]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "more"}]
                }
            ]
        }),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(
        chat_message_text(&messages[0]),
        "Top instruction\n\nCollaboration Mode: Default"
    );
    assert!(messages
        .iter()
        .all(|message| message["role"].as_str() != Some("developer")));
}

#[test]
fn anthropic_to_openai_chat_keeps_claude_code_token_reminder_out_of_the_head() {
    // Claude Code appends a per-turn `role:"system"` reminder such as
    // `<total_tokens>N tokens left</total_tokens>` at the tail of the conversation.
    // Hoisting it into the head system message rewrote the prompt prefix every
    // turn and dropped the upstream cache hit rate to ~7% (#356).
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "deepseek-v4.1-flash",
            "max_tokens": 1024,
            "system": "You are Claude Code.",
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there!"},
                {
                    "role": "system",
                    "content": "<total_tokens>14963538 tokens left</total_tokens>"
                },
                {"role": "user", "content": "Continue"}
            ]
        }),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(messages[0]["content"], "You are Claude Code.");
    // The trailing reminder keeps its index and bytes; only the role changes.
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(
        chat_message_text(&messages[3]),
        "<total_tokens>14963538 tokens left</total_tokens>"
    );
    assert_eq!(messages[4]["role"], "user");
    assert_eq!(chat_message_text(&messages[4]), "Continue");
}

#[test]
fn anthropic_to_openai_chat_head_stays_byte_stable_when_a_turn_appends_a_reminder() {
    let body_for_turn = |reminder: &str| {
        let mut messages = vec![
            json!({"role": "user", "content": "Hello"}),
            json!({"role": "assistant", "content": "Hi there!"}),
        ];
        if !reminder.is_empty() {
            messages.push(json!({"role": "system", "content": reminder}));
        }
        messages.push(json!({"role": "user", "content": "Continue"}));
        json!({
            "model": "deepseek-v4.1-flash",
            "max_tokens": 1024,
            "system": "You are Claude Code.",
            "messages": messages
        })
    };

    let convert = |reminder: &str| {
        convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            body_for_turn(reminder),
        )
        .unwrap()
    };

    let first = convert("");
    let second = convert("<total_tokens>14900000 tokens left</total_tokens>");

    // Whatever the reminder says, the cached prefix must be unchanged: the head
    // system message, the user turn and the assistant turn are byte-identical, and
    // the reminder only adds a message after them.
    assert_eq!(first["messages"][0], second["messages"][0]);
    assert_eq!(first["messages"][1], second["messages"][1]);
    assert_eq!(first["messages"][2], second["messages"][2]);
    assert_eq!(chat_message_text(&first["messages"][2]), "Hi there!");
    assert_eq!(first["messages"].as_array().unwrap().len(), 4);
    assert_eq!(second["messages"].as_array().unwrap().len(), 5);
}

#[test]
fn openai_responses_target_keeps_late_system_message_out_of_instructions() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5.1-codex-mini",
            "max_tokens": 1024,
            "system": "You are Claude Code.",
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there!"},
                {
                    "role": "system",
                    "content": "<total_tokens>14963538 tokens left</total_tokens>"
                },
                {"role": "user", "content": "Continue"}
            ]
        }),
    )
    .unwrap();

    // Only the leading instruction run may reach the hoisted `instructions` field.
    assert_eq!(converted["instructions"], "You are Claude Code.");

    // The reminder stays in `input` at its own position, downgraded to `user`.
    let input = converted["input"].as_array().unwrap();
    let late = input
        .iter()
        .find(|item| {
            item.pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<total_tokens>"))
        })
        .expect("late system message should keep an input item");
    assert_eq!(late["role"], "user");
    assert_eq!(
        late.pointer("/content/0/text").and_then(Value::as_str),
        Some("<total_tokens>14963538 tokens left</total_tokens>")
    );
}

#[test]
fn anthropic_target_merges_every_system_message_into_top_level_system() {
    // Anthropic Messages is never a conversion source for an Anthropic target
    // (`conversion_route()` only exists when source != target), so this writer only
    // serves Chat/Responses/Gemini sources. Their instruction content is stable
    // across turns, so the historical merge stays - same as cc-switch's
    // Codex -> Anthropic transform, which hoists `developer` items out of `input`
    // into the top-level `system` field.
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 1024,
            "messages": [
                {"role": "system", "content": "You are Claude Code."},
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there!"},
                {
                    "role": "system",
                    "content": "<total_tokens>14963538 tokens left</total_tokens>"
                },
                {"role": "user", "content": "Continue"}
            ]
        }),
    )
    .unwrap();

    assert_eq!(
        converted["system"],
        "You are Claude Code.\n\n<total_tokens>14963538 tokens left</total_tokens>"
    );

    let messages = converted["messages"].as_array().unwrap();
    assert!(messages
        .iter()
        .all(|message| message["role"].as_str() != Some("system")));
}

#[test]
fn responses_to_anthropic_keeps_command_sessions_snapshots_out_of_system_prompt() {
    // Codex 0.174+ appends a developer `<command_sessions>` snapshot each time
    // a background command changes state; hoisting it into `system` rewrites
    // the cached prefix on every turn.
    const RUNNING: &str = "<command_sessions>\nCurrent command sessions for this thread.\n12345: running\n</command_sessions>";
    const NONE: &str =
        "<command_sessions>\nCurrent command sessions for this thread.\nNone.\n</command_sessions>";
    let message = |role: &str, text: &str| {
        json!({
            "type": "message",
            "role": role,
            "content": [{"type": "input_text", "text": text}]
        })
    };
    let call = |id: &str| {
        json!({
            "type": "function_call",
            "call_id": id,
            "name": "exec_command",
            "arguments": "{}"
        })
    };
    let output = |id: &str, output: Value| {
        json!({
            "type": "function_call_output",
            "call_id": id,
            "output": output
        })
    };
    let steps = [
        vec![
            message("developer", "Permissions: read-only"),
            message("user", "build"),
        ],
        // String-shaped tool_result: snapshot is appended to its content text.
        vec![
            call("c1"),
            output("c1", json!("ok")),
            message("developer", RUNNING),
        ],
        // Array-shaped tool_result: snapshot becomes a trailing text block.
        vec![
            call("c2"),
            output(
                "c2",
                json!([
                    {"type": "input_text", "text": "ok"},
                    {"type": "input_text", "text": "more"}
                ]),
            ),
            message("developer", NONE),
        ],
        // Snapshot after a user message becomes user text.
        vec![
            call("c3"),
            output("c3", json!("ok")),
            message("user", "hurry"),
            message("developer", RUNNING),
        ],
        // Snapshot after an assistant message without tool_use becomes user text.
        vec![
            json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Stopped."}]
            }),
            message("developer", NONE),
        ],
    ];

    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let mut input = Vec::new();
    let mut previous: Vec<Value> = Vec::new();
    let mut previous_system: Option<Value> = None;
    for step in &steps {
        input.extend(step.iter().cloned());
        let converted = convert_request_value(
            route,
            json!({
                "model": "claude-sonnet-5-5",
                "instructions": "base",
                "input": input
            }),
        )
        .unwrap();
        assert_eq!(converted["system"], "base\n\nPermissions: read-only");
        if let Some(previous_system) = &previous_system {
            assert_eq!(&converted["system"], previous_system);
        }
        previous_system = Some(converted["system"].clone());
        let messages = converted["messages"].as_array().unwrap().clone();
        assert_eq!(&messages[..previous.len()], &previous[..]);
        previous = messages;
    }

    assert_eq!(
        previous[2]["content"],
        json!([{
            "type": "tool_result",
            "tool_use_id": "c1",
            "content": format!("ok\n\n{RUNNING}")
        }])
    );
    assert_eq!(
        previous[4]["content"],
        json!([{
            "type": "tool_result",
            "tool_use_id": "c2",
            "content": [
                {"type": "text", "text": "ok"},
                {"type": "text", "text": "more"},
                {"type": "text", "text": NONE}
            ]
        }])
    );
    assert_eq!(
        previous[6]["content"],
        json!([
            {"type": "tool_result", "tool_use_id": "c3", "content": "ok"},
            {"type": "text", "text": "hurry"},
            {"type": "text", "text": RUNNING}
        ])
    );
    assert_eq!(previous[7]["role"], "assistant");
    assert_eq!(
        previous[8]["content"],
        json!([{"type": "text", "text": NONE}])
    );
    let history = json!(previous).to_string();
    assert_eq!(history.matches("<command_sessions>").count(), 4);
}

#[test]
fn responses_to_anthropic_hoists_mixed_or_leading_command_sessions_into_system() {
    const RUNNING: &str = "<command_sessions>\nCurrent command sessions for this thread.\n12345: running\n</command_sessions>";
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);

    // Snapshot before any conversation has no history position to stay at.
    let leading = convert_request_value(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "instructions": "base",
            "input": [
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": RUNNING}
                ]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "build"}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(leading["system"], format!("base\n\n{RUNNING}"));
    assert_eq!(leading["messages"].as_array().unwrap().len(), 1);

    // Snapshot sharing a developer message with other instruction parts is
    // not a standalone snapshot.
    let mixed_parts = convert_request_value(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "instructions": "base",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "build"}
                ]},
                {"type": "function_call", "call_id": "c1", "name": "exec_command", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"},
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": RUNNING},
                    {"type": "input_text", "text": "Permissions: read-only"}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        mixed_parts["system"],
        format!("base\n\n{RUNNING}\n\nPermissions: read-only")
    );
    assert_eq!(
        mixed_parts["messages"][2]["content"],
        json!([{"type": "tool_result", "tool_use_id": "c1", "content": "ok"}])
    );

    // Snapshot concatenated with an instruction in a single text part is also
    // not a standalone snapshot.
    let mixed_text = convert_request_value(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "instructions": "base",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "build"}
                ]},
                {"type": "function_call", "call_id": "c1", "name": "exec_command", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"},
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": format!("{RUNNING}\n\nPermissions: read-only")}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        mixed_text["system"],
        format!("base\n\n{RUNNING}\n\nPermissions: read-only")
    );

    // Direct IR: a snapshot between an assistant tool_use and its tool result
    // must not split the pair, so it falls back into the system prompt.
    use crate::coding::proxy_gateway::transformer::llm::Request;
    let direct = AnthropicOutbound
        .request_from_llm(Request {
            model: "claude-sonnet-5-5".to_string(),
            messages: vec![
                Message {
                    role: "system".to_string(),
                    content: MessageContent::Text("base".to_string()),
                    ..Default::default()
                },
                Message {
                    role: "user".to_string(),
                    content: MessageContent::Text("build".to_string()),
                    ..Default::default()
                },
                Message {
                    role: "assistant".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "c1".to_string(),
                        tool_type: TOOL_TYPE_FUNCTION.to_string(),
                        function: FunctionCall {
                            name: "exec_command".to_string(),
                            arguments: "{}".to_string(),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Message {
                    role: "developer".to_string(),
                    content: MessageContent::Text(RUNNING.to_string()),
                    ..Default::default()
                },
                Message {
                    role: "tool".to_string(),
                    tool_call_id: Some("c1".to_string()),
                    content: MessageContent::Text("ok".to_string()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(direct["system"], format!("base\n\n{RUNNING}"));
    let messages = direct["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(
        messages[2]["content"],
        json!([{"type": "tool_result", "tool_use_id": "c1", "content": "ok"}])
    );
}

#[test]
fn responses_to_chat_keeps_command_sessions_snapshots_out_of_system_prompt() {
    const RUNNING: &str = "<command_sessions>\nCurrent command sessions for this thread.\n12345: running\n</command_sessions>";
    const NONE: &str =
        "<command_sessions>\nCurrent command sessions for this thread.\nNone.\n</command_sessions>";
    let message = |role: &str, text: &str| {
        json!({
            "type": "message",
            "role": role,
            "content": [{"type": "input_text", "text": text}]
        })
    };
    let call = |id: &str| {
        json!({
            "type": "function_call",
            "call_id": id,
            "name": "exec_command",
            "arguments": "{}"
        })
    };
    let output = |id: &str| {
        json!({
            "type": "function_call_output",
            "call_id": id,
            "output": "ok"
        })
    };
    let steps = [
        vec![
            message("developer", "Permissions: read-only"),
            message("user", "build"),
        ],
        vec![call("c1"), output("c1"), message("developer", RUNNING)],
        vec![call("c2"), output("c2")],
        vec![
            call("c3"),
            output("c3"),
            message("user", "hurry"),
            message("developer", NONE),
        ],
        vec![call("c4"), output("c4"), message("developer", RUNNING)],
        vec![message("user", "stop")],
        vec![
            json!({
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Stopped."}]
            }),
            message("developer", NONE),
            message("user", "continue"),
        ],
    ];

    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);
    let mut input = Vec::new();
    let mut previous: Vec<Value> = Vec::new();
    for step in &steps {
        input.extend(step.iter().cloned());
        let converted = convert_request_value(
            route,
            json!({
                "model": "deepseek-v4.1-flash",
                "instructions": "You are Codex.",
                "input": input
            }),
        )
        .unwrap();
        let messages = converted["messages"].as_array().unwrap().clone();
        assert_eq!(
            messages[0]["content"],
            "You are Codex.\n\nPermissions: read-only"
        );
        if !previous.is_empty() {
            assert_eq!(&messages[..previous.len()], &previous[..]);
            assert_eq!(
                serde_json::to_string(&messages[..previous.len()]).unwrap(),
                serde_json::to_string(&previous).unwrap()
            );
        }
        previous = messages;
    }

    assert_eq!(previous.len(), 16);
    assert!(previous[1..]
        .iter()
        .all(|message| message["role"].as_str() != Some("system")));
    assert_eq!(previous[3]["role"], "tool");
    assert_eq!(previous[3]["content"], format!("ok\n\n{RUNNING}"));
    assert_eq!(previous[7]["content"], "ok");
    assert_eq!(previous[9], json!({"role": "user", "content": NONE}));
    assert_eq!(previous[11]["content"], format!("ok\n\n{RUNNING}"));
    assert_eq!(previous[14], json!({"role": "user", "content": NONE}));
    let history = json!(previous).to_string();
    assert_eq!(history.matches("<command_sessions>").count(), 4);
}

#[test]
fn responses_to_anthropic_keeps_current_time_reminders_out_of_system_prompt() {
    // Codex persistent mode appends a developer `<current_time_reminder>`
    // before nearly every request; hoisting it into `system` rewrites the
    // cached prefix each time.
    const T0: &str =
        "<current_time_reminder>It is 2026-01-01 00:00:00 UTC.</current_time_reminder>";
    const T1: &str =
        "<current_time_reminder>It is 2026-01-01 00:05:00 UTC.</current_time_reminder>";
    const T2: &str =
        "<current_time_reminder>It is 2026-01-01 00:10:00 UTC.</current_time_reminder>";
    const T3: &str =
        "<current_time_reminder>It is 2026-01-01 00:15:00 UTC.</current_time_reminder>";
    let message = |role: &str, text: &str| {
        json!({
            "type": "message",
            "role": role,
            "content": [{"type": "input_text", "text": text}]
        })
    };
    let call = |id: &str| {
        json!({
            "type": "function_call",
            "call_id": id,
            "name": "exec_command",
            "arguments": "{}"
        })
    };
    let output = |id: &str, output: Value| {
        json!({
            "type": "function_call_output",
            "call_id": id,
            "output": output
        })
    };
    let steps = [
        vec![
            message("developer", "Permissions: read-only"),
            message("user", "build"),
            message("developer", T0),
        ],
        vec![
            call("c1"),
            output("c1", json!("ok")),
            message("developer", T1),
        ],
        vec![
            call("c2"),
            output(
                "c2",
                json!([
                    {"type": "input_text", "text": "ok"},
                    {"type": "input_text", "text": "more"}
                ]),
            ),
            message("developer", T2),
        ],
        vec![
            call("c3"),
            output("c3", json!("ok")),
            message("user", "hurry"),
            message("developer", T3),
        ],
    ];

    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let mut input = Vec::new();
    let mut previous: Vec<Value> = Vec::new();
    for step in &steps {
        input.extend(step.iter().cloned());
        let converted = convert_request_value(
            route,
            json!({
                "model": "claude-sonnet-5-5",
                "instructions": "base",
                "input": input
            }),
        )
        .unwrap();
        assert_eq!(converted["system"], "base\n\nPermissions: read-only");
        let messages = converted["messages"].as_array().unwrap().clone();
        assert_eq!(&messages[..previous.len()], &previous[..]);
        previous = messages;
    }

    assert_eq!(
        previous[0]["content"],
        json!([
            {"type": "text", "text": "build"},
            {"type": "text", "text": T0}
        ])
    );
    assert_eq!(
        previous[2]["content"],
        json!([{
            "type": "tool_result",
            "tool_use_id": "c1",
            "content": format!("ok\n\n{T1}")
        }])
    );
    assert_eq!(
        previous[4]["content"],
        json!([{
            "type": "tool_result",
            "tool_use_id": "c2",
            "content": [
                {"type": "text", "text": "ok"},
                {"type": "text", "text": "more"},
                {"type": "text", "text": T2}
            ]
        }])
    );
    assert_eq!(
        previous[6]["content"],
        json!([
            {"type": "tool_result", "tool_use_id": "c3", "content": "ok"},
            {"type": "text", "text": "hurry"},
            {"type": "text", "text": T3}
        ])
    );
    let history = json!(previous).to_string();
    assert_eq!(history.matches("<current_time_reminder>").count(), 4);
}

#[test]
fn responses_to_anthropic_hoists_mixed_or_leading_current_time_reminder_into_system() {
    const T0: &str =
        "<current_time_reminder>It is 2026-01-01 00:00:00 UTC.</current_time_reminder>";
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);

    // Reminder before any conversation has no history position to stay at.
    let leading = convert_request_value(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "instructions": "base",
            "input": [
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": T0}
                ]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "build"}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(leading["system"], format!("base\n\n{T0}"));
    assert_eq!(leading["messages"].as_array().unwrap().len(), 1);

    // A reminder sharing a multi-part developer message with other
    // instruction text is not a standalone reminder.
    let mixed_parts = convert_request_value(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "instructions": "base",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "build"}
                ]},
                {"type": "function_call", "call_id": "c1", "name": "exec_command", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"},
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": T0},
                    {"type": "input_text", "text": "Permissions: read-only"}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        mixed_parts["system"],
        format!("base\n\n{T0}\n\nPermissions: read-only")
    );
    assert_eq!(
        mixed_parts["messages"][2]["content"],
        json!([{"type": "tool_result", "tool_use_id": "c1", "content": "ok"}])
    );

    // A reminder concatenated with an instruction in a single text part is
    // also not a standalone reminder.
    let mixed_text = convert_request_value(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "instructions": "base",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "build"}
                ]},
                {"type": "function_call", "call_id": "c1", "name": "exec_command", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"},
                {"type": "message", "role": "developer", "content": [
                    {"type": "input_text", "text": format!("{T0}\n\nPermissions: read-only")}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        mixed_text["system"],
        format!("base\n\n{T0}\n\nPermissions: read-only")
    );

    // Direct IR: a reminder between an assistant tool_use and its tool result
    // must not split the pair, so it falls back into the system prompt.
    use crate::coding::proxy_gateway::transformer::llm::Request;
    let direct = AnthropicOutbound
        .request_from_llm(Request {
            model: "claude-sonnet-5-5".to_string(),
            messages: vec![
                Message {
                    role: "system".to_string(),
                    content: MessageContent::Text("base".to_string()),
                    ..Default::default()
                },
                Message {
                    role: "user".to_string(),
                    content: MessageContent::Text("build".to_string()),
                    ..Default::default()
                },
                Message {
                    role: "assistant".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "c1".to_string(),
                        tool_type: TOOL_TYPE_FUNCTION.to_string(),
                        function: FunctionCall {
                            name: "exec_command".to_string(),
                            arguments: "{}".to_string(),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Message {
                    role: "developer".to_string(),
                    content: MessageContent::Text(T0.to_string()),
                    ..Default::default()
                },
                Message {
                    role: "tool".to_string(),
                    tool_call_id: Some("c1".to_string()),
                    content: MessageContent::Text("ok".to_string()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(direct["system"], format!("base\n\n{T0}"));
    let direct_messages = direct["messages"].as_array().unwrap();
    assert_eq!(direct_messages.len(), 3);
    assert_eq!(direct_messages[1]["role"], "assistant");
    assert_eq!(
        direct_messages[2]["content"],
        json!([{"type": "tool_result", "tool_use_id": "c1", "content": "ok"}])
    );
}

#[test]
fn responses_to_chat_keeps_current_time_reminders_out_of_system_prompt() {
    const T0: &str =
        "<current_time_reminder>It is 2026-01-01 00:00:00 UTC.</current_time_reminder>";
    const T1: &str =
        "<current_time_reminder>It is 2026-01-01 00:05:00 UTC.</current_time_reminder>";
    const T2: &str =
        "<current_time_reminder>It is 2026-01-01 00:10:00 UTC.</current_time_reminder>";
    let message = |role: &str, text: &str| {
        json!({
            "type": "message",
            "role": role,
            "content": [{"type": "input_text", "text": text}]
        })
    };
    let call = |id: &str| {
        json!({
            "type": "function_call",
            "call_id": id,
            "name": "exec_command",
            "arguments": "{}"
        })
    };
    let output = |id: &str| {
        json!({
            "type": "function_call_output",
            "call_id": id,
            "output": "ok"
        })
    };
    let steps = [
        vec![
            message("developer", "Permissions: read-only"),
            message("user", "build"),
        ],
        vec![call("c1"), output("c1"), message("developer", T0)],
        vec![call("c2"), output("c2"), message("developer", T1)],
        vec![
            message("user", "hurry"),
            message("developer", T2),
        ],
    ];

    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);
    let mut input = Vec::new();
    let mut previous: Vec<Value> = Vec::new();
    for step in &steps {
        input.extend(step.iter().cloned());
        let converted = convert_request_value(
            route,
            json!({
                "model": "deepseek-v4.1-flash",
                "instructions": "You are Codex.",
                "input": input
            }),
        )
        .unwrap();
        let messages = converted["messages"].as_array().unwrap().clone();
        assert_eq!(
            messages[0]["content"],
            "You are Codex.\n\nPermissions: read-only"
        );
        assert_eq!(&messages[..previous.len()], &previous[..]);
        previous = messages;
    }

    assert_eq!(previous.len(), 8);
    assert!(previous[1..]
        .iter()
        .all(|message| message["role"].as_str() != Some("system")));
    assert_eq!(
        previous[1],
        json!({"role": "user", "content": [{"type": "text", "text": "build"}]})
    );
    assert_eq!(previous[3]["role"], "tool");
    assert_eq!(previous[3]["content"], format!("ok\n\n{T0}"));
    assert_eq!(previous[5]["role"], "tool");
    assert_eq!(previous[5]["content"], format!("ok\n\n{T1}"));
    assert_eq!(
        previous[6],
        json!({"role": "user", "content": [{"type": "text", "text": "hurry"}]})
    );
    assert_eq!(previous[7], json!({"role": "user", "content": T2}));
    let history = json!(previous).to_string();
    assert_eq!(history.matches("<current_time_reminder>").count(), 3);
}

#[test]
fn responses_to_gemini_keeps_in_place_developer_notices_out_of_system_instruction() {
    const T0: &str =
        "<current_time_reminder>It is 2026-01-01 00:00:00 UTC.</current_time_reminder>";
    const T1: &str =
        "<current_time_reminder>It is 2026-01-01 00:05:00 UTC.</current_time_reminder>";
    const COMMAND: &str =
        "<command_sessions>\nCurrent command sessions for this thread.\n12345: running\n</command_sessions>";
    let message = |role: &str, text: &str| {
        json!({
            "type": "message",
            "role": role,
            "content": [{"type": "input_text", "text": text}]
        })
    };
    let call = |id: &str| {
        json!({
            "type": "function_call",
            "call_id": id,
            "name": "exec_command",
            "arguments": "{}"
        })
    };
    let output = |id: &str| {
        json!({
            "type": "function_call_output",
            "call_id": id,
            "output": "ok"
        })
    };
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative);

    // Multi-turn prefix: reminders and command sessions are kept as fresh
    // user turns after flushed tool results, never in systemInstruction.
    let steps = [
        vec![
            message("developer", "Permissions: read-only"),
            message("user", "build"),
            message("developer", T0),
        ],
        vec![
            call("c1"),
            output("c1"),
            message("developer", T1),
        ],
        vec![
            call("c2"),
            output("c2"),
            message("developer", COMMAND),
        ],
    ];
    let mut input = Vec::new();
    let mut previous: Vec<Value> = Vec::new();
    for step in &steps {
        input.extend(step.iter().cloned());
        let converted = convert_request_value(
            route,
            json!({
                "model": "gemini-3-pro",
                "instructions": "base",
                "input": input
            }),
        )
        .unwrap();
        assert_eq!(
            converted["systemInstruction"]["parts"][0]["text"],
            "base\n\nPermissions: read-only"
        );
        let contents = converted["contents"].as_array().unwrap().clone();
        assert_eq!(&contents[..previous.len()], &previous[..]);
        previous = contents;
    }
    assert_eq!(previous.len(), 8);
    assert_eq!(previous[0], json!({"role": "user", "parts": [{"text": "build"}]}));
    assert_eq!(previous[1], json!({"role": "user", "parts": [{"text": T0}]}));
    assert_eq!(previous[2]["role"], "model");
    assert_eq!(
        previous[2]["parts"][0]["functionCall"]["name"],
        "exec_command"
    );
    assert_eq!(previous[3]["role"], "user");
    assert_eq!(
        previous[3]["parts"][0]["functionResponse"]["name"],
        "exec_command"
    );
    assert_eq!(previous[4], json!({"role": "user", "parts": [{"text": T1}]}));
    assert_eq!(previous[5]["role"], "model");
    assert_eq!(
        previous[5]["parts"][0]["functionCall"]["name"],
        "exec_command"
    );
    assert_eq!(previous[6]["role"], "user");
    assert_eq!(
        previous[6]["parts"][0]["functionResponse"]["name"],
        "exec_command"
    );
    assert_eq!(
        previous[7],
        json!({"role": "user", "parts": [{"text": COMMAND}]})
    );
    let serialized = json!(previous).to_string();
    assert_eq!(serialized.matches("<current_time_reminder>").count(), 2);
    assert_eq!(serialized.matches("<command_sessions>").count(), 1);

    // A Responses-level notice interleaved between a function call and its
    // output is pulled after the output by the Responses inbound (keeping tool
    // pairs adjacent); Gemini keeps it out of systemInstruction as a fresh
    // user turn after the flushed functionResponse.
    let interleaved = convert_request_value(
        route,
        json!({
            "model": "gemini-3-pro",
            "instructions": "base",
            "input": [
                message("user", "build"),
                call("c1"),
                message("developer", T0),
                output("c1")
            ]
        }),
    )
    .unwrap();
    assert_eq!(interleaved["systemInstruction"]["parts"][0]["text"], "base");
    let interleaved_contents = interleaved["contents"].as_array().unwrap();
    let roles: Vec<&str> = interleaved_contents
        .iter()
        .filter_map(|content| content["role"].as_str())
        .collect();
    assert_eq!(roles, vec!["user", "model", "user", "user"]);
    assert!(interleaved_contents[1]["parts"][0]
        .get("functionCall")
        .is_some());
    assert!(interleaved_contents[2]["parts"][0]
        .get("functionResponse")
        .is_some());
    assert_eq!(
        interleaved_contents[3],
        json!({"role": "user", "parts": [{"text": T0}]})
    );

    // Direct IR: a notice directly between an assistant tool_call and its
    // tool result must not split the pair, so it falls back into
    // systemInstruction.
    use crate::coding::proxy_gateway::transformer::llm::Request;
    let direct = GeminiOutbound
        .request_from_llm(Request {
            model: "gemini-3-pro".to_string(),
            messages: vec![
                Message {
                    role: "system".to_string(),
                    content: MessageContent::Text("base".to_string()),
                    ..Default::default()
                },
                Message {
                    role: "user".to_string(),
                    content: MessageContent::Text("build".to_string()),
                    ..Default::default()
                },
                Message {
                    role: "assistant".to_string(),
                    tool_calls: vec![ToolCall {
                        id: "c1".to_string(),
                        tool_type: TOOL_TYPE_FUNCTION.to_string(),
                        function: FunctionCall {
                            name: "exec_command".to_string(),
                            arguments: "{}".to_string(),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Message {
                    role: "developer".to_string(),
                    content: MessageContent::Text(T0.to_string()),
                    ..Default::default()
                },
                Message {
                    role: "tool".to_string(),
                    tool_call_id: Some("c1".to_string()),
                    content: MessageContent::Text("ok".to_string()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        direct["systemInstruction"]["parts"][0]["text"],
        format!("base\n\n{T0}")
    );
    let direct_contents = direct["contents"].as_array().unwrap();
    let roles: Vec<&str> = direct_contents
        .iter()
        .filter_map(|content| content["role"].as_str())
        .collect();
    assert_eq!(roles, vec!["user", "model", "user"]);
    assert!(direct_contents[1]["parts"][0].get("functionCall").is_some());
    assert!(direct_contents[2]["parts"][0]
        .get("functionResponse")
        .is_some());

    // A leading notice before any conversation has no history position and
    // falls back into systemInstruction.
    for notice in [T0, COMMAND] {
        let leading = convert_request_value(
            route,
            json!({
                "model": "gemini-3-pro",
                "instructions": "base",
                "input": [
                    message("developer", notice),
                    message("user", "build")
                ]
            }),
        )
        .unwrap();
        assert_eq!(
            leading["systemInstruction"]["parts"][0]["text"],
            format!("base\n\n{notice}")
        );
        let contents = leading["contents"].as_array().unwrap();
        assert_eq!(contents.len(), 1);
        assert_eq!(
            contents[0],
            json!({"role": "user", "parts": [{"text": "build"}]})
        );
    }
}

#[test]
fn gemini_keeps_consecutive_developer_notices_after_tool_result_out_of_system_instruction() {
    use crate::coding::proxy_gateway::transformer::llm::Request;
    const NOTICE_A: &str =
        "<command_sessions>\nCurrent command sessions for this thread.\n12345: running\n</command_sessions>";
    const NOTICE_B: &str =
        "<current_time_reminder>It is 2026-01-01 00:00:00 UTC.</current_time_reminder>";
    let converted = llm_request_to_gemini(Request {
        model: "gemini-3-pro".to_string(),
        messages: vec![
            Message {
                role: "system".to_string(),
                content: MessageContent::Text("base".to_string()),
                ..Default::default()
            },
            Message {
                role: "user".to_string(),
                content: MessageContent::Text("build".to_string()),
                ..Default::default()
            },
            Message {
                role: "assistant".to_string(),
                tool_calls: vec![ToolCall {
                    id: "c1".to_string(),
                    tool_type: TOOL_TYPE_FUNCTION.to_string(),
                    function: FunctionCall {
                        name: "exec_command".to_string(),
                        arguments: "{}".to_string(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            },
            Message {
                role: "tool".to_string(),
                tool_call_id: Some("c1".to_string()),
                content: MessageContent::Text("ok".to_string()),
                ..Default::default()
            },
            Message {
                role: "developer".to_string(),
                content: MessageContent::Text(NOTICE_A.to_string()),
                ..Default::default()
            },
            Message {
                role: "developer".to_string(),
                content: MessageContent::Text(NOTICE_B.to_string()),
                ..Default::default()
            },
        ],
        ..Default::default()
    });
    let system_instruction = converted["systemInstruction"]["parts"][0]["text"]
        .as_str()
        .expect("system instruction text");
    assert_eq!(system_instruction, "base");
    assert!(!system_instruction.contains("<command_sessions>"));
    assert!(!system_instruction.contains("<current_time_reminder>"));
    let contents = converted["contents"].as_array().unwrap();
    let roles: Vec<&str> = contents
        .iter()
        .filter_map(|content| content["role"].as_str())
        .collect();
    assert_eq!(roles, vec!["user", "model", "user", "user", "user"]);
    assert!(contents[1]["parts"][0].get("functionCall").is_some());
    assert!(contents[2]["parts"][0].get("functionResponse").is_some());
    assert_eq!(
        contents[3],
        json!({"role": "user", "parts": [{"text": NOTICE_A}]})
    );
    assert_eq!(
        contents[4],
        json!({"role": "user", "parts": [{"text": NOTICE_B}]})
    );
}

#[test]
fn openai_responses_instruction_parts_convert_to_system_text() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "gpt-5.1-codex-mini",
            "instructions": [
                {"type": "text", "text": "Instruction A"},
                {"type": "text", "text": "Instruction B"}
            ],
            "input": "hello"
        }),
    )
    .unwrap();

    assert_eq!(converted["messages"][0]["role"], "system");
    assert_eq!(
        converted["messages"][0]["content"],
        "Instruction A\n\nInstruction B"
    );
    assert_eq!(converted["messages"][1]["role"], "user");
}

#[test]
fn anthropic_string_tool_choice_any_maps_to_openai_required() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "gpt-5",
            "max_tokens": 100,
            "tool_choice": "any",
            "tools": [{
                "name": "read_file",
                "description": "Read a file",
                "input_schema": {"type": "object"}
            }],
            "messages": [{"role": "user", "content": "use tool"}]
        }),
    )
    .unwrap();

    assert_eq!(converted["tool_choice"], "required");
}

#[test]
fn allowed_tools_tool_choice_keeps_subset_across_openai_routes() {
    // The model may only call the caller's permitted subset; dropping it (or
    // emitting an empty function name) would silently lift the restriction.
    let responses = json!({
        "model": "gpt-5",
        "input": "hi",
        "tool_choice": {
            "type": "allowed_tools",
            "mode": "required",
            "tools": [
                {"type": "function", "name": "tool_a"},
                {"type": "mcp", "server_label": "local"}
            ]
        },
        "tools": [{
            "type": "function",
            "name": "tool_a",
            "parameters": {"type": "object"}
        }]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        responses.clone(),
    )
    .unwrap();
    assert_eq!(
        chat["tool_choice"],
        json!({
            "type": "allowed_tools",
            "allowed_tools": {
                "mode": "required",
                "tools": [
                    {"type": "function", "function": {"name": "tool_a"}},
                    {"type": "mcp", "server_label": "local"}
                ]
            }
        })
    );

    let responses_again = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat,
    )
    .unwrap();
    assert_eq!(
        responses_again["tool_choice"],
        json!({
            "type": "allowed_tools",
            "mode": "required",
            "tools": [
                {"type": "function", "name": "tool_a"},
                {"type": "mcp", "server_label": "local"}
            ]
        })
    );

    // Anthropic/Gemini cannot express the subset, so only the mode survives.
    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        responses.clone(),
    )
    .unwrap();
    assert_eq!(anthropic["tool_choice"], json!({"type": "any"}));

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        responses,
    )
    .unwrap();
    assert_eq!(gemini["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
    // Gemini pins the permitted subset when the mode is ANY.
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
        json!(["tool_a"])
    );

    // Chat's nested selector shape is pinned too.
    let chat_required = json!({
        "model": "gpt-5",
        "messages": [{"role": "user", "content": "hi"}],
        "tool_choice": {
            "type": "allowed_tools",
            "allowed_tools": {
                "mode": "required",
                "tools": [
                    {"type": "function", "function": {"name": "tool_a"}},
                    {"type": "mcp", "server_label": "local"}
                ]
            }
        },
        "tools": [{
            "type": "function",
            "function": {"name": "tool_a", "parameters": {"type": "object"}}
        }]
    });
    let gemini_required = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        chat_required,
    )
    .unwrap();
    assert_eq!(
        gemini_required["toolConfig"]["functionCallingConfig"]["mode"],
        "ANY"
    );
    assert_eq!(
        gemini_required["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"],
        json!(["tool_a"])
    );

    // AUTO keeps the mode but cannot name functions.
    let chat_auto = json!({
        "model": "gpt-5",
        "messages": [{"role": "user", "content": "hi"}],
        "tool_choice": {
            "type": "allowed_tools",
            "allowed_tools": {
                "mode": "auto",
                "tools": [{"type": "function", "function": {"name": "tool_a"}}]
            }
        },
        "tools": [{
            "type": "function",
            "function": {"name": "tool_a", "parameters": {"type": "object"}}
        }]
    });
    let gemini_auto = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        chat_auto,
    )
    .unwrap();
    assert_eq!(
        gemini_auto["toolConfig"]["functionCallingConfig"]["mode"],
        "AUTO"
    );
    assert!(gemini_auto["toolConfig"]["functionCallingConfig"]
        .get("allowedFunctionNames")
        .is_none());
}

#[test]
fn anthropic_tools_without_strict_omit_strict_for_openai_targets() {
    let source = json!({
        "model": "gpt-5",
        "messages": [{"role": "user", "content": "use tool"}],
        "tools": [{
            "name": "read_file",
            "description": "Read a file",
            "input_schema": {
                "type": "object",
                "properties": {"path": {"type": "string"}}
            }
        }]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    assert!(chat["tools"][0]["function"].get("strict").is_none());

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        source,
    )
    .unwrap();
    // Responses defaults omitted `strict` to true and rejects optional schema fields;
    // Anthropic tools without an explicit `strict` must send `"strict": false` (cc-switch 02759c67).
    assert_eq!(responses["tools"][0].get("strict"), Some(&json!(false)));
}

#[test]
fn responses_error_to_anthropic_preserves_detail_message() {
    let converted = convert_error_response_body(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        br#"{"detail":"strict must be a boolean"}"#,
    );
    let value = serde_json::from_slice::<Value>(&converted).unwrap();

    assert_eq!(
        value.pointer("/error/message").and_then(Value::as_str),
        Some("strict must be a boolean")
    );
}

#[test]
fn openai_plural_errors_envelope_preserves_error_fields() {
    let converted = convert_error_response_body(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            br#"{"errors":{"message":"bad request","type":"invalid_request_error","param":"input","code":"bad_input"}}"#,
        );
    let value = serde_json::from_slice::<Value>(&converted).unwrap();

    assert_eq!(value["error"]["message"], "bad request");
    assert_eq!(value["error"]["type"], "invalid_request_error");
    assert_eq!(value["error"]["param"], "input");
    assert_eq!(value["error"]["code"], "bad_input");
}

#[test]
fn openai_error_to_gemini_uses_gemini_error_shape() {
    let converted = convert_error_response_body(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            br#"{"error":{"message":"rate limited","type":"rate_limit_error","code":"rate_limit_exceeded"}}"#,
        );
    let value = serde_json::from_slice::<Value>(&converted).unwrap();

    assert_eq!(value["error"]["message"], "rate limited");
    assert_eq!(value["error"]["code"], 429);
    assert_eq!(value["error"]["status"], "RESOURCE_EXHAUSTED");
    assert!(value["error"].get("type").is_none());
}

#[test]
fn gemini_error_to_openai_chat_uses_openai_error_shape() {
    let converted = convert_error_response_body(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        br#"{"error":{"code":403,"message":"blocked","status":"PERMISSION_DENIED"}}"#,
    );
    let value = serde_json::from_slice::<Value>(&converted).unwrap();

    assert_eq!(value["error"]["message"], "blocked");
    assert_eq!(value["error"]["type"], "PERMISSION_DENIED");
    assert_eq!(value["error"]["code"], 403);
    assert_eq!(value["error"]["param"], Value::Null);
}

#[test]
fn openai_response_format_maps_to_responses_and_gemini() {
    let source = json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "return json"}],
        "frequency_penalty": 0.4,
        "presence_penalty": 0.5,
        "seed": 42,
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": "answer",
                "schema": {
                    "type": "object",
                    "properties": {"ok": {"type": "boolean"}},
                    "required": ["ok"]
                },
                "strict": true
            }
        }
    });

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    assert_eq!(responses["text"]["format"]["type"], "json_schema");
    assert_eq!(responses["text"]["format"]["name"], "answer");
    assert_eq!(
        responses["text"]["format"]["schema"]["properties"]["ok"]["type"],
        "boolean"
    );
    assert_eq!(responses["text"]["format"]["strict"], true);

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(
        gemini["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(
        gemini["generationConfig"]["responseJsonSchema"]["properties"]["ok"]["type"],
        "boolean"
    );
    assert!(gemini["generationConfig"].get("responseSchema").is_none());
    assert_eq!(gemini["generationConfig"]["frequencyPenalty"], 0.4);
    assert_eq!(gemini["generationConfig"]["presencePenalty"], 0.5);
    assert_eq!(gemini["generationConfig"]["seed"], 42);
}

#[test]
fn openai_request_pass_through_fields_convert_to_responses() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5.1-codex-mini",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {"type": "object"}
                }
            }],
            "parallel_tool_calls": false,
            "reasoning_effort": "high",
            "frequency_penalty": 0.1,
            "presence_penalty": 0.2,
            "service_tier": "default",
            "top_logprobs": 3,
            "user": "user-1",
            "prompt_cache_key": "cache-1",
            "metadata": {"session_id": "s1"},
            "verbosity": "medium"
        }),
    )
    .unwrap();

    assert_eq!(converted["parallel_tool_calls"], false);
    assert_eq!(converted["reasoning"]["effort"], "high");
    assert_eq!(converted["frequency_penalty"], 0.1);
    assert_eq!(converted["presence_penalty"], 0.2);
    assert_eq!(converted["service_tier"], "default");
    assert_eq!(converted["top_logprobs"], 3);
    assert_eq!(converted["user"], "user-1");
    assert_eq!(converted["prompt_cache_key"], "cache-1");
    assert_eq!(converted["metadata"]["session_id"], "s1");
    assert_eq!(converted["text"]["verbosity"], "medium");
}

#[test]
fn chat_to_responses_extracts_include_without_leaking_extra_body() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5.1-codex-mini",
            "messages": [{"role": "user", "content": "hi"}],
            "extra_body": {
                "include": ["reasoning.encrypted_content"],
                "max_tool_calls": 4,
                "prompt_cache_retention": "24h",
                "truncation": "auto",
                "unsupported_chat_extension": true
            }
        }),
    )
    .unwrap();

    assert_eq!(converted["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(converted["max_tool_calls"], 4);
    assert_eq!(converted["prompt_cache_retention"], "24h");
    assert_eq!(converted["truncation"], "auto");
    assert!(converted.get("extra_body").is_none());
}

#[test]
fn chat_to_responses_normalizes_function_tool_schema_for_strict_mode() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5.1-codex-mini",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "lookup",
                    "description": "Lookup data",
                    "strict": true,
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "city": {"type": "string"},
                            "unit": {"type": "string"}
                        },
                        "required": ["city"]
                    }
                }
            }, {
                "type": "function",
                "function": {
                    "name": "ping",
                    "description": "Ping",
                    "parameters": {"type": "object"}
                }
            }]
        }),
    )
    .unwrap();

    assert_eq!(
        converted["tools"][0]["parameters"]["additionalProperties"],
        false
    );
    assert_eq!(
        converted["tools"][0]["parameters"]["required"],
        json!(["city", "unit"])
    );
    assert_eq!(converted["tools"][1]["parameters"]["properties"], json!({}));
}

#[test]
fn responses_request_pass_through_fields_convert_to_chat() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "gpt-5.1-codex-mini",
            "input": "hi",
            "tools": [{
                "type": "function",
                "name": "read_file",
                "description": "Read a file",
                "parameters": {"type": "object"}
            }],
            "parallel_tool_calls": true,
            "reasoning": {"effort": "medium"},
            "frequency_penalty": 0.3,
            "presence_penalty": 0.4,
            "service_tier": "auto",
            "top_logprobs": 2,
            "user": "user-2",
            "prompt_cache_key": "cache-2",
            "metadata": {"session_id": "s2"},
            "text": {
                "verbosity": "low",
                "format": {"type": "json_object"}
            }
        }),
    )
    .unwrap();

    assert_eq!(converted["parallel_tool_calls"], true);
    assert_eq!(converted["reasoning_effort"], "medium");
    assert_eq!(converted["frequency_penalty"], 0.3);
    assert_eq!(converted["presence_penalty"], 0.4);
    assert_eq!(converted["service_tier"], "auto");
    assert_eq!(converted["top_logprobs"], 2);
    assert_eq!(converted["user"], "user-2");
    assert_eq!(converted["prompt_cache_key"], "cache-2");
    assert_eq!(converted["metadata"]["session_id"], "s2");
    assert_eq!(converted["verbosity"], "low");
    assert_eq!(converted["response_format"]["type"], "json_object");
}

#[test]
fn chat_message_name_refusal_and_annotations_roundtrip_through_llm() {
    let llm = chat_response_to_llm(json!({
        "id": "chat_1",
        "model": "gpt-4o",
        "citations": [
            "https://example.com/source-a",
            "https://example.com/source-b"
        ],
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "name": "assistant_alias",
                "content": "I cannot help with that.",
                "refusal": "policy refusal",
                "annotations": [{
                    "type": "url_citation",
                    "url_citation": {"url": "https://example.com", "title": "Example"}
                }]
            },
            "finish_reason": "stop"
        }]
    }));

    let converted = llm_response_to_chat(llm);
    let message = &converted["choices"][0]["message"];
    assert_eq!(message["name"], "assistant_alias");
    assert_eq!(message["refusal"], "policy refusal");
    assert_eq!(message["annotations"][0]["type"], "url_citation");
    assert_eq!(converted["citations"][0], "https://example.com/source-a");
    assert_eq!(converted["citations"][1], "https://example.com/source-b");
}

#[test]
fn gemini_prompt_feedback_block_reason_maps_to_refusal_non_stream() {
    // Non-stream path (gemini/convert.rs): a Gemini response carrying
    // promptFeedback.blockReason and no candidates must surface as a
    // refusal message with finish_reason=refusal.
    let llm = gemini_response_to_llm(json!({
        "responseId": "gem_block_1",
        "modelVersion": "gemini-2.5",
        "promptFeedback": {
            "blockReason": "SAFETY",
            "blockReasonMessage": "blocked by safety filters"
        }
    }));
    let content = match &llm.choices[0].message.content {
        MessageContent::Text(text) => text.clone(),
        _ => String::new(),
    };
    assert!(
        content.contains("Request blocked by Gemini safety filters: SAFETY"),
        "blockReason should surface as refusal text, got: {content}"
    );
    assert_eq!(llm.choices[0].finish_reason.as_deref(), Some("refusal"));
}

#[test]
fn gemini_block_reason_stream_to_chat_emits_blocked_text_and_content_filter() {
    // Stream path (stream.rs): promptFeedback.blockReason -> TextDelta +
    // Finish(refusal). Routed to Chat, the refusal finish must map to
    // content_filter (stream.rs refusal => content_filter).
    let sse = "data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\",\"blockReasonMessage\":\"blocked\"},\"candidates\":[]}\n\n";
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        sse.to_string(),
    );
    assert!(
        output.contains("[blocked:SAFETY]"),
        "blockReason should emit a [blocked:...] text delta"
    );
    let finish = sse_data_values(&output)
        .into_iter()
        .find(|value| value["choices"][0]["finish_reason"] == "content_filter")
        .expect("refusal finish should map to content_filter for Chat target");
    assert!(finish["choices"][0]["finish_reason"] == "content_filter");
}

#[test]
fn chat_refusal_finish_stream_to_gemini_maps_to_safety() {
    // Stream LLM->Gemini: a Chat source with finish_reason=refusal produces a
    // unified refusal finish, which the Gemini outbound must map to SAFETY
    // (stream.rs refusal => SAFETY).
    let sse = "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":\"refusal\"}]}\n\ndata: [DONE]\n\n";
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        sse.to_string(),
    );
    assert!(
        output.contains("\"finishReason\":\"SAFETY\""),
        "Chat refusal finish should map to SAFETY finishReason for Gemini target"
    );
}

#[test]
fn refusal_finish_maps_to_gemini_safety_non_stream() {
    // Non-stream LLM->Gemini (gemini/convert.rs openai_finish_to_gemini_finish):
    // a refusal finish_reason must map to SAFETY.
    let llm = gemini_response_to_llm(json!({
        "responseId": "gem_block_2",
        "modelVersion": "gemini-2.5",
        "promptFeedback": {"blockReason": "SAFETY"}
    }));
    assert_eq!(llm.choices[0].finish_reason.as_deref(), Some("refusal"));
    let gemini = llm_response_to_gemini(llm);
    assert_eq!(gemini["candidates"][0]["finishReason"], "SAFETY");
}

#[test]
fn chat_outbound_normalizes_developer_role_to_system() {
    // Codex (Responses) carries developer instructions as `developer` messages.
    // Third-party OpenAI-compatible chat upstreams only accept `system`, so the
    // chat outbound must normalize `developer` -> `system`. Match is case-insensitive
    // so `Developer` / `DEVELOPER` are also normalized.
    let request = crate::coding::proxy_gateway::transformer::llm::Request {
        model: "kimi-k2".to_string(),
        messages: vec![
            Message {
                role: "developer".to_string(),
                content: MessageContent::Text("developer instructions".to_string()),
                ..Default::default()
            },
            Message {
                role: "Developer".to_string(),
                content: MessageContent::Text("uppercased developer".to_string()),
                ..Default::default()
            },
            Message {
                role: "user".to_string(),
                content: MessageContent::Text("hi".to_string()),
                ..Default::default()
            },
        ],
        request_type: Some(RequestType::Chat),
        api_format: Some(ApiFormat::OpenAiChatCompletions),
        ..Default::default()
    };
    let converted = OpenAiChatOutbound.request_from_llm(request).unwrap();
    let messages = converted["messages"].as_array().unwrap();
    assert_eq!(messages[0]["role"], "system");
    assert_eq!(
        messages[0]["content"],
        "developer instructions\n\nuppercased developer"
    );
    assert_eq!(messages[1]["role"], "user");
    assert_eq!(messages.len(), 2);
}

#[test]
fn reference_tool_result_name_is_preserved_for_gemini_function_response() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 100,
            "messages": [
                {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "call_weather",
                        "name": "get_weather",
                        "input": {"location": "Tokyo"}
                    }]
                },
                {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_weather",
                        "content": "sunny"
                    }]
                }
            ]
        }),
    )
    .unwrap();

    assert_eq!(
        converted["contents"][0]["parts"][0]["functionCall"]["name"],
        "get_weather"
    );
    assert_eq!(
        converted["contents"][1]["parts"][0]["functionResponse"]["id"],
        "call_weather"
    );
    assert_eq!(
        converted["contents"][1]["parts"][0]["functionResponse"]["name"],
        "get_weather"
    );
    assert_eq!(
        converted["contents"][1]["parts"][0]["functionResponse"]["response"]["result"],
        "sunny"
    );
}

#[test]
fn gemini_function_response_preserves_json_object_tool_result() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-pro",
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_weather",
                        "type": "function",
                        "function": {
                            "name": "get_weather",
                            "arguments": "{\"location\":\"Tokyo\"}"
                        }
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "call_weather",
                    "content": "{\"temperature\":24,\"condition\":\"sunny\"}"
                }
            ]
        }),
    )
    .unwrap();

    assert_eq!(
        converted["contents"][1]["parts"][0]["functionResponse"]["response"],
        json!({"temperature": 24, "condition": "sunny"})
    );
}

#[test]
fn reference_openai_reasoning_fields_convert_to_reasoning_targets() {
    let source = json!({
        "model": "deepseek-reasoner",
        "messages": [{
            "role": "assistant",
            "reasoning": "I should inspect the inputs.",
            "content": "Done."
        }]
    });

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        source.clone(),
    )
    .unwrap();
    // `deepseek-reasoner` is not a Claude model: its `/anthropic`
    // compatibility endpoint accepts unsigned thinking history, so the
    // reasoning is replayed as a plain thinking block.
    assert_eq!(anthropic["messages"][0]["role"], "user");
    let blocks = anthropic["messages"][1]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "thinking");
    assert_eq!(blocks[0]["thinking"], "I should inspect the inputs.");
    assert!(blocks[0].get("signature").is_none());
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks[1]["text"], "Done.");

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    assert_eq!(responses["input"][0]["type"], "reasoning");
    assert_eq!(
        responses["input"][0]["summary"][0]["text"],
        "I should inspect the inputs."
    );
    assert_eq!(responses["input"][1]["content"][0]["text"], "Done.");

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(gemini["contents"][0]["parts"][0]["thought"], true);
    assert_eq!(
        gemini["contents"][0]["parts"][0]["text"],
        "I should inspect the inputs."
    );
}

#[test]
fn reference_responses_request_semantics_convert_exactly() {
    let source = json!({
        "model": "gpt-4o",
        "instructions": "You are a helpful assistant.",
        "input": "Hello!",
        "temperature": 0.7,
        "top_p": 0.9,
        "max_output_tokens": 1000,
        "stop": ["END"],
        "tool_choice": {
            "type": "function",
            "name": "get_weather"
        },
        "tools": [{
            "type": "function",
            "name": "get_weather",
            "description": "Get weather information",
            "parameters": {
                "type": "object",
                "properties": {"location": {"type": "string"}}
            },
            "strict": true
        }]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    assert_eq!(chat["messages"][0]["role"], "system");
    assert_eq!(chat["messages"][1]["role"], "user");
    assert_eq!(chat["max_tokens"], 1000);
    assert_eq!(chat["temperature"], 0.7);
    assert_eq!(chat["top_p"], 0.9);
    assert_eq!(chat["stop"], json!(["END"]));
    assert_eq!(chat["tool_choice"]["function"]["name"], "get_weather");
    assert_eq!(chat["tools"][0]["function"]["strict"], true);

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        source.clone(),
    )
    .unwrap();
    assert_eq!(anthropic["system"], "You are a helpful assistant.");
    assert_eq!(anthropic["messages"][0]["content"][0]["text"], "Hello!");
    assert_eq!(anthropic["max_tokens"], 1000);
    assert_eq!(anthropic["stop_sequences"], json!(["END"]));
    assert_eq!(anthropic["tool_choice"]["type"], "tool");
    assert_eq!(anthropic["tool_choice"]["name"], "get_weather");

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(
        gemini["systemInstruction"]["parts"][0]["text"],
        "You are a helpful assistant."
    );
    assert_eq!(gemini["generationConfig"]["maxOutputTokens"], 1000);
    assert_eq!(gemini["generationConfig"]["stopSequences"], json!(["END"]));
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"][0],
        "get_weather"
    );
}

#[test]
fn responses_type_only_tool_choice_survives_to_responses_and_gemini() {
    let source = json!({
        "model": "gpt-4o",
        "input": "hi",
        "tool_choice": {"type": "image_generation"}
    });

    // Responses -> Responses: type-only round-trips cleanly via the IR
    // (no longer relies on the raw-preservation path).
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    assert_eq!(
        responses["tool_choice"],
        json!({"type": "image_generation"})
    );

    // Responses -> Gemini: a type-only choice must not emit an empty
    // allowedFunctionNames entry; it degrades to mode ANY.
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    assert_eq!(gemini["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
    assert!(gemini
        .pointer("/toolConfig/functionCallingConfig/allowedFunctionNames")
        .is_none());
}

#[test]
fn reference_gemini_thought_text_converts_to_reasoning() {
    let source = json!({
        "model": "gemini-2.5-pro",
        "contents": [{
            "role": "model",
            "parts": [
                {"text": "Plan first.", "thought": true},
                {"text": "Final answer."}
            ]
        }],
        "generationConfig": {
            "stopSequences": ["END"],
            "presencePenalty": 0.6,
            "frequencyPenalty": 0.7,
            "seed": 43
        },
        "toolConfig": {
            "functionCallingConfig": {
                "mode": "ANY",
                "allowedFunctionNames": ["get_weather"]
            }
        }
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    assert_eq!(chat["messages"][0]["reasoning_content"], "Plan first.");
    assert_eq!(chat["messages"][0]["content"][0]["text"], "Final answer.");
    assert_eq!(chat["stop"], json!(["END"]));
    assert_eq!(chat["presence_penalty"], 0.6);
    assert_eq!(chat["frequency_penalty"], 0.7);
    assert_eq!(chat["seed"], 43);
    assert_eq!(chat["tool_choice"]["function"]["name"], "get_weather");

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::AnthropicMessages),
        source.clone(),
    )
    .unwrap();
    // gemini-2.5-pro is not a Claude model: its target relay accepts unsigned
    // thinking history, so the thought text survives as a plain thinking block.
    assert_eq!(anthropic["messages"][0]["role"], "user");
    let blocks = anthropic["messages"][1]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "thinking");
    assert_eq!(blocks[0]["thinking"], "Plan first.");
    assert!(blocks[0].get("signature").is_none());
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks[1]["text"], "Final answer.");

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
        source,
    )
    .unwrap();
    assert_eq!(responses["input"][0]["type"], "reasoning");
    assert_eq!(responses["input"][0]["summary"][0]["text"], "Plan first.");
    assert_eq!(responses["input"][1]["content"][0]["text"], "Final answer.");
}

#[test]
fn anthropic_thinking_signature_is_bridged_through_responses_encrypted_content() {
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-5-20250929",
            "content": [
                {
                    "type": "thinking",
                    "thinking": "Plan first.",
                    "signature": "anthropic-private-signature"
                },
                {"type": "text", "text": "Done."}
            ],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 5, "output_tokens": 3}
        }),
    )
    .unwrap();

    assert_eq!(converted["output"][0]["type"], "reasoning");
    assert_eq!(converted["output"][0]["summary"][0]["text"], "Plan first.");
    assert_eq!(
        converted["output"][0]["encrypted_content"],
        "ai-toolbox.sig.anthropic:anthropic-private-signature"
    );
    assert_eq!(converted["output"][1]["content"][0]["text"], "Done.");
}

#[test]
fn responses_encrypted_content_restores_the_anthropic_signature_on_the_next_turn() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 2048,
            "tools": [{
                "type": "function",
                "name": "lookup",
                "parameters": {
                    "type": "object",
                    "properties": {"query": {"type": "string"}}
                }
            }],
            "input": [
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "Plan first."}],
                    "encrypted_content": "ai-toolbox.sig.anthropic:anthropic-private-signature"
                },
                {
                    "type": "function_call",
                    "call_id": "call_lookup",
                    "name": "lookup",
                    "arguments": "{\"query\":\"x\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_lookup",
                    "output": "ok"
                }
            ]
        }),
    )
    .unwrap();

    // The assistant turn opened by the reasoning item is user-first once the
    // synthetic continuation turn is inserted.
    assert_eq!(converted["messages"][0]["role"], "user");
    assert_eq!(converted["messages"][1]["role"], "assistant");
    assert_eq!(converted["messages"][1]["content"][0]["type"], "thinking");
    assert_eq!(
        converted["messages"][1]["content"][0]["signature"],
        "anthropic-private-signature"
    );
    assert_eq!(
        converted["messages"][1]["content"][0]["thinking"],
        "Plan first."
    );
    assert_eq!(converted["messages"][1]["content"][1]["type"], "tool_use");
    assert_eq!(converted["messages"][2]["role"], "user");
    assert_eq!(
        converted["messages"][2]["content"][0]["tool_use_id"],
        "call_lookup"
    );
}

#[test]
fn anthropic_json_signature_and_redacted_thinking_roundtrip_to_anthropic() {
    let source = json!({
        "model": "claude-sonnet-4-5-20250929",
        "max_tokens": 1024,
        "messages": [{
            "role": "assistant",
            "content": [
                {
                    "type": "thinking",
                    "thinking": "Plan first.",
                    "signature": "EqQanthropic-request-signature"
                },
                {
                    "type": "redacted_thinking",
                    "data": "redacted-payload"
                },
                {"type": "text", "text": "Done."}
            ]
        }]
    });

    let llm = anthropic_request_to_llm(source);
    let roundtrip = AnthropicOutbound.request_from_llm(llm).unwrap();

    assert_eq!(roundtrip["messages"][0]["role"], "user");
    assert_eq!(
        roundtrip["messages"][1]["content"][0]["signature"],
        "EqQanthropic-request-signature"
    );
    assert_eq!(
        roundtrip["messages"][1]["content"][1],
        json!({"type": "redacted_thinking", "data": "redacted-payload"})
    );
    assert_eq!(roundtrip["messages"][1]["content"][2]["text"], "Done.");
}

#[test]
fn foreign_reasoning_signatures_are_not_replayed_to_anthropic() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "start"}]
                },
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "foreign trace"}],
                    "encrypted_content": "ai-toolbox.sig.gemini:CgR0ZXN0"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "visible"}]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "next"}]
                }
            ]
        }),
    )
    .unwrap();

    let blocks: Vec<&Value> = converted["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .collect();
    assert!(
        blocks
            .iter()
            .all(|block| block["type"] != "thinking" && block["type"] != "redacted_thinking"),
        "foreign reasoning must not become an Anthropic thinking block: {converted}"
    );
    assert!(blocks
        .iter()
        .any(|block| block["type"] == "text" && block["text"] == "visible"));
}

#[test]
fn unsigned_reasoning_is_dropped_but_tool_pairing_survives() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "tools": [{
                "type": "function",
                "name": "lookup",
                "parameters": {"type": "object"}
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "start"}]
                },
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "unsigned trace"}],
                    "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
                },
                {
                    "type": "function_call",
                    "call_id": "call_lookup",
                    "name": "lookup",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_lookup",
                    "output": "ok"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "next"}]
                }
            ]
        }),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant turn");
    let types = assistant["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(types, ["tool_use"]);

    let tool_result = messages
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_result")
        .expect("paired tool_result");
    assert_eq!(tool_result["tool_use_id"], "call_lookup");
}

#[test]
fn unsigned_tool_history_disables_thinking_on_adaptive_models() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-opus-4-7",
            "max_output_tokens": 4096,
            "temperature": 0.5,
            "reasoning": {"effort": "high"},
            "tools": [{
                "type": "function",
                "name": "Read",
                "parameters": {"type": "object"}
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "read the file"}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_read",
                    "name": "Read",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_read",
                    "output": "ok"
                }
            ]
        }),
    )
    .unwrap();

    // The trailing tool turn has no signed thinking block, so thinking is
    // disabled instead of replaying an illegal unsigned tool turn.
    assert_eq!(converted["thinking"], json!({"type": "disabled"}));
    assert!(converted.get("output_config").is_none());
    assert_eq!(converted["temperature"], 0.5);
}

#[test]
fn unsigned_tool_history_keeps_thinking_on_models_that_accept_it() {
    for model in [
        "claude-opus-5-5",
        "claude-opus-5-5[1m]",
        "claude-sonnet-5-5",
        "claude-fable-5-2",
    ] {
        let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            json!({
                "model": model,
                "max_output_tokens": 4096,
                "reasoning": {"effort": "high"},
                "tools": [{
                    "type": "function",
                    "name": "Read",
                    "parameters": {"type": "object"}
                }],
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "read the file"}]
                    },
                    {
                        "type": "function_call",
                        "call_id": "call_read",
                        "name": "Read",
                        "arguments": "{}"
                    },
                    {
                        "type": "function_call_output",
                        "call_id": "call_read",
                        "output": "ok"
                    }
                ]
            }),
        )
        .unwrap();

        assert_eq!(converted["thinking"]["type"], "adaptive", "{model}");
        assert_eq!(converted["output_config"]["effort"], "high", "{model}");
    }
}

#[test]
fn unsigned_tool_history_fails_closed_when_thinking_cannot_be_disabled() {
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-fable-5",
            "max_output_tokens": 4096,
            "reasoning": {"effort": "high"},
            "tools": [{
                "type": "function",
                "name": "Read",
                "parameters": {"type": "object"}
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "read the file"}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_read",
                    "name": "Read",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_read",
                    "output": "ok"
                }
            ]
        }),
    )
    .unwrap_err();

    let message = error.to_string();
    assert!(message.contains("signed thinking block"), "{message}");
    assert!(message.contains("claude-fable-5"), "{message}");
}

#[test]
fn signed_tool_continuation_keeps_thinking_enabled() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-opus-4-7",
            "max_output_tokens": 4096,
            "reasoning": {"effort": "high"},
            "tools": [{
                "type": "function",
                "name": "Read",
                "parameters": {"type": "object"}
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "read the file"}]
                },
                {
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "plan"}],
                    "encrypted_content": "ai-toolbox.sig.anthropic:EqQabc"
                },
                {
                    "type": "function_call",
                    "call_id": "call_read",
                    "name": "Read",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_read",
                    "output": "ok"
                }
            ]
        }),
    )
    .unwrap();

    assert_eq!(converted["thinking"]["type"], "adaptive");
    let assistant = converted["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant turn");
    assert_eq!(assistant["content"][0]["type"], "thinking");
    assert_eq!(assistant["content"][0]["signature"], "EqQabc");
}

#[test]
fn fresh_user_turn_reenables_thinking_after_a_tool_round() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-opus-4-7",
            "max_output_tokens": 4096,
            "reasoning": {"effort": "high"},
            "tools": [{
                "type": "function",
                "name": "Read",
                "parameters": {"type": "object"}
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "read the file"}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_read",
                    "name": "Read",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_read",
                    "output": "ok"
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "done"}]
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "next question"}]
                }
            ]
        }),
    )
    .unwrap();

    assert_eq!(converted["thinking"]["type"], "adaptive");
}

#[test]
fn anthropic_tool_error_flag_survives_a_responses_round_trip() {
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 1024,
            "messages": [
                {
                    "role": "user",
                    "content": [{"type": "text", "text": "run it"}]
                },
                {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "toolu_err",
                        "name": "run",
                        "input": {}
                    }]
                },
                {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "toolu_err",
                        "is_error": true,
                        "content": "command failed"
                    }]
                }
            ]
        }),
    )
    .unwrap();

    let output = responses["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .unwrap()["output"]
        .as_array()
        .unwrap();
    assert_eq!(
        output[0],
        json!({"type": "input_text", "text": "[ai-toolbox:tool-result-error]"})
    );
    assert_eq!(output[1]["text"], "command failed");

    let mut replay_input = responses["input"].clone();
    replay_input.as_array_mut().unwrap().push(json!({
        "type": "message",
        "role": "user",
        "content": [{"type": "input_text", "text": "again"}]
    }));
    let back = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 1024,
            "tools": [{
                "type": "function",
                "name": "run",
                "parameters": {"type": "object"}
            }],
            "input": replay_input
        }),
    )
    .unwrap();

    let tool_result = back["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_result")
        .expect("replayed tool_result");
    assert_eq!(tool_result["is_error"], true);
    assert_eq!(tool_result["content"], "command failed");
}

#[test]
fn responses_history_with_an_orphan_tool_result_is_rejected() {
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "input": [{
                "type": "function_call_output",
                "call_id": "call_orphan",
                "output": "result without a call"
            }]
        }),
    )
    .unwrap_err();

    assert!(error
        .to_string()
        .contains("tool_result without a matching preceding tool_use"));
    assert!(error.to_string().contains("call_orphan"));
}

#[test]
fn responses_history_with_an_unpaired_tool_use_is_rejected() {
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "tools": [{
                "type": "function",
                "name": "lookup",
                "parameters": {"type": "object"}
            }],
            "input": [{
                "type": "function_call",
                "call_id": "call_unanswered",
                "name": "lookup",
                "arguments": "{}"
            }]
        }),
    )
    .unwrap_err();

    assert!(error.to_string().contains("tool_use/tool_result mismatch"));
    assert!(error.to_string().contains("call_unanswered"));
}

#[test]
fn responses_history_with_only_empty_text_is_rejected() {
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "   "}]
            }]
        }),
    )
    .unwrap_err();

    assert!(error.to_string().contains("no non-empty messages"));
}

fn anthropic_text_blocks(converted: &Value) -> Vec<String> {
    converted["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

fn anthropic_block_ids(message: &Value, block_type: &str, id_field: &str) -> Vec<String> {
    message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some(block_type))
        .filter_map(|block| block.get(id_field).and_then(Value::as_str))
        .map(ToString::to_string)
        .collect()
}

#[test]
fn responses_agent_context_items_become_untrusted_user_text() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "input": [
                {"type": "function_call_output", "namespace": "agent", "name": "goal_objective", "output": "ship it 你好 🌏"},
                {"type": "function_call_output", "namespace": "agent", "name": "proposed_plan", "output": "step 1\nstep 2"},
                {"type": "function_call_output", "namespace": "agent", "name": "thread_hint", "output": "\n  hint  \n"},
                {"type": "function_call_output", "namespace": "agent", "name": "unknown_context", "output": {"key": ["value", 1]}},
                {"type": "function_call_output", "namespace": "agent", "output": "no name"},
                {"type": "function_call_output", "namespace": "agent", "name": 42, "output": "non-string name"},
                {"type": "function_call_output", "namespace": "agent", "name": "empty_call_id", "call_id": "", "output": "empty id"},
                {"type": "function_call_output", "namespace": "agent", "name": "null_call_id", "call_id": null, "output": "null id"}
            ]
        }),
    )
    .unwrap();

    let texts = anthropic_text_blocks(&converted);
    assert_eq!(texts.len(), 8, "{converted}");
    assert!(texts[0].starts_with("[untrusted agent context: not a tool result]"));
    assert!(texts[0].contains("namespace: agent"));
    assert!(texts[0].contains("name: \"goal_objective\""));
    assert!(texts[0].contains("content-format: text"));
    assert!(texts[0].ends_with("ship it 你好 🌏"));
    assert!(texts[1].contains("name: \"proposed_plan\""));
    assert!(texts[1].ends_with("step 1\nstep 2"));
    assert!(texts[2].contains("name: \"thread_hint\""));
    assert!(texts[2].contains("\n\n\n  hint  \n"));
    assert!(texts[3].contains("name: \"unknown_context\""));
    assert!(texts[3].contains("content-format: json (serialized text; not native multimodal)"));
    assert!(texts[3].ends_with(r#"{"key":["value",1]}"#));
    assert!(texts[4].contains("name: <unnamed>"));
    assert!(texts[4].ends_with("no name"));
    assert!(texts[5].contains("name: <unnamed>"));
    assert!(texts[5].ends_with("non-string name"));
    assert!(texts[6].contains("name: \"empty_call_id\""));
    assert!(texts[6].ends_with("empty id"));
    assert!(texts[7].contains("name: \"null_call_id\""));
    assert!(texts[7].ends_with("null id"));
    assert!(
        !converted.to_string().contains("\"tool_result\""),
        "context items must not become tool results: {converted}"
    );
    assert!(!converted
        .to_string()
        .contains("toolu_e3b0c44298fc1c149afbf4c8996fb924"));
}

#[test]
fn responses_agent_context_between_parallel_results_keeps_the_tool_batch() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "tools": [{"type": "function", "name": "lookup", "parameters": {"type": "object"}}],
            "input": [
                {"type": "function_call", "call_id": "call_a", "name": "lookup", "arguments": "{}"},
                {"type": "function_call", "call_id": "call_b", "name": "lookup", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_a", "output": "result a"},
                {"type": "function_call_output", "namespace": "agent", "name": "proposed_plan", "output": "part one"},
                {"type": "function_call_output", "call_id": "call_b", "output": "result b"},
                {"type": "function_call_output", "namespace": "agent", "name": "proposed_plan", "output": "part two"}
            ]
        }),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    let assistant_index = messages
        .iter()
        .position(|message| message["role"] == "assistant")
        .expect("assistant tool batch");
    assert_eq!(
        anthropic_block_ids(&messages[assistant_index], "tool_use", "id"),
        vec!["call_a".to_string(), "call_b".to_string()]
    );
    let result_message = &messages[assistant_index + 1];
    assert_eq!(result_message["role"], "user");
    assert_eq!(
        anthropic_block_ids(result_message, "tool_result", "tool_use_id"),
        vec!["call_a".to_string(), "call_b".to_string()]
    );
    // Adjacent user turns are merged into one; tool results stay first and the
    // agent-context text follows in its original order.
    let result_types = result_message["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        result_types,
        ["tool_result", "tool_result", "text", "text"],
        "{result_message}"
    );
    assert_eq!(messages.len(), assistant_index + 2, "{converted}");
    let later_texts = result_message["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(later_texts.len(), 2, "{converted}");
    assert!(later_texts[0].contains("name: \"proposed_plan\""));
    assert!(later_texts[0].ends_with("part one"));
    assert!(later_texts[1].contains("name: \"proposed_plan\""));
    assert!(later_texts[1].ends_with("part two"));
}

#[test]
fn responses_agent_output_with_a_real_call_id_remains_a_tool_result() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "tools": [{"type": "function", "name": "lookup", "parameters": {"type": "object"}}],
            "input": [
                {"type": "function_call", "call_id": "call_real", "name": "lookup", "arguments": "{}"},
                {"type": "function_call_output", "namespace": "agent", "call_id": "call_real", "name": "goal_objective", "output": "real result"}
            ]
        }),
    )
    .unwrap();

    let result = converted["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_result")
        .expect("real tool_result");
    assert_eq!(result["tool_use_id"], "call_real");
    assert_eq!(result["content"], "real result");
    assert!(!converted.to_string().contains("[untrusted agent context"));
}

#[test]
fn responses_codex_bootstrap_outputs_without_call_id_become_untrusted_user_text() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "input": [
                {"type": "function_call_output", "name": "create_thread", "output": "thread context"},
                {"type": "function_call_output", "name": "send_message_to_thread", "output": "message context"},
                {"type": "function_call_output", "name": "automation_update", "output": "automation context"},
                {"type": "function_call_output", "name": "goal_objective", "output": "ship it"},
                {"type": "function_call_output", "name": "codex_apps_open_page", "output": "page context"},
                {"type": "function_call_output", "name": "goal_objective", "namespace": null, "output": "null namespace"},
                {"type": "function_call_output", "name": "create_thread", "namespace": "", "output": "empty namespace"}
            ]
        }),
    )
    .unwrap();

    let texts = anthropic_text_blocks(&converted);
    assert_eq!(texts.len(), 7, "{converted}");
    for text in &texts {
        assert!(
            text.starts_with("[untrusted agent context: not a tool result]"),
            "{text}"
        );
        assert!(text.contains("namespace: <none>"), "{text}");
    }
    assert!(texts[0].contains("name: \"create_thread\""));
    assert!(texts[0].ends_with("thread context"));
    assert!(texts[1].contains("name: \"send_message_to_thread\""));
    assert!(texts[2].contains("name: \"automation_update\""));
    assert!(texts[3].contains("name: \"goal_objective\""));
    assert!(texts[3].ends_with("ship it"));
    assert!(texts[4].contains("name: \"codex_apps_open_page\""));
    assert!(texts[5].ends_with("null namespace"));
    assert!(texts[6].ends_with("empty namespace"));
    assert!(
        !converted.to_string().contains("\"tool_result\""),
        "bootstrap outputs must not become tool results: {converted}"
    );
}

#[test]
fn responses_codex_bootstrap_output_with_a_real_call_id_stays_a_tool_result() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "tools": [{"type": "function", "name": "create_thread", "parameters": {"type": "object"}}],
            "input": [
                {"type": "function_call", "call_id": "call_1", "name": "create_thread", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_1", "name": "create_thread", "output": "real result"}
            ]
        }),
    )
    .unwrap();

    let result = converted["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_result")
        .expect("real tool_result");
    assert_eq!(result["tool_use_id"], "call_1");
    assert_eq!(result["content"], "real result");
    assert!(!converted.to_string().contains("[untrusted agent context"));
}

#[test]
fn responses_agent_output_with_an_invalid_call_id_is_not_context() {
    for call_id in [json!(123), json!("   ")] {
        let error = convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            json!({
                "model": "claude-sonnet-4-5-20250929",
                "max_output_tokens": 1024,
                "input": [{
                    "type": "function_call_output",
                    "namespace": "agent",
                    "name": "goal_objective",
                    "call_id": call_id.clone(),
                    "output": "still a tool result"
                }]
            }),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tool_result without a matching preceding tool_use"),
            "{call_id}: {error}"
        );
        assert!(error.to_string().contains("toolu_"), "{call_id}: {error}");
    }
}

#[test]
fn responses_orphan_output_outside_the_agent_namespace_is_still_rejected() {
    for item in [
        json!({"type": "function_call_output", "namespace": "other", "name": "goal_objective", "output": "wrong namespace"}),
        json!({"type": "function_call_output", "namespace": "custom", "name": "create_thread", "output": "custom namespace"}),
        json!({"type": "function_call_output", "name": "exec_command", "output": "unknown bootstrap name"}),
    ] {
        let error = convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            json!({
                "model": "claude-sonnet-4-5-20250929",
                "max_output_tokens": 1024,
                "input": [item]
            }),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tool_result without a matching preceding tool_use"),
            "{error}"
        );
    }
}

#[test]
fn responses_agent_context_does_not_satisfy_a_missing_tool_result() {
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "tools": [{"type": "function", "name": "lookup", "parameters": {"type": "object"}}],
            "input": [
                {"type": "function_call", "call_id": "call_a", "name": "lookup", "arguments": "{}"},
                {"type": "function_call_output", "namespace": "agent", "name": "goal_objective", "output": "context only"}
            ]
        }),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("tool_use/tool_result mismatch"),
        "{error}"
    );
    assert!(error.to_string().contains("call_a"), "{error}");
}

#[test]
fn responses_agent_context_is_untouched_for_identity_routes() {
    let body = json!({
        "model": "gpt-5.2",
        "input": [{
            "type": "function_call_output",
            "namespace": "agent",
            "name": "goal_objective",
            "output": "keep verbatim"
        }]
    });
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
        body.clone(),
    )
    .unwrap();
    assert_eq!(converted, body);
}

#[test]
fn responses_history_starting_with_an_assistant_gets_a_synthetic_user_turn() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_output_tokens": 1024,
            "input": [{
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "earlier answer"}]
            }]
        }),
    )
    .unwrap();

    assert_eq!(converted["messages"][0]["role"], "user");
    assert_eq!(
        converted["messages"][0]["content"][0]["text"],
        "(continuing the conversation)"
    );
    assert_eq!(converted["messages"][1]["role"], "assistant");
    assert_eq!(
        converted["messages"][1]["content"][0]["text"],
        "earlier answer"
    );
}

#[test]
fn anthropic_response_signature_roundtrips_and_does_not_leak_to_gemini() {
    let source = json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5-20250929",
        "content": [
            {
                "type": "thinking",
                "thinking": "Plan first.",
                "signature": "EqQanthropic-response-signature"
            },
            {"type": "text", "text": "Done."}
        ],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 5, "output_tokens": 3}
    });

    let llm = AnthropicOutbound.response_to_llm(source.clone()).unwrap();
    let roundtrip = AnthropicInbound.response_from_llm(llm).unwrap();
    assert_eq!(
        roundtrip["content"][0]["signature"],
        "EqQanthropic-response-signature"
    );

    let gemini = convert_response_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    let thought_part = gemini["candidates"][0]["content"]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part.get("thought").and_then(Value::as_bool) == Some(true))
        .expect("Gemini thought part");
    assert_ne!(
        thought_part["thoughtSignature"],
        "EqQanthropic-response-signature"
    );
    assert_eq!(
        thought_part["thoughtSignature"],
        DEFAULT_GEMINI_THOUGHT_SIGNATURE
    );
}

#[test]
fn responses_json_encrypted_content_roundtrips_and_preserves_include() {
    let source = json!({
        "model": "gpt-5.2",
        "include": ["file_search_call.results", "reasoning.encrypted_content"],
        "max_tool_calls": 7,
        "prompt_cache_retention": "24h",
        "truncation": "auto",
        "input": [{
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": "Need a tool."}],
            "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
        }]
    });

    let llm = responses_request_to_llm(source);
    let roundtrip = OpenAiResponsesOutbound.request_from_llm(llm).unwrap();

    assert_eq!(
        roundtrip["input"][0]["encrypted_content"],
        OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    );
    assert_eq!(
        roundtrip["include"],
        json!(["file_search_call.results", "reasoning.encrypted_content"])
    );
    assert_eq!(roundtrip["max_tool_calls"], 7);
    assert_eq!(roundtrip["prompt_cache_retention"], "24h");
    assert_eq!(roundtrip["truncation"], "auto");
}

#[test]
fn responses_json_encrypted_only_reasoning_is_preserved() {
    let source = json!({
        "model": "gpt-5.2",
        "input": [{
            "type": "reasoning",
            "summary": [],
            "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
        }]
    });

    let llm = responses_request_to_llm(source);
    assert!(llm.messages[0].reasoning_content.is_none());
    assert!(llm.messages[0].reasoning_signature.is_some());

    let roundtrip = OpenAiResponsesOutbound.request_from_llm(llm).unwrap();
    assert_eq!(roundtrip["input"][0]["type"], "reasoning");
    assert_eq!(roundtrip["input"][0]["summary"], json!([]));
    assert_eq!(
        roundtrip["input"][0]["encrypted_content"],
        OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    );
}

#[test]
fn responses_response_encrypted_content_roundtrips_and_does_not_leak() {
    let source = json!({
        "id": "resp_1",
        "object": "response",
        "model": "gpt-5.2",
        "status": "completed",
        "output": [{
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": "Plan."}],
            "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });

    let llm = OpenAiResponsesOutbound
        .response_to_llm(source.clone())
        .unwrap();
    let roundtrip = OpenAiResponsesInbound.response_from_llm(llm).unwrap();
    assert_eq!(
        roundtrip["output"][0]["encrypted_content"],
        OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    );

    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        source.clone(),
    )
    .unwrap();
    let anthropic_signature = anthropic["content"][0]["signature"]
        .as_str()
        .expect("OpenAI encrypted reasoning is carried by a versioned envelope");
    assert!(anthropic_signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_ne!(anthropic_signature, OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT);
    assert_eq!(
        decode_responses_reasoning_item(anthropic_signature),
        Some(json!({
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": "Plan."}],
            "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
        }))
    );

    let gemini = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    let thought_part = &gemini["candidates"][0]["content"]["parts"][0];
    assert_ne!(
        thought_part["thoughtSignature"],
        OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    );
    assert_eq!(
        thought_part["thoughtSignature"],
        DEFAULT_GEMINI_THOUGHT_SIGNATURE
    );
}

#[test]
fn gemini_json_thought_signature_roundtrips_for_thought_text() {
    let source = json!({
        "contents": [{
            "role": "model",
            "parts": [
                {
                    "text": "Plan.",
                    "thought": true,
                    "thoughtSignature": "thought-signature"
                },
                {"text": "Done."}
            ]
        }]
    });

    let llm = gemini_request_to_llm(source);
    let roundtrip = llm_request_to_gemini(llm);
    let parts = roundtrip["contents"][0]["parts"].as_array().unwrap();
    assert_eq!(parts[0]["thoughtSignature"], "thought-signature");
}

#[test]
fn gemini_json_function_call_signature_roundtrips_to_function_call_part() {
    let source = json!({
        "contents": [{
            "role": "model",
            "parts": [
                {
                    "functionCall": {
                        "id": "call_1",
                        "name": "lookup",
                        "args": {"city": "Paris"}
                    },
                    "thoughtSignature": "tool-signature"
                }
            ]
        }]
    });

    let llm = gemini_request_to_llm(source);
    let roundtrip = llm_request_to_gemini(llm);
    let parts = roundtrip["contents"][0]["parts"].as_array().unwrap();
    assert_eq!(
        parts
            .iter()
            .find(|part| part.get("functionCall").is_some())
            .unwrap()["thoughtSignature"],
        "tool-signature"
    );
}

#[test]
fn gemini_json_per_tool_signature_does_not_move_to_first_tool() {
    let source = json!({
        "contents": [{
            "role": "model",
            "parts": [
                {
                    "functionCall": {
                        "id": "call_1",
                        "name": "first",
                        "args": {"n": 1}
                    }
                },
                {
                    "functionCall": {
                        "id": "call_2",
                        "name": "second",
                        "args": {"n": 2}
                    },
                    "thoughtSignature": "second-tool-signature"
                }
            ]
        }]
    });

    let llm = gemini_request_to_llm(source);
    assert!(llm.messages[0].reasoning_signature.is_none());
    let roundtrip = llm_request_to_gemini(llm);
    let parts = roundtrip["contents"][0]["parts"].as_array().unwrap();
    assert!(parts[0].get("thoughtSignature").is_none());
    assert_eq!(parts[1]["thoughtSignature"], "second-tool-signature");
}

#[test]
fn gemini_json_default_signature_only_goes_to_first_unsigned_tool() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "model-a",
            "messages": [{
                "role": "assistant",
                "tool_calls": [
                    {
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "first", "arguments": "{\"n\":1}"}
                    },
                    {
                        "id": "call_2",
                        "type": "function",
                        "function": {"name": "second", "arguments": "{\"n\":2}"}
                    }
                ]
            }]
        }),
    )
    .unwrap();

    let parts = gemini["contents"][0]["parts"].as_array().unwrap();
    assert_eq!(
        parts[0]["thoughtSignature"],
        DEFAULT_GEMINI_THOUGHT_SIGNATURE
    );
    assert!(parts[1].get("thoughtSignature").is_none());
}

#[test]
fn gemini_json_non_gemini_signature_uses_default_not_raw_signature() {
    let openai_responses_signature = openai_responses_heuristic_signature();
    let message = Message {
        role: "assistant".to_string(),
        reasoning_signature: Some(openai_responses_signature.clone()),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            tool_type: TOOL_TYPE_FUNCTION.to_string(),
            function: FunctionCall {
                name: "lookup".to_string(),
                arguments: "{}".to_string(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };

    let gemini = llm_request_to_gemini(crate::coding::proxy_gateway::transformer::llm::Request {
        model: "model-a".to_string(),
        messages: vec![message],
        ..Default::default()
    });
    assert_eq!(
        gemini["contents"][0]["parts"][0]["thoughtSignature"],
        DEFAULT_GEMINI_THOUGHT_SIGNATURE
    );
    assert_ne!(
        gemini["contents"][0]["parts"][0]["thoughtSignature"],
        openai_responses_signature.as_str()
    );
}

#[test]
fn anthropic_mixed_tool_results_and_thinking_are_preserved() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        read_fixture_json("anthropic/anthropic-tool-result-mixed.request.json"),
    )
    .unwrap();
    let messages = converted["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .find(|message| {
            message["role"] == "assistant"
                && message["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| calls.len() == 2)
        })
        .expect("assistant message with two tool calls");
    assert_eq!(
        assistant["reasoning_content"],
        "I should gather weather data and the preferred unit before answering."
    );
    assert_eq!(
        assistant["content"][0]["text"],
        "Calling the weather and unit tools now."
    );

    let tool_messages = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(tool_messages.len(), 2);
    assert_eq!(tool_messages[0]["tool_call_id"], "call_weather");
    assert_eq!(tool_messages[0]["content"], "Weather: light rain, 18C.");
    assert_eq!(tool_messages[1]["tool_call_id"], "call_unit");
    assert_eq!(tool_messages[1]["content"], "Preferred unit: Fahrenheit.");
    assert!(messages.iter().any(|message| {
        message["role"] == "user"
            && message["content"]
                .as_array()
                .and_then(|parts| parts.first())
                .and_then(|part| part.get("text"))
                .and_then(Value::as_str)
                == Some("Please summarize the plan.")
    }));
}

#[test]
fn anthropic_tool_results_group_when_converting_back_to_anthropic() {
    let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            json!({
                "model": "claude-sonnet-4-5-20250929",
                "messages": [
                    {
                        "role": "assistant",
                        "tool_calls": [
                            {"id": "call_weather", "type": "function", "function": {"name": "get_weather", "arguments": "{\"location\":\"Tokyo\"}"}},
                            {"id": "call_unit", "type": "function", "function": {"name": "get_unit", "arguments": "{\"country\":\"JP\"}"}}
                        ]
                    },
                    {"role": "tool", "tool_call_id": "call_weather", "content": "sunny"},
                    {"role": "tool", "tool_call_id": "call_unit", "content": "celsius"}
                ]
            }),
        )
        .unwrap();
    let messages = converted["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(
        messages[0]["content"][0]["text"],
        "(continuing the conversation)"
    );
    assert_eq!(messages[1]["content"][0]["type"], "tool_use");
    assert_eq!(messages[1]["content"][1]["type"], "tool_use");
    assert_eq!(messages[2]["role"], "user");
    let tool_results = messages[2]["content"].as_array().unwrap();
    assert_eq!(tool_results.len(), 2);
    assert_eq!(tool_results[0]["type"], "tool_result");
    assert_eq!(tool_results[0]["tool_use_id"], "call_weather");
    assert_eq!(tool_results[1]["type"], "tool_result");
    assert_eq!(tool_results[1]["tool_use_id"], "call_unit");
}

#[test]
fn responses_custom_tool_request_and_output_roundtrip() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        read_fixture_json("openai_responses/custom_tool.request.json"),
    )
    .unwrap();
    let messages = chat["messages"].as_array().unwrap();
    let custom_call = &messages[2]["tool_calls"][0];
    assert_eq!(custom_call["type"], TOOL_TYPE_RESPONSES_CUSTOM_TOOL);
    assert_eq!(
        custom_call["response_custom_tool_call"]["name"],
        "apply_patch"
    );
    assert!(custom_call["response_custom_tool_call"]["input"]
        .as_str()
        .unwrap()
        .contains("*** Begin Patch"));
    assert_eq!(messages[3]["role"], "tool");
    assert_eq!(messages[3]["content"], "Patch applied successfully.");

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat,
    )
    .unwrap();
    assert_eq!(responses["tools"][0]["type"], "custom");
    assert!(responses["input"].as_array().unwrap().iter().any(|item| {
        item["type"] == "custom_tool_call"
            && item["name"] == "apply_patch"
            && item["input"].as_str().unwrap().contains("*** Begin Patch")
    }));
    let custom_tool_call = responses["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "custom_tool_call")
        .unwrap();
    assert_eq!(custom_tool_call["id"], "ctc_call_patch_001");
    assert_eq!(custom_tool_call["call_id"], "call_patch_001");
    assert!(responses["input"].as_array().unwrap().iter().any(|item| {
        item["type"] == "custom_tool_call_output" && item["output"] == "Patch applied successfully."
    }));
}

#[test]
fn responses_custom_tool_stream_converts_to_chat() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        read_reference_stream_fixture("openai_responses/custom_tool.stream.jsonl"),
    );
    assert!(output.contains(TOOL_TYPE_RESPONSES_CUSTOM_TOOL));
    assert!(output.contains("response_custom_tool_call"));
    assert!(output.contains("apply_patch"));
    assert!(output.contains("*** Begin Patch"));
    let values = sse_data_values(&output);
    let finish = values
        .iter()
        .find(|value| value["choices"][0]["finish_reason"] == "tool_calls")
        .expect("custom tool stream should finish as tool_calls");
    assert_eq!(finish["choices"][0]["delta"], json!({}));
}

#[test]
fn responses_stream_to_chat_rides_usage_on_finish_choice_and_renumbers_tool_indices() {
    let sse = r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_agent","model":"model-a"}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"hello","item_id":"msg_1","output_index":0,"content_index":0}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":1,"item":{"id":"item_1","type":"function_call","call_id":"call_1","name":"run_command"}}

event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_1","output_index":1,"delta":"{\"command\":\"ls\"}"}

event: response.output_item.added
data: {"type":"response.output_item.added","output_index":2,"item":{"id":"item_2","type":"function_call","call_id":"call_2","name":"update_focus"}}

event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_2","output_index":2,"delta":"{}"}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_agent","model":"model-a","status":"completed","service_tier":"priority","usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}

"#;
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        sse.to_string(),
    );
    assert!(output.ends_with("data: [DONE]\n\n"), "output={output}");
    let values = sse_data_values(&output);
    // Strict Chat clients (Antigravity's hub) reject any `choices: []` frame;
    // usage is metadata on the terminal choice instead.
    assert!(
        values.iter().all(|value| value["choices"]
            .as_array()
            .is_some_and(|choices| !choices.is_empty())),
        "every Chat chunk must carry a choice: {output}"
    );
    let mut tool_indices = Vec::new();
    for value in &values {
        if let Some(calls) = value
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            for call in calls {
                if let Some(index) = call.get("index").and_then(Value::as_u64) {
                    if !tool_indices.contains(&index) {
                        tool_indices.push(index);
                    }
                }
            }
        }
    }
    // The source uses Responses output_index 1 and 2 (the text item is 0);
    // Chat clients need 0 and 1.
    assert_eq!(tool_indices, vec![0, 1], "output={output}");
    let finish = values.last().expect("finish chunk");
    assert_eq!(finish["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(finish["usage"]["prompt_tokens"], 10);
    assert_eq!(finish["usage"]["completion_tokens"], 5);
    // `priority` is normalized to the canonical `fast` tier.
    assert_eq!(finish["service_tier"], "fast");
}

#[test]
fn responses_custom_tool_sparse_stream_surfaces_call_without_deltas() {
    // Sparse tool stream: only output_item.added + custom_tool_call_input.done,
    // no delta events in between. The added header must still surface the call
    // (id+name) and the done snapshot must flush the complete arguments, so a
    // non-streaming/dense-unaware client still receives the tool call.
    let sse = r#"event: response.output_item.added
data: {"type":"response.output_item.added","sequence_number":2,"output_index":0,"item":{"type":"custom_tool_call","status":"in_progress","call_id":"call_sparse_001","name":"apply_patch","input":""}}

event: response.custom_tool_call_input.done
data: {"type":"response.custom_tool_call_input.done","sequence_number":3,"item_id":"call_sparse_001","output_index":0,"input":"*** Begin Patch\n@@ def hello():\n-    print(\"Hello\")\n+    print(\"Hi\")\n*** End Patch\n"}

event: response.output_item.done
data: {"type":"response.output_item.done","sequence_number":4,"output_index":0,"item":{"type":"custom_tool_call","status":"completed","call_id":"call_sparse_001","name":"apply_patch","input":"*** Begin Patch\n@@ def hello():\n-    print(\"Hello\")\n+    print(\"Hi\")\n*** End Patch\n"}}

event: response.completed
data: {"type":"response.completed","sequence_number":5,"response":{"id":"resp_sparse","model":"gpt-5","status":"completed","output":[{"type":"custom_tool_call","status":"completed","call_id":"call_sparse_001","name":"apply_patch","input":"*** Begin Patch\n@@ def hello():\n-    print(\"Hello\")\n+    print(\"Hi\")\n*** End Patch\n"}],"usage":{"input_tokens":10,"output_tokens":5,"total_tokens":15}}}

"#;
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        sse.to_string(),
    );
    assert!(output.contains(TOOL_TYPE_RESPONSES_CUSTOM_TOOL));
    assert!(output.contains("response_custom_tool_call"));
    assert!(output.contains("apply_patch"));
    assert!(output.contains("call_sparse_001"));
    // Complete arguments must be flushed from the done snapshot even without deltas.
    assert!(output.contains("*** Begin Patch"));
    assert!(output.contains("*** End Patch"));
    let finish = sse_data_values(&output)
        .into_iter()
        .find(|value| value["choices"][0]["finish_reason"] == "tool_calls")
        .expect("sparse custom tool stream should finish as tool_calls");
    assert_eq!(finish["choices"][0]["delta"], json!({}));
}

#[test]
fn chat_custom_tool_stream_converts_to_responses_custom_events() {
    let sse = r#"data: {"id":"chatcmpl_custom","object":"chat.completion.chunk","created":1,"model":"gpt-5","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}

data: {"id":"chatcmpl_custom","object":"chat.completion.chunk","created":1,"model":"gpt-5","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_custom_001","type":"responses_custom_tool","function":{"name":""},"response_custom_tool_call":{"call_id":"call_custom_001","name":"apply_patch","input":"*** Begin Patch\n*** End Patch"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl_custom","object":"chat.completion.chunk","created":1,"model":"gpt-5","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        sse.to_string(),
    );
    let values = sse_data_values(&output);

    let added = values
        .iter()
        .find(|value| value["type"] == "response.output_item.added")
        .expect("custom tool item added");
    assert_eq!(added["item"]["type"], "custom_tool_call");
    assert_eq!(added["item"]["id"], "ctc_call_custom_001");
    assert_eq!(added["item"]["call_id"], "call_custom_001");
    assert_eq!(added["item"]["name"], "apply_patch");

    let delta = values
        .iter()
        .find(|value| value["type"] == "response.custom_tool_call_input.delta")
        .expect("custom tool input delta");
    assert_eq!(delta["item_id"], "ctc_call_custom_001");
    assert_eq!(delta["output_index"], added["output_index"]);
    assert!(delta["delta"].as_str().unwrap().contains("*** Begin Patch"));

    let done = values
        .iter()
        .find(|value| value["type"] == "response.custom_tool_call_input.done")
        .expect("custom tool input done");
    assert_eq!(done["item_id"], "ctc_call_custom_001");
    assert!(done["input"].as_str().unwrap().contains("*** End Patch"));

    let item_done = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "custom_tool_call"
        })
        .expect("custom tool output item done");
    assert_eq!(item_done["item"]["id"], "ctc_call_custom_001");
    assert_eq!(item_done["item"]["input"], done["input"]);
    assert!(!values.iter().any(|value| {
        value["type"] == "response.output_item.added"
            && value["item"]["type"] == "function_call"
            && value["item"]["call_id"] == "call_custom_001"
    }));
}

#[test]
fn responses_failed_stream_to_chat_emits_error_envelope() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_failed","model":"gpt-5","status":"in_progress","output":[]}}

event: response.failed
data: {"type":"response.failed","response":{"id":"resp_failed","model":"gpt-5","status":"failed","output":[],"error":{"message":"boom","type":"server_error","code":"upstream_failed"}}}

"#
            .to_string(),
        );

    assert!(!output.contains("data: [DONE]"));
    let values = sse_data_values(&output);
    assert!(
        values
            .iter()
            .all(|value| value.pointer("/choices/0/finish_reason").is_none()
                || value["choices"][0]["finish_reason"].is_null()),
        "response.failed must not finish Chat with a success/error finish_reason"
    );
    let error = values
        .iter()
        .find(|value| value.get("error").is_some())
        .expect("response.failed should map to Chat error envelope");
    assert_eq!(error["error"]["message"], json!("boom"));
    // StreamError currently carries a single code field; source prefers error.code.
    assert_eq!(error["error"]["type"], json!("upstream_failed"));
    assert_eq!(error["error"]["code"], json!("upstream_failed"));
}

#[test]
fn responses_failed_stream_to_anthropic_emits_error_not_message_stop() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_failed","model":"gpt-5","status":"in_progress","output":[]}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","item_id":"msg_1","delta":"partial"}

event: response.failed
data: {"type":"response.failed","response":{"id":"resp_failed","model":"gpt-5","status":"failed","output":[],"error":{"message":"boom","type":"server_error"}}}

"#
            .to_string(),
        );

    assert!(output.contains("event: error"));
    assert!(output.contains(r#""message":"boom""#));
    assert!(!output.contains("event: message_stop"));
    assert!(!output.contains(r#""stop_reason":"end_turn""#));
    let values = sse_data_values(&output);
    let error = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("error"))
        .expect("response.failed should map to Anthropic event:error");
    assert_eq!(error["error"]["message"], json!("boom"));
    assert_eq!(error["error"]["type"], json!("server_error"));
}

#[test]
fn responses_failed_stream_to_gemini_emits_error_not_stop() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_failed","model":"gpt-5","status":"in_progress","output":[]}}

event: response.failed
data: {"type":"response.failed","response":{"id":"resp_failed","model":"gpt-5","status":"failed","output":[],"error":{"message":"boom","type":"server_error","code":"upstream_failed"}}}

"#
            .to_string(),
        );

    assert!(!output.contains(r#""finishReason":"STOP""#));
    let values = sse_data_values(&output);
    let error = values
        .iter()
        .find(|value| value.get("error").is_some())
        .expect("response.failed should map to Gemini error envelope");
    assert_eq!(error["error"]["message"], json!("boom"));
}

#[test]
fn responses_failed_json_to_anthropic_emits_error_envelope() {
    let body = json!({
        "id": "resp_failed",
        "object": "response",
        "status": "failed",
        "model": "gpt-5",
        "output": [],
        "error": {
            "message": "boom",
            "type": "server_error",
            "code": "upstream_failed"
        }
    });
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        body,
    )
    .expect("failed response should convert");
    assert_eq!(converted["type"], json!("error"));
    assert_eq!(converted["error"]["message"], json!("boom"));
    assert_eq!(converted["error"]["type"], json!("server_error"));
    assert_ne!(converted.get("stop_reason"), Some(&json!("end_turn")));
}

#[test]
fn responses_failed_json_to_chat_and_gemini_emit_error_envelopes() {
    let body = json!({
        "id": "resp_failed",
        "object": "response",
        "status": "failed",
        "model": "gpt-5",
        "output": [],
        "error": {
            "message": "boom",
            "type": "server_error",
            "code": "upstream_failed"
        }
    });

    let chat = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        body.clone(),
    )
    .expect("failed response should convert to chat error");
    assert_eq!(chat["error"]["message"], json!("boom"));
    assert_eq!(chat["error"]["type"], json!("server_error"));
    assert_eq!(chat["error"]["code"], json!("upstream_failed"));
    assert!(chat.get("choices").is_none());

    let gemini = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        body,
    )
    .expect("failed response should convert to gemini error");
    assert_eq!(gemini["error"]["message"], json!("boom"));
    assert!(gemini.get("candidates").is_none());
}

#[test]
fn responses_incomplete_stream_to_gemini_finishes_with_max_tokens() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_incomplete","model":"gpt-5","status":"in_progress","output":[]}}

event: response.incomplete
data: {"type":"response.incomplete","response":{"id":"resp_incomplete","model":"gpt-5","status":"incomplete","output":[],"usage":{"input_tokens":2,"output_tokens":0,"total_tokens":2}}}

"#
            .to_string(),
        );

    let values = sse_data_values(&output);
    let finish = values
        .iter()
        .find(|value| value["candidates"][0]["finishReason"] == "MAX_TOKENS")
        .expect("response.incomplete should map to Gemini MAX_TOKENS");
    assert_eq!(finish["responseId"], "resp_incomplete");
}

#[test]
fn responses_cancelled_stream_passthrough_does_not_synthesize_completed() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_cancelled","model":"gpt-5","status":"in_progress","output":[]}}

event: response.cancelled
data: {"type":"response.cancelled","response":{"id":"resp_cancelled","model":"gpt-5","status":"canceled","output":[]}}

"#
            .to_string(),
        );

    assert!(output.contains("event: response.cancelled"));
    assert!(!output.contains("event: response.completed"));
    let values = sse_data_values(&output);
    let cancelled = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.cancelled"))
        .expect("response.cancelled event should be preserved");
    assert_eq!(cancelled["response"]["status"], "canceled");
}

#[test]
fn chat_stream_error_and_cancelled_finish_map_to_responses_terminal_events() {
    let failed = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            r#"data: {"id":"chat_error","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

data: {"id":"chat_error","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"error"}]}

"#
            .to_string(),
        );
    assert!(failed.contains("event: response.failed"));
    assert!(!failed.contains("event: response.completed"));
    let failed_values = sse_data_values(&failed);
    let failed_event = failed_values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.failed"))
        .expect("Chat error finish should map to response.failed");
    assert_eq!(failed_event["response"]["status"], "failed");
    assert_eq!(failed_event["response"]["error"]["code"], "response_error");

    let cancelled = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            r#"data: {"id":"chat_cancelled","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

data: {"id":"chat_cancelled","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"cancelled"}]}

"#
            .to_string(),
        );
    assert!(cancelled.contains("event: response.cancelled"));
    assert!(!cancelled.contains("event: response.completed"));
    let cancelled_values = sse_data_values(&cancelled);
    let cancelled_event = cancelled_values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.cancelled"))
        .expect("Chat cancelled finish should map to response.cancelled");
    assert_eq!(cancelled_event["response"]["status"], "canceled");
}

#[test]
fn gemini_thinking_config_maps_to_reasoning_effort_and_back() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        read_fixture_json("gemini/gemini-thinking.request.json"),
    )
    .unwrap();
    assert_eq!(chat["reasoning_effort"], "high");

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "reasoning_effort": "medium",
            "messages": [{"role": "user", "content": "think"}]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );
    assert_eq!(
        gemini["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        10240
    );

    let capped = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-pro",
            "reasoning_effort": "high",
            "messages": [{"role": "user", "content": "think hard"}]
        }),
    )
    .unwrap();
    assert_eq!(
        capped["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        24576
    );

    let gemini3 = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-3-pro",
            "reasoning_effort": "xhigh",
            "messages": [{"role": "user", "content": "think hard"}]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini3["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    assert!(gemini3["generationConfig"]["thinkingConfig"]
        .get("thinkingBudget")
        .is_none());
}

#[test]
fn gemini_usage_includes_thought_tokens() {
    let chat = convert_response_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "responseId": "resp_gemini",
            "modelVersion": "gemini-2.5-flash",
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": "done"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 100,
                "candidatesTokenCount": 50,
                "thoughtsTokenCount": 100,
                "totalTokenCount": 250
            }
        }),
    )
    .unwrap();
    assert_eq!(chat["usage"]["completion_tokens"], 150);
    assert_eq!(
        chat["usage"]["completion_tokens_details"]["reasoning_tokens"],
        100
    );
    assert_eq!(chat["usage"]["total_tokens"], 250);

    let gemini = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "id": "chat_1",
            "object": "chat.completion",
            "model": "gemini-2.5-flash",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 150,
                "total_tokens": 250,
                "completion_tokens_details": {"reasoning_tokens": 100}
            }
        }),
    )
    .unwrap();
    assert_eq!(gemini["usageMetadata"]["candidatesTokenCount"], 50);
    assert_eq!(gemini["usageMetadata"]["thoughtsTokenCount"], 100);
    assert_eq!(gemini["usageMetadata"]["totalTokenCount"], 250);
}

#[test]
fn anthropic_thinking_tokens_map_to_responses_reasoning_details() {
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_think",
            "type": "message",
            "role": "assistant",
            "model": "claude-opus-4-6",
            "content": [{"type": "text", "text": "done"}],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 100,
                "cache_read_input_tokens": 20,
                "cache_creation_input_tokens": 5,
                "output_tokens": 40,
                "output_tokens_details": {"thinking_tokens": 25}
            }
        }),
    )
    .unwrap();

    // Thinking is inside `output_tokens`; the detail must not grow the total.
    assert_eq!(converted["usage"]["input_tokens"], 125);
    assert_eq!(converted["usage"]["output_tokens"], 40);
    assert_eq!(converted["usage"]["total_tokens"], 165);
    assert_eq!(
        converted["usage"]["output_tokens_details"]["reasoning_tokens"],
        25
    );
}

#[test]
fn responses_reasoning_tokens_render_anthropic_thinking_details() {
    let body = json!({
        "id": "resp_think",
        "object": "response",
        "created_at": 1,
        "model": "gpt-5",
        "status": "completed",
        "output": [{
            "type": "function_call",
            "id": "fc_think",
            "call_id": "call_think",
            "name": "Read",
            "arguments": "{\"file_path\":\"/tmp/a.md\"}",
            "status": "completed"
        }],
        "usage": {
            "input_tokens": 10,
            "input_tokens_details": {"cached_tokens": 2},
            "output_tokens": 40,
            "output_tokens_details": {"reasoning_tokens": 25},
            "total_tokens": 50
        }
    });
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        body.clone(),
    )
    .unwrap();
    assert_eq!(converted["usage"]["output_tokens"], 40);
    assert_eq!(
        converted["usage"]["output_tokens_details"]["thinking_tokens"],
        25
    );

    let mut without_details = body;
    without_details["usage"]["output_tokens_details"] = json!({});
    let converted_without_details = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        without_details,
    )
    .unwrap();
    assert!(
        converted_without_details["usage"]
            .get("output_tokens_details")
            .is_none(),
        "missing reasoning must stay missing instead of becoming an explicit zero"
    );
}

#[test]
fn gemini_function_response_id_is_backfilled_from_previous_function_call() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        read_fixture_json("gemini/gemini-tool-result.request.json"),
    )
    .unwrap();
    let tool_message = chat["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("tool response message");
    assert_eq!(
        tool_message["tool_call_id"],
        "call_00_IMEgeiAgajAZ47qX9hzSnjBP"
    );
}

#[test]
fn gemini_function_response_id_falls_back_to_name_without_history() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "lookup_weather",
                        "response": {"content": "sunny"}
                    }
                }]
            }]
        }),
    )
    .unwrap();
    let tool_message = chat["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("tool response message");
    assert_eq!(tool_message["tool_call_id"], "lookup_weather");
    assert_eq!(tool_message["content"], "sunny");
}

#[test]
fn gemini_file_data_and_image_url_convert_both_directions() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "fileData": {
                        "mimeType": "image/png",
                        "fileUri": "https://example.com/chart.png"
                    }
                }]
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        chat["messages"][0]["content"][0]["image_url"]["url"],
        "https://example.com/chart.png"
    );

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "image_url",
                    "image_url": {"url": "https://example.com/chart.png"}
                }]
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["contents"][0]["parts"][0]["fileData"]["fileUri"],
        "https://example.com/chart.png"
    );
}

#[test]
fn inbound_requests_mark_request_type_and_api_format() {
    let chat = chat_request_to_llm(json!({
        "model": "model-a",
        "messages": [{"role": "user", "content": "hi"}]
    }));
    assert_eq!(chat.request_type, Some(RequestType::Chat));
    assert_eq!(chat.api_format, Some(ApiFormat::OpenAiChatCompletions));

    let responses = responses_request_to_llm(json!({
        "model": "model-a",
        "input": "hi"
    }));
    assert_eq!(responses.request_type, Some(RequestType::Chat));
    assert_eq!(responses.api_format, Some(ApiFormat::OpenAiResponses));

    let anthropic = anthropic_request_to_llm(json!({
        "model": "model-a",
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": "hi"}]
    }));
    assert_eq!(anthropic.request_type, Some(RequestType::Chat));
    assert_eq!(anthropic.api_format, Some(ApiFormat::AnthropicMessages));

    let gemini = gemini_request_to_llm(json!({
        "model": "model-a",
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    }));
    assert_eq!(gemini.request_type, Some(RequestType::Chat));
    assert_eq!(gemini.api_format, Some(ApiFormat::GeminiContents));

    let compact = responses_compact_request_to_llm(json!({
        "model": "model-a",
        "input": [{"role": "user", "content": [{"type": "input_text", "text": "hi"}]}]
    }));
    assert_eq!(compact.request_type, Some(RequestType::Compact));
    assert_eq!(compact.api_format, Some(ApiFormat::OpenAiResponsesCompact));
    assert_eq!(compact.stream, Some(false));
}

#[test]
fn responses_compact_request_converts_to_supported_fallback_targets() {
    let compact_request = json!({
        "model": "model-a",
        "input": [{
            "role": "user",
            "content": [{"type": "input_text", "text": "summarize this context"}]
        }]
    });

    let (chat, chat_context) = convert_responses_compact_request_value_to_target(
        AiProtocol::OpenAiChat,
        compact_request.clone(),
    )
    .unwrap();
    assert!(chat_context.is_empty());
    assert!(chat.get("messages").and_then(Value::as_array).is_some());
    assert_eq!(chat["stream"], false);

    let (anthropic, anthropic_context) = convert_responses_compact_request_value_to_target(
        AiProtocol::AnthropicMessages,
        compact_request.clone(),
    )
    .unwrap();
    assert!(anthropic_context.is_empty());
    assert!(anthropic
        .get("messages")
        .and_then(Value::as_array)
        .is_some());
    assert_eq!(anthropic["messages"][0]["role"], "user");

    let (gemini, gemini_context) = convert_responses_compact_request_value_to_target(
        AiProtocol::GeminiNative,
        compact_request,
    )
    .unwrap();
    assert!(gemini_context.is_empty());
    assert!(gemini.get("contents").and_then(Value::as_array).is_some());
    assert_eq!(gemini["contents"][0]["role"], "user");
}

#[test]
fn target_response_conversion_to_responses_compact_sets_compaction_object() {
    let compact = convert_target_response_value_to_responses_compact(
        AiProtocol::OpenAiChat,
        json!({
            "id": "chatcmpl_1",
            "object": "chat.completion",
            "created": 1,
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }]
        }),
        None,
    )
    .unwrap();

    assert_eq!(compact["object"], "response.compaction");
    assert_eq!(compact["status"], "completed");
    assert_eq!(compact["output"][0]["type"], "message");
}

#[test]
fn responses_identity_stream_preserves_compaction_bytes_without_kernel() {
    let source = [
            r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"","type":"compaction","encrypted_content":"enc_identity"}}

"#,
            r#"event: response.output_item.done
data: {"type":"response.output_item.done","output_index":0,"item":{"id":"","type":"compaction","encrypted_content":"enc_identity"}}

"#,
        ]
        .concat();

    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
        source.clone(),
    );
    assert_eq!(output, source);
}

#[test]
fn responses_stream_drops_compaction_for_chat_without_losing_text() {
    let source = [
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_cmp","object":"response","model":"gpt-5","status":"in_progress","output":[]}}

"#,
            r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"cmp_stream_1","type":"compaction","encrypted_content":"enc_stream_1"}}

"#,
            r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"hello","item_id":"msg_1","output_index":1,"content_index":0}

"#,
            r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_cmp","object":"response","model":"gpt-5","status":"completed","output":[{"id":"cmp_stream_1","type":"compaction","encrypted_content":"enc_stream_1"},{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"output_text","text":"hello"}]}]}}

"#,
        ]
        .concat();

    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        source,
    );
    assert!(output.contains("hello"));
    assert!(!output.contains("enc_stream_1"));
}

#[test]
fn chat_reasoning_field_syncs_into_llm_message() {
    let llm = chat_request_to_llm(json!({
        "model": "model-a",
        "messages": [{
            "role": "assistant",
            "reasoning": "internal trace",
            "content": "answer"
        }]
    }));
    assert_eq!(
        llm.messages[0].reasoning_content.as_deref(),
        Some("internal trace")
    );
    assert_eq!(llm.messages[0].reasoning.as_deref(), Some("internal trace"));

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "messages": [{
                "role": "assistant",
                "reasoning": "internal trace",
                "content": "answer"
            }]
        }),
    )
    .unwrap();
    // Claude only accepts thinking blocks with a signature it issued; the
    // unsigned reasoning is dropped and the visible answer is kept.
    assert_eq!(anthropic["messages"][0]["role"], "user");
    assert_eq!(anthropic["messages"][1]["content"][0]["type"], "text");
    assert_eq!(anthropic["messages"][1]["content"][0]["text"], "answer");
    assert!(anthropic["messages"][1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .all(|block| block["type"] != "thinking"));
}

#[test]
fn chat_inline_think_block_converts_to_reasoning() {
    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "messages": [{
                "role": "assistant",
                "content": "<think>\ninspect first\n</think>\n\nvisible answer"
            }]
        }),
    )
    .unwrap();

    // Inline `think` text is unsigned reasoning: Claude drops it, and only the
    // visible answer is replayed.
    assert_eq!(anthropic["messages"][0]["role"], "user");
    assert_eq!(
        anthropic["messages"][1]["content"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(anthropic["messages"][1]["content"][0]["type"], "text");
    assert_eq!(
        anthropic["messages"][1]["content"][0]["text"],
        "visible answer"
    );
}

#[test]
fn responses_reasoning_item_merges_following_function_call() {
    let llm = responses_request_to_llm(json!({
        "model": "model-a",
        "input": [
            {
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "need tool"}]
            },
            {
                "type": "function_call",
                "call_id": "call_weather",
                "name": "lookup_weather",
                "arguments": "{\"city\":\"Tokyo\"}"
            }
        ]
    }));
    assert_eq!(llm.messages.len(), 1);
    assert_eq!(llm.messages[0].role, "assistant");
    assert_eq!(
        llm.messages[0].reasoning_content.as_deref(),
        Some("need tool")
    );
    assert_eq!(llm.messages[0].tool_calls.len(), 1);
    assert_eq!(
        llm.messages[0].tool_calls[0].function.name,
        "lookup_weather"
    );
}

#[test]
fn responses_standalone_input_image_item_converts_to_image_url() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "input": [{
                "type": "input_image",
                "image_url": "https://example.com/input.png",
                "detail": "high"
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        chat["messages"][0]["content"][0]["image_url"]["url"],
        "https://example.com/input.png"
    );
    assert_eq!(
        chat["messages"][0]["content"][0]["image_url"]["detail"],
        "high"
    );
}

#[test]
fn responses_status_and_previous_response_metadata_roundtrip() {
    let llm = responses_response_to_llm(json!({
        "id": "resp_1",
        "model": "model-a",
        "created_at": 123,
        "previous_response_id": "resp_0",
        "status": "failed",
        "output": []
    }));
    assert_eq!(llm.previous_response_id.as_deref(), Some("resp_0"));
    assert_eq!(llm.created, 123);
    assert_eq!(llm.choices[0].finish_reason.as_deref(), Some("error"));

    let responses = llm_response_to_responses(llm);
    assert_eq!(responses["previous_response_id"], "resp_0");
    assert_eq!(responses["created_at"], 123);
    assert_eq!(responses["status"], "failed");
}

#[test]
fn responses_tool_call_items_include_completed_status() {
    let responses = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "id": "chat_1",
            "object": "chat.completion",
            "created": 123,
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_weather",
                        "type": "function",
                        "function": {
                            "name": "lookup_weather",
                            "arguments": "{\"city\":\"Tokyo\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }),
    )
    .unwrap();
    assert_eq!(responses["output"][0]["status"], "completed");
}

#[test]
fn responses_read_tool_call_drops_empty_pages_when_converted_to_anthropic() {
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "id": "resp_read",
            "object": "response",
            "created_at": 123,
            "model": "gpt-5.1-codex-mini",
            "status": "completed",
            "output": [{
                "type": "function_call",
                "id": "fc_read",
                "call_id": "call_read",
                "name": "Read",
                "arguments": "{\"file_path\":\"/tmp/a.md\",\"pages\":\"\"}",
                "status": "completed"
            }],
            "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
        }),
    )
    .unwrap();

    assert_eq!(converted["content"][0]["type"], "tool_use");
    assert_eq!(converted["content"][0]["name"], "Read");
    assert_eq!(converted["content"][0]["input"]["file_path"], "/tmp/a.md");
    assert!(converted["content"][0]["input"].get("pages").is_none());
}

#[test]
fn responses_read_history_drops_empty_pages_when_replayed_to_anthropic() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 1024,
            "tools": [{
                "type": "function",
                "name": "Read",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "file_path": {"type": "string"},
                        "pages": {"type": "string"}
                    }
                }
            }],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "read the file"}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_read",
                    "name": "Read",
                    "arguments": "{\"file_path\":\"/tmp/a.md\",\"pages\":\"\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_read",
                    "output": "content"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "and again"}]
                }
            ]
        }),
    )
    .unwrap();

    let tool_use = converted["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .find(|block| block["type"] == "tool_use")
        .expect("replayed Read tool_use");
    assert_eq!(tool_use["name"], "Read");
    assert_eq!(tool_use["input"]["file_path"], "/tmp/a.md");
    assert!(tool_use["input"].get("pages").is_none());
}

#[test]
fn anthropic_read_tool_use_drops_empty_pages_in_responses_output() {
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_read",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "content": [{
                "type": "tool_use",
                "id": "toolu_read",
                "name": "Read",
                "input": {"file_path": "/tmp/a.md", "pages": ""}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }),
    )
    .unwrap();

    let item = converted["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("responses function_call item");
    assert_eq!(item["call_id"], "toolu_read");
    let arguments: serde_json::Value =
        serde_json::from_str(item["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(arguments["file_path"], "/tmp/a.md");
    assert!(arguments.get("pages").is_none());
}

#[test]
fn codex_anthropic_stream_drops_empty_read_pages_from_finalized_arguments() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_read_pages","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_read","name":"Read","input":{"file_path":"/tmp/a.md","pages":""}}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let arguments_done = values
        .iter()
        .find(|value| value["type"] == "response.function_call_arguments.done")
        .expect("function_call_arguments.done");
    let done_arguments: serde_json::Value =
        serde_json::from_str(arguments_done["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(done_arguments["file_path"], "/tmp/a.md");
    assert!(done_arguments.get("pages").is_none());

    let done_item = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done" && value["item"]["call_id"] == "toolu_read"
        })
        .map(|value| value["item"].clone())
        .expect("function_call done item");
    let item_arguments: serde_json::Value =
        serde_json::from_str(done_item["arguments"].as_str().unwrap()).unwrap();
    assert!(item_arguments.get("pages").is_none());

    let terminal = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("terminal response");
    let terminal_item = terminal["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("terminal function_call item");
    let terminal_arguments: serde_json::Value =
        serde_json::from_str(terminal_item["arguments"].as_str().unwrap()).unwrap();
    assert!(terminal_arguments.get("pages").is_none());
}

#[test]
fn malformed_tool_arguments_are_repaired_or_preserved() {
    let repaired = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-6",
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_read",
                        "type": "function",
                        "function": {
                            "name": "Read",
                            "arguments": "{\"path\":\"a\",}"
                        }
                    }]
                },
                {"role": "tool", "tool_call_id": "call_read", "content": "ok"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        repaired["messages"][1]["content"][0]["input"],
        json!({"path": "a"})
    );

    let single_quoted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-6",
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_read",
                        "type": "function",
                        "function": {
                            "name": "Read",
                            "arguments": "{path:'a'}"
                        }
                    }]
                },
                {"role": "tool", "tool_call_id": "call_read", "content": "ok"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        single_quoted["messages"][1]["content"][0]["input"],
        json!({"path": "a"})
    );

    let preserved = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-6",
            "messages": [
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_read",
                        "type": "function",
                        "function": {
                            "name": "Read",
                            "arguments": "{\"path\":\"a\""
                        }
                    }]
                },
                {"role": "tool", "tool_call_id": "call_read", "content": "ok"}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        preserved["messages"][1]["content"][0]["input"],
        "{\"path\":\"a\""
    );
}

#[test]
fn chat_response_preserves_multiple_choices() {
    let llm = chat_response_to_llm(json!({
        "id": "chat_multi",
        "object": "chat.completion",
        "created": 123,
        "model": "model-a",
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": "first"},
                "finish_reason": "stop"
            },
            {
                "index": 1,
                "message": {"role": "assistant", "content": "second"},
                "finish_reason": "length"
            }
        ]
    }));
    assert_eq!(llm.choices.len(), 2);
    assert_eq!(llm.choices[1].index, 1);

    let chat = llm_response_to_chat(llm);
    assert_eq!(chat["choices"].as_array().unwrap().len(), 2);
    assert_eq!(chat["choices"][1]["message"]["content"], "second");
    assert_eq!(chat["choices"][1]["finish_reason"], "length");
}

#[test]
fn gemini_response_preserves_multiple_candidates() {
    let llm = gemini_response_to_llm(json!({
        "responseId": "gemini_multi",
        "modelVersion": "gemini-2.5-flash",
        "candidates": [
            {
                "content": {"role": "model", "parts": [{"text": "first"}]},
                "finishReason": "STOP"
            },
            {
                "content": {"role": "model", "parts": [{"text": "second"}]},
                "finishReason": "MAX_TOKENS"
            }
        ]
    }));
    assert_eq!(llm.choices.len(), 2);
    assert_eq!(llm.choices[1].finish_reason.as_deref(), Some("length"));

    let gemini = llm_response_to_gemini(llm);
    assert_eq!(gemini["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(
        gemini["candidates"][1]["content"]["parts"][0]["text"],
        "second"
    );
    assert_eq!(gemini["candidates"][1]["finishReason"], "MAX_TOKENS");
}

#[test]
fn gemini_response_empty_finish_reason_stays_absent() {
    let llm = gemini_response_to_llm(json!({
        "responseId": "gemini_empty_finish",
        "modelVersion": "gemini-2.5-flash",
        "candidates": [{
            "content": {"role": "model", "parts": [{"text": "pending"}]},
            "finishReason": ""
        }]
    }));

    assert_eq!(llm.choices.len(), 1);
    match &llm.choices[0].message.content {
        MessageContent::Parts(parts) => {
            assert_eq!(parts.len(), 1);
            assert_eq!(parts[0].part_type, "text");
            assert_eq!(parts[0].text.as_deref(), Some("pending"));
        }
        other => panic!("expected text part content, got {other:?}"),
    }
    assert_eq!(llm.choices[0].finish_reason, None);
}

#[test]
fn gemini_system_instruction_filters_thought_parts() {
    let llm = gemini_request_to_llm(json!({
        "systemInstruction": {
            "parts": [
                {"text": "visible"},
                {"text": "hidden", "thought": true},
                {"text": "also visible"}
            ]
        },
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    }));
    assert_eq!(
        llm.messages[0].content,
        MessageContent::Text("visible\nalso visible".to_string())
    );
}

#[test]
fn gemini_tool_choice_allowed_names_respects_mode() {
    let auto_chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "AUTO",
                    "allowedFunctionNames": ["lookup_weather"]
                }
            }
        }),
    )
    .unwrap();
    assert_eq!(auto_chat["tool_choice"], "auto");

    let required_chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "toolConfig": {
                "functionCallingConfig": {
                    "mode": "ANY",
                    "allowedFunctionNames": ["lookup_weather", "lookup_time"]
                }
            }
        }),
    )
    .unwrap();
    assert_eq!(required_chat["tool_choice"], "required");
}

#[test]
fn anthropic_image_missing_media_type_uses_octet_stream() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "max_tokens": 1024,
            "messages": [{
                "role": "user",
                "content": [{
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "data": "AAAA"
                    }
                }]
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        chat["messages"][0]["content"][0]["image_url"]["url"],
        "data:application/octet-stream;base64,AAAA"
    );
}

#[test]
fn anthropic_metadata_and_max_tokens_roundtrip_to_anthropic_target() {
    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "model-a",
            "metadata": {"user_id": "user_1"},
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(anthropic["metadata"]["user_id"], "user_1");
    assert_eq!(anthropic["max_tokens"], 32000);
}

#[test]
fn anthropic_metadata_does_not_leak_to_openai_targets() {
    let anthropic = json!({
        "model": "model-a",
        "max_tokens": 1024,
        "metadata": {
            "user_id": "user_1",
            "session_id": "anthropic-session",
            "request_id": "anthropic-request",
            "custom_nested": {"secret": "source-only"}
        },
        "messages": [{"role": "user", "content": "hi"}]
    });
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        anthropic.clone(),
    )
    .unwrap();
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        anthropic,
    )
    .unwrap();

    assert!(chat.get("metadata").is_none());
    assert!(responses.get("metadata").is_none());
    let chat_text = serde_json::to_string(&chat).unwrap();
    let responses_text = serde_json::to_string(&responses).unwrap();
    for leaked_value in [
        "user_1",
        "anthropic-session",
        "anthropic-request",
        "source-only",
    ] {
        assert!(!chat_text.contains(leaked_value));
        assert!(!responses_text.contains(leaked_value));
    }
}

#[test]
fn anthropic_tool_use_to_responses_uses_responses_item_id() {
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "model-a",
            "max_tokens": 1024,
            "messages": [{
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": "call_iAamgdUMID7fjUog5w2YxfIP",
                    "name": "read_file",
                    "input": {"path": "a.txt"}
                }]
            }]
        }),
    )
    .unwrap();
    let function_call = responses["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call")
        .unwrap();

    assert_eq!(function_call["id"], "fc_call_iAamgdUMID7fjUog5w2YxfIP");
    assert_eq!(function_call["call_id"], "call_iAamgdUMID7fjUog5w2YxfIP");
}

#[test]
fn anthropic_tool_use_and_result_lift_to_responses_items() {
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "model-a",
            "max_tokens": 1024,
            "messages": [
                {
                    "role": "user",
                    "content": "read README"
                },
                {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "call_readme",
                        "name": "read_file",
                        "input": {"path": "README.md"}
                    }]
                },
                {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_readme",
                        "content": "file contents"
                    }]
                }
            ]
        }),
    )
    .unwrap();
    let input = responses["input"].as_array().unwrap();

    assert_eq!(input[0]["type"], "message");
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[1]["type"], "function_call");
    assert_eq!(input[1]["id"], "fc_call_readme");
    assert_eq!(input[1]["call_id"], "call_readme");
    assert_eq!(input[1]["name"], "read_file");
    assert_eq!(input[1]["status"], "completed");
    let arguments: Value = serde_json::from_str(input[1]["arguments"].as_str().unwrap())
        .expect("function_call arguments should stay JSON encoded");
    assert_eq!(arguments["path"], "README.md");
    assert_eq!(input[2]["type"], "function_call_output");
    assert_eq!(input[2]["call_id"], "call_readme");
    assert_eq!(input[2]["output"], "file contents");
}

#[test]
fn anthropic_thinking_syncs_reasoning_fields() {
    let llm = anthropic_request_to_llm(json!({
        "model": "model-a",
        "max_tokens": 1024,
        "messages": [{
            "role": "assistant",
            "content": [{
                "type": "thinking",
                "thinking": "internal trace"
            }]
        }]
    }));
    assert_eq!(
        llm.messages[0].reasoning_content.as_deref(),
        Some("internal trace")
    );
    assert_eq!(llm.messages[0].reasoning.as_deref(), Some("internal trace"));
}

#[test]
fn gemini_thinking_budget_threshold_uses_standard_effort_mapping() {
    let minimal = gemini_request_to_llm(json!({
        "generationConfig": {
            "thinkingConfig": {"includeThoughts": true, "thinkingBudget": 1024}
        },
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    }));
    assert_eq!(minimal.reasoning_effort.as_deref(), Some("minimal"));

    let low = gemini_request_to_llm(json!({
        "generationConfig": {
            "thinkingConfig": {"includeThoughts": true, "thinkingBudget": 4096}
        },
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    }));
    assert_eq!(low.reasoning_effort.as_deref(), Some("low"));

    let medium = gemini_request_to_llm(json!({
        "generationConfig": {
            "thinkingConfig": {"includeThoughts": true, "thinkingBudget": 10240}
        },
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    }));
    assert_eq!(medium.reasoning_effort.as_deref(), Some("medium"));

    let high = gemini_request_to_llm(json!({
        "generationConfig": {
            "thinkingConfig": {"includeThoughts": true, "thinkingBudget": 32768}
        },
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    }));
    assert_eq!(high.reasoning_effort.as_deref(), Some("high"));
}

#[test]
fn gemini_thought_text_syncs_reasoning_fields() {
    let llm = gemini_request_to_llm(json!({
        "contents": [{
            "role": "model",
            "parts": [
                {"text": "internal", "thought": true},
                {"text": "answer"}
            ]
        }]
    }));
    assert_eq!(
        llm.messages[0].reasoning_content.as_deref(),
        Some("internal")
    );
    assert_eq!(llm.messages[0].reasoning.as_deref(), Some("internal"));
}

#[test]
fn responses_request_preserves_assistant_text_before_tool_call() {
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "model-a",
            "messages": [{
                "role": "assistant",
                "content": "I will call a tool.",
                "tool_calls": [{
                    "id": "call_weather",
                    "type": "function",
                    "function": {
                        "name": "lookup_weather",
                        "arguments": "{\"city\":\"Tokyo\"}"
                    }
                }]
            }]
        }),
    )
    .unwrap();
    let input = responses["input"].as_array().unwrap();
    let message_index = input
        .iter()
        .position(|item| item["type"] == "message")
        .expect("assistant message item");
    let tool_index = input
        .iter()
        .position(|item| item["type"] == "function_call")
        .expect("function call item");
    assert!(message_index < tool_index);
    assert_eq!(
        input[message_index]["content"][0]["text"],
        "I will call a tool."
    );
    assert_eq!(input[tool_index]["name"], "lookup_weather");
}

#[test]
fn chat_legacy_function_call_response_converts_to_anthropic_tool_use() {
    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "id": "chat_legacy",
            "object": "chat.completion",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "function_call": {
                        "name": "lookup_weather",
                        "arguments": "{\"city\":\"Tokyo\"}"
                    }
                },
                "finish_reason": "function_call"
            }]
        }),
    )
    .unwrap();
    assert_eq!(anthropic["content"][0]["type"], "tool_use");
    assert_eq!(anthropic["content"][0]["name"], "lookup_weather");
    assert_eq!(anthropic["content"][0]["input"]["city"], "Tokyo");
    assert_eq!(anthropic["stop_reason"], "tool_use");
}

#[test]
fn responses_tool_done_snapshot_mismatch_does_not_panic_on_utf8_boundary() {
    // Delta accumulates ASCII-only bytes so emitted_len can land mid multi-byte
    // char after the done snapshot replaces the buffer with CJK JSON.
    // Example: emitted_len=3 after "{\"x", done snapshot = {"好":1} → byte 3
    // is mid-char for "好" (E5 A5 BD). Must not panic under panic=abort.
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            [
                r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_utf8","model":"model-a"}}

"#,
                r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"item_1","type":"function_call","call_id":"call_1","name":"lookup"}}

"#,
                r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_1","output_index":0,"delta":"{\"x"}

"#,
                r#"event: response.function_call_arguments.done
data: {"type":"response.function_call_arguments.done","item_id":"item_1","output_index":0,"arguments":"{\"好\":1}"}

"#,
                r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_utf8","model":"model-a","status":"completed"}}

"#,
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let mut joined_arguments = String::new();
    for value in &values {
        if let Some(tool_calls) = value
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            for tool_call in tool_calls {
                if let Some(arguments) = tool_call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                {
                    joined_arguments.push_str(arguments);
                }
            }
        }
    }
    // After diverged done snapshot we re-emit the full authoritative snapshot.
    // Previously emitted "{\"x" remains in the Chat stream; final content must
    // still contain the done snapshot without panicking.
    assert!(
            joined_arguments.contains(r#"{"好":1}"#),
            "done snapshot must be emitted after UTF-8 mismatch; got {joined_arguments:?}; output={output}"
        );
}

#[test]
fn responses_dense_tool_stream_does_not_duplicate_arguments_for_chat() {
    // Real OpenAI wire: added + deltas + arguments.done + output_item.done + completed.
    // Done/finish must only emit the unsent suffix, otherwise Chat concatenates 4x args.
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
            [
                r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_dense","model":"model-a"}}

"#,
                r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"item_1","type":"function_call","call_id":"call_1","name":"lookup"}}

"#,
                r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_1","output_index":0,"delta":"{\"a\":"}

"#,
                r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"item_1","output_index":0,"delta":"1}"}

"#,
                r#"event: response.function_call_arguments.done
data: {"type":"response.function_call_arguments.done","item_id":"item_1","output_index":0,"arguments":"{\"a\":1}"}

"#,
                r#"event: response.output_item.done
data: {"type":"response.output_item.done","output_index":0,"item":{"id":"item_1","type":"function_call","call_id":"call_1","name":"lookup","arguments":"{\"a\":1}"}}

"#,
                r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_dense","model":"model-a","status":"completed","usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}}

"#,
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let mut joined_arguments = String::new();
    for value in &values {
        if let Some(tool_calls) = value
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        {
            for tool_call in tool_calls {
                if let Some(arguments) = tool_call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                {
                    joined_arguments.push_str(arguments);
                }
            }
        }
    }
    assert_eq!(
            joined_arguments, r#"{"a":1}"#,
            "dense Responses tool stream must not re-emit full arguments on done/finish; got {joined_arguments:?}; output={output}"
        );
    assert!(
        !joined_arguments.contains(r#"{"a":1}{"a":1}"#),
        "arguments must not be concatenated repeatedly"
    );
}

#[test]
fn chat_legacy_function_call_stream_converts_to_responses_tool_call() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_legacy","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_legacy","model":"model-a","choices":[{"index":0,"delta":{"function_call":{"name":"lookup_weather","arguments":"{\"city\":"}}}]}

"#,
                r#"data: {"id":"chat_legacy","model":"model-a","choices":[{"index":0,"delta":{"function_call":{"arguments":"\"Tokyo\"}"}}}]}

"#,
                r#"data: {"id":"chat_legacy","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"function_call"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let added = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.added")
        })
        .expect("responses output item added");
    assert_eq!(added["item"]["type"], "function_call");
    assert_eq!(added["item"]["name"], "lookup_weather");
    let done = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str)
                == Some("response.function_call_arguments.done")
        })
        .expect("responses arguments done");
    assert_eq!(done["arguments"], "{\"city\":\"Tokyo\"}");
    assert_eq!(occurrence_count(&output, "event: response.completed"), 1);
}

#[test]
fn chat_stream_tool_calls_flush_in_index_order_despite_late_identity() {
    // CS#5310-style: index 1 arrives with full identity first; index 0 identity
    // is late. Target Responses must open tool 0 before tool 1.
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_order","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_order","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"second","arguments":"{\"b\":1}"}}]}}]}

"#,
                r#"data: {"id":"chat_order","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"first","arguments":"{\"a\":1}"}}]}}]}

"#,
                r#"data: {"id":"chat_order","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let added_names: Vec<&str> = values
        .iter()
        .filter(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.added")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("function_call")
        })
        .filter_map(|value| value.pointer("/item/name").and_then(Value::as_str))
        .collect();
    assert_eq!(
            added_names,
            vec!["first", "second"],
            "tools must open in ascending index order even when identity for index 0 is late; got {added_names:?}"
        );
}

#[test]
fn chat_stream_tool_call_waits_for_real_id_before_first_emit() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_late_id","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_late_id","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"name":"lookup","arguments":"{}"}}]}}]}

"#,
                r#"data: {"id":"chat_late_id","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_real","type":"function"}]}}]}

"#,
                r#"data: {"id":"chat_late_id","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let added = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.added")
        })
        .expect("responses tool item added");
    assert_eq!(added["item"]["call_id"], "call_real");
    assert_ne!(added["item"]["call_id"], "call_0");
    assert!(!output.contains("\"call_id\":\"call_0\""));
}

#[test]
fn chat_stream_anthropic_tool_start_waits_for_real_id_before_first_emit() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_late_id_anthropic","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_late_id_anthropic","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"name":"lookup"}}]}}]}

"#,
                r#"data: {"id":"chat_late_id_anthropic","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_real","type":"function"}]}}]}

"#,
                r#"data: {"id":"chat_late_id_anthropic","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let tool_start = values
        .iter()
        .find(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use")
        })
        .expect("Anthropic tool start");
    assert_eq!(tool_start["content_block"]["id"], "call_real");
    assert_ne!(tool_start["content_block"]["id"], "call_0");
}

#[test]
fn chat_stream_tool_call_uses_synthetic_id_only_at_done_without_real_id() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_no_id","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_no_id","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"","type":"function","function":{"name":"lookup","arguments":"{}"}}]}}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let added = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.added")
        })
        .expect("responses tool item added");
    assert_eq!(added["item"]["call_id"], "call_0");
    assert_eq!(added["item"]["name"], "lookup");
    assert_eq!(occurrence_count(&output, "event: response.completed"), 1);
}

#[test]
fn chat_stream_tool_call_uses_synthetic_id_only_at_eof_without_real_id() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_eof_no_id","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_eof_no_id","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"name":"lookup","arguments":"{}"}}]}}]}

"#,
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let added = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.added")
        })
        .expect("responses tool item added");
    assert_eq!(added["item"]["call_id"], "call_0");
    assert_eq!(added["item"]["name"], "lookup");
    assert_eq!(occurrence_count(&output, "event: response.incomplete"), 1);
    assert_eq!(occurrence_count(&output, "event: response.completed"), 0);
}

#[test]
fn chat_stream_tool_call_item_preserves_reasoning_content() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_tool_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_tool_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"reasoning_content":"Need file."}}]}

"#,
                r#"data: {"id":"chat_tool_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"README.md\"}"}}]},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let tool_done = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.done")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("function_call")
        })
        .expect("function call done");

    assert_eq!(tool_done["item"]["reasoning_content"], "Need file.");
}

#[test]
fn chat_stream_tool_call_item_preserves_late_reasoning_content() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_tool_late_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_tool_late_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file"}}]}}]}

"#,
                r#"data: {"id":"chat_tool_late_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"README.md\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_tool_late_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{"reasoning_content":"Need file."}}]}

"#,
                r#"data: {"id":"chat_tool_late_reasoning","model":"deepseek-v4-flash","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let tool_done = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.done")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("function_call")
        })
        .expect("function call done");

    assert_eq!(tool_done["item"]["reasoning_content"], "Need file.");
    assert!(!values.iter().any(|value| {
        value.get("type").and_then(Value::as_str) == Some("response.reasoning_summary_text.delta")
            && value.get("delta").and_then(Value::as_str) == Some("Need file.")
    }));
}

#[test]
fn chat_stream_to_responses_emits_message_lifecycle_and_completed_output() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"Think"}}]}

"#,
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{"content":"Hel"}}]}

"#,
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{"content":"lo"}}]}

"#,
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_weather","type":"function","function":{"name":"lookup_weather","arguments":"{\"city\":"}}]}}]}

"#,
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"arguments":"\"Tokyo\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_resp_lifecycle","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"output_tokens":5}}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let event_position = |event_type: &str, item_type: Option<&str>| {
        values
            .iter()
            .position(|value| {
                value.get("type").and_then(Value::as_str) == Some(event_type)
                    && item_type.is_none_or(|expected_item_type| {
                        value.pointer("/item/type").and_then(Value::as_str)
                            == Some(expected_item_type)
                    })
            })
            .expect("expected event")
    };

    let reasoning_added_index = event_position("response.output_item.added", Some("reasoning"));
    let message_added_index = event_position("response.output_item.added", Some("message"));
    let content_part_added_index = event_position("response.content_part.added", None);
    let text_delta_index = event_position("response.output_text.delta", None);
    let text_done_index = event_position("response.output_text.done", None);
    let content_part_done_index = event_position("response.content_part.done", None);
    let message_done_index = values
        .iter()
        .position(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.done")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("message")
        })
        .expect("message done event");
    let tool_added_index = event_position("response.output_item.added", Some("function_call"));

    assert!(reasoning_added_index < message_added_index);
    assert!(message_added_index < content_part_added_index);
    assert!(content_part_added_index < text_delta_index);
    assert!(text_delta_index < text_done_index);
    assert!(text_done_index < content_part_done_index);
    assert!(content_part_done_index < message_done_index);
    assert!(message_done_index < tool_added_index);

    let reasoning_added = &values[reasoning_added_index];
    let message_added = &values[message_added_index];
    let content_part_added = &values[content_part_added_index];
    let text_delta = &values[text_delta_index];
    let tool_added = &values[tool_added_index];

    assert_eq!(reasoning_added["output_index"], 0);
    assert_eq!(message_added["output_index"], 1);
    assert_eq!(tool_added["output_index"], 2);

    let message_id = message_added["item"]["id"].as_str().unwrap();
    assert_eq!(content_part_added["item_id"], message_id);
    assert_eq!(text_delta["item_id"], message_id);
    assert_eq!(text_delta["output_index"], 1);

    let text_done = &values[text_done_index];
    assert_eq!(text_done["item_id"], message_id);
    assert_eq!(text_done["text"], "Hello");

    let content_part_done = &values[content_part_done_index];
    assert_eq!(content_part_done["item_id"], message_id);
    assert_eq!(content_part_done["part"]["text"], "Hello");

    let completed = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.completed"))
        .expect("completed event");
    let completed_output = completed["response"]["output"].as_array().unwrap();
    assert_eq!(completed_output[0]["type"], "reasoning");
    assert_eq!(completed_output[1]["type"], "message");
    assert_eq!(completed_output[1]["id"], message_id);
    assert_eq!(completed_output[1]["content"][0]["text"], "Hello");
    assert_eq!(completed_output[2]["type"], "function_call");
    assert_eq!(completed_output[2]["call_id"], "call_weather");
    assert_eq!(completed_output[2]["arguments"], "{\"city\":\"Tokyo\"}");
    assert_eq!(occurrence_count(&output, "event: response.completed"), 1);
}

#[test]
fn chat_stream_reasoning_details_convert_to_responses_reasoning() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_reasoning_details","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_reasoning_details","model":"model-a","choices":[{"index":0,"delta":{"reasoning_details":[{"text":"Plan"},{"parts":[{"content":"Check"}]}]}}]}

"#,
                r#"data: {"id":"chat_reasoning_details","model":"model-a","choices":[{"index":0,"delta":{"content":"Done"},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let reasoning_delta = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str)
                == Some("response.reasoning_summary_text.delta")
        })
        .expect("reasoning summary delta");

    assert_eq!(reasoning_delta["delta"], "Plan\n\nCheck");
    assert!(values
        .iter()
        .any(|value| { value.get("type").and_then(Value::as_str) == Some("response.completed") }));
}

#[test]
fn chat_stream_reasoning_object_converts_to_anthropic_thinking() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_reasoning_object","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_reasoning_object","model":"model-a","choices":[{"index":0,"delta":{"reasoning":{"summary":"Hidden plan"}}}]}

"#,
                r#"data: {"id":"chat_reasoning_object","model":"model-a","choices":[{"index":0,"delta":{"content":"Visible"},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let thinking_delta = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("content_block_delta")
                && value.pointer("/delta/type").and_then(Value::as_str) == Some("thinking_delta")
        })
        .expect("thinking delta");

    assert_eq!(thinking_delta["delta"]["thinking"], "Hidden plan");
    assert!(output.contains(r#""text":"Visible""#));
}

#[test]
fn chat_stream_inline_think_converts_to_responses_reasoning_without_leaking_tags() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_inline_think","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_inline_think","model":"model-a","choices":[{"index":0,"delta":{"content":"<thi"}}]}

"#,
                r#"data: {"id":"chat_inline_think","model":"model-a","choices":[{"index":0,"delta":{"content":"nk>\nNeed context.</think>\n\npong"},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let reasoning_delta = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str)
                == Some("response.reasoning_summary_text.delta")
        })
        .expect("reasoning summary delta");
    let text_delta = values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_text.delta")
        })
        .expect("text delta");

    assert_eq!(reasoning_delta["delta"], "Need context.");
    assert_eq!(text_delta["delta"], "pong");
    assert!(!output.contains("<think>"));
    assert!(!output.contains("</think>"));
}

#[test]
fn chat_stream_to_responses_ignores_empty_finish_reason_from_deepseek_log() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        read_live_provider_stream_fixture(
            "openai_chat/deepseek-context7-empty-finish-gw-47760-1783004708389088-14.stream.jsonl",
        ),
    );
    let values = sse_data_values(&output);
    let event_positions = |event_type: &str| {
        values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| {
                (value.get("type").and_then(Value::as_str) == Some(event_type)).then_some(index)
            })
            .collect::<Vec<_>>()
    };

    let text_delta_positions = event_positions("response.output_text.delta");
    let message_done_positions = values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            (value.get("type").and_then(Value::as_str) == Some("response.output_item.done")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("message"))
            .then_some(index)
        })
        .collect::<Vec<_>>();
    assert_eq!(message_done_positions.len(), 1);
    assert!(!text_delta_positions.is_empty());
    assert!(
        text_delta_positions
            .iter()
            .all(|position| *position < message_done_positions[0]),
        "message item must not be closed while later text delta events are still arriving"
    );

    let message_done = &values[message_done_positions[0]];
    assert_eq!(
        message_done["item"]["content"][0]["text"],
        "Context7 是 HTTP"
    );

    let tool_delta_positions = event_positions("response.function_call_arguments.delta");
    let tool_done_positions = event_positions("response.function_call_arguments.done");
    assert_eq!(tool_done_positions.len(), 1);
    assert!(!tool_delta_positions.is_empty());
    assert!(
        tool_delta_positions
            .iter()
            .all(|position| *position < tool_done_positions[0]),
        "tool call must not be closed while later argument delta events are still arriving"
    );

    let expected_arguments =
            "{\"cmd\":\"curl -H \\\"CONTEXT7_API_KEY: ctx7sk-REDACTED\\\" https://mcp.context7.com/mcp\"}";
    let tool_done = &values[tool_done_positions[0]];
    assert_eq!(tool_done["arguments"], expected_arguments);

    let completed = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.completed"))
        .expect("completed event");
    let completed_output = completed["response"]["output"].as_array().unwrap();
    assert_eq!(completed_output.len(), 3);
    assert_eq!(completed_output[0]["type"], "reasoning");
    assert_eq!(completed_output[1]["type"], "message");
    assert_eq!(
        completed_output[1]["content"][0]["text"],
        "Context7 是 HTTP"
    );
    assert_eq!(completed_output[2]["type"], "function_call");
    assert_eq!(completed_output[2]["name"], "exec_command");
    assert_eq!(completed_output[2]["arguments"], expected_arguments);
    assert_eq!(occurrence_count(&output, "event: response.completed"), 1);
}

#[test]
fn gemini_stream_to_responses_ignores_empty_finish_reason() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
            [
                r#"data: {"responseId":"gemini_empty_finish","modelVersion":"model-a","candidates":[{"content":{"role":"model","parts":[{"text":"Hel"}]},"finishReason":""}]}

"#,
                r#"data: {"responseId":"gemini_empty_finish","modelVersion":"model-a","candidates":[{"content":{"role":"model","parts":[{"text":"Hello"}]},"finishReason":"STOP"}],"usageMetadata":{"candidatesTokenCount":5}}

"#,
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let text_delta_positions = values
        .iter()
        .enumerate()
        .filter_map(|(index, value)| {
            (value.get("type").and_then(Value::as_str) == Some("response.output_text.delta"))
                .then_some(index)
        })
        .collect::<Vec<_>>();
    let message_done_position = values
        .iter()
        .position(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.done")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("message")
        })
        .expect("message done event");

    assert_eq!(text_delta_positions.len(), 2);
    assert!(text_delta_positions
        .iter()
        .all(|position| *position < message_done_position));

    let completed = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.completed"))
        .expect("completed event");
    assert_eq!(
        completed["response"]["output"][0]["content"][0]["text"],
        "Hello"
    );
}

#[test]
fn anthropic_usage_only_message_delta_does_not_finish_responses_item() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::AnthropicMessages,
        AiProtocol::OpenAiResponses,
    ));

    let start = push_stream_chunk(
        &mut kernel,
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_usage_only","model":"claude","usage":{"input_tokens":2}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}

"#,
    );
    assert!(start.contains("response.output_text.delta"));

    let usage_only = push_stream_chunk(
        &mut kernel,
        r#"event: message_delta
data: {"type":"message_delta","delta":{},"usage":{"output_tokens":5}}

"#,
    );
    assert!(!usage_only.contains("response.output_text.done"));
    assert!(!usage_only.contains("response.output_item.done"));
    assert!(!usage_only.contains("response.completed"));

    let done = push_stream_chunk(
        &mut kernel,
        r#"event: message_stop
data: {"type":"message_stop"}

"#,
    );
    assert!(done.contains("response.output_text.done"));
    assert!(done.contains("response.completed"));
    let values = sse_data_values(&done);
    let completed = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.completed"))
        .expect("completed event");
    assert_eq!(
        completed["response"]["output"][0]["content"][0]["text"],
        "Hello"
    );
    assert_eq!(completed["response"]["usage"]["output_tokens"], 5);
}

#[test]
fn chat_stream_to_responses_waits_for_usage_only_chunk_before_completed() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::OpenAiResponses,
    ));

    let start = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_resp_usage","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
    );
    assert!(start.contains("event: response.created"));
    assert!(start.contains("event: response.in_progress"));

    let text = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_resp_usage","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#,
    );
    assert!(text.contains("event: response.output_item.added"));
    assert!(text.contains("event: response.content_part.added"));
    assert!(text.contains("event: response.output_text.delta"));

    let finish = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_resp_usage","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
    );
    assert!(finish.contains("event: response.output_text.done"));
    assert!(finish.contains("event: response.content_part.done"));
    assert!(finish.contains("event: response.output_item.done"));
    assert!(!finish.contains("event: response.completed"));

    let completed = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_resp_usage","model":"model-a","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13,"prompt_tokens_details":{"cached_tokens":2},"completion_tokens_details":{"reasoning_tokens":1}}}

"#,
    );
    let values = sse_data_values(&completed);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "response.completed");
    assert_eq!(values[0]["response"]["output"][0]["type"], "message");
    assert_eq!(
        values[0]["response"]["output"][0]["content"][0]["text"],
        "hello"
    );
    assert_eq!(
        values[0]["response"]["usage"],
        json!({
            "input_tokens": 10,
            "output_tokens": 3,
            "total_tokens": 13,
            "input_tokens_details": {"cached_tokens": 2},
            "output_tokens_details": {"reasoning_tokens": 1}
        })
    );
    assert!(finish_stream(&mut kernel).is_empty());
}

#[test]
fn chat_stream_to_gemini_waits_for_usage_only_chunk_before_finish() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::GeminiNative,
    ));
    let content = push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_usage\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello\"}}]}\n\n",
    );
    assert_eq!(
        sse_data_values(&content)[0]["candidates"][0]["content"]["parts"][0]["text"],
        "hello"
    );
    let pending = push_stream_chunk(
        &mut kernel,
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
    );
    assert!(!pending.contains("finishReason"));
    let completed = push_stream_chunk(
        &mut kernel,
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":3,\"total_tokens\":15,\"prompt_tokens_details\":{\"cached_tokens\":2}}}\n\n",
    );
    let values = sse_data_values(&completed);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert_eq!(values[0]["usageMetadata"]["promptTokenCount"], 12);
    assert_eq!(values[0]["usageMetadata"]["candidatesTokenCount"], 3);
    assert_eq!(values[0]["usageMetadata"]["totalTokenCount"], 15);
    assert_eq!(values[0]["usageMetadata"]["cachedContentTokenCount"], 2);
    assert!(push_stream_chunk(&mut kernel, "data: [DONE]\n\n").is_empty());
    assert!(finish_stream(&mut kernel).is_empty());
}

#[test]
fn chat_stream_to_gemini_without_usage_preserves_eof_reason_or_late_error() {
    for failed in [false, true] {
        let mut kernel = StreamKernel::new(ConversionRoute::new(
            AiProtocol::OpenAiChat,
            AiProtocol::GeminiNative,
        ));
        let pending = push_stream_chunk(
            &mut kernel,
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello\"},\"finish_reason\":\"length\"}]}\n\n",
        );
        assert!(!pending.contains("finishReason"));
        let terminal = if failed {
            push_stream_chunk(
                &mut kernel,
                "data: {\"error\":{\"message\":\"upstream failed\",\"code\":\"500\"}}\n\n",
            )
        } else {
            finish_stream(&mut kernel)
        };
        let values = sse_data_values(&terminal);
        assert_eq!(values.len(), 1);
        if failed {
            assert_eq!(values[0]["error"]["code"], 500);
            assert!(!terminal.contains("finishReason"));
        } else {
            assert_eq!(values[0]["candidates"][0]["finishReason"], "MAX_TOKENS");
        }
        assert!(finish_stream(&mut kernel).is_empty());
    }
}

#[test]
fn chat_stream_usage_only_chunk_synthesizes_zero_reasoning_tokens() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::OpenAiResponses,
    ));

    let _ = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_resp_usage_zero","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":"stop"}]}

"#,
    );
    let completed = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_resp_usage_zero","model":"model-a","choices":[],"usage":{"prompt_tokens":4,"completion_tokens":6,"total_tokens":10}}

"#,
    );
    let values = sse_data_values(&completed);

    assert_eq!(values.len(), 1);
    assert_eq!(
        values[0]["response"]["usage"]["output_tokens_details"]["reasoning_tokens"],
        0
    );
}

#[test]
fn chat_stream_to_responses_ignores_zero_usage_on_delta_chunks() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::OpenAiResponses,
    ));
    let zero_usage = r#""usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0,"prompt_tokens_details":{"audio_tokens":0,"cached_tokens":0},"completion_tokens_details":{"audio_tokens":0,"reasoning_tokens":0,"accepted_prediction_tokens":0,"rejected_prediction_tokens":0}}"#;

    let _ = push_stream_chunk(
        &mut kernel,
        &format!(
            r#"data: {{"id":"chat_resp_zero_delta","model":"deepseek-v4-flash","choices":[{{"index":0,"delta":{{"role":"assistant","reasoning_content":"Now","reasoning":"Now"}},"finish_reason":null}}],{zero_usage}}}

"#,
        ),
    );
    let _ = push_stream_chunk(
        &mut kernel,
        &format!(
            r#"data: {{"id":"chat_resp_zero_delta","model":"deepseek-v4-flash","choices":[{{"index":0,"delta":{{"content":"hello","reasoning_content":""}},"finish_reason":null}}],{zero_usage}}}

"#,
        ),
    );
    let finish = push_stream_chunk(
        &mut kernel,
        &format!(
            r#"data: {{"id":"chat_resp_zero_delta","model":"deepseek-v4-flash","choices":[{{"index":0,"delta":{{}},"finish_reason":"stop"}}],{zero_usage}}}

"#,
        ),
    );
    assert!(!finish.contains("event: response.completed"));

    let completed = finish_stream(&mut kernel);
    let values = sse_data_values(&completed);
    let completed = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.completed"))
        .expect("stream end should synthesize response.completed");

    assert!(completed["response"].get("usage").is_none());
    let completed_output = completed["response"]["output"].as_array().unwrap();
    let message_item = completed_output
        .iter()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("message"))
        .expect("completed output should include the assistant message");
    assert_eq!(message_item["content"][0]["text"], "hello");
}

#[test]
fn chat_stream_to_responses_transport_error_before_start_emits_error_event() {
    let (output, errors) = collect_stream_chunks(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        vec![Err("upstream boom".to_string())],
    );

    assert!(errors.is_empty());
    assert!(output.contains("event: error"));
    assert!(!output.contains("event: response.completed"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["code"], "stream_error");
    assert_eq!(values[0]["message"], "upstream boom");
}

#[test]
fn chat_stream_to_responses_transport_error_after_start_emits_response_failed() {
    let (output, errors) = collect_stream_chunks(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            vec![
                Ok(r#"data: {"id":"chat_resp_error","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#
                .as_bytes()
                .to_vec()),
                Ok(r#"data: {"id":"chat_resp_error","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#
                .as_bytes()
                .to_vec()),
                Err("upstream boom".to_string()),
            ],
        );

    assert!(errors.is_empty());
    assert!(output.contains("event: response.created"));
    assert!(output.contains("event: response.output_text.delta"));
    assert!(output.contains("event: response.failed"));
    assert!(!output.contains("event: response.completed"));
    let values = sse_data_values(&output);
    let failed = values
        .iter()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.failed"))
        .expect("response.failed event");
    assert_eq!(failed["response"]["status"], "failed");
    assert_eq!(failed["response"]["error"]["type"], "server_error");
    assert_eq!(failed["response"]["error"]["code"], "stream_error");
    assert_eq!(failed["response"]["error"]["message"], "upstream boom");
    assert_eq!(failed["response"]["output"][0]["type"], "message");
    assert_eq!(failed["response"]["output"][0]["status"], "in_progress");
    assert_eq!(
        failed["response"]["output"][0]["content"][0]["text"],
        "hello"
    );
    assert_eq!(occurrence_count(&output, "event: response.failed"), 1);
}

#[test]
fn chat_stream_to_responses_openai_error_chunk_emits_error_event() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            r#"data: {"error":{"message":"rate limited","type":"rate_limit_error","code":"rate_limit_exceeded"}}

"#
            .to_string(),
        );

    assert!(output.contains("event: error"));
    assert!(!output.contains("event: response.completed"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["code"], "rate_limit_exceeded");
    assert_eq!(values[0]["message"], "rate limited");
}

#[test]
fn chat_stream_openai_error_numeric_code_is_stringified() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        r#"data: {"error":{"message":"rate limited","type":"rate_limit_error","code":429}}

"#
        .to_string(),
    );

    assert!(output.contains("event: error"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["code"], "429");
    assert_eq!(values[0]["message"], "rate limited");
}

#[test]
fn chat_stream_openai_error_event_empty_payload_emits_error() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        "event: error\n\n".to_string(),
    );

    assert!(output.contains("event: error"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["error"]["type"], "stream_error");
    assert_eq!(values[0]["error"]["message"], "stream error");
}

#[test]
fn chat_stream_openai_wrapped_error_event_emits_error() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            r#"event: error
data: {"event":"error","data":{"error":{"message":"bad request","type":"invalid_request_error","code":400}}}

"#
            .to_string(),
        );

    assert!(output.contains("event: error"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["code"], "400");
    assert_eq!(values[0]["message"], "bad request");
}

#[test]
fn chat_stream_openai_string_error_payload_emits_error() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        r#"data: {"error":"upstream closed"}

"#
        .to_string(),
    );

    assert!(output.contains("event: error"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["code"], "stream_error");
    assert_eq!(values[0]["message"], "upstream closed");
}

#[test]
fn chat_stream_to_anthropic_openai_error_chunk_emits_error_event() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        r#"data: {"error":{"message":"rate limited","type":"rate_limit_error"}}

"#
        .to_string(),
    );

    assert!(output.contains("event: error"));
    assert!(!output.contains("event: message_stop"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["error"]["type"], "rate_limit_error");
    assert_eq!(values[0]["error"]["message"], "rate limited");
}

#[test]
fn chat_stream_to_anthropic_transport_error_emits_error_event() {
    let (output, errors) = collect_stream_chunks(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        vec![Err("upstream boom".to_string())],
    );

    assert!(errors.is_empty());
    assert!(output.contains("event: error"));
    assert!(!output.contains("event: message_stop"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["type"], "error");
    assert_eq!(values[0]["error"]["type"], "stream_error");
    assert_eq!(values[0]["error"]["message"], "upstream boom");
}

#[test]
fn chat_stream_to_gemini_openai_error_chunk_emits_gemini_error_event() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            r#"data: {"error":{"message":"rate limited","type":"rate_limit_error","code":"rate_limit_exceeded"}}

"#
            .to_string(),
        );

    assert!(output.contains(r#""error""#));
    assert!(!output.contains("finishReason"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["error"]["message"], "rate limited");
    assert_eq!(values[0]["error"]["code"], 429);
    assert_eq!(values[0]["error"]["status"], "RESOURCE_EXHAUSTED");
}

#[test]
fn chat_stream_to_gemini_transport_error_emits_gemini_error_event() {
    let (output, errors) = collect_stream_chunks(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        vec![Err("upstream boom".to_string())],
    );

    assert!(errors.is_empty());
    assert!(output.contains(r#""error""#));
    assert!(!output.contains("finishReason"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["error"]["message"], "upstream boom");
    assert_eq!(values[0]["error"]["code"], 500);
    assert_eq!(values[0]["error"]["status"], "INTERNAL");
}

#[test]
fn anthropic_stream_error_to_chat_emits_openai_error_chunk() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: error
data: {"type":"error","error":{"type":"overloaded_error","message":"try later"}}

"#
        .to_string(),
    );

    assert!(output.contains(r#""error""#));
    assert!(!output.contains("[DONE]"));
    let values = sse_data_values(&output);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["error"]["message"], "try later");
    assert_eq!(values[0]["error"]["type"], "overloaded_error");
    assert_eq!(values[0]["error"]["code"], "overloaded_error");
}

#[test]
fn anthropic_stream_ping_and_content_block_stop_are_filtered_for_chat_target() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            r#"event: ping
data: {"type":"ping"}

event: message_start
data: {"type":"message_start","message":{"id":"msg_filter","model":"claude","usage":{"input_tokens":2}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: ping
data: {"type":"ping"}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}

event: message_stop
data: {"type":"message_stop"}

"#
            .to_string(),
        );

    assert!(!output.contains(r#""type":"ping""#));
    assert!(!output.contains("content_block_stop"));
    assert!(output.contains("data: [DONE]"));
    let values = sse_data_values(&output);
    // role start + text delta + terminal choice carrying usage
    assert_eq!(values.len(), 3);
    assert_eq!(values[0]["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(values[1]["choices"][0]["delta"]["content"], "Hello");
    assert_eq!(values[2]["choices"][0]["finish_reason"], "stop");
    assert_eq!(values[2]["usage"]["prompt_tokens"], 2);
    assert_eq!(values[2]["usage"]["completion_tokens"], 1);
}

#[test]
fn anthropic_stream_kernel_emits_provider_local_server_tool_blocks_for_anthropic_target() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::AnthropicMessages,
        AiProtocol::AnthropicMessages,
    ));
    let output = push_stream_chunk(
        &mut kernel,
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_server_tool","model":"claude","usage":{"input_tokens":2}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srv_1","name":"web_search","input":{"query":"rust"}}}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"web_search_tool_result","tool_use_id":"srv_1","content":[{"type":"web_search_result","title":"Rust"}]}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}

event: message_stop
data: {"type":"message_stop"}

"#,
    );
    let values = sse_data_values(&output);

    assert!(values.iter().any(|value| {
        value["type"] == "content_block_start"
            && value["content_block"]["type"] == "server_tool_use"
            && value["content_block"]["input"]["query"] == "rust"
    }));
    assert!(values.iter().any(|value| {
        value["type"] == "content_block_start"
            && value["content_block"]["type"] == "web_search_tool_result"
            && value["content_block"]["content"][0]["title"] == "Rust"
    }));
    assert_eq!(occurrence_count(&output, "event: content_block_stop"), 2);
}

#[test]
fn chat_stream_to_gemini_waits_for_complete_tool_arguments() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::GeminiNative,
    ));

    let first = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"query\""}}]}}]}

"#,
    );
    assert!(!first.contains("functionCall"));

    let second = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"type":"function","function":{"arguments":":\"rust\"}"}}]}}]}

"#,
    );
    assert!(second.contains("functionCall"));
    let values = sse_data_values(&second);
    assert_eq!(
        values[0]["candidates"][0]["content"]["parts"][0]["functionCall"]["args"]["query"],
        "rust"
    );
    assert!(finish_stream(&mut kernel).contains(r#""finishReason":"STOP""#));
}

#[test]
fn gemini_usage_only_stream_chunk_finishes_chat_target() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::GeminiNative,
        AiProtocol::OpenAiChat,
    ));

    let output = push_stream_chunk(
        &mut kernel,
        r#"data: {"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":0,"totalTokenCount":3}}

"#,
    );

    assert!(
        output.contains(r#""finish_reason":"stop""#),
        "output={output}"
    );
    assert!(output.contains("[DONE]"), "output={output}");
    let values = sse_data_values(&output);
    let usage_chunk = values
        .iter()
        .find(|value| value.get("usage").is_some())
        .expect("chat usage chunk");
    assert_eq!(usage_chunk["usage"]["prompt_tokens"], 3);
    assert_eq!(usage_chunk["usage"]["completion_tokens"], 0);
    assert_eq!(usage_chunk["usage"]["total_tokens"], 3);
}

#[test]
fn anthropic_zero_start_usage_accepts_final_counts_without_changing_content() {
    for (start, final_usage, expected) in [
        (
            json!({"input_tokens":0,"output_tokens":0}),
            json!({"input_tokens":62765,"output_tokens":200,"cache_read_input_tokens":0}),
            (62765_u64, 200_u64, 0_u64, 0_u64),
        ),
        (
            json!({"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}),
            json!({"input_tokens":17,"output_tokens":5,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}),
            (22, 5, 2, 3),
        ),
        (
            json!({"input_tokens":17,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}),
            json!({"input_tokens":0,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}),
            (22, 5, 2, 3),
        ),
        (
            json!({"input_tokens":17,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}),
            json!({"input_tokens":99,"output_tokens":5,"cache_read_input_tokens":88,"cache_creation_input_tokens":77}),
            (22, 5, 2, 3),
        ),
        (
            json!({"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}),
            json!({"input_tokens":null,"output_tokens":5,"cache_read_input_tokens":-1,"cache_creation_input_tokens":"3"}),
            (0, 5, 0, 0),
        ),
    ] {
        let source = format!(
            "event: message_start\ndata: {}\n\nevent: content_block_delta\ndata: {}\n\nevent: message_delta\ndata: {}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n",
            json!({"type":"message_start","message":{"id":"msg_usage","model":"fixture-model","usage":start}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":final_usage}),
        );
        for target in [
            AiProtocol::OpenAiChat,
            AiProtocol::OpenAiResponses,
            AiProtocol::GeminiNative,
        ] {
            let output = collect_stream(
                ConversionRoute::new(AiProtocol::AnthropicMessages, target),
                source.clone(),
            );
            let values = sse_data_values(&output);
            assert!(output.contains("hi"), "text must survive: {output}");
            let (prompt, completion, cached, written) = expected;
            match target {
                AiProtocol::OpenAiChat => {
                    let usage = &values
                        .iter()
                        .find(|value| value.get("usage").is_some())
                        .unwrap()["usage"];
                    assert_eq!(usage["prompt_tokens"], prompt);
                    assert_eq!(usage["completion_tokens"], completion);
                    assert_eq!(
                        usage["prompt_tokens_details"]["cached_tokens"]
                            .as_u64()
                            .unwrap_or(0),
                        cached
                    );
                    if written > 0 {
                        assert_eq!(
                            usage["prompt_tokens_details"]["cache_write_tokens"],
                            written
                        );
                    }
                    assert_eq!(occurrence_count(&output, "[DONE]"), 1);
                }
                AiProtocol::OpenAiResponses => {
                    let completed: Vec<_> = values
                        .iter()
                        .filter(|value| value["type"] == "response.completed")
                        .collect();
                    assert_eq!(completed.len(), 1);
                    let usage = &completed[0]["response"]["usage"];
                    assert_eq!(usage["input_tokens"], prompt);
                    assert_eq!(usage["output_tokens"], completion);
                    assert_eq!(usage["total_tokens"], prompt + completion);
                    assert_eq!(usage["input_tokens_details"]["cached_tokens"], cached);
                    if written > 0 {
                        assert_eq!(
                            usage["input_tokens_details"]["cache_write_tokens"],
                            written
                        );
                    }
                }
                AiProtocol::GeminiNative => {
                    let usage = &values
                        .iter()
                        .find(|value| value.get("usageMetadata").is_some())
                        .unwrap()["usageMetadata"];
                    assert_eq!(usage["promptTokenCount"], prompt);
                    assert_eq!(usage["candidatesTokenCount"], completion);
                    assert_eq!(usage["totalTokenCount"], prompt + completion);
                    if cached > 0 {
                        assert_eq!(usage["cachedContentTokenCount"], cached);
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn anthropic_final_usage_snapshot_wins_across_multiple_deltas() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_multi_usage","model":"fixture-model","usage":{"input_tokens":0,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":111,"output_tokens":3,"cache_read_input_tokens":4}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":62765,"output_tokens":200,"cache_read_input_tokens":9,"cache_creation_input_tokens":6}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 62765_u64 + 9 + 6);
    assert_eq!(usage["completion_tokens"], 200);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 9);
    assert_eq!(usage["prompt_tokens_details"]["cache_write_tokens"], 6);
    assert!(output.contains("hi"));
    assert_eq!(occurrence_count(&output, "[DONE]"), 1);
}

#[test]
fn anthropic_smaller_delta_input_corrects_context_estimate() {
    // Some upstreams report the whole context window in `message_start`
    // (26,161) while `message_delta` carries the corrected fresh input (6,737)
    // plus the real cache read count. The correction and its cache counters must
    // win together, otherwise the cache hit rate is undercounted.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_corrected_usage","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":18000,"cache_creation_input_tokens":0,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":6737,"cache_read_input_tokens":51968,"cache_creation_input_tokens":0,"output_tokens":200}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 6737_u64 + 51968);
    assert_eq!(usage["completion_tokens"], 200);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 51968);
    assert!(output.contains("hi"));
    assert_eq!(occurrence_count(&output, "[DONE]"), 1);
}

#[test]
fn anthropic_corrected_delta_input_keeps_start_cache_when_delta_omits_it() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_corrected_partial","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":51968,"cache_creation_input_tokens":100,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":6737,"output_tokens":10}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 6737_u64 + 51968 + 100);
    assert_eq!(usage["completion_tokens"], 10);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 51968);
    assert_eq!(usage["prompt_tokens_details"]["cache_write_tokens"], 100);
}

#[test]
fn anthropic_corrected_delta_input_ignores_illegal_cache_values() {
    // A corrected block must not let malformed cache values through: the
    // downstream mapping reads `.as_u64().unwrap_or(0)`, so a negative or
    // string value would silently zero the valid `message_start` count.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_illegal_cache","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":18000,"cache_creation_input_tokens":500,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":6737,"cache_read_input_tokens":-1,"cache_creation_input_tokens":"500","output_tokens":200}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 6737_u64 + 18000 + 500);
    assert_eq!(usage["completion_tokens"], 200);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 18000);
    assert_eq!(usage["prompt_tokens_details"]["cache_write_tokens"], 500);
}

#[test]
fn anthropic_corrected_delta_adopts_explicit_zero_cache_count() {
    // An explicit `0` in the corrected snapshot is a real measurement (the
    // upstream says nothing was cached), so it clears the start estimate; only
    // an omitted field keeps the start value. Same rule as cc-switch.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_zero_cache","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":18000,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":6737,"cache_read_input_tokens":0,"output_tokens":200}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 6737);
    assert_eq!(usage["completion_tokens"], 200);
    // A zero cache count is omitted from the details object entirely, so read
    // the effective value rather than requiring the key.
    assert_eq!(
        usage["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0),
        0
    );
}

#[test]
fn anthropic_stale_delta_block_does_not_overwrite_corrected_cache() {
    // The second delta repeats the context estimate (larger than the corrected
    // input), so the whole block is stale: its cache count belongs to the same
    // outdated snapshot and must not replace the corrected one.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_stale_delta","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":0,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":6737,"cache_read_input_tokens":51968,"output_tokens":50}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":26161,"cache_read_input_tokens":18000,"output_tokens":200}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 6737_u64 + 51968);
    assert_eq!(usage["completion_tokens"], 200);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 51968);
}

#[test]
fn anthropic_repeated_corrected_input_adopts_final_cache_counters() {
    // A later delta may repeat the corrected input while carrying the final
    // cache counters (progress deltas often omit them). The repeat must be
    // adopted instead of being dropped as a duplicate.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_repeat_input","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":18000,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":6737,"output_tokens":50}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":6737,"cache_read_input_tokens":51968,"output_tokens":200}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 6737_u64 + 51968);
    assert_eq!(usage["completion_tokens"], 200);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 51968);
}

#[test]
fn anthropic_uncorrected_equal_delta_input_keeps_start_counts() {
    // Without a prior correction an equal input is not a correction signal: the
    // block is ignored so a stale snapshot cannot rewrite the start counts.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_equal_input","model":"fixture-model","usage":{"input_tokens":26161,"cache_read_input_tokens":18000,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":26161,"cache_read_input_tokens":100,"output_tokens":200}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 26161_u64 + 18000);
    assert_eq!(usage["completion_tokens"], 200);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 18000);
}

#[test]
fn anthropic_equal_delta_input_backfills_zero_start_cache_counters() {
    // Vertex shape: the start repeats the authoritative input but leaves the
    // cache bucket empty; the trailing equal-input block carries the real
    // cache read. The converted usage must take input and cache from this one
    // snapshot instead of dropping the block as stale.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_equal_fill","model":"fixture-model","usage":{"input_tokens":25979,"cache_read_input_tokens":0,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":25979,"cache_read_input_tokens":42870,"output_tokens":985}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 25979_u64 + 42870);
    assert_eq!(usage["completion_tokens"], 985);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 42870);
}

#[test]
fn anthropic_zero_input_delta_keeps_final_cache_counters() {
    // A fully cached turn reports `input_tokens: 0` in the final delta. That is
    // a placeholder, not a stale block, so its cache read is still adopted.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_full_cache_hit","model":"fixture-model","usage":{"input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":0,"cache_read_input_tokens":50000,"output_tokens":20}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 50000);
    assert_eq!(usage["completion_tokens"], 20);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 50000);
}

#[test]
fn anthropic_usage_without_message_start_still_keeps_delta_counts() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":17,"output_tokens":5,"cache_read_input_tokens":2}}

event: message_stop
data: {"type":"message_stop"}

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let usage = &values
        .iter()
        .find(|value| value.get("usage").is_some())
        .unwrap()["usage"];
    assert_eq!(usage["prompt_tokens"], 19);
    assert_eq!(usage["completion_tokens"], 5);
    assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 2);
}

#[test]
fn anthropic_message_start_usage_merges_into_chat_usage() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_usage","model":"claude","usage":{"input_tokens":17,"cache_creation_input_tokens":3,"cache_read_input_tokens":2}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}

event: message_stop
data: {"type":"message_stop"}

"#
            .to_string(),
        );
    let values = sse_data_values(&output);
    let usage_chunk = values
        .iter()
        .find(|value| value.get("usage").is_some())
        .expect("chat usage chunk from anthropic source");
    // input(17) + cache_read(2) + cache_write(3) = 22 prompt tokens
    assert_eq!(usage_chunk["usage"]["prompt_tokens"], 22);
    assert_eq!(usage_chunk["usage"]["completion_tokens"], 5);
    assert_eq!(
        usage_chunk["usage"]["prompt_tokens_details"]["cached_tokens"],
        2
    );
    assert_eq!(
        usage_chunk["usage"]["prompt_tokens_details"]["cache_write_tokens"],
        3
    );
}

#[test]
fn anthropic_thinking_tokens_reach_chat_and_responses_stream_usage() {
    let wire = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_think","model":"claude","usage":{"input_tokens":17,"cache_creation_input_tokens":3,"cache_read_input_tokens":2,"output_tokens":1}}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hi"}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":40,"output_tokens_details":{"thinking_tokens":25}}}

event: message_stop
data: {"type":"message_stop"}

"#
    .to_string();

    let chat_output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        wire.clone(),
    );
    let chat_values = sse_data_values(&chat_output);
    let chat_usage = chat_values
        .iter()
        .find_map(|value| value.get("usage").filter(|usage| !usage.is_null()))
        .expect("chat usage chunk");
    assert_eq!(chat_usage["prompt_tokens"], 22);
    assert_eq!(chat_usage["completion_tokens"], 40);
    assert_eq!(
        chat_usage["completion_tokens_details"]["reasoning_tokens"],
        25
    );
    assert_eq!(chat_usage["prompt_tokens_details"]["cached_tokens"], 2);
    assert_eq!(chat_usage["prompt_tokens_details"]["cache_write_tokens"], 3);

    let responses_output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        wire,
    );
    let responses_values = sse_data_values(&responses_output);
    let completed = responses_values
        .iter()
        .find(|value| value.get("type") == Some(&json!("response.completed")))
        .expect("response.completed");
    assert_eq!(completed["response"]["usage"]["output_tokens"], 40);
    assert_eq!(completed["response"]["usage"]["input_tokens"], 22);
    assert_eq!(
        completed["response"]["usage"]["output_tokens_details"]["reasoning_tokens"],
        25
    );
}

#[test]
fn chat_stream_reasoning_tokens_render_anthropic_thinking_details() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        r#"data: {"id":"chat_think","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}

data: {"id":"chat_think","object":"chat.completion.chunk","model":"m","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":40,"total_tokens":50,"prompt_tokens_details":{"cached_tokens":2},"completion_tokens_details":{"reasoning_tokens":25}}}

data: [DONE]

"#
        .to_string(),
    );
    let values = sse_data_values(&output);
    let message_delta = values
        .iter()
        .find(|value| value.get("type") == Some(&json!("message_delta")))
        .expect("message_delta");
    assert_eq!(message_delta["usage"]["output_tokens"], 40);
    assert_eq!(
        message_delta["usage"]["output_tokens_details"]["thinking_tokens"],
        25
    );
    assert_eq!(message_delta["usage"]["input_tokens"], 8);
    assert_eq!(message_delta["usage"]["cache_read_input_tokens"], 2);
}

#[test]
fn gemini_function_call_finish_maps_to_tool_calls_for_chat() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
            r#"data: {"responseId":"g1","modelVersion":"m","candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"lookup","args":{"q":"1"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":2,"totalTokenCount":11}}

"#
            .to_string(),
        );
    let values = sse_data_values(&output);
    assert!(
        values.iter().any(|value| {
            value
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                == Some("tool_calls")
        }),
        "Gemini functionCall + STOP must finish as tool_calls; output={output}"
    );
    let usage_chunk = values
        .iter()
        .find(|value| value.get("usage").is_some())
        .expect("usage chunk");
    assert_eq!(usage_chunk["usage"]["prompt_tokens"], 9);
    assert_eq!(usage_chunk["usage"]["completion_tokens"], 2);
}

#[test]
fn gemini_stream_preserves_identical_deltas_and_accepts_growing_snapshots() {
    for (pieces, expected) in [
        (vec!["_", "_", "AITB", "_", "_"], "__AITB__"),
        (vec!["ha", "ha", "!"], "haha!"),
        (vec!["H", "He", "Hello"], "Hello"),
    ] {
        let mut wire = String::new();
        for piece in pieces {
            wire.push_str(&format!("data: {}\n\n", json!({"responseId":"gemini-repeat","candidates":[{"content":{"parts":[{"text":piece},{"text":piece,"thought":true}]}}]})));
        }
        wire.push_str("data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n");
        let output = collect_stream(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
            wire,
        );
        let values = sse_data_values(&output);
        for pointer in [
            "/choices/0/delta/content",
            "/choices/0/delta/reasoning_content",
        ] {
            let text = values
                .iter()
                .filter_map(|value| value.pointer(pointer).and_then(Value::as_str))
                .collect::<String>();
            assert_eq!(text, expected, "{pointer}");
        }
    }
}

#[test]
fn gemini_stream_empty_response_id_emits_invalid_error() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
            r#"data: {"responseId":"","modelVersion":"gemini-2.5-flash","candidates":[{"content":{"role":"model","parts":[{"text":"hello"}]}}]}

"#
            .to_string(),
        );
    let values = sse_data_values(&output);

    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["error"]["type"], "invalid_response");
    assert_eq!(
        values[0]["error"]["message"],
        "Gemini stream responseId is empty"
    );
    assert!(!output.contains("[DONE]"));
}

#[test]
fn chat_stream_to_gemini_flushes_empty_tool_arguments_on_tool_calls_finish() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            [
                r#"data: {"id":"chat_gemini_empty_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_gemini_empty_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup"}}]}}]}

"#,
                r#"data: {"id":"chat_gemini_empty_tool","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let tool_event = values
        .iter()
        .find(|value| value.to_string().contains("functionCall"))
        .expect("functionCall event");
    assert_eq!(
        tool_event["candidates"][0]["content"]["parts"][0]["functionCall"]["args"],
        json!({})
    );
    assert_eq!(occurrence_count(&output, "finishReason"), 1);
}

#[test]
fn chat_stream_max_tokens_finish_maps_to_gemini_max_tokens() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        [
            r#"data: {"id":"chat_len","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant","content":"hi"}}]}

"#,
            r#"data: {"id":"chat_len","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"max_tokens"}]}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    assert!(
        output.contains("\"finishReason\":\"MAX_TOKENS\""),
        "max_tokens finish must map to MAX_TOKENS for Gemini target: {output}"
    );
}

#[test]
fn gemini_target_chunk_without_start_uses_fallback_response_id() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::GeminiNative,
    ));
    // No `role:"assistant"` delta, so the Chat source never emits Start.
    let output = push_stream_chunk(
        &mut kernel,
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
    );
    let values = sse_data_values(&output);
    assert_eq!(values[0]["responseId"], "gemini_gateway");
    assert!(
        values[0].get("modelVersion").is_none(),
        "empty model must be omitted, not written as an empty string: {output}"
    );
}

#[test]
fn responses_custom_tool_stream_to_gemini_wraps_raw_input() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        [
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_patch","model":"gpt-5","status":"in_progress","output":[]}}

"#,
            r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"type":"custom_tool_call","id":"ctc_1","call_id":"call_patch","name":"apply_patch","input":""}}

"#,
            r#"event: response.custom_tool_call_input.delta
data: {"type":"response.custom_tool_call_input.delta","item_id":"ctc_1","output_index":0,"delta":"*** Begin Patch\n*** End Patch"}

"#,
            r#"event: response.custom_tool_call_input.done
data: {"type":"response.custom_tool_call_input.done","item_id":"ctc_1","output_index":0,"input":"*** Begin Patch\n*** End Patch"}

"#,
            r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_patch","model":"gpt-5","status":"completed","output":[]}}

"#,
        ]
        .concat(),
    );
    let values = sse_data_values(&output);
    let function_call = values
        .iter()
        .find_map(|value| value.pointer("/candidates/0/content/parts/0/functionCall"))
        .expect("custom tool must surface as a Gemini functionCall");
    assert_eq!(function_call["name"], "apply_patch");
    assert_eq!(
        function_call["args"],
        json!({"input": "*** Begin Patch\n*** End Patch"})
    );
}

#[test]
fn chat_stream_to_anthropic_tool_use_start_includes_empty_input() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_tool","model":"model-a","choices":[{"index":0,"delta":{"content":"I'll read it."}}]}

"#,
                r#"data: {"id":"chat_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a.txt\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_tool","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"completion_tokens":3}}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );

    let values = sse_data_values(&output);
    let message_start = values
        .iter()
        .find(|value| value["type"] == "message_start")
        .expect("message start");
    let text_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("text")
        })
        .expect("text start");
    let text_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop" && value["index"] == 0)
        .expect("text stop");
    let tool_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use")
        })
        .expect("tool start");
    let tool_delta = values
        .iter()
        .find(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("input_json_delta")
        })
        .expect("tool arguments delta");
    let message_delta = values
        .iter()
        .find(|value| value["type"] == "message_delta")
        .expect("message delta");

    assert_eq!(
        message_start["message"]["usage"],
        json!({
            "input_tokens": 1,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 1
        })
    );
    assert!(text_start < text_stop);
    assert!(text_stop < tool_start);
    assert_eq!(
        values[tool_start]["content_block"],
        json!({"type": "tool_use", "id": "call_1", "name": "read_file", "input": {}})
    );
    assert_eq!(
        tool_delta
            .pointer("/delta/partial_json")
            .and_then(Value::as_str),
        Some("{\"path\":\"a.txt\"}")
    );
    assert_eq!(
        message_delta["usage"],
        json!({
            "input_tokens": 0,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 3
        })
    );
    assert_eq!(occurrence_count(&output, "event: message_stop"), 1);
}

#[test]
fn chat_stream_to_anthropic_keeps_tool_finish_when_upstream_sends_stop() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_tool_stop","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_tool_stop","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a.txt\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_tool_stop","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let message_delta = values
        .iter()
        .find(|value| value["type"] == "message_delta")
        .expect("message delta");

    assert_eq!(message_delta["delta"]["stop_reason"], "tool_use");
    assert_eq!(occurrence_count(&output, "event: message_stop"), 1);
}

#[test]
fn chat_stream_to_anthropic_waits_for_usage_only_chunk_before_message_stop() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::AnthropicMessages,
    ));

    let start = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_usage","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
    );
    assert!(start.contains("event: message_start"));

    let text = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_usage","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#,
    );
    assert!(text.contains("event: content_block_start"));
    assert!(text.contains("event: content_block_delta"));

    let finish = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_usage","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
    );
    assert!(finish.contains("event: content_block_stop"));
    assert!(!finish.contains("event: message_delta"));
    assert!(!finish.contains("event: message_stop"));

    let usage = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_usage","model":"model-a","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13,"prompt_tokens_details":{"cached_tokens":2}}}

"#,
    );
    let values = sse_data_values(&usage);
    assert_eq!(values.len(), 2);
    assert_eq!(values[0]["type"], "message_delta");
    assert_eq!(values[0]["delta"]["stop_reason"], "end_turn");
    assert_eq!(
        values[0]["usage"],
        json!({
            "input_tokens": 8,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 2,
            "output_tokens": 3
        })
    );
    assert_eq!(values[1]["type"], "message_stop");
    assert!(finish_stream(&mut kernel).is_empty());
}

#[test]
fn chat_stream_to_anthropic_closes_previous_tool_before_next_tool() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_parallel_tools","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_parallel_tools","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_city","type":"function","function":{"name":"get_user_city","arguments":"{\"user_id\":\"123\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_parallel_tools","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_language","type":"function","function":{"name":"get_user_language","arguments":"{\"user_id\":\"123\"}"}}]}}]}

"#,
                r#"data: {"id":"chat_parallel_tools","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                r#"data: {"id":"chat_parallel_tools","model":"model-a","choices":[],"usage":{"prompt_tokens":1,"completion_tokens":49,"total_tokens":50}}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let first_tool_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value["index"] == 0
                && value.pointer("/content_block/id").and_then(Value::as_str) == Some("call_city")
        })
        .expect("first tool start");
    let first_tool_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop" && value["index"] == 0)
        .expect("first tool stop");
    let second_tool_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value["index"] == 1
                && value.pointer("/content_block/id").and_then(Value::as_str)
                    == Some("call_language")
        })
        .expect("second tool start");
    let second_tool_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop" && value["index"] == 1)
        .expect("second tool stop");
    let message_delta = values
        .iter()
        .position(|value| value["type"] == "message_delta")
        .expect("message delta");

    assert!(first_tool_start < first_tool_stop);
    assert!(first_tool_stop < second_tool_start);
    assert!(second_tool_start < second_tool_stop);
    assert!(second_tool_stop < message_delta);
    assert_eq!(occurrence_count(&output, "event: content_block_start"), 2);
    assert_eq!(occurrence_count(&output, "event: content_block_stop"), 2);
    assert_eq!(occurrence_count(&output, "event: message_stop"), 1);
}

#[test]
fn anthropic_sse_defers_signature_until_thinking_block_close() {
    let signature = anthropic_signature_fixture("stream-signature");
    let signature_chunk = [
            r#"data: {"id":"chat_sig","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":""#,
            signature.as_str(),
            r#""}}]}

"#,
        ]
        .concat();
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_sig","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                signature_chunk.as_str(),
                r#"data: {"id":"chat_sig","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"Think"}}]}

"#,
                r#"data: {"id":"chat_sig","model":"model-a","choices":[{"index":0,"delta":{"content":"Answer"}}]}

"#,
                r#"data: {"id":"chat_sig","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );

    let values = sse_data_values(&output);
    let signature_index = values
        .iter()
        .position(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta")
        })
        .expect("signature delta");
    let thinking_stop_index = values
        .iter()
        .position(|value| value["type"] == "content_block_stop" && value["index"] == 0)
        .expect("thinking stop");
    let text_start_index = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("text")
        })
        .expect("text start");

    assert_eq!(
        values[signature_index]
            .pointer("/delta/signature")
            .and_then(Value::as_str),
        Some(signature.as_str())
    );
    assert!(signature_index < thinking_stop_index);
    assert!(thinking_stop_index < text_start_index);
}

#[test]
fn anthropic_sse_signature_only_creates_synthetic_thinking_block() {
    let signature = anthropic_signature_fixture("signature-only");
    let signature_chunk = [
            r#"data: {"id":"chat_sig_only","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":""#,
            signature.as_str(),
            r#""}}]}

"#,
        ]
        .concat();
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_sig_only","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                signature_chunk.as_str(),
                r#"data: {"id":"chat_sig_only","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let thinking_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("thinking")
        })
        .expect("synthetic thinking start");
    let signature_delta = values
        .iter()
        .position(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta")
        })
        .expect("signature delta");
    let thinking_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop")
        .expect("thinking stop");

    assert!(thinking_start < signature_delta);
    assert!(signature_delta < thinking_stop);
    assert_eq!(
        values[signature_delta]
            .pointer("/delta/signature")
            .and_then(Value::as_str),
        Some(signature.as_str())
    );
}

#[test]
fn anthropic_sse_signature_before_text_creates_synthetic_thinking_before_text() {
    let signature = anthropic_signature_fixture("signature-before-text");
    let signature_chunk = [
            r#"data: {"id":"chat_sig_text","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":""#,
            signature.as_str(),
            r#""}}]}

"#,
        ]
        .concat();
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_sig_text","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                signature_chunk.as_str(),
                r#"data: {"id":"chat_sig_text","model":"model-a","choices":[{"index":0,"delta":{"content":"Answer"}}]}

"#,
                r#"data: {"id":"chat_sig_text","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );

    let values = sse_data_values(&output);
    let signature_delta = values
        .iter()
        .position(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta")
        })
        .expect("signature delta");
    let thinking_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop" && value["index"] == 0)
        .expect("thinking stop");
    let text_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("text")
        })
        .expect("text start");

    assert_eq!(
        values[signature_delta]
            .pointer("/delta/signature")
            .and_then(Value::as_str),
        Some(signature.as_str())
    );
    assert!(signature_delta < thinking_stop);
    assert!(thinking_stop < text_start);
}

#[test]
fn anthropic_sse_signature_before_tool_creates_synthetic_thinking_before_tool() {
    let signature = anthropic_signature_fixture("signature-before-tool");
    let signature_chunk = [
            r#"data: {"id":"chat_sig_tool","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":""#,
            signature.as_str(),
            r#""}}]}

"#,
        ]
        .concat();
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_sig_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                signature_chunk.as_str(),
                r#"data: {"id":"chat_sig_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}}]}

"#,
                r#"data: {"id":"chat_sig_tool","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );

    let values = sse_data_values(&output);
    let signature_delta = values
        .iter()
        .position(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta")
        })
        .expect("signature delta");
    let thinking_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop" && value["index"] == 0)
        .expect("thinking stop");
    let tool_start = values
        .iter()
        .position(|value| {
            value["type"] == "content_block_start"
                && value.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use")
        })
        .expect("tool start");

    assert_eq!(
        values[signature_delta]
            .pointer("/delta/signature")
            .and_then(Value::as_str),
        Some(signature.as_str())
    );
    assert!(signature_delta < thinking_stop);
    assert!(thinking_stop < tool_start);
}

#[test]
fn anthropic_sse_signature_after_thinking_flushes_on_finish() {
    let signature = anthropic_signature_fixture("signature-finish");
    let signature_chunk = [
            r#"data: {"id":"chat_sig_finish","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":""#,
            signature.as_str(),
            r#""}}]}

"#,
        ]
        .concat();
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            [
                r#"data: {"id":"chat_sig_finish","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_sig_finish","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"Think"}}]}

"#,
                signature_chunk.as_str(),
                r#"data: {"id":"chat_sig_finish","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );

    let values = sse_data_values(&output);
    let thinking_delta = values
        .iter()
        .position(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("thinking_delta")
        })
        .expect("thinking delta");
    let signature_delta = values
        .iter()
        .position(|value| {
            value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta")
        })
        .expect("signature delta");
    let thinking_stop = values
        .iter()
        .position(|value| value["type"] == "content_block_stop")
        .expect("thinking stop");

    assert!(thinking_delta < signature_delta);
    assert!(signature_delta < thinking_stop);
}

#[test]
fn chat_sse_target_skips_pure_signature_events() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
            [
                r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_sig","model":"model-a"}}

"#,
                r#"event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQanthropic-stream"}}

"#,
                r#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":0}}

"#,
                r#"event: message_stop
data: {"type":"message_stop"}

"#,
            ]
            .concat(),
        );

    assert!(!output.contains("reasoning_signature"));
    assert!(!output.contains("EqQanthropic-stream"));
    assert_eq!(occurrence_count(&output, "data: [DONE]"), 1);
}

#[test]
fn responses_sse_target_preserves_encrypted_only_reasoning() {
    let encrypted_content = openai_responses_heuristic_signature();
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_enc","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#
                .to_string(),
                format!(
                    r#"data: {{"id":"chat_enc","model":"model-a","choices":[{{"index":0,"delta":{{"reasoning_signature":"{encrypted_content}"}}}}]}}

"#,
                ),
                r#"data: {"id":"chat_enc","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#
                .to_string(),
                "data: [DONE]\n\n".to_string(),
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let done = values
        .iter()
        .find(|value| value["type"] == "response.output_item.done")
        .expect("reasoning done");
    assert_eq!(done["item"]["type"], "reasoning");
    assert_eq!(done["item"]["summary"], json!([]));
    assert_eq!(
        done["item"]["encrypted_content"],
        encrypted_content.as_str()
    );
}

#[test]
fn responses_sse_target_preserves_marked_encrypted_only_reasoning() {
    let marked_signature =
        format!("ai-toolbox.sig.openai_responses:{OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT}");
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
            [
                r#"data: {"id":"chat_marked_enc","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#
                .to_string(),
                format!(
                    r#"data: {{"id":"chat_marked_enc","model":"model-a","choices":[{{"index":0,"delta":{{"reasoning_signature":"{marked_signature}"}}}}]}}

"#,
                ),
                r#"data: {"id":"chat_marked_enc","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#
                .to_string(),
                "data: [DONE]\n\n".to_string(),
            ]
            .concat(),
        );
    let values = sse_data_values(&output);
    let done = values
        .iter()
        .find(|value| value["type"] == "response.output_item.done")
        .expect("reasoning done");
    assert_eq!(done["item"]["type"], "reasoning");
    assert_eq!(done["item"]["summary"], json!([]));
    assert_eq!(
        done["item"]["encrypted_content"],
        OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    );
}

#[test]
fn responses_sse_encrypted_content_does_not_leak_to_other_targets() {
    let encrypted_content = OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT;
    let input = [
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_enc","model":"model-a","output":[]}}

"#
            .to_string(),
            r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}

"#
            .to_string(),
            format!(
                r#"event: response.output_item.done
data: {{"type":"response.output_item.done","output_index":0,"item":{{"id":"rs_1","type":"reasoning","summary":[],"encrypted_content":"{encrypted_content}"}}}}

"#,
            ),
            r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_enc","model":"model-a","status":"completed","output":[]}}

"#
            .to_string(),
        ]
        .concat();

    let anthropic = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        input.clone(),
    );
    assert!(!anthropic.contains(encrypted_content));
    let anthropic_values = sse_data_values(&anthropic);
    let signature = anthropic_values
        .iter()
        .find_map(|value| {
            (value["type"] == "content_block_delta"
                && value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta"))
            .then(|| value.pointer("/delta/signature").and_then(Value::as_str))
            .flatten()
        })
        .unwrap_or_else(|| panic!("expected versioned signature_delta: {anthropic}"));
    assert!(signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    let restored_item = json!({
        "id": "rs_1",
        "type": "reasoning",
        "summary": [],
        "encrypted_content": encrypted_content
    });
    assert_eq!(
        decode_responses_reasoning_item(signature),
        Some(restored_item.clone())
    );
    let replay = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5.2",
            "max_tokens": 1024,
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "thinking": "", "signature": signature},
                        {"type": "tool_use", "id": "call_1", "name": "lookup", "input": {}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "call_1", "content": "ok"}
                    ]
                }
            ]
        }),
    )
    .unwrap();
    assert_eq!(replay["input"][0], restored_item);

    let gemini = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        input,
    );
    assert!(!gemini.contains("thoughtSignature"));
    assert!(!gemini.contains(encrypted_content));
}

#[test]
fn gemini_sse_target_restores_reasoning_and_tool_signatures_from_matching_marker() {
    let reasoning_output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            [
                r#"data: {"id":"chat_gemini_sig","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_gemini_sig","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":"CgR0ZXN0"}}]}

"#,
                r#"data: {"id":"chat_gemini_sig","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"Think"}}]}

"#,
                r#"data: {"id":"chat_gemini_sig","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    assert!(reasoning_output.contains(r#""thoughtSignature":"CgR0ZXN0""#));

    let tool_output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            [
                r#"data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
                r#"data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":"CgR0ZXN0"}}]}

"#,
                r#"data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}}]}

"#,
                r#"data: {"id":"chat_gemini_tool","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );
    assert!(tool_output.contains(r#""functionCall""#));
    assert!(tool_output.contains(r#""thoughtSignature":"CgR0ZXN0""#));
}

#[test]
fn gemini_sse_target_skips_finish_only_signature_without_reasoning_or_tool() {
    let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            [
                r#"data: {"id":"chat_gemini_finish_sig","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant","content":"OK"}}]}

"#,
                r#"data: {"id":"chat_gemini_finish_sig","model":"model-a","choices":[{"index":0,"delta":{"reasoning_signature":"CgR0ZXN0"},"finish_reason":"stop"}]}

"#,
                "data: [DONE]\n\n",
            ]
            .concat(),
        );

    assert!(output.contains(r#""text":"OK""#));
    assert!(output.contains(r#""finishReason":"STOP""#));
    assert!(!output.contains("thoughtSignature"));
}

#[test]
fn gemini_native_tools_and_uppercase_schema_are_preserved() {
    let llm = gemini_request_to_llm(json!({
        "contents": [{"role": "user", "parts": [{"text": "search"}]}],
        "tools": [
            {
                "functionDeclarations": [{
                    "name": "lookup",
                    "parameters": {
                        "type": "OBJECT",
                        "properties": {
                            "query": {"type": "STRING"}
                        }
                    }
                }]
            },
            {"googleSearch": {}},
            {"codeExecution": {}},
            {"urlContext": {}}
        ]
    }));
    let function_tool = llm
        .tools
        .iter()
        .find(|tool| tool.tool_type == "function")
        .unwrap();
    assert_eq!(
        function_tool
            .function
            .as_ref()
            .unwrap()
            .parameters
            .as_ref()
            .unwrap()["type"],
        "object"
    );
    assert_eq!(
        function_tool
            .function
            .as_ref()
            .unwrap()
            .parameters
            .as_ref()
            .unwrap()["properties"]["query"]["type"],
        "string"
    );
    assert!(llm
        .tools
        .iter()
        .any(|tool| tool.tool_type == TOOL_TYPE_GOOGLE_SEARCH));
    assert!(llm
        .tools
        .iter()
        .any(|tool| tool.tool_type == TOOL_TYPE_GOOGLE_CODE_EXECUTION));
    assert!(llm
        .tools
        .iter()
        .any(|tool| tool.tool_type == TOOL_TYPE_GOOGLE_URL_CONTEXT));

    let gemini = llm_request_to_gemini(llm);
    let tools = gemini["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool.get("googleSearch").is_some()));
    assert!(tools.iter().any(|tool| tool.get("codeExecution").is_some()));
    assert!(tools.iter().any(|tool| tool.get("urlContext").is_some()));
    assert_eq!(
        tools[0]["functionDeclarations"][0]["parameters"]["properties"]["query"]["type"],
        "string"
    );
}

#[test]
fn gemini_outbound_empty_function_schema_uses_object_with_properties() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "call tools"}],
            "tools": [
                {"type": "function", "function": {"name": "no_schema"}},
                {"type": "function", "function": {"name": "empty_schema", "parameters": {}}},
                {
                    "type": "function",
                    "function": {
                        "name": "kept_schema",
                        "parameters": {
                            "type": "object",
                            "properties": {"query": {"type": "string"}}
                        }
                    }
                }
            ]
        }),
    )
    .unwrap();
    let declarations = gemini["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap();

    assert_eq!(
        declarations[0]["parameters"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        declarations[1]["parameters"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        declarations[2]["parameters"]["properties"]["query"]["type"],
        "string"
    );
}

#[test]
fn gemini_outbound_rich_function_schema_uses_parameters_json_schema() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "call tools"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "lookup",
                    "parameters": {
                        "$schema": "https://json-schema.org/draft/2020-12/schema",
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "mode": {"const": "fast"},
                            "query": {"type": "string"}
                        },
                        "required": ["mode", "query"]
                    }
                }
            }]
        }),
    )
    .unwrap();
    let declaration = &gemini["tools"][0]["functionDeclarations"][0];

    assert!(declaration.get("parameters").is_none());
    assert!(declaration.get("parametersJsonSchema").is_some());
    assert!(declaration["parametersJsonSchema"].get("$schema").is_none());
    assert_eq!(
        declaration["parametersJsonSchema"]["additionalProperties"],
        false
    );
    assert_eq!(
        declaration["parametersJsonSchema"]["properties"]["mode"]["const"],
        "fast"
    );
}

#[test]
fn gemini_outbound_root_union_schema_keeps_its_json_schema_structure() {
    let one_of = json!({
        "oneOf": [
            {"type": "object", "properties": {"text": {"const": "a"}}},
            {"type": "object", "properties": {"number": {"type": "number"}}}
        ]
    });
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "union_tool", "parameters": one_of}
            }]
        }),
    )
    .unwrap();
    let declaration = &gemini["tools"][0]["functionDeclarations"][0];
    assert!(declaration.get("parameters").is_none(), "{declaration}");
    let schema = &declaration["parametersJsonSchema"];
    assert!(schema.get("type").is_none(), "{schema}");
    assert!(schema.get("properties").is_none(), "{schema}");
    assert_eq!(schema["oneOf"][0]["properties"]["text"]["const"], "a");

    // A root `anyOf` whose branches are all legacy keywords must still use
    // `parametersJsonSchema`: there is no root object shape to normalize.
    let any_of = json!({
        "$id": "https://example.com/schema",
        "anyOf": [
            {"type": "object", "properties": {"a": {"type": "string"}}},
            {"type": "object", "properties": {"b": {"type": "number"}}}
        ]
    });
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "any_tool", "parameters": any_of}
            }]
        }),
    )
    .unwrap();
    let declaration = &gemini["tools"][0]["functionDeclarations"][0];
    assert!(declaration.get("parameters").is_none(), "{declaration}");
    let schema = &declaration["parametersJsonSchema"];
    assert!(schema.get("type").is_none(), "{schema}");
    assert!(schema.get("properties").is_none(), "{schema}");
    assert!(schema.get("$id").is_none(), "{schema}");
    assert_eq!(schema["anyOf"][0]["properties"]["a"]["type"], "string");

    let root_ref = json!({
        "$ref": "#/$defs/root",
        "$defs": {"root": {"type": "object", "properties": {"a": {"type": "string"}}}}
    });
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "ref_tool", "parameters": root_ref}
            }]
        }),
    )
    .unwrap();
    let declaration = &gemini["tools"][0]["functionDeclarations"][0];
    assert!(declaration.get("parameters").is_none(), "{declaration}");
    let schema = &declaration["parametersJsonSchema"];
    assert!(schema.get("type").is_none(), "{schema}");
    assert!(schema.get("properties").is_none(), "{schema}");
    assert_eq!(schema["$ref"], "#/$defs/root");
}

#[test]
fn gemini_remote_image_mime_uses_only_the_last_path_segment_extension() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "images"},
                    {"type": "image_url", "image_url": {"url": "https://cdn.example.com/a/b.webp?x=1"}},
                    {"type": "image_url", "image_url": {"url": "https://cdn.example.com/v1.png/raw"}},
                    {"type": "image_url", "image_url": {"url": "https://example.png"}},
                    {"type": "image_url", "image_url": {"url": "https://example.com?next=https://cdn.example.com/a.png"}},
                    {"type": "image_url", "image_url": {"url": "https://example.com#section/img.webp"}}
                ]
            }]
        }),
    )
    .unwrap();

    let file_data = gemini["contents"][0]["parts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part.get("fileData"))
        .collect::<Vec<_>>();
    assert_eq!(file_data.len(), 5, "{gemini}");
    assert_eq!(file_data[0]["mimeType"], "image/webp");
    assert!(file_data[1].get("mimeType").is_none(), "{gemini}");
    assert!(file_data[2].get("mimeType").is_none(), "{gemini}");
    assert!(file_data[3].get("mimeType").is_none(), "{gemini}");
    assert!(file_data[4].get("mimeType").is_none(), "{gemini}");
}

#[test]
fn responses_custom_tool_call_becomes_gemini_object_arguments() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-3-flash-preview",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "apply"}]},
                {
                    "type": "custom_tool_call",
                    "call_id": "call_patch",
                    "name": "apply_patch",
                    "input": "*** Begin Patch\n*** End Patch"
                }
            ],
            "tools": [{"type": "custom", "name": "apply_patch", "description": "Apply a patch"}],
            "tool_choice": {"type": "custom", "name": "apply_patch"}
        }),
    )
    .unwrap();
    let args = &gemini["contents"][1]["parts"][0]["functionCall"]["args"];
    assert!(
        args.is_object(),
        "Gemini functionCall.args must be a Struct, got {args}"
    );
    assert_eq!(args["input"], "*** Begin Patch\n*** End Patch");
    assert_eq!(gemini["toolConfig"]["functionCallingConfig"]["mode"], "ANY");
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"][0],
        "apply_patch"
    );
}

#[test]
fn responses_custom_tool_declaration_synthesizes_input_function() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-3-flash-preview",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}
            ],
            "tools": [
                {"type": "custom", "name": "apply_patch", "description": "Apply a patch"},
                {
                    "type": "function",
                    "name": "lookup",
                    "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
                }
            ],
            "tool_choice": {"type": "custom", "name": "apply_patch"}
        }),
    )
    .unwrap();
    let declarations = gemini["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap();
    let custom = declarations
        .iter()
        .find(|declaration| declaration["name"] == "apply_patch")
        .expect("Responses custom tool must be declared");
    assert_eq!(custom["description"], "Apply a patch");
    assert_eq!(
        custom["parameters"],
        json!({
            "type": "object",
            "properties": {"input": {"type": "string"}},
            "required": ["input"]
        })
    );
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"]["allowedFunctionNames"][0],
        "apply_patch"
    );
}

#[test]
fn chat_non_object_tool_arguments_become_gemini_struct() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "tool_calls": [
                    {
                        "id": "call_raw",
                        "type": "function",
                        "function": {"name": "raw", "arguments": "not json"}
                    },
                    {
                        "id": "call_array",
                        "type": "function",
                        "function": {"name": "array", "arguments": "[1,2]"}
                    }
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["contents"][1]["parts"][0]["functionCall"]["args"],
        json!({"input": "not json"})
    );
    assert_eq!(
        gemini["contents"][1]["parts"][1]["functionCall"]["args"],
        json!({"value": [1, 2]})
    );
}

#[test]
fn chat_refusal_only_message_becomes_gemini_text_part() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": null, "refusal": "I cannot help with that."}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["contents"][1]["parts"],
        json!([{"text": "I cannot help with that."}])
    );
}

#[test]
fn gemini_outbound_remote_image_infers_mime_from_extension() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [
                {"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "https://example.com/cat.PNG?size=large"}}
                ]},
                {"role": "user", "content": [
                    {"type": "image_url", "image_url": {"url": "https://example.com/download"}}
                ]}
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["contents"][0]["parts"][0]["fileData"]["mimeType"],
        "image/png"
    );
    assert!(
        gemini["contents"][1]["parts"][0]["fileData"]
            .get("mimeType")
            .is_none(),
        "unknown extension must not invent a MIME type: {gemini}"
    );
}

#[test]
fn gemini_outbound_truncates_stop_sequences_to_five() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "stop": ["a", "b", "c", "d", "e", "f", "g"]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["generationConfig"]["stopSequences"],
        json!(["a", "b", "c", "d", "e"])
    );
}

#[test]
fn gemini_outbound_normalizes_schema_roots_and_strips_ids() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [
                {"type": "function", "function": {"name": "null_schema", "parameters": null}},
                {"type": "function", "function": {"name": "typeless", "parameters": {"properties": {}}}},
                {
                    "type": "function",
                    "function": {
                        "name": "with_id",
                        "parameters": {
                            "$id": "urn:tool",
                            "type": "object",
                            "properties": {"q": {"type": "string"}}
                        }
                    }
                }
            ]
        }),
    )
    .unwrap();
    let declarations = gemini["tools"][0]["functionDeclarations"]
        .as_array()
        .unwrap();
    assert_eq!(
        declarations[0]["parameters"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        declarations[1]["parameters"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(declarations[2]["parameters"]["type"], "object");
    assert_eq!(
        declarations[2]["parameters"]["properties"]["q"]["type"],
        "string"
    );
    assert!(
        !gemini.to_string().contains("$id"),
        "schema $id must be stripped: {gemini}"
    );
}

#[test]
fn gemini_outbound_boolean_enum_uses_parameters_json_schema() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "flag",
                    "parameters": {
                        "type": "object",
                        "properties": {"enabled": {"type": "boolean", "enum": [true, false]}}
                    }
                }
            }]
        }),
    )
    .unwrap();
    let declaration = &gemini["tools"][0]["functionDeclarations"][0];
    assert!(declaration.get("parameters").is_none());
    assert_eq!(
        declaration["parametersJsonSchema"]["properties"]["enabled"]["enum"],
        json!([true, false])
    );
}

#[test]
fn gemini_outbound_strict_tool_requests_validated_mode() {
    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "lookup",
                    "strict": true,
                    "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
                }
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini["toolConfig"]["functionCallingConfig"]["mode"],
        "VALIDATED"
    );

    let none = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {
                    "name": "lookup",
                    "strict": true,
                    "parameters": {"type": "object"}
                }
            }],
            "tool_choice": "none"
        }),
    )
    .unwrap();
    assert_eq!(none["toolConfig"]["functionCallingConfig"]["mode"], "NONE");
}

#[test]
fn gemini_outbound_rejects_contents_without_turns() {
    let result = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-flash",
            "messages": [{"role": "system", "content": "system only"}]
        }),
    );
    match result {
        Err(ProtocolConversionError::Transform(message)) => {
            assert!(
                message.contains("at least one user or model turn"),
                "unexpected error message: {message}"
            );
        }
        other => panic!("system-only request must fail closed, got {other:?}"),
    }
}

#[test]
fn gemini_to_openai_chat_does_not_leak_google_private_fields() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "contents": [
                {"role": "user", "parts": [{"text": "search"}]},
                {
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "id": "call_1",
                            "name": "lookup",
                            "args": {"query": "rust"},
                            "thoughtSignature": "private-google-signature"
                        },
                        "thoughtSignature": "part-private-signature"
                    }]
                }
            ],
            "tools": [
                {
                    "functionDeclarations": [{
                        "name": "lookup",
                        "parameters": {"type": "object"}
                    }]
                },
                {"googleSearch": {}},
                {"codeExecution": {}},
                {"urlContext": {}}
            ]
        }),
    )
    .unwrap();
    let body = chat.to_string();

    assert!(chat["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|tool| { tool["type"] == "function" && tool.get("function").is_some() }));
    assert!(!body.contains("thoughtSignature"));
    assert!(!body.contains("thought_signature"));
    assert!(!body.contains("googleSearch"));
    assert!(!body.contains("codeExecution"));
    assert!(!body.contains("urlContext"));
    assert!(!body.contains("private-google-signature"));
}

#[test]
fn openai_chat_stream_target_injects_include_usage_only_for_streaming_requests() {
    let streaming = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "claude-sonnet-4-6",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
            "max_tokens": 64
        }),
    )
    .unwrap();
    assert_eq!(streaming["stream_options"]["include_usage"], true);

    let non_streaming = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        json!({
            "model": "claude-sonnet-4-6",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false,
            "max_tokens": 64
        }),
    )
    .unwrap();
    assert!(non_streaming.get("stream_options").is_none());
}

#[test]
fn responses_custom_tool_extension_is_preserved_for_chat_roundtrip() {
    let (chat, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        read_fixture_json("openai_responses/custom_tool.request.json"),
    )
    .unwrap();

    assert!(context.is_empty());
    let tools = chat["tools"].as_array().unwrap();
    assert!(tools
        .iter()
        .any(|tool| tool["type"] == TOOL_TYPE_RESPONSES_CUSTOM_TOOL));
    assert!(chat["messages"].as_array().unwrap().iter().any(|message| {
        message
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|tool_calls| {
                tool_calls
                    .iter()
                    .any(|tool_call| tool_call["type"] == TOOL_TYPE_RESPONSES_CUSTOM_TOOL)
            })
    }));
}

#[test]
fn responses_namespace_tool_requires_chat_context_without_tool_search() {
    let (chat, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "input": "Use Gmail search.",
            "tools": [{
                "type": "namespace",
                "name": "gmail",
                "tools": [{
                    "type": "function",
                    "name": "search",
                    "description": "Search Gmail",
                    "parameters": {"type": "object"}
                }]
            }]
        }),
    )
    .unwrap();

    assert!(!context.is_empty());
    assert_eq!(chat["tools"][0]["function"]["name"], "gmail__search");

    let responses = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "id": "chatcmpl_namespace",
            "object": "chat.completion",
            "created": 1,
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_search",
                        "type": "function",
                        "function": {
                            "name": "gmail__search",
                            "arguments": "{\"query\":\"in:inbox\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }),
        Some(&context),
    )
    .unwrap();

    assert_eq!(responses["output"][0]["namespace"], "gmail");
    assert_eq!(responses["output"][0]["name"], "search");
}

#[test]
fn codex_context_request_exposes_tool_search_and_namespace_tools_for_chat() {
    let request = json!({
        "model": "gpt-5.4",
        "tools": [{"type": "tool_search"}],
        "input": [
            {
                "type": "tool_search_call",
                "call_id": "call_tool_search_1",
                "status": "completed",
                "execution": "client",
                "arguments": {"query": "Gmail search emails", "limit": 5}
            },
            {
                "type": "tool_search_output",
                "call_id": "call_tool_search_1",
                "status": "completed",
                "execution": "client",
                "tools": [{
                    "type": "namespace",
                    "name": "mcp__codex_apps__gmail",
                    "tools": [{
                        "type": "function",
                        "name": "_search_emails",
                        "description": "Search Gmail.",
                        "parameters": {"type": "object"}
                    }]
                }]
            },
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "Search unread inbox mail."}]
            }
        ]
    });

    let (chat, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        request,
    )
    .unwrap();

    assert!(!context.is_empty());
    let tool_names = chat["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .collect::<Vec<_>>();
    assert!(tool_names.contains(&"tool_search"));
    assert!(tool_names.contains(&"mcp__codex_apps__gmail___search_emails"));
    assert_eq!(
        chat["messages"][0]["tool_calls"][0]["function"]["name"],
        "tool_search"
    );
    assert_eq!(chat["messages"][1]["role"], "tool");
    assert_eq!(chat["messages"][1]["tool_call_id"], "call_tool_search_1");
    assert!(chat["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("mcp__codex_apps__gmail"));
}

#[test]
fn codex_context_response_restores_namespace_and_tool_search_calls() {
    let request = json!({
        "model": "gpt-5.4",
        "tools": [{"type": "tool_search"}],
        "input": [{
            "type": "tool_search_output",
            "call_id": "call_tool_search_1",
            "tools": [{
                "type": "namespace",
                "name": "mcp__codex_apps__gmail",
                "tools": [{
                    "type": "function",
                    "name": "_search_emails",
                    "description": "Search Gmail.",
                    "parameters": {"type": "object"}
                }]
            }]
        }]
    });
    let (_, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        request,
    )
    .unwrap();

    let namespace_response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "id": "chatcmpl_gmail",
            "object": "chat.completion",
            "created": 123,
            "model": "gpt-5.4",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_gmail",
                        "type": "function",
                        "function": {
                            "name": "mcp__codex_apps__gmail___search_emails",
                            "arguments": "{\"query\":\"in:inbox\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(namespace_response["output"][0]["type"], "function_call");
    assert_eq!(
        namespace_response["output"][0]["namespace"],
        "mcp__codex_apps__gmail"
    );
    assert_eq!(namespace_response["output"][0]["name"], "_search_emails");

    let tool_search_response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "id": "chatcmpl_tool_search",
            "object": "chat.completion",
            "created": 123,
            "model": "gpt-5.4",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_tool_search_2",
                        "type": "function",
                        "function": {
                            "name": "tool_search",
                            "arguments": "{\"query\":\"Gmail search emails\",\"limit\":10}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(
        tool_search_response["output"][0]["type"],
        "tool_search_call"
    );
    assert_eq!(
        tool_search_response["output"][0]["arguments"]["query"],
        "Gmail search emails"
    );
    assert_eq!(tool_search_response["output"][0]["arguments"]["limit"], 10);
}

#[test]
fn codex_context_stream_restores_namespace_and_tool_search_items() {
    let request = json!({
        "model": "gpt-5.4",
        "tools": [{"type": "tool_search"}],
        "input": [{
            "type": "tool_search_output",
            "call_id": "call_tool_search_1",
            "tools": [{
                "type": "namespace",
                "name": "mcp__codex_apps__gmail",
                "tools": [{
                    "type": "function",
                    "name": "_search_emails",
                    "description": "Search Gmail.",
                    "parameters": {"type": "object"}
                }]
            }]
        }]
    });
    let (_, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        request,
    )
    .unwrap();
    let namespace_stream = [
            r#"data: {"id":"chatcmpl_gmail","model":"gpt-5.4","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_gmail","type":"function","function":{"name":"mcp__codex_apps__gmail___search_emails"}}]}}]}"#,
            "\n\n",
            r#"data: {"id":"chatcmpl_gmail","model":"gpt-5.4","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"query\":\"in:inbox\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ]
        .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        namespace_stream,
        context.clone(),
    );
    assert!(output.contains("\"type\":\"function_call\""));
    assert!(output.contains("\"namespace\":\"mcp__codex_apps__gmail\""));
    assert!(output.contains("\"name\":\"_search_emails\""));

    let tool_search_stream = [
            r#"data: {"id":"chatcmpl_tool_search","model":"gpt-5.4","choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_tool_search_2","type":"function","function":{"name":"tool_search"}}]}}]}"#,
            "\n\n",
            r#"data: {"id":"chatcmpl_tool_search","model":"gpt-5.4","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"query\":\"Gmail search emails\",\"limit\":10}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        ]
        .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        tool_search_stream,
        context,
    );
    assert!(output.contains("\"type\":\"tool_search_call\""));
    assert!(output.contains("\"execution\":\"client\""));
    assert!(output.contains("\"query\":\"Gmail search emails\""));
}

#[test]
fn responses_namespace_tools_roundtrip_through_anthropic_and_gemini() {
    let flat_name = "gmail__search";
    for target in [AiProtocol::AnthropicMessages, AiProtocol::GeminiNative] {
        let request = json!({
            "model": "model-a",
            "input": [
                {
                    "type": "function_call",
                    "call_id": "call_old",
                    "namespace": "gmail",
                    "name": "search",
                    "arguments": "{\"query\":\"old\"}"
                },
                {"type": "function_call_output", "call_id": "call_old", "output": "ok"}
            ],
            "tools": [{
                "type": "namespace",
                "name": "gmail",
                "tools": [{
                    "type": "function",
                    "name": "search",
                    "description": "Search Gmail",
                    "parameters": {"type": "object"}
                }]
            }],
            "tool_choice": {"type": "function", "namespace": "gmail", "name": "search"}
        });
        let (converted_request, context) = convert_request_value_with_context(
            ConversionRoute::new(AiProtocol::OpenAiResponses, target),
            request,
        )
        .unwrap();
        assert!(!context.is_empty());

        match target {
            AiProtocol::AnthropicMessages => {
                assert_eq!(converted_request["tools"][0]["name"], flat_name);
                assert_eq!(converted_request["tool_choice"]["name"], flat_name);
                assert_eq!(converted_request["messages"][0]["role"], "user");
                assert_eq!(
                    converted_request["messages"][1]["content"][0]["name"],
                    flat_name
                );
            }
            AiProtocol::GeminiNative => {
                assert_eq!(
                    converted_request["tools"][0]["functionDeclarations"][0]["name"],
                    flat_name
                );
                assert_eq!(
                    converted_request["toolConfig"]["functionCallingConfig"]
                        ["allowedFunctionNames"][0],
                    flat_name
                );
                assert_eq!(
                    converted_request["contents"][0]["parts"][0]["functionCall"]["name"],
                    flat_name
                );
            }
            _ => unreachable!(),
        }

        let upstream_response = match target {
            AiProtocol::AnthropicMessages => json!({
                "id": "msg_namespace",
                "type": "message",
                "role": "assistant",
                "model": "model-a",
                "content": [{
                    "type": "tool_use",
                    "id": "call_new",
                    "name": flat_name,
                    "input": {"query": "new"}
                }],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }),
            AiProtocol::GeminiNative => json!({
                "responseId": "gemini_namespace",
                "modelVersion": "model-a",
                "candidates": [{
                    "content": {"role": "model", "parts": [{
                        "functionCall": {
                            "id": "call_new",
                            "name": flat_name,
                            "args": {"query": "new"}
                        }
                    }]},
                    "finishReason": "STOP"
                }]
            }),
            _ => unreachable!(),
        };
        let responses = convert_response_value_with_context(
            ConversionRoute::new(target, AiProtocol::OpenAiResponses),
            upstream_response,
            Some(&context),
        )
        .unwrap();
        assert_eq!(responses["output"][0]["type"], "function_call");
        assert_eq!(responses["output"][0]["namespace"], "gmail");
        assert_eq!(responses["output"][0]["name"], "search");

        let namespace_stream = stream_fixture(target).replace("read_file", flat_name);
        let stream_output = collect_stream_with_context(
            ConversionRoute::new(target, AiProtocol::OpenAiResponses),
            namespace_stream,
            context,
        );
        assert!(stream_output.contains("\"namespace\":\"gmail\""));
        assert!(stream_output.contains("\"name\":\"search\""));
    }
}

#[test]
fn responses_namespace_tool_name_collisions_fail_closed() {
    let top_level_collision = json!({
        "model": "model-a",
        "input": "hi",
        "tools": [
            {"type": "function", "name": "foo__bar", "parameters": {"type": "object"}},
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "function", "name": "bar", "parameters": {"type": "object"}}
            ]}
        ]
    });
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        top_level_collision,
    )
    .unwrap_err();
    assert!(error.to_string().contains("foo__bar"));
    assert!(error.to_string().contains("top-level tool"));

    let namespace_collision = json!({
        "model": "model-a",
        "input": "hi",
        "tools": [
            {"type": "namespace", "name": "foo", "tools": [
                {"type": "function", "name": "bar__baz", "parameters": {"type": "object"}}
            ]},
            {"type": "namespace", "name": "foo__bar", "tools": [
                {"type": "function", "name": "baz", "parameters": {"type": "object"}}
            ]}
        ]
    });
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        namespace_collision,
    )
    .unwrap_err();
    assert!(error.to_string().contains("foo__bar__baz"));
    assert!(error.to_string().contains("namespace tool"));
}

fn responses_anthropic_tool_uses(request: &Value) -> Vec<&Value> {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|block| block["type"] == "tool_use")
        .collect()
}

#[test]
fn responses_to_anthropic_empty_tools_wraps_custom_tool_call_input_as_object() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let patch =
        "*** Begin Patch\n*** Update File: main.py\n@@\n-print(1)\n+print(2)\n*** End Patch";
    let input = json!([
        {
            "type": "custom_tool_call",
            "call_id": "call_patch",
            "name": "apply_patch",
            "input": patch
        },
        {
            "type": "custom_tool_call_output",
            "call_id": "call_patch",
            "output": "patched"
        },
        {
            "type": "custom_tool_call",
            "call_id": "call_numeric",
            "name": "apply_patch",
            "input": "123"
        },
        {
            "type": "custom_tool_call_output",
            "call_id": "call_numeric",
            "output": "ok"
        },
        {
            "type": "custom_tool_call",
            "call_id": "call_empty",
            "name": "apply_patch",
            "input": ""
        },
        {
            "type": "custom_tool_call_output",
            "call_id": "call_empty",
            "output": "ok"
        },
        {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "continue"}]
        }
    ]);

    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "tools": [],
            "input": input.clone()
        }),
    )
    .unwrap();
    assert!(context.is_empty());
    assert!(
        request.get("tools").is_none(),
        "empty tools must not declare Anthropic tools: {request}"
    );

    let tool_uses = responses_anthropic_tool_uses(&request);
    assert_eq!(tool_uses.len(), 3, "{request}");
    let tool_use = |id: &str| {
        tool_uses
            .iter()
            .find(|block| block["id"] == id)
            .copied()
            .unwrap_or_else(|| panic!("missing tool_use {id}: {request}"))
    };
    assert_eq!(tool_use("call_patch")["name"], "apply_patch");
    assert_eq!(tool_use("call_patch")["input"], json!({"input": patch}));
    assert_eq!(tool_use("call_numeric")["input"], json!({"input": "123"}));
    assert_eq!(tool_use("call_empty")["input"], json!({"input": ""}));
    for block in &tool_uses {
        assert_eq!(block["name"], "apply_patch");
        assert!(
            block["input"].is_object(),
            "tool_use.input must be an object: {block}"
        );
        assert!(
            block["input"]
                .get("input")
                .and_then(Value::as_str)
                .is_some(),
            "custom input must stay under the wrapped input field: {block}"
        );
    }

    let (declared, declared_context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "tools": [{
                "type": "custom",
                "name": "apply_patch",
                "description": "Apply a patch"
            }],
            "input": input
        }),
    )
    .unwrap();
    assert!(!declared_context.is_empty());
    assert!(declared["tools"]
        .as_array()
        .is_some_and(|tools| !tools.is_empty()));
    assert_eq!(
        request["messages"], declared["messages"],
        "empty-tools history must match the declared custom-tool round"
    );
}

#[test]
fn responses_to_anthropic_empty_tools_keeps_namespace_and_long_tool_names() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let long_name = format!("long_{}", "x".repeat(80));
    let input = json!([
        {
            "type": "custom_tool_call",
            "call_id": "call_ns_custom",
            "namespace": "mcp__files",
            "name": "write_file",
            "input": "file body"
        },
        {
            "type": "custom_tool_call_output",
            "call_id": "call_ns_custom",
            "output": "ok"
        },
        {
            "type": "function_call",
            "call_id": "call_ns_function",
            "namespace": "mcp__files",
            "name": "list_files",
            "arguments": "{\"path\":\".\"}"
        },
        {
            "type": "function_call_output",
            "call_id": "call_ns_function",
            "output": "[\"a\"]"
        },
        {
            "type": "function_call",
            "call_id": "call_long",
            "name": long_name.clone(),
            "arguments": "{\"value\":1}"
        },
        {
            "type": "function_call_output",
            "call_id": "call_long",
            "output": "ok"
        },
        {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "continue"}]
        }
    ]);

    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "tools": [],
            "input": input.clone()
        }),
    )
    .unwrap();
    assert!(context.is_empty());
    assert!(
        request.get("tools").is_none(),
        "empty tools must not declare Anthropic tools: {request}"
    );

    let tool_uses = responses_anthropic_tool_uses(&request);
    assert_eq!(tool_uses.len(), 3, "{request}");
    let tool_use = |id: &str| {
        tool_uses
            .iter()
            .find(|block| block["id"] == id)
            .copied()
            .unwrap_or_else(|| panic!("missing tool_use {id}: {request}"))
    };
    assert_eq!(tool_use("call_ns_custom")["name"], "mcp__files__write_file");
    assert_eq!(
        tool_use("call_ns_custom")["input"],
        json!({"input": "file body"})
    );
    assert_eq!(
        tool_use("call_ns_function")["name"],
        "mcp__files__list_files"
    );
    assert_eq!(tool_use("call_ns_function")["input"], json!({"path": "."}));
    let long_wire_name = tool_use("call_long")["name"]
        .as_str()
        .expect("long wire name");
    assert!(
        long_wire_name.len() <= 64,
        "Anthropic tool names cap at 64 bytes: {long_wire_name}"
    );
    assert_ne!(long_wire_name, long_name);
    assert_eq!(tool_use("call_long")["input"], json!({"value": 1}));

    let (declared, declared_context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "tools": [
                {
                    "type": "namespace",
                    "name": "mcp__files",
                    "tools": [
                        {"type": "custom", "name": "write_file", "description": "Write a file"},
                        {
                            "type": "function",
                            "name": "list_files",
                            "parameters": {"type": "object"}
                        }
                    ]
                },
                {
                    "type": "function",
                    "name": long_name,
                    "parameters": {"type": "object"}
                }
            ],
            "input": input
        }),
    )
    .unwrap();
    assert!(!declared_context.is_empty());
    let declared_names = responses_anthropic_tool_uses(&declared)
        .into_iter()
        .filter_map(|block| block["name"].as_str())
        .collect::<Vec<_>>();
    let empty_names = tool_uses
        .iter()
        .filter_map(|block| block["name"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(empty_names, declared_names);
    assert_eq!(request["messages"], declared["messages"]);
}

#[test]
fn responses_to_anthropic_declared_custom_tool_does_not_double_wrap_input() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let patch = "*** Begin Patch\n*** End Patch";
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "tools": [{
                "type": "custom",
                "name": "apply_patch",
                "description": "Apply a patch",
                "format": {
                    "type": "grammar",
                    "syntax": "lark",
                    "definition": "start: patch"
                }
            }],
            "input": [
                {
                    "type": "custom_tool_call",
                    "call_id": "call_patch",
                    "name": "apply_patch",
                    "input": patch
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_patch",
                    "output": "patched"
                }
            ]
        }),
    )
    .unwrap();
    assert!(!context.is_empty());
    assert!(request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "apply_patch")));

    let tool_uses = responses_anthropic_tool_uses(&request);
    assert_eq!(tool_uses.len(), 1, "{request}");
    assert_eq!(tool_uses[0]["name"], "apply_patch");
    assert_eq!(tool_uses[0]["input"], json!({"input": patch}));
    assert!(
        !tool_uses[0]["input"]["input"].is_object(),
        "custom input must not be wrapped twice: {request}"
    );
}

#[test]
fn responses_compact_to_anthropic_wraps_custom_tool_call_input_as_object() {
    let patch =
        "*** Begin Patch\n*** Update File: main.py\n@@\n-print(1)\n+print(2)\n*** End Patch";
    let (converted, context) = convert_responses_compact_request_value_to_target(
        AiProtocol::AnthropicMessages,
        json!({
            "model": "claude-sonnet-5-5",
            "tools": [],
            "input": [
                {
                    "type": "custom_tool_call",
                    "call_id": "call_patch",
                    "name": "apply_patch",
                    "input": patch
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_patch",
                    "output": "patched"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "compact this"}]
                }
            ]
        }),
    )
    .unwrap();
    assert!(context.is_empty());
    assert!(
        converted.get("tools").is_none(),
        "empty tools must not declare Anthropic tools: {converted}"
    );
    let tool_uses = responses_anthropic_tool_uses(&converted);
    assert_eq!(tool_uses.len(), 1, "{converted}");
    assert_eq!(tool_uses[0]["id"], "call_patch");
    assert_eq!(tool_uses[0]["name"], "apply_patch");
    assert_eq!(tool_uses[0]["input"], json!({"input": patch}));
    assert!(tool_uses[0]["input"].is_object());
}

fn anthropic_codex_mixed_request() -> Value {
    json!({
        "model": "claude-sonnet-5-5",
        "input": [
            {
                "type": "tool_search_call",
                "call_id": "call_search_1",
                "status": "completed",
                "execution": "client",
                "arguments": {"query": "paseo", "limit": 5}
            },
            {
                "type": "tool_search_output",
                "call_id": "call_search_1",
                "status": "completed",
                "execution": "client",
                "tools": [{
                    "type": "function",
                    "name": "search_result_tool",
                    "description": "Loaded from search",
                    "parameters": {"type": "object", "properties": {"q": {"type": "string"}}}
                }]
            },
            {
                "type": "custom_tool_call",
                "call_id": "call_patch_1",
                "name": "apply_patch",
                "input": "*** Begin Patch\n*** End Patch"
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call_patch_1",
                "output": "patch applied"
            },
            {
                "type": "custom_tool_call",
                "call_id": "call_write_1",
                "namespace": "mcp__paseo",
                "name": "write_file",
                "input": "file body"
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call_write_1",
                "output": "written"
            },
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "do the work"}]
            }
        ],
        "tools": [
            {
                "type": "function",
                "name": "shell",
                "description": "Run a shell command",
                "parameters": {
                    "type": "object",
                    "properties": {"cmd": {"type": "string"}},
                    "required": ["cmd"]
                },
                "strict": true
            },
            {
                "type": "custom",
                "name": "apply_patch",
                "description": "Apply a patch to files.",
                "format": {
                    "type": "grammar",
                    "syntax": "lark",
                    "definition": "start: patch"
                }
            },
            {"type": "tool_search"},
            {
                "type": "namespace",
                "name": "mcp__paseo",
                "tools": [
                    {
                        "type": "function",
                        "name": "list_profiles",
                        "description": "List profiles",
                        "parameters": {"type": "object"}
                    },
                    {
                        "type": "custom",
                        "name": "write_file",
                        "description": "Write a file",
                        "format": {
                            "type": "grammar",
                            "syntax": "lark",
                            "definition": "start: /.+/"
                        }
                    }
                ]
            }
        ],
        "tool_choice": {"type": "custom", "name": "apply_patch"},
        "parallel_tool_calls": true
    })
}

fn anthropic_codex_mixed_context() -> ConversionContext {
    convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        anthropic_codex_mixed_request(),
    )
    .expect("mixed Codex request converts to Anthropic")
    .1
}

#[test]
fn codex_anthropic_request_declares_search_custom_and_namespace_tools() {
    let (request, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        anthropic_codex_mixed_request(),
    )
    .unwrap();
    assert!(!context.is_empty());

    let tools = request["tools"].as_array().expect("anthropic tools");
    let tool = |name: &str| {
        tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing Anthropic tool {name}: {tools:?}"))
    };

    assert_eq!(
        tool("tool_search")["input_schema"]["required"],
        json!(["query"])
    );
    assert_eq!(
        tool("tool_search")["input_schema"]["properties"]["limit"]["type"],
        "integer"
    );

    let patch_tool = tool("apply_patch");
    assert_eq!(
        patch_tool["input_schema"]["properties"]["input"]["type"],
        "string"
    );
    assert_eq!(patch_tool["input_schema"]["required"], json!(["input"]));
    let patch_description = patch_tool["description"].as_str().unwrap();
    assert!(patch_description.contains("Original tool definition"));
    assert!(patch_description.contains("\"format\""));
    assert!(patch_description.contains("\"type\":\"grammar\""));

    let namespace_custom = tool("mcp__paseo__write_file");
    assert!(namespace_custom["description"]
        .as_str()
        .unwrap()
        .contains("namespace \"mcp__paseo\""));

    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "mcp__paseo__list_profiles"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "search_result_tool"));
    assert_eq!(tool("shell")["input_schema"]["required"], json!(["cmd"]));
    assert_eq!(
        tool("shell")["input_schema"]["properties"]["cmd"]["type"],
        "string"
    );
    assert!(tool("shell").get("strict").is_none());

    assert_eq!(
        request["tool_choice"],
        json!({"type": "tool", "name": "apply_patch"})
    );

    let messages = request["messages"].as_array().expect("anthropic messages");
    assert!(
        !messages
            .iter()
            .any(|message| message["content"].as_str().is_some_and(str::is_empty)),
        "history carriers must not turn into empty messages: {messages:?}"
    );
    let tool_uses = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "tool_use")
        .collect::<Vec<_>>();
    let tool_use_names = tool_uses
        .iter()
        .filter_map(|part| part["name"].as_str())
        .collect::<Vec<_>>();
    assert!(tool_use_names.contains(&"tool_search"));
    assert!(tool_use_names.contains(&"apply_patch"));
    assert!(tool_use_names.contains(&"mcp__paseo__write_file"));

    let patch_call = tool_uses
        .iter()
        .find(|part| part["name"] == "apply_patch")
        .expect("apply_patch history call");
    assert_eq!(
        patch_call["input"]["input"],
        "*** Begin Patch\n*** End Patch"
    );

    let tool_use_ids = tool_uses
        .iter()
        .filter_map(|part| part["id"].as_str())
        .collect::<std::collections::HashSet<_>>();
    let tool_result_ids = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "tool_result")
        .filter_map(|part| part["tool_use_id"].as_str())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(tool_use_ids, tool_result_ids);

    let tool_results = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter(|part| part["type"] == "tool_result")
        .map(|part| part["content"].to_string())
        .collect::<Vec<_>>();
    assert!(tool_results
        .iter()
        .any(|content| content.contains("search_result_tool")));
}

#[test]
fn codex_anthropic_response_restores_native_items() {
    let context = anthropic_codex_mixed_context();
    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_mixed",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_search",
                    "name": "tool_search",
                    "input": {"query": "paseo", "limit": 3}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_patch",
                    "name": "apply_patch",
                    "input": {"input": "*** Begin Patch\n*** End Patch"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_write",
                    "name": "mcp__paseo__write_file",
                    "input": {"input": "file body"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_profiles",
                    "name": "mcp__paseo__list_profiles",
                    "input": {}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_loaded",
                    "name": "search_result_tool",
                    "input": {"q": "x"}
                }
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        }),
        Some(&context),
    )
    .unwrap();

    let output = response["output"].as_array().expect("responses output");
    let item = |call_id: &str| {
        output
            .iter()
            .find(|item| item["call_id"] == call_id)
            .unwrap_or_else(|| panic!("missing output item {call_id}: {output:?}"))
    };

    let search = item("toolu_search");
    assert_eq!(search["type"], "tool_search_call");
    assert_eq!(search["execution"], "client");
    assert_eq!(search["status"], "completed");
    assert_eq!(search["arguments"], json!({"query": "paseo", "limit": 3}));

    let patch = item("toolu_patch");
    assert_eq!(patch["type"], "custom_tool_call");
    assert_eq!(patch["name"], "apply_patch");
    assert_eq!(patch["status"], "completed");
    assert_eq!(patch["input"], "*** Begin Patch\n*** End Patch");
    assert!(patch.get("namespace").is_none());

    let write = item("toolu_write");
    assert_eq!(write["type"], "custom_tool_call");
    assert_eq!(write["name"], "write_file");
    assert_eq!(write["status"], "completed");
    assert_eq!(write["namespace"], "mcp__paseo");
    assert_eq!(write["input"], "file body");

    let profiles = item("toolu_profiles");
    assert_eq!(profiles["type"], "function_call");
    assert_eq!(profiles["status"], "completed");
    assert_eq!(profiles["name"], "list_profiles");
    assert_eq!(profiles["namespace"], "mcp__paseo");

    let loaded = item("toolu_loaded");
    assert_eq!(loaded["type"], "function_call");
    assert_eq!(loaded["status"], "completed");
    assert_eq!(loaded["name"], "search_result_tool");

    assert_eq!(
        output
            .iter()
            .filter_map(|item| item["call_id"].as_str())
            .collect::<Vec<_>>(),
        [
            "toolu_search",
            "toolu_patch",
            "toolu_write",
            "toolu_profiles",
            "toolu_loaded"
        ]
    );
}

#[test]
fn codex_anthropic_stream_restores_native_items() {
    let context = anthropic_codex_mixed_context();
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_stream","model":"claude-sonnet-5-5","usage":{"input_tokens":11,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_search","name":"tool_search","input":{}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"paseo\",\"limit\":2}"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_patch","name":"apply_patch","input":{"input":"*** Begin Patch\n*** End Patch"}}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":1}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_write","name":"mcp__paseo__write_file","input":{"input":"file body"}}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":2}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":3,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":3,"delta":{"type":"text_delta","text":"done"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":3}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);

    let added_items = values
        .iter()
        .filter(|value| value["type"] == "response.output_item.added")
        .map(|value| value["item"].clone())
        .collect::<Vec<_>>();
    assert_eq!(
        added_items
            .iter()
            .filter_map(|item| item["call_id"].as_str())
            .collect::<Vec<_>>(),
        ["toolu_search", "toolu_patch", "toolu_write"]
    );
    assert_eq!(added_items[0]["type"], "tool_search_call");
    assert_eq!(added_items[0]["status"], "in_progress");
    assert_eq!(added_items[1]["type"], "custom_tool_call");
    assert_eq!(added_items[1]["status"], "in_progress");
    assert_eq!(added_items[2]["namespace"], "mcp__paseo");
    assert!(
        !values.iter().any(|value| value["type"]
            .as_str()
            .is_some_and(|event_type| event_type.starts_with("response.tool_search_call"))),
        "search execution must stay on output_item.done, not a private event family"
    );

    let done_items = values
        .iter()
        .filter(|value| value["type"] == "response.output_item.done")
        .map(|value| value["item"].clone())
        .collect::<Vec<_>>();
    let item = |call_id: &str| {
        done_items
            .iter()
            .find(|item| item["call_id"] == call_id)
            .unwrap_or_else(|| panic!("missing done item {call_id}: {done_items:?}"))
    };

    let search = item("toolu_search");
    assert_eq!(search["type"], "tool_search_call");
    assert_eq!(search["execution"], "client");
    assert_eq!(search["status"], "completed");
    assert_eq!(search["arguments"], json!({"query": "paseo", "limit": 2}));

    let patch = item("toolu_patch");
    assert_eq!(patch["type"], "custom_tool_call");
    assert_eq!(patch["status"], "completed");
    assert_eq!(patch["input"], "*** Begin Patch\n*** End Patch");

    let write = item("toolu_write");
    assert_eq!(write["type"], "custom_tool_call");
    assert_eq!(write["namespace"], "mcp__paseo");
    assert_eq!(write["input"], "file body");

    let added_search = added_items
        .iter()
        .find(|item| item["call_id"] == "toolu_search")
        .expect("added search item");
    assert!(added_search.get("id").is_none());
    assert!(search.get("id").is_none());
    let added_patch = added_items
        .iter()
        .find(|item| item["call_id"] == "toolu_patch")
        .expect("added custom item");
    assert_eq!(added_patch["id"], patch["id"]);
    let added_write = added_items
        .iter()
        .find(|item| item["call_id"] == "toolu_write")
        .expect("added namespace custom item");
    assert_eq!(added_write["id"], write["id"]);
    assert_eq!(
        added_items
            .iter()
            .filter_map(|item| item["call_id"].as_str())
            .collect::<Vec<_>>(),
        done_items
            .iter()
            .filter_map(|item| item["call_id"].as_str())
            .collect::<Vec<_>>(),
        "added and done items must describe the same calls"
    );

    assert!(values.iter().any(|value| {
        value["type"] == "response.custom_tool_call_input.done"
            && value["input"] == "*** Begin Patch\n*** End Patch"
    }));
    assert_eq!(occurrence_count(&output, "event: response.completed"), 1);
    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("response.completed");
    let completed_output = completed["response"]["output"]
        .as_array()
        .expect("completed output");
    assert!(completed_output
        .iter()
        .any(|item| item["type"] == "tool_search_call" && item["status"] == "completed"));
    let completed_patch = completed_output
        .iter()
        .find(|item| item["type"] == "custom_tool_call" && item["name"] == "apply_patch")
        .expect("completed custom tool item");
    assert_eq!(completed_patch["id"], patch["id"]);
    assert_eq!(
        completed_output
            .iter()
            .filter(|item| matches!(
                item["type"].as_str(),
                Some("tool_search_call" | "custom_tool_call" | "function_call")
            ))
            .filter_map(|item| item["call_id"].as_str())
            .collect::<Vec<_>>(),
        ["toolu_search", "toolu_patch", "toolu_write"]
    );
    assert!(values.iter().any(|value| {
        value["type"] == "response.output_text.delta" && value["delta"] == "done"
    }));
    assert!(completed_output
        .iter()
        .any(|item| { item["type"] == "message" && item["content"][0]["text"] == "done" }));
}

#[test]
fn codex_anthropic_stream_flushes_unclosed_tools_at_eof() {
    let context = anthropic_codex_mixed_context();
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_eof","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_search","name":"tool_search","input":{}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_patch","name":"apply_patch","input":{"input":"*** Begin Patch\n*** End Patch"}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_profiles","name":"mcp__paseo__list_profiles","input":{}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"profile\":\"dev\"}"}}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.output_item.done"),
        "Codex dispatches any output_item.done, so truncated tools must not emit one"
    );
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.function_call_arguments.done"),
        "truncated tools must not claim complete arguments"
    );
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.custom_tool_call_input.done"),
        "truncated custom tools must not claim complete input"
    );
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.completed"),
        "truncated streams must not end with response.completed"
    );

    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("one terminal incomplete event");
    assert_eq!(incomplete["response"]["status"], "incomplete");
    assert_eq!(
        incomplete["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );

    let output_items = incomplete["response"]["output"].as_array().unwrap();
    let search = output_items
        .iter()
        .find(|item| item["call_id"] == "toolu_search")
        .expect("tool_search item in terminal output");
    assert_eq!(search["type"], "tool_search_call");
    assert_eq!(search["arguments"], json!({}));
    assert_eq!(search["status"], "incomplete");

    let patch = output_items
        .iter()
        .find(|item| item["call_id"] == "toolu_patch")
        .expect("custom item in terminal output");
    assert_eq!(patch["type"], "custom_tool_call");
    assert_eq!(patch["input"], "*** Begin Patch\n*** End Patch");
    assert_eq!(patch["status"], "incomplete");

    let profiles = output_items
        .iter()
        .find(|item| item["call_id"] == "toolu_profiles")
        .expect("delta-only tool item in terminal output");
    assert_eq!(profiles["type"], "function_call");
    assert_eq!(profiles["name"], "list_profiles");
    assert_eq!(profiles["namespace"], "mcp__paseo");
    assert_eq!(profiles["arguments"], "{\"profile\":\"dev\"}");
    assert_eq!(profiles["status"], "incomplete");
}

#[test]
fn codex_anthropic_stream_marks_truncated_tool_incomplete() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_truncated","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_exec","name":"exec","input":{}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":"}}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.output_item.done"),
        "a truncated tool must not be presented as an executable done item"
    );
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.function_call_arguments.done"),
        "partial arguments must not be reported as complete"
    );
    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("one terminal incomplete event");
    assert_eq!(incomplete["response"]["status"], "incomplete");
    assert_eq!(
        incomplete["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
    let call = &incomplete["response"]["output"][0];
    assert_eq!(call["call_id"], "toolu_exec");
    assert_eq!(call["status"], "incomplete");
    assert_eq!(call["arguments"], json!("{\"cmd\":"));
}

fn anthropic_sse(events: Vec<Value>) -> String {
    events
        .into_iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect()
}

#[test]
fn anthropic_explicit_max_tokens_keeps_complete_function_tool_and_suppresses_partial_one() {
    let stream = anthropic_sse(vec![
        json!({"type":"message_start","message":{"id":"msg_limit","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_done","name":"exec","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":\"ls\"}"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_partial","name":"exec","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":7}}),
        json!({"type":"message_stop"}),
    ]);
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let done_items = values
        .iter()
        .filter(|value| {
            value["type"] == "response.output_item.done" && value["item"]["type"] == "function_call"
        })
        .collect::<Vec<_>>();
    assert_eq!(done_items.len(), 1, "{output}");
    assert_eq!(done_items[0]["item"]["call_id"], "toolu_done");
    assert_eq!(done_items[0]["item"]["status"], "completed");
    assert_eq!(done_items[0]["item"]["arguments"], "{\"cmd\":\"ls\"}");
    let argument_done = values
        .iter()
        .filter(|value| value["type"] == "response.function_call_arguments.done")
        .collect::<Vec<_>>();
    assert_eq!(argument_done.len(), 1, "{output}");
    assert_eq!(argument_done[0]["arguments"], "{\"cmd\":\"ls\"}");

    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("token-limit turn ends as response.incomplete");
    assert_eq!(incomplete["response"]["status"], "incomplete");
    assert_eq!(
        incomplete["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
    let items = incomplete["response"]["output"].as_array().unwrap();
    let complete = items
        .iter()
        .find(|item| item["call_id"] == "toolu_done")
        .expect("complete function tool");
    assert_eq!(complete["status"], "completed");
    let partial = items
        .iter()
        .find(|item| item["call_id"] == "toolu_partial")
        .expect("partial function tool");
    assert_eq!(partial["status"], "incomplete");
    assert_eq!(partial["arguments"], "{\"cmd\":");
}

#[test]
fn anthropic_explicit_max_tokens_marks_partial_tool_search_incomplete() {
    let stream = anthropic_sse(vec![
        json!({"type":"message_start","message":{"id":"msg_search_limit","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_search_done","name":"tool_search","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"find docs\"}"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_search_partial","name":"tool_search","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"qu"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ]);
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        anthropic_codex_mixed_context(),
    );
    let values = sse_data_values(&output);

    let done_items = values
        .iter()
        .filter(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "tool_search_call"
        })
        .collect::<Vec<_>>();
    assert_eq!(done_items.len(), 1, "{output}");
    assert_eq!(done_items[0]["item"]["call_id"], "toolu_search_done");
    assert_eq!(
        done_items[0]["item"]["arguments"],
        json!({"query": "find docs"})
    );
    let argument_done = values
        .iter()
        .filter(|value| value["type"] == "response.function_call_arguments.done")
        .collect::<Vec<_>>();
    assert_eq!(argument_done.len(), 1, "{output}");
    assert_eq!(
        argument_done[0]["arguments"], "{\"query\":\"find docs\"}",
        "only the complete tool_search call may publish executable arguments: {output}"
    );

    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("token-limit turn ends as response.incomplete");
    let items = incomplete["response"]["output"].as_array().unwrap();
    let complete = items
        .iter()
        .find(|item| item["call_id"] == "toolu_search_done")
        .expect("complete tool_search call");
    assert_eq!(complete["status"], "completed");
    let partial = items
        .iter()
        .find(|item| item["call_id"] == "toolu_search_partial")
        .expect("partial tool_search call");
    assert_eq!(partial["status"], "incomplete");
    assert_eq!(
        partial["arguments"],
        json!({}),
        "malformed arguments must not be reported as a searchable query"
    );
}

#[test]
fn anthropic_explicit_max_tokens_marks_partial_custom_tool_incomplete() {
    let complete_arguments = json!({"input": "*** Begin Patch\n*** End Patch"}).to_string();
    let partial_arguments = "{\"input\":\"*** Begin Patch";
    let stream = anthropic_sse(vec![
        json!({"type":"message_start","message":{"id":"msg_custom_limit","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_patch_done","name":"apply_patch","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json": complete_arguments}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_patch_partial","name":"apply_patch","input":{}}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json": partial_arguments}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"},"usage":{"output_tokens":6}}),
        json!({"type":"message_stop"}),
    ]);
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        anthropic_codex_mixed_context(),
    );
    let values = sse_data_values(&output);

    let done_items = values
        .iter()
        .filter(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "custom_tool_call"
        })
        .collect::<Vec<_>>();
    assert_eq!(done_items.len(), 1, "{output}");
    assert_eq!(done_items[0]["item"]["call_id"], "toolu_patch_done");
    assert_eq!(
        done_items[0]["item"]["input"],
        "*** Begin Patch\n*** End Patch"
    );
    let input_done = values
        .iter()
        .filter(|value| value["type"] == "response.custom_tool_call_input.done")
        .collect::<Vec<_>>();
    assert_eq!(input_done.len(), 1, "{output}");
    assert_eq!(input_done[0]["input"], "*** Begin Patch\n*** End Patch");

    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("token-limit turn ends as response.incomplete");
    let items = incomplete["response"]["output"].as_array().unwrap();
    let complete = items
        .iter()
        .find(|item| item["call_id"] == "toolu_patch_done")
        .expect("complete custom tool");
    assert_eq!(complete["status"], "completed");
    let partial = items
        .iter()
        .find(|item| item["call_id"] == "toolu_patch_partial")
        .expect("partial custom tool");
    assert_eq!(partial["status"], "incomplete");
    assert_eq!(partial["input"], partial_arguments);
}

fn chat_codex_mixed_context() -> ConversionContext {
    convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        anthropic_codex_mixed_request(),
    )
    .expect("mixed Codex request converts to Chat")
    .1
}

fn chat_custom_tool_limit_stream(call_id: &str, arguments: &str) -> String {
    let first = json!({
        "id": "chatcmpl_custom_limit",
        "model": "gpt-5.4",
        "choices": [{
            "index": 0,
            "delta": {"tool_calls": [{
                "index": 0,
                "id": call_id,
                "type": "function",
                "function": {"name": "apply_patch", "arguments": arguments}
            }]},
            "finish_reason": null
        }]
    });
    let finish = json!({
        "id": "chatcmpl_custom_limit",
        "model": "gpt-5.4",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]
    });
    format!("data: {first}\n\ndata: {finish}\n\ndata: [DONE]\n\n")
}

/// A Codex-wrapped custom tool travels over Chat as `{"input": string}`. When
/// the turn is cut by an explicit token limit, an object without that required
/// field (`{}`) is not executable and must stay incomplete.
#[test]
fn chat_wrapped_custom_tool_requires_the_input_field_at_an_explicit_token_limit() {
    let context = chat_codex_mixed_context();
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);

    let output = collect_stream_with_context(
        route.clone(),
        chat_custom_tool_limit_stream("call_patch_empty", "{}"),
        context.clone(),
    );
    let values = sse_data_values(&output);
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.custom_tool_call_input.done"),
        "a wrapped custom tool without `input` must not publish done input: {output}"
    );
    assert!(
        !values.iter().any(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "custom_tool_call"
        }),
        "a wrapped custom tool without `input` must not publish a done item: {output}"
    );
    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("token-limit turn ends as response.incomplete");
    let item = incomplete["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["call_id"] == "call_patch_empty")
        .expect("wrapped custom tool item");
    assert_eq!(item["status"], "incomplete");
    assert_eq!(item["input"], json!("{}"));

    let output = collect_stream_with_context(
        route,
        chat_custom_tool_limit_stream("call_patch_done", r#"{"input":"patch"}"#),
        context,
    );
    let values = sse_data_values(&output);
    let input_done = values
        .iter()
        .find(|value| value["type"] == "response.custom_tool_call_input.done")
        .expect("complete wrapped custom tool publishes done input");
    assert_eq!(input_done["input"], json!("patch"));
    let item_done = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "custom_tool_call"
        })
        .expect("complete wrapped custom tool publishes a done item");
    assert_eq!(item_done["item"]["call_id"], "call_patch_done");
    assert_eq!(item_done["item"]["status"], "completed");
    assert_eq!(item_done["item"]["input"], json!("patch"));
    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("token-limit turn ends as response.incomplete");
    let item = incomplete["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["call_id"] == "call_patch_done")
        .expect("complete wrapped custom tool item");
    assert_eq!(item["status"], "completed");
}

/// A direct Responses custom tool (Chat-compat `response_custom_tool_call`)
/// carries raw free text, not a JSON wrapper. An explicit `length` terminal
/// must not mark it incomplete just because the text is not a JSON object.
#[test]
fn chat_direct_custom_tool_free_text_stays_complete_at_an_explicit_token_limit() {
    let input = "*** Begin Patch\n*** End Patch";
    let stream = [
        r#"data: {"id":"chatcmpl_direct","model":"gpt-5.4","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_patch_raw","type":"responses_custom_tool","function":{"name":""},"response_custom_tool_call":{"call_id":"call_patch_raw","name":"apply_patch","input":"*** Begin Patch\n*** End Patch"}}]},"finish_reason":null}]}"#,
        "\n\n",
        r#"data: {"id":"chatcmpl_direct","model":"gpt-5.4","choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#,
        "\n\n",
        "data: [DONE]\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let input_done = values
        .iter()
        .find(|value| value["type"] == "response.custom_tool_call_input.done")
        .expect("direct custom tool free text is executable");
    assert_eq!(input_done["input"], json!(input));
    let item_done = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "custom_tool_call"
        })
        .expect("direct custom tool publishes a done item");
    assert_eq!(item_done["item"]["status"], "completed");
    assert_eq!(item_done["item"]["input"], json!(input));
    let incomplete = values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("token-limit turn ends as response.incomplete");
    let item = incomplete["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["call_id"] == "call_patch_raw")
        .expect("direct custom tool item");
    assert_eq!(item["status"], "completed");
    // The terminal snapshot renders a context-less custom tool as a generic
    // function item carrying the same raw free text (the done item above is the
    // authoritative custom shape). What matters here is that it stayed complete.
    assert_eq!(item["arguments"], json!(input));
}

#[test]
fn codex_anthropic_stream_without_output_or_terminal_fails() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_empty","model":"claude-sonnet-5-5","usage":{"input_tokens":1,"output_tokens":0}}}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.completed"),
        "an empty truncated stream must not look completed"
    );
    let failed = values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("failed response");
    assert_eq!(failed["response"]["error"]["code"], "stream_truncated");
}

#[test]
fn codex_anthropic_stream_stop_reason_without_message_stop_completes_normally() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_stop_reason","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_exec","name":"exec","input":{}}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("one terminal event");
    assert_eq!(completed["response"]["status"], "completed");
    assert!(values
        .iter()
        .any(|value| value["type"] == "response.function_call_arguments.done"));
    let call = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done" && value["item"]["call_id"] == "toolu_exec"
        })
        .expect("closed tool done item");
    assert_eq!(call["item"]["status"], "completed");
}

#[test]
fn codex_anthropic_stream_text_after_tool_creates_new_message_item() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_text_after_tool","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"before"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_exec","name":"exec","input":{"cmd":"ls"}}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":1}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"after"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":2}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let mut message_done_items = values
        .iter()
        .filter(|value| {
            value["type"] == "response.output_item.done" && value["item"]["type"] == "message"
        })
        .map(|value| value["item"].clone())
        .collect::<Vec<_>>();
    assert_eq!(message_done_items.len(), 2);
    for item in &message_done_items {
        assert_eq!(item["status"], "completed");
    }
    message_done_items.sort_by_key(|item| item["content"][0]["text"].as_str().unwrap().to_string());
    assert_eq!(message_done_items[0]["content"][0]["text"], "after");
    assert_eq!(message_done_items[1]["content"][0]["text"], "before");

    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("one terminal event");
    let output = completed["response"]["output"].as_array().unwrap();
    assert_eq!(output.len(), 3);
    assert_eq!(output[0]["type"], "message");
    assert_eq!(output[0]["content"][0]["text"], "before");
    assert_eq!(output[1]["type"], "function_call");
    assert_eq!(output[1]["arguments"], json!("{\"cmd\":\"ls\"}"));
    assert_eq!(output[2]["type"], "message");
    assert_eq!(output[2]["content"][0]["text"], "after");
}

#[test]
fn codex_anthropic_stream_uses_start_input_without_deltas() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_start_input_only","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_exec","name":"exec","input":{"cmd":"ls"}}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":1}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let call = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done" && value["item"]["call_id"] == "toolu_exec"
        })
        .map(|value| value["item"].clone())
        .expect("start-input tool done item");
    assert_eq!(call["arguments"], json!("{\"cmd\":\"ls\"}"));
    assert_eq!(call["status"], "completed");
    assert_eq!(
        values
            .iter()
            .filter(|value| value["type"] == "response.function_call_arguments.done")
            .count(),
        1
    );
}

#[test]
fn codex_anthropic_stream_bridges_signed_thinking_to_responses() {
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_signed","model":"claude-sonnet-4-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Plan first."}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig_stream"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
    );
    let values = sse_data_values(&output);

    let reasoning = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done" && value["item"]["type"] == "reasoning"
        })
        .map(|value| value["item"].clone())
        .expect("reasoning done item");
    assert_eq!(reasoning["summary"][0]["text"], "Plan first.");
    assert_eq!(
        reasoning["encrypted_content"],
        "ai-toolbox.sig.anthropic:sig_stream"
    );
    assert_eq!(reasoning["status"], "completed");
}

#[test]
fn codex_anthropic_stream_flushes_unclosed_tools_before_terminal() {
    let context = anthropic_codex_mixed_context();
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_terminal","model":"claude-sonnet-5-5","usage":{"input_tokens":4,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_patch","name":"apply_patch","input":{"input":"*** Begin Patch\n*** End Patch"}}}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);
    let done_position = values
        .iter()
        .position(|value| value["type"] == "response.output_item.done")
        .expect("custom done item before terminal");
    let completed_position = values
        .iter()
        .position(|value| value["type"] == "response.completed")
        .expect("response.completed");
    assert!(done_position < completed_position);
    let done_item = &values[done_position]["item"];
    assert_eq!(done_item["type"], "custom_tool_call");
    assert_eq!(done_item["call_id"], "toolu_patch");
    assert_eq!(done_item["input"], "*** Begin Patch\n*** End Patch");
    assert_eq!(
        values
            .iter()
            .filter(|value| value["type"] == "response.completed")
            .count(),
        1
    );
}

#[test]
fn codex_anthropic_custom_only_request_keeps_the_wrapped_tool() {
    let (request, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-5-5",
            "input": "patch a file",
            "tools": [{
                "type": "custom",
                "name": "apply_patch",
                "description": "Apply a patch to files.",
                "format": {
                    "type": "grammar",
                    "syntax": "lark",
                    "definition": "start: patch"
                }
            }]
        }),
    )
    .unwrap();
    assert!(!context.is_empty());
    let tools = request["tools"].as_array().expect("anthropic tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "apply_patch");
    assert_eq!(tools[0]["input_schema"]["required"], json!(["input"]));
    assert_eq!(
        tools[0]["input_schema"]["properties"]["input"]["type"],
        "string"
    );
    assert!(tools[0]["description"]
        .as_str()
        .unwrap()
        .contains("\"definition\":\"start: patch\""));

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_custom_only",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_patch",
                "name": "apply_patch",
                "input": {"input": "*** Begin Patch\n*** End Patch"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 3, "output_tokens": 2}
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "custom_tool_call");
    assert_eq!(response["output"][0]["name"], "apply_patch");
    assert_eq!(
        response["output"][0]["input"],
        "*** Begin Patch\n*** End Patch"
    );
}

#[test]
fn codex_anthropic_tool_search_execution_is_validated() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);

    let server_call = json!({
        "model": "claude-sonnet-5-5",
        "tools": [{"type": "tool_search"}],
        "input": [{
            "type": "tool_search_call",
            "call_id": "call_search",
            "execution": "server",
            "arguments": {"query": "x"}
        }]
    });
    let error = convert_request_value(route, server_call).unwrap_err();
    assert!(error.to_string().contains("tool_search_call"));
    assert!(error.to_string().contains("server"));

    let unknown_output = json!({
        "model": "claude-sonnet-5-5",
        "input": [{
            "type": "tool_search_output",
            "call_id": "call_search",
            "execution": "future-mode",
            "tools": []
        }]
    });
    let error = convert_request_value(route, unknown_output).unwrap_err();
    assert!(error.to_string().contains("tool_search_output"));
    assert!(error.to_string().contains("future-mode"));

    let missing_call_id = json!({
        "model": "claude-sonnet-5-5",
        "tools": [{"type": "tool_search"}],
        "input": [{
            "type": "tool_search_call",
            "execution": "client",
            "arguments": {"query": "x"}
        }]
    });
    let error = convert_request_value(route, missing_call_id).unwrap_err();
    assert!(error.to_string().contains("non-empty call_id"));

    let missing_execution_is_client = json!({
        "model": "claude-sonnet-5-5",
        "tools": [{"type": "tool_search"}],
        "input": [
            {
                "type": "tool_search_call",
                "call_id": "call_search",
                "arguments": {"query": "x"}
            },
            {
                "type": "tool_search_output",
                "call_id": "call_search",
                "status": "completed",
                "execution": "client",
                "tools": []
            }
        ]
    });
    let (converted, context) =
        convert_request_value_with_context(route, missing_execution_is_client).unwrap();
    assert!(!context.is_empty());
    assert!(converted["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "tool_search"));

    let server_declaration = json!({
        "model": "claude-sonnet-5-5",
        "tools": [{"type": "tool_search", "execution": "server"}],
        "input": "hi"
    });
    let error = convert_request_value(route, server_declaration).unwrap_err();
    assert!(error.to_string().contains("tool_search declaration"));

    let non_string_execution = json!({
        "model": "claude-sonnet-5-5",
        "tools": [{"type": "tool_search"}],
        "input": [{
            "type": "tool_search_call",
            "call_id": "call_search",
            "execution": 7,
            "arguments": {"query": "x"}
        }]
    });
    let error = convert_request_value(route, non_string_execution).unwrap_err();
    assert!(error.to_string().contains("must be a string"));
}

#[test]
fn codex_anthropic_same_named_function_is_not_classified_as_tool_search() {
    let request = json!({
        "model": "claude-sonnet-5-5",
        "input": "hi",
        "tools": [
            {
                "type": "custom",
                "name": "apply_patch",
                "description": "Apply a patch"
            },
            {
                "type": "function",
                "name": "tool_search",
                "description": "A user function that happens to share the proxy name",
                "parameters": {"type": "object"}
            }
        ]
    });
    let (converted, context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        request,
    )
    .unwrap();
    assert!(!context.is_empty());
    assert!(converted["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == "tool_search"));

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_same_name",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_same",
                "name": "tool_search",
                "input": {"q": "x"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "function_call");
    assert_eq!(response["output"][0]["name"], "tool_search");
    assert_eq!(response["output"][0]["arguments"], "{\"q\":\"x\"}");
}

#[test]
fn codex_anthropic_namespace_custom_only_request_keeps_scoped_identity() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": [
                {
                    "type": "custom_tool_call",
                    "call_id": "call_write",
                    "namespace": "mcp__files",
                    "name": "write_file",
                    "input": "line one\nline two"
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_write",
                    "output": "ok"
                }
            ],
            "tools": [{
                "type": "namespace",
                "name": "mcp__files",
                "tools": [{
                    "type": "custom",
                    "name": "write_file",
                    "description": "Write a file",
                    "format": {
                        "type": "grammar",
                        "syntax": "lark",
                        "definition": "start: /.+/"
                    }
                }]
            }],
            "tool_choice": {
                "type": "custom",
                "namespace": "mcp__files",
                "name": "write_file"
            }
        }),
    )
    .unwrap();
    assert!(!context.is_empty());

    let tools = request["tools"].as_array().expect("anthropic tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "mcp__files__write_file");
    assert_eq!(tools[0]["input_schema"]["required"], json!(["input"]));
    let description = tools[0]["description"].as_str().expect("description");
    assert!(description.contains("namespace \"mcp__files\""));
    assert!(description.contains("\"definition\":\"start: /.+/\""));
    assert_eq!(
        request["tool_choice"],
        json!({"type": "tool", "name": "mcp__files__write_file"})
    );

    let messages = request["messages"].as_array().expect("anthropic messages");
    let tool_use = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|part| part["type"] == "tool_use")
        .expect("namespace custom history call");
    assert_eq!(tool_use["id"], "call_write");
    assert_eq!(tool_use["name"], "mcp__files__write_file");
    assert_eq!(tool_use["input"], json!({"input": "line one\nline two"}));
    let tool_result = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|part| part["type"] == "tool_result")
        .expect("namespace custom history result");
    assert_eq!(tool_result["tool_use_id"], "call_write");

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_namespace_custom",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_write",
                "name": "mcp__files__write_file",
                "input": {"input": "replacement body"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 4, "output_tokens": 2}
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "custom_tool_call");
    assert_eq!(response["output"][0]["name"], "write_file");
    assert_eq!(response["output"][0]["namespace"], "mcp__files");
    assert_eq!(response["output"][0]["input"], "replacement body");
}

#[test]
fn codex_anthropic_long_function_name_is_hashed_and_restored() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let long_name = format!("long_{}", "x".repeat(80));
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": [
                {
                    "type": "function_call",
                    "call_id": "call_long",
                    "name": long_name.clone(),
                    "arguments": "{\"value\":1}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_long",
                    "output": "ok"
                }
            ],
            "tools": [{
                "type": "function",
                "name": long_name.clone(),
                "description": "A very long tool name",
                "parameters": {
                    "type": "object",
                    "properties": {"value": {"type": "integer"}}
                }
            }],
            "tool_choice": {"type": "function", "name": long_name.clone()}
        }),
    )
    .unwrap();
    assert!(!context.is_empty());

    let anthropic_tools = request["tools"].as_array().expect("anthropic tools");
    assert_eq!(anthropic_tools.len(), 1);
    let wire_name = anthropic_tools[0]["name"]
        .as_str()
        .expect("anthropic tool name");
    assert!(
        wire_name.len() <= 64,
        "Anthropic tool names cap at 64 bytes"
    );
    assert_ne!(wire_name, long_name);
    assert_eq!(request["tool_choice"]["name"], wire_name);

    let messages = request["messages"].as_array().expect("anthropic messages");
    let tool_use = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|part| part["type"] == "tool_use")
        .expect("long-name history call");
    assert_eq!(tool_use["name"], wire_name);
    assert_eq!(tool_use["input"], json!({"value": 1}));

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_long_name",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_long",
                "name": wire_name,
                "input": {"value": 7}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 2, "output_tokens": 1}
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "function_call");
    assert_eq!(response["output"][0]["name"], long_name);
    assert_eq!(response["output"][0]["arguments"], "{\"value\":7}");
}

#[test]
fn codex_anthropic_long_namespace_tool_name_is_hashed_and_restored() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let namespace = format!("mcp__{}", "n".repeat(60));
    let tool_name = "list_profiles";
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": [
                {
                    "type": "function_call",
                    "call_id": "call_profiles",
                    "namespace": namespace.clone(),
                    "name": tool_name,
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_profiles",
                    "output": "profiles"
                }
            ],
            "tools": [{
                "type": "namespace",
                "name": namespace.clone(),
                "tools": [{
                    "type": "function",
                    "name": tool_name,
                    "parameters": {"type": "object"}
                }]
            }],
            "tool_choice": {
                "type": "function",
                "namespace": namespace.clone(),
                "name": tool_name
            }
        }),
    )
    .unwrap();
    assert!(!context.is_empty());

    let anthropic_tools = request["tools"].as_array().expect("anthropic tools");
    assert_eq!(anthropic_tools.len(), 1);
    let wire_name = anthropic_tools[0]["name"]
        .as_str()
        .expect("anthropic tool name");
    assert!(
        wire_name.len() <= 64,
        "Anthropic tool names cap at 64 bytes"
    );
    assert!(wire_name.starts_with("mcp__nnnn"));
    assert_eq!(request["tool_choice"]["name"], wire_name);

    let messages = request["messages"].as_array().expect("anthropic messages");
    let tool_use = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|part| part["type"] == "tool_use")
        .expect("long namespace history call");
    assert_eq!(tool_use["name"], wire_name);

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_long_namespace",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_profiles",
                "name": wire_name,
                "input": {}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 2, "output_tokens": 1}
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "function_call");
    assert_eq!(response["output"][0]["name"], tool_name);
    assert_eq!(response["output"][0]["namespace"], namespace);
}

#[test]
fn codex_anthropic_replays_mixed_parallel_history_as_one_turn() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "do the work"}]
                },
                {
                    "type": "tool_search_call",
                    "call_id": "call_search",
                    "status": "completed",
                    "execution": "client",
                    "arguments": {"query": "paseo"}
                },
                {
                    "type": "custom_tool_call",
                    "call_id": "call_patch",
                    "name": "apply_patch",
                    "input": "patch body"
                },
                {
                    "type": "custom_tool_call",
                    "call_id": "call_write",
                    "namespace": "mcp__paseo",
                    "name": "write_file",
                    "input": "file body"
                },
                {
                    "type": "tool_search_output",
                    "call_id": "call_search",
                    "status": "completed",
                    "execution": "client",
                    "tools": [{
                        "type": "function",
                        "name": "loaded",
                        "parameters": {"type": "object"}
                    }]
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_patch",
                    "output": "patched"
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_write",
                    "output": "written"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "continue"}]
                }
            ],
            "tools": [
                {"type": "tool_search"},
                {"type": "custom", "name": "apply_patch", "description": "Patch"},
                {
                    "type": "namespace",
                    "name": "mcp__paseo",
                    "tools": [{
                        "type": "custom",
                        "name": "write_file",
                        "description": "Write"
                    }]
                }
            ]
        }),
    )
    .unwrap();
    assert!(!context.is_empty());

    let messages = request["messages"].as_array().expect("anthropic messages");
    let tool_turns = messages
        .iter()
        .filter(|message| {
            message["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool_use"))
        })
        .collect::<Vec<_>>();
    assert_eq!(tool_turns.len(), 1, "one assistant turn: {messages:?}");
    let call_ids = tool_turns[0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|part| part["type"] == "tool_use")
        .map(|part| part["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(call_ids, ["call_search", "call_patch", "call_write"]);

    let result_turns = messages
        .iter()
        .filter(|message| {
            message["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool_result"))
        })
        .collect::<Vec<_>>();
    assert_eq!(result_turns.len(), 1, "one tool-result turn: {messages:?}");
    let result_ids = result_turns[0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|part| part["type"] == "tool_result")
        .map(|part| part["tool_use_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(result_ids, ["call_search", "call_patch", "call_write"]);
    assert!(result_turns[0]["content"].to_string().contains("loaded"));
}

#[test]
fn codex_anthropic_tool_search_name_collision_fails_closed() {
    let error = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-5-5",
            "input": "hi",
            "tools": [
                {"type": "tool_search"},
                {
                    "type": "function",
                    "name": "tool_search",
                    "parameters": {"type": "object"}
                }
            ]
        }),
    )
    .unwrap_err();
    assert!(error.to_string().contains("tool_search"));
    assert!(error.to_string().contains("both map to tool name"));
}

#[test]
fn codex_anthropic_tool_choice_selectors_cover_search_and_namespace() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);

    let (search_request, _) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": "hi",
            "tools": [{"type": "tool_search"}],
            "tool_choice": {"type": "tool_search"}
        }),
    )
    .unwrap();
    assert_eq!(
        search_request["tool_choice"],
        json!({"type": "tool", "name": "tool_search"})
    );

    let (namespace_request, _) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": "hi",
            "tools": [{
                "type": "namespace",
                "name": "mcp__paseo",
                "tools": [{
                    "type": "function",
                    "name": "list_profiles",
                    "parameters": {"type": "object"}
                }]
            }],
            "tool_choice": {"type": "namespace", "name": "mcp__paseo"}
        }),
    )
    .unwrap();
    assert_eq!(namespace_request["tool_choice"], json!({"type": "auto"}));
}

#[test]
fn responses_identity_preserves_tool_search_history_bytes() {
    let body = br#"{"model":"claude-sonnet-5-5","input":[{"type":"tool_search_output","id":"ts_out","call_id":"call_search","status":"completed","execution":"client","tools":[{"type":"namespace","name":"mcp__loaded","tools":[{"type":"custom","name":"write","description":"Write"}]}]}],"tools":[{"type":"tool_search"}]}"#;
    let converted = convert_request_body(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
        body,
    )
    .unwrap();
    assert_eq!(converted, body);
}

#[test]
fn codex_anthropic_two_phase_search_continuation_closes_the_loop() {
    let request_route =
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let response_route =
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses);

    let first_request = json!({
        "model": "claude-sonnet-5-5",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "find a tool"}]
        }],
        "tools": [
            {"type": "tool_search"},
            {
                "type": "namespace",
                "name": "mcp__paseo",
                "tools": [{
                    "type": "function",
                    "name": "list_profiles",
                    "parameters": {"type": "object"}
                }]
            }
        ]
    });
    let (first_converted, first_context) =
        convert_request_value_with_context(request_route, first_request).unwrap();
    let first_names = first_converted["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    assert!(first_names.contains(&"tool_search"));
    assert!(first_names.contains(&"mcp__paseo__list_profiles"));

    let first_response = convert_response_value_with_context(
        response_route,
        json!({
            "id": "msg_phase_one",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_search",
                "name": "tool_search",
                "input": {"query": "paseo"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 6, "output_tokens": 2}
        }),
        Some(&first_context),
    )
    .unwrap();
    let search_call = first_response["output"][0].clone();
    assert_eq!(search_call["type"], "tool_search_call");
    assert_eq!(search_call["call_id"], "toolu_search");
    assert_eq!(search_call["arguments"], json!({"query": "paseo"}));

    let second_request = json!({
        "model": "claude-sonnet-5-5",
        "input": [
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "find a tool"}]
            },
            search_call.clone(),
            {
                "type": "tool_search_output",
                "call_id": search_call["call_id"].clone(),
                "status": "completed",
                "execution": "client",
                "tools": [{
                    "type": "namespace",
                    "name": "mcp__loaded",
                    "tools": [
                        {
                            "type": "function",
                            "name": "search",
                            "description": "Search loaded tools",
                            "parameters": {
                                "type": "object",
                                "properties": {"q": {"type": "string"}}
                            }
                        },
                        {
                            "type": "custom",
                            "name": "write",
                            "description": "Write loaded data",
                            "format": {
                                "type": "grammar",
                                "syntax": "lark",
                                "definition": "start: /.+/"
                            }
                        }
                    ]
                }]
            }
        ],
        "tools": [{"type": "tool_search"}]
    });
    let (second_converted, second_context) =
        convert_request_value_with_context(request_route, second_request).unwrap();
    let second_names = second_converted["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect::<Vec<_>>();
    assert!(second_names.contains(&"tool_search"));
    assert!(second_names.contains(&"mcp__loaded__search"));
    assert!(second_names.contains(&"mcp__loaded__write"));

    let messages = second_converted["messages"].as_array().unwrap();
    assert_eq!(
        messages
            .iter()
            .map(|message| message["role"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["user", "assistant", "user"]
    );
    let tool_use = messages[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["type"] == "tool_use")
        .expect("replayed search call");
    assert_eq!(tool_use["id"], "toolu_search");
    assert_eq!(tool_use["name"], "tool_search");
    assert_eq!(tool_use["input"], json!({"query": "paseo"}));
    let tool_result = messages[2]["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["type"] == "tool_result")
        .expect("replayed search result");
    assert_eq!(tool_result["tool_use_id"], "toolu_search");
    let search_output = tool_result["content"].to_string();
    assert!(search_output.contains("mcp__loaded"));
    assert!(search_output.contains("custom"));
    assert!(search_output.contains("definition"));

    let second_response = convert_response_value_with_context(
        response_route,
        json!({
            "id": "msg_phase_two",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_loaded_search",
                    "name": "mcp__loaded__search",
                    "input": {"q": "profiles"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_loaded_write",
                    "name": "mcp__loaded__write",
                    "input": {"input": "loaded body"}
                }
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 8, "output_tokens": 3}
        }),
        Some(&second_context),
    )
    .unwrap();
    let output = second_response["output"].as_array().unwrap();
    let loaded_search = output
        .iter()
        .find(|item| item["call_id"] == "toolu_loaded_search")
        .expect("loaded namespace function");
    assert_eq!(loaded_search["type"], "function_call");
    assert_eq!(loaded_search["name"], "search");
    assert_eq!(loaded_search["namespace"], "mcp__loaded");
    assert_eq!(loaded_search["arguments"], "{\"q\":\"profiles\"}");
    let loaded_write = output
        .iter()
        .find(|item| item["call_id"] == "toolu_loaded_write")
        .expect("loaded namespace custom");
    assert_eq!(loaded_write["type"], "custom_tool_call");
    assert_eq!(loaded_write["name"], "write");
    assert_eq!(loaded_write["namespace"], "mcp__loaded");
    assert_eq!(loaded_write["input"], "loaded body");
}

#[test]
fn codex_anthropic_additional_tools_carrier_declares_loaded_tools() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "use the plugin"}]
                },
                {
                    "type": "additional_tools",
                    "role": "developer",
                    "tools": [{
                        "type": "namespace",
                        "name": "mcp__plugin",
                        "tools": [
                            {
                                "type": "function",
                                "name": "ping",
                                "parameters": {"type": "object"}
                            },
                            {
                                "type": "custom",
                                "name": "write",
                                "description": "Write plugin data"
                            }
                        ]
                    }]
                }
            ]
        }),
    )
    .unwrap();
    assert!(!context.is_empty());

    let tools = request["tools"].as_array().expect("anthropic tools");
    assert!(tools.iter().any(|tool| tool["name"] == "mcp__plugin__ping"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "mcp__plugin__write"));
    let messages = request["messages"].as_array().expect("anthropic messages");
    assert!(messages.iter().all(|message| {
        message["content"]
            .as_array()
            .is_some_and(|parts| !parts.is_empty())
            && !message["content"].to_string().contains("additional_tools")
    }));

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_additional_tools",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [{
                "type": "tool_use",
                "id": "toolu_plugin_write",
                "name": "mcp__plugin__write",
                "input": {"input": "plugin body"}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 5, "output_tokens": 2}
        }),
        Some(&context),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "custom_tool_call");
    assert_eq!(response["output"][0]["name"], "write");
    assert_eq!(response["output"][0]["namespace"], "mcp__plugin");
    assert_eq!(response["output"][0]["input"], "plugin body");
}

#[test]
fn codex_anthropic_responses_lite_functions_namespace_roundtrips() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let (request, context) = convert_request_value_with_context(
        route,
        json!({
            "model": "claude-sonnet-5-5",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "run shell"}]
                },
                {
                    "type": "function_call",
                    "call_id": "call_shell",
                    "namespace": "functions",
                    "name": "shell",
                    "arguments": "{\"cmd\":\"ls\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_shell",
                    "output": "files"
                },
                {
                    "type": "additional_tools",
                    "role": "developer",
                    "tools": [
                        {
                            "type": "namespace",
                            "name": "functions",
                            "description": "",
                            "tools": [
                                {
                                    "type": "function",
                                    "name": "shell",
                                    "parameters": {
                                        "type": "object",
                                        "properties": {"cmd": {"type": "string"}}
                                    }
                                },
                                {
                                    "type": "custom",
                                    "name": "apply_patch",
                                    "description": "Apply a patch"
                                }
                            ]
                        },
                        {"type": "web_search"}
                    ]
                }
            ]
        }),
    )
    .unwrap();
    assert!(!context.is_empty());

    let tools = request["tools"].as_array().expect("anthropic tools");
    assert!(tools.iter().any(|tool| tool["name"] == "functions__shell"));
    assert!(tools
        .iter()
        .any(|tool| tool["name"] == "functions__apply_patch"));
    assert!(!tools.iter().any(|tool| tool["name"] == "web_search"));

    let messages = request["messages"].as_array().expect("anthropic messages");
    let tool_use = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|part| part["type"] == "tool_use")
        .expect("default namespace history call");
    assert_eq!(tool_use["name"], "functions__shell");
    assert_eq!(tool_use["input"], json!({"cmd": "ls"}));
    let tool_result = messages
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|part| part["type"] == "tool_result")
        .expect("default namespace history result");
    assert_eq!(tool_result["tool_use_id"], "call_shell");

    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_lite",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_shell",
                    "name": "functions__shell",
                    "input": {"cmd": "pwd"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_patch",
                    "name": "functions__apply_patch",
                    "input": {"input": "patch"}
                }
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 6, "output_tokens": 2}
        }),
        Some(&context),
    )
    .unwrap();
    let output = response["output"].as_array().unwrap();
    let shell = output
        .iter()
        .find(|item| item["call_id"] == "toolu_shell")
        .expect("default namespace function call");
    assert_eq!(shell["type"], "function_call");
    assert_eq!(shell["name"], "shell");
    assert_eq!(shell["namespace"], "functions");
    assert_eq!(shell["arguments"], "{\"cmd\":\"pwd\"}");
    let patch = output
        .iter()
        .find(|item| item["call_id"] == "toolu_patch")
        .expect("default namespace custom call");
    assert_eq!(patch["type"], "custom_tool_call");
    assert_eq!(patch["name"], "apply_patch");
    assert_eq!(patch["namespace"], "functions");
    assert_eq!(patch["input"], "patch");
}

#[test]
fn codex_anthropic_json_preserves_text_reasoning_and_parallel_order() {
    let context = anthropic_codex_mixed_context();
    let response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "id": "msg_order",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-5-5",
            "content": [
                {
                    "type": "thinking",
                    "thinking": "Plan first.",
                    "signature": anthropic_signature_fixture("codex-tool-order")
                },
                {"type": "text", "text": "Calling tools now."},
                {
                    "type": "tool_use",
                    "id": "toolu_search",
                    "name": "tool_search",
                    "input": {"query": "paseo"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_patch",
                    "name": "apply_patch",
                    "input": {"input": "patch body"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_profiles",
                    "name": "mcp__paseo__list_profiles",
                    "input": {}
                }
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 12, "output_tokens": 6}
        }),
        Some(&context),
    )
    .unwrap();

    let output = response["output"].as_array().expect("responses output");
    assert_eq!(output[0]["type"], "reasoning");
    assert_eq!(output[0]["summary"][0]["text"], "Plan first.");
    assert_eq!(output[1]["type"], "message");
    assert_eq!(output[1]["content"][0]["text"], "Calling tools now.");
    assert_eq!(output[2]["type"], "tool_search_call");
    assert_eq!(output[2]["call_id"], "toolu_search");
    assert_eq!(output[3]["type"], "custom_tool_call");
    assert_eq!(output[3]["call_id"], "toolu_patch");
    assert_eq!(output[3]["input"], "patch body");
    assert_eq!(output[4]["type"], "function_call");
    assert_eq!(output[4]["name"], "list_profiles");
    assert_eq!(output[4]["namespace"], "mcp__paseo");
    assert_eq!(
        output
            .iter()
            .filter_map(|item| item["call_id"].as_str())
            .collect::<Vec<_>>(),
        ["toolu_search", "toolu_patch", "toolu_profiles"]
    );
}

#[test]
fn codex_anthropic_stream_prefers_complete_start_input_over_duplicate_delta() {
    let context = anthropic_codex_mixed_context();
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_start_input","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_patch","name":"apply_patch","input":{"input":"start body"}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"input\":\"delta body\"}"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);
    let done_item = values
        .iter()
        .find(|value| value["type"] == "response.output_item.done")
        .map(|value| value["item"].clone())
        .expect("custom done item");
    assert_eq!(done_item["type"], "custom_tool_call");
    assert_eq!(done_item["input"], "start body");
    let custom_inputs = values
        .iter()
        .filter(|value| value["type"] == "response.custom_tool_call_input.done")
        .map(|value| value["input"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert_eq!(custom_inputs, ["start body"]);
    assert!(!output.contains("delta body"));
}

#[test]
fn codex_anthropic_stream_preserves_utf8_tool_input() {
    let context = anthropic_codex_mixed_context();
    let patch_input = "第一行 🚀\n第二行 ✅";
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_utf8","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        &format!(
            "data: {}",
            json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {
                    "type": "tool_use",
                    "id": "toolu_patch",
                    "name": "apply_patch",
                    "input": {"input": patch_input}
                }
            })
        ),
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"完成 ✅"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":1}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);
    let done_item = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value["item"]["type"] == "custom_tool_call"
        })
        .map(|value| value["item"].clone())
        .expect("custom done item");
    assert_eq!(done_item["input"], patch_input);
    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("response.completed");
    let message = completed["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "message")
        .expect("final message item");
    assert_eq!(message["content"][0]["text"], "完成 ✅");
}

#[test]
fn codex_anthropic_stream_duplicate_terminal_events_emit_one_completion() {
    let context = anthropic_codex_mixed_context();
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_duplicate_terminal","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_search","name":"tool_search","input":{}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"paseo\"}"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":3}}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);
    assert_eq!(
        values
            .iter()
            .filter(|value| value["type"] == "response.completed")
            .count(),
        1
    );
    assert_eq!(
        values
            .iter()
            .filter(|value| value["type"] == "response.output_item.done")
            .count(),
        1
    );
    assert_eq!(
        values.last().map(|value| value["type"].clone()),
        Some(json!("response.completed"))
    );
}

#[test]
fn codex_anthropic_stream_error_after_tool_call_is_terminal() {
    let context = anthropic_codex_mixed_context();
    let stream = [
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_error","model":"claude-sonnet-5-5","usage":{"input_tokens":3,"output_tokens":0}}}"#,
        "\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_search","name":"tool_search","input":{}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"paseo\"}"}}"#,
        "\n\n",
        "event: content_block_stop\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        "event: error\n",
        r#"data: {"type":"error","error":{"type":"overloaded_error","message":"upstream busy"}}"#,
        "\n\n",
    ]
    .concat();
    let output = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        stream,
        context,
    );
    let values = sse_data_values(&output);
    let failed = values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("response.failed");
    assert_eq!(failed["response"]["error"]["message"], "upstream busy");
    assert!(
        !values
            .iter()
            .any(|value| value["type"] == "response.completed"),
        "an errored stream must not also complete: {values:?}"
    );
    assert_eq!(
        values
            .iter()
            .filter(|value| {
                matches!(
                    value["type"].as_str(),
                    Some("response.completed" | "response.failed" | "response.cancelled")
                )
            })
            .count(),
        1
    );
}

#[test]
fn reference_stream_finish_and_tool_arguments_are_exact() {
    let responses_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        stream_fixture(AiProtocol::OpenAiChat),
    );
    let responses_values = sse_data_values(&responses_output);
    let arguments_done = responses_values
        .iter()
        .find(|value| {
            value.get("type").and_then(Value::as_str)
                == Some("response.function_call_arguments.done")
        })
        .expect("responses arguments.done event");
    assert_eq!(arguments_done["arguments"], "{\"path\":\"a.txt\"}");
    assert_eq!(
        occurrence_count(&responses_output, "event: response.completed"),
        1
    );

    let chat_output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        stream_fixture(AiProtocol::AnthropicMessages),
    );
    let chat_values = sse_data_values(&chat_output);
    let finish = chat_values
        .iter()
        .find(|value| value["choices"][0]["finish_reason"] == "tool_calls")
        .expect("chat finish event");
    assert_eq!(finish["choices"][0]["delta"], json!({}));
    assert_eq!(occurrence_count(&chat_output, "data: [DONE]"), 1);

    let anthropic_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        stream_fixture(AiProtocol::OpenAiChat),
    );
    assert_eq!(
        occurrence_count(&anthropic_output, "event: message_stop"),
        1
    );
    assert_eq!(
        occurrence_count(&anthropic_output, r#""type":"tool_use""#),
        1
    );

    let gemini_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        stream_fixture(AiProtocol::OpenAiChat),
    );
    assert!(!gemini_output.contains("[DONE]"));
    assert_eq!(occurrence_count(&gemini_output, "finishReason"), 1);
}

#[test]
fn live_provider_response_fixtures_convert_to_all_targets() {
    let cases = [
        (
            AiProtocol::OpenAiChat,
            "openai_chat",
            "deepseek-v4-flash.response.json",
        ),
        (
            AiProtocol::OpenAiResponses,
            "openai_responses",
            "deepseek-v4-flash.response.json",
        ),
        (
            AiProtocol::AnthropicMessages,
            "anthropic",
            "claude-haiku-4-5-20251001.response.json",
        ),
        (
            AiProtocol::GeminiNative,
            "gemini",
            "gemini-2.5-flash.response.json",
        ),
    ];

    for (source, protocol_dir, file_name) in cases {
        let value = read_live_provider_fixture_json(protocol_dir, file_name);
        for target in PROTOCOLS {
            if source == target {
                continue;
            }
            let converted =
                    convert_response_value(ConversionRoute::new(source, target), value.clone())
                        .unwrap_or_else(|error| {
                            panic!(
                                "live provider response fixture {protocol_dir}/{file_name} route {} -> {} failed: {error}",
                                source.as_str(),
                                target.as_str()
                            )
                        });
            assert_response_shape(target, &converted);
            assert_live_provider_response_semantics(source, target, &converted);
        }
    }
}

#[test]
fn response_matrix_responses_to_gemini_uses_new_kernel() {
    let converted = convert_response_value(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
            json!({
                "id": "resp_1",
                "model": "gpt-5",
                "status": "completed",
                "output": [
                    {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "hello"}]},
                    {"type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{\"path\":\"a\"}"}
                ],
                "usage": {"input_tokens": 10, "output_tokens": 2, "input_tokens_details": {"cached_tokens": 3}}
            }),
        )
        .unwrap();

    assert_eq!(converted["responseId"], "resp_1");
    assert_eq!(
        converted["candidates"][0]["content"]["parts"][0]["text"],
        "hello"
    );
    assert_eq!(
        converted["candidates"][0]["content"]["parts"][1]["functionCall"]["name"],
        "read_file"
    );
    assert_eq!(converted["usageMetadata"]["promptTokenCount"], 10);
}

#[test]
fn chat_stream_tier_echo_survives_conversion_to_responses() {
    // A Chat-type relay echoes `service_tier` on its final chunk. Codex speaks
    // Responses, so the gateway converts the stream — the tier must re-appear
    // in the synthesized `response.completed` snapshot or billing falls back to
    // the requested tier (issue: served tier read off the converted body).
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        [
            r#"data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"gpt-5","choices":[{"index":0,"delta":{"role":"assistant","content":"hi"},"finish_reason":null}]}

"#,
            r#"data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"gpt-5","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"service_tier":"priority"}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let values = sse_data_values(&output);
    let completed = values
        .iter()
        .rev()
        .find(|value| value.get("type").and_then(Value::as_str) == Some("response.completed"))
        .expect("converted stream must end with response.completed");
    assert_eq!(
        completed
            .pointer("/response/service_tier")
            .and_then(Value::as_str),
        Some("fast"),
        "tier echo must survive Chat->Responses stream conversion; output={output}"
    );
}

#[test]
fn responses_stream_tier_echo_survives_conversion_to_chat() {
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        [
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_1","model":"gpt-5"}}

"#,
            r#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"hi","item_id":"msg_1","output_index":0,"content_index":0}

"#,
            r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_1","model":"gpt-5","status":"completed","service_tier":"ultrafast","usage":{"input_tokens":5,"output_tokens":2,"total_tokens":7}}}

"#,
        ]
        .concat(),
    );
    let values = sse_data_values(&output);
    let tier_chunk = values
        .iter()
        .rev()
        .find(|value| value.get("service_tier").is_some())
        .unwrap_or_else(|| panic!("Chat target must re-render the tier echo; output={output}"));
    assert_eq!(
        tier_chunk.get("service_tier").and_then(Value::as_str),
        Some("ultrafast")
    );
    // A `default` echo is not a premium confirmation and must not be rendered.
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        [
            r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_1","model":"gpt-5"}}

"#,
            r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_1","model":"gpt-5","status":"completed","service_tier":"default"}}

"#,
        ]
        .concat(),
    );
    assert!(
        !output.contains("service_tier"),
        "a default echo is not a premium confirmation; output={output}"
    );
}

#[test]
fn chat_stream_missing_tool_call_index_allocates_distinct_indices_and_chat_target_dedups_headers() {
    let input_sse = [
        r#"data: {"id":"chat_noidx","model":"m1","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
        r#"data: {"id":"chat_noidx","model":"m1","choices":[{"index":0,"delta":{"tool_calls":[{"id":"call_first","type":"function","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}

"#,
        r#"data: {"id":"chat_noidx","model":"m1","choices":[{"index":0,"delta":{"tool_calls":[{"function":{"arguments":"\"a.rs\"}"}}]}}]}

"#,
        r#"data: {"id":"chat_noidx","model":"m1","choices":[{"index":0,"delta":{"tool_calls":[{"id":"call_second","type":"function","function":{"name":"list_dir","arguments":"{\"dir\":\".\"}"}}]}}]}

"#,
        r#"data: {"id":"chat_noidx","model":"m1","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
        "data: [DONE]\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        input_sse,
    );
    let values = sse_data_values(&output);
    let done_tools: Vec<(&str, &str, &str)> = values
        .iter()
        .filter(|value| {
            value.get("type").and_then(Value::as_str) == Some("response.output_item.done")
                && value.pointer("/item/type").and_then(Value::as_str) == Some("function_call")
        })
        .map(|value| {
            (
                value["item"]["call_id"].as_str().unwrap_or_default(),
                value["item"]["name"].as_str().unwrap_or_default(),
                value["item"]["arguments"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        done_tools,
        vec![
            ("call_first", "read_file", r#"{"path":"a.rs"}"#),
            ("call_second", "list_dir", r#"{"dir":"."}"#),
        ]
    );

    // Target Chat SSE should emit id/type/name only on the first chunk for each tool index.
    let responses_sse = [
        r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_dedup","model":"gpt-5"}}

"#,
        r#"event: response.output_item.added
data: {"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read_file","arguments":""}}

"#,
        r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":"{\"path\":"}

"#,
        r#"event: response.function_call_arguments.delta
data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":"\"README.md\"}"}

"#,
        r#"event: response.function_call_arguments.done
data: {"type":"response.function_call_arguments.done","item_id":"fc_1","output_index":0,"arguments":""}

"#,
        r#"event: response.completed
data: {"type":"response.completed","response":{"id":"resp_dedup","model":"gpt-5","status":"completed","output":[{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read_file","arguments":"{\"path\":\"README.md\"}"}]}}

"#,
    ]
    .concat();
    let chat_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        responses_sse,
    );
    let chat_tool_chunks: Vec<Value> = sse_data_values(&chat_output)
        .into_iter()
        .filter_map(|value| value.pointer("/choices/0/delta/tool_calls/0").cloned())
        .collect();
    assert!(chat_tool_chunks.len() >= 3);
    assert_eq!(chat_tool_chunks[0]["id"], "call_1");
    assert_eq!(chat_tool_chunks[0]["type"], "function");
    assert_eq!(chat_tool_chunks[0]["function"]["name"], "read_file");
    for follow_up in &chat_tool_chunks[1..] {
        assert!(follow_up.get("id").is_none());
        assert!(follow_up.get("type").is_none());
        assert!(follow_up["function"].get("name").is_none());
    }
    let joined_args: String = chat_tool_chunks
        .iter()
        .filter_map(|chunk| chunk.pointer("/function/arguments").and_then(Value::as_str))
        .collect();
    assert_eq!(joined_args, r#"{"path":"README.md"}"#);
}

#[test]
fn chat_mistral_chunked_thinking_and_thinking_tags_convert_in_json_and_sse() {
    let non_stream = json!({
        "id": "chat_mistral",
        "model": "mistral-large",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": [{"type": "text", "text": "plan step"}]},
                    {"type": "text", "text": "final answer"}
                ]
            },
            "finish_reason": "stop"
        }]
    });
    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        non_stream,
    )
    .unwrap();
    assert_eq!(converted["content"][0]["type"], "thinking");
    assert_eq!(converted["content"][0]["thinking"], "plan step");
    assert_eq!(converted["content"][1]["type"], "text");
    assert_eq!(converted["content"][1]["text"], "final answer");

    let sse = [
        r#"data: {"id":"chat_tag","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"<think"}}]}

"#,
        r#"data: {"id":"chat_tag","model":"m","choices":[{"index":0,"delta":{"content":"ing>step 1</thinking>done"}}]}

"#,
        r#"data: {"id":"chat_tag","model":"m","choices":[{"index":0,"delta":{"content":[{"type":"thinking","thinking":[{"type":"text","text":"extra"}]}]}}]}

"#,
        r#"data: {"id":"chat_tag","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
        "data: [DONE]\n\n",
        r#"data: {"id":"chat_tag","model":"m","choices":[{"index":0,"delta":{"content":"TRAILING_GARBAGE"}}]}

"#,
    ]
    .concat();
    let out = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        sse,
    );
    assert!(out.contains("step 1"));
    assert!(out.contains("thinking_delta"));
    assert!(out.contains("done"));
    assert!(out.contains("extra"));
    assert!(!out.contains("TRAILING_GARBAGE"));
}

#[test]
fn anthropic_tool_use_id_normalization_and_parallel_and_thinking_disabled_precedence() {
    let responses_resp = json!({
        "id": "resp_ids",
        "model": "gpt-5",
        "status": "completed",
        "output": [
            {"type": "function_call", "id": "fc_1", "call_id": "call_ok-1", "name": "ok_tool", "arguments": "{}"},
            {"type": "function_call", "id": "fc_2", "call_id": "call:invalid/id.with spaces", "name": "bad_id_tool", "arguments": "{}"}
        ]
    });
    let anth_resp = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        responses_resp,
    )
    .unwrap();
    assert_eq!(anth_resp["content"][0]["id"], "call_ok-1");
    let normalized_id = anth_resp["content"][1]["id"].as_str().unwrap();
    assert!(normalized_id.starts_with("toolu_"));
    assert!(normalized_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));

    // Anthropic inbound: thinking.disabled overrides output_config.effort, disable_parallel_tool_use -> parallel_tool_calls=false,
    // and null `required` inside schema is recursively sanitized.
    let anth_req = json!({
        "model": "claude-sonnet-4-6",
        "max_tokens": 1024,
        "thinking": {"type": "disabled"},
        "output_config": {"effort": "high"},
        "tool_choice": {"type": "auto", "disable_parallel_tool_use": true},
        "tools": [{
            "name": "search",
            "strict": true,
            "input_schema": {
                "type": "object",
                "properties": {
                    "nested": {"type": "object", "required": null, "properties": {"k": {"type": "string"}}}
                },
                "required": null
            }
        }],
        "messages": [{"role": "user", "content": "hi"}]
    });
    let chat_req = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        anth_req.clone(),
    )
    .unwrap();
    assert_eq!(chat_req["reasoning_effort"], "none");
    assert_eq!(chat_req["parallel_tool_calls"], false);
    assert!(chat_req["tools"][0]["function"]["parameters"].get("required").is_none());
    assert!(chat_req["tools"][0]["function"]["parameters"]["properties"]["nested"]
        .get("required")
        .is_none());

    // Round-trip back to Anthropic outbound: parallel_tool_calls=false maps to disable_parallel_tool_use=true,
    // and `strict` is NOT emitted on Anthropic outbound.
    let back_to_anth = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        chat_req,
    )
    .unwrap();
    assert_eq!(back_to_anth["tool_choice"]["disable_parallel_tool_use"], true);
    assert!(back_to_anth["tools"][0].get("strict").is_none());
}

#[test]
fn responses_interleaved_tool_outputs_additional_tools_and_json_reminder_and_chat_hygiene() {
    let responses_req = json!({
        "model": "gpt-5",
        "text": {"format": {"type": "json_object"}},
        "tools": [{"type": "function", "name": "a", "parameters": {"type": "object"}}],
        "input": [
            {"type": "additional_tools", "tools": [{"type": "function", "name": "b", "parameters": {"type": "object"}}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": ""}]},
            {"type": "function_call", "call_id": "c1", "name": "a", "arguments": "{}"},
            {"type": "message", "role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,AA==", "detail": "original"}]},
            {"type": "function_call_output", "call_id": "c1", "output": "ok"},
            {"type": "function_call_output", "call_id": "orphan_call", "output": "stray output"}
        ]
    });

    // Chat -> Responses with json_object and no "json" mention injects a minimal JSON reminder.
    let chat_json_req = json!({
        "model": "gpt-5",
        "response_format": {"type": "json_object"},
        "messages": [{"role": "user", "content": "list three colors"}]
    });
    let resp_out = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat_json_req,
    )
    .unwrap();
    assert!(resp_out.to_string().to_ascii_lowercase().contains("json"));

    // Responses -> Chat: additional_tools hoisted into tools, interleaved c1 tool result adjacent
    // to assistant tool_call, image detail "original" -> "auto", empty user dropped, orphan tool downgraded.
    let chat_out = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        responses_req,
    )
    .unwrap();
    let tool_names: Vec<&str> = chat_out["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert_eq!(tool_names, vec!["a", "b"]);
    let messages = chat_out["messages"].as_array().unwrap();
    let assistant_idx = messages
        .iter()
        .position(|m| m["role"] == "assistant")
        .expect("assistant message");
    assert_eq!(messages[assistant_idx + 1]["role"], "tool");
    assert_eq!(messages[assistant_idx + 1]["tool_call_id"], "c1");
    assert!(messages
        .iter()
        .all(|m| !(m["role"] == "tool" && m["tool_call_id"] == "orphan_call")));
    assert!(messages
        .iter()
        .any(|m| m["role"] == "user" && m["content"].to_string().contains("stray output")));
    // Empty user message (`input_text: ""`) must be dropped.
    assert!(messages.iter().all(|m| {
        !(m["role"] == "user"
            && m["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().all(|p| p["text"] == "")))
    }));
    assert!(chat_out.to_string().contains("\"detail\":\"auto\""));
    assert!(!chat_out.to_string().contains("\"detail\":\"original\""));
}

#[test]
fn gemini_snake_case_system_ref_wrapping_mid_system_deferral_and_usage_fields() {
    let gem_req = json!({
        "system_instruction": {"parts": [{"text": "be concise"}]},
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}]
    });
    let chat_req = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        gem_req,
    )
    .unwrap();
    assert_eq!(chat_req["messages"][0]["role"], "system");
    assert_eq!(chat_req["messages"][0]["content"], "be concise");

    // Chat -> Gemini with $ref inside JSON tool result wraps in {"result": ...}.
    let chat_with_ref = json!({
        "model": "gemini-2.5-pro",
        "messages": [
            {"role": "user", "content": "read schema"},
            {"role": "assistant", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "c1", "content": "{\"$ref\":\"#/defs/Foo\"}"}
        ]
    });
    let gem_out = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        chat_with_ref,
    )
    .unwrap();
    let fn_resp = &gem_out["contents"][2]["parts"][0]["functionResponse"]["response"];
    assert!(fn_resp.get("$ref").is_none());
    assert!(fn_resp["result"].as_str().unwrap().contains("$ref"));

    // Gemini response with stringified int64 usage + toolUsePromptTokenCount + IMAGE_SAFETY.
    let gem_resp = json!({
        "responseId": "gem_1",
        "modelVersion": "gemini-2.5-pro",
        "candidates": [{"content": {"role": "model", "parts": []}, "finishReason": "IMAGE_SAFETY"}],
        "usageMetadata": {
            "promptTokenCount": "100",
            "toolUsePromptTokenCount": "25",
            "candidatesTokenCount": "10",
            "totalTokenCount": "135"
        }
    });
    let chat_resp = convert_response_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        gem_resp,
    )
    .unwrap();
    assert_eq!(chat_resp["choices"][0]["finish_reason"], "content_filter");
    assert_eq!(chat_resp["usage"]["prompt_tokens"], 125);
}

#[test]
fn cross_protocol_moderation_incomplete_and_zero_usage_incomplete_error() {
    // Chat "sensitive" -> Anthropic "refusal", Gemini "SAFETY", Responses status="incomplete" + content_filter.
    let chat_sensitive = json!({
        "id": "chat_sens",
        "model": "m",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": ""}, "finish_reason": "sensitive"}]
    });
    let to_anth = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        chat_sensitive.clone(),
    )
    .unwrap();
    assert_eq!(to_anth["stop_reason"], "refusal");

    let to_resp = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat_sensitive,
    )
    .unwrap();
    assert_eq!(to_resp["status"], "incomplete");
    assert_eq!(to_resp["incomplete_details"]["reason"], "content_filter");

    // Responses stream: incomplete with zero usage and no output -> stream error.
    let empty_incomplete_sse = [
        r#"event: response.created
data: {"type":"response.created","response":{"id":"resp_empty","model":"gpt-5","status":"in_progress","output":[]}}

"#,
        r#"event: response.incomplete
data: {"type":"response.incomplete","response":{"id":"resp_empty","model":"gpt-5","status":"incomplete","output":[],"usage":{"input_tokens":0,"output_tokens":0,"total_tokens":0}}}

"#,
    ]
    .concat();
    let err_out = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        empty_incomplete_sse,
    );
    assert!(
        err_out.contains("incomplete_empty_response"),
        "expected incomplete_empty_response stream error, got: {err_out}"
    );

    // Chat stream: sensitive -> Responses stream ends with response.incomplete,
    // which Codex surfaces as an incomplete response error.
    let chat_sens_sse = [
        r#"data: {"id":"chat_s","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"hi"}}]}

"#,
        r#"data: {"id":"chat_s","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"sensitive"}]}

"#,
        "data: [DONE]\n\n",
    ]
    .concat();
    let resp_sse = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat_sens_sse,
    );
    let responses_values = sse_data_values(&resp_sse);
    assert!(
        !responses_values
            .iter()
            .any(|v| v["type"] == "response.completed"),
        "moderation truncation must not look completed: {resp_sse}"
    );
    let incomplete = responses_values
        .into_iter()
        .rev()
        .find(|v| v["type"] == "response.incomplete")
        .expect("outer event must be response.incomplete");
    assert_eq!(incomplete["response"]["status"], "incomplete");
    assert_eq!(
        incomplete["response"]["incomplete_details"]["reason"],
        "content_filter"
    );
}

#[test]
fn gemini_thinking_config_per_generation_rules_and_level_suffix_skip() {
    // Gemini 2.5 Pro clamps disabled/none to minimum 128 (never 0).
    let pro_disabled = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-2.5-pro",
            "reasoning_effort": "none",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(
        pro_disabled["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        128
    );

    // Gemini 3 Pro maps medium -> high and none -> low.
    let g3_pro_medium = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-3-pro-preview",
            "reasoning_effort": "medium",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(
        g3_pro_medium["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );

    // Gemini 3 Flash maps none -> minimal.
    let g3_flash_none = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-3-flash",
            "reasoning_effort": "none",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(
        g3_flash_none["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "minimal"
    );

    // Level-suffixed relay alias skips thinkingConfig completely.
    let suffixed = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-3-pro-high",
            "reasoning_effort": "low",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert!(suffixed
        .pointer("/generationConfig/thinkingConfig")
        .is_none());
}

/// A single upstream event that never terminates must fail the converted
/// stream instead of growing the kernel buffer without bound (cc-switch
/// `8b045ff7`, #9938).
#[test]
fn kernel_fails_a_stream_whose_single_event_exceeds_the_buffer_limit() {
    use crate::coding::proxy_gateway::transformer::MAX_SSE_EVENT_BYTES;

    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::OpenAiResponses,
    ));
    let chunk = vec![b'x'; 1024 * 1024];
    let mut output = Vec::new();
    for _ in 0..=MAX_SSE_EVENT_BYTES / chunk.len() {
        output = kernel.push_chunk(&chunk);
        if !output.is_empty() {
            break;
        }
    }

    let text = String::from_utf8(output.into_iter().flatten().collect()).expect("utf8 error event");
    assert!(
        text.contains("Upstream SSE event exceeds"),
        "kernel must report the oversized event: {text}"
    );
    assert!(
        kernel.push_chunk(b"data: more\n\n").is_empty(),
        "kernel must stop consuming after the oversized event"
    );
}

/// An Anthropic client learns the prompt count from `message_start`, which a
/// converted stream writes before the OpenAI-style upstream reports usage in a
/// trailing chunk. The writer therefore fills that frame from the request
/// estimate; the final `message_delta` must still carry the upstream counts.
#[test]
fn anthropic_request_estimate_fills_message_start_of_converted_stream() {
    let request_route = ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat);
    let (_, context) = convert_request_value_with_context(
        request_route,
        json!({
            "model": "claude-sonnet-5",
            "max_tokens": 128,
            "system": "You are a helpful assistant.",
            "messages": [{
                "role": "user",
                "content": "Please summarize the following article about distributed systems in detail."
            }],
            "tools": [{
                "name": "read_file",
                "description": "Read a local file",
                "input_schema": {
                    "type": "object",
                    "properties": {"path": {"type": "string"}}
                }
            }]
        }),
    )
    .unwrap();
    let estimate = context
        .estimated_prompt_tokens
        .expect("an Anthropic-to-Chat conversion must carry a prompt estimate");
    assert!(
        estimate > 10,
        "estimate should cover the request: {estimate}"
    );

    let mut kernel = StreamKernel::with_context(request_route.reverse(), context);
    let mut output = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_estimate","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
    );
    output.push_str(&push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_estimate","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#,
    ));
    output.push_str(&push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_estimate","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
    ));
    output.push_str(&push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_estimate","model":"model-a","choices":[],"usage":{"prompt_tokens":9,"completion_tokens":2,"total_tokens":11}}

"#,
    ));
    output.push_str(&finish_stream(&mut kernel));

    let values = sse_data_values(&output);
    let message_start = values
        .iter()
        .find(|value| value["type"] == "message_start")
        .expect("message_start");
    assert_eq!(message_start["message"]["usage"]["input_tokens"], estimate);
    let message_delta = values
        .iter()
        .find(|value| value["type"] == "message_delta")
        .expect("message_delta");
    assert_eq!(message_delta["usage"]["input_tokens"], 9);
    assert_eq!(message_delta["usage"]["output_tokens"], 2);
}

/// A usage-only chunk padded with all-zero counters is a placeholder, not the
/// final usage. Finalizing on it would end the Anthropic stream with zeros and
/// drop the real counts that arrive in the next chunk.
#[test]
fn chat_zero_usage_only_chunk_does_not_end_anthropic_stream() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::AnthropicMessages,
    ));

    push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_zero_usage","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
    );
    push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_zero_usage","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#,
    );
    let finish = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_zero_usage","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
    );
    assert!(finish.contains("event: content_block_stop"));
    assert!(!finish.contains("event: message_delta"));

    let zero_usage = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_zero_usage","model":"model-a","choices":[],"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}

"#,
    );
    assert!(
        zero_usage.is_empty(),
        "a zero usage-only chunk must not finalize: {zero_usage}"
    );

    let real_usage = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_zero_usage","model":"model-a","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}

"#,
    );
    let values = sse_data_values(&real_usage);
    assert_eq!(values.len(), 2);
    assert_eq!(values[0]["type"], "message_delta");
    assert_eq!(values[0]["usage"]["input_tokens"], 10);
    assert_eq!(values[0]["usage"]["output_tokens"], 3);
    assert_eq!(values[1]["type"], "message_stop");
    assert!(finish_stream(&mut kernel).is_empty());
}

/// Anthropic requires `stop_sequences` to be an array; an OpenAI Chat client
/// may send a single string, which must be wrapped instead of forwarded as-is.
#[test]
fn chat_string_stop_becomes_anthropic_stop_sequences_array() {
    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-5",
            "max_tokens": 64,
            "stop": "END",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(anthropic["stop_sequences"], json!(["END"]));

    let multiple = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-5",
            "max_tokens": 64,
            "stop": ["END", "STOP"],
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(multiple["stop_sequences"], json!(["END", "STOP"]));

    let absent = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-5",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert!(absent.get("stop_sequences").is_none());

    for empty in [json!(""), json!([])] {
        let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            json!({
                "model": "claude-sonnet-5",
                "max_tokens": 64,
                "stop": empty,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap();
        assert!(converted.get("stop_sequences").is_none());
    }

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-5",
            "max_output_tokens": 64,
            "stop": "END",
            "input": [{"role": "user", "content": "hi"}]
        }),
    )
    .unwrap();
    assert_eq!(responses["stop_sequences"], json!(["END"]));
}

/// Empty or all-null usage objects are placeholders too, not just numeric
/// zeros. They must not consume the pending finish reason or finalize the
/// stream before the real counts arrive.
#[test]
fn chat_empty_usage_only_chunk_does_not_end_anthropic_stream() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::AnthropicMessages,
    ));

    push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_empty_usage","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
    );
    push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_empty_usage","model":"model-a","choices":[{"index":0,"delta":{"content":"hello"}}]}

"#,
    );
    let finish = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_empty_usage","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#,
    );
    assert!(!finish.contains("event: message_delta"));

    for placeholder in [
        r#"data: {"id":"chat_empty_usage","model":"model-a","choices":[],"usage":{}}

"#,
        r#"data: {"id":"chat_empty_usage","model":"model-a","choices":[],"usage":{"prompt_tokens":null,"completion_tokens":null,"total_tokens":null}}

"#,
    ] {
        let output = push_stream_chunk(&mut kernel, placeholder);
        assert!(
            output.is_empty(),
            "an empty usage placeholder must not finalize: {output}"
        );
    }

    let real_usage = push_stream_chunk(
        &mut kernel,
        r#"data: {"id":"chat_empty_usage","model":"model-a","choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}

"#,
    );
    let values = sse_data_values(&real_usage);
    assert_eq!(values.len(), 2);
    assert_eq!(values[0]["type"], "message_delta");
    assert_eq!(values[0]["usage"]["input_tokens"], 10);
    assert_eq!(values[0]["usage"]["output_tokens"], 3);
    assert_eq!(values[1]["type"], "message_stop");
    assert!(finish_stream(&mut kernel).is_empty());
}

#[test]
fn anthropic_outbound_omits_sampling_params_while_thinking_is_enabled() {
    let convert = |model: &str, effort: Value| {
        convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
            json!({
                "model": model,
                "max_tokens": 4096,
                "temperature": 0.7,
                "top_p": 0.9,
                "messages": [{"role": "user", "content": "hi"}],
                "reasoning_effort": effort,
            }),
        )
        .unwrap()
    };

    // Budget (legacy) and Adaptive plans both enable thinking; Anthropic
    // rejects temperature/top_p in that combination.
    for (model, expected_type) in [
        ("claude-sonnet-4-5-20250929", "enabled"),
        ("claude-opus-5-5", "adaptive"),
    ] {
        let converted = convert(model, json!("high"));
        assert_eq!(converted["thinking"]["type"], expected_type, "{model}");
        assert!(
            converted.get("temperature").is_none(),
            "{model}: {converted}"
        );
        assert!(converted.get("top_p").is_none(), "{model}: {converted}");
    }

    // No thinking request keeps the caller's sampling parameters.
    let plain = convert("claude-opus-5-5", Value::Null);
    assert!(plain.get("thinking").is_none());
    assert_eq!(plain["temperature"], 0.7);
    assert_eq!(plain["top_p"], 0.9);

    // Disabled thinking is not "enabled"; sampling still passes through.
    let disabled = convert("claude-sonnet-4-5-20250929", json!("none"));
    assert_eq!(disabled["thinking"], json!({"type": "disabled"}));
    assert_eq!(disabled["temperature"], 0.7);
    assert_eq!(disabled["top_p"], 0.9);

    // EffortOnly writes `output_config.effort` without a thinking field.
    let effort_only = convert("claude-opus-5-5", json!("none"));
    assert!(effort_only.get("thinking").is_none());
    assert_eq!(effort_only["output_config"]["effort"], "low");
    assert_eq!(effort_only["temperature"], 0.7);
    assert_eq!(effort_only["top_p"], 0.9);
}

fn unsigned_tool_continuation_request(model: &str, effort: &str) -> Value {
    json!({
        "model": model,
        "max_output_tokens": 4096,
        "reasoning": {"effort": effort},
        "tools": [{"type": "function", "name": "Read", "parameters": {"type": "object"}}],
        "input": [
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "read the file"}]
            },
            {
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "unsigned trace"}]
            },
            {
                "type": "function_call",
                "call_id": "call_read",
                "name": "Read",
                "arguments": "{}"
            },
            {
                "type": "function_call_output",
                "call_id": "call_read",
                "output": "ok"
            }
        ]
    })
}

#[test]
fn non_claude_anthropic_relays_keep_unsigned_thinking_history() {
    // DeepSeek/GLM/Kimi `/anthropic` endpoints imitate the older Messages API:
    // they accept unsigned thinking history, so the second tool round must
    // keep both the reasoning block and the budget spelling.
    for model in ["deepseek-v4-pro", "glm-5.3", "kimi-k2.8"] {
        let converted = convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
            unsigned_tool_continuation_request(model, "high"),
        )
        .unwrap();

        assert_eq!(converted["thinking"]["type"], "enabled", "{model}");
        assert!(
            converted["thinking"]["budget_tokens"]
                .as_i64()
                .is_some_and(|budget| budget > 0),
            "{model}: {converted}"
        );
        let assistant = converted["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "assistant")
            .unwrap_or_else(|| panic!("{model}: missing assistant turn: {converted}"));
        let content = assistant["content"].as_array().unwrap();
        let types = content
            .iter()
            .map(|block| block["type"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(types, ["thinking", "tool_use"], "{model}: {converted}");
        assert_eq!(content[0]["thinking"], "unsigned trace", "{model}");
        assert!(
            content[0].get("signature").is_none(),
            "{model}: relays must not receive a fabricated signature: {converted}"
        );
    }
}

#[test]
fn claude_effort_only_tool_continuation_never_writes_thinking_disabled() {
    // `reasoning_effort: "none"` becomes EffortOnly on adaptive models. An
    // unsigned tool continuation must not degrade it to `thinking.disabled`,
    // which adaptive-only models reject with HTTP 400.
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        unsigned_tool_continuation_request("claude-opus-4-7", "none"),
    )
    .unwrap();

    assert!(
        converted.get("thinking").is_none(),
        "EffortOnly must not become disabled: {converted}"
    );
    assert_eq!(converted["output_config"]["effort"], "low");
    let assistant = converted["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant turn");
    let types = assistant["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    // Claude still enforces signed thinking history.
    assert_eq!(types, ["tool_use"], "{converted}");
}

#[test]
fn anthropic_outbound_merges_adjacent_user_turns_with_tool_results_first() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "tools": [{
                "type": "function",
                "function": {"name": "lookup", "parameters": {"type": "object"}}
            }],
            "messages": [
                {"role": "user", "content": "start"},
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_a",
                        "type": "function",
                        "function": {"name": "lookup", "arguments": "{}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_a", "content": "ok"},
                {"role": "user", "content": "after"}
            ]
        }),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3, "{converted}");
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[2]["role"], "user");
    let types = messages[2]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(types, ["tool_result", "text"], "{converted}");
    assert_eq!(messages[2]["content"][1]["text"], "after");
}

#[test]
fn anthropic_outbound_merges_assistant_turns_around_a_dropped_empty_user() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "start"},
                {"role": "assistant", "content": "first"},
                {"role": "user", "content": ""},
                {"role": "assistant", "content": "second"}
            ]
        }),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2, "{converted}");
    assert_eq!(messages[1]["role"], "assistant");
    let texts = messages[1]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["text"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(texts, ["first", "second"], "{converted}");
}

#[test]
fn anthropic_outbound_trims_trailing_assistant_whitespace() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5-20250929",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "start"},
                {"role": "assistant", "content": "answer   \n"}
            ]
        }),
    )
    .unwrap();

    let last = converted["messages"]
        .as_array()
        .unwrap()
        .last()
        .expect("assistant prefill");
    assert_eq!(last["role"], "assistant");
    assert_eq!(last["content"][0]["text"], "answer", "{converted}");
}

fn anthropic_mid_turn_system_request() -> Value {
    json!({
        "model": "deepseek-v4.1-flash",
        "max_tokens": 1024,
        "system": "You are Claude Code.",
        "tools": [{
            "name": "lookup",
            "input_schema": {"type": "object"}
        }],
        "messages": [
            {"role": "user", "content": "start"},
            {
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "id": "call_a", "name": "lookup", "input": {}},
                    {"type": "tool_use", "id": "call_b", "name": "lookup", "input": {}}
                ]
            },
            {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "call_a", "content": "a"}]
            },
            {
                "role": "system",
                "content": "<total_tokens>42 tokens left</total_tokens>"
            },
            {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "call_b", "content": "b"}]
            },
            {"role": "user", "content": "after"}
        ]
    })
}

#[test]
fn anthropic_mid_turn_system_is_deferred_until_the_chat_tool_batch_completes() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        anthropic_mid_turn_system_request(),
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    let roles = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        roles,
        [
            "system",
            "user",
            "assistant",
            "tool",
            "tool",
            "user",
            "user"
        ],
        "{converted}"
    );
    // Both parallel results stay adjacent to the assistant tool call; the
    // reminder lands after the whole batch and before the next real turn.
    assert_eq!(messages[3]["tool_call_id"], "call_a");
    assert_eq!(messages[4]["tool_call_id"], "call_b");
    assert_eq!(
        chat_message_text(&messages[5]),
        "<total_tokens>42 tokens left</total_tokens>"
    );
    assert_eq!(chat_message_text(&messages[6]), "after");
}

#[test]
fn anthropic_mid_turn_system_after_media_tool_result_keeps_chat_batch_contiguous() {
    let mut request = anthropic_mid_turn_system_request();
    request["messages"][2]["content"][0]["content"] = json!([
        {"type": "text", "text": "screenshot"},
        {
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": "image/png",
                "data": "iVBORw0KGgo="
            }
        }
    ]);
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        request,
    )
    .unwrap();

    let messages = converted["messages"].as_array().unwrap();
    let roles = messages
        .iter()
        .map(|message| message["role"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        roles,
        [
            "system",
            "user",
            "assistant",
            "tool",
            "tool",
            "user",
            "user",
            "user"
        ],
        "{converted}"
    );
    assert_eq!(messages[3]["tool_call_id"], "call_a");
    assert_eq!(messages[4]["tool_call_id"], "call_b");
    assert_eq!(
        chat_message_text(&messages[5]),
        "<total_tokens>42 tokens left</total_tokens>"
    );
    assert!(
        messages[6]["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["type"] == "image_url"),
        "synthetic tool image user turn must follow the completed batch: {converted}"
    );
    assert_eq!(chat_message_text(&messages[7]), "after");
}

#[test]
fn anthropic_mid_turn_system_is_deferred_until_the_responses_tool_batch_completes() {
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        anthropic_mid_turn_system_request(),
    )
    .unwrap();

    assert_eq!(converted["instructions"], "You are Claude Code.");
    let input = converted["input"].as_array().unwrap();
    let output_indices = input
        .iter()
        .enumerate()
        .filter(|(_, item)| item["type"] == "function_call_output")
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    assert_eq!(output_indices.len(), 2, "{converted}");
    assert_eq!(
        output_indices[1],
        output_indices[0] + 1,
        "parallel outputs must stay contiguous: {converted}"
    );
    let reminder_index = input
        .iter()
        .position(|item| {
            item.pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<total_tokens>"))
        })
        .expect("reminder input item");
    assert!(
        reminder_index > output_indices[1],
        "reminder must follow the whole tool batch: {converted}"
    );
    assert_eq!(input[reminder_index]["role"], "user");
    assert_eq!(
        input.last().unwrap()["content"][0]["text"],
        "after",
        "{converted}"
    );
}

/// When the all-zero usage-only chunk is the last usage before normal EOF, the
/// pending non-`stop` finish reason must survive and each target must emit one
/// terminal event.
#[test]
fn chat_zero_usage_only_then_eof_preserves_finish_reason_across_targets() {
    let source = concat!(
        "data: {\"id\":\"chat_zero_eof\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello\"},\"finish_reason\":\"length\"}]}\n\n",
        "data: {\"id\":\"chat_zero_eof\",\"model\":\"model-a\",\"choices\":[],\"usage\":{\"prompt_tokens\":0,\"completion_tokens\":0,\"total_tokens\":0}}\n\n",
    );

    for target in [
        AiProtocol::AnthropicMessages,
        AiProtocol::OpenAiResponses,
        AiProtocol::GeminiNative,
    ] {
        let output = collect_stream(
            ConversionRoute::new(AiProtocol::OpenAiChat, target),
            source.to_string(),
        );
        let values = sse_data_values(&output);
        match target {
            AiProtocol::AnthropicMessages => {
                let message_delta = values
                    .iter()
                    .find(|value| value["type"] == "message_delta")
                    .unwrap_or_else(|| panic!("message_delta missing: {output}"));
                assert_eq!(message_delta["delta"]["stop_reason"], "max_tokens");
                assert_eq!(occurrence_count(&output, "event: message_stop"), 1);
            }
            AiProtocol::OpenAiResponses => {
                let incomplete: Vec<_> = values
                    .iter()
                    .filter(|value| value["type"] == "response.incomplete")
                    .collect();
                assert_eq!(incomplete.len(), 1, "{output}");
                assert_eq!(incomplete[0]["response"]["status"], "incomplete");
                assert_eq!(
                    incomplete[0]["response"]["incomplete_details"]["reason"],
                    "max_output_tokens"
                );
            }
            AiProtocol::GeminiNative => {
                let finished: Vec<_> = values
                    .iter()
                    .filter(|value| value["candidates"][0]["finishReason"] == "MAX_TOKENS")
                    .collect();
                assert_eq!(finished.len(), 1, "{output}");
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn responses_target_never_writes_stop_for_any_source() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5",
            "messages": [{"role": "user", "content": "hi"}],
            "stop": ["END", "STOP"]
        }),
    )
    .unwrap();
    assert!(chat.get("stop").is_none());

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "claude-sonnet-5",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
            "stop_sequences": ["END"]
        }),
    )
    .unwrap();
    assert!(anthropic.get("stop").is_none());

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
        json!({
            "model": "gemini-2.5-pro",
            "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
            "generationConfig": {"stopSequences": ["END"]}
        }),
    )
    .unwrap();
    assert!(gemini.get("stop").is_none());

    for (source, value) in [
        (
            AiProtocol::OpenAiChat,
            json!({"model": "gpt-5", "messages": [], "stop": "END"}),
        ),
        (
            AiProtocol::AnthropicMessages,
            json!({"model": "claude", "max_tokens": 8, "messages": [], "stop_sequences": ["END"]}),
        ),
        (
            AiProtocol::GeminiNative,
            json!({"contents": [], "generationConfig": {"stopSequences": ["END"]}}),
        ),
    ] {
        let issues = crate::coding::proxy_gateway::transformer::check_lossy_conversion(
            ConversionRoute::new(source, AiProtocol::OpenAiResponses),
            &value,
        );
        assert_eq!(issues.len(), 1, "source={source:?}");
        assert!(issues[0].message.contains("stop sequences"));
    }
}

#[test]
fn gemini_response_schema_is_normalized_for_chat_and_responses() {
    let source = json!({
        "model": "gemini-2.5-pro",
        "contents": [{"role": "user", "parts": [{"text": "return json"}]}],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseSchema": {
                "type": "OBJECT",
                "propertyOrdering": ["name", "note"],
                "properties": {
                    "name": {"type": "STRING"},
                    "note": {"type": "STRING", "nullable": true},
                    "nested": {
                        "type": "OBJECT",
                        "nullable": true,
                        "properties": {"flag": {"type": "BOOLEAN"}}
                    }
                },
                "required": ["name"]
            }
        }
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    let format = &chat["response_format"];
    assert_eq!(format["type"], "json_schema");
    assert_eq!(format["json_schema"]["name"], "gemini_response");
    let schema = &format["json_schema"]["schema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["name"]["type"], "string");
    assert_eq!(
        schema["properties"]["note"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        schema["properties"]["nested"]["type"],
        json!(["object", "null"])
    );
    assert_eq!(
        schema["properties"]["nested"]["properties"]["flag"]["type"],
        "boolean"
    );
    assert!(schema.get("propertyOrdering").is_none());
    assert!(schema["properties"]["note"].get("nullable").is_none());

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
        source,
    )
    .unwrap();
    let format = &responses["text"]["format"];
    assert_eq!(format["type"], "json_schema");
    assert_eq!(format["name"], "gemini_response");
    assert_eq!(format["schema"]["type"], "object");
    assert_eq!(
        format["schema"]["properties"]["note"]["type"],
        json!(["string", "null"])
    );
}

#[test]
fn gemini_response_json_schema_is_kept_as_standard_json_schema() {
    let schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"ok": {"type": "boolean"}}
    });
    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
        json!({
            "model": "gemini-2.5-pro",
            "contents": [{"role": "user", "parts": [{"text": "return json"}]}],
            "generationConfig": {"responseJsonSchema": schema.clone()}
        }),
    )
    .unwrap();

    assert_eq!(responses["text"]["format"]["name"], "gemini_response");
    assert_eq!(responses["text"]["format"]["schema"], schema);
}

#[test]
fn gemini_stream_without_usage_delays_chat_finish_until_the_usage_tail() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::GeminiNative,
        AiProtocol::OpenAiChat,
    ));
    let content = push_stream_chunk(
        &mut kernel,
        "data: {\"responseId\":\"g1\",\"modelVersion\":\"m\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hello\"}]},\"finishReason\":\"STOP\"}]}\n\n",
    );
    assert!(content.contains("\"content\":\"hello\""));
    assert!(
        !content.contains("\"finish_reason\":\"stop\""),
        "a usage-less finish must be delayed: {content}"
    );
    assert!(!content.contains("data: [DONE]"));

    let tail = push_stream_chunk(
        &mut kernel,
        "data: {\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":2,\"totalTokenCount\":12}}\n\n",
    );
    assert!(tail.ends_with("data: [DONE]\n\n"), "tail={tail}");
    let values = sse_data_values(&tail);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["choices"][0]["finish_reason"], "stop");
    assert_eq!(values[0]["usage"]["prompt_tokens"], 10);
    assert_eq!(values[0]["usage"]["completion_tokens"], 2);
    assert!(
        values.iter().all(|value| value["choices"]
            .as_array()
            .is_some_and(|choices| !choices.is_empty())),
        "no empty choices frame is allowed: {tail}"
    );
    assert!(finish_stream(&mut kernel).is_empty());
}

#[test]
fn gemini_stream_max_tokens_survives_the_usage_tail_on_chat_target() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::GeminiNative,
        AiProtocol::OpenAiChat,
    ));
    let content = push_stream_chunk(
        &mut kernel,
        "data: {\"responseId\":\"g1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hello\"}]},\"finishReason\":\"MAX_TOKENS\"}]}\n\n",
    );
    assert!(
        !content.contains("\"finish_reason\":\""),
        "a usage-less finish must be delayed: {content}"
    );

    let tail = push_stream_chunk(
        &mut kernel,
        "data: {\"usageMetadata\":{\"promptTokenCount\":4,\"candidatesTokenCount\":1,\"totalTokenCount\":5}}\n\n",
    );
    let values = sse_data_values(&tail);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["choices"][0]["finish_reason"], "length");
    assert_eq!(values[0]["usage"]["prompt_tokens"], 4);
    assert!(tail.ends_with("data: [DONE]\n\n"));
}

#[test]
fn gemini_stream_finish_without_usage_still_completes_at_eof_on_chat_target() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::GeminiNative,
        AiProtocol::OpenAiChat,
    ));
    let pending = push_stream_chunk(
        &mut kernel,
        "data: {\"responseId\":\"g1\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hello\"}]},\"finishReason\":\"STOP\"}]}\n\n",
    );
    assert!(
        !pending.contains("\"finish_reason\":\""),
        "a usage-less finish must be delayed: {pending}"
    );

    let terminal = finish_stream(&mut kernel);
    assert!(
        terminal.ends_with("data: [DONE]\n\n"),
        "terminal={terminal}"
    );
    let values = sse_data_values(&terminal);
    assert_eq!(values.len(), 1);
    assert_eq!(values[0]["choices"][0]["finish_reason"], "stop");
    assert!(finish_stream(&mut kernel).is_empty());
}

#[test]
fn chat_usage_reads_top_level_cache_and_reasoning_counters_for_anthropic() {
    let response = |cached_key: &str, cached: u64| {
        json!({
            "id": "chat-usage",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 4,
                "total_tokens": 14,
                (cached_key): cached,
                "reasoning_tokens": 2
            }
        })
    };

    let top_level_cached = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        response("cached_tokens", 3),
    )
    .unwrap();
    assert_eq!(top_level_cached["usage"]["cache_read_input_tokens"], 3);
    assert_eq!(top_level_cached["usage"]["input_tokens"], 7);
    assert_eq!(
        top_level_cached["usage"]["output_tokens_details"]["thinking_tokens"],
        2
    );

    let deepseek = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        response("prompt_cache_hit_tokens", 9),
    )
    .unwrap();
    assert_eq!(deepseek["usage"]["cache_read_input_tokens"], 9);
    assert_eq!(deepseek["usage"]["input_tokens"], 1);
    assert_eq!(
        deepseek["usage"]["output_tokens_details"]["thinking_tokens"],
        2
    );

    let gemini = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        response("prompt_cache_hit_tokens", 9),
    )
    .unwrap();
    assert_eq!(gemini["usageMetadata"]["cachedContentTokenCount"], 9);
    assert_eq!(gemini["usageMetadata"]["thoughtsTokenCount"], 2);
}

#[test]
fn chat_stream_usage_reads_top_level_prompt_cache_hit_tokens() {
    let mut anthropic = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::AnthropicMessages,
    ));
    let start = push_stream_chunk(
        &mut anthropic,
        "data: {\"id\":\"chat-usage\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"}}]}\n\n",
    );
    assert!(start.contains("message_start"));
    let pending = push_stream_chunk(
        &mut anthropic,
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    );
    assert!(!pending.contains("message_delta"));
    let tail = push_stream_chunk(
        &mut anthropic,
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12,\"prompt_cache_hit_tokens\":9}}\n\n",
    );
    let values = sse_data_values(&tail);
    assert_eq!(values[0]["type"], "message_delta");
    assert_eq!(values[0]["usage"]["cache_read_input_tokens"], 9);
    assert_eq!(values[0]["usage"]["input_tokens"], 1);

    let mut gemini = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::GeminiNative,
    ));
    let _ = push_stream_chunk(
        &mut gemini,
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n",
    );
    let tail = push_stream_chunk(
        &mut gemini,
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12,\"prompt_cache_hit_tokens\":9}}\n\n",
    );
    let values = sse_data_values(&tail);
    assert_eq!(values[0]["usageMetadata"]["cachedContentTokenCount"], 9);
}

/// Issue #487: LiteLLM-style relays report the final usage in a chunk whose
/// `choices` is non-empty (`[{"index":0,"delta":{}}]`, no `finish_reason`)
/// instead of `choices: []`. Every target must still receive the counts, both
/// when the chunk and `[DONE]` are separated by a blank line and when a
/// single newline glues them into one SSE block.
#[test]
fn chat_trailing_usage_with_non_empty_choices_completes_all_targets() {
    const ISSUE_USAGE: &str = r#"{"completion_tokens":2,"prompt_tokens":5766,"total_tokens":5768,"completion_tokens_details":{"reasoning_tokens":0},"prompt_tokens_details":{"cached_tokens":5632},"cost":0.00050928}"#;
    let start = r#"data: {"id":"chat_issue_487","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant","content":"hello"}}]}"#;
    let finish = r#"data: {"id":"chat_issue_487","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
    let usage_line = format!(
        r#"data: {{"id":"chat_issue_487","model":"model-a","choices":[{{"index":0,"delta":{{}}}}],"usage":{ISSUE_USAGE}}}"#
    );
    let expected_anthropic_usage = json!({
        "input_tokens": 134,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 5632,
        "output_tokens": 2
    });

    for glued in [false, true] {
        let tail_separator = if glued { "\n" } else { "\n\n" };
        let source = format!("{start}\n\n{finish}\n\n{usage_line}{tail_separator}data: [DONE]\n\n");
        for target in PROTOCOLS {
            let output = collect_stream(
                ConversionRoute::new(AiProtocol::OpenAiChat, target),
                source.clone(),
            );
            let values = sse_data_values(&output);
            match target {
                AiProtocol::AnthropicMessages => {
                    let message_delta = values
                        .iter()
                        .find(|value| value["type"] == "message_delta")
                        .unwrap_or_else(|| panic!("message_delta missing: {output}"));
                    assert_eq!(message_delta["usage"], expected_anthropic_usage);
                    assert_eq!(occurrence_count(&output, "event: message_delta"), 1);
                    assert_eq!(occurrence_count(&output, "event: message_stop"), 1);
                    let delta_at = output.find("event: message_delta").unwrap();
                    let stop_at = output.find("event: message_stop").unwrap();
                    assert!(stop_at > delta_at, "message_stop must follow: {output}");
                }
                AiProtocol::OpenAiResponses => {
                    let completed: Vec<_> = values
                        .iter()
                        .filter(|value| value["type"] == "response.completed")
                        .collect();
                    assert_eq!(completed.len(), 1, "{output}");
                    let usage = &completed[0]["response"]["usage"];
                    assert_eq!(usage["input_tokens"], 5766);
                    assert_eq!(usage["output_tokens"], 2);
                    assert_eq!(usage["total_tokens"], 5768);
                    assert_eq!(usage["input_tokens_details"]["cached_tokens"], 5632);
                }
                AiProtocol::GeminiNative => {
                    let finished = values
                        .iter()
                        .find(|value| value["candidates"][0]["finishReason"] == "STOP")
                        .unwrap_or_else(|| panic!("Gemini finish missing: {output}"));
                    let usage = &finished["usageMetadata"];
                    assert_eq!(usage["promptTokenCount"], 5766);
                    assert_eq!(usage["candidatesTokenCount"], 2);
                    assert_eq!(usage["cachedContentTokenCount"], 5632);
                    assert_eq!(usage["totalTokenCount"], 5768);
                }
                AiProtocol::OpenAiChat => {
                    // Chat -> Chat is an identity route; the raw usage tail is
                    // passed through untouched, which is what Chat clients
                    // read. Assert the counts survive verbatim either way the
                    // upstream glued the events.
                    let usage_chunk = values
                        .iter()
                        .find(|value| value["usage"]["prompt_tokens"] == 5766)
                        .unwrap_or_else(|| panic!("Chat usage tail missing: {output}"));
                    assert_eq!(usage_chunk["usage"]["completion_tokens"], 2);
                    assert_eq!(usage_chunk["usage"]["total_tokens"], 5768);
                    assert_eq!(
                        usage_chunk["usage"]["prompt_tokens_details"]["cached_tokens"],
                        5632
                    );
                    assert_eq!(occurrence_count(&output, "[DONE]"), 1);
                }
            }
        }
    }
}

/// A non-empty `choices` tail carrying an all-zero placeholder must not end the
/// stream or consume the staged finish reason; the real usage tail still
/// completes it.
#[test]
fn chat_non_empty_zero_usage_tail_does_not_end_stream() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::AnthropicMessages,
    ));
    push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_zero_tail\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello\"}}]}\n\n",
    );
    let finish = push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_zero_tail\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    );
    assert!(!finish.contains("event: message_delta"));

    let placeholder = push_stream_chunk(
        &mut kernel,
        "data: {\"choices\":[{\"index\":0,\"delta\":{}}],\"usage\":{\"prompt_tokens\":0,\"completion_tokens\":0,\"total_tokens\":0}}\n\n",
    );
    assert!(!placeholder.contains("event: message_delta"));
    assert!(!placeholder.contains("event: message_stop"));

    let tail = push_stream_chunk(
        &mut kernel,
        "data: {\"choices\":[{\"index\":0,\"delta\":{}}],\"usage\":{\"prompt_tokens\":5766,\"completion_tokens\":2,\"total_tokens\":5768,\"prompt_tokens_details\":{\"cached_tokens\":5632}}}\n\n",
    );
    let values = sse_data_values(&tail);
    assert_eq!(values[0]["type"], "message_delta");
    assert_eq!(values[0]["usage"]["input_tokens"], 134);
    assert_eq!(values[0]["usage"]["cache_read_input_tokens"], 5632);
    assert_eq!(values[0]["usage"]["output_tokens"], 2);
    assert_eq!(values[1]["type"], "message_stop");
}

/// A later generic `stop` carrying the usage tail must not overwrite an
/// earlier, more specific `length`.
#[test]
fn chat_later_generic_stop_keeps_specific_finish_reason_across_targets() {
    let source = concat!(
        "data: {\"id\":\"chat_multi_finish\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello\"}}]}\n\n",
        "data: {\"id\":\"chat_multi_finish\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: {\"id\":\"chat_multi_finish\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
        "data: [DONE]\n\n",
    );

    let anthropic = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        source.to_string(),
    );
    let values = sse_data_values(&anthropic);
    let message_delta = values
        .iter()
        .find(|value| value["type"] == "message_delta")
        .unwrap_or_else(|| panic!("message_delta missing: {anthropic}"));
    assert_eq!(message_delta["delta"]["stop_reason"], "max_tokens");
    assert_eq!(message_delta["usage"]["input_tokens"], 10);
    assert_eq!(message_delta["usage"]["output_tokens"], 2);

    let gemini = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        source.to_string(),
    );
    let values = sse_data_values(&gemini);
    let finished = values
        .iter()
        .find(|value| value["candidates"][0]["finishReason"].is_string())
        .unwrap_or_else(|| panic!("Gemini finish missing: {gemini}"));
    assert_eq!(finished["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert_eq!(finished["usageMetadata"]["promptTokenCount"], 10);

    let responses = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        source.to_string(),
    );
    let values = sse_data_values(&responses);
    let incomplete: Vec<_> = values
        .iter()
        .filter(|value| value["type"] == "response.incomplete")
        .collect();
    assert_eq!(incomplete.len(), 1, "{responses}");
    assert_eq!(
        incomplete[0]["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
}

/// The upstream can report real usage before `finish_reason`; the terminal
/// event at `[DONE]` / EOF must still carry those counts.
#[test]
fn chat_usage_before_finish_survives_done_across_targets() {
    let source = concat!(
        "data: {\"id\":\"chat_usage_first\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello\"}}],\"usage\":{\"prompt_tokens\":5766,\"completion_tokens\":2,\"total_tokens\":5768,\"prompt_tokens_details\":{\"cached_tokens\":5632}}}\n\n",
        "data: {\"id\":\"chat_usage_first\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );

    let anthropic = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        source.to_string(),
    );
    let values = sse_data_values(&anthropic);
    let message_delta = values
        .iter()
        .find(|value| value["type"] == "message_delta")
        .unwrap_or_else(|| panic!("message_delta missing: {anthropic}"));
    assert_eq!(message_delta["usage"]["input_tokens"], 134);
    assert_eq!(message_delta["usage"]["cache_read_input_tokens"], 5632);
    assert_eq!(message_delta["usage"]["output_tokens"], 2);
    assert_eq!(occurrence_count(&anthropic, "event: message_stop"), 1);

    let gemini = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        source.to_string(),
    );
    let values = sse_data_values(&gemini);
    let finished = values
        .iter()
        .find(|value| value["candidates"][0]["finishReason"] == "STOP")
        .unwrap_or_else(|| panic!("Gemini finish missing: {gemini}"));
    assert_eq!(finished["usageMetadata"]["cachedContentTokenCount"], 5632);
    assert_eq!(finished["usageMetadata"]["candidatesTokenCount"], 2);
}

/// Relays hardcode early cache slots to `0` while the real count sits later
/// (cc-switch #8041). Stream and non-stream extraction must share the same
/// positive-only fallback order.
#[test]
fn chat_usage_stub_zero_cache_fields_fall_back_for_stream_and_json() {
    let stream = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        concat!(
            "data: {\"id\":\"chat_stub_zero\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":300,\"completion_tokens\":2,\"total_tokens\":302,\"prompt_tokens_details\":{\"cached_tokens\":0},\"prompt_cache_hit_tokens\":200}}\n\n",
        )
        .to_string(),
    );
    let values = sse_data_values(&stream);
    let message_delta = values
        .iter()
        .find(|value| value["type"] == "message_delta")
        .unwrap_or_else(|| panic!("message_delta missing: {stream}"));
    assert_eq!(message_delta["usage"]["cache_read_input_tokens"], 200);
    assert_eq!(message_delta["usage"]["input_tokens"], 100);

    let responses = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        concat!(
            "data: {\"id\":\"chat_stub_zero\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":300,\"completion_tokens\":2,\"total_tokens\":302,\"prompt_tokens_details\":{\"cached_tokens\":0},\"prompt_cache_hit_tokens\":200}}\n\n",
        )
        .to_string(),
    );
    let values = sse_data_values(&responses);
    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .unwrap_or_else(|| panic!("response.completed missing: {responses}"));
    assert_eq!(
        completed["response"]["usage"]["input_tokens_details"]["cached_tokens"],
        200
    );

    let converted = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "id": "chat_stub_zero",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 300,
                "completion_tokens": 4,
                "total_tokens": 304,
                "prompt_tokens_details": {
                    "cached_tokens": 0,
                    "cache_write_tokens": 0
                },
                "cache_read_input_tokens": 200,
                "cache_write_tokens": 5,
                "completion_tokens_details": {"reasoning_tokens": 0},
                "reasoning_tokens": 7
            }
        }),
    )
    .unwrap();
    assert_eq!(converted["usage"]["cache_read_input_tokens"], 200);
    assert_eq!(converted["usage"]["cache_creation_input_tokens"], 5);
    assert_eq!(converted["usage"]["input_tokens"], 95);
    assert_eq!(
        converted["usage"]["output_tokens_details"]["thinking_tokens"],
        7
    );

    // All-zero / absent slots still resolve to zero.
    let all_zero = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "id": "chat_stub_zero",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 300,
                "completion_tokens": 4,
                "total_tokens": 304,
                "prompt_tokens_details": {"cached_tokens": 0}
            }
        }),
    )
    .unwrap();
    assert_eq!(all_zero["usage"]["cache_read_input_tokens"], 0);
    assert_eq!(all_zero["usage"]["input_tokens"], 300);
}

#[test]
fn gemini_response_omits_empty_response_id_and_model_version() {
    let empty = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }]
        }),
    )
    .unwrap();
    assert!(empty.get("responseId").is_none());
    assert!(empty.get("modelVersion").is_none());

    let populated = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        json!({
            "id": "chat-1",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hi"},
                "finish_reason": "stop"
            }]
        }),
    )
    .unwrap();
    assert_eq!(populated["responseId"], "chat-1");
    assert_eq!(populated["modelVersion"], "model-a");
}

fn anthropic_stream_with_paused_tail(
    route: ConversionRoute,
    before: Vec<String>,
    after: Vec<String>,
) -> (String, String) {
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let upstream = stream::unfold(
        (
            before
                .into_iter()
                .collect::<std::collections::VecDeque<_>>(),
            after.into_iter().collect::<std::collections::VecDeque<_>>(),
            released,
            false,
        ),
        |(mut before, mut after, mut released, mut release_seen)| async move {
            if let Some(chunk) = before.pop_front() {
                return Some((
                    Ok::<Vec<u8>, String>(chunk.into_bytes()),
                    (before, after, released, release_seen),
                ));
            }
            if !release_seen {
                let _ = (&mut released).await;
                release_seen = true;
            }
            let chunk = after.pop_front()?;
            Some((
                Ok(chunk.into_bytes()),
                (before, after, released, release_seen),
            ))
        },
    );
    let mut output = convert_sse_stream(route, Box::pin(upstream));
    let mut before_bytes = Vec::new();
    loop {
        match futures_util::FutureExt::now_or_never(output.next()) {
            Some(Some(Ok(chunk))) => before_bytes.extend(chunk),
            Some(Some(Err(error))) => panic!("converted stream returned an error: {error}"),
            Some(None) | None => break,
        }
    }
    release.send(()).expect("release paused upstream tail");
    let after_bytes = crate::host::async_runtime::block_on(async move {
        let mut bytes = Vec::new();
        while let Some(chunk) = output.next().await {
            bytes.extend(chunk.expect("converted stream chunk"));
        }
        bytes
    });
    (
        String::from_utf8(before_bytes).expect("before output should be utf8"),
        String::from_utf8(after_bytes).expect("after output should be utf8"),
    )
}

fn sse_event_types(output: &str) -> Vec<String> {
    sse_data_values(output)
        .into_iter()
        .filter_map(|value| {
            value
                .get("type")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect()
}

fn assert_held_stop_anthropic_tail(before_output: &str, after_output: &str, label: &str) {
    let before_values = sse_data_values(before_output);
    assert!(
        before_values.iter().any(|value| {
            value["type"] == "content_block_delta"
                && value.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta")
        }),
        "{label}: content must stream before usage arrives: {before_output}"
    );
    assert!(
        before_values
            .iter()
            .all(|value| value["type"] != "content_block_stop"),
        "{label}: last block stop must wait for usage: {before_output}"
    );
    let after_values = sse_data_values(after_output);
    let after_types = after_values
        .iter()
        .filter_map(|value| value["type"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        after_types,
        ["content_block_stop", "message_delta", "message_stop"],
        "{label}: stop must be followed by the usage message_delta"
    );
    assert_eq!(
        after_values[1]["delta"]["stop_reason"], "end_turn",
        "{label}"
    );
    assert_eq!(after_values[1]["usage"]["input_tokens"], 100, "{label}");
    assert_eq!(after_values[1]["usage"]["output_tokens"], 20, "{label}");
    assert_eq!(
        after_values[1]["usage"]["cache_read_input_tokens"], 900,
        "{label}"
    );
}

#[test]
fn anthropic_plain_text_document_converts_to_chat_responses_and_gemini() {
    let source = json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 1024,
        "messages": [
            {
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
                    {
                        "type": "document",
                        "filename": "notes.txt",
                        "source": {
                            "type": "text",
                            "media_type": "text/plain",
                            "data": "line\n"
                        }
                    },
                    {
                        "type": "document",
                        "source": {
                            "type": "base64",
                            "media_type": "application/pdf",
                            "data": "JVBERi0xLjQK"
                        }
                    },
                    {
                        "type": "document",
                        "source": {
                            "type": "url",
                            "url": "https://example.com/manual.pdf"
                        }
                    },
                    {"type": "text", "text": "Read the log."}
                ]
            },
            {
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": "call_doc",
                    "name": "read_file",
                    "input": {"path": "app.log"}
                }]
            },
            {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "call_doc",
                    "content": [{
                        "type": "document",
                        "source": {
                            "type": "text",
                            "media_type": "text/plain",
                            "data": "line one"
                        }
                    }]
                }]
            }
        ]
    });

    let titled = "<document title=\"app.log\">\nboot ok\n</document>";
    let filename_titled = "<document title=\"notes.txt\">\nline\n</document>";
    let untitled = "<document>\nline one\n</document>";

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        source.clone(),
    )
    .unwrap();
    let chat_user_texts = chat["messages"][0]["content"]
        .as_array()
        .expect("chat user content parts")
        .iter()
        .map(|part| part["text"].as_str().expect("chat text part"))
        .collect::<Vec<_>>();
    assert_eq!(chat_user_texts, [titled, filename_titled, "Read the log."]);
    assert_eq!(chat["messages"][2]["role"], "tool");
    assert_eq!(chat["messages"][2]["content"], untitled);
    let chat_text = chat.to_string();
    assert!(!chat_text.contains("JVBERi0xLjQK"));
    assert!(!chat_text.contains("manual.pdf"));

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        source.clone(),
    )
    .unwrap();
    let responses_user_texts = responses["input"][0]["content"]
        .as_array()
        .expect("responses user content parts")
        .iter()
        .map(|part| {
            assert_eq!(part["type"], "input_text");
            part["text"].as_str().expect("responses text part")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        responses_user_texts,
        [titled, filename_titled, "Read the log."]
    );
    assert_eq!(responses["input"][2]["type"], "function_call_output");
    assert_eq!(responses["input"][2]["output"], untitled);
    let responses_text = responses.to_string();
    assert!(!responses_text.contains("JVBERi0xLjQK"));
    assert!(!responses_text.contains("manual.pdf"));

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source,
    )
    .unwrap();
    let gemini_user_parts = gemini["contents"][0]["parts"]
        .as_array()
        .expect("gemini user content parts");
    let gemini_user_texts = gemini_user_parts
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        gemini_user_texts,
        [titled, filename_titled, "Read the log."]
    );
    assert_eq!(
        gemini_user_parts[2]["inlineData"]["mimeType"],
        "application/pdf"
    );
    assert_eq!(gemini_user_parts[2]["inlineData"]["data"], "JVBERi0xLjQK");
    assert_eq!(
        gemini_user_parts[3]["fileData"]["fileUri"],
        "https://example.com/manual.pdf"
    );
    assert_eq!(
        gemini["contents"][2]["parts"][0]["functionResponse"]["response"]["result"],
        untitled
    );
}

#[test]
fn anthropic_sse_holds_last_block_stop_until_usage_message_delta() {
    let chat_before = vec![
        r#"data: {"id":"chatcmpl_hold","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant","content":"It is noon."}}]}

"#
        .to_string(),
        r#"data: {"id":"chatcmpl_hold","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

"#
        .to_string(),
    ];
    let chat_after = vec![
        r#"data: {"id":"chatcmpl_hold","model":"model-a","choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":900}}}

"#
        .to_string(),
        "data: [DONE]\n\n".to_string(),
    ];
    let (before_output, after_output) = anthropic_stream_with_paused_tail(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        chat_before.clone(),
        chat_after,
    );
    assert_held_stop_anthropic_tail(&before_output, &after_output, "chat");

    let responses_before = vec![
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_hold\",\"model\":\"model-a\",\"status\":\"in_progress\",\"output\":[],\"usage\":null}}\n\n".to_string(),
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[]}}\n\n".to_string(),
        "event: response.content_part.added\ndata: {\"type\":\"response.content_part.added\",\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"part\":{\"type\":\"output_text\",\"text\":\"\",\"annotations\":[]}}\n\n".to_string(),
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"delta\":\"It is noon.\"}\n\n".to_string(),
        "event: response.output_text.done\ndata: {\"type\":\"response.output_text.done\",\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"text\":\"It is noon.\"}\n\n".to_string(),
        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"It is noon.\",\"annotations\":[]}]}}\n\n".to_string(),
    ];
    let responses_after = vec![
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_hold\",\"model\":\"model-a\",\"status\":\"completed\",\"output\":[{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"It is noon.\",\"annotations\":[]}]}],\"usage\":{\"input_tokens\":1000,\"input_tokens_details\":{\"cached_tokens\":900},\"output_tokens\":20}}}\n\n".to_string(),
    ];
    let (before_output, after_output) = anthropic_stream_with_paused_tail(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        responses_before,
        responses_after,
    );
    assert_held_stop_anthropic_tail(&before_output, &after_output, "responses");

    // Residual held stops are flushed on EOF before the terminal frames.
    let (eof_output, eof_errors) = collect_stream_chunks(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        chat_before[..]
            .iter()
            .cloned()
            .map(|chunk| Ok(chunk.into_bytes()))
            .collect(),
    );
    assert!(eof_errors.is_empty());
    assert_eq!(
        sse_event_types(&eof_output),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ]
    );

    // Residual held stops are flushed before an upstream error frame.
    let mut error_chunks = chat_before
        .iter()
        .cloned()
        .map(|chunk| Ok(chunk.into_bytes()))
        .collect::<Vec<_>>();
    error_chunks.push(Err("upstream reset".to_string()));
    let (error_output, error_errors) = collect_stream_chunks(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        error_chunks,
    );
    assert!(error_errors.is_empty());
    assert_eq!(
        sse_event_types(&error_output),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "error",
        ]
    );
    assert!(error_output.contains("upstream reset"));
}

#[test]
fn deepseek_responses_plaintext_reasoning_content_converts_to_anthropic_and_replays() {
    let reasoning_item = json!({
        "id": "fixture_reasoning",
        "type": "reasoning",
        "summary": [],
        "content": [
            {"type": "reasoning_text", "text": "Need to call lookup."}
        ]
    });
    let response = json!({
        "id": "resp_deepseek",
        "status": "completed",
        "model": "deepseek-flash",
        "output": [
            reasoning_item,
            {
                "type": "function_call",
                "id": "call_lookup",
                "name": "lookup",
                "arguments": "{}"
            }
        ],
        "usage": {"input_tokens": 10, "output_tokens": 2}
    });

    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        response.clone(),
    )
    .unwrap();
    let thinking = anthropic["content"][0].clone();
    assert_eq!(thinking["type"], "thinking");
    assert_eq!(thinking["thinking"], "Need to call lookup.");
    let thinking_signature = thinking["signature"]
        .as_str()
        .expect("deepseek reasoning carries a versioned envelope signature");
    assert!(thinking_signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_eq!(
        decode_responses_reasoning_item(thinking_signature),
        Some(reasoning_item.clone())
    );
    assert_eq!(anthropic["content"][1]["type"], "tool_use");

    let chat = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        response,
    )
    .unwrap();
    assert_eq!(
        chat["choices"][0]["message"]["reasoning_content"],
        "Need to call lookup."
    );

    let stream_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        [
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_deepseek_stream\",\"model\":\"deepseek-flash\",\"status\":\"in_progress\",\"output\":[],\"usage\":null}}\n\n",
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"status\":\"in_progress\",\"summary\":[]}}\n\n",
            "event: response.reasoning_text.delta\ndata: {\"type\":\"response.reasoning_text.delta\",\"item_id\":\"rs_1\",\"output_index\":0,\"content_index\":0,\"delta\":\"Need to call lookup.\"}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[],\"content\":[{\"type\":\"reasoning_text\",\"text\":\"Need to call lookup.\"}]}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_deepseek_stream\",\"model\":\"deepseek-flash\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n",
        ]
        .concat(),
    );
    let stream_values = sse_data_values(&stream_output);
    let thinking_delta = stream_values
        .iter()
        .find(|value| {
            value["type"] == "content_block_delta"
                && value.pointer("/delta/type").and_then(Value::as_str) == Some("thinking_delta")
        })
        .unwrap_or_else(|| panic!("thinking_delta missing: {stream_output}"));
    assert_eq!(thinking_delta["delta"]["thinking"], "Need to call lookup.");
    let stream_signature = stream_values
        .iter()
        .find_map(|value| {
            (value["type"] == "content_block_delta"
                && value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta"))
            .then(|| value.pointer("/delta/signature").and_then(Value::as_str))
            .flatten()
        })
        .unwrap_or_else(|| panic!("signature_delta missing: {stream_output}"));
    assert!(stream_signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_eq!(
        decode_responses_reasoning_item(stream_signature),
        Some(json!({
            "id": "rs_1",
            "type": "reasoning",
            "summary": [],
            "content": [{"type": "reasoning_text", "text": "Need to call lookup."}]
        }))
    );

    let replay = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "deepseek-flash",
            "max_tokens": 1024,
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        thinking,
                        {"type": "tool_use", "id": "call_lookup", "name": "lookup", "input": {}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {"type": "tool_result", "tool_use_id": "call_lookup", "content": "lookup result"}
                    ]
                }
            ]
        }),
    )
    .unwrap();
    assert_eq!(replay["input"][0], reasoning_item);
    assert_eq!(replay["input"][1]["type"], "function_call");
    assert_eq!(replay["input"][1]["call_id"], "call_lookup");
    assert_eq!(replay["input"][2]["type"], "function_call_output");
    assert_eq!(replay["input"][2]["output"], "lookup result");
}

fn anthropic_responses_replay_request(thinking: Value) -> Value {
    json!({
        "model": "gpt-5.2",
        "max_tokens": 1024,
        "messages": [
            {
                "role": "assistant",
                "content": [
                    thinking,
                    {"type": "tool_use", "id": "call_lookup", "name": "lookup", "input": {}}
                ]
            },
            {
                "role": "user",
                "content": [
                    {"type": "tool_result", "tool_use_id": "call_lookup", "content": "lookup result"}
                ]
            }
        ]
    })
}

fn anthropic_stream_signature(output: &str) -> Option<String> {
    sse_data_values(output).into_iter().find_map(|value| {
        (value["type"] == "content_block_delta"
            && value.pointer("/delta/type").and_then(Value::as_str) == Some("signature_delta"))
        .then(|| {
            value
                .pointer("/delta/signature")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .flatten()
    })
}

#[test]
fn responses_encrypted_reasoning_roundtrips_through_anthropic_json_and_sse() {
    let original_item = json!({
        "id": "rs_openai",
        "type": "reasoning",
        "summary": [{"type": "summary_text", "text": "Plan."}],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT,
        "status": "completed",
        "content": [{"type": "reasoning_text", "text": "output-only plaintext"}]
    });
    let expected_item = json!({
        "id": "rs_openai",
        "type": "reasoning",
        "summary": [{"type": "summary_text", "text": "Plan."}],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    });
    let response = json!({
        "id": "resp_openai_encrypted",
        "status": "completed",
        "model": "gpt-5.2",
        "output": [original_item.clone()],
        "usage": {"input_tokens": 10, "output_tokens": 2}
    });

    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        response,
    )
    .unwrap();
    let thinking = anthropic["content"][0].clone();
    assert_eq!(thinking["type"], "thinking");
    assert_eq!(thinking["thinking"], "Plan.");
    let signature = thinking["signature"]
        .as_str()
        .expect("OpenAI encrypted reasoning carries a versioned envelope");
    assert!(signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_eq!(
        decode_responses_reasoning_item(signature),
        Some(expected_item.clone())
    );

    let stream_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        [
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_openai_encrypted_stream\",\"model\":\"gpt-5.2\",\"status\":\"in_progress\",\"output\":[],\"usage\":null}}\n\n".to_string(),
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_openai\",\"type\":\"reasoning\",\"status\":\"in_progress\",\"summary\":[]}}\n\n".to_string(),
            "event: response.reasoning_summary_text.delta\ndata: {\"type\":\"response.reasoning_summary_text.delta\",\"item_id\":\"rs_openai\",\"output_index\":0,\"summary_index\":0,\"delta\":\"Plan.\"}\n\n".to_string(),
            format!(
                "event: response.output_item.done\ndata: {}\n\n",
                json!({
                    "type": "response.output_item.done",
                    "output_index": 0,
                    "item": original_item,
                })
            ),
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_openai_encrypted_stream\",\"model\":\"gpt-5.2\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n".to_string(),
        ]
        .concat(),
    );
    let stream_signature = anthropic_stream_signature(&stream_output)
        .unwrap_or_else(|| panic!("signature_delta missing: {stream_output}"));
    assert!(stream_signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_eq!(
        decode_responses_reasoning_item(&stream_signature),
        Some(expected_item.clone())
    );

    for signature in [signature, stream_signature.as_str()] {
        let replay = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
            anthropic_responses_replay_request(json!({
                "type": "thinking",
                "thinking": "Plan.",
                "signature": signature
            })),
        )
        .unwrap();
        assert_eq!(replay["input"][0], expected_item);
        assert!(replay["input"][0].get("status").is_none());
        assert!(replay["input"][0].get("content").is_none());
        assert_eq!(replay["input"][1]["type"], "function_call");
    }
}

#[test]
fn responses_encrypted_only_reasoning_roundtrips_through_anthropic_json_and_sse() {
    let original_item = json!({
        "id": "rs_encrypted_only",
        "type": "reasoning",
        "summary": [],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT,
        "status": "completed"
    });
    let expected_item = json!({
        "id": "rs_encrypted_only",
        "type": "reasoning",
        "summary": [],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    });
    let response = json!({
        "id": "resp_encrypted_only",
        "status": "completed",
        "model": "gpt-5.2",
        "output": [original_item.clone()],
        "usage": {"input_tokens": 10, "output_tokens": 2}
    });

    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        response,
    )
    .unwrap();
    let thinking = anthropic["content"][0].clone();
    assert_eq!(thinking["type"], "thinking");
    assert_eq!(thinking["thinking"], "");
    let signature = thinking["signature"]
        .as_str()
        .expect("encrypted-only reasoning carries a versioned envelope");
    assert!(signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_eq!(
        decode_responses_reasoning_item(signature),
        Some(expected_item.clone())
    );

    let stream_output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages),
        [
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_encrypted_only_stream\",\"model\":\"gpt-5.2\",\"status\":\"in_progress\",\"output\":[],\"usage\":null}}\n\n".to_string(),
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_encrypted_only\",\"type\":\"reasoning\",\"status\":\"in_progress\",\"summary\":[]}}\n\n".to_string(),
            format!(
                "event: response.output_item.done\ndata: {}\n\n",
                json!({
                    "type": "response.output_item.done",
                    "output_index": 0,
                    "item": original_item,
                })
            ),
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_encrypted_only_stream\",\"model\":\"gpt-5.2\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n".to_string(),
        ]
        .concat(),
    );
    let stream_values = sse_data_values(&stream_output);
    let empty_thinking_start = stream_values
        .iter()
        .find(|value| {
            value["type"] == "content_block_start"
                && value["content_block"]["type"] == "thinking"
        })
        .unwrap_or_else(|| panic!("empty thinking block missing: {stream_output}"));
    assert_eq!(empty_thinking_start["content_block"]["thinking"], "");
    let stream_signature = anthropic_stream_signature(&stream_output)
        .unwrap_or_else(|| panic!("signature_delta missing: {stream_output}"));
    assert!(stream_signature.starts_with(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
    assert_eq!(
        decode_responses_reasoning_item(&stream_signature),
        Some(expected_item.clone())
    );

    for signature in [signature, stream_signature.as_str()] {
        let replay = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
            anthropic_responses_replay_request(json!({
                "type": "thinking",
                "thinking": "",
                "signature": signature
            })),
        )
        .unwrap();
        assert_eq!(replay["input"][0], expected_item);
    }
}

#[test]
fn openai_reasoning_envelope_history_is_hidden_from_anthropic_and_gemini_upstreams() {
    let envelope = encode_responses_reasoning_item(&json!({
        "id": "rs_history",
        "type": "reasoning",
        "summary": [{"type": "summary_text", "text": "Need to call lookup."}],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    }))
    .expect("envelope");
    let expected_item = json!({
        "id": "rs_history",
        "type": "reasoning",
        "summary": [{"type": "summary_text", "text": "Need to call lookup."}],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    });

    for assistant_content in [
        json!([
            {"type": "thinking", "thinking": "Need to call lookup.", "signature": envelope.clone()},
            {"type": "text", "text": "Done."}
        ]),
        json!([
            {"type": "redacted_thinking", "data": envelope.clone()},
            {"type": "text", "text": "Done."}
        ]),
    ] {
        let request = json!({
            "model": "claude-opus-5-5",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "start"},
                {"role": "assistant", "content": assistant_content}
            ]
        });

        let llm = anthropic_request_to_llm(request.clone());
        let assistant = llm
            .messages
            .iter()
            .find(|message| message.role == "assistant")
            .expect("assistant message");
        assert!(assistant.reasoning_signature.is_none());
        assert!(assistant.redacted_reasoning_content.is_none());
        assert!(assistant
            .transformer_metadata
            .contains_key(OPENAI_RESPONSES_REASONING_ITEM_METADATA_KEY));

        let anthropic_retry = AnthropicOutbound.request_from_llm(llm).unwrap();
        assert!(!anthropic_retry.to_string().contains("signature"));
        assert!(!anthropic_retry
            .to_string()
            .contains(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
        assert!(anthropic_retry["messages"][1]["content"][0]["text"] == "Done.");

        let gemini = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
            request.clone(),
        )
        .unwrap();
        assert!(!gemini
            .to_string()
            .contains(OPENAI_RESPONSES_REASONING_ITEM_MARKER));
        assert!(!gemini.to_string().contains(envelope.as_str()));
        assert!(!gemini
            .to_string()
            .contains(OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT));
        for content in gemini["contents"].as_array().unwrap() {
            for part in content["parts"].as_array().into_iter().flatten() {
                if let Some(signature) = part.get("thoughtSignature").and_then(Value::as_str) {
                    assert_ne!(signature, envelope.as_str());
                    assert_ne!(
                        signature,
                        OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
                    );
                }
            }
        }

        let responses = convert_request_value(
            ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
            request,
        )
        .unwrap();
        assert_eq!(responses["input"][1], expected_item);
        assert_eq!(responses["input"][2]["type"], "message");
        assert_eq!(
            responses["input"][2]["content"][0]["text"],
            "Done."
        );
    }
}

#[test]
fn responses_request_drops_orphan_reasoning_from_reasoning_only_assistant_history() {
    let envelope = encode_responses_reasoning_item(&json!({
        "id": "rs_orphan",
        "type": "reasoning",
        "summary": [],
        "encrypted_content": OPENAI_RESPONSES_FIXTURE_ENCRYPTED_CONTENT
    }))
    .expect("envelope");
    let converted = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        json!({
            "model": "gpt-5.2",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "start"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "", "signature": envelope}
                ]},
                {"role": "user", "content": "next"}
            ]
        }),
    )
    .unwrap();
    let input = converted["input"].as_array().unwrap();
    assert!(
        input.iter().all(|item| item["type"] != "reasoning"),
        "orphan reasoning item must not be replayed: {converted}"
    );
    assert_eq!(input.len(), 2);
}

#[test]
fn chat_response_missing_or_blank_finish_reason_uses_tool_use_for_anthropic() {
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages);
    for finish_reason in [Value::Null, json!("   ")] {
        let mut body = json!({
            "id": "chat_finish_fallback",
            "model": "claude-sonnet-4-5",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "checking",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read_file", "arguments": "{}"}
                    }]
                }
            }]
        });
        if !finish_reason.is_null() {
            body["choices"][0]["finish_reason"] = finish_reason;
        }
        let anthropic = convert_response_value(route, body).unwrap();
        assert_eq!(anthropic["stop_reason"], "tool_use");
    }

    let no_tool = convert_response_value(
        route,
        json!({
            "id": "chat_no_tool",
            "model": "claude-sonnet-4-5",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hello"}
            }]
        }),
    )
    .unwrap();
    assert_eq!(no_tool["stop_reason"], "end_turn");

    let explicit_stop = convert_response_value(
        route,
        json!({
            "id": "chat_explicit_stop",
            "model": "claude-sonnet-4-5",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "hello",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read_file", "arguments": "{}"}
                    }]
                },
                "finish_reason": "stop"
            }]
        }),
    )
    .unwrap();
    assert_eq!(explicit_stop["stop_reason"], "end_turn");

    let explicit_length = convert_response_value(
        route,
        json!({
            "id": "chat_explicit_length",
            "model": "claude-sonnet-4-5",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "partial"},
                "finish_reason": "length"
            }]
        }),
    )
    .unwrap();
    assert_eq!(explicit_length["stop_reason"], "max_tokens");
}

#[test]
fn chat_output_text_refusal_parts_and_top_level_refusal_become_anthropic_text() {
    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "id": "chat_refusal",
            "model": "claude-sonnet-4-5",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": [
                        {"type": "output_text", "text": "visible answer"},
                        {"type": "refusal", "refusal": "cannot comply"}
                    ],
                    "refusal": "top level refusal"
                },
                "finish_reason": "content_filter"
            }]
        }),
    )
    .unwrap();
    assert_eq!(anthropic["content"][0]["type"], "text");
    assert_eq!(anthropic["content"][0]["text"], "visible answer");
    assert_eq!(anthropic["content"][1]["type"], "text");
    assert_eq!(
        anthropic["content"][1]["text"],
        "cannot comply\ntop level refusal"
    );
    assert_eq!(anthropic["stop_reason"], "refusal");
}

#[test]
fn clinepass_chat_envelope_unwraps_for_non_stream_response_conversion() {
    let envelope = json!({
        "success": true,
        "id": "outer_response_id",
        "choices": null,
        "usage": {"prompt_tokens": 9, "completion_tokens": 2, "total_tokens": 11},
        "data": {
            "id": "inner_response_id",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "hello"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
        }
    });
    let responses = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        envelope.clone(),
    )
    .unwrap();
    assert_eq!(responses["id"], "outer_response_id");
    assert_eq!(responses["model"], "model-a");
    assert_eq!(responses["output"][0]["content"][0]["text"], "hello");
    assert_eq!(responses["usage"]["input_tokens"], 9);
    assert_eq!(responses["usage"]["output_tokens"], 2);

    let anthropic = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        envelope,
    )
    .unwrap();
    assert_eq!(anthropic["content"][0]["text"], "hello");
    assert_eq!(anthropic["usage"]["input_tokens"], 9);
    assert_eq!(anthropic["usage"]["output_tokens"], 2);
}

#[test]
fn chat_stream_inline_think_emits_safe_reasoning_delta_before_close_and_preserves_indentation() {
    let mut kernel = StreamKernel::new(ConversionRoute::new(
        AiProtocol::OpenAiChat,
        AiProtocol::OpenAiResponses,
    ));
    push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_think\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
    );
    let first = push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_think\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<think>line one\"}}]}\n\n",
    );
    let first_values = sse_data_values(&first);
    assert!(
        first_values.iter().any(|value| {
            value["type"] == "response.reasoning_summary_text.delta"
                && value["delta"] == "line one"
        }),
        "safe reasoning delta must stream before the close tag arrives: {first}"
    );
    assert!(!first_values
        .iter()
        .any(|value| value["type"] == "response.output_text.delta"));

    let partial_close = push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_think\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"</think\"}}]}\n\n",
    );
    let partial_values = sse_data_values(&partial_close);
    assert!(!partial_values.iter().any(|value| {
        value["type"] == "response.reasoning_summary_text.delta"
            || value["type"] == "response.output_text.delta"
    }));

    let mut output = String::new();
    output.push_str(&first);
    output.push_str(&partial_close);
    output.push_str(&push_stream_chunk(
        &mut kernel,
        "data: {\"id\":\"chat_think\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\">\\n    answer\\n  indented code\"},\"finish_reason\":\"stop\"}]}\n\n",
    ));
    output.push_str(&finish_stream(&mut kernel));
    let (content, reasoning) = responses_stream_text_and_reasoning(&output);
    assert_eq!(reasoning, "line one");
    assert_eq!(content, "    answer\n  indented code");
    assert!(!output.contains("<think>"));
    assert!(!output.contains("</think"));
}

#[test]
fn responses_orphan_tool_output_downgrades_to_user_without_any_assistant_tool_call() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call_output", "call_id": "call_orphan", "output": "orphan result"}
            ]
        }),
    )
    .unwrap();
    let messages = chat["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["role"], "user");
    let content = messages[1]["content"].as_str().unwrap();
    assert!(content.contains("call_orphan"), "content={content}");
    assert!(content.contains("orphan result"), "content={content}");
}

#[test]
fn chat_preserve_invalid_tool_calls_folds_malformed_history_and_is_idempotent() {
    let mut messages = vec![
        json!({"role": "system", "content": "system prompt"}),
        json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "prefix"}],
            "reasoning_content": "analysis",
            "tool_calls": [
                {
                    "id": "bad_1",
                    "type": "function",
                    "function": {"name": "lookup", "arguments": "not-json"}
                },
                {
                    "id": "good_1",
                    "type": "function",
                    "function": {"name": "lookup", "arguments": "{\"q\":\"ok\"}"}
                },
                {
                    "id": "empty_1",
                    "type": "function",
                    "function": {"name": "empty_args", "arguments": ""}
                }
            ]
        }),
        json!({"role": "tool", "tool_call_id": "bad_1", "content": "bad result"}),
        json!({"role": "tool", "tool_call_id": "good_1", "content": "good result"}),
        json!({"role": "tool", "tool_call_id": "empty_1", "content": "empty result"}),
    ];
    let recovered = crate::coding::proxy_gateway::transformer::openai::chat::preserve_invalid_tool_calls_as_text(
        &mut messages,
    );
    assert_eq!(recovered, 1);
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["reasoning_content"], "analysis");
    let tool_calls = messages[1]["tool_calls"].as_array().unwrap();
    assert_eq!(tool_calls.len(), 2);
    assert_eq!(tool_calls[0]["id"], "good_1");
    assert_eq!(tool_calls[1]["id"], "empty_1");
    let content_parts = messages[1]["content"].as_array().unwrap();
    assert_eq!(content_parts.len(), 3);
    assert_eq!(content_parts[0]["text"], "prefix");
    let note = content_parts[1]["text"].as_str().unwrap();
    assert!(note.contains("Historical tool call with invalid arguments"));
    assert!(note.contains("bad_1"));
    assert!(note.contains("not-json"));
    let result_context = content_parts[2]["text"].as_str().unwrap();
    assert!(result_context.contains("Historical tool result for invalid call bad_1"));
    assert!(result_context.contains("bad result"));
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[3]["role"], "tool");

    let before_second_pass = serde_json::to_vec(&messages).unwrap();
    let recovered_again = crate::coding::proxy_gateway::transformer::openai::chat::preserve_invalid_tool_calls_as_text(
        &mut messages,
    );
    assert_eq!(recovered_again, 0);
    assert_eq!(serde_json::to_vec(&messages).unwrap(), before_second_pass);
}

#[test]
fn chat_preserve_invalid_tool_calls_reused_call_id_belongs_to_valid_call() {
    let mut messages = vec![
        json!({
            "role": "assistant",
            "tool_calls": [{
                "id": "reuse_id",
                "type": "function",
                "function": {"name": "first", "arguments": "{\"broken\""}
            }]
        }),
        json!({
            "role": "assistant",
            "tool_calls": [{
                "id": "reuse_id",
                "type": "function",
                "function": {"name": "second", "arguments": "{}"}
            }]
        }),
        json!({"role": "tool", "tool_call_id": "reuse_id", "content": "result for second"}),
    ];
    let recovered = crate::coding::proxy_gateway::transformer::openai::chat::preserve_invalid_tool_calls_as_text(
        &mut messages,
    );
    assert_eq!(recovered, 1);
    assert!(messages[0].get("tool_calls").is_none());
    assert!(messages[0]["content"]
        .as_str()
        .unwrap()
        .contains("Historical tool call with invalid arguments"));
    assert_eq!(messages[1]["tool_calls"][0]["function"]["name"], "second");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "reuse_id");
    assert_eq!(messages[2]["content"], "result for second");
}

#[test]
fn responses_invalid_tool_arguments_fold_into_chat_text_history() {
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {
                    "type": "function_call",
                    "call_id": "bad_call",
                    "name": "lookup",
                    "arguments": "not-json"
                },
                {"type": "function_call_output", "call_id": "bad_call", "output": "tool output"}
            ]
        }),
    )
    .unwrap();
    let messages = chat["messages"].as_array().unwrap();
    assert!(messages.iter().all(|message| message["role"] != "tool"));
    let assistant = messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant history message");
    let content = assistant["content"].as_str().unwrap();
    assert!(content.contains("Historical tool call with invalid arguments"));
    assert!(content.contains("bad_call"));
    assert!(content.contains("Historical tool result for invalid call bad_call"));
}

#[test]
fn chat_and_responses_tool_schemas_strip_uri_format_without_touching_literals() {
    let schema = json!({
        "type": "object",
        "properties": {
            "home": {"type": "string", "format": "uri"},
            "when": {"type": "string", "format": "date-time"},
            "nested": {
                "type": "object",
                "additionalProperties": false,
                "properties": {"x": {"type": "string"}}
            },
            "nullRequiredClosed": {
                "type": "object",
                "additionalProperties": false,
                "required": null,
                "properties": {"y": {"type": "string"}}
            }
        },
        "additionalProperties": false,
        "default": {"format": "uri"},
        "examples": [{"format": "uri"}],
        "allOf": [{"properties": {"ref": {"type": "string", "format": "uri"}}}]
    });

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "input": "hi",
            "tools": [{
                "type": "function",
                "name": "lookup",
                "parameters": schema.clone()
            }]
        }),
    )
    .unwrap();
    let chat_params = &chat["tools"][0]["function"]["parameters"];
    assert!(chat_params["properties"]["home"].get("format").is_none());
    assert_eq!(chat_params["properties"]["when"]["format"], "date-time");
    assert_eq!(chat_params["properties"]["nested"]["required"], json!([]));
    assert_eq!(
        chat_params["properties"]["nullRequiredClosed"]["required"],
        json!([])
    );
    assert_eq!(chat_params["required"], json!([]));
    assert_eq!(chat_params["default"]["format"], "uri");
    assert_eq!(chat_params["examples"][0]["format"], "uri");
    assert!(chat_params["allOf"][0]["properties"]["ref"]
        .get("format")
        .is_none());

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "model-a",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "lookup", "parameters": schema.clone()}
            }]
        }),
    )
    .unwrap();
    let responses_params = &responses["tools"][0]["parameters"];
    assert!(responses_params["properties"]["home"]
        .get("format")
        .is_none());
    assert_eq!(responses_params["properties"]["when"]["format"], "date-time");
    assert!(responses_params["properties"]["nested"]
        .get("required")
        .is_none());
    assert_eq!(responses_params["default"]["format"], "uri");

    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        json!({
            "model": "claude-sonnet-4-5",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{
                "type": "function",
                "function": {"name": "lookup", "parameters": schema}
            }]
        }),
    )
    .unwrap();
    assert_eq!(
        anthropic["tools"][0]["input_schema"]["properties"]["home"]["format"],
        "uri"
    );
}

fn chat_stream_text_and_reasoning(output: &str) -> (String, String) {
    let mut content = String::new();
    let mut reasoning = String::new();
    for value in sse_data_values(output) {
        let Some(delta) = value.pointer("/choices/0/delta") else {
            continue;
        };
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            content.push_str(text);
        }
        if let Some(text) = delta.get("reasoning_content").and_then(Value::as_str) {
            reasoning.push_str(text);
        }
    }
    (content, reasoning)
}

#[test]
fn chat_stream_to_responses_stamps_monotonic_sequence_numbers_and_resets_per_stream() {
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);
    let input = [
        r#"data: {"id":"chat_seq","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
        r#"data: {"id":"chat_seq","model":"model-a","choices":[{"index":0,"delta":{"content":"hi"}}]}

"#,
        r#"data: {"id":"chat_seq","model":"model-a","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
        "data: [DONE]\n\n",
    ]
    .concat();
    let first = collect_stream(route, input.clone());
    let values = sse_data_values(&first);
    assert!(!values.is_empty());
    for (index, value) in values.iter().enumerate() {
        assert_eq!(
            value["sequence_number"],
            json!(index as u64),
            "unexpected sequence_number on {value}"
        );
    }
    assert!(first.contains("event: response.created"));
    assert!(first.contains("event: response.completed"));

    let second = collect_stream(route, input);
    let second_values = sse_data_values(&second);
    assert_eq!(second_values[0]["sequence_number"], 0);
    assert_eq!(
        second_values.last().unwrap()["sequence_number"],
        json!((second_values.len() - 1) as u64)
    );
}

#[test]
fn responses_identity_passthrough_does_not_inject_sequence_numbers() {
    let input = [
        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"model-a\"}}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"model\":\"model-a\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"total_tokens\":2}}}\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiResponses),
        input.clone(),
    );
    assert_eq!(output, input);
    assert!(!output.contains("sequence_number"));
}

#[test]
fn chat_stream_error_code_maps_rate_limit_for_responses_only() {
    let rate_limit =
        "data: {\"error\":{\"message\":\"slow down\",\"type\":\"rate_limit_error\"}}\n\n".to_string();
    let responses = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        rate_limit.clone(),
    );
    let values = sse_data_values(&responses);
    let error_event = values
        .iter()
        .find(|value| value["type"] == "error")
        .expect("responses error event");
    assert_eq!(error_event["code"], "rate_limit_exceeded");
    assert_eq!(error_event["message"], "slow down");
    assert_eq!(error_event["sequence_number"], 0);

    let anthropic = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        rate_limit,
    );
    let anthropic_values = sse_data_values(&anthropic);
    let anthropic_error = anthropic_values
        .iter()
        .find(|value| value["type"] == "error")
        .expect("anthropic error event");
    assert_eq!(anthropic_error["error"]["type"], "rate_limit_error");

    let explicit = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        "data: {\"error\":{\"message\":\"quota\",\"type\":\"rate_limit_error\",\"code\":\"429\"}}\n\n"
            .to_string(),
    );
    let explicit_values = sse_data_values(&explicit);
    let explicit_error = explicit_values
        .iter()
        .find(|value| value["type"] == "error")
        .expect("explicit error event");
    assert_eq!(explicit_error["code"], "429");
}

#[test]
fn chat_stream_to_responses_marks_message_phase_for_commentary_and_final_answer() {
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);
    let progress_with_tool = collect_stream(
        route,
        [
            r#"data: {"id":"chat_phase_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_phase_tool","model":"model-a","choices":[{"index":0,"delta":{"content":"Checking files."}}]}

"#,
            r#"data: {"id":"chat_phase_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let values = sse_data_values(&progress_with_tool);
    let message_added = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.added"
                && value.pointer("/item/type") == Some(&json!("message"))
        })
        .expect("message added");
    assert!(message_added["item"].get("phase").is_none());
    let message_done = values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value.pointer("/item/type") == Some(&json!("message"))
        })
        .expect("message done");
    assert_eq!(message_done["item"]["phase"], "commentary");
    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("response completed");
    let completed_message = completed["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "message")
        .expect("completed message item");
    assert_eq!(completed_message["phase"], "commentary");

    let plain_stop = collect_stream(
        route,
        [
            r#"data: {"id":"chat_phase_stop","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_phase_stop","model":"model-a","choices":[{"index":0,"delta":{"content":"Done."},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let stop_values = sse_data_values(&plain_stop);
    let stop_done = stop_values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value.pointer("/item/type") == Some(&json!("message"))
        })
        .expect("message done");
    assert_eq!(stop_done["item"]["phase"], "final_answer");
    let stop_completed = stop_values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("response completed");
    assert_eq!(
        stop_completed["response"]["output"][0]["phase"],
        "final_answer"
    );

    let truncated = collect_stream(
        route,
        [
            r#"data: {"id":"chat_phase_length","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_phase_length","model":"model-a","choices":[{"index":0,"delta":{"content":"Partial"},"finish_reason":"length"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let truncated_values = sse_data_values(&truncated);
    assert!(truncated_values.iter().all(|value| {
        value
            .get("phase")
            .is_none()
            && value.pointer("/item/phase").is_none()
            && value
                .pointer("/response/output")
                .and_then(Value::as_array)
                .is_none_or(|items| items.iter().all(|item| item.get("phase").is_none()))
    }));
    assert!(truncated.contains("event: response.incomplete"));

    let tool_then_text = collect_stream(
        route,
        [
            r#"data: {"id":"chat_phase_after_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_phase_after_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{}"}}]}}]}

"#,
            r#"data: {"id":"chat_phase_after_tool","model":"model-a","choices":[{"index":0,"delta":{"content":"All done."},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let after_tool_values = sse_data_values(&tool_then_text);
    let after_tool_done = after_tool_values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value.pointer("/item/type") == Some(&json!("message"))
        })
        .expect("message after tool done");
    assert_eq!(after_tool_done["item"]["phase"], "commentary");

    let anthropic_stream = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        [
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]
        .concat(),
    );
    assert!(!anthropic_stream.contains("\"phase\""));
}

#[test]
fn chat_response_to_responses_marks_phase_only_for_non_truncated_chat_turns() {
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);
    let commentary = convert_response_value(
        route,
        json!({
            "id": "resp_phase_1",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "checking",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read_file", "arguments": "{}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }),
    )
    .unwrap();
    assert_eq!(commentary["output"][0]["type"], "message");
    assert_eq!(commentary["output"][0]["phase"], "commentary");

    let final_answer = convert_response_value(
        route,
        json!({
            "id": "resp_phase_2",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }]
        }),
    )
    .unwrap();
    assert_eq!(final_answer["output"][0]["phase"], "final_answer");

    let truncated = convert_response_value(
        route,
        json!({
            "id": "resp_phase_3",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "partial"},
                "finish_reason": "length"
            }]
        }),
    )
    .unwrap();
    assert!(truncated["output"][0].get("phase").is_none());

    let requests = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "model": "model-a",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello"},
                {"role": "user", "content": "again"}
            ]
        }),
    )
    .unwrap();
    let assistant_input = requests["input"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "message" && item["role"] == "assistant")
        .expect("assistant input message");
    assert!(assistant_input.get("phase").is_none());
    assert!(assistant_input.get("status").is_none());
}

#[test]
fn chat_response_to_responses_completes_reasoning_id_message_status_and_tool_reasoning_content() {
    let response_id = "0123456789abcdef0123456789abcdef";
    let responses = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "id": response_id,
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "hello",
                    "reasoning_content": "think step",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "read_file", "arguments": "{\"path\":\"a\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
        }),
    )
    .unwrap();
    let output = responses["output"].as_array().unwrap();
    let reasoning = output
        .iter()
        .find(|item| item["type"] == "reasoning")
        .expect("reasoning item");
    assert_eq!(reasoning["id"], format!("rs_{response_id}_0"));
    assert_eq!(reasoning["status"], "completed");
    let message = output
        .iter()
        .find(|item| item["type"] == "message")
        .expect("message item");
    assert_eq!(message["status"], "completed");
    let tool = output
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("function call item");
    assert_eq!(tool["reasoning_content"], "think step");
}

#[test]
fn chat_response_to_responses_rejects_reasoning_only_and_blank_tool_name_turns() {
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);
    let reasoning_only = convert_response_value(
        route,
        json!({
            "id": "r1",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": "thinking"
                },
                "finish_reason": "stop"
            }]
        }),
    );
    assert!(matches!(
        reasoning_only,
        Err(ProtocolConversionError::Transform(message))
            if message.contains("reasoning without any assistant message or tool call")
    ));

    let blank_tool = convert_response_value(
        route,
        json!({
            "id": "r2",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "   ", "arguments": "{}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }),
    );
    assert!(matches!(
        blank_tool,
        Err(ProtocolConversionError::Transform(message))
            if message.contains("tool call(s) without a function name")
    ));

    let truncated_reasoning = convert_response_value(
        route,
        json!({
            "id": "r3",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": "thinking"
                },
                "finish_reason": "length"
            }]
        }),
    )
    .unwrap();
    assert_eq!(truncated_reasoning["status"], "incomplete");

    let reasoning_with_text = convert_response_value(
        route,
        json!({
            "id": "r4",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "answer",
                    "reasoning_content": "thinking"
                },
                "finish_reason": "stop"
            }]
        }),
    )
    .unwrap();
    assert_eq!(reasoning_with_text["status"], "completed");

    let mixed_tools = convert_response_value(
        route,
        json!({
            "id": "r5",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "bad",
                            "type": "function",
                            "function": {"name": " ", "arguments": "{}"}
                        },
                        {
                            "id": "good",
                            "type": "function",
                            "function": {"name": "lookup", "arguments": "{}"}
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        }),
    )
    .unwrap();
    let tool_items = mixed_tools["output"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "function_call")
        .collect::<Vec<_>>();
    assert_eq!(tool_items.len(), 1);
    assert_eq!(tool_items[0]["name"], "lookup");

    let refusal_only = convert_response_value(
        route,
        json!({
            "id": "r6",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "reasoning_content": "thinking",
                    "refusal": "cannot comply"
                },
                "finish_reason": "stop"
            }]
        }),
    )
    .unwrap();
    assert_eq!(refusal_only["status"], "completed");
}

#[test]
fn chat_stream_to_responses_fails_on_blank_tool_names_and_reasoning_only_turns() {
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);
    let blank_tool = collect_stream(
        route,
        [
            r#"data: {"id":"chat_stream_dropped","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_stream_dropped","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"   ","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let blank_values = sse_data_values(&blank_tool);
    let blank_failed = blank_values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("dropped tool response.failed");
    assert_eq!(
        blank_failed
            .pointer("/response/error/code")
            .and_then(Value::as_str),
        Some("upstream_tool_call_dropped")
    );
    assert!(!blank_tool.contains("event: response.completed"));
    assert!(!blank_tool.contains("response.output_item.added"));

    let reasoning_only = collect_stream(
        route,
        [
            r#"data: {"id":"chat_stream_reasoning_only","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_stream_reasoning_only","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"thinking"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    let reasoning_values = sse_data_values(&reasoning_only);
    let reasoning_failed = reasoning_values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("reasoning-only response.failed");
    assert_eq!(
        reasoning_failed
            .pointer("/response/error/code")
            .and_then(Value::as_str),
        Some("upstream_reasoning_only_turn")
    );
    assert!(!reasoning_only.contains("event: response.completed"));

    let reasoning_with_text = collect_stream(
        route,
        [
            r#"data: {"id":"chat_stream_reasoning_text","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_stream_reasoning_text","model":"model-a","choices":[{"index":0,"delta":{"content":"<think>thinking</think>answer"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    assert!(reasoning_with_text.contains("event: response.completed"));
    assert!(!reasoning_with_text.contains("event: response.failed"));

    let reasoning_with_tool = collect_stream(
        route,
        [
            r#"data: {"id":"chat_stream_reasoning_tool","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_stream_reasoning_tool","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"thinking"}}]}

"#,
            r#"data: {"id":"chat_stream_reasoning_tool","model":"model-a","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
            "data: [DONE]\n\n",
        ]
        .concat(),
    );
    assert!(reasoning_with_tool.contains("event: response.completed"));
    assert!(!reasoning_with_tool.contains("event: response.failed"));
}

#[test]
fn chat_stream_to_responses_eof_without_finish_reason_marks_incomplete_or_failed_and_preserves_usage()
{
    let route = ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses);
    let incomplete = collect_stream(
        route,
        [
            r#"data: {"id":"chat_eof_text","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_eof_text","model":"model-a","choices":[{"index":0,"delta":{"content":"partial answer"}}]}

"#,
            r#"data: {"id":"chat_eof_text","model":"model-a","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
        ]
        .concat(),
    );
    let incomplete_values = sse_data_values(&incomplete);
    let incomplete_terminal = incomplete_values
        .iter()
        .find(|value| value["type"] == "response.incomplete")
        .expect("response.incomplete at EOF");
    assert_eq!(incomplete_terminal["response"]["status"], "incomplete");
    assert_eq!(
        incomplete_terminal["response"]["incomplete_details"]["reason"],
        "max_output_tokens"
    );
    assert_eq!(incomplete_terminal["response"]["usage"]["input_tokens"], 5);
    assert_eq!(incomplete_terminal["response"]["usage"]["output_tokens"], 2);
    assert!(!incomplete.contains("event: response.completed"));
    assert!(incomplete.contains("partial answer"));

    let reasoning_only = collect_stream(
        route,
        [
            r#"data: {"id":"chat_eof_reasoning","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_eof_reasoning","model":"model-a","choices":[{"index":0,"delta":{"reasoning_content":"thinking"}}]}

"#,
            r#"data: {"id":"chat_eof_reasoning","model":"model-a","choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}

"#,
        ]
        .concat(),
    );
    let reasoning_values = sse_data_values(&reasoning_only);
    let reasoning_failed = reasoning_values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("reasoning-only EOF failed");
    assert_eq!(
        reasoning_failed
            .pointer("/response/error/code")
            .and_then(Value::as_str),
        Some("stream_truncated")
    );
    assert_eq!(
        reasoning_failed.pointer("/response/usage/input_tokens"),
        Some(&json!(5))
    );
    assert!(!reasoning_only.contains("event: response.incomplete"));
    assert!(!reasoning_only.contains("event: response.completed"));

    let no_output = collect_stream(
        route,
        r#"data: {"id":"chat_eof_empty","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#
        .to_string(),
    );
    let no_output_values = sse_data_values(&no_output);
    let no_output_failed = no_output_values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("empty EOF failed");
    assert_eq!(
        no_output_failed
            .pointer("/response/error/code")
            .and_then(Value::as_str),
        Some("stream_truncated")
    );

    let explicit_finish = collect_stream(
        route,
        [
            r#"data: {"id":"chat_eof_explicit","model":"model-a","choices":[{"index":0,"delta":{"role":"assistant"}}]}

"#,
            r#"data: {"id":"chat_eof_explicit","model":"model-a","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}]}

"#,
        ]
        .concat(),
    );
    assert!(explicit_finish.contains("event: response.completed"));
    assert!(!explicit_finish.contains("event: response.incomplete"));
    assert!(!explicit_finish.contains("event: response.failed"));
}

#[test]
fn chat_tool_call_extra_content_roundtrips_through_responses_and_chat_paths() {
    let extra_content = json!({"google": {"thought_signature": "sig-1"}});
    let responses = convert_response_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        json!({
            "id": "chat_extra",
            "model": "model-a",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [
                        {
                            "id": "call_1",
                            "type": "function",
                            "extra_content": extra_content.clone(),
                            "function": {"name": "lookup", "arguments": "{}"}
                        },
                        {
                            "id": "call_2",
                            "type": "function",
                            "extra_content": {},
                            "function": {"name": "empty_extra", "arguments": "{}"}
                        }
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        }),
    )
    .unwrap();
    let output_items = responses["output"].as_array().unwrap();
    let first = output_items
        .iter()
        .find(|item| item["call_id"] == "call_1")
        .expect("first function call");
    assert_eq!(first["extra_content"], extra_content);
    let second = output_items
        .iter()
        .find(|item| item["call_id"] == "call_2")
        .expect("second function call");
    assert!(second.get("extra_content").is_none());

    let chat_request = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        json!({
            "model": "model-a",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "lookup",
                    "arguments": "{}",
                    "extra_content": extra_content.clone()
                },
                {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
            ]
        }),
    )
    .unwrap();
    let chat_messages = chat_request["messages"].as_array().unwrap();
    let assistant = chat_messages
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant message");
    assert_eq!(assistant["tool_calls"][0]["extra_content"], extra_content);

    let stream_extra = json!({"google": {"thought_signature": "sig-stream"}});
    let stream_input = format!(
        concat!(
            "data: {{\"id\":\"chat_extra_stream\",\"model\":\"model-a\",\"choices\":[{{\"index\":0,\"delta\":{{\"role\":\"assistant\"}}}}]}}\n\n",
            "data: {{\"id\":\"chat_extra_stream\",\"model\":\"model-a\",\"choices\":[{{\"index\":0,\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"extra_content\":{extra},\"function\":{{\"name\":\"lookup\",\"arguments\":\"{{}}\"}}}}]}},\"finish_reason\":\"tool_calls\"}}],\"usage\":{{\"prompt_tokens\":3,\"completion_tokens\":1,\"total_tokens\":4}}}}\n\n",
            "data: [DONE]\n\n"
        ),
        extra = stream_extra
    );
    let streamed = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        stream_input,
    );
    let stream_values = sse_data_values(&streamed);
    let added = stream_values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.added"
                && value.pointer("/item/type") == Some(&json!("function_call"))
        })
        .expect("function call added");
    assert!(added["item"].get("extra_content").is_none());
    let done = stream_values
        .iter()
        .find(|value| {
            value["type"] == "response.output_item.done"
                && value.pointer("/item/type") == Some(&json!("function_call"))
        })
        .expect("function call done");
    assert_eq!(done["item"]["extra_content"], stream_extra);
    let completed = stream_values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("response completed");
    let completed_tool = completed["response"]["output"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type"] == "function_call")
        .expect("completed tool item");
    assert_eq!(completed_tool["extra_content"], stream_extra);
}

fn responses_event_frame(event_type: &str, payload: Value) -> String {
    format!("event: {event_type}\ndata: {payload}\n\n")
}

fn responses_created_frame(id: &str) -> String {
    responses_event_frame(
        "response.created",
        json!({
            "type": "response.created",
            "response": {"id": id, "model": "model-a"}
        }),
    )
}

fn responses_completed_frame(id: &str, output: Value) -> String {
    responses_event_frame(
        "response.completed",
        json!({
            "type": "response.completed",
            "response": {
                "id": id,
                "model": "model-a",
                "status": "completed",
                "output": output,
                "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
            }
        }),
    )
}

#[test]
fn responses_missing_text_suffix_is_recovered_from_done_and_terminal_events() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);

    let done_only = [
        responses_created_frame("resp_text_done"),
        responses_event_frame(
            "response.output_text.done",
            json!({
                "type": "response.output_text.done",
                "item_id": "msg_1",
                "output_index": 1,
                "content_index": 0,
                "text": "hello"
            }),
        ),
        responses_completed_frame(
            "resp_text_done",
            json!([{
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "hello"}]
            }]),
        ),
    ]
    .concat();
    let (content, _) = chat_stream_text_and_reasoning(&collect_stream(route, done_only));
    assert_eq!(content, "hello");

    let content_part_done = [
        responses_created_frame("resp_text_part"),
        responses_event_frame(
            "response.output_text.delta",
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_2",
                "output_index": 0,
                "content_index": 0,
                "delta": "par"
            }),
        ),
        responses_event_frame(
            "response.content_part.done",
            json!({
                "type": "response.content_part.done",
                "item_id": "msg_2",
                "output_index": 0,
                "content_index": 0,
                "part": {"type": "output_text", "text": "partial"}
            }),
        ),
        responses_completed_frame(
            "resp_text_part",
            json!([{
                "id": "msg_2",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "partial"}]
            }]),
        ),
    ]
    .concat();
    let (content, _) = chat_stream_text_and_reasoning(&collect_stream(route, content_part_done));
    assert_eq!(content, "partial");

    let item_done = [
        responses_created_frame("resp_text_item_done"),
        responses_event_frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": "msg_3",
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "late text"}]
                }
            }),
        ),
        responses_completed_frame(
            "resp_text_item_done",
            json!([{
                "id": "msg_3",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "late text"}]
            }]),
        ),
    ]
    .concat();
    let (content, _) = chat_stream_text_and_reasoning(&collect_stream(route, item_done));
    assert_eq!(content, "late text");

    let string_content = [
        responses_created_frame("resp_text_string"),
        responses_event_frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": "msg_4",
                    "type": "message",
                    "role": "assistant",
                    "content": "string only"
                }
            }),
        ),
        responses_completed_frame("resp_text_string", json!([])),
    ]
    .concat();
    let (content, _) = chat_stream_text_and_reasoning(&collect_stream(route, string_content));
    assert_eq!(content, "string only");

    let terminal_only = [
        responses_created_frame("resp_text_terminal"),
        responses_completed_frame(
            "resp_text_terminal",
            json!([{
                "id": "msg_5",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "terminal only"}]
            }]),
        ),
    ]
    .concat();
    let (content, _) = chat_stream_text_and_reasoning(&collect_stream(route, terminal_only));
    assert_eq!(content, "terminal only");
}

#[test]
fn responses_missing_reasoning_suffix_is_recovered_from_done_and_terminal_events() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);

    let summary_done = [
        responses_created_frame("resp_reason_done"),
        responses_event_frame(
            "response.reasoning_summary_text.done",
            json!({
                "type": "response.reasoning_summary_text.done",
                "item_id": "rs_1",
                "output_index": 0,
                "summary_index": 0,
                "text": "summary"
            }),
        ),
        responses_completed_frame(
            "resp_reason_done",
            json!([{
                "id": "rs_1",
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "summary"}]
            }]),
        ),
    ]
    .concat();
    let (_, reasoning) = chat_stream_text_and_reasoning(&collect_stream(route, summary_done));
    assert_eq!(reasoning, "summary");

    let reasoning_done = [
        responses_created_frame("resp_reasoning_text_done"),
        responses_event_frame(
            "response.reasoning_text.done",
            json!({
                "type": "response.reasoning_text.done",
                "item_id": "rs_2",
                "output_index": 0,
                "content_index": 0,
                "text": "reason"
            }),
        ),
        responses_completed_frame("resp_reasoning_text_done", json!([])),
    ]
    .concat();
    let (_, reasoning) = chat_stream_text_and_reasoning(&collect_stream(route, reasoning_done));
    assert_eq!(reasoning, "reason");

    let item_done = [
        responses_created_frame("resp_reasoning_item_done"),
        responses_event_frame(
            "response.reasoning_summary_text.delta",
            json!({
                "type": "response.reasoning_summary_text.delta",
                "item_id": "rs_3",
                "output_index": 0,
                "summary_index": 0,
                "delta": "sum"
            }),
        ),
        responses_event_frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": "rs_3",
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "summary!"}],
                    "content": [{"type": "reasoning_text", "text": "body"}]
                }
            }),
        ),
        responses_completed_frame(
            "resp_reasoning_item_done",
            json!([{
                "id": "rs_3",
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "summary!"}],
                "content": [{"type": "reasoning_text", "text": "body"}]
            }]),
        ),
    ]
    .concat();
    let (_, reasoning) = chat_stream_text_and_reasoning(&collect_stream(route, item_done));
    assert_eq!(reasoning, "summary!body");

    let terminal_only = [
        responses_created_frame("resp_reasoning_terminal"),
        responses_completed_frame(
            "resp_reasoning_terminal",
            json!([{
                "id": "rs_4",
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "terminal reason"}],
                "content": [{"type": "reasoning_text", "text": "terminal detail"}]
            }]),
        ),
    ]
    .concat();
    let (_, reasoning) = chat_stream_text_and_reasoning(&collect_stream(route, terminal_only));
    assert_eq!(reasoning, "terminal reasonterminal detail");
}

#[test]
fn responses_matching_delta_streams_add_no_extra_events_and_ignore_drift_snapshots() {
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);

    let base_text = [
        responses_created_frame("resp_match_text"),
        responses_event_frame(
            "response.output_text.delta",
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "delta": "hello"
            }),
        ),
        responses_completed_frame(
            "resp_match_text",
            json!([{
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "hello"}]
            }]),
        ),
    ]
    .concat();
    let with_matching_text_done = [
        responses_created_frame("resp_match_text"),
        responses_event_frame(
            "response.output_text.delta",
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "delta": "hello"
            }),
        ),
        responses_event_frame(
            "response.output_text.done",
            json!({
                "type": "response.output_text.done",
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "text": "hello"
            }),
        ),
        responses_event_frame(
            "response.content_part.done",
            json!({
                "type": "response.content_part.done",
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "part": {"type": "output_text", "text": "hello"}
            }),
        ),
        responses_event_frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": "msg_1",
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "hello"}]
                }
            }),
        ),
        responses_completed_frame(
            "resp_match_text",
            json!([{
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "hello"}]
            }]),
        ),
    ]
    .concat();
    assert_eq!(
        collect_stream(route, with_matching_text_done),
        collect_stream(route, base_text)
    );

    let base_reasoning = [
        responses_created_frame("resp_match_reasoning"),
        responses_event_frame(
            "response.reasoning_summary_text.delta",
            json!({
                "type": "response.reasoning_summary_text.delta",
                "item_id": "rs_1",
                "output_index": 0,
                "summary_index": 0,
                "delta": "why"
            }),
        ),
        responses_completed_frame(
            "resp_match_reasoning",
            json!([{
                "id": "rs_1",
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "why"}]
            }]),
        ),
    ]
    .concat();
    let with_matching_reasoning_done = [
        responses_created_frame("resp_match_reasoning"),
        responses_event_frame(
            "response.reasoning_summary_text.delta",
            json!({
                "type": "response.reasoning_summary_text.delta",
                "item_id": "rs_1",
                "output_index": 0,
                "summary_index": 0,
                "delta": "why"
            }),
        ),
        responses_event_frame(
            "response.reasoning_summary_text.done",
            json!({
                "type": "response.reasoning_summary_text.done",
                "item_id": "rs_1",
                "output_index": 0,
                "summary_index": 0,
                "text": "why"
            }),
        ),
        responses_event_frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": "rs_1",
                    "type": "reasoning",
                    "summary": [{"type": "summary_text", "text": "why"}]
                }
            }),
        ),
        responses_completed_frame(
            "resp_match_reasoning",
            json!([{
                "id": "rs_1",
                "type": "reasoning",
                "summary": [{"type": "summary_text", "text": "why"}]
            }]),
        ),
    ]
    .concat();
    assert_eq!(
        collect_stream(route, with_matching_reasoning_done),
        collect_stream(route, base_reasoning)
    );

    let drifted = [
        responses_created_frame("resp_drift"),
        responses_event_frame(
            "response.output_text.delta",
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "delta": "hello"
            }),
        ),
        responses_event_frame(
            "response.output_text.done",
            json!({
                "type": "response.output_text.done",
                "item_id": "msg_1",
                "output_index": 0,
                "content_index": 0,
                "text": "different"
            }),
        ),
        responses_completed_frame(
            "resp_drift",
            json!([{
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "different"}]
            }]),
        ),
    ]
    .concat();
    let (content, _) = chat_stream_text_and_reasoning(&collect_stream(route, drifted));
    assert_eq!(content, "hello");
}

fn responses_stream_text_and_reasoning(output: &str) -> (String, String) {
    let mut content = String::new();
    let mut reasoning = String::new();
    for value in sse_data_values(output) {
        match value["type"].as_str() {
            Some("response.output_text.delta") | Some("response.content_part.delta") => {
                if let Some(text) = value["delta"].as_str() {
                    content.push_str(text);
                }
            }
            Some("response.reasoning_summary_text.delta")
            | Some("response.reasoning_text.delta") => {
                if let Some(text) = value["delta"].as_str() {
                    reasoning.push_str(text);
                }
            }
            _ => {}
        }
    }
    (content, reasoning)
}

#[test]
fn gemini_thinking_config_capability_matrix_and_newer_versions() {
    let convert_with_chat = |model: &str, effort: &str| {
        convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            json!({
                "model": model,
                "reasoning_effort": effort,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap()
    };

    // `minimal` is accepted only by Flash-Lite (all generations) and Flash
    // 3.0 / 3.6.
    for model in [
        "gemini-3.0-flash",
        "gemini-3-flash",
        "gemini-3.6-flash",
        "gemini-3.5-flash-lite",
    ] {
        let converted = convert_with_chat(model, "minimal");
        assert_eq!(
            converted["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal",
            "{model}"
        );
        assert_eq!(
            converted["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true,
            "{model}"
        );
        let disabled = convert_with_chat(model, "none");
        assert_eq!(
            disabled["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal",
            "{model}"
        );
    }

    // Other 3+ flash/pro models downgrade minimal / none to low.
    for model in [
        "gemini-3.8-flash",
        "gemini-4-flash",
        "gemini-3.1-pro-preview",
        "gemini-4-pro",
    ] {
        for effort in ["minimal", "none"] {
            let converted = convert_with_chat(model, effort);
            assert_eq!(
                converted["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                "low",
                "{model} effort={effort}"
            );
        }
    }

    // `medium` is rejected only by Gemini 3.0 Pro; later generations keep it.
    let pro_30_medium = convert_with_chat("gemini-3.0-pro", "medium");
    assert_eq!(
        pro_30_medium["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    let pro_4_medium = convert_with_chat("gemini-4-pro", "medium");
    assert_eq!(
        pro_4_medium["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "medium"
    );

    // Non-gemini-<version>-<family> ids and non-chat segments skip thinkingConfig.
    for model in [
        "gemma-3-27b",
        "gemini-pro",
        "gemini-exp-1206",
        "gemini-2.5-flash-transcribe",
        "gemini-3.8-flash-tts",
    ] {
        let converted = convert_with_chat(model, "high");
        assert!(
            converted
                .pointer("/generationConfig/thinkingConfig")
                .is_none(),
            "{model}"
        );
    }

    // Gemini 5 Pro is numerically >= 3: thinkingLevel path stays intact, and
    // tool-result media nests under functionResponse.parts.
    let gemini_5 = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        json!({
            "model": "gemini-5-pro",
            "max_tokens": 1024,
            "output_config": {"effort": "medium"},
            "messages": [
                {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "call_look",
                        "name": "look",
                        "input": {}
                    }]
                },
                {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_look",
                        "content": [{
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/jpeg",
                                "data": "SU1BR0U="
                            }
                        }]
                    }]
                }
            ]
        }),
    )
    .unwrap();
    assert_eq!(
        gemini_5["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "medium"
    );
    assert!(gemini_5["generationConfig"]["thinkingConfig"]
        .get("thinkingBudget")
        .is_none());
    assert_eq!(
        gemini_5["contents"][1]["parts"][0]["functionResponse"]["parts"][0]["inlineData"]["data"],
        "SU1BR0U="
    );
}

#[test]
fn gemini_3_thinking_level_maps_ultra_like_max_with_small_max_tokens() {
    let convert_with_chat = |model: &str, effort: &str| {
        convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            json!({
                "model": model,
                "reasoning_effort": effort,
                "max_tokens": 4096,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap()
    };
    for model in ["gemini-3-pro", "gemini-3.0-flash"] {
        let ultra = convert_with_chat(model, "ultra");
        let max = convert_with_chat(model, "max");
        assert_eq!(
            ultra["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "high",
            "{model}"
        );
        assert_eq!(ultra, max, "{model} ultra must map like max");
    }
}

#[test]
fn gemini_4_neon_and_hydrogen_accept_xhigh_while_other_models_downgrade() {
    let convert_with_chat = |model: &str, effort: &str| {
        convert_request_value(
            ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
            json!({
                "model": model,
                "reasoning_effort": effort,
                "max_tokens": 4096,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        )
        .unwrap()
    };
    for model in [
        "gemini-4-neon",
        "gemini-4-neon-preview",
        "gemini-4.1-neon",
        "gemini-4-hydrogen",
        "gemini-5-neon",
        "models/gemini-4-neon",
    ] {
        for effort in ["xhigh", "XHIGH", "extra_high"] {
            let converted = convert_with_chat(model, effort);
            assert_eq!(
                converted["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                "xhigh",
                "{model} effort={effort}"
            );
        }
        assert_eq!(
            convert_with_chat(model, "max")["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "high",
            "{model} max stays high"
        );
        assert_eq!(
            convert_with_chat(model, "high")["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "high",
            "{model} high stays high"
        );
    }
    for model in [
        "gemini-4-argon",
        "gemini-4-carbon",
        "gemini-4-pro",
        "gemini-3-pro",
        "gemini-3-neon",
    ] {
        for effort in ["xhigh", "extra_high"] {
            let converted = convert_with_chat(model, effort);
            assert_eq!(
                converted["generationConfig"]["thinkingConfig"]["thinkingLevel"],
                "high",
                "{model} effort={effort} must downgrade to high"
            );
        }
    }
}

#[test]
fn anthropic_base64_and_url_documents_convert_to_gemini_media_parts() {
    let source = |model: &str| {
        json!({
            "model": model,
            "max_tokens": 1024,
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "document",
                            "cache_control": {"type": "ephemeral"},
                            "source": {
                                "type": "base64",
                                "data": "JVBERi0xLjQK"
                            }
                        },
                        {
                            "type": "document",
                            "source": {
                                "type": "url",
                                "media_type": "application/pdf",
                                "url": "https://example.com/manual.pdf"
                            }
                        },
                        {
                            "type": "document",
                            "title": "app.log",
                            "source": {
                                "type": "text",
                                "media_type": "text/plain",
                                "data": "boot ok"
                            }
                        }
                    ]
                },
                {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "call_doc",
                        "name": "read_file",
                        "input": {"path": "manual.pdf"}
                    }]
                },
                {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_doc",
                        "content": [
                            {
                                "type": "document",
                                "source": {
                                    "type": "base64",
                                    "data": "VE9PTFBERg=="
                                }
                            },
                            {
                                "type": "document",
                                "source": {
                                    "type": "url",
                                    "url": "https://example.com/tool.pdf"
                                }
                            }
                        ]
                    }]
                }
            ]
        })
    };

    let gemini_3 = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source("gemini-3-pro-preview"),
    )
    .unwrap();
    let user_parts = gemini_3["contents"][0]["parts"]
        .as_array()
        .expect("gemini user parts");
    assert_eq!(user_parts.len(), 3);
    assert_eq!(user_parts[0]["inlineData"]["mimeType"], "application/pdf");
    assert_eq!(user_parts[0]["inlineData"]["data"], "JVBERi0xLjQK");
    assert_eq!(user_parts[1]["fileData"]["mimeType"], "application/pdf");
    assert_eq!(
        user_parts[1]["fileData"]["fileUri"],
        "https://example.com/manual.pdf"
    );
    assert_eq!(
        user_parts[2]["text"],
        "<document title=\"app.log\">\nboot ok\n</document>"
    );
    let tool_response_3 = &gemini_3["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(
        tool_response_3["parts"][0]["inlineData"]["mimeType"],
        "application/pdf"
    );
    assert_eq!(
        tool_response_3["parts"][0]["inlineData"]["data"],
        "VE9PTFBERg=="
    );
    assert_eq!(
        tool_response_3["parts"][1]["fileData"]["fileUri"],
        "https://example.com/tool.pdf"
    );

    let gemini_2_5 = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        source("gemini-2.5-pro"),
    )
    .unwrap();
    let tool_parts_2_5 = gemini_2_5["contents"][2]["parts"]
        .as_array()
        .expect("gemini 2.5 tool parts");
    assert!(tool_parts_2_5[0]["functionResponse"].get("parts").is_none());
    assert_eq!(
        tool_parts_2_5[1]["text"],
        "[ai-toolbox: media output of tool call call_doc]"
    );
    assert_eq!(
        tool_parts_2_5[2]["inlineData"]["mimeType"],
        "application/pdf"
    );
    assert_eq!(tool_parts_2_5[2]["inlineData"]["data"], "VE9PTFBERg==");
    assert_eq!(
        tool_parts_2_5[3]["fileData"]["fileUri"],
        "https://example.com/tool.pdf"
    );

    // The IR keeps cache_control and the base64 data URL for Gemini media.
    let llm = anthropic_request_to_llm(source("gemini-3-pro-preview"));
    let MessageContent::Parts(parts) = &llm.messages[0].content else {
        panic!("expected parts");
    };
    assert_eq!(parts[0].part_type, "document");
    assert_eq!(parts[0].cache_control, Some(json!({"type": "ephemeral"})));
    let document = parts[0].document.as_ref().expect("document part");
    assert_eq!(document.url, "data:application/pdf;base64,JVBERi0xLjQK");
    assert_eq!(document.mime_type, "application/pdf");
}

#[test]
fn anthropic_tool_result_documents_stay_out_of_chat_and_responses_tool_output() {
    let request = json!({
        "model": "claude-sonnet",
        "max_tokens": 1024,
        "tools": [{"name": "read_file", "input_schema": {"type": "object"}}],
        "messages": [
            {"role": "user", "content": "read the files"},
            {"role": "assistant", "content": [{
                "type": "tool_use",
                "id": "call_doc",
                "name": "read_file",
                "input": {}
            }]},
            {"role": "user", "content": [{
                "type": "tool_result",
                "tool_use_id": "call_doc",
                "content": [
                    {"type": "text", "text": "summary line"},
                    {
                        "type": "document",
                        "source": {
                            "type": "base64",
                            "media_type": "application/pdf",
                            "data": "U0VDUkVUX0JBU0U2NA=="
                        }
                    },
                    {
                        "type": "document",
                        "source": {
                            "type": "url",
                            "url": "https://example.com/private.pdf"
                        }
                    }
                ]
            }]}
        ]
    });
    let leaked_markers = [
        "document",
        "part_type",
        "document_url",
        "U0VDUkVUX0JBU0U2NA==",
        "https://example.com/private.pdf",
    ];

    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        request.clone(),
    )
    .expect("Chat conversion");
    let chat_tool_message = chat["messages"]
        .as_array()
        .expect("chat messages")
        .iter()
        .find(|message| message["role"] == "tool")
        .expect("chat tool message");
    let chat_output = chat_tool_message["content"]
        .as_str()
        .expect("chat tool output is plain text");
    assert_eq!(chat_output, "summary line");
    for marker in leaked_markers {
        assert!(
            !chat_output.contains(marker),
            "Chat tool output leaked {marker}: {chat_output}"
        );
    }

    let responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        request.clone(),
    )
    .expect("Responses conversion");
    let responses_tool_output = responses["input"]
        .as_array()
        .expect("responses input")
        .iter()
        .find(|item| item["type"] == "function_call_output")
        .expect("responses tool output")["output"]
        .as_str()
        .expect("responses tool output is plain text");
    assert_eq!(responses_tool_output, "summary line");
    for marker in leaked_markers {
        assert!(
            !responses_tool_output.contains(marker),
            "Responses tool output leaked {marker}: {responses_tool_output}"
        );
    }

    let gemini = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative),
        request,
    )
    .expect("Gemini conversion");
    let gemini_text = gemini.to_string();
    assert!(gemini_text.contains("\"inlineData\""), "{gemini_text}");
    assert!(
        gemini_text.contains("U0VDUkVUX0JBU0U2NA=="),
        "{gemini_text}"
    );
    assert!(gemini_text.contains("\"fileData\""), "{gemini_text}");
    assert!(
        gemini_text.contains("https://example.com/private.pdf"),
        "{gemini_text}"
    );
}

fn gemini_tool_rectification_request() -> Value {
    json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": "use tools"}],
        "tools": [
            {
                "name": "Skill",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "skill": {"type": "string"},
                        "args": {"type": "string"}
                    },
                    "required": ["skill"]
                }
            },
            {
                "name": "Bash",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "command": {"type": "string"},
                        "timeout": {"type": "number"}
                    },
                    "required": ["command"]
                }
            },
            {
                "name": "Pair",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "a": {"type": "string"},
                        "b": {"type": "string"}
                    },
                    "required": ["a"]
                }
            },
            {
                "name": "ConfigTool",
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "parameters": {
                            "type": "object",
                            "properties": {"mode": {"type": "string"}}
                        }
                    },
                    "required": ["parameters"]
                }
            }
        ]
    })
}

fn gemini_tool_rectification_response_body(include_finish_reason: bool) -> Value {
    let mut candidate = json!({
        "content": {
            "role": "model",
            "parts": [
                {
                    "functionCall": {
                        "id": "call_skill",
                        "name": "Skill",
                        "args": {
                            "name": "git-commit",
                            "parameters": {
                                "args": ["详细分析内容 编写提交信息 分多次提交代码"]
                            }
                        }
                    }
                },
                {
                    "functionCall": {
                        "id": "call_bash",
                        "name": "Bash",
                        "args": {"args": "git status"}
                    }
                },
                {
                    "functionCall": {
                        "id": "call_pair",
                        "name": "Pair",
                        "args": {"x": 1, "y": 2}
                    }
                },
                {
                    "functionCall": {
                        "id": "call_config",
                        "name": "ConfigTool",
                        "args": {"parameters": {"mode": "safe"}}
                    }
                }
            ]
        }
    });
    if include_finish_reason {
        candidate["finishReason"] = json!("STOP");
    }
    json!({
        "responseId": "resp_rectify",
        "modelVersion": "gemini-2.5-pro",
        "candidates": [candidate],
        "usageMetadata": {"promptTokenCount": 5, "totalTokenCount": 8}
    })
}

fn assert_rectified_tool_inputs(inputs: &std::collections::HashMap<String, Value>) {
    assert_eq!(
        inputs.get("Skill"),
        Some(&json!({
            "skill": "git-commit",
            "args": "详细分析内容 编写提交信息 分多次提交代码"
        }))
    );
    assert_eq!(inputs.get("Bash"), Some(&json!({"command": "git status"})));
    assert_eq!(inputs.get("Pair"), Some(&json!({"x": 1, "y": 2})));
    assert_eq!(
        inputs.get("ConfigTool"),
        Some(&json!({"parameters": {"mode": "safe"}}))
    );
}

#[test]
fn gemini_tool_call_args_are_rectified_in_non_stream_response() {
    let request_route =
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative);
    let (_, context) =
        convert_request_value_with_context(request_route, gemini_tool_rectification_request())
            .unwrap();
    assert_eq!(context.gemini_tool_schema_hints.len(), 4);

    let response_route =
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::AnthropicMessages);
    let body = gemini_tool_rectification_response_body(true);
    let anthropic = convert_response_value_with_context(
        response_route,
        body.clone(),
        Some(&context),
    )
    .unwrap();
    let inputs = anthropic["content"]
        .as_array()
        .expect("anthropic content")
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .map(|block| {
            (
                block["name"].as_str().unwrap_or_default().to_string(),
                block["input"].clone(),
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    assert_rectified_tool_inputs(&inputs);

    // Without hints (or without an Anthropic -> Gemini request context) the
    // Gemini args pass through byte-for-byte unchanged.
    let without_hints = convert_response_value(response_route, body.clone()).unwrap();
    let skill = without_hints["content"]
        .as_array()
        .expect("anthropic content")
        .iter()
        .find(|block| block["name"] == "Skill")
        .expect("Skill tool_use");
    assert_eq!(
        skill["input"],
        json!({
            "name": "git-commit",
            "parameters": {"args": ["详细分析内容 编写提交信息 分多次提交代码"]}
        })
    );
    let bash = without_hints["content"]
        .as_array()
        .expect("anthropic content")
        .iter()
        .find(|block| block["name"] == "Bash")
        .expect("Bash tool_use");
    assert_eq!(bash["input"], json!({"args": "git status"}));
    let body_bytes = serde_json::to_vec(&body).unwrap();
    assert_eq!(
        convert_response_body(response_route, &body_bytes).unwrap(),
        convert_response_body_with_context(
            response_route,
            &body_bytes,
            Some(&ConversionContext::default()),
        )
        .unwrap()
    );

    let (_, chat_context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        gemini_tool_rectification_request(),
    )
    .unwrap();
    assert!(chat_context.gemini_tool_schema_hints.is_empty());
    let with_empty_chat_context = convert_response_value_with_context(
        response_route,
        body,
        Some(&chat_context),
    )
    .unwrap();
    assert_eq!(without_hints, with_empty_chat_context);
}

#[test]
fn gemini_tool_call_args_are_rectified_in_stream_response() {
    let request_route =
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::GeminiNative);
    let (_, context) =
        convert_request_value_with_context(request_route, gemini_tool_rectification_request())
            .unwrap();
    let stream_input = format!(
        "data: {}\n\n",
        serde_json::to_string(&gemini_tool_rectification_response_body(true)).unwrap()
    );
    let response_route = request_route.reverse();
    let output = collect_stream_with_context(
        response_route,
        stream_input.clone(),
        context,
    );
    let mut names_by_index = std::collections::HashMap::new();
    let mut inputs = std::collections::HashMap::new();
    for value in sse_data_values(&output) {
        match value["type"].as_str() {
            Some("content_block_start")
                if value["content_block"]["type"].as_str() == Some("tool_use") =>
            {
                names_by_index.insert(
                    value["index"].as_u64().unwrap_or_default(),
                    value["content_block"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                );
            }
            Some("content_block_delta")
                if value["delta"]["type"].as_str() == Some("input_json_delta") =>
            {
                let index = value["index"].as_u64().unwrap_or_default();
                let name = names_by_index.get(&index).cloned().unwrap_or_default();
                let arguments: Value = serde_json::from_str(
                    value["delta"]["partial_json"]
                        .as_str()
                        .unwrap_or_default(),
                )
                .expect("partial_json must be valid JSON");
                inputs.insert(name, arguments);
            }
            _ => {}
        }
    }
    assert_rectified_tool_inputs(&inputs);

    // Without hints the streamed arguments are left untouched.
    let without_hints = collect_stream(response_route, stream_input.clone());
    let mut raw_inputs = std::collections::HashMap::new();
    let mut raw_names_by_index = std::collections::HashMap::new();
    for value in sse_data_values(&without_hints) {
        match value["type"].as_str() {
            Some("content_block_start")
                if value["content_block"]["type"].as_str() == Some("tool_use") =>
            {
                raw_names_by_index.insert(
                    value["index"].as_u64().unwrap_or_default(),
                    value["content_block"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                );
            }
            Some("content_block_delta")
                if value["delta"]["type"].as_str() == Some("input_json_delta") =>
            {
                let index = value["index"].as_u64().unwrap_or_default();
                let name = raw_names_by_index.get(&index).cloned().unwrap_or_default();
                let arguments: Value = serde_json::from_str(
                    value["delta"]["partial_json"]
                        .as_str()
                        .unwrap_or_default(),
                )
                .expect("partial_json must be valid JSON");
                raw_inputs.insert(name, arguments);
            }
            _ => {}
        }
    }
    assert_eq!(
        raw_inputs.get("Skill"),
        Some(&json!({
            "name": "git-commit",
            "parameters": {"args": ["详细分析内容 编写提交信息 分多次提交代码"]}
        }))
    );
    assert_eq!(
        raw_inputs.get("Bash"),
        Some(&json!({"args": "git status"}))
    );
    assert_eq!(
        collect_stream_with_context(
            response_route,
            stream_input,
            ConversionContext::default(),
        ),
        without_hints
    );
}

#[test]
fn responses_ultra_reasoning_effort_keeps_anthropic_thinking_across_generations() {
    let request = |model: &str, effort: &str| {
        json!({
            "model": model,
            "reasoning": {"effort": effort},
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            }],
            "max_output_tokens": 64_000
        })
    };
    let route =
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    for model in ["claude-sonnet-4-5-20250929", "claude-opus-5-5", "claude-opus-4-6"] {
        let ultra = convert_request_value(route, request(model, "ultra")).unwrap();
        let max = convert_request_value(route, request(model, "max")).unwrap();
        assert_eq!(ultra, max, "{model}: ultra must match max");
    }
    let legacy =
        convert_request_value(route, request("claude-sonnet-4-5-20250929", "ultra")).unwrap();
    assert_eq!(
        legacy["thinking"],
        json!({"type": "enabled", "budget_tokens": 32_000})
    );
    let adaptive =
        convert_request_value(route, request("claude-opus-5-5", "ultra")).unwrap();
    assert_eq!(adaptive["thinking"]["type"], "adaptive");
    assert_eq!(adaptive["output_config"]["effort"], "max");
    let opus_4_6 =
        convert_request_value(route, request("claude-opus-4-6", "ultra")).unwrap();
    assert_eq!(opus_4_6["thinking"]["type"], "adaptive");
    assert_eq!(opus_4_6["output_config"]["effort"], "high");
}

#[test]
fn gemini_thinking_config_ignores_include_thoughts_false_and_negative_budgets() {
    let convert = |thinking_config: Value| {
        convert_request_value(
            ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
            json!({
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "generationConfig": {"thinkingConfig": thinking_config}
            }),
        )
        .unwrap()
    };
    let hidden_but_active = convert(json!({
        "includeThoughts": false,
        "thinkingBudget": 8192
    }));
    assert_eq!(hidden_but_active["reasoning_effort"], "medium");
    let hidden_only = convert(json!({"includeThoughts": false}));
    assert!(hidden_only.get("reasoning_effort").is_none());
    let hidden_level = convert(json!({
        "includeThoughts": false,
        "thinkingLevel": "high"
    }));
    assert_eq!(hidden_level["reasoning_effort"], "high");
    let dynamic_budget = convert(json!({
        "includeThoughts": true,
        "thinkingBudget": -1
    }));
    assert!(dynamic_budget.get("reasoning_effort").is_none());
    let zero_budget = convert(json!({"thinkingBudget": 0}));
    assert_eq!(zero_budget["reasoning_effort"], "none");
    let level_off = convert(json!({"thinkingLevel": "off"}));
    assert_eq!(level_off["reasoning_effort"], "none");
    let level_minimal = convert(json!({"thinkingLevel": "minimal"}));
    assert_eq!(level_minimal["reasoning_effort"], "low");
}

#[test]
fn responses_stream_extra_content_is_preserved_in_chat_tool_calls() {
    let extra = json!({"google": {"thought_signature": "sig-responses-stream"}});
    let custom_extra = json!({"google": {"thought_signature": "sig-custom-stream"}});
    let sse = [
        responses_created_frame("resp_extra"),
        format!(
            "event: response.output_item.added\ndata: {}\n\n",
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "id": "item_1",
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "lookup",
                    "extra_content": extra
                }
            })
        ),
        format!(
            "event: response.function_call_arguments.delta\ndata: {}\n\n",
            json!({
                "type": "response.function_call_arguments.delta",
                "item_id": "item_1",
                "output_index": 0,
                "delta": "{}"
            })
        ),
        format!(
            "event: response.output_item.added\ndata: {}\n\n",
            json!({
                "type": "response.output_item.added",
                "output_index": 1,
                "item": {
                    "id": "item_2",
                    "type": "custom_tool_call",
                    "call_id": "call_2",
                    "name": "apply_patch",
                    "input": "",
                    "extra_content": custom_extra
                }
            })
        ),
        format!(
            "event: response.custom_tool_call_input.delta\ndata: {}\n\n",
            json!({
                "type": "response.custom_tool_call_input.delta",
                "item_id": "item_2",
                "output_index": 1,
                "delta": "*** Begin Patch"
            })
        ),
        format!(
            "event: response.completed\ndata: {}\n\n",
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_extra",
                    "model": "model-a",
                    "status": "completed",
                    "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
                }
            })
        ),
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat),
        sse,
    );
    let values = sse_data_values(&output);
    let function_chunks: Vec<&Value> = values
        .iter()
        .filter(|value| {
            value
                .pointer("/choices/0/delta/tool_calls/0/extra_content")
                .is_some()
                && value.pointer("/choices/0/delta/tool_calls/0/type") != Some(&json!("responses_custom_tool"))
        })
        .collect();
    assert_eq!(function_chunks.len(), 1, "{output}");
    assert_eq!(
        function_chunks[0]
            .pointer("/choices/0/delta/tool_calls/0/extra_content"),
        Some(&extra)
    );
    let custom_chunks: Vec<&Value> = values
        .iter()
        .filter(|value| {
            value.pointer("/choices/0/delta/tool_calls/0/response_custom_tool_call")
                .is_some()
        })
        .collect();
    assert!(!custom_chunks.is_empty(), "{output}");
    let custom_with_extra: Vec<&Value> = custom_chunks
        .iter()
        .copied()
        .filter(|value| {
            value
                .pointer("/choices/0/delta/tool_calls/0/extra_content")
                .is_some()
        })
        .collect();
    assert_eq!(custom_with_extra.len(), 1, "{output}");
    assert_eq!(
        custom_with_extra[0].pointer("/choices/0/delta/tool_calls/0/extra_content"),
        Some(&custom_extra)
    );
}

#[test]
fn responses_completed_late_extra_content_is_forwarded_before_chat_finish() {
    let extra = json!({"google": {"thought_signature": "sig-late-terminal"}});
    let route = ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);
    let added = format!(
        "event: response.output_item.added\ndata: {}\n\n",
        json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {
                "id": "fc_late",
                "type": "function_call",
                "call_id": "call_late",
                "name": "lookup",
                "arguments": ""
            }
        })
    );
    let delta = format!(
        "event: response.function_call_arguments.delta\ndata: {}\n\n",
        json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_late",
            "output_index": 0,
            "delta": "{\"q\":\"x\"}"
        })
    );
    let done = format!(
        "event: response.output_item.done\ndata: {}\n\n",
        json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {
                "id": "fc_late",
                "type": "function_call",
                "call_id": "call_late",
                "name": "lookup",
                "arguments": "{\"q\":\"x\"}"
            }
        })
    );
    let completed = format!(
        "event: response.completed\ndata: {}\n\n",
        json!({
            "type": "response.completed",
            "response": {
                "id": "resp_late_extra",
                "model": "model-a",
                "status": "completed",
                "output": [{
                    "id": "fc_late",
                    "type": "function_call",
                    "call_id": "call_late",
                    "name": "lookup",
                    "arguments": "{\"q\":\"x\"}",
                    "extra_content": extra
                }],
                "usage": {"input_tokens": 2, "output_tokens": 1, "total_tokens": 3}
            }
        })
    );
    for (label, middle) in [
        ("open tool state", String::new()),
        ("closed tool state", done),
    ] {
        let sse = [
            responses_created_frame("resp_late_extra"),
            added.clone(),
            delta.clone(),
            middle,
            completed.clone(),
        ]
        .concat();
        let output = collect_stream(route, sse);
        let values = sse_data_values(&output);
        let extra_positions: Vec<usize> = values
            .iter()
            .enumerate()
            .filter(|(_, value)| {
                value.pointer("/choices/0/delta/tool_calls/0/extra_content") == Some(&extra)
            })
            .map(|(index, _)| index)
            .collect();
        assert_eq!(extra_positions.len(), 1, "{label}: {output}");
        let finish_position = values
            .iter()
            .position(|value| {
                value
                    .pointer("/choices/0/finish_reason")
                    .is_some_and(Value::is_string)
            })
            .unwrap_or_else(|| panic!("{label}: missing finish chunk: {output}"));
        assert!(
            extra_positions[0] < finish_position,
            "{label}: late extra_content must precede finish_reason: {output}"
        );
        assert_eq!(
            occurrence_count(&output, "sig-late-terminal"),
            1,
            "{label}: {output}"
        );
    }
}

#[test]
fn gemini_stream_and_json_thought_signatures_map_to_chat_extra_content() {
    let stream_input = [
        format!(
            "data: {}\n\n",
            json!({
                "responseId": "gemini_sig_stream",
                "modelVersion": "gemini-3-pro",
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {"id": "call_1", "name": "lookup", "args": {"q": "x"}},
                            "thoughtSignature": "CgR0ZXN0"
                        }]
                    }
                }]
            })
        ),
        format!(
            "data: {}\n\n",
            json!({
                "responseId": "gemini_sig_stream",
                "modelVersion": "gemini-3-pro",
                "candidates": [{"finishReason": "STOP"}],
                "usageMetadata": {
                    "promptTokenCount": 3,
                    "candidatesTokenCount": 2,
                    "totalTokenCount": 5
                }
            })
        ),
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        stream_input,
    );
    let values = sse_data_values(&output);
    let extra_values: Vec<&Value> = values
        .iter()
        .filter_map(|value| value.pointer("/choices/0/delta/tool_calls/0/extra_content"))
        .collect();
    assert_eq!(extra_values.len(), 1, "{output}");
    assert_eq!(
        extra_values[0],
        &json!({"google": {"thought_signature": "CgR0ZXN0"}})
    );

    let chat = convert_response_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "responseId": "gemini_sig_json",
            "modelVersion": "gemini-3-pro",
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {"id": "call_1", "name": "lookup", "args": {"q": "x"}},
                        "thoughtSignature": "CgR0ZXN0"
                    }]
                },
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 3,
                "candidatesTokenCount": 2,
                "totalTokenCount": 5
            }
        }),
    )
    .unwrap();
    let tool_call = &chat["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(
        tool_call["extra_content"],
        json!({"google": {"thought_signature": "CgR0ZXN0"}})
    );

    let placeholder_chat = convert_response_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        json!({
            "responseId": "gemini_sig_placeholder",
            "modelVersion": "gemini-3-pro",
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {"id": "call_1", "name": "lookup", "args": {"q": "x"}},
                        "thoughtSignature": "skip_thought_signature_validator"
                    }]
                },
                "finishReason": "STOP"
            }]
        }),
    )
    .unwrap();
    assert!(placeholder_chat["choices"][0]["message"]["tool_calls"][0]
        .get("extra_content")
        .is_none());
}

#[test]
fn stream_errors_preserve_upstream_type_on_responses_target() {
    let anthropic_rate_limit = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":1}}}\n\n",
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"slow down\"}}\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        anthropic_rate_limit,
    );
    let values = sse_data_values(&output);
    let failed = values
        .iter()
        .find(|value| value["type"] == "response.failed")
        .expect("response.failed for Anthropic rate limit");
    assert_eq!(
        failed["response"]["error"]["type"],
        "rate_limit_error",
        "{output}"
    );
    assert_eq!(failed["response"]["error"]["code"], "rate_limit_exceeded");
    assert_eq!(failed["response"]["error"]["message"], "slow down");
    assert!(!output.contains("event: response.completed"));

    let anthropic_invalid = [
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_2\",\"model\":\"model-a\",\"usage\":{\"input_tokens\":1}}}\n\n",
        "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"bad input\"}}\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        anthropic_invalid,
    );
    let failed = sse_data_values(&output)
        .into_iter()
        .find(|value| value["type"] == "response.failed")
        .expect("response.failed for Anthropic invalid request");
    assert_eq!(failed["response"]["error"]["type"], "invalid_request_error");
    assert_eq!(
        failed["response"]["error"]["code"],
        "invalid_request_error"
    );

    let chat_error = [
        "data: {\"id\":\"chat_err\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        "data: {\"error\":{\"message\":\"bad input\",\"type\":\"invalid_request_error\",\"code\":\"invalid_request_error\"}}\n\n",
    ]
    .concat();
    let output = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat_error,
    );
    let failed = sse_data_values(&output)
        .into_iter()
        .find(|value| value["type"] == "response.failed")
        .expect("response.failed for Chat error");
    assert_eq!(failed["response"]["error"]["type"], "invalid_request_error");
    assert_eq!(
        failed["response"]["error"]["code"],
        "invalid_request_error"
    );

    // Gateway-synthesized failures keep the `server_error` fallback.
    let reasoning_only = collect_stream(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        [
            "data: {\"id\":\"chat_reasoning_only\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"}}]}\n\n",
            "data: {\"id\":\"chat_reasoning_only\",\"model\":\"model-a\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thinking\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        ]
        .concat(),
    );
    let failed = sse_data_values(&reasoning_only)
        .into_iter()
        .find(|value| value["type"] == "response.failed")
        .expect("reasoning-only response.failed");
    assert_eq!(failed["response"]["error"]["type"], "server_error");
    assert_eq!(
        failed["response"]["error"]["code"],
        "upstream_reasoning_only_turn"
    );
}

fn gemini_chat_tool_rectification_request() -> Value {
    let tools = gemini_tool_rectification_request()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool["name"],
                    "parameters": tool["input_schema"]
                }
            })
        })
        .collect::<Vec<_>>();
    json!({
        "model": "gemini-2.5-pro",
        "messages": [{"role": "user", "content": "use tools"}],
        "tools": tools
    })
}

fn gemini_responses_tool_rectification_request() -> Value {
    let tools = gemini_tool_rectification_request()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool["name"],
                "parameters": tool["input_schema"]
            })
        })
        .collect::<Vec<_>>();
    json!({
        "model": "gemini-2.5-pro",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "use tools"}]
        }],
        "tools": tools
    })
}

fn chat_response_tool_inputs(response: &Value) -> std::collections::HashMap<String, Value> {
    response["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("chat tool_calls")
        .iter()
        .map(|call| {
            (
                call["function"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                serde_json::from_str::<Value>(
                    call["function"]["arguments"].as_str().unwrap_or_default(),
                )
                .expect("chat tool arguments JSON"),
            )
        })
        .collect()
}

fn chat_stream_tool_inputs(output: &str) -> std::collections::HashMap<String, Value> {
    let mut inputs = std::collections::HashMap::new();
    for value in sse_data_values(output) {
        let Some(calls) = value
            .pointer("/choices/0/delta/tool_calls")
            .and_then(Value::as_array)
        else {
            continue;
        };
        for call in calls {
            let Some(name) = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            let Some(arguments) = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .filter(|arguments| !arguments.is_empty())
            else {
                continue;
            };
            inputs.insert(
                name.to_string(),
                serde_json::from_str::<Value>(arguments).expect("chat stream args JSON"),
            );
        }
    }
    inputs
}

fn responses_tool_inputs(response: &Value) -> std::collections::HashMap<String, Value> {
    response["output"]
        .as_array()
        .expect("responses output")
        .iter()
        .filter(|item| item["type"] == "function_call")
        .map(|item| {
            (
                item["name"].as_str().unwrap_or_default().to_string(),
                serde_json::from_str::<Value>(
                    item["arguments"].as_str().unwrap_or_default(),
                )
                .expect("responses tool arguments JSON"),
            )
        })
        .collect()
}

fn responses_stream_tool_inputs(output: &str) -> std::collections::HashMap<String, Value> {
    let mut inputs = std::collections::HashMap::new();
    for value in sse_data_values(output) {
        if value["type"] != "response.output_item.done" {
            continue;
        }
        let item = &value["item"];
        if item["type"] != "function_call" {
            continue;
        }
        let name = item["name"].as_str().unwrap_or_default().to_string();
        let arguments = item["arguments"].as_str().unwrap_or_default();
        if name.is_empty() || arguments.is_empty() {
            continue;
        }
        inputs.insert(
            name,
            serde_json::from_str::<Value>(arguments).expect("responses stream args JSON"),
        );
    }
    inputs
}

#[test]
fn gemini_tool_call_args_are_rectified_for_chat_and_responses_sources() {
    let body = gemini_tool_rectification_response_body(true);

    let (_, chat_context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        gemini_chat_tool_rectification_request(),
    )
    .unwrap();
    assert_eq!(chat_context.gemini_tool_schema_hints.len(), 4);
    assert!(chat_context.gemini_tool_schema_hints.contains_key("Bash"));
    let chat_response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        body.clone(),
        Some(&chat_context),
    )
    .unwrap();
    assert_rectified_tool_inputs(&chat_response_tool_inputs(&chat_response));

    let (_, responses_context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        gemini_responses_tool_rectification_request(),
    )
    .unwrap();
    assert_eq!(responses_context.gemini_tool_schema_hints.len(), 4);
    assert!(responses_context
        .gemini_tool_schema_hints
        .contains_key("Skill"));
    let responses_response = convert_response_value_with_context(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
        body,
        Some(&responses_context),
    )
    .unwrap();
    assert_rectified_tool_inputs(&responses_tool_inputs(&responses_response));

    // Responses nested `function` object shape is also recognized.
    let nested = extract_gemini_tool_schema_hints(
        AiProtocol::OpenAiResponses,
        &json!({
            "tools": [{
                "type": "function",
                "function": {
                    "name": "Nested",
                    "parameters": {
                        "type": "object",
                        "properties": {"x": {"type": "string"}},
                        "required": ["x"]
                    }
                }
            }]
        }),
    );
    assert_eq!(nested.len(), 1);
    assert_eq!(nested["Nested"].expected_keys, vec!["x".to_string()]);
}

#[test]
fn gemini_tool_call_args_are_rectified_in_stream_for_chat_and_responses_sources() {
    let stream_input = format!(
        "data: {}\n\n",
        serde_json::to_string(&gemini_tool_rectification_response_body(true)).unwrap()
    );

    let (_, chat_context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::GeminiNative),
        gemini_chat_tool_rectification_request(),
    )
    .unwrap();
    let chat_stream = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiChat),
        stream_input.clone(),
        chat_context,
    );
    assert_rectified_tool_inputs(&chat_stream_tool_inputs(&chat_stream));

    let (_, responses_context) = convert_request_value_with_context(
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative),
        gemini_responses_tool_rectification_request(),
    )
    .unwrap();
    let responses_stream = collect_stream_with_context(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::OpenAiResponses),
        stream_input,
        responses_context,
    );
    assert_rectified_tool_inputs(&responses_stream_tool_inputs(&responses_stream));
}

/// Responses source `disabled` is Codex's `persistent` tier; converting it to
/// any other target must request the target's strongest thinking level rather
/// than turning thinking off. Raw literal `persistent` means the same on every
/// source dialect.
#[test]
fn responses_disabled_and_literal_persistent_efforts_resolve_to_strongest_targets() {
    let responses_request = |model: &str, effort: &str| {
        json!({
            "model": model,
            "max_output_tokens": 64_000,
            "reasoning": {"effort": effort},
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "hi"}]
            }]
        })
    };
    let anthropic_route =
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages);
    let chat_route =
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::OpenAiChat);
    let gemini_route =
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::GeminiNative);

    for effort in ["disabled", "persistent"] {
        // Anthropic adaptive (5.x -> max, 4.6 -> high) and legacy max budget.
        let adaptive = convert_request_value(
            anthropic_route,
            responses_request("claude-opus-5-5", effort),
        )
        .unwrap();
        assert_eq!(
            adaptive["thinking"],
            json!({"type": "adaptive", "display": "summarized"}),
            "effort={effort}"
        );
        assert_eq!(adaptive["output_config"]["effort"], "max", "effort={effort}");
        assert!(adaptive.get("temperature").is_none(), "effort={effort}");

        let opus_4_6 = convert_request_value(
            anthropic_route,
            responses_request("claude-sonnet-4-6", effort),
        )
        .unwrap();
        assert_eq!(
            opus_4_6["output_config"]["effort"], "high",
            "effort={effort}"
        );

        let legacy = convert_request_value(
            anthropic_route,
            responses_request("claude-sonnet-4-5-20250929", effort),
        )
        .unwrap();
        assert_eq!(
            legacy["thinking"],
            json!({"type": "enabled", "budget_tokens": 32_000}),
            "effort={effort}"
        );
        assert!(legacy.get("output_config").is_none(), "effort={effort}");

        // Chat keeps the semantic marker; the runtime outbound adapter maps it
        // to the strongest Chat tier (max, clamped by target model).
        let chat = convert_request_value(chat_route, responses_request("gpt-6.3-astra", effort))
            .unwrap();
        assert_eq!(chat["reasoning_effort"], "persistent", "effort={effort}");

        // Gemini 3.x drives thinking to high; Gemini 2.5 uses the max budget.
        let gemini_3 = convert_request_value(
            gemini_route,
            responses_request("gemini-3-pro", effort),
        )
        .unwrap();
        assert_eq!(
            gemini_3["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "high",
            "effort={effort}"
        );
        assert_eq!(
            gemini_3["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true,
            "effort={effort}"
        );
        let gemini_2_5 = convert_request_value(
            gemini_route,
            responses_request("gemini-2.5-flash", effort),
        )
        .unwrap();
        assert_eq!(
            gemini_2_5["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            24_576,
            "effort={effort}"
        );
        assert_eq!(
            gemini_2_5["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true,
            "effort={effort}"
        );
    }
}

#[test]
fn chat_anthropic_and_gemini_persistent_effort_normalizes_to_responses_disabled() {
    let chat_source = json!({
        "model": "gpt-6.3-astra",
        "reasoning_effort": "persistent",
        "messages": [{"role": "user", "content": "hi"}]
    });
    let to_responses = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses),
        chat_source,
    )
    .unwrap();
    assert_eq!(to_responses["reasoning"]["effort"], "disabled");

    let anthropic_persistent = json!({
        "model": "claude-opus-5-5",
        "max_tokens": 64_000,
        "output_config": {"effort": "persistent"},
        "messages": [{"role": "user", "content": "hi"}]
    });
    let to_responses = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiResponses),
        anthropic_persistent.clone(),
    )
    .unwrap();
    assert_eq!(to_responses["reasoning"]["effort"], "disabled");

    // Anthropic -> Anthropic identity keeps the literal until the runtime
    // adapter resolves it to the model's strongest effort.
    let identity = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::AnthropicMessages),
        anthropic_persistent,
    )
    .unwrap();
    assert_eq!(identity["output_config"]["effort"], "persistent");

    let gemini_persistent = json!({
        "model": "claude-opus-5-5",
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        "generationConfig": {"thinkingConfig": {"thinkingLevel": "persistent"}}
    });
    let to_anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::GeminiNative, AiProtocol::AnthropicMessages),
        gemini_persistent,
    )
    .unwrap();
    assert_eq!(to_anthropic["thinking"]["type"], "adaptive");
    assert_eq!(to_anthropic["output_config"]["effort"], "max");
}

#[test]
fn chat_and_anthropic_disabled_effort_keeps_disable_semantics() {
    let chat_disabled = json!({
        "model": "claude-opus-5-5",
        "reasoning_effort": "disabled",
        "max_tokens": 20_000,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let anthropic = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        chat_disabled,
    )
    .unwrap();
    assert!(anthropic.get("thinking").is_none());
    assert_eq!(anthropic["output_config"]["effort"], "low");

    let chat_disabled_legacy = json!({
        "model": "claude-sonnet-4-5-20250929",
        "reasoning_effort": "disabled",
        "max_tokens": 20_000,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let anthropic_legacy = convert_request_value(
        ConversionRoute::new(AiProtocol::OpenAiChat, AiProtocol::AnthropicMessages),
        chat_disabled_legacy,
    )
    .unwrap();
    assert_eq!(anthropic_legacy["thinking"], json!({"type": "disabled"}));

    let anthropic_thinking_disabled = json!({
        "model": "claude-opus-5-5",
        "max_tokens": 1_024,
        "thinking": {"type": "disabled"},
        "output_config": {"effort": "high"},
        "messages": [{"role": "user", "content": "hi"}]
    });
    let chat = convert_request_value(
        ConversionRoute::new(AiProtocol::AnthropicMessages, AiProtocol::OpenAiChat),
        anthropic_thinking_disabled,
    )
    .unwrap();
    assert_eq!(chat["reasoning_effort"], "none");
}
