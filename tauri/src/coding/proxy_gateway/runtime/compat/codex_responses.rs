//! Third-party native OpenAI Responses passthrough compatibility.
//!
//! Applied only when `source == target == OpenAiResponses` and the provider is
//! NOT `CodexOfficial`:
//! - Syncs the latest non-empty `input[]` `configuration_update.reasoning.effort`
//!   into top-level `reasoning.effort` (preserving other `reasoning` fields)
//!   before stripping `configuration_update` items, so mid-session Codex effort
//!   changes survive on third-party Responses upstreams.
//! - Strips Codex 0.163+/0.167+ OpenAI-only request fields (`include`
//!   `output.encrypted_content`, `stream_options.reasoning_summary_delivery`,
//!   top-level `access_programs`, `input[]` `configuration_update` items,
//!   `internal_chat_message_metadata_passthrough`, non-reasoning/non-compaction
//!   `encrypted_content`, and `function_call.encrypted_function_args`).
//! - Drops `reasoning` items whose `id` was synthesized by this gateway's
//!   cross-protocol response transformers (`rs_<response_id>_<index>`,
//!   `rs_resp_*`, `reasoning_<index>`) when they carry no
//!   `encrypted_content`; real upstream ids and encrypted reasoning items are
//!   kept.
//! - Drops `tool_choice: "auto"` / `parallel_tool_calls` when no usable tools
//!   remain, avoiding strict-upstream rejections of default tool controls.
//! - Rewrites orphan tool outputs (`function_call_output` /
//!   `custom_tool_call_output` with a missing/empty `call_id`, or a non-empty
//!   `call_id` that has no earlier matching call in a self-contained request)
//!   into user messages preserving text/image/file content. Orphans are
//!   deferred past open tool batches so a parallel batch never becomes
//!   `tool, user, tool`. A request carrying `previous_response_id` keeps
//!   non-empty call ids untouched: they may pair with the stored response.
//! - Regroups interleaved developer/system notices out of open parallel
//!   tool-call batches until the batch closes (or a user turn boundary).
//!   Deferred orphan placeholders follow the same rule.
//! - For strict native Responses upstreams (Moonshot/DeepSeek, Doubao/Ark, or
//!   any upstream serving a Kimi model), drops empty assistant text messages
//!   and hoists mid-batch assistant messages before the batch's first tool
//!   call.
//! - Deduplicates duplicate JSON object keys (last-value-wins) inside
//!   historical `function_call.arguments` strings.
//! - Wraps Responses SSE streams with a protocol-violation-triggered adapter
//!   that holds empty `function_call_arguments.done` / `output_item.done`
//!   events and backfills them from late deltas or `response.completed`.
//! - The same wrapper remembers `function_call` `name` / `call_id` from
//!   `response.output_item.added` and fills the blanks in end events
//!   (`output_item.done` item, `function_call_arguments.done` top-level name,
//!   and terminal `response.output[]`), cc-switch #7912.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::pin::Pin;

use futures_util::StreamExt;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Map, Value};

use super::super::http_io::DebugBodyStream;
use super::provider_kind::ProviderBodyCompat;
use crate::coding::proxy_gateway::transformer::{
    append_utf8_safe, find_sse_block_delimiter_str, split_first_sse_line, split_sse_lines,
    strip_sse_field, MAX_SSE_EVENT_BYTES,
};
use crate::coding::proxy_gateway::usage_parser::flattened_flush_boundary;

const CODEX_PRIVATE_INCLUDE_MARKERS: &[&str] = &["output.encrypted_content"];
const ORPHAN_TOOL_OUTPUT_MARKER: &str = "[tool_result without a matching tool_call]";
const MESSAGE_CONTENT_PART_TYPES: &[&str] = &["input_text", "input_image", "input_file"];
const STRICT_CALL_TYPES: &[&str] = &["function_call", "custom_tool_call"];
const STRICT_OUTPUT_TYPES: &[&str] = &["function_call_output", "custom_tool_call_output"];

/// Apply all third-party native Responses request rewrites in a fixed,
/// deterministic order. Never called for `ProviderBodyCompat::CodexOfficial`.
pub(crate) fn apply_third_party_native_responses_request_compat(
    body: &mut Value,
    provider_kind: Option<ProviderBodyCompat>,
) -> bool {
    let mut changed = false;
    changed |= strip_codex_openai_only_request_fields(body);
    changed |= strip_converted_reasoning_ids(body);
    changed |= drop_auto_tool_choice_without_tools(body);
    changed |= rewrite_orphan_tool_outputs(body);
    changed |= normalize_tool_output_grouping(body);
    if should_repair_strict_tool_history(body, provider_kind) {
        changed |= repair_strict_tool_history(body);
    }
    changed |= dedup_responses_function_call_arguments(body);
    changed
}

/// Strict native-Responses history repair targets. Moonshot/DeepSeek are strict
/// for every model; Ark (Doubao) is the endpoint that rejects assistant
/// messages wedged inside a tool batch (observed with the Kimi models it
/// serves), so the whole Doubao provider kind is included. The model-name
/// fallback covers custom providers that point at Ark/Kimi without a Doubao
/// provider type.
fn should_repair_strict_tool_history(
    body: &Value,
    provider_kind: Option<ProviderBodyCompat>,
) -> bool {
    matches!(
        provider_kind,
        Some(
            ProviderBodyCompat::Moonshot
                | ProviderBodyCompat::DeepSeek
                | ProviderBodyCompat::Doubao
        )
    ) || body
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(|model| model.trim().to_ascii_lowercase().contains("kimi"))
}

/// Strip Codex-private `stream_options.reasoning_summary_delivery` from a
/// request object (shared by Chat and Responses outbound paths).
pub(crate) fn strip_reasoning_summary_delivery_stream_option(obj: &mut Map<String, Value>) -> bool {
    let mut changed = false;
    let mut stream_options_empty = false;
    if let Some(stream_options) = obj.get_mut("stream_options").and_then(Value::as_object_mut) {
        if stream_options
            .remove("reasoning_summary_delivery")
            .is_some()
        {
            changed = true;
            stream_options_empty = stream_options.is_empty();
        }
    }
    if stream_options_empty {
        obj.remove("stream_options");
    }
    changed
}

/// Codex appends `configuration_update` items to `input[]` when the user
/// changes reasoning effort mid-session (cc-switch #11005 / faaabf99e); the
/// top-level `reasoning.effort` keeps the session's starting value. Return the
/// last non-empty effort carried by such an item, or `None` when there is none.
pub(in crate::coding::proxy_gateway::runtime) fn codex_configuration_update_effort(
    body: &Value,
) -> Option<&str> {
    body.get("input")?
        .as_array()?
        .iter()
        .rev()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("configuration_update"))
        .filter_map(|item| item.pointer("/reasoning/effort")?.as_str())
        .find(|effort| !effort.trim().is_empty())
}

/// Copy the latest `configuration_update` effort into top-level
/// `reasoning.effort` before the item is dropped or converted (cc-switch
/// #11005, faaabf99e, 866a655f7). Other `reasoning` fields (`summary`,
/// `context`, ...) are preserved. Returns whether the body changed.
pub(in crate::coding::proxy_gateway::runtime) fn sync_codex_configuration_update_effort(
    body: &mut Value,
) -> bool {
    let Some(effort) = codex_configuration_update_effort(body).map(str::to_owned) else {
        return false;
    };
    if body.pointer("/reasoning/effort").and_then(Value::as_str) == Some(effort.as_str()) {
        return false;
    }
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    match object.get_mut("reasoning").and_then(Value::as_object_mut) {
        Some(reasoning) => {
            reasoning.insert("effort".to_string(), Value::String(effort));
        }
        None => {
            object.insert("reasoning".to_string(), json!({ "effort": effort }));
        }
    }
    true
}

/// Drop ids synthesized by gateway protocol conversion before forwarding a
/// request to a native third-party Responses upstream (cc-switch d46474021,
/// #10613). No third-party upstream ever stored those ids, so strict upstreams
/// reject the whole request on replay. Reasoning items with encrypted content
/// are left untouched (their ciphertext restores state without an id lookup),
/// as are real upstream ids and every non-reasoning item.
fn strip_converted_reasoning_ids(body: &mut Value) -> bool {
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for item in input.iter_mut() {
        let Some(object) = item.as_object() else {
            continue;
        };
        if object.get("type").and_then(Value::as_str) != Some("reasoning") {
            continue;
        }
        let has_encrypted_content = object
            .get("encrypted_content")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        if has_encrypted_content {
            continue;
        }
        let Some(id) = object.get("id").and_then(Value::as_str) else {
            continue;
        };
        if !is_gateway_synthesized_reasoning_item_id(id) {
            continue;
        }
        if let Some(item_object) = item.as_object_mut() {
            if item_object.remove("id").is_some() {
                changed = true;
            }
        }
    }
    changed
}

/// Synthesized ids produced by this gateway's Response conversion:
/// - Streaming Responses conversion writes `reasoning_{output_index}`
///   (`transformer/stream.rs::responses_reasoning_item_id`).
/// - Non-streaming conversion writes `rs_{response_id}_{reasoning_index}`
///   (`transformer/openai/responses/response.rs::llm_response_to_responses`),
///   with `response_id = "gateway"` when the source response id is empty.
/// - Historical cc-switch conversion wrote `rs_resp_...`.
///
/// Real upstream ids (`rs_1`, `rs_<hash>`, `070fee_rs`) carry no trailing
/// `_<reasoning_index>` segment, so only the generated shapes are matched.
fn is_gateway_synthesized_reasoning_item_id(id: &str) -> bool {
    if let Some(output_index) = id.strip_prefix("reasoning_") {
        return !output_index.is_empty() && output_index.bytes().all(|byte| byte.is_ascii_digit());
    }
    if id.starts_with("rs_resp_") {
        return true;
    }
    let Some(rest) = id.strip_prefix("rs_") else {
        return false;
    };
    let Some((response_id, reasoning_index)) = rest.rsplit_once('_') else {
        return false;
    };
    !response_id.is_empty()
        && !reasoning_index.is_empty()
        && reasoning_index.bytes().all(|byte| byte.is_ascii_digit())
}

/// Strip OpenAI-backend-only fields that Codex 0.163+/0.167+ emits when it
/// thinks it is talking to official OpenAI Responses (cc-switch 08ec82aa).
/// Also copies the last `configuration_update` effort into top-level
/// `reasoning.effort` before dropping those items (cc-switch faaabf99e).
pub(crate) fn strip_codex_openai_only_request_fields(body: &mut Value) -> bool {
    let mut changed = sync_codex_configuration_update_effort(body);
    let Some(obj) = body.as_object_mut() else {
        return changed;
    };
    changed |= strip_codex_private_include_markers(obj);
    changed |= strip_reasoning_summary_delivery_stream_option(obj);
    changed |= obj.remove("access_programs").is_some();

    if let Some(input) = obj.get_mut("input").and_then(Value::as_array_mut) {
        let before = input.len();
        input.retain(|item| {
            item.get("type").and_then(Value::as_str) != Some("configuration_update")
        });
        changed |= input.len() != before;

        for item in input.iter_mut() {
            let Some(item_obj) = item.as_object_mut() else {
                continue;
            };
            changed |= item_obj
                .remove("internal_chat_message_metadata_passthrough")
                .is_some();
            let item_type = item_obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let keeps_encrypted_content = item_type == "reasoning"
                || super::codex_remote_compaction::is_compaction_item_type(item_type);
            let is_function_call = item_type == "function_call";
            if !keeps_encrypted_content {
                changed |= item_obj.remove("encrypted_content").is_some();
            }
            if is_function_call {
                changed |= item_obj.remove("encrypted_function_args").is_some();
            }
        }
    }

    changed
}

/// Codex local compaction sends `tools: []` with `tool_choice: "auto"` and
/// `parallel_tool_calls: false`; strict Responses upstreams reject a
/// `tool_choice` without callable tools (cc-switch 56ac21cf1, #10850). Drop
/// both fields only when no callable tools are declared and `tool_choice` is
/// the default `"auto"`; requests with tools or another `tool_choice` stay
/// byte-identical.
fn drop_auto_tool_choice_without_tools(body: &mut Value) -> bool {
    if body.get("tool_choice").and_then(Value::as_str) != Some("auto") || request_has_tools(body) {
        return false;
    }
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    obj.remove("tool_choice");
    obj.remove("parallel_tool_calls");
    true
}

/// Whether the request declares callable tools: a non-empty top-level `tools`
/// array, or a non-empty `additional_tools` / `tool_search_output` carrier
/// inside `input[]` (Responses Lite may omit top-level `tools`).
pub(in crate::coding::proxy_gateway::runtime) fn request_has_tools(body: &Value) -> bool {
    if body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty())
    {
        return true;
    }
    body.get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                matches!(
                    item.get("type").and_then(Value::as_str),
                    Some("additional_tools" | "tool_search_output")
                ) && item
                    .get("tools")
                    .and_then(Value::as_array)
                    .is_some_and(|tools| !tools.is_empty())
            })
        })
}

fn strip_codex_private_include_markers(obj: &mut Map<String, Value>) -> bool {
    let mut remove_include = false;
    let changed = match obj.get_mut("include").and_then(Value::as_array_mut) {
        Some(include) => {
            let before = include.len();
            include.retain(|item| {
                !item
                    .as_str()
                    .is_some_and(|marker| CODEX_PRIVATE_INCLUDE_MARKERS.contains(&marker))
            });
            let changed = include.len() != before;
            remove_include = changed && include.is_empty();
            changed
        }
        None => false,
    };
    if remove_include {
        obj.remove("include");
    }
    changed
}

/// Rewrite orphan tool outputs into ordinary user `message` items so strict
/// third-party Responses gateways do not reject the whole thread.
///
/// An output is orphaned when it has no usable `call_id` (the Codex injected
/// receipt case, cc-switch 2b0ec81b), or when its non-empty `call_id` does not
/// match any call item seen earlier in a self-contained request. The latter
/// happens after compaction or interruption splits a parallel batch. A request
/// carrying `previous_response_id` keeps non-empty call ids untouched: they may
/// pair with a call stored in the previous response.
///
/// Orphans are held until a non-tool item (except developer/system notices,
/// which are regrouped later) or the end of `input`, so a parallel output batch
/// never becomes `tool, user, tool` (cc-switch 9055dd37b / #8136).
pub(crate) fn rewrite_orphan_tool_outputs(body: &mut Value) -> bool {
    let has_previous_response_id = body
        .get("previous_response_id")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty());
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };

    let mut known_call_ids: HashSet<String> = HashSet::new();
    let mut pending_orphans: Vec<Value> = Vec::new();
    let mut result: Vec<Value> = Vec::with_capacity(input.len());
    let mut changed = false;

    for item in std::mem::take(input) {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
        if STRICT_CALL_TYPES.contains(&kind) {
            flush_pending_orphan_outputs(&mut result, &mut pending_orphans);
            if let Some(call_id) = call_id_of(&item) {
                known_call_ids.insert(call_id.to_owned());
            }
            result.push(item);
            continue;
        }
        if STRICT_OUTPUT_TYPES.contains(&kind) {
            let is_orphan = match call_id_of(&item) {
                Some(call_id) => !has_previous_response_id && !known_call_ids.contains(call_id),
                None => true,
            };
            if is_orphan {
                pending_orphans.push(item);
                changed = true;
            } else {
                result.push(item);
            }
            continue;
        }
        if !matches!(message_role(&item), Some("developer" | "system")) {
            flush_pending_orphan_outputs(&mut result, &mut pending_orphans);
        }
        result.push(item);
    }

    flush_pending_orphan_outputs(&mut result, &mut pending_orphans);
    *input = result;
    changed
}

fn flush_pending_orphan_outputs(result: &mut Vec<Value>, pending_orphans: &mut Vec<Value>) {
    for orphan in std::mem::take(pending_orphans) {
        result.push(orphan_tool_output_as_user_message(&orphan));
    }
}

fn orphan_tool_output_as_user_message(item: &Value) -> Value {
    let call_id = call_id_of(item).unwrap_or_default();
    let marker = if call_id.is_empty() {
        ORPHAN_TOOL_OUTPUT_MARKER.to_string()
    } else {
        format!("{ORPHAN_TOOL_OUTPUT_MARKER} (call_id: {call_id})")
    };
    json!({
        "type": "message",
        "role": "user",
        "content": orphan_tool_output_content(item.get("output"), &marker),
    })
}

fn orphan_tool_output_content(output: Option<&Value>, marker: &str) -> Vec<Value> {
    match output {
        Some(Value::String(text)) if !text.is_empty() => {
            vec![json!({
                "type": "input_text",
                "text": format!("{marker}\n{text}")
            })]
        }
        Some(Value::Array(parts)) => {
            let mut content = vec![json!({
                "type": "input_text",
                "text": marker
            })];
            content.extend(parts.iter().map(|part| {
                if part
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|ty| MESSAGE_CONTENT_PART_TYPES.contains(&ty))
                {
                    part.clone()
                } else {
                    json!({
                        "type": "input_text",
                        "text": part.to_string()
                    })
                }
            }));
            content
        }
        Some(Value::Null | Value::String(_)) | None => {
            vec![json!({
                "type": "input_text",
                "text": marker
            })]
        }
        Some(other) => vec![json!({
            "type": "input_text",
            "text": format!("{marker}\n{other}")
        })],
    }
}

fn call_id_of(item: &Value) -> Option<&str> {
    item.get("call_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

fn message_role(item: &Value) -> Option<&str> {
    if item.get("type").is_none_or(|kind| kind == "message") {
        item.get("role").and_then(Value::as_str)
    } else {
        None
    }
}

fn is_user_message(item: &Value) -> bool {
    message_role(item) == Some("user")
}

/// A user message synthesized by [`rewrite_orphan_tool_outputs`]. It carries
/// no real user turn, so it must not end an open tool batch.
fn is_orphan_tool_output_placeholder(item: &Value) -> bool {
    if !is_user_message(item) {
        return false;
    }
    match item.get("content") {
        Some(Value::String(text)) => text.starts_with(ORPHAN_TOOL_OUTPUT_MARKER),
        Some(Value::Array(parts)) => parts
            .first()
            .and_then(|part| part.get("text"))
            .and_then(Value::as_str)
            .is_some_and(|text| text.starts_with(ORPHAN_TOOL_OUTPUT_MARKER)),
        _ => false,
    }
}

fn is_user_turn_boundary(item: &Value) -> bool {
    is_user_message(item) && !is_orphan_tool_output_placeholder(item)
}

fn is_tool_output_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_call_output"
            | "custom_tool_call_output"
            | "local_shell_call_output"
            | "tool_search_output"
    )
}

fn tool_output_positions(
    turn: &[Value],
    is_output: impl Fn(&str) -> bool,
) -> HashMap<String, usize> {
    turn.iter()
        .enumerate()
        .filter(|(_, item)| {
            item.get("type")
                .and_then(Value::as_str)
                .is_some_and(&is_output)
        })
        .filter_map(|(index, item)| Some((call_id_of(item)?.to_owned(), index)))
        .collect()
}

/// Defer developer/system notices and downgraded orphan tool outputs
/// interleaved inside open parallel tool-call batches until the batch closes
/// (stopping at real user turn boundaries) (cc-switch 1fba4e16; orphan
/// deferral from cc-switch 9055dd37b / #8136).
pub(crate) fn normalize_tool_output_grouping(body: &mut Value) -> bool {
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut original = std::mem::take(input);
    let mut result = Vec::with_capacity(original.len());
    let mut deferred: Vec<Value> = Vec::new();
    let mut changed = false;

    for turn in original.split_inclusive_mut(is_user_turn_boundary) {
        let output_positions = tool_output_positions(turn, is_tool_output_kind);
        let mut pending = HashSet::new();
        for (index, slot) in turn.iter_mut().enumerate() {
            let item = slot.take();
            let kind = item.get("type").and_then(Value::as_str).unwrap_or_default();
            match kind {
                "function_call" | "custom_tool_call" | "local_shell_call" | "tool_search_call" => {
                    if let Some(id) = call_id_of(&item) {
                        if output_positions
                            .get(id)
                            .is_some_and(|&output| output > index)
                        {
                            pending.insert(id.to_owned());
                        }
                    }
                }
                kind if is_tool_output_kind(kind) => {
                    if let Some(id) = call_id_of(&item) {
                        pending.remove(id);
                    }
                }
                _ if !pending.is_empty()
                    && (matches!(message_role(&item), Some("developer" | "system"))
                        || is_orphan_tool_output_placeholder(&item)) =>
                {
                    changed = true;
                    deferred.push(item);
                    continue;
                }
                _ => {}
            }
            changed |= !deferred.is_empty();
            result.push(item);
            if pending.is_empty() {
                result.append(&mut deferred);
            }
        }
        if !deferred.is_empty() {
            result.append(&mut deferred);
        }
    }
    *input = result;
    changed
}

/// Strict native Responses history repair: drop empty-text assistant messages
/// and hoist mid-batch assistant commentary before the batch's first tool call
/// (cc-switch 1fba4e16). Applied to Moonshot/DeepSeek and Doubao/Ark, plus any
/// upstream serving a Kimi model.
pub(crate) fn repair_strict_tool_history(body: &mut Value) -> bool {
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    if !input.iter().any(is_assistant_message) {
        return false;
    }

    let mut changed = false;
    let mut output: Vec<Value> = Vec::with_capacity(input.len());
    let mut original = std::mem::take(input);

    for turn in original.split_inclusive_mut(is_user_message) {
        let output_positions =
            tool_output_positions(turn, |kind| STRICT_OUTPUT_TYPES.contains(&kind));
        let mut pending = HashSet::new();
        let mut hoist_at = 0;

        for (index, slot) in turn.iter_mut().enumerate() {
            let item = slot.take();
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
            if is_assistant_message(&item) {
                if is_empty_text_message(&item) {
                    changed = true;
                    continue;
                }
                if !pending.is_empty() {
                    output.insert(hoist_at, item);
                    hoist_at += 1;
                    changed = true;
                    continue;
                }
            } else if STRICT_CALL_TYPES.contains(&item_type) {
                if pending.is_empty() {
                    hoist_at = output.len();
                }
                if let Some(id) = call_id_of(&item) {
                    if output_positions
                        .get(id)
                        .is_some_and(|&output_idx| output_idx > index)
                    {
                        pending.insert(id.to_owned());
                    }
                }
            } else if STRICT_OUTPUT_TYPES.contains(&item_type) {
                if let Some(id) = call_id_of(&item) {
                    pending.remove(id);
                }
            }
            output.push(item);
        }
    }

    *input = output;
    changed
}

fn is_assistant_message(item: &Value) -> bool {
    item.get("role").and_then(Value::as_str) == Some("assistant")
        && item
            .get("type")
            .and_then(Value::as_str)
            .is_none_or(|item_type| item_type == "message")
}

fn is_empty_text_message(item: &Value) -> bool {
    match item.get("content") {
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(parts)) => {
            !parts.is_empty()
                && parts.iter().all(|part| {
                    matches!(
                        part.get("type").and_then(Value::as_str),
                        Some("output_text" | "input_text" | "text")
                    ) && part
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(str::is_empty)
                })
        }
        _ => false,
    }
}

/// Deduplicate duplicate JSON object keys (last-value-wins) inside historical
/// `function_call.arguments` strings in `input[]` (cc-switch / Codex replay).
/// Only re-serializes strings that actually contained a duplicate key.
pub(crate) fn dedup_responses_function_call_arguments(body: &mut Value) -> bool {
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for item in input.iter_mut() {
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let Some(arguments) = item.get("arguments").and_then(Value::as_str) else {
            continue;
        };
        if let Some(deduped) = dedup_json_object_keys_if_needed(arguments) {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("arguments".to_string(), Value::String(deduped));
                changed = true;
            }
        }
    }
    changed
}

fn dedup_json_object_keys_if_needed(raw: &str) -> Option<String> {
    let mut found_duplicate = false;
    let mut deserializer = serde_json::Deserializer::from_str(raw);
    let value = DedupSeed {
        found_duplicate: &mut found_duplicate,
    }
    .deserialize(&mut deserializer)
    .ok()?;
    deserializer.end().ok()?;
    if !found_duplicate {
        return None;
    }
    serde_json::to_string(&value).ok()
}

struct DedupSeed<'a> {
    found_duplicate: &'a mut bool,
}

impl<'de, 'a> DeserializeSeed<'de> for DedupSeed<'a> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer.deserialize_any(DedupVisitor {
            found_duplicate: self.found_duplicate,
        })
    }
}

struct DedupVisitor<'a> {
    found_duplicate: &'a mut bool,
}

impl<'de, 'a> Visitor<'de> for DedupVisitor<'a> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(Value::from(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(Value::from(v))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null))
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(Value::String(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(elem) = seq.next_element_seed(DedupSeed {
            found_duplicate: self.found_duplicate,
        })? {
            items.push(elem);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value_seed(DedupSeed {
                found_duplicate: self.found_duplicate,
            })?;
            if object.contains_key(&key) {
                *self.found_duplicate = true;
            }
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

// ============================================================================
// Delimiter-preserving SSE helpers (shared with xai_responses)
// ============================================================================

pub(super) fn take_sse_block_preserving_delimiter(
    buffer: &mut String,
) -> Option<(String, &'static str)> {
    let (block_end, next_start) = find_sse_block_delimiter_str(buffer, false)?;
    let delimiter = static_sse_delimiter(&buffer[block_end..next_start]);
    let block = buffer[..block_end].to_string();
    buffer.replace_range(..next_start, "");
    Some((block, delimiter))
}

fn static_sse_delimiter(delimiter: &str) -> &'static str {
    match delimiter {
        "\n\n" => "\n\n",
        "\r\n\r\n" => "\r\n\r\n",
        "\r\n\n" => "\r\n\n",
        "\n\r\n" => "\n\r\n",
        "\n\r" => "\n\r",
        "\r\n\r" => "\r\n\r",
        "\r\r\n" => "\r\r\n",
        "\r\r" => "\r\r",
        _ => "\n\n",
    }
}

pub(super) fn rewrite_sse_block_data_preserving_framing(
    block: &str,
    delimiter: &str,
    new_data: &str,
) -> Vec<u8> {
    let mut out = String::with_capacity(block.len() + new_data.len() + delimiter.len());
    let mut wrote_data = false;
    let mut rest = block;
    while !rest.is_empty() {
        let (line, ending, next) = split_first_sse_line(rest);
        if strip_sse_field(line, "data").is_some() {
            if !wrote_data {
                out.push_str("data: ");
                out.push_str(new_data);
                out.push_str(ending);
                wrote_data = true;
            }
        } else {
            out.push_str(line);
            out.push_str(ending);
        }
        rest = next;
    }
    if !wrote_data {
        out.push_str("data: ");
        out.push_str(new_data);
    }
    out.push_str(delimiter);
    out.into_bytes()
}

/// True only when `buffer` exhibits degenerate single-line flattened SSE framing
/// (issue #318/#404: `event: ... data: {...}` or multiple `data:` tokens on one
/// line without `\n`), NOT when a normal `data: {...}` chunk is merely waiting
/// for its trailing `\n\n`.
pub(crate) fn is_degenerate_flattened_sse_line(buffer: &str) -> bool {
    if buffer.is_empty() || buffer.contains('\n') || buffer.contains('\r') {
        return false;
    }
    if buffer.contains("event:") && buffer.contains("data:") {
        return true;
    }
    if let Some(first_data) = buffer.find("data:") {
        if buffer[first_data + 5..].contains("data:") {
            return true;
        }
    }
    false
}

// ============================================================================
// Late tool-argument SSE repair (cc-switch 3459658f / f5a4bdc9)
// ============================================================================

const MAX_HELD_LATE_ARG_BLOCKS: usize = 32;
const MAX_TRACKED_LATE_ARG_BYTES: usize = 2 * 1024 * 1024;

struct LateArgsBlock {
    raw: String,
    delimiter: &'static str,
    event: Option<Value>,
    /// Set once `event` was actually rewritten. Untouched blocks re-emit the
    /// exact upstream bytes, framing included.
    patched: bool,
}

impl LateArgsBlock {
    fn parse(raw: &str, delimiter: &'static str) -> Self {
        let mut data_parts = Vec::new();
        for line in split_sse_lines(raw) {
            if let Some(data) = strip_sse_field(line, "data") {
                data_parts.push(data);
            }
        }
        let event = (!data_parts.is_empty())
            .then(|| serde_json::from_str::<Value>(&data_parts.join("\n")).ok())
            .flatten();
        Self {
            raw: raw.to_string(),
            delimiter,
            event,
            patched: false,
        }
    }

    fn event_type(&self) -> Option<&str> {
        self.event.as_ref()?.get("type")?.as_str()
    }

    /// Empty-argument end events are paired by `item_id` for late repair.
    /// Unlike the identity table, an empty `item_id` is still accepted here:
    /// some relays omit it and there is normally a single pending call, so the
    /// empty key pairs them. Two id-less calls in one turn can still borrow
    /// each other's arguments; that is a pre-existing repair limitation.
    fn empty_function_call_end(&self) -> Option<(String, Option<String>)> {
        let event = self.event.as_ref()?;
        let (primary_id, call_id, arguments) = match self.event_type()? {
            "response.function_call_arguments.done" => (
                event.get("item_id").or_else(|| event.get("call_id"))?,
                event
                    .get("call_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                event.get("arguments"),
            ),
            "response.output_item.done" => {
                let item = event.get("item")?;
                if item.get("type")?.as_str()? != "function_call" {
                    return None;
                }
                let primary = item
                    .get("id")
                    .or_else(|| event.get("item_id"))
                    .or_else(|| item.get("call_id"))?;
                let cid = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (primary, cid, item.get("arguments"))
            }
            _ => return None,
        };
        let empty = arguments
            .and_then(Value::as_str)
            .is_none_or(|arguments| arguments.is_empty());
        empty
            .then(|| primary_id.as_str().map(|id| (id.to_string(), call_id)))
            .flatten()
    }

    fn completed_non_empty_function_call_id(&self) -> Option<String> {
        if self.event_type()? != "response.output_item.done" {
            return None;
        }
        let item = self.event.as_ref()?.get("item")?;
        if item.get("type")?.as_str()? != "function_call" {
            return None;
        }
        let has_args = item
            .get("arguments")
            .and_then(Value::as_str)
            .is_some_and(|args| !args.is_empty());
        has_args
            .then(|| {
                item.get("id")
                    .or_else(|| item.get("call_id"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .flatten()
    }

    fn arguments_delta(&self) -> Option<(String, &str)> {
        if self.event_type()? != "response.function_call_arguments.delta" {
            return None;
        }
        let event = self.event.as_ref()?;
        let id = event
            .get("item_id")
            .or_else(|| event.get("call_id"))?
            .as_str()?
            .to_string();
        Some((id, event.get("delta")?.as_str()?))
    }

    /// Function-call identity announced by `response.output_item.added`,
    /// keyed by the entry `id`. An empty entry `id` is not a usable key:
    /// several such calls would share one slot and borrow each other's tool
    /// names, so it is dropped (never guessed).
    fn function_call_identity(&self) -> Option<(String, FunctionCallIdentity)> {
        if self.event_type()? != "response.output_item.added" {
            return None;
        }
        let item = self.event.as_ref()?.get("item")?;
        if item.get("type")?.as_str()? != "function_call" {
            return None;
        }
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())?;
        let identity = FunctionCallIdentity {
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            call_id: item
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        };
        (!identity.name.is_empty() || !identity.call_id.is_empty())
            .then(|| (item_id.to_string(), identity))
    }

    fn set_arguments(&mut self, arguments: &str) {
        let Some(event) = self.event.as_mut() else {
            return;
        };
        let target =
            if event.get("type").and_then(Value::as_str) == Some("response.output_item.done") {
                event.get_mut("item")
            } else {
                Some(&mut *event)
            };
        let Some(target) = target.and_then(Value::as_object_mut) else {
            return;
        };
        target.insert(
            "arguments".to_string(),
            Value::String(arguments.to_string()),
        );
        self.patched = true;
    }

    /// Fill missing `name` / `call_id` from the identity recorded at
    /// `output_item.added`. Walks the whole event tree so terminal
    /// `response.output[]` snapshots are covered too; only blank fields are
    /// filled and nothing is invented.
    fn fill_identities(&mut self, identity: &HashMap<String, FunctionCallIdentity>) {
        if identity.is_empty() {
            return;
        }
        let arguments_done = self.event_type() == Some("response.function_call_arguments.done");
        let Some(event) = self.event.as_mut() else {
            return;
        };
        let mut changed = fill_function_call_identities(event, identity);
        if arguments_done {
            changed |= fill_arguments_done_name(event, identity);
        }
        self.patched |= changed;
    }

    fn into_bytes(self) -> Vec<u8> {
        let Some(event) = self.event.as_ref().filter(|_| self.patched) else {
            return format!("{}{}", self.raw, self.delimiter).into_bytes();
        };
        let serialized = serde_json::to_string(event).unwrap_or_default();
        rewrite_sse_block_data_preserving_framing(&self.raw, self.delimiter, &serialized)
    }
}

/// One function-call entry's identity, remembered from `output_item.added` so
/// end events that drop these fields can be repaired. Only `function_call` is
/// covered: `custom_tool_call` / `tool_search_call` carry the same fields by
/// spec, but the observed upstream failure (#7671) is `function_call` only.
#[derive(Default)]
struct FunctionCallIdentity {
    name: String,
    call_id: String,
}

/// Recursively fill `type == "function_call"` entries (`output_item.done`'s
/// `item`, terminal `response.output[]`) by their entry `id`.
fn fill_function_call_identities(
    value: &mut Value,
    identity: &HashMap<String, FunctionCallIdentity>,
) -> bool {
    match value {
        Value::Array(items) => {
            let mut changed = false;
            for item in items.iter_mut() {
                changed |= fill_function_call_identities(item, identity);
            }
            changed
        }
        Value::Object(obj) if obj.get("type").and_then(Value::as_str) == Some("function_call") => {
            fill_one_identity(obj, identity)
        }
        Value::Object(obj) => {
            let mut changed = false;
            for child in obj.values_mut() {
                changed |= fill_function_call_identities(child, identity);
            }
            changed
        }
        _ => false,
    }
}

fn fill_one_identity(
    obj: &mut Map<String, Value>,
    identity: &HashMap<String, FunctionCallIdentity>,
) -> bool {
    let Some(record) = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|item_id| !item_id.is_empty())
        .and_then(|item_id| identity.get(item_id))
    else {
        return false;
    };
    let mut changed = false;
    changed |= fill_text_field(obj, "name", &record.name);
    changed |= fill_text_field(obj, "call_id", &record.call_id);
    changed
}

/// `response.function_call_arguments.done` keys its entry by top-level
/// `item_id` and carries `name` but not `call_id`; only the name is filled.
fn fill_arguments_done_name(
    event: &mut Value,
    identity: &HashMap<String, FunctionCallIdentity>,
) -> bool {
    let Some(name) = event
        .get("item_id")
        .and_then(Value::as_str)
        .filter(|item_id| !item_id.is_empty())
        .and_then(|item_id| identity.get(item_id))
        .map(|record| record.name.clone())
    else {
        return false;
    };
    let Some(obj) = event.as_object_mut() else {
        return false;
    };
    fill_text_field(obj, "name", &name)
}

/// Only blank fields are filled: an existing non-empty value stays untouched
/// (it may be an intentional upstream rename), and an empty record never
/// writes a value that did not exist.
fn fill_text_field(obj: &mut Map<String, Value>, key: &str, value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let occupied = obj
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|current| !current.is_empty());
    if occupied {
        return false;
    }
    obj.insert(key.to_string(), Value::String(value.to_string()));
    true
}

struct HeldLateArgsBlock {
    item_id: String,
    call_id: Option<String>,
    block: LateArgsBlock,
}

#[derive(Default)]
struct LateArgumentsRepair {
    arguments: HashMap<String, String>,
    /// Per-entry identity from `output_item.added`, keyed by the entry `id`.
    /// End events are matched back by their own `id`; an upstream that blanks
    /// the `id` too is left untouched rather than guessed.
    identity: HashMap<String, FunctionCallIdentity>,
    tracked_arg_bytes: usize,
    held: Vec<HeldLateArgsBlock>,
}

impl LateArgumentsRepair {
    fn push(&mut self, raw: &str, delimiter: &'static str) -> Vec<Vec<u8>> {
        let block = LateArgsBlock::parse(raw, delimiter);
        let mut out = Vec::new();

        // Record identity before dispatching: `added` normally precedes the
        // end events, and a late `added` still fills a held block on release.
        // Merge field by field — first-wins per whole entry would let an early
        // half-empty identity permanently block the missing field.
        if let Some((item_id, incoming)) = block.function_call_identity() {
            let record = self.identity.entry(item_id).or_default();
            if record.name.is_empty() {
                record.name = incoming.name;
            }
            if record.call_id.is_empty() {
                record.call_id = incoming.call_id;
            }
        }

        if let Some((item_id, delta)) = block.arguments_delta() {
            if self.tracked_arg_bytes.saturating_add(delta.len()) <= MAX_TRACKED_LATE_ARG_BYTES {
                self.arguments.entry(item_id).or_default().push_str(delta);
                self.tracked_arg_bytes = self.tracked_arg_bytes.saturating_add(delta.len());
            }
            out.push(self.emit(block, None));
            return out;
        }

        if let Some((item_id, call_id)) = block.empty_function_call_end() {
            if self.held.len() >= MAX_HELD_LATE_ARG_BLOCKS {
                out.extend(self.flush(None));
            }
            self.held.push(HeldLateArgsBlock {
                item_id,
                call_id,
                block,
            });
            return out;
        }

        if let Some(done_id) = block.completed_non_empty_function_call_id() {
            let is_held = self.held.iter().any(|h| h.item_id == done_id);
            if !is_held {
                if let Some(removed) = self.arguments.remove(&done_id) {
                    self.tracked_arg_bytes = self.tracked_arg_bytes.saturating_sub(removed.len());
                }
            }
        }

        let is_terminal = matches!(
            block.event_type(),
            Some(
                "response.completed"
                    | "response.incomplete"
                    | "response.failed"
                    | "response.cancelled"
                    | "response.canceled"
            )
        );
        if is_terminal {
            let completed = block
                .event
                .as_ref()
                .filter(|_| block.event_type() == Some("response.completed"));
            out.extend(self.flush(completed));
        }
        out.push(self.emit(block, None));
        out
    }

    fn flush(&mut self, completed: Option<&Value>) -> Vec<Vec<u8>> {
        let out = std::mem::take(&mut self.held)
            .into_iter()
            .map(|entry| {
                let arguments = self
                    .arguments
                    .get(&entry.item_id)
                    .filter(|arguments| !arguments.is_empty())
                    .or_else(|| {
                        entry
                            .call_id
                            .as_deref()
                            .and_then(|cid| self.arguments.get(cid))
                            .filter(|arguments| !arguments.is_empty())
                    })
                    .cloned()
                    .or_else(|| {
                        completed_arguments(completed?, &entry.item_id, entry.call_id.as_deref())
                    });
                self.emit(entry.block, arguments.as_deref())
            })
            .collect();
        if completed.is_some() {
            self.arguments.clear();
            self.tracked_arg_bytes = 0;
        }
        out
    }

    /// The single release point: fill arguments and identity as needed, and
    /// keep the upstream bytes when nothing changed. End events that already
    /// carry complete arguments never enter `held`, so this is also the only
    /// place that can repair their identity.
    fn emit(&self, mut block: LateArgsBlock, arguments: Option<&str>) -> Vec<u8> {
        if let Some(arguments) = arguments {
            block.set_arguments(arguments);
        }
        block.fill_identities(&self.identity);
        block.into_bytes()
    }
}

fn completed_arguments(completed: &Value, item_id: &str, call_id: Option<&str>) -> Option<String> {
    completed
        .pointer("/response/output")?
        .as_array()?
        .iter()
        .find(|item| {
            item.get("type").and_then(Value::as_str) == Some("function_call")
                && (item.get("id").and_then(Value::as_str) == Some(item_id)
                    || call_id.is_some_and(|cid| {
                        item.get("call_id").and_then(Value::as_str) == Some(cid)
                    }))
        })?
        .get("arguments")?
        .as_str()
        .filter(|arguments| !arguments.is_empty())
        .map(str::to_string)
}

/// Wrap a third-party native Responses SSE stream so empty
/// `function_call_arguments.done` / `output_item.done` events are held until
/// late deltas or `response.completed` supply the arguments.
pub(crate) fn wrap_late_arguments_repair_sse_stream(stream: DebugBodyStream) -> DebugBodyStream {
    wrap_late_arguments_repair_sse_stream_with_limit(stream, MAX_SSE_EVENT_BYTES)
}

fn wrap_late_arguments_repair_sse_stream_with_limit(
    stream: DebugBodyStream,
    max_event_bytes: usize,
) -> DebugBodyStream {
    struct State {
        inner: DebugBodyStream,
        buffer: String,
        utf8_remainder: Vec<u8>,
        repair: LateArgumentsRepair,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            buffer: String::new(),
            utf8_remainder: Vec::new(),
            repair: LateArgumentsRepair::default(),
            pending: VecDeque::new(),
            finished: false,
        },
        move |mut state| async move {
            loop {
                if let Some(chunk) = state.pending.pop_front() {
                    return Some((chunk, state));
                }
                if state.finished {
                    return None;
                }
                match state.inner.next().await {
                    Some(Ok(bytes)) => {
                        append_utf8_safe(&mut state.buffer, &mut state.utf8_remainder, &bytes);
                        while let Some((block, delimiter)) =
                            take_sse_block_preserving_delimiter(&mut state.buffer)
                        {
                            if block.trim().is_empty()
                                || split_sse_lines(&block).into_iter().all(|line| {
                                    let trimmed = line.trim();
                                    trimmed.is_empty() || trimmed.starts_with(':')
                                })
                            {
                                let mut raw = block.into_bytes();
                                raw.extend_from_slice(delimiter.as_bytes());
                                state.pending.push_back(Ok(raw));
                                continue;
                            }
                            for out in state.repair.push(&block, delimiter) {
                                state.pending.push_back(Ok(out));
                            }
                        }
                        // Preserve streaming for degenerate flattened SSE relays
                        // (issue #318/#404) without intercepting normal single
                        // `data: {...}` chunks waiting for their `\n\n`.
                        if state.repair.held.is_empty()
                            && is_degenerate_flattened_sse_line(&state.buffer)
                        {
                            let boundary = flattened_flush_boundary(state.buffer.as_bytes());
                            if boundary > 0 && state.buffer.is_char_boundary(boundary) {
                                let passthrough: String = state.buffer.drain(..boundary).collect();
                                state.pending.push_back(Ok(passthrough.into_bytes()));
                            }
                        }
                        if state
                            .buffer
                            .len()
                            .saturating_add(state.utf8_remainder.len())
                            > max_event_bytes
                        {
                            // Queue the failure after the complete blocks
                            // already parsed from this read: the consumer
                            // stops at the first error and would drop them.
                            // The unfinished tail is discarded.
                            state.finished = true;
                            state.pending.push_back(Err(format!(
                                "Upstream SSE event exceeds {max_event_bytes} bytes"
                            )));
                            continue;
                        }
                    }
                    Some(Err(error)) => return Some((Err(error), state)),
                    None => {
                        state.finished = true;
                        if !state.utf8_remainder.is_empty() {
                            state
                                .buffer
                                .push_str(&String::from_utf8_lossy(&state.utf8_remainder));
                            state.utf8_remainder.clear();
                        }
                        let tail = std::mem::take(&mut state.buffer);
                        if !tail.is_empty() {
                            if tail.trim().is_empty() {
                                for out in state.repair.flush(None) {
                                    state.pending.push_back(Ok(out));
                                }
                                state.pending.push_back(Ok(tail.into_bytes()));
                            } else {
                                for out in state.repair.push(&tail, "") {
                                    state.pending.push_back(Ok(out));
                                }
                            }
                        }
                        for out in state.repair.flush(None) {
                            state.pending.push_back(Ok(out));
                        }
                    }
                }
            }
        },
    )) as Pin<Box<dyn futures_util::Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    #[test]
    fn strip_codex_openai_only_fields_preserves_reasoning_and_compaction_encrypted_content() {
        let mut body = json!({
            "model": "kimi-k2.5",
            "include": ["reasoning.encrypted_content", "output.encrypted_content"],
            "stream_options": {"reasoning_summary_delivery": "auto"},
            "access_programs": ["codex"],
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {"type": "reasoning", "encrypted_content": "keep-reasoning", "internal_chat_message_metadata_passthrough": {"x": 1}},
                {"type": "compaction", "encrypted_content": "keep-compaction"},
                {"type": "compaction_summary", "encrypted_content": "keep-compaction-summary"},
                {"type": "context_compaction", "encrypted_content": "keep-context-compaction"},
                {"type": "message", "role": "assistant", "encrypted_content": "drop-me", "content": [{"type": "output_text", "text": "ok"}]},
                {"type": "function_call", "call_id": "c1", "name": "run", "arguments": "{}", "encrypted_function_args": "secret", "encrypted_content": "drop"}
            ]
        });

        assert!(strip_codex_openai_only_request_fields(&mut body));
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert!(body.get("stream_options").is_none());
        assert!(body.get("access_programs").is_none());
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 6);
        assert_eq!(input[0]["encrypted_content"], "keep-reasoning");
        assert!(input[0]
            .get("internal_chat_message_metadata_passthrough")
            .is_none());
        assert_eq!(input[1]["encrypted_content"], "keep-compaction");
        assert_eq!(input[2]["encrypted_content"], "keep-compaction-summary");
        assert_eq!(input[3]["encrypted_content"], "keep-context-compaction");
        assert!(input[4].get("encrypted_content").is_none());
        assert!(input[5].get("encrypted_function_args").is_none());
        assert!(input[5].get("encrypted_content").is_none());
    }

    #[test]
    fn rewrite_orphan_tool_outputs_preserves_images_and_text() {
        let mut body = json!({
            "input": [
                {"type": "function_call", "call_id": "c1", "name": "run", "arguments": "{}"},
                {
                    "type": "function_call_output",
                    "id": "fco_1",
                    "output": [
                        {"type": "input_text", "text": "delegated receipt"},
                        {"type": "input_image", "image_url": "data:image/png;base64,AA=="}
                    ]
                },
                {
                    "type": "function_call_output",
                    "call_id": "c1",
                    "output": "normal"
                }
            ]
        });

        assert!(rewrite_orphan_tool_outputs(&mut body));
        assert_eq!(body["input"][1]["type"], "function_call_output");
        assert_eq!(body["input"][1]["call_id"], "c1");
        assert_eq!(body["input"][2]["type"], "message");
        assert_eq!(body["input"][2]["role"], "user");
        assert_eq!(body["input"][2]["content"][1]["text"], "delegated receipt");
        assert_eq!(body["input"][2]["content"][2]["type"], "input_image");
    }

    #[test]
    fn rewrite_orphan_tool_outputs_downgrades_unknown_call_ids_and_custom_outputs() {
        let mut body = json!({
            "input": [
                {"type": "function_call", "call_id": "call_ok", "name": "run", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call_ok", "output": "kept"},
                {"type": "function_call_output", "call_id": "call_gone", "output": "stale"},
                {"type": "custom_tool_call", "call_id": "custom_ok", "name": "patch", "input": "{}"},
                {"type": "custom_tool_call_output", "call_id": "custom_ok", "output": "custom kept"},
                {"type": "custom_tool_call_output", "call_id": "custom_gone", "output": "custom stale"}
            ]
        });

        assert!(rewrite_orphan_tool_outputs(&mut body));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 6);
        assert_eq!(input[1]["type"], "function_call_output");
        assert_eq!(input[2]["type"], "message");
        assert!(input[2]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("(call_id: call_gone)"));
        assert_eq!(input[4]["type"], "custom_tool_call_output");
        assert_eq!(input[5]["type"], "message");
        assert!(input[5]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("(call_id: custom_gone)"));
    }

    #[test]
    fn rewrite_orphan_tool_outputs_keeps_unknown_ids_with_previous_response_id() {
        let mut body = json!({
            "previous_response_id": "resp_1",
            "input": [
                {"type": "function_call_output", "call_id": "call_stored", "output": "from previous response"},
                {"type": "function_call_output", "output": "no id is still orphaned"}
            ]
        });

        assert!(rewrite_orphan_tool_outputs(&mut body));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[0]["type"], "function_call_output");
        assert_eq!(input[0]["call_id"], "call_stored");
        assert_eq!(input[1]["type"], "message");
    }

    #[test]
    fn normalize_tool_output_grouping_defers_orphan_placeholder_between_parallel_outputs() {
        let mut body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
                {"type": "function_call", "call_id": "c0", "name": "view_image", "arguments": "{}"},
                {"type": "function_call", "call_id": "c1", "name": "view_image", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c0", "output": "img0"},
                {"type": "function_call_output", "call_id": "c_missing", "output": "orphan"},
                {"type": "reasoning", "summary": []},
                {"type": "function_call_output", "call_id": "c1", "output": "img1"}
            ]
        });

        assert!(rewrite_orphan_tool_outputs(&mut body));
        assert!(normalize_tool_output_grouping(&mut body));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 7);
        assert_eq!(input[5]["type"], "function_call_output");
        assert_eq!(input[5]["call_id"], "c1");
        assert_eq!(input[6]["type"], "message");
        assert_eq!(input[6]["role"], "user");
        assert!(input[6]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("orphan"));
    }

    #[test]
    fn normalize_tool_output_grouping_defers_notices_and_stops_at_user_turn() {
        let mut body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
                {"type": "function_call", "call_id": "c0", "name": "view_image", "arguments": "{}"},
                {"type": "function_call", "call_id": "c1", "name": "view_image", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c0", "output": "img0"},
                {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "<image_resize_notice>"}]},
                {"type": "function_call_output", "call_id": "c1", "output": "img1"}
            ]
        });
        assert!(normalize_tool_output_grouping(&mut body));
        let types: Vec<&str> = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["role"].as_str().or(i["type"].as_str()).unwrap())
            .collect();
        assert_eq!(
            types,
            vec![
                "user",
                "function_call",
                "function_call",
                "function_call_output",
                "function_call_output",
                "developer"
            ]
        );
    }

    #[test]
    fn repair_strict_tool_history_drops_empty_assistant_and_hoists_commentary() {
        let mut body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run"}]},
                {"type": "function_call", "call_id": "c1", "name": "exec", "arguments": "{}"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": ""}]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "working..."}]},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ]
        });
        assert!(repair_strict_tool_history(&mut body));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 4);
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[1]["content"][0]["text"], "working...");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[3]["type"], "function_call_output");
    }

    #[test]
    fn doubao_kimi_history_drops_empty_assistant_between_call_and_output() {
        let mut body = json!({
            "model": "kimi-k3.1-pro",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run"}]},
                {"type": "function_call", "call_id": "c1", "name": "exec", "arguments": "{}"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": ""}]},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ]
        });

        assert!(apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::Doubao),
        ));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input.len(), 3);
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[2]["type"], "function_call_output");
    }

    #[test]
    fn doubao_history_hoists_mid_batch_commentary_for_non_kimi_models() {
        let mut body = json!({
            "model": "deepseek-v4.1-flash",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run"}]},
                {"type": "function_call", "call_id": "c1", "name": "exec", "arguments": "{}"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "working..."}]},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ]
        });

        assert!(apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::Doubao),
        ));
        let input = body["input"].as_array().unwrap();
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[2]["type"], "function_call");
        assert_eq!(input[3]["type"], "function_call_output");
    }

    #[test]
    fn kimi_model_history_is_repaired_without_known_provider_kind() {
        let mut body = json!({
            "model": "moonshot/kimi-k2.7-code",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run"}]},
                {"type": "function_call", "call_id": "c1", "name": "exec", "arguments": "{}"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": ""}]},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ]
        });

        assert!(apply_third_party_native_responses_request_compat(
            &mut body, None,
        ));
        assert_eq!(body["input"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn healthy_native_responses_history_is_untouched_by_repairs() {
        let mut body = json!({
            "model": "kimi-k3.1-pro",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run"}]},
                {"type": "function_call", "call_id": "c1", "name": "exec", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}]}
            ]
        });

        assert!(!rewrite_orphan_tool_outputs(&mut body));
        assert!(!normalize_tool_output_grouping(&mut body));
        assert!(!repair_strict_tool_history(&mut body));
    }

    /// Codex maps its `persistent` reasoning tier to
    /// `reasoning.effort="disabled"` before the request leaves the client
    /// (openai/codex#40799). The third-party native Responses passthrough must
    /// keep that value and the summary untouched: the continuous-work behavior
    /// belongs to Codex, and rewriting the tier here would change its meaning.
    #[test]
    fn third_party_native_responses_passthrough_keeps_disabled_reasoning_effort() {
        let mut body = json!({
            "model": "gpt-5.6-sol",
            "reasoning": { "effort": "disabled", "summary": "auto" },
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [ { "type": "input_text", "text": "hi" } ]
                }
            ]
        });

        let changed = apply_third_party_native_responses_request_compat(&mut body, None);

        assert!(
            !changed,
            "a clean native Responses request must stay untouched"
        );
        assert_eq!(body["reasoning"]["effort"], "disabled");
        assert_eq!(body["reasoning"]["summary"], "auto");
    }

    #[test]
    fn drop_auto_tool_choice_without_tools_only_removes_default_choice_when_no_tools() {
        // Codex local compaction shape (#10850, cc-switch 56ac21cf1).
        let local_compaction = json!({
            "model": "deepseek-v4.1-flash",
            "stream": true,
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "compact"}]}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": false
        });
        let mut body = local_compaction.clone();
        assert!(drop_auto_tool_choice_without_tools(&mut body));
        let mut expected = local_compaction.clone();
        let object = expected.as_object_mut().unwrap();
        object.remove("tool_choice");
        object.remove("parallel_tool_calls");
        assert_eq!(body, expected);
        assert!(!drop_auto_tool_choice_without_tools(&mut body));

        // Missing or null `tools` also counts as no callable tools.
        for tools in [None, Some(Value::Null)] {
            let mut body = local_compaction.clone();
            match tools {
                None => {
                    body.as_object_mut().unwrap().remove("tools");
                }
                Some(tools) => body["tools"] = tools,
            }
            assert!(drop_auto_tool_choice_without_tools(&mut body));
            assert!(body.get("tool_choice").is_none());
            assert!(body.get("parallel_tool_calls").is_none());
        }

        // Callable tools (top-level or `input[]` carrier) or another
        // `tool_choice` keep the request byte-identical.
        let tools = json!([{"type": "function", "name": "shell"}]);
        let mut with_tools = local_compaction.clone();
        with_tools["tools"] = tools.clone();
        let mut with_input_tools = local_compaction.clone();
        with_input_tools["input"] = json!([{"type": "additional_tools", "tools": tools}]);
        let mut none_choice = local_compaction.clone();
        none_choice["tool_choice"] = json!("none");
        let mut missing_choice = local_compaction.clone();
        missing_choice
            .as_object_mut()
            .unwrap()
            .remove("tool_choice");
        for request in [with_tools, with_input_tools, none_choice, missing_choice] {
            let mut body = request.clone();
            assert!(!drop_auto_tool_choice_without_tools(&mut body));
            assert_eq!(body, request);
        }

        // An empty `additional_tools` carrier still leaves no callable tools.
        let mut empty_input_tools = local_compaction;
        empty_input_tools["input"] = json!([{"type": "additional_tools", "tools": []}]);
        assert!(drop_auto_tool_choice_without_tools(&mut empty_input_tools));
        assert!(empty_input_tools.get("tool_choice").is_none());
        assert!(empty_input_tools.get("parallel_tool_calls").is_none());
    }

    #[test]
    fn third_party_native_responses_compat_drops_auto_tool_choice_without_tools() {
        let mut body = json!({
            "model": "glm-5.4",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "compact"}]}
            ],
            "tools": [],
            "tool_choice": "auto",
            "parallel_tool_calls": false
        });
        assert!(apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::DeepSeek),
        ));
        assert!(body.get("tool_choice").is_none());
        assert!(body.get("parallel_tool_calls").is_none());

        let mut with_tools = json!({
            "model": "deepseek-v4.1-flash",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}
            ],
            "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
            "tool_choice": "auto",
            "parallel_tool_calls": false
        });
        let before = with_tools.clone();
        assert!(!apply_third_party_native_responses_request_compat(
            &mut with_tools,
            Some(ProviderBodyCompat::DeepSeek),
        ));
        assert_eq!(with_tools, before);
    }

    #[test]
    fn third_party_native_responses_compat_preserves_deepseek_plaintext_reasoning() {
        let mut body = json!({
            "model": "deepseek-v4.1-flash",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "inspect"}]},
                {
                    "type": "reasoning",
                    "id": "rs_plain",
                    "summary": [],
                    "content": [{"type": "reasoning_text", "text": "native DeepSeek plan"}]
                },
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}]}
            ]
        });
        let expected = body.clone();

        assert!(!apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::DeepSeek),
        ));
        assert_eq!(body, expected);
        assert_eq!(
            body["input"][1]["content"],
            json!([{"type": "reasoning_text", "text": "native DeepSeek plan"}])
        );
    }

    #[test]
    fn dedup_responses_function_call_arguments_keeps_last_value_and_skips_clean_strings() {
        let mut body = json!({
            "input": [
                {"type": "function_call", "call_id": "c1", "name": "edit", "arguments": "{\"path\":\"a.rs\",\"path\":\"b.rs\",\"nested\":{\"k\":1,\"k\":2}}"},
                {"type": "function_call", "call_id": "c2", "name": "read", "arguments": "{\"path\": \"keep_spacing.rs\"}"}
            ]
        });
        assert!(dedup_responses_function_call_arguments(&mut body));
        let parsed: Value =
            serde_json::from_str(body["input"][0]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(parsed, json!({"path": "b.rs", "nested": {"k": 2}}));
        // Clean string without duplicate keys must stay byte-identical.
        assert_eq!(
            body["input"][1]["arguments"],
            "{\"path\": \"keep_spacing.rs\"}"
        );
    }

    #[tokio::test]
    async fn late_arguments_repair_backfills_empty_done_events_from_late_delta() {
        let sse = concat!(
            "event: response.function_call_arguments.done\n",
            "data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc_1\",\"arguments\":\"\"}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"call_id\":\"call_1\",\"name\":\"read\",\"arguments\":\"\"}}\n\n",
            "event: response.function_call_arguments.delta\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"delta\":\"{\\\"path\\\":\\\"README.md\\\"}\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"output\":[]}}\n\n"
        );
        let input = Box::pin(stream::iter(vec![Ok(sse.as_bytes().to_vec())]));
        let mut wrapped = wrap_late_arguments_repair_sse_stream(input);
        let mut out = Vec::new();
        while let Some(chunk) = wrapped.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        let text = String::from_utf8(out).unwrap();
        let done_pos = text.find("response.function_call_arguments.done").unwrap();
        let delta_pos = text.find("response.function_call_arguments.delta").unwrap();
        assert!(
            delta_pos < done_pos,
            "delta must precede flushed done events"
        );
        assert!(
            text.contains(r#"\"path\":\"README.md\""#),
            "flushed done events must contain backfilled arguments: {text}"
        );
    }

    #[tokio::test]
    async fn late_arguments_repair_handles_bare_cr_events_with_double_cr_delimiters() {
        let block = |event: &str, payload: Value| format!("event: {event}\rdata: {payload}\r\r");
        let sse = [
            block(
                "response.function_call_arguments.done",
                json!({"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":""}),
            ),
            block(
                "response.output_item.done",
                json!({"type":"response.output_item.done","item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":""}}),
            ),
            block(
                "response.function_call_arguments.delta",
                json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":\"README.md\"}"}),
            ),
            block(
                "response.completed",
                json!({"type":"response.completed","response":{"id":"resp_cr","status":"completed","output":[]}}),
            ),
        ]
        .concat();
        let split = sse.find("\r\r").expect("delimiter") + 1;
        let input = Box::pin(stream::iter(vec![
            Ok(sse.as_bytes()[..split].to_vec()),
            Ok(sse.as_bytes()[split..].to_vec()),
        ]));
        let mut wrapped = wrap_late_arguments_repair_sse_stream(input);
        let mut out = Vec::new();
        while let Some(chunk) = wrapped.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        let text = String::from_utf8(out).unwrap();
        let done_pos = text.find("response.function_call_arguments.done").unwrap();
        let delta_pos = text.find("response.function_call_arguments.delta").unwrap();
        assert!(
            delta_pos < done_pos,
            "delta must precede flushed done events: {text:?}"
        );
        assert!(
            text.contains(r#"\"path\":\"README.md\""#),
            "flushed done events must contain backfilled arguments: {text:?}"
        );
        assert!(
            text.contains("\r\r"),
            "double-CR delimiter must be preserved: {text:?}"
        );
        assert!(
            !text.contains('\n'),
            "bare-CR framing must stay newline-free: {text:?}"
        );
    }

    #[tokio::test]
    async fn late_arguments_repair_preserves_degenerate_flattened_sse_without_blank_lines() {
        let flattened = concat!(
            "event: response.in_progress data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"resp_flat\",\"status\":\"in_progress\"}} ",
            "event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"} ",
            "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_flat\",\"status\":\"completed\"}}"
        );
        let input = Box::pin(stream::iter(vec![Ok(flattened.as_bytes().to_vec())]));
        let mut wrapped = wrap_late_arguments_repair_sse_stream(input);
        let mut out = Vec::new();
        while let Some(chunk) = wrapped.next().await {
            out.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(String::from_utf8(out).unwrap(), flattened);
    }

    fn late_arguments_sse(event: Value) -> String {
        format!(
            "event: {}\ndata: {}",
            event["type"].as_str().unwrap(),
            event
        )
    }

    /// Drive `LateArgumentsRepair` with complete blocks and decode its output.
    fn run_late_arguments_repair(events: Vec<Value>) -> Vec<Value> {
        let mut repair = LateArgumentsRepair::default();
        let mut out: Vec<Vec<u8>> = events
            .into_iter()
            .flat_map(|event| repair.push(&late_arguments_sse(event), "\n\n"))
            .collect();
        out.extend(repair.flush(None));
        out.iter()
            .map(|bytes| {
                let text = std::str::from_utf8(bytes).unwrap();
                let data = text
                    .lines()
                    .find_map(|line| line.strip_prefix("data: "))
                    .unwrap();
                serde_json::from_str(data).unwrap()
            })
            .collect()
    }

    fn function_call_item(arguments: &str, name: &str, call_id: &str) -> Value {
        json!({
            "type": "function_call",
            "id": "fc_identity",
            "name": name,
            "call_id": call_id,
            "arguments": arguments
        })
    }

    /// #7671: `output_item.added` has the identity, while the end events blank
    /// `name` / `call_id` but keep complete arguments. Both end events and the
    /// terminal `output[]` snapshot get the identity back.
    #[test]
    fn late_arguments_repair_carries_identity_into_function_call_end_events() {
        let events = run_late_arguments_repair(vec![
            json!({
                "type": "response.output_item.added",
                "item": function_call_item("", "shell", "call_a08838cd")
            }),
            json!({
                "type": "response.function_call_arguments.done",
                "item_id": "fc_identity",
                "name": "",
                "arguments": "{\"command\":\"ls\"}"
            }),
            json!({
                "type": "response.output_item.done",
                "item": function_call_item("{\"command\":\"ls\"}", "", "")
            }),
            json!({
                "type": "response.completed",
                "response": { "output": [function_call_item("{\"command\":\"ls\"}", "", "")] }
            }),
        ]);
        assert_eq!(events[1]["name"], "shell");
        assert!(
            events[1].get("call_id").is_none(),
            "arguments.done has no call_id field to fill"
        );
        assert_eq!(events[2]["item"]["name"], "shell");
        assert_eq!(events[2]["item"]["call_id"], "call_a08838cd");
        assert_eq!(events[2]["item"]["arguments"], "{\"command\":\"ls\"}");
        assert_eq!(events[3]["response"]["output"][0]["name"], "shell");
        assert_eq!(
            events[3]["response"]["output"][0]["call_id"],
            "call_a08838cd"
        );
    }

    /// Terminal snapshots other than `response.completed` are covered too.
    #[test]
    fn late_arguments_repair_carries_identity_into_terminal_output_snapshots() {
        let events = run_late_arguments_repair(vec![
            json!({
                "type": "response.output_item.added",
                "item": function_call_item("{\"a\":1}", "shell", "call_9")
            }),
            json!({
                "type": "response.incomplete",
                "response": { "output": [function_call_item("{\"a\":1}", "", "")] }
            }),
        ]);
        assert_eq!(events[1]["response"]["output"][0]["name"], "shell");
        assert_eq!(events[1]["response"]["output"][0]["call_id"], "call_9");
    }

    /// An empty entry `id` is never a key: two such calls would borrow each
    /// other's identity. Everything stays byte-identical.
    #[test]
    fn late_arguments_repair_never_keys_identity_by_an_empty_item_id() {
        let item = |name: &str, call_id: &str| {
            json!({
                "type": "function_call",
                "id": "",
                "name": name,
                "call_id": call_id,
                "arguments": "{\"path\":\"a\"}"
            })
        };
        let events = run_late_arguments_repair(vec![
            json!({ "type": "response.output_item.added", "item": item("shell", "call_a") }),
            json!({ "type": "response.output_item.added", "item": item("read_file", "call_b") }),
            json!({ "type": "response.output_item.done", "item": item("", "") }),
            json!({
                "type": "response.completed",
                "response": { "output": [item("", "")] }
            }),
        ]);
        assert_eq!(events[2]["item"]["name"], "");
        assert_eq!(events[2]["item"]["call_id"], "");
        assert_eq!(events[3]["response"]["output"][0]["name"], "");
        assert_eq!(events[3]["response"]["output"][0]["call_id"], "");
    }

    /// A non-empty upstream `name` / `call_id` is never overwritten, even when
    /// it disagrees with `output_item.added`.
    #[test]
    fn late_arguments_repair_keeps_non_empty_upstream_identity() {
        let events = run_late_arguments_repair(vec![
            json!({
                "type": "response.output_item.added",
                "item": function_call_item("", "shell", "call_9")
            }),
            json!({
                "type": "response.output_item.done",
                "item": function_call_item("{\"a\":1}", "exec_command", "call_other")
            }),
        ]);
        assert_eq!(events[1]["item"]["name"], "exec_command");
        assert_eq!(events[1]["item"]["call_id"], "call_other");
    }

    /// MiniMax out-of-order stream combined with blank identity: the held
    /// release point fills both arguments and identity.
    #[test]
    fn late_arguments_repair_fills_identity_on_a_held_event() {
        let events = run_late_arguments_repair(vec![
            json!({
                "type": "response.output_item.added",
                "item": function_call_item("", "shell", "call_7")
            }),
            json!({
                "type": "response.function_call_arguments.done",
                "item_id": "fc_identity",
                "arguments": ""
            }),
            json!({
                "type": "response.output_item.done",
                "item": function_call_item("", "", "")
            }),
            json!({
                "type": "response.function_call_arguments.delta",
                "item_id": "fc_identity",
                "delta": "{\"cmd\":\"ls\"}"
            }),
            json!({
                "type": "response.completed",
                "response": { "output": [function_call_item("{\"cmd\":\"ls\"}", "", "")] }
            }),
        ]);
        assert_eq!(events[1]["type"], "response.function_call_arguments.delta");
        assert_eq!(events[2]["name"], "shell");
        assert_eq!(events[2]["arguments"], "{\"cmd\":\"ls\"}");
        assert_eq!(events[3]["item"]["name"], "shell");
        assert_eq!(events[3]["item"]["call_id"], "call_7");
        assert_eq!(events[3]["item"]["arguments"], "{\"cmd\":\"ls\"}");
        assert_eq!(events[4]["response"]["output"][0]["call_id"], "call_7");
    }

    /// A block that needs no field change is re-emitted as the exact upstream
    /// bytes; the spacing and the `id:` line prove no re-serialization.
    #[test]
    fn late_arguments_repair_leaves_untouched_blocks_byte_identical() {
        let blocks = [
            r#"event: response.output_item.added
data: {"type": "response.output_item.added", "item": {"type": "function_call", "id": "fc_identity", "name": "shell", "call_id": "call_9", "arguments": "{}"}}"#,
            r#"id: 3
event: response.output_item.done
data: {"type": "response.output_item.done", "item": {"type": "function_call", "id": "fc_identity", "name": "shell", "call_id": "call_9", "arguments": "{}"}}"#,
            r#"event: response.output_text.delta
data: {"type": "response.output_text.delta", "item_id": "m1", "delta": "hi"}"#,
            r#"event: response.completed
data: {"type": "response.completed", "response": {"output": [{"type": "function_call", "id": "fc_identity", "name": "shell", "call_id": "call_9", "arguments": "{}"}]}}"#,
        ];
        let mut repair = LateArgumentsRepair::default();
        for raw in blocks {
            let out = repair.push(raw, "\n\n");
            assert_eq!(out.len(), 1);
            assert_eq!(out[0], format!("{raw}\n\n").into_bytes());
        }
    }

    /// An unfinished event above the configured limit terminates the wrapper
    /// with its usual `Err(String)` form (cc-switch `8b045ff7`, #9938).
    #[tokio::test]
    async fn late_arguments_repair_stream_fails_when_an_event_exceeds_the_limit() {
        let oversized = format!("data: {}", "x".repeat(32));
        let input = Box::pin(stream::iter(vec![Ok(oversized.into_bytes())]));
        let mut wrapped = wrap_late_arguments_repair_sse_stream_with_limit(input, 16);
        let error = wrapped.next().await.unwrap().unwrap_err();
        assert!(
            error.contains("Upstream SSE event exceeds 16 bytes"),
            "{error}"
        );
        assert!(wrapped.next().await.is_none());
    }

    /// Complete events parsed from the same read must reach the client before
    /// the limit error; the writer stops at the first `Err`.
    #[tokio::test]
    async fn late_arguments_repair_stream_delivers_parsed_events_before_the_limit_error() {
        let complete = late_arguments_sse(json!({
            "type": "response.output_text.delta",
            "item_id": "m1",
            "delta": "hi"
        }));
        let input = format!("{complete}\n\ndata: {}", "x".repeat(32));
        let input = Box::pin(stream::iter(vec![Ok(input.into_bytes())]));
        let mut wrapped = wrap_late_arguments_repair_sse_stream_with_limit(input, 16);
        let first = wrapped.next().await.unwrap().unwrap();
        assert!(String::from_utf8(first)
            .unwrap()
            .contains("response.output_text.delta"));
        let error = wrapped.next().await.unwrap().unwrap_err();
        assert!(
            error.contains("Upstream SSE event exceeds 16 bytes"),
            "{error}"
        );
        assert!(wrapped.next().await.is_none());
    }

    #[test]
    fn codex_configuration_update_effort_reads_last_non_empty_update() {
        let body = json!({
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {"type": "configuration_update", "reasoning": {"effort": "low"}},
                {"type": "configuration_update", "reasoning": {"effort": "   "}},
                {"type": "configuration_update"},
                {"type": "configuration_update", "reasoning": {"effort": "medium"}},
                {"type": "message", "role": "user", "content": "hi"}
            ]
        });
        assert_eq!(codex_configuration_update_effort(&body), Some("medium"));
        assert_eq!(
            codex_configuration_update_effort(&json!({"input": "not-an-array"})),
            None
        );
        assert_eq!(
            codex_configuration_update_effort(&json!({
                "input": [{"type": "configuration_update", "reasoning": {"effort": " "}}]
            })),
            None
        );
        assert_eq!(codex_configuration_update_effort(&json!({})), None);
    }

    #[test]
    fn strip_codex_openai_only_fields_syncs_configuration_update_effort() {
        let mut body = json!({
            "model": "gpt-5.4",
            "reasoning": {"effort": "medium", "summary": "auto"},
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {"type": "configuration_update", "reasoning": {"effort": "low"}},
                {"type": "message", "role": "user", "content": "again"}
            ]
        });
        assert!(strip_codex_openai_only_request_fields(&mut body));
        assert_eq!(
            body["reasoning"],
            json!({"effort": "low", "summary": "auto"})
        );
        assert_eq!(
            body["input"],
            json!([{"type": "message", "role": "user", "content": "again"}])
        );

        // Missing top-level reasoning (or non-object) gets an effort object
        // with the latest update; other fields stay intact when present.
        let mut body = json!({
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}}
            ]
        });
        assert!(strip_codex_openai_only_request_fields(&mut body));
        assert_eq!(body["reasoning"], json!({"effort": "high"}));
        assert_eq!(body["input"], json!([]));

        // No valid update leaves top-level reasoning untouched.
        let mut body = json!({
            "reasoning": {"effort": "medium", "summary": "auto"},
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "  "}},
                {"role": "user", "content": "hi"}
            ]
        });
        let before_reasoning = body["reasoning"].clone();
        assert!(strip_codex_openai_only_request_fields(&mut body));
        assert_eq!(body["reasoning"], before_reasoning);
        assert_eq!(body["input"], json!([{"role": "user", "content": "hi"}]));

        // Idempotent once configuration_update items are gone.
        let snapshot = body.clone();
        assert!(!strip_codex_openai_only_request_fields(&mut body));
        assert_eq!(body, snapshot);
    }

    #[test]
    fn sync_configuration_update_helper_preserves_other_reasoning_fields() {
        let mut body = json!({
            "reasoning": {"effort": "medium", "summary": "auto", "context": "full"},
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}}
            ]
        });
        assert!(sync_codex_configuration_update_effort(&mut body));
        assert_eq!(
            body["reasoning"],
            json!({"effort": "high", "summary": "auto", "context": "full"})
        );
        assert!(!sync_codex_configuration_update_effort(&mut body));
    }

    #[test]
    fn third_party_native_responses_compat_syncs_mid_session_effort() {
        let mut body = json!({
            "model": "gpt-5.4",
            "reasoning": {"effort": "medium", "summary": "auto"},
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {"type": "configuration_update", "reasoning": {"effort": "low"}}
            ]
        });
        assert!(apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::DeepSeek),
        ));
        assert_eq!(
            body["reasoning"],
            json!({"effort": "low", "summary": "auto"})
        );
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
        assert_eq!(body["input"][0]["type"], "message");
    }

    #[test]
    fn strip_converted_reasoning_ids_drops_gateway_ids_and_preserves_native_items() {
        let mut body = json!({
            "model": "deepseek-v4.1-flash",
            "input": [
                {
                    "type": "reasoning",
                    "id": "rs_resp_deepseek_0",
                    "summary": [{"type": "summary_text", "text": "kept summary"}],
                    "content": [{"type": "reasoning_text", "text": "kept reasoning"}],
                    "encrypted_content": null
                },
                {
                    "type": "reasoning",
                    "id": "rs_gateway_0",
                    "summary": []
                },
                {
                    "type": "reasoning",
                    "id": "rs_chatcmpl-1_0",
                    "summary": []
                },
                {
                    "type": "reasoning",
                    "id": "rs_msg_abc_0",
                    "summary": []
                },
                {
                    "type": "reasoning",
                    "id": "reasoning_1",
                    "summary": [],
                    "content": [{"type": "reasoning_text", "text": "streamed reasoning"}]
                },
                {
                    "type": "reasoning",
                    "id": "rs_resp_no_suffix",
                    "summary": [],
                    "encrypted_content": ""
                },
                {
                    "type": "function_call",
                    "id": "fc_call_1",
                    "call_id": "call_1",
                    "name": "exec_command",
                    "arguments": "{}"
                },
                {
                    "type": "function_call_output",
                    "id": "fco_output_1",
                    "call_id": "call_1",
                    "output": "ok"
                },
                {
                    "type": "reasoning",
                    "id": "070fee_rs",
                    "summary": [],
                    "content": [{"type": "reasoning_text", "text": "native reasoning"}]
                },
                {
                    "type": "reasoning",
                    "id": "rs_1",
                    "summary": []
                },
                {
                    "type": "reasoning",
                    "id": "rs_plain",
                    "summary": []
                },
                {
                    "type": "reasoning",
                    "id": "rs_encrypted_1",
                    "summary": [],
                    "encrypted_content": "gAAAA-upstream-state"
                },
                {
                    "type": "reasoning",
                    "id": "rs_resp_1_0",
                    "summary": [],
                    "encrypted_content": "gAAAA-upstream-state"
                },
                {
                    "type": "message",
                    "id": "msg_gateway_0",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": "done"}]
                }
            ]
        });
        let mut expected = body.clone();
        for index in [0, 1, 2, 3, 4, 5] {
            expected["input"][index]
                .as_object_mut()
                .unwrap()
                .remove("id");
        }
        assert_eq!(expected["input"][0]["summary"], body["input"][0]["summary"]);
        assert_eq!(expected["input"][0]["content"], body["input"][0]["content"]);
        assert_eq!(expected["input"][4]["content"], body["input"][4]["content"]);

        assert!(apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::DeepSeek),
        ));
        assert_eq!(body, expected);

        // Idempotent once only native/encrypted ids remain.
        let snapshot = body.clone();
        assert!(!apply_third_party_native_responses_request_compat(
            &mut body,
            Some(ProviderBodyCompat::DeepSeek),
        ));
        assert_eq!(body, snapshot);
    }
}
