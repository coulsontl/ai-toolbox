pub mod error;
pub mod lossy;
pub mod messages;
pub mod signature;
pub(crate) mod system_messages;
pub mod thinking_config;
pub(crate) mod tool_media;
pub mod tool_schema;

use super::llm::ApiFormat;

pub(crate) use error::{
    extract_error_code, extract_error_message, extract_error_param, extract_error_type,
};
pub use messages::{
    content_text, extract_reasoning_field_text, json_string, message_parts,
    split_leading_think_block, stop_from_value, stop_to_anthropic_value, stop_to_value,
    strip_leading_think_open_tag, tool_arguments_value, tool_choice_from_anthropic,
    tool_choice_from_gemini, tool_choice_from_openai, tool_choice_to_anthropic,
    tool_choice_to_openai, tool_choice_to_responses,
};
pub(crate) use system_messages::{
    downgrade_instruction_message, instruction_hoist_plan, normalize_chat_system_messages,
    placement_for_api_format, standalone_command_sessions_snapshot,
};
pub use thinking_config::{budget_tokens_to_reasoning_effort, reasoning_effort_to_budget_tokens};
pub use tool_schema::{
    disambiguated_tool_name, flatten_namespace_tool_name, normalize_function_parameters,
    normalize_function_parameters_owned, CHAT_TOOL_NAME_MAX_LEN,
};

pub(crate) fn should_emit_openai_request_metadata(api_format: Option<ApiFormat>) -> bool {
    matches!(
        api_format,
        Some(
            ApiFormat::OpenAiChatCompletions
                | ApiFormat::OpenAiResponses
                | ApiFormat::OpenAiResponsesCompact
        )
    )
}
