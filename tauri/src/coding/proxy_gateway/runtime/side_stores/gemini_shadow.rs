use futures_util::{stream, Stream, StreamExt};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use super::{append_side_store_sse_bytes, take_sse_block};
use crate::coding::proxy_gateway::runtime::compat::gemini_chat_schema::GEMINI_SKIP_THOUGHT_SIGNATURE;
use crate::coding::proxy_gateway::transformer::DEFAULT_GEMINI_THOUGHT_SIGNATURE;

const MAX_GEMINI_SHADOW_SESSIONS: usize = 200;
const MAX_GEMINI_SHADOW_TURNS_PER_SESSION: usize = 256;
const MAX_CACHED_SIGNATURES: usize = 4096;
const MAX_CACHED_SIGNATURE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct GeminiShadowSessionKey {
    provider_id: String,
    session_id: String,
}

impl GeminiShadowSessionKey {
    pub(crate) fn new(provider_id: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            session_id: session_id.into(),
        }
    }
}

/// Metadata for one `functionCall` part recorded in a shadow turn.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GeminiShadowCall {
    id: Option<String>,
    name: String,
    signature: Option<String>,
}

#[derive(Debug, Clone)]
struct GeminiShadowTurn {
    assistant_content: Value,
    function_calls: Vec<GeminiShadowCall>,
}

impl GeminiShadowTurn {
    fn call_ids(&self) -> HashSet<&str> {
        self.function_calls
            .iter()
            .filter_map(|call| call.id.as_deref().filter(|id| !id.is_empty()))
            .collect()
    }

    fn has_call_name(&self, name: &str) -> bool {
        self.function_calls
            .iter()
            .any(|call| !call.name.is_empty() && call.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct GeminiSignatureKey {
    session: GeminiShadowSessionKey,
    tool_call_id: String,
}

#[derive(Debug, Default)]
struct GeminiShadowInner {
    sessions: HashMap<GeminiShadowSessionKey, VecDeque<GeminiShadowTurn>>,
    session_order: VecDeque<GeminiShadowSessionKey>,
    signatures: HashMap<GeminiSignatureKey, String>,
    signature_order: VecDeque<GeminiSignatureKey>,
    signature_bytes: usize,
}

#[derive(Debug)]
pub(crate) struct GeminiShadowStore {
    inner: Mutex<GeminiShadowInner>,
    max_sessions: usize,
    max_turns_per_session: usize,
    max_signatures: usize,
    max_signature_bytes: usize,
}

impl Default for GeminiShadowStore {
    fn default() -> Self {
        Self::with_limits_inner(
            MAX_GEMINI_SHADOW_SESSIONS,
            MAX_GEMINI_SHADOW_TURNS_PER_SESSION,
            MAX_CACHED_SIGNATURES,
            MAX_CACHED_SIGNATURE_BYTES,
        )
    }
}

impl GeminiShadowStore {
    #[cfg(test)]
    fn with_limits(
        max_sessions: usize,
        max_turns_per_session: usize,
        max_signatures: usize,
        max_signature_bytes: usize,
    ) -> Self {
        Self::with_limits_inner(
            max_sessions,
            max_turns_per_session,
            max_signatures,
            max_signature_bytes,
        )
    }

    fn with_limits_inner(
        max_sessions: usize,
        max_turns_per_session: usize,
        max_signatures: usize,
        max_signature_bytes: usize,
    ) -> Self {
        Self {
            inner: Mutex::new(GeminiShadowInner::default()),
            max_sessions: max_sessions.max(1),
            max_turns_per_session: max_turns_per_session.max(1),
            max_signatures: max_signatures.max(1),
            max_signature_bytes: max_signature_bytes.max(1),
        }
    }

    pub(super) fn record_response(&self, key: GeminiShadowSessionKey, response: &Value) -> usize {
        let turns = response
            .get("candidates")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|candidate| candidate.get("content"))
            .filter_map(gemini_shadow_turn_from_content)
            .collect::<Vec<_>>();
        if turns.is_empty() {
            return 0;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        touch_session_order(&mut inner.session_order, &key);
        let changed = turns.len();
        for turn in &turns {
            Self::cache_signatures(
                &mut inner,
                &key,
                &turn.function_calls,
                self.max_signatures,
                self.max_signature_bytes,
            );
        }
        let session = inner.sessions.entry(key).or_default();
        for turn in turns {
            session.push_back(turn);
            while session.len() > self.max_turns_per_session {
                session.pop_front();
            }
        }
        prune_sessions(&mut inner, self.max_sessions);
        changed
    }

    pub(super) fn enrich_request(&self, key: &GeminiShadowSessionKey, body: &mut Value) -> usize {
        let Some(contents) = body.get_mut("contents").and_then(Value::as_array_mut) else {
            return 0;
        };
        if request_needs_function_call_replay(contents) {
            let (requested_ids, requested_names) = function_response_keys(contents);
            let Some(turn) = self.latest_matching_turn(key, &requested_ids, &requested_names)
            else {
                return 0;
            };
            let insert_index = contents
                .iter()
                .position(content_has_function_response)
                .unwrap_or(contents.len());
            contents.insert(insert_index, turn.assistant_content);
            return 1;
        }
        // Long tool histories: when model functionCall parts are present but lost
        // their thoughtSignature on replay, backfill signatures from the retained
        // signature cache or recorded turns (cc-switch 8162adb3).
        self.backfill_missing_function_call_signatures(key, contents)
    }

    fn backfill_missing_function_call_signatures(
        &self,
        key: &GeminiShadowSessionKey,
        contents: &mut [Value],
    ) -> usize {
        if !contents
            .iter()
            .any(content_needs_function_call_signature)
        {
            return 0;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let mut sig_by_call_key: HashMap<(String, String), String> = HashMap::new();
        // Track unambiguous tool-name fallback: `Some(sig)` if every signed call
        // for `name` in this session carried the same signature, `None` if ambiguous.
        let mut sig_by_name: HashMap<String, Option<String>> = HashMap::new();
        if let Some(turns) = inner.sessions.get(key) {
            for turn in turns {
                if let Some(parts) = turn
                    .assistant_content
                    .get("parts")
                    .and_then(Value::as_array)
                {
                    for part in parts {
                        let Some(sig) = part_signature(part) else {
                            continue;
                        };
                        if let Some(fc) = part.get("functionCall") {
                            if let Some(name) = fc
                                .get("name")
                                .and_then(Value::as_str)
                                .filter(|name| !name.is_empty())
                            {
                                let args = fc
                                    .get("args")
                                    .map(canonical_json_key)
                                    .unwrap_or_default();
                                sig_by_call_key.insert((name.to_string(), args), sig.to_string());
                                sig_by_name
                                    .entry(name.to_string())
                                    .and_modify(|existing| {
                                        if existing.as_deref() != Some(sig) {
                                            *existing = None;
                                        }
                                    })
                                    .or_insert_with(|| Some(sig.to_string()));
                            }
                        }
                    }
                }
            }
        }

        let mut restored = 0;
        for content in contents.iter_mut() {
            if !content_needs_function_call_signature(content) {
                continue;
            }
            let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) else {
                continue;
            };
            let Some(first_fc_part) = parts.iter_mut().find(|part| {
                part.get("functionCall").is_some() && part_signature(part).is_none()
            }) else {
                continue;
            };
            let fc_id = first_fc_part
                .pointer("/functionCall/id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(ToString::to_string);
            let fc_name = first_fc_part
                .pointer("/functionCall/name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(ToString::to_string);
            let fc_args = first_fc_part
                .pointer("/functionCall/args")
                .map(canonical_json_key)
                .unwrap_or_default();

            // Prefer the bounded per-call-id signature cache so a recorded call
            // keeps its exact signature even after its full turn was evicted.
            let cached_signature = fc_id.as_ref().and_then(|id| {
                let signature_key = GeminiSignatureKey {
                    session: key.clone(),
                    tool_call_id: id.clone(),
                };
                inner.signatures.get(&signature_key).cloned()
            });
            let sig = cached_signature.or_else(|| {
                fc_name.as_ref().and_then(|name| {
                    sig_by_call_key
                        .get(&(name.clone(), fc_args.clone()))
                        .cloned()
                        .or_else(|| sig_by_name.get(name).and_then(|sig| sig.clone()))
                })
            });
            if let (Some(sig), Some(obj)) = (sig, first_fc_part.as_object_mut()) {
                if obj
                    .get("thought_signature")
                    .and_then(Value::as_str)
                    .is_some_and(is_placeholder_thought_signature)
                {
                    obj.remove("thought_signature");
                }
                obj.insert("thoughtSignature".to_string(), json!(sig));
                restored += 1;
            }
        }
        if restored > 0 {
            touch_session_order(&mut inner.session_order, key);
        }
        restored
    }

    fn latest_matching_turn(
        &self,
        key: &GeminiShadowSessionKey,
        requested_ids: &HashSet<String>,
        requested_names: &HashSet<String>,
    ) -> Option<GeminiShadowTurn> {
        let Ok(mut inner) = self.inner.lock() else {
            return None;
        };
        let turn = inner.sessions.get(key).and_then(|turns| {
            if !requested_ids.is_empty() {
                if let Some(turn) = turns.iter().rev().find(|turn| {
                    let turn_ids = turn.call_ids();
                    !turn_ids.is_empty()
                        && turn_ids.len() == requested_ids.len()
                        && turn_ids.iter().all(|id| requested_ids.contains(*id))
                }) {
                    return Some(turn.clone());
                }
            }
            if !requested_names.is_empty() {
                return turns
                    .iter()
                    .rev()
                    .find(|turn| {
                        requested_names
                            .iter()
                            .any(|name| turn.has_call_name(name))
                    })
                    .cloned();
            }
            if requested_ids.is_empty() {
                return turns.back().cloned();
            }
            None
        });
        if turn.is_some() {
            touch_session_order(&mut inner.session_order, key);
        }
        turn
    }

    fn signature_entry_size(key: &GeminiSignatureKey, signature: &str) -> usize {
        // Keys are stored in both the lookup map and the eviction queue.
        2 * (key.session.provider_id.len()
            + key.session.session_id.len()
            + key.tool_call_id.len())
            + signature.len()
    }

    fn remove_signature(inner: &mut GeminiShadowInner, key: &GeminiSignatureKey) {
        if let Some(signature) = inner.signatures.remove(key) {
            inner.signature_bytes = inner
                .signature_bytes
                .saturating_sub(Self::signature_entry_size(key, &signature));
        }
    }

    fn cache_signatures(
        inner: &mut GeminiShadowInner,
        session: &GeminiShadowSessionKey,
        calls: &[GeminiShadowCall],
        max_count: usize,
        max_bytes: usize,
    ) {
        for call in calls {
            let Some(id) = call.id.as_deref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let Some(signature) = call
                .signature
                .as_deref()
                .filter(|signature| {
                    !signature.is_empty() && !is_placeholder_thought_signature(signature)
                })
            else {
                continue;
            };
            let key = GeminiSignatureKey {
                session: session.clone(),
                tool_call_id: id.to_string(),
            };
            if inner.signatures.contains_key(&key) {
                Self::remove_signature(inner, &key);
                inner.signature_order.retain(|cached| cached != &key);
            }
            let entry_size = Self::signature_entry_size(&key, signature);
            if entry_size > max_bytes {
                continue;
            }
            inner.signature_bytes += entry_size;
            inner.signatures.insert(key.clone(), signature.to_string());
            inner.signature_order.push_back(key);
            while inner.signatures.len() > max_count || inner.signature_bytes > max_bytes {
                let Some(oldest) = inner.signature_order.pop_front() else {
                    break;
                };
                Self::remove_signature(inner, &oldest);
            }
        }
    }
}

pub(crate) fn record_gemini_sse_stream(
    inner: Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>,
    store: Arc<GeminiShadowStore>,
    key: GeminiShadowSessionKey,
) -> Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>> {
    struct State {
        inner: Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>,
        store: Arc<GeminiShadowStore>,
        key: GeminiShadowSessionKey,
        buffer: Vec<u8>,
        recording_enabled: bool,
        accumulator: GeminiShadowStreamAccumulator,
    }

    impl State {
        fn finish_recording(&mut self) {
            if !self.recording_enabled {
                return;
            }
            self.recording_enabled = false;
            if let Some(response) = std::mem::take(&mut self.accumulator).into_response() {
                self.store.record_response(self.key.clone(), &response);
            }
        }
    }

    Box::pin(stream::unfold(
        State {
            inner,
            store,
            key,
            buffer: Vec::new(),
            recording_enabled: true,
            accumulator: GeminiShadowStreamAccumulator::default(),
        },
        |mut state| async move {
            let Some(item) = state.inner.next().await else {
                state.finish_recording();
                return None;
            };
            if let Ok(bytes) = &item {
                if state.recording_enabled {
                    if !append_side_store_sse_bytes(&mut state.buffer, bytes) {
                        state.recording_enabled = false;
                        state.buffer.clear();
                        state.accumulator = GeminiShadowStreamAccumulator::default();
                    } else {
                        while let Some(block) = take_sse_block(&mut state.buffer) {
                            state.accumulator.push_block(&block);
                        }
                    }
                }
            }
            Some((item, state))
        },
    ))
}

/// Accumulates Gemini SSE chunks into one merged response so a stream records
/// a single complete turn at end-of-stream instead of one turn per frame.
#[derive(Debug, Default)]
struct GeminiShadowStreamAccumulator {
    candidates: HashMap<i64, GeminiShadowCandidateAccumulator>,
}

#[derive(Debug, Default)]
struct GeminiShadowCandidateAccumulator {
    parts: Vec<Value>,
}

impl GeminiShadowStreamAccumulator {
    fn push_block(&mut self, block: &[u8]) {
        let Some(value) = parse_gemini_sse_block(block) else {
            return;
        };
        self.push_value(&value);
    }

    fn push_value(&mut self, value: &Value) {
        if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
            for candidate in candidates {
                let index = candidate
                    .get("index")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let Some(parts) = candidate
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                let entry = self.candidates.entry(index).or_default();
                for part in parts {
                    entry.merge_part(part);
                }
            }
            return;
        }
        if let Some(response) = value.get("response").filter(|value| value.is_object()) {
            self.push_value(response);
        }
    }

    fn into_response(self) -> Option<Value> {
        if self
            .candidates
            .values()
            .all(|candidate| candidate.parts.is_empty())
        {
            return None;
        }
        let mut candidates = self.candidates.into_iter().collect::<Vec<_>>();
        candidates.sort_by_key(|(index, _)| *index);
        let candidates = candidates
            .into_iter()
            .map(|(index, candidate)| {
                json!({
                    "index": index,
                    "content": {
                        "role": "model",
                        "parts": candidate.parts
                    }
                })
            })
            .collect::<Vec<_>>();
        Some(json!({ "candidates": candidates }))
    }
}

impl GeminiShadowCandidateAccumulator {
    fn merge_part(&mut self, incoming: &Value) {
        if incoming.get("functionCall").is_some() {
            merge_function_call_part(&mut self.parts, incoming);
            return;
        }
        if let Some(text) = incoming.get("text").and_then(Value::as_str) {
            let thought = incoming
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(existing) = self.parts.iter_mut().rev().find(|part| {
                part.get("text").is_some()
                    && part
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        == thought
            }) {
                merge_text_part(existing, incoming, text);
                return;
            }
            self.parts.push(incoming.clone());
            return;
        }
        // Preserve signed/unknown parts; skip exact repeats from cumulative frames.
        if !self.parts.iter().any(|existing| existing == incoming) {
            self.parts.push(incoming.clone());
        }
    }
}

fn merge_text_part(existing: &mut Value, incoming: &Value, incoming_text: &str) {
    let Some(existing_obj) = existing.as_object_mut() else {
        return;
    };
    let current = existing_obj
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("");
    let merged = if incoming_text.len() > current.len() && incoming_text.starts_with(current) {
        incoming_text.to_string()
    } else {
        format!("{current}{incoming_text}")
    };
    existing_obj.insert("text".to_string(), Value::String(merged));
    if incoming.get("thought").and_then(Value::as_bool) == Some(true) {
        existing_obj.insert("thought".to_string(), Value::Bool(true));
    }
    for key in ["thoughtSignature", "thought_signature"] {
        if let Some(signature) = incoming
            .get(key)
            .and_then(Value::as_str)
            .filter(|signature| {
                !signature.is_empty() && !is_placeholder_thought_signature(signature)
            })
        {
            existing_obj.insert(key.to_string(), Value::String(signature.to_string()));
        }
    }
}

fn merge_function_call_part(parts: &mut Vec<Value>, incoming: &Value) {
    let incoming_id = incoming
        .pointer("/functionCall/id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let existing = incoming_id.and_then(|id| {
        parts.iter_mut().find(|part| {
            part.pointer("/functionCall/id").and_then(Value::as_str) == Some(id)
        })
    });
    if let Some(existing) = existing {
        if let (Some(target), Some(source)) = (
            existing
                .get_mut("functionCall")
                .and_then(Value::as_object_mut),
            incoming.get("functionCall").and_then(Value::as_object),
        ) {
            for (key, value) in source {
                if key == "args" {
                    if let (Some(target_args), Some(source_args)) = (
                        target.get_mut("args").and_then(Value::as_object_mut),
                        value.as_object(),
                    ) {
                        target_args.extend(source_args.clone());
                        continue;
                    }
                }
                target.insert(key.clone(), value.clone());
            }
        }
        if let (Some(target), Some(source)) = (existing.as_object_mut(), incoming.as_object()) {
            for (key, value) in source
                .iter()
                .filter(|(key, _)| key.as_str() != "functionCall")
            {
                if matches!(key.as_str(), "thoughtSignature" | "thought_signature") {
                    if value
                        .as_str()
                        .is_some_and(is_placeholder_thought_signature)
                    {
                        continue;
                    }
                    if value.as_str().is_some_and(str::is_empty) && target.contains_key(key) {
                        continue;
                    }
                }
                target.insert(key.clone(), value.clone());
            }
        }
        return;
    }
    // Cumulative snapshots may repeat the exact same signed anonymous call.
    if incoming_id.is_none() && part_signature(incoming).is_some() {
        if parts.iter().any(|existing| existing == incoming) {
            return;
        }
    }
    parts.push(incoming.clone());
}

fn parse_gemini_sse_block(block: &[u8]) -> Option<Value> {
    let block = std::str::from_utf8(block).ok()?;
    let mut data_parts = Vec::new();
    for line in crate::coding::proxy_gateway::transformer::split_sse_lines(block) {
        let Some((field, value)) = line.split_once(':') else {
            continue;
        };
        if field == "data" {
            data_parts.push(value.trim_start().to_string());
        }
    }
    let data = data_parts.join("\n");
    if data.trim().is_empty() || data.trim() == "[DONE]" {
        return None;
    }
    serde_json::from_str::<Value>(&data).ok()
}

#[allow(dead_code)]
fn inspect_gemini_sse_block(
    block: &[u8],
    store: &GeminiShadowStore,
    key: &GeminiShadowSessionKey,
) {
    let mut accumulator = GeminiShadowStreamAccumulator::default();
    accumulator.push_block(block);
    if let Some(response) = accumulator.into_response() {
        store.record_response(key.clone(), &response);
    }
}

fn gemini_shadow_turn_from_content(content: &Value) -> Option<GeminiShadowTurn> {
    let parts = content.get("parts").and_then(Value::as_array)?;
    let has_part_signature = parts.iter().any(|part| part_signature(part).is_some());
    let function_calls = parts
        .iter()
        .filter_map(|part| {
            let function_call = part.get("functionCall")?;
            let id = function_call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(ToString::to_string);
            let name = function_call
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let signature = part_signature(part).map(ToString::to_string);
            if id.is_none() && name.is_empty() && signature.is_none() {
                return None;
            }
            Some(GeminiShadowCall {
                id,
                name,
                signature,
            })
        })
        .collect::<Vec<_>>();
    if function_calls.is_empty() && !has_part_signature {
        return None;
    }
    Some(GeminiShadowTurn {
        assistant_content: normalize_assistant_content(content),
        function_calls,
    })
}

fn normalize_assistant_content(content: &Value) -> Value {
    let mut content = content.clone();
    if content.get("role").and_then(Value::as_str).is_none() {
        if let Some(object) = content.as_object_mut() {
            object.insert("role".to_string(), json!("model"));
        }
    }
    content
}

fn request_needs_function_call_replay(contents: &[Value]) -> bool {
    let has_function_response = contents.iter().any(content_has_function_response);
    let has_function_call = contents.iter().any(content_has_function_call);
    has_function_response && !has_function_call
}

fn function_response_keys(contents: &[Value]) -> (HashSet<String>, HashSet<String>) {
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for content in contents {
        let Some(parts) = content.get("parts").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            if let Some(response) = part.get("functionResponse") {
                if let Some(id) = response
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    ids.insert(id.to_string());
                }
                if let Some(name) = response
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                {
                    names.insert(name.to_string());
                }
            }
            if let Some(tool_call) = part.get("tool_call") {
                if let Some(id) = tool_call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                {
                    ids.insert(id.to_string());
                }
                if let Some(name) = tool_call
                    .get("name")
                    .or_else(|| tool_call.pointer("/function/name"))
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                {
                    names.insert(name.to_string());
                }
            }
        }
    }
    (ids, names)
}

fn content_needs_function_call_signature(content: &Value) -> bool {
    let Some(parts) = content.get("parts").and_then(Value::as_array) else {
        return false;
    };
    let has_fc = parts.iter().any(|part| part.get("functionCall").is_some());
    let has_signed_fc = parts
        .iter()
        .any(|part| part.get("functionCall").is_some() && part_signature(part).is_some());
    has_fc && !has_signed_fc
}

fn content_has_function_call(content: &Value) -> bool {
    content
        .get("parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|part| part.get("functionCall").is_some())
}

fn content_has_function_response(content: &Value) -> bool {
    content
        .get("parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|part| part.get("functionResponse").is_some())
}

fn is_placeholder_thought_signature(signature: &str) -> bool {
    signature == GEMINI_SKIP_THOUGHT_SIGNATURE || signature == DEFAULT_GEMINI_THOUGHT_SIGNATURE
}

fn part_signature(part: &Value) -> Option<&str> {
    ["thoughtSignature", "thought_signature"]
        .into_iter()
        .filter_map(|key| part.get(key).and_then(Value::as_str))
        .find(|value| !value.is_empty() && !is_placeholder_thought_signature(value))
}

fn canonical_json_key(value: &Value) -> String {
    fn write_canonical(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                out.push('{');
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|(a, _), (b, _)| a.cmp(b));
                for (index, (k, v)) in entries.into_iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).unwrap_or_default());
                    out.push(':');
                    write_canonical(v, out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_canonical(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn touch_session_order(order: &mut VecDeque<GeminiShadowSessionKey>, key: &GeminiShadowSessionKey) {
    if let Some(index) = order.iter().position(|existing| existing == key) {
        order.remove(index);
    }
    order.push_back(key.clone());
}

fn prune_sessions(inner: &mut GeminiShadowInner, max_sessions: usize) {
    while inner.sessions.len() > max_sessions {
        let Some(key) = inner.session_order.pop_front() else {
            break;
        };
        inner.sessions.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_latest_signed_function_call_before_function_response() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-a", "session-a");
        store.record_response(
            key.clone(),
            &json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {"name": "read_file", "args": {"path": "README.md"}},
                            "thoughtSignature": "sig-1"
                        }]
                    }
                }]
            }),
        );

        let mut request = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "read_file",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });

        assert_eq!(store.enrich_request(&key, &mut request), 1);
        let contents = request["contents"].as_array().unwrap();
        assert_eq!(contents[0]["role"], "model");
        assert_eq!(contents[0]["parts"][0]["thoughtSignature"], "sig-1");
        assert_eq!(
            contents[1]["parts"][0]["functionResponse"]["name"],
            "read_file"
        );
    }

    #[tokio::test]
    async fn records_signed_function_call_from_sse_stream_for_later_replay() {
        let store = Arc::new(GeminiShadowStore::default());
        let key = GeminiShadowSessionKey::new("provider-a", "session-stream");
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"lookup\",\"args\":{\"query\":\"rust\"}},\"thoughtSignature\":\"sig-stream\"}]}}]}\n\n",
            "data: {\"usageMetadata\":{\"totalTokenCount\":8}}\n\n"
        );
        let inner = Box::pin(stream::iter(vec![Ok(sse.as_bytes().to_vec())]));
        let mut wrapped = record_gemini_sse_stream(inner, store.clone(), key.clone());

        let mut forwarded = Vec::new();
        while let Some(chunk) = wrapped.next().await {
            forwarded.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(forwarded, sse.as_bytes());

        let mut request = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "lookup",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });

        assert_eq!(store.enrich_request(&key, &mut request), 1);
        let contents = request["contents"].as_array().unwrap();
        assert_eq!(contents[0]["role"], "model");
        assert_eq!(contents[0]["parts"][0]["thoughtSignature"], "sig-stream");
        assert_eq!(contents[0]["parts"][0]["functionCall"]["name"], "lookup");
        assert_eq!(
            contents[1]["parts"][0]["functionResponse"]["name"],
            "lookup"
        );
    }

    #[test]
    fn takes_physically_earliest_sse_delimiter() {
        let mut buffer = b"data: first\r\n\r\ndata: second\n\n".to_vec();

        assert_eq!(
            take_sse_block(&mut buffer).as_deref(),
            Some(b"data: first".as_slice())
        );
        assert_eq!(
            take_sse_block(&mut buffer).as_deref(),
            Some(b"data: second".as_slice())
        );
    }

    #[tokio::test]
    async fn records_bare_cr_sse_stream_with_double_cr_delimiters() {
        let store = Arc::new(GeminiShadowStore::default());
        let key = GeminiShadowSessionKey::new("provider-cr", "session-cr");
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"name\":\"lookup\",\"args\":{\"query\":\"rust\"}},\"thoughtSignature\":\"sig-cr\"}]}}]}\r\r",
            "data: {\"usageMetadata\":{\"totalTokenCount\":8}}\r\r"
        );
        let split = sse.find("\r\r").expect("delimiter") + 1;
        let inner = Box::pin(stream::iter(vec![
            Ok(sse.as_bytes()[..split].to_vec()),
            Ok(sse.as_bytes()[split..].to_vec()),
        ]));
        let mut wrapped = record_gemini_sse_stream(inner, store.clone(), key.clone());
        let mut forwarded = Vec::new();
        while let Some(chunk) = wrapped.next().await {
            forwarded.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(forwarded, sse.as_bytes());

        let mut request = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "lookup",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut request), 1);
        let contents = request["contents"].as_array().unwrap();
        assert_eq!(contents[0]["parts"][0]["thoughtSignature"], "sig-cr");
        assert_eq!(contents[0]["parts"][0]["functionCall"]["name"], "lookup");
    }

    #[test]
    fn backfills_missing_thought_signatures_in_long_tool_history() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-g", "session-long");
        store.record_response(
            key.clone(),
            &json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [{
                            "functionCall": {"name": "read_file", "args": {"path": "src/lib.rs"}},
                            "thoughtSignature": "sig-lib"
                        }]
                    }
                }]
            }),
        );

        let mut request = json!({
            "contents": [
                {"role": "user", "parts": [{"text": "inspect lib"}]},
                {
                    "role": "model",
                    "parts": [{
                        "functionCall": {"name": "read_file", "args": {"path": "src/lib.rs"}}
                    }]
                },
                {
                    "role": "user",
                    "parts": [{
                        "functionResponse": {"name": "read_file", "response": {"content": "ok"}}
                    }]
                }
            ]
        });

        assert_eq!(store.enrich_request(&key, &mut request), 1);
        assert_eq!(
            request["contents"][1]["parts"][0]["thoughtSignature"],
            "sig-lib"
        );
    }

    fn response_with_calls(calls: &[(&str, &str, Value, &str)]) -> Value {
        let parts = calls
            .iter()
            .map(|(id, name, args, signature)| {
                json!({
                    "functionCall": {"id": id, "name": name, "args": args},
                    "thoughtSignature": signature
                })
            })
            .collect::<Vec<_>>();
        json!({
            "candidates": [{
                "content": {"role": "model", "parts": parts}
            }]
        })
    }

    fn recorded_turns(
        store: &GeminiShadowStore,
        key: &GeminiShadowSessionKey,
    ) -> Vec<GeminiShadowTurn> {
        let inner = store.inner.lock().unwrap();
        inner
            .sessions
            .get(key)
            .map(|turns| turns.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[test]
    fn signature_cache_survives_turn_eviction_and_stays_session_scoped() {
        let store = GeminiShadowStore::with_limits(8, 1, 8, 1024);
        let key = GeminiShadowSessionKey::new("provider-a", "session-a");
        store.record_response(
            key.clone(),
            &response_with_calls(&[(
                "call_1",
                "read_file",
                json!({"path": "README.md"}),
                "sig-cache",
            )]),
        );
        // Evict the full turn while the bounded signature cache keeps call_1.
        store.record_response(
            key.clone(),
            &response_with_calls(&[("call_2", "read_file", json!({"path": "other"}), "sig-2")]),
        );
        assert_eq!(recorded_turns(&store, &key).len(), 1);

        let mut request = json!({
            "contents": [{
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "call_1",
                        "name": "renamed_tool",
                        "args": {"unrelated": true}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut request), 1);
        assert_eq!(
            request["contents"][0]["parts"][0]["thoughtSignature"],
            "sig-cache"
        );

        let other_session = GeminiShadowSessionKey::new("provider-a", "session-b");
        let mut other_request = json!({
            "contents": [{
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "call_1",
                        "name": "read_file",
                        "args": {"path": "README.md"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&other_session, &mut other_request), 0);
        assert!(other_request["contents"][0]["parts"][0]
            .get("thoughtSignature")
            .is_none());
    }

    #[test]
    fn signature_cache_enforces_count_and_byte_budget_and_updates_existing_ids() {
        let store = GeminiShadowStore::with_limits(8, 8, 8, 128);
        let key = GeminiShadowSessionKey::new("p", "s");
        let large_a = "x".repeat(80);
        let large_b = "y".repeat(80);
        store.record_response(
            key.clone(),
            &response_with_calls(&[
                ("first", "Glob", json!({}), large_a.as_str()),
                ("second", "Glob", json!({}), large_b.as_str()),
            ]),
        );
        {
            let inner = store.inner.lock().unwrap();
            // "first" entry is evicted when "second" pushes the cache over 128 bytes.
            let first_key = GeminiSignatureKey {
                session: key.clone(),
                tool_call_id: "first".to_string(),
            };
            let second_key = GeminiSignatureKey {
                session: key.clone(),
                tool_call_id: "second".to_string(),
            };
            assert!(!inner.signatures.contains_key(&first_key));
            assert_eq!(
                inner.signatures.get(&second_key).map(String::as_str),
                Some(large_b.as_str())
            );
            assert_eq!(inner.signature_bytes, 2 * (1 + 1 + 6) + 80);
        }

        // Updating an existing key must release the old bytes before charging the new ones.
        store.record_response(
            key.clone(),
            &response_with_calls(&[("second", "Glob", json!({}), "tiny")]),
        );
        {
            let inner = store.inner.lock().unwrap();
            let second_key = GeminiSignatureKey {
                session: key.clone(),
                tool_call_id: "second".to_string(),
            };
            assert_eq!(
                inner.signatures.get(&second_key).map(String::as_str),
                Some("tiny")
            );
            assert_eq!(inner.signature_bytes, 2 * (1 + 1 + 6) + 4);
        }
        let another_large = "z".repeat(80);
        store.record_response(
            key.clone(),
            &response_with_calls(&[("third", "Glob", json!({}), another_large.as_str())]),
        );
        // Oversize single entry is skipped without evicting retained signatures.
        let oversize = "o".repeat(200);
        store.record_response(
            key.clone(),
            &response_with_calls(&[("oversize", "Glob", json!({}), oversize.as_str())]),
        );
        {
            let inner = store.inner.lock().unwrap();
            let second_key = GeminiSignatureKey {
                session: key.clone(),
                tool_call_id: "second".to_string(),
            };
            let third_key = GeminiSignatureKey {
                session: key.clone(),
                tool_call_id: "third".to_string(),
            };
            let oversize_key = GeminiSignatureKey {
                session: key.clone(),
                tool_call_id: "oversize".to_string(),
            };
            assert_eq!(
                inner.signatures.get(&second_key).map(String::as_str),
                Some("tiny")
            );
            assert_eq!(
                inner.signatures.get(&third_key).map(String::as_str),
                Some(another_large.as_str())
            );
            assert!(!inner.signatures.contains_key(&oversize_key));
            assert_eq!(
                inner.signature_bytes,
                (2 * (1 + 1 + 6) + 4) + (2 * (1 + 1 + 5) + 80)
            );
        }
    }

    #[test]
    fn backfill_prefers_signature_cache_over_turn_maps() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("p", "s");
        store.record_response(
            key.clone(),
            &response_with_calls(&[(
                "cached-id",
                "read_file",
                json!({"path": "src/lib.rs"}),
                "cache-sig",
            )]),
        );
        // A later turn with the same (name, args) but no call id updates the
        // turn-derived fallback map; the id-indexed cache must still win.
        let unsigned = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [{
                        "functionCall": {"name": "read_file", "args": {"path": "src/lib.rs"}},
                        "thoughtSignature": "turn-sig"
                    }]
                }
            }]
        });
        store.record_response(key.clone(), &unsigned);

        let mut request = json!({
            "contents": [{
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "cached-id",
                        "name": "read_file",
                        "args": {"path": "src/lib.rs"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut request), 1);
        assert_eq!(
            request["contents"][0]["parts"][0]["thoughtSignature"],
            "cache-sig"
        );
    }

    #[test]
    fn replay_matches_by_id_set_before_falling_back_to_names() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-g", "session-match");
        store.record_response(
            key.clone(),
            &response_with_calls(&[("call-a", "read_file", json!({"path": "a"}), "sig-a")]),
        );
        store.record_response(
            key.clone(),
            &response_with_calls(&[("call-b", "other_tool", json!({}), "sig-b")]),
        );
        store.record_response(
            key.clone(),
            &response_with_calls(&[("call-c", "read_file", json!({"path": "c"}), "sig-c")]),
        );

        // The requested id set matches call-a even though the name points at turn-b.
        let mut by_id = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "call-a",
                        "name": "other_tool",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut by_id), 1);
        assert_eq!(
            by_id["contents"][0]["parts"][0]["functionCall"]["id"],
            "call-a"
        );
        assert_eq!(by_id["contents"][0]["parts"][0]["thoughtSignature"], "sig-a");

        // id match wins over a name match on a newer turn.
        let mut newer_name = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "call-b",
                        "name": "read_file",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut newer_name), 1);
        assert_eq!(
            newer_name["contents"][0]["parts"][0]["functionCall"]["id"],
            "call-b"
        );
        assert_eq!(
            newer_name["contents"][0]["parts"][0]["thoughtSignature"],
            "sig-b"
        );

        // No requested ids -> name fallback picks the latest turn with that name.
        let mut by_name = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "name": "read_file",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut by_name), 1);
        assert_eq!(
            by_name["contents"][0]["parts"][0]["functionCall"]["id"],
            "call-c"
        );
        assert_eq!(
            by_name["contents"][0]["parts"][0]["thoughtSignature"],
            "sig-c"
        );

        // Unknown id falls back to the requested name set.
        let mut fallback = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {
                        "id": "missing-id",
                        "name": "other_tool",
                        "response": {"content": "ok"}
                    }
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut fallback), 1);
        assert_eq!(
            fallback["contents"][0]["parts"][0]["functionCall"]["id"],
            "call-b"
        );
        assert_eq!(
            fallback["contents"][0]["parts"][0]["thoughtSignature"],
            "sig-b"
        );
    }

    #[test]
    fn replay_matches_complete_parallel_id_set() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-g", "session-parallel");
        let response = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        {
                            "functionCall": {"id": "p1", "name": "read_file", "args": {"path": "1"}},
                            "thoughtSignature": "sig-parallel"
                        },
                        {
                            "functionCall": {"id": "p2", "name": "read_file", "args": {"path": "2"}}
                        }
                    ]
                }
            }]
        });
        store.record_response(key.clone(), &response);

        let mut request = json!({
            "contents": [{
                "role": "user",
                "parts": [
                    {"functionResponse": {"id": "p1", "name": "read_file", "response": {}}},
                    {"functionResponse": {"id": "p2", "name": "read_file", "response": {}}}
                ]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut request), 1);
        let parts = request["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionCall"]["id"], "p1");
        assert_eq!(parts[0]["thoughtSignature"], "sig-parallel");
    }

    #[test]
    fn turn_with_signature_only_on_thought_part_replays_by_name_and_id() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-g", "session-thought");
        store.record_response(
            key.clone(),
            &json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [
                            {"thought": true, "text": "plan", "thoughtSignature": "sig-thought"},
                            {"functionCall": {"id": "call-t", "name": "lookup", "args": {"q": "x"}}}
                        ]
                    }
                }]
            }),
        );
        assert_eq!(recorded_turns(&store, &key).len(), 1);

        for function_response in [
            json!({"id": "call-t", "name": "lookup", "response": {"ok": true}}),
            json!({"name": "lookup", "response": {"ok": true}}),
        ] {
            let mut request = json!({
                "contents": [{
                    "role": "user",
                    "parts": [{"functionResponse": function_response}]
                }]
            });
            assert_eq!(store.enrich_request(&key, &mut request), 1);
            let model = &request["contents"][0];
            assert_eq!(model["role"], "model");
            assert_eq!(model["parts"][0]["thoughtSignature"], "sig-thought");
            assert_eq!(model["parts"][1]["functionCall"]["name"], "lookup");
        }
    }

    #[tokio::test]
    async fn sse_stream_merges_cumulative_snapshots_into_one_turn() {
        let store = Arc::new(GeminiShadowStore::default());
        let key = GeminiShadowSessionKey::new("provider-g", "session-cumulative");
        let mut sse = String::new();
        for step in 0..300 {
            let chunk = json!({
                "candidates": [{
                    "content": {
                        "role": "model",
                        "parts": [
                            {
                                "thought": true,
                                "text": "reasoning",
                                "thoughtSignature": "sig-stream"
                            },
                            {
                                "functionCall": {
                                    "id": "call_stream",
                                    "name": "lookup",
                                    "args": {"query": "rust", "step": step}
                                }
                            }
                        ]
                    }
                }]
            });
            sse.push_str(&format!("data: {}\n\n", chunk));
        }
        sse.push_str("data: {\"usageMetadata\":{\"totalTokenCount\":8}}\n\n");
        let inner = Box::pin(stream::iter(vec![Ok(sse.as_bytes().to_vec())]));
        let mut wrapped = record_gemini_sse_stream(inner, store.clone(), key.clone());
        let mut forwarded = Vec::new();
        while let Some(chunk) = wrapped.next().await {
            forwarded.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(forwarded, sse.as_bytes());

        let turns = recorded_turns(&store, &key);
        assert_eq!(turns.len(), 1, "the whole stream must record one turn");
        let parts = turns[0].assistant_content["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["thoughtSignature"], "sig-stream");
        assert_eq!(parts[1]["functionCall"]["args"]["step"], 299);

        let mut request = json!({
            "contents": [{
                "role": "user",
                "parts": [{
                    "functionResponse": {"id": "call_stream", "name": "lookup", "response": {}}
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut request), 1);
        assert_eq!(
            request["contents"][0]["parts"][0]["thoughtSignature"],
            "sig-stream"
        );
        assert_eq!(
            request["contents"][0]["parts"][1]["functionCall"]["name"],
            "lookup"
        );
    }

    #[test]
    fn backfill_replaces_placeholder_thought_signature_with_recorded_real_signature() {
        for placeholder in [
            GEMINI_SKIP_THOUGHT_SIGNATURE,
            DEFAULT_GEMINI_THOUGHT_SIGNATURE,
        ] {
            let store = GeminiShadowStore::default();
            let key = GeminiShadowSessionKey::new("provider-g", "session-placeholder");
            store.record_response(
                key.clone(),
                &json!({
                    "candidates": [{
                        "content": {
                            "role": "model",
                            "parts": [{
                                "functionCall": {
                                    "id": "call_1",
                                    "name": "read_file",
                                    "args": {"path": "src/lib.rs"}
                                },
                                "thoughtSignature": "real_sig_abc"
                            }]
                        }
                    }]
                }),
            );

            let mut request = json!({
                "contents": [{
                    "role": "model",
                    "parts": [{
                        "functionCall": {
                            "id": "call_1",
                            "name": "read_file",
                            "args": {"path": "src/lib.rs"}
                        },
                        "thoughtSignature": placeholder
                    }]
                }]
            });
            assert_eq!(store.enrich_request(&key, &mut request), 1, "{placeholder}");
            assert_eq!(
                request["contents"][0]["parts"][0]["thoughtSignature"],
                "real_sig_abc",
                "{placeholder}"
            );
        }
    }

    #[test]
    fn backfill_never_overwrites_an_existing_real_signature() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-g", "session-real");
        store.record_response(
            key.clone(),
            &response_with_calls(&[(
                "call_1",
                "read_file",
                json!({"path": "src/lib.rs"}),
                "recorded_sig",
            )]),
        );

        let mut request = json!({
            "contents": [{
                "role": "model",
                "parts": [{
                    "functionCall": {
                        "id": "call_1",
                        "name": "read_file",
                        "args": {"path": "src/lib.rs"}
                    },
                    "thoughtSignature": "existing_real_sig"
                }]
            }]
        });
        assert_eq!(store.enrich_request(&key, &mut request), 0);
        assert_eq!(
            request["contents"][0]["parts"][0]["thoughtSignature"],
            "existing_real_sig"
        );
    }

    #[tokio::test]
    async fn placeholder_thought_signature_is_not_cached_from_json_or_sse() {
        let store = GeminiShadowStore::default();
        let key = GeminiShadowSessionKey::new("provider-g", "session-placeholder-cache");
        store.record_response(
            key.clone(),
            &response_with_calls(&[(
                "call_ph",
                "read_file",
                json!({}),
                GEMINI_SKIP_THOUGHT_SIGNATURE,
            )]),
        );
        assert!(
            store.inner.lock().unwrap().signatures.is_empty(),
            "a placeholder signature must not enter the JSON signature cache"
        );

        let stream_store = Arc::new(GeminiShadowStore::default());
        let stream_key = GeminiShadowSessionKey::new("provider-g", "session-placeholder-sse");
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"id\":\"call_stream_ph\",\"name\":\"lookup\",\"args\":{}},\"thoughtSignature\":\"skip_thought_signature_validator\"}]}}]}\n\n"
        );
        let inner = Box::pin(stream::iter(vec![Ok(sse.as_bytes().to_vec())]));
        let mut wrapped = record_gemini_sse_stream(inner, stream_store.clone(), stream_key);
        while let Some(chunk) = wrapped.next().await {
            chunk.expect("sse chunk");
        }
        assert!(
            stream_store.inner.lock().unwrap().signatures.is_empty(),
            "a placeholder signature must not enter the SSE signature cache"
        );
    }

    #[tokio::test]
    async fn sse_stream_preserves_repeated_prefix_text_tokens() {
        for chunks in [vec!["ha", "ha", "!"], vec!["ab", "a"]] {
            let store = Arc::new(GeminiShadowStore::default());
            let key = GeminiShadowSessionKey::new(
                "provider-g",
                format!("session-prefix-{}", chunks.concat()),
            );
            let mut sse = String::new();
            for text in chunks.iter().copied() {
                let chunk =
                    json!({"candidates":[{"content":{"role":"model","parts":[{"text":text}]}}]});
                sse.push_str(&format!("data: {chunk}\n\n"));
            }
            let call = json!({"candidates":[{"content":{"role":"model","parts":[{
                "functionCall":{"id":format!("call_{}", chunks.concat()),"name":"lookup","args":{}},
                "thoughtSignature":"sig-prefix"
            }]}}]});
            sse.push_str(&format!("data: {call}\n\n"));
            let inner = Box::pin(stream::iter(vec![Ok(sse.as_bytes().to_vec())]));
            let mut wrapped = record_gemini_sse_stream(inner, store.clone(), key.clone());
            while let Some(chunk) = wrapped.next().await {
                chunk.expect("sse chunk");
            }
            let turns = recorded_turns(&store, &key);
            assert_eq!(turns.len(), 1);
            assert_eq!(
                turns[0].assistant_content["parts"][0]["text"],
                chunks.concat()
            );
        }
    }

    #[tokio::test]
    async fn sse_stream_merges_delta_text_with_signed_function_call() {
        let store = Arc::new(GeminiShadowStore::default());
        let key = GeminiShadowSessionKey::new("provider-g", "session-delta");
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"Hel\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"lo\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"functionCall\":{\"id\":\"call_d\",\"name\":\"lookup\",\"args\":{\"q\":\"x\"}},\"thoughtSignature\":\"sig-d\"}]}}]}\n\n",
        );
        let inner = Box::pin(stream::iter(vec![Ok(sse.as_bytes().to_vec())]));
        let mut wrapped = record_gemini_sse_stream(inner, store.clone(), key.clone());
        while let Some(chunk) = wrapped.next().await {
            chunk.unwrap();
        }
        let turns = recorded_turns(&store, &key);
        assert_eq!(turns.len(), 1);
        let parts = turns[0].assistant_content["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], "Hello");
        assert_eq!(parts[1]["functionCall"]["id"], "call_d");
        assert_eq!(parts[1]["thoughtSignature"], "sig-d");
    }
}
