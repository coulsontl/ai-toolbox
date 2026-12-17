//! Keep instruction (`system` / `developer`) messages at a consistent prompt position.
//!
//! Claude Code appends a `role:"system"` reminder (for example
//! `<total_tokens>N tokens left</total_tokens>`) to the tail of the conversation
//! every turn. Merging *every* instruction message into the prompt head — the
//! historical third-party Chat compat behavior — therefore rewrote the head on
//! every turn and broke upstream prefix caching (issue #356: `cache_read_tokens`
//! stuck at ~4K, hit rate 7.7% while the same upstream/model through the Codex
//! route reached 98.4%).
//!
//! The merge is still the right behavior for the other direction: Codex (OpenAI
//! Responses) puts its identity/instruction blocks in `developer` items, which are
//! stable across turns, so merging them into the head is cache-safe and keeps the
//! single leading `system` that strict upstreams require. cc-switch splits exactly
//! this way:
//! - Anthropic -> Chat (`src-tauri/src/proxy/providers/transform.rs`) keeps
//!   mid-conversation `system` messages at their original index. That is a *revert*
//!   of its own hoisting (`b724f5dd revert(proxy): drop Anthropic system-message
//!   hoisting (#3775)`); its release notes report hit rate 99% -> 20% before the
//!   revert.
//! - Responses -> Chat (`transform_codex_chat.rs`, `collapse_system_messages_to_head`)
//!   merges every system/developer message to the head unconditionally, including
//!   Codex's mid-stream `developer` instructions.
//! AxonHub reaches the same split from the other side: its Chat outbound is 1:1 and
//! its `llm/pipeline/cc/system_messages.go` middleware downgrades every instruction
//! message after the leading run to `user` for Claude Code clients, while its
//! Anthropic/Responses outbounds keep merging for everyone else.
//!
//! AI Toolbox therefore gates on the conversion source: Anthropic Messages (whose
//! canonical client, Claude Code, is the one that appends per-turn `system`
//! annotations) preserves instruction order, everything else keeps the historical
//! merge-everything-to-head behavior.

use super::super::llm::{ApiFormat, Message, MessageContent};
use super::super::types::AiProtocol;
use serde_json::{json, Value};

/// Placement of instruction messages that sit after the leading contiguous run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InstructionPlacement {
    /// Merge every instruction message into the target's single instruction slot.
    /// Historical third-party Chat compat behavior; safe while the source client
    /// keeps its instruction content stable across turns.
    MergeToHead,
    /// Merge only the leading contiguous run. Later instruction messages keep their
    /// index with the role downgraded to `user`, so a per-turn reminder cannot
    /// rewrite the prompt head.
    PreserveOrder,
}

impl InstructionPlacement {
    /// Anthropic Messages is the only supported inbound wire whose canonical client
    /// (Claude Code) annotates the conversation with per-turn `system` messages
    /// mid-stream; those must not be hoisted.
    fn for_source(source_is_anthropic_messages: bool) -> Self {
        if source_is_anthropic_messages {
            Self::PreserveOrder
        } else {
            Self::MergeToHead
        }
    }
}

pub(crate) fn placement_for_api_format(api_format: Option<ApiFormat>) -> InstructionPlacement {
    InstructionPlacement::for_source(api_format == Some(ApiFormat::AnthropicMessages))
}

pub(crate) fn placement_for_protocol(source: AiProtocol) -> InstructionPlacement {
    InstructionPlacement::for_source(source == AiProtocol::AnthropicMessages)
}

/// Instruction roles that the compatible head merge owns.
pub(crate) fn is_instruction_role(role: &str) -> bool {
    role == "system" || role == "developer"
}

/// Length of the leading contiguous instruction run.
pub(crate) fn leading_instruction_run_len(messages: &[Message]) -> usize {
    messages
        .iter()
        .take_while(|message| is_instruction_role(&message.role))
        .count()
}

/// Per-message flag telling the IR-level writers whether that message must be
/// merged into the target's instruction slot instead of being written in place.
pub(crate) fn instruction_hoist_plan(
    messages: &[Message],
    placement: InstructionPlacement,
) -> Vec<bool> {
    let leading = leading_instruction_run_len(messages);
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            is_instruction_role(&message.role)
                && (placement == InstructionPlacement::MergeToHead || index < leading)
        })
        .collect()
}

/// Text of a Chat `system` message for the head merge, covering both the plain
/// string content and the text-parts array form.
fn chat_system_message_text(message: &Value) -> Option<String> {
    match message.get("content")? {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let text = parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    }
}

/// Whether the whole text is exactly one XML tag block `<open>...</open>`
/// whose body contains no nested `tag_end` marker.
fn is_whole_xml_tag_block(text: &str, open: &str, close: &str, tag_end: &str) -> bool {
    text.trim()
        .strip_prefix(open)
        .and_then(|rest| rest.strip_suffix(close))
        .is_some_and(|body| !body.contains(tag_end))
}

/// Whether the whole text is exactly one Codex `<command_sessions>` status
/// snapshot.
///
/// Codex 0.174+ appends a `developer` message carrying this wrapper whenever a
/// background command changes state. Matching the whole text keeps a message
/// that also contains real instructions (for example permissions) in the
/// instruction slot.
pub(crate) fn is_command_sessions_snapshot(text: &str) -> bool {
    is_whole_xml_tag_block(
        text,
        "<command_sessions>",
        "</command_sessions>",
        "command_sessions>",
    )
}

/// Whether the whole text is exactly one Codex `<current_time_reminder>` block.
///
/// Codex persistent mode appends a developer message holding only a timestamp
/// before nearly every request. Hoisting it into the system prompt rewrites the
/// already-sent prefix and breaks upstream prefix caching. Matching the whole
/// text keeps a message that also contains real instructions hoisted.
pub(crate) fn is_current_time_reminder(text: &str) -> bool {
    is_whole_xml_tag_block(
        text,
        "<current_time_reminder>",
        "</current_time_reminder>",
        "current_time_reminder>",
    )
}

/// Whether the whole text is a Codex developer notice that should stay where
/// it appeared in the history (command session snapshot or time reminder).
pub(crate) fn is_in_place_developer_notice(text: &str) -> bool {
    is_command_sessions_snapshot(text) || is_current_time_reminder(text)
}

/// Returns the notice text when the message content is a standalone in-place
/// developer notice with no other text or media alongside it.
pub(crate) fn standalone_in_place_developer_notice(
    content: &MessageContent,
) -> Option<&str> {
    match content {
        MessageContent::Text(text) => is_in_place_developer_notice(text).then_some(text.as_str()),
        MessageContent::Parts(parts) => {
            let mut notice = None;
            for part in parts {
                if part.image_url.is_some()
                    || part.document.is_some()
                    || !part.transformer_metadata.is_empty()
                {
                    return None;
                }
                let text = part.text.as_deref()?;
                if text.trim().is_empty() {
                    continue;
                }
                if notice.is_some() || !is_in_place_developer_notice(text) {
                    return None;
                }
                notice = Some(text);
            }
            notice
        }
        MessageContent::Empty => None,
    }
}

/// Whether a Chat message opens a tool batch that its following `tool` messages
/// answer.
fn has_non_empty_tool_calls(message: &Value) -> bool {
    message
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty())
}

/// Text of a Chat instruction message when the message is a standalone
/// in-place developer notice.
fn standalone_chat_in_place_developer_notice(message: &Value) -> Option<&str> {
    match message.get("content")? {
        Value::String(text) => is_in_place_developer_notice(text).then_some(text.as_str()),
        Value::Array(parts) => {
            let mut notice = None;
            for part in parts {
                let is_text_part = matches!(
                    part.get("type").and_then(Value::as_str),
                    Some("text" | "input_text" | "output_text")
                );
                if !is_text_part || part.get("image_url").is_some() {
                    return None;
                }
                let text = part.get("text").and_then(Value::as_str)?;
                if text.trim().is_empty() {
                    continue;
                }
                if notice.is_some() || !is_in_place_developer_notice(text) {
                    return None;
                }
                notice = Some(text);
            }
            notice
        }
        _ => None,
    }
}

/// Keeps a standalone in-place developer notice where it appeared instead of
/// hoisting it into the head system prompt.
fn place_chat_in_place_developer_notice(rest: &mut Vec<Value>, text: &str) -> bool {
    let Some(previous) = rest.last_mut() else {
        return false;
    };
    if previous.get("role").and_then(Value::as_str) == Some("tool") {
        let Some(Value::String(content)) = previous.get_mut("content") else {
            return false;
        };
        if !content.is_empty() {
            content.push_str("\n\n");
        }
        content.push_str(text);
        return true;
    }
    if has_non_empty_tool_calls(previous) {
        return false;
    }
    rest.push(json!({
        "role": "user",
        "content": text
    }));
    true
}

/// Rewrites OpenAI Chat `messages[]` so instruction content sits at a consistent
/// position.
///
/// Hoistable instruction messages with mergeable text become the single head
/// `system` message (`"\n\n"` joined); ones without text content stay where they
/// are. Under [`InstructionPlacement::PreserveOrder`], instruction messages after
/// the leading run keep their index and content with the role downgraded to
/// `user`.
pub(crate) fn normalize_chat_system_messages(
    messages: Vec<Value>,
    placement: InstructionPlacement,
) -> Vec<Value> {
    let mut system_chunks = Vec::new();
    let mut rest = Vec::with_capacity(messages.len());
    let mut deferred_mid_instructions = Vec::new();
    let mut in_leading_run = true;
    // `assistant(tool_calls) -> tool...` must stay contiguous. A mid-turn system
    // reminder between the call and its results (or between parallel results)
    // is held back until the whole tool batch has been written.
    let mut in_tool_batch = false;

    for mut message in messages {
        let role = message.get("role").and_then(Value::as_str);
        let is_instruction = role.is_some_and(is_instruction_role);

        if !is_instruction {
            in_leading_run = false;
            if role == Some("tool") {
                // Keep the result adjacent to the assistant tool call.
                rest.push(message);
                in_tool_batch = true;
                continue;
            }
            rest.append(&mut deferred_mid_instructions);
            in_tool_batch = has_non_empty_tool_calls(&message);
            rest.push(message);
            continue;
        }

        let hoist = placement == InstructionPlacement::MergeToHead || in_leading_run;
        if hoist {
            // A standalone in-place developer notice stays where it appeared;
            // hoisting it into the head rewrites the cached prefix.
            if let Some(notice) = standalone_chat_in_place_developer_notice(&message) {
                if place_chat_in_place_developer_notice(&mut rest, notice) {
                    continue;
                }
            }
            match chat_system_message_text(&message) {
                Some(text) => {
                    if !text.trim().is_empty() {
                        system_chunks.push(text);
                    }
                    // Whitespace-only instruction content has nothing to merge and
                    // is dropped with its message, as the merge always did.
                }
                None => rest.push(message),
            }
            continue;
        }

        if let Value::Object(object) = &mut message {
            object.insert("role".to_string(), Value::String("user".to_string()));
        }
        if in_tool_batch {
            deferred_mid_instructions.push(message);
        } else {
            rest.push(message);
        }
    }
    rest.append(&mut deferred_mid_instructions);

    if system_chunks.is_empty() {
        return rest;
    }

    let mut normalized = Vec::with_capacity(rest.len() + 1);
    normalized.push(json!({
        "role": "system",
        "content": system_chunks.join("\n\n")
    }));
    normalized.extend(rest);
    normalized
}

/// Downgrades an instruction message that is written in place (that is, not
/// hoisted) to `user`, keeping content untouched.
pub(crate) fn downgrade_instruction_message(message: Message) -> Message {
    if is_instruction_role(&message.role) {
        Message {
            role: "user".to_string(),
            ..message
        }
    } else {
        message
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::llm::{ImageUrl, MessageContent, MessageContentPart};
    use super::*;

    const COMMAND_RUNNING: &str =
        "<command_sessions>\nCurrent command sessions for this thread.\n12345: running\n</command_sessions>";
    const COMMAND_NONE: &str =
        "<command_sessions>\nCurrent command sessions for this thread.\nNone.\n</command_sessions>";
    const TIME_REMINDER_T0: &str =
        "<current_time_reminder>It is 2026-01-01 00:00:00 UTC.</current_time_reminder>";
    const TIME_REMINDER_T1: &str =
        "<current_time_reminder>It is 2026-01-01 00:05:00 UTC.</current_time_reminder>";
    const TIME_REMINDER_T2: &str =
        "<current_time_reminder>It is 2026-01-01 00:10:00 UTC.</current_time_reminder>";

    fn text_message(role: &str, content: &str) -> Message {
        Message {
            role: role.to_string(),
            content: MessageContent::Text(content.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn placement_is_preserving_only_for_anthropic_sources() {
        assert_eq!(
            placement_for_api_format(Some(ApiFormat::AnthropicMessages)),
            InstructionPlacement::PreserveOrder
        );
        assert_eq!(
            placement_for_protocol(AiProtocol::AnthropicMessages),
            InstructionPlacement::PreserveOrder
        );
        for api_format in [
            Some(ApiFormat::OpenAiResponses),
            Some(ApiFormat::OpenAiChatCompletions),
            Some(ApiFormat::OpenAiResponsesCompact),
            Some(ApiFormat::GeminiContents),
            None,
        ] {
            assert_eq!(
                placement_for_api_format(api_format),
                InstructionPlacement::MergeToHead
            );
        }
        for protocol in [
            AiProtocol::OpenAiResponses,
            AiProtocol::OpenAiChat,
            AiProtocol::GeminiNative,
        ] {
            assert_eq!(
                placement_for_protocol(protocol),
                InstructionPlacement::MergeToHead
            );
        }
    }

    #[test]
    fn leading_run_is_only_the_contiguous_head_block() {
        let messages = vec![
            text_message("system", "prompt"),
            text_message("developer", "dev"),
            text_message("user", "hi"),
            text_message("system", "late"),
        ];
        assert_eq!(leading_instruction_run_len(&messages), 2);

        let messages = vec![text_message("user", "hi"), text_message("system", "late")];
        assert_eq!(leading_instruction_run_len(&messages), 0);
    }

    #[test]
    fn hoist_plan_merges_everything_for_codex_and_only_the_head_for_claude_code() {
        let messages = vec![
            text_message("developer", "identity"),
            text_message("user", "hi"),
            text_message("developer", "collaboration mode"),
        ];

        assert_eq!(
            instruction_hoist_plan(&messages, InstructionPlacement::MergeToHead),
            vec![true, false, true]
        );
        assert_eq!(
            instruction_hoist_plan(&messages, InstructionPlacement::PreserveOrder),
            vec![true, false, false]
        );
    }

    #[test]
    fn chat_normalize_preserving_merges_head_and_keeps_late_system_in_place() {
        let messages = vec![
            json!({"role": "system", "content": "You are Claude Code."}),
            json!({"role": "user", "content": "Hello"}),
            json!({"role": "assistant", "content": "Hi there!"}),
            json!({
                "role": "system",
                "content": "<total_tokens>14963538 tokens left</total_tokens>"
            }),
            json!({"role": "user", "content": "Continue"}),
        ];

        let normalized =
            normalize_chat_system_messages(messages, InstructionPlacement::PreserveOrder);
        assert_eq!(normalized.len(), 5);
        assert_eq!(normalized[0]["role"], "system");
        assert_eq!(normalized[0]["content"], "You are Claude Code.");
        // Downgraded in place: same index, same bytes, role only.
        assert_eq!(normalized[3]["role"], "user");
        assert_eq!(
            normalized[3]["content"],
            "<total_tokens>14963538 tokens left</total_tokens>"
        );
    }

    #[test]
    fn chat_normalize_merging_hoists_late_developer_and_system_into_head() {
        // Codex direction (issue #356's control case): the late developer block is
        // stable instruction content, so merging it into the head is cache-safe and
        // keeps a single leading system for strict upstreams.
        let messages = vec![
            json!({"role": "system", "content": "You are Codex."}),
            json!({"role": "user", "content": "hi"}),
            json!({"role": "developer", "content": "Collaboration Mode: Default"}),
            json!({"role": "user", "content": "more"}),
        ];

        let normalized =
            normalize_chat_system_messages(messages, InstructionPlacement::MergeToHead);
        assert_eq!(normalized.len(), 3);
        assert_eq!(normalized[0]["role"], "system");
        assert_eq!(
            normalized[0]["content"],
            "You are Codex.\n\nCollaboration Mode: Default"
        );
        assert!(normalized
            .iter()
            .all(|message| message["role"].as_str() != Some("developer")));
    }

    #[test]
    fn chat_normalize_head_stays_stable_when_a_tail_reminder_is_appended() {
        let base = vec![
            json!({"role": "system", "content": "You are Claude Code."}),
            json!({"role": "user", "content": "Hello"}),
        ];
        let next_turn = vec![
            json!({"role": "system", "content": "You are Claude Code."}),
            json!({"role": "user", "content": "Hello"}),
            json!({"role": "assistant", "content": "Hi there!"}),
            json!({"role": "system", "content": "<total_tokens>999 tokens left</total_tokens>"}),
        ];

        let placement = InstructionPlacement::PreserveOrder;
        assert_eq!(
            normalize_chat_system_messages(base, placement)[0],
            normalize_chat_system_messages(next_turn, placement)[0]
        );
    }

    #[test]
    fn chat_normalize_merges_leading_developer_run_into_one_head_system() {
        let messages = vec![
            json!({"role": "developer", "content": "developer instructions"}),
            json!({"role": "developer", "content": "uppercased developer"}),
            json!({"role": "user", "content": "hi"}),
        ];

        for placement in [
            InstructionPlacement::MergeToHead,
            InstructionPlacement::PreserveOrder,
        ] {
            let normalized = normalize_chat_system_messages(messages.clone(), placement);
            assert_eq!(normalized.len(), 2);
            assert_eq!(normalized[0]["role"], "system");
            assert_eq!(
                normalized[0]["content"],
                "developer instructions\n\nuppercased developer"
            );
            assert_eq!(normalized[1]["role"], "user");
        }
    }

    #[test]
    fn chat_normalize_keeps_a_body_without_leading_system_unhoisted() {
        let messages = vec![
            json!({"role": "user", "content": "hi"}),
            json!({"role": "system", "content": "late"}),
        ];

        let normalized =
            normalize_chat_system_messages(messages, InstructionPlacement::PreserveOrder);
        assert_eq!(normalized.len(), 2);
        assert_eq!(normalized[0]["role"], "user");
        assert_eq!(normalized[1]["role"], "user");
        assert_eq!(normalized[1]["content"], "late");
    }

    #[test]
    fn downgrade_instruction_message_only_touches_instruction_roles() {
        let downgraded = downgrade_instruction_message(text_message("system", "late"));
        assert_eq!(downgraded.role, "user");
        assert_eq!(downgraded.content, MessageContent::Text("late".to_string()));

        let untouched = downgrade_instruction_message(text_message("assistant", "hi"));
        assert_eq!(untouched.role, "assistant");
    }

    #[test]
    fn command_sessions_snapshot_matches_only_a_whole_message() {
        assert!(is_command_sessions_snapshot(COMMAND_RUNNING));
        assert!(is_command_sessions_snapshot(&format!(
            "\n  {COMMAND_NONE}  \n"
        )));
        assert!(!is_command_sessions_snapshot(&format!(
            "{COMMAND_RUNNING}\nPermissions: read-only"
        )));
        assert!(!is_command_sessions_snapshot(&format!(
            "{COMMAND_RUNNING}\n\nPermissions: read-only\n\n{COMMAND_NONE}"
        )));
        assert!(!is_command_sessions_snapshot(
            "<command_sessions>\ntruncated"
        ));
    }

    #[test]
    fn standalone_in_place_developer_notice_requires_a_single_text_block() {
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Text(
                COMMAND_RUNNING.to_string()
            )),
            Some(COMMAND_RUNNING)
        );
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Text(
                TIME_REMINDER_T0.to_string()
            )),
            Some(TIME_REMINDER_T0)
        );
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Text(format!(
                "{COMMAND_RUNNING}\nPermissions: read-only"
            ))),
            None
        );
        let text_part = |text: &str| MessageContentPart {
            part_type: "text".to_string(),
            text: Some(text.to_string()),
            ..Default::default()
        };
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Parts(vec![
                text_part("  "),
                text_part(COMMAND_RUNNING),
            ])),
            Some(COMMAND_RUNNING)
        );
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Parts(vec![
                text_part(COMMAND_RUNNING),
                text_part("Permissions: read-only"),
            ])),
            None
        );
        let mut image_part = text_part(COMMAND_RUNNING);
        image_part.image_url = Some(ImageUrl {
            url: "https://example.com/a.png".to_string(),
            detail: None,
        });
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Parts(vec![image_part])),
            None
        );
        assert_eq!(
            standalone_in_place_developer_notice(&MessageContent::Empty),
            None
        );
    }

    #[test]
    fn chat_normalize_appends_command_sessions_snapshot_to_tool_result_content() {
        let messages = vec![
            json!({"role": "system", "content": "You are Codex."}),
            json!({"role": "user", "content": "build"}),
            json!({
                "role": "assistant",
                "tool_calls": [{
                    "id": "c1",
                    "type": "function",
                    "function": {"name": "exec_command", "arguments": "{}"}
                }]
            }),
            json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}),
            json!({"role": "developer", "content": COMMAND_RUNNING}),
            json!({
                "role": "system",
                "content": [{"type": "text", "text": COMMAND_NONE}]
            }),
        ];

        let normalized =
            normalize_chat_system_messages(messages, InstructionPlacement::MergeToHead);
        assert_eq!(normalized.len(), 4);
        assert_eq!(normalized[0]["role"], "system");
        assert_eq!(normalized[0]["content"], "You are Codex.");
        assert_eq!(normalized[3]["role"], "tool");
        assert_eq!(
            normalized[3]["content"],
            format!("ok\n\n{COMMAND_RUNNING}\n\n{COMMAND_NONE}")
        );
    }

    #[test]
    fn chat_normalize_inserts_command_sessions_snapshot_as_user_after_non_tool() {
        let messages = vec![
            json!({"role": "system", "content": "You are Codex."}),
            json!({"role": "user", "content": "build"}),
            json!({"role": "assistant", "content": "working"}),
            json!({"role": "developer", "content": COMMAND_RUNNING}),
        ];

        let normalized =
            normalize_chat_system_messages(messages, InstructionPlacement::MergeToHead);
        assert_eq!(normalized.len(), 4);
        assert_eq!(normalized[0]["content"], "You are Codex.");
        assert_eq!(normalized[2]["role"], "assistant");
        assert_eq!(
            normalized[3],
            json!({"role": "user", "content": COMMAND_RUNNING})
        );
    }

    #[test]
    fn chat_normalize_keeps_unplaceable_command_sessions_in_system() {
        // Leading snapshot before any conversation.
        let leading = normalize_chat_system_messages(
            vec![
                json!({"role": "developer", "content": COMMAND_RUNNING}),
                json!({"role": "system", "content": "You are Codex."}),
                json!({"role": "user", "content": "build"}),
            ],
            InstructionPlacement::MergeToHead,
        );
        assert_eq!(leading.len(), 2);
        assert_eq!(
            leading[0]["content"],
            format!("{COMMAND_RUNNING}\n\nYou are Codex.")
        );
        assert_eq!(leading[1]["role"], "user");

        // Snapshot between a tool call and its result is not inserted there.
        let between = normalize_chat_system_messages(
            vec![
                json!({"role": "system", "content": "You are Codex."}),
                json!({"role": "user", "content": "build"}),
                json!({
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "c1",
                        "type": "function",
                        "function": {"name": "exec_command", "arguments": "{}"}
                    }]
                }),
                json!({"role": "developer", "content": COMMAND_RUNNING}),
                json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}),
            ],
            InstructionPlacement::MergeToHead,
        );
        assert_eq!(between.len(), 4);
        assert_eq!(
            between[0]["content"],
            format!("You are Codex.\n\n{COMMAND_RUNNING}")
        );
        assert_eq!(between[3]["role"], "tool");
        assert_eq!(between[3]["content"], "ok");

        // Mixed with real instructions stays in the system prompt.
        let mixed = normalize_chat_system_messages(
            vec![
                json!({"role": "system", "content": "You are Codex."}),
                json!({"role": "user", "content": "build"}),
                json!({"role": "assistant", "content": "working"}),
                json!({
                    "role": "developer",
                    "content": format!("{COMMAND_RUNNING}\nPermissions: read-only")
                }),
            ],
            InstructionPlacement::MergeToHead,
        );
        assert_eq!(mixed.len(), 3);
        assert_eq!(
            mixed[0]["content"],
            format!("You are Codex.\n\n{COMMAND_RUNNING}\nPermissions: read-only")
        );
    }

    #[test]
    fn current_time_reminder_matches_only_a_whole_message() {
        assert!(is_current_time_reminder(TIME_REMINDER_T0));
        assert!(is_current_time_reminder(
            "<current_time_reminder>current_time_reminder: 2026-01-01\n00:00 UTC</current_time_reminder>"
        ));
        assert!(is_in_place_developer_notice(TIME_REMINDER_T0));
        assert!(is_in_place_developer_notice(COMMAND_RUNNING));
        assert!(!is_in_place_developer_notice("Permissions: read-only"));
        assert!(!is_current_time_reminder(&format!(
            "{TIME_REMINDER_T0}\nPermissions: read-only"
        )));
        assert!(!is_current_time_reminder(&format!(
            "{TIME_REMINDER_T0}\n{TIME_REMINDER_T1}"
        )));
        assert!(!is_current_time_reminder(&format!(
            "{TIME_REMINDER_T0}\nPermissions: read-only\n{TIME_REMINDER_T1}"
        )));
        assert!(!is_current_time_reminder(
            "<current_time_reminder>\nIt is 2026-01-01 00:00:00 UTC."
        ));
    }

    #[test]
    fn chat_normalize_time_reminders_never_rewrite_the_sent_prefix() {
        let tool_call = |id: &str| {
            json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": "exec_command", "arguments": "{}"}
                }]
            })
        };
        let tool_result =
            |id: &str| json!({"role": "tool", "tool_call_id": id, "content": "ok"});
        let steps = [
            vec![
                json!({"role": "system", "content": "You are Codex."}),
                json!({"role": "developer", "content": "Permissions: read-only"}),
                json!({"role": "user", "content": "build"}),
                json!({"role": "developer", "content": TIME_REMINDER_T0}),
            ],
            vec![
                tool_call("c1"),
                tool_result("c1"),
                json!({"role": "developer", "content": TIME_REMINDER_T1}),
            ],
            vec![
                json!({"role": "user", "content": "hurry"}),
                json!({"role": "developer", "content": TIME_REMINDER_T2}),
            ],
        ];

        let mut history = Vec::new();
        let mut previous: Vec<Value> = Vec::new();
        for step in &steps {
            history.extend(step.iter().cloned());
            let normalized =
                normalize_chat_system_messages(history.clone(), InstructionPlacement::MergeToHead);
            assert_eq!(normalized[0]["role"], "system");
            assert_eq!(
                normalized[0]["content"],
                "You are Codex.\n\nPermissions: read-only"
            );
            assert!(normalized[1..]
                .iter()
                .all(|message| message["role"].as_str() != Some("system")));
            if !previous.is_empty() {
                assert_eq!(&normalized[..previous.len()], &previous[..]);
            }
            previous = normalized;
        }

        assert_eq!(previous.len(), 7);
        assert_eq!(previous[1], json!({"role": "user", "content": "build"}));
        assert_eq!(
            previous[2],
            json!({"role": "user", "content": TIME_REMINDER_T0})
        );
        assert_eq!(previous[4]["role"], "tool");
        assert_eq!(
            previous[4]["content"],
            format!("ok\n\n{TIME_REMINDER_T1}")
        );
        assert_eq!(previous[5], json!({"role": "user", "content": "hurry"}));
        assert_eq!(
            previous[6],
            json!({"role": "user", "content": TIME_REMINDER_T2})
        );
        let history = json!(previous).to_string();
        assert_eq!(history.matches("<current_time_reminder>").count(), 3);

        // A reminder between a tool call and its result must not split the
        // pair; it falls back into the system prompt.
        let between = normalize_chat_system_messages(
            vec![
                json!({"role": "system", "content": "S1"}),
                json!({"role": "user", "content": "U1"}),
                tool_call("c0"),
                json!({"role": "developer", "content": TIME_REMINDER_T0}),
                tool_result("c0"),
            ],
            InstructionPlacement::MergeToHead,
        );
        let roles: Vec<&str> = between
            .iter()
            .filter_map(|message| message["role"].as_str())
            .collect();
        assert_eq!(roles, vec!["system", "user", "assistant", "tool"]);
        assert_eq!(between[0]["content"], format!("S1\n\n{TIME_REMINDER_T0}"));
        assert_eq!(between[3]["content"], "ok");

        // A leading reminder before any conversation has no history position
        // and stays in the system prompt.
        let leading = normalize_chat_system_messages(
            vec![
                json!({"role": "developer", "content": TIME_REMINDER_T0}),
                json!({"role": "user", "content": "U1"}),
            ],
            InstructionPlacement::MergeToHead,
        );
        assert_eq!(leading.len(), 2);
        assert_eq!(leading[0]["role"], "system");
        assert_eq!(leading[0]["content"], TIME_REMINDER_T0);
        assert_eq!(leading[1], json!({"role": "user", "content": "U1"}));
    }
}
