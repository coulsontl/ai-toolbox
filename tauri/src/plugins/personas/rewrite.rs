//! Protocol-aware persona body rewriting.
//!
//! Each protocol rewrite returns whether the body actually changed, so the
//! gateway hot path never has to clone the whole JSON body just to diff it.

use regex::Regex;
use serde_json::{json, Value};
use std::sync::OnceLock;

use crate::coding::proxy_gateway::transformer::AiProtocol;

use super::types::{PersonaAppendPosition, PersonaMode};

fn identity_self_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:You are|You're|你是|您是|我(?:是|现在扮演|就是))")
            .expect("valid self-identity regex")
    })
}

fn identity_named_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"(?i)(Claude|ChatGPT|GPT-?[45]|Gemini|Codex|Copilot|DeepSeek|Qwen|Kimi|GLM|Cursor|Windsurf|OpenCode|ZCode|CodeBuddy|Hermes|Grok|Antigravity|AI (?:assistant|model)|coding (?:assistant|agent)|语言模型|助手)",
        )
        .expect("valid named-identity regex")
    })
}

fn strip_pi_docs(text: &str) -> String {
    let docs_prefix = "Pi documentation (read only when the user asks about ";
    let mut output = text.to_string();

    let join_cut = |source: &str, start: usize, end: usize| -> String {
        let before = source[..start]
            .trim_end_matches(|character| character == '\r' || character == '\n')
            .to_string();
        let after = source[end..]
            .trim_start_matches(|character| character == '\r' || character == '\n')
            .to_string();
        if !before.is_empty() && !after.is_empty() {
            format!("{before}\n\n{after}")
        } else {
            format!("{before}{after}")
        }
    };

    let tag_at = output
        .find(&format!("<docs>\n{docs_prefix}"))
        .or_else(|| output.find(&format!("<docs>\r\n{docs_prefix}")));
    if let Some(tag_at) = tag_at {
        let search_from = tag_at + 6;
        if let Some(relative_end) = output[search_from..].find("</docs>") {
            let mut end = search_from + relative_end + 7;
            let bytes = output.as_bytes();
            if end < bytes.len() && bytes[end] == b'\r' {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'\n' {
                end += 1;
            }
            output = join_cut(&output, tag_at, end);
        }
    }

    if let Some(bare_at) = output.find(docs_prefix) {
        for end_marker in [
            "following related cross-references.",
            "(e.g., tui.md for TUI API details)",
        ] {
            if let Some(relative_end) = output[bare_at + docs_prefix.len()..].find(end_marker) {
                let end_at = bare_at + docs_prefix.len() + relative_end;
                let end = output[end_at + end_marker.len()..]
                    .find('\n')
                    .map(|offset| end_at + end_marker.len() + offset + 1)
                    .unwrap_or(output.len());
                output = join_cut(&output, bare_at, end);
                break;
            }
        }
    }
    output
}

/// Remove host identity lines: a line is dropped only when it both starts with
/// a self-identification prefix and names a model/product. Pi's read-only
/// documentation block is removed first.
pub fn strip_identity(text: &str) -> String {
    let without_docs = strip_pi_docs(text);
    let self_regex = identity_self_regex();
    let named_regex = identity_named_regex();
    without_docs
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !(self_regex.is_match(line) && named_regex.is_match(line)))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn join_host_and_persona(host: &str, persona: &str, position: PersonaAppendPosition) -> String {
    if host.trim().is_empty() {
        return persona.to_string();
    }
    match position {
        PersonaAppendPosition::Append => format!("{host}\n\n{persona}"),
        PersonaAppendPosition::Prepend => format!("{persona}\n\n{host}"),
    }
}

fn place_block(
    mut blocks: Vec<Value>,
    persona_block: Value,
    position: PersonaAppendPosition,
) -> Vec<Value> {
    match position {
        PersonaAppendPosition::Append => blocks.push(persona_block),
        PersonaAppendPosition::Prepend => blocks.insert(0, persona_block),
    }
    blocks
}

fn persona_text_block(persona: &str) -> Value {
    json!({ "type": "text", "text": persona })
}

fn anthropic_system_blocks(system: Option<&Value>) -> Vec<Value> {
    match system {
        Some(Value::String(text)) if !text.is_empty() => {
            vec![json!({ "type": "text", "text": text })]
        }
        Some(Value::Array(items)) => items
            .iter()
            .filter(|block| block.is_object())
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

fn is_text_block(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text")
}

fn text_blocks_equal(current: Option<&Value>, next: &[Value]) -> bool {
    matches!(current, Some(Value::Array(items)) if items.as_slice() == next)
}

/// Rewrite an Anthropic `system` value.
///
/// `replace` drops text blocks that become empty after identity stripping and
/// migrates their `cache_control` marker onto the inserted persona block, so
/// Anthropic never rejects the request with "text content blocks must be
/// non-empty" and cache breakpoints survive the rewrite.
fn rewrite_anthropic_system(
    body: &mut Value,
    persona: &str,
    mode: PersonaMode,
    position: PersonaAppendPosition,
) -> bool {
    let blocks = anthropic_system_blocks(body.get("system"));
    let previous_system = body.get("system");

    let next_blocks = match mode {
        PersonaMode::Strict => {
            let mut persona_block = persona_text_block(persona);
            if let Some(cache_control) = blocks
                .iter()
                .find(|block| is_text_block(block) && block.get("cache_control").is_some())
                .and_then(|block| block.get("cache_control"))
            {
                if let Some(object) = persona_block.as_object_mut() {
                    object.insert("cache_control".to_string(), cache_control.clone());
                }
            }
            let mut next = vec![persona_block];
            next.extend(blocks.into_iter().filter(|block| !is_text_block(block)));
            next
        }
        PersonaMode::Replace => {
            let mut next = Vec::with_capacity(blocks.len() + 1);
            let mut migrated_cache_control: Option<Value> = None;
            for block in blocks {
                if !is_text_block(&block) {
                    next.push(block);
                    continue;
                }
                let stripped = block
                    .get("text")
                    .and_then(Value::as_str)
                    .map(strip_identity)
                    .unwrap_or_default();
                if stripped.trim().is_empty() {
                    if let Some(cache_control) = block.get("cache_control").cloned() {
                        if migrated_cache_control.is_none() {
                            migrated_cache_control = Some(cache_control);
                        }
                    }
                    continue;
                }
                let mut block = block;
                if let Some(object) = block.as_object_mut() {
                    object.insert("text".to_string(), Value::String(stripped));
                }
                next.push(block);
            }
            let mut persona_block = persona_text_block(persona);
            if let Some(cache_control) = migrated_cache_control {
                if persona_block.get("cache_control").is_none() {
                    if let Some(object) = persona_block.as_object_mut() {
                        object.insert("cache_control".to_string(), cache_control.clone());
                    }
                } else if let Some(first_text) = next.iter_mut().find(|block| is_text_block(block))
                {
                    if first_text.get("cache_control").is_none() {
                        if let Some(object) = first_text.as_object_mut() {
                            object.insert("cache_control".to_string(), cache_control);
                        }
                    }
                }
            }
            next.insert(0, persona_block);
            next
        }
        PersonaMode::Append => place_block(blocks, persona_text_block(persona), position),
        PersonaMode::Off => return false,
    };

    let changed = !text_blocks_equal(previous_system, &next_blocks);
    body["system"] = Value::Array(next_blocks);
    changed
}

fn is_system_role(role: Option<&str>) -> bool {
    matches!(role, Some("system") | Some("developer"))
}

fn is_text_part(part: &Value) -> bool {
    part.get("text").and_then(Value::as_str).is_some()
}

fn set_message_content(message: &mut Value, content: Value) {
    if let Some(object) = message.as_object_mut() {
        object.insert("content".to_string(), content);
    }
}

/// Outcome of rewriting one system message's content.
struct ContentRewrite {
    /// Replacement content; `None` means the message became empty and must be
    /// removed.
    content: Option<Value>,
    changed: bool,
}

fn strip_content_text(text: &str, persona: &str, merge_persona: bool) -> ContentRewrite {
    let stripped = strip_identity(text);
    if merge_persona {
        let joined = join_host_and_persona(&stripped, persona, PersonaAppendPosition::Prepend);
        ContentRewrite {
            changed: joined != text,
            content: Some(Value::String(joined)),
        }
    } else if stripped.trim().is_empty() {
        ContentRewrite {
            changed: !text.trim().is_empty(),
            content: None,
        }
    } else {
        ContentRewrite {
            changed: stripped != text,
            content: Some(Value::String(stripped)),
        }
    }
}

/// Replace identity text inside one OpenAI-style content value.
///
/// Array content keeps its block structure and `cache_control` metadata. Empty
/// text blocks are dropped; their cache marker moves to the persona block when
/// the persona is merged, or to the first remaining text block otherwise.
fn replace_chat_content(
    content: Option<&Value>,
    persona: &str,
    merge_persona: bool,
) -> ContentRewrite {
    match content {
        Some(Value::String(text)) => strip_content_text(text, persona, merge_persona),
        Some(Value::Array(parts)) => {
            let mut next: Vec<Value> = Vec::with_capacity(parts.len() + 1);
            let mut migrated_cache_control: Option<Value> = None;
            let mut changed = false;
            for part in parts {
                match part {
                    Value::String(text) => {
                        let stripped = strip_identity(text);
                        if stripped.trim().is_empty() {
                            changed = true;
                            continue;
                        }
                        changed |= stripped != *text;
                        next.push(Value::String(stripped));
                    }
                    Value::Object(_) if is_text_part(part) => {
                        let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
                        let stripped = strip_identity(text);
                        if stripped.trim().is_empty() {
                            if let Some(cache_control) = part.get("cache_control").cloned() {
                                if migrated_cache_control.is_none() {
                                    migrated_cache_control = Some(cache_control);
                                }
                            }
                            changed = true;
                            continue;
                        }
                        let mut part = part.clone();
                        if let Some(object) = part.as_object_mut() {
                            object.insert("text".to_string(), Value::String(stripped.clone()));
                        }
                        changed |= stripped != text;
                        next.push(part);
                    }
                    other => next.push(other.clone()),
                }
            }
            if merge_persona {
                let mut persona_block = json!({ "type": "text", "text": persona });
                if let Some(cache_control) = migrated_cache_control {
                    if let Some(object) = persona_block.as_object_mut() {
                        object.insert("cache_control".to_string(), cache_control);
                    }
                }
                next.insert(0, persona_block);
                changed = true;
            } else if let Some(cache_control) = migrated_cache_control {
                if let Some(first_text) = next.iter_mut().find(|part| is_text_part(part)) {
                    if first_text.get("cache_control").is_none() {
                        if let Some(object) = first_text.as_object_mut() {
                            object.insert("cache_control".to_string(), cache_control);
                        }
                        changed = true;
                    }
                }
            }
            ContentRewrite {
                changed,
                content: (!next.is_empty()).then_some(Value::Array(next)),
            }
        }
        Some(other) => ContentRewrite {
            changed: false,
            content: Some(other.clone()),
        },
        None => ContentRewrite {
            changed: merge_persona,
            content: merge_persona.then(|| Value::String(persona.to_string())),
        },
    }
}

/// Append or prepend the persona to an OpenAI-style content value without
/// flattening array blocks.
fn append_persona_to_chat_content(
    content: Option<&Value>,
    persona: &str,
    position: PersonaAppendPosition,
) -> ContentRewrite {
    match content {
        Some(Value::String(text)) => {
            let joined = join_host_and_persona(text, persona, position);
            ContentRewrite {
                changed: joined != *text,
                content: Some(Value::String(joined)),
            }
        }
        Some(Value::Array(parts)) => {
            let mut next = parts.clone();
            let persona_block = json!({ "type": "text", "text": persona });
            match position {
                PersonaAppendPosition::Append => next.push(persona_block),
                PersonaAppendPosition::Prepend => next.insert(0, persona_block),
            }
            ContentRewrite {
                changed: true,
                content: Some(Value::Array(next)),
            }
        }
        Some(other) => ContentRewrite {
            changed: false,
            content: Some(other.clone()),
        },
        None => ContentRewrite {
            changed: true,
            content: Some(Value::String(persona.to_string())),
        },
    }
}

/// Rewrite chat-style `system` / `developer` messages.
///
/// `merge_persona_into_first` is true for OpenAI Chat (the first system
/// message carries the persona) and false for OpenAI Responses when the
/// persona already lives in `instructions`.
fn rewrite_chat_messages(
    messages: &mut Vec<Value>,
    persona: &str,
    mode: PersonaMode,
    position: PersonaAppendPosition,
    merge_persona_into_first: bool,
) -> bool {
    match mode {
        PersonaMode::Off => false,
        PersonaMode::Strict => {
            let system_indices = messages
                .iter()
                .enumerate()
                .filter(|(_, message)| {
                    is_system_role(message.get("role").and_then(Value::as_str))
                })
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            if system_indices.is_empty() {
                messages.insert(0, json!({ "role": "system", "content": persona }));
                return true;
            }
            let first_index = system_indices[0];
            let changed = system_indices.len() != 1
                || messages[first_index].get("content")
                    != Some(&Value::String(persona.to_string()));
            let mut next = Vec::with_capacity(messages.len() - system_indices.len() + 1);
            for (index, mut message) in messages.drain(..).enumerate() {
                if index == first_index {
                    // Keep the host message shape (`name`, `role`, ...) and
                    // replace only its prompt text.
                    set_message_content(&mut message, Value::String(persona.to_string()));
                    next.push(message);
                } else if is_system_role(message.get("role").and_then(Value::as_str)) {
                    continue;
                } else {
                    next.push(message);
                }
            }
            *messages = next;
            changed
        }
        PersonaMode::Replace => {
            let has_system = messages.iter().any(|message| {
                is_system_role(message.get("role").and_then(Value::as_str))
            });
            if !has_system {
                if merge_persona_into_first {
                    messages.insert(0, json!({ "role": "system", "content": persona }));
                    return true;
                }
                return false;
            }
            let mut next = Vec::with_capacity(messages.len());
            let mut changed = false;
            let mut seen_system = false;
            for mut message in messages.drain(..) {
                if !is_system_role(message.get("role").and_then(Value::as_str)) {
                    next.push(message);
                    continue;
                }
                let merge_persona = !seen_system && merge_persona_into_first;
                seen_system = true;
                let rewritten =
                    replace_chat_content(message.get("content"), persona, merge_persona);
                changed |= rewritten.changed;
                match rewritten.content {
                    Some(content) => {
                        set_message_content(&mut message, content);
                        next.push(message);
                    }
                    None => {
                        changed = true;
                    }
                }
            }
            *messages = next;
            changed
        }
        PersonaMode::Append => {
            let Some(index) = messages.iter().position(|message| {
                is_system_role(message.get("role").and_then(Value::as_str))
            }) else {
                messages.insert(0, json!({ "role": "system", "content": persona }));
                return true;
            };
            let rewritten =
                append_persona_to_chat_content(messages[index].get("content"), persona, position);
            if let Some(content) = rewritten.content {
                set_message_content(&mut messages[index], content);
            }
            rewritten.changed
        }
    }
}

fn rewrite_openai_chat(
    body: &mut Value,
    persona: &str,
    mode: PersonaMode,
    position: PersonaAppendPosition,
) -> bool {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    rewrite_chat_messages(messages, persona, mode, position, true)
}

fn has_input_system(body: &Value) -> bool {
    body.get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                is_system_role(item.get("role").and_then(Value::as_str))
            })
        })
}

fn rewrite_responses_input(
    body: &mut Value,
    persona: &str,
    mode: PersonaMode,
    position: PersonaAppendPosition,
    merge_persona_into_first: bool,
) -> bool {
    let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    rewrite_chat_messages(
        items,
        persona,
        mode,
        position,
        merge_persona_into_first,
    )
}

fn rewrite_openai_responses(
    body: &mut Value,
    persona: &str,
    mode: PersonaMode,
    position: PersonaAppendPosition,
) -> bool {
    let instructions = body
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    match mode {
        PersonaMode::Off => false,
        PersonaMode::Strict => {
            // Codex sends both `instructions` and `input[].role = "developer"`.
            // Strict replaces the whole host instruction set: write the persona
            // into `instructions` and drop every system/developer input item.
            let persona_value = Value::String(persona.to_string());
            let mut changed = body.get("instructions") != Some(&persona_value);
            body["instructions"] = persona_value;
            if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
                let before = items.len();
                items.retain(|item| {
                    !is_system_role(item.get("role").and_then(Value::as_str))
                });
                changed |= items.len() != before;
            }
            changed
        }
        PersonaMode::Replace => {
            let mut changed = false;
            if let Some(host) = instructions {
                let stripped = strip_identity(&host);
                let next = join_host_and_persona(&stripped, persona, PersonaAppendPosition::Prepend);
                if next != host {
                    body["instructions"] = Value::String(next);
                    changed = true;
                }
                changed |= rewrite_responses_input(body, persona, mode, position, false);
            } else if has_input_system(body) {
                changed |= rewrite_responses_input(body, persona, mode, position, true);
            } else {
                body["instructions"] = Value::String(persona.to_string());
                changed = true;
            }
            changed
        }
        PersonaMode::Append => {
            if let Some(host) = instructions {
                let next = join_host_and_persona(&host, persona, position);
                body["instructions"] = Value::String(next);
                true
            } else if has_input_system(body) {
                rewrite_responses_input(body, persona, mode, position, true)
            } else {
                body["instructions"] = Value::String(persona.to_string());
                true
            }
        }
    }
}

fn gemini_parts(container: &Value) -> Vec<Value> {
    container
        .get("parts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|part| part.is_object())
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn gemini_parts_equal(current: Option<&Value>, next: &[Value]) -> bool {
    matches!(current, Some(Value::Array(items)) if items.as_slice() == next)
}

/// Rewrite a Gemini `systemInstruction` / `system_instruction` value.
///
/// `replace` filters text parts that become empty after identity stripping so
/// the upstream never receives `{"text": ""}`.
fn rewrite_gemini_system(
    body: &mut Value,
    persona: &str,
    mode: PersonaMode,
    position: PersonaAppendPosition,
) -> bool {
    match mode {
        PersonaMode::Off => return false,
        _ => {}
    }
    let key = if body
        .get("systemInstruction")
        .is_some_and(|value| !value.is_null())
    {
        "systemInstruction"
    } else if body
        .get("system_instruction")
        .is_some_and(|value| !value.is_null())
    {
        "system_instruction"
    } else {
        "systemInstruction"
    };

    let mut container = match body.get(key) {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        _ => json!({}),
    };
    let previous_parts = container.get("parts").cloned();
    let parts = gemini_parts(&container);
    let persona_part = json!({ "text": persona });

    let next_parts = match mode {
        PersonaMode::Strict => {
            let mut next = vec![persona_part];
            next.extend(parts.into_iter().filter(|part| !is_text_part(part)));
            next
        }
        PersonaMode::Append => place_block(parts, persona_part, position),
        PersonaMode::Replace => {
            let mut next = vec![persona_part];
            let mut migrated_cache_control: Option<Value> = None;
            for part in parts {
                if !is_text_part(&part) {
                    next.push(part);
                    continue;
                }
                let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
                let stripped = strip_identity(text);
                if stripped.trim().is_empty() {
                    if let Some(cache_control) = part.get("cache_control").cloned() {
                        if migrated_cache_control.is_none() {
                            migrated_cache_control = Some(cache_control);
                        }
                    }
                    continue;
                }
                let mut part = part;
                if let Some(object) = part.as_object_mut() {
                    object.insert("text".to_string(), Value::String(stripped));
                }
                next.push(part);
            }
            if let Some(cache_control) = migrated_cache_control {
                if let Some(object) = next[0].as_object_mut() {
                    object
                        .entry("cache_control".to_string())
                        .or_insert(cache_control);
                }
            }
            next
        }
        PersonaMode::Off => unreachable!("off is rejected above"),
    };

    let changed = !gemini_parts_equal(previous_parts.as_ref(), &next_parts);
    if let Some(object) = container.as_object_mut() {
        object.insert("parts".to_string(), Value::Array(next_parts));
    }
    body[key] = container;
    changed
}

/// Apply a persona to one protocol body in place.
///
/// Returns `true` only when the body actually changed. `stream`, `model` and
/// `tools` are never touched.
pub fn rewrite_body_for_protocol(
    protocol: AiProtocol,
    body: &mut Value,
    persona: &str,
    mode: &str,
    append_position: &str,
) -> bool {
    let persona = persona.trim();
    let mode = PersonaMode::normalize(mode);
    if !body.is_object() || persona.is_empty() || mode == PersonaMode::Off {
        return false;
    }
    let position = PersonaAppendPosition::normalize(append_position);

    match protocol {
        AiProtocol::AnthropicMessages => {
            rewrite_anthropic_system(body, persona, mode, position)
        }
        AiProtocol::OpenAiChat => rewrite_openai_chat(body, persona, mode, position),
        AiProtocol::OpenAiResponses => rewrite_openai_responses(body, persona, mode, position),
        AiProtocol::GeminiNative => rewrite_gemini_system(body, persona, mode, position),
    }
}

pub(super) fn build_persona_preview(
    protocol: AiProtocol,
    sample_body: &Value,
    persona: &str,
    mode: &str,
    append_position: &str,
) -> Result<super::types::PersonaPreviewResult, String> {
    let before_body = sample_body.clone();
    let mut after_body = sample_body.clone();
    let changed =
        rewrite_body_for_protocol(protocol, &mut after_body, persona, mode, append_position);
    let before_chars = serde_json::to_string(&before_body)
        .map_err(|error| format!("Failed to serialize preview body: {error}"))?
        .chars()
        .count();
    let after_chars = serde_json::to_string(&after_body)
        .map_err(|error| format!("Failed to serialize preview body: {error}"))?
        .chars()
        .count();
    Ok(super::types::PersonaPreviewResult {
        before_body,
        after_body,
        changed,
        before_chars,
        after_chars,
    })
}
