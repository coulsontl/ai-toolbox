//! Reusable AI protocol conversion helpers for Proxy Gateway.
//!
//! The module is deliberately independent from database, Tauri commands and
//! provider storage. Runtime code supplies a source/target protocol and the
//! module only rewrites protocol payloads.

mod anthropic;
mod error;
mod gemini;
mod kernel;
mod llm;
mod openai;
mod shared;
mod sse;
mod stream;
mod traits;
mod types;

#[cfg(test)]
#[path = "tool_media_tests.rs"]
mod tool_media_tests;

pub use error::ProtocolConversionError;
pub(crate) use gemini::{gemini_stream_error, merge_gemini_function_call_part};
pub use kernel::{
    convert_error_response_body, convert_request_body, convert_request_body_with_context,
    convert_request_value, convert_response_body, convert_response_body_with_context,
    convert_response_value, convert_responses_compact_request_body_to_target,
    convert_target_response_body_to_responses_compact,
};
pub use kernel::{convert_sse_stream, convert_sse_stream_with_context, ConversionContext};
pub use shared::lossy::{check_lossy_conversion, LossyConversionIssue};
pub(crate) use shared::signature::DEFAULT_GEMINI_THOUGHT_SIGNATURE;
pub(crate) use shared::system_messages::{
    normalize_chat_system_messages, placement_for_protocol, InstructionPlacement,
};
pub(crate) use shared::thinking_config::{
    anthropic_thinking_cannot_be_disabled, strongest_anthropic_effort,
};
pub use shared::tool_schema::flatten_namespace_tool_name;
pub(crate) use sse::{
    append_utf8_safe, find_sse_block_delimiter, find_sse_block_delimiter_str,
    split_first_sse_line, split_sse_lines, strip_sse_field, take_sse_block, MAX_SSE_EVENT_BYTES,
};
pub use types::{AiProtocol, ConversionRoute};
