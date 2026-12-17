//! Grok Build native Responses compatibility.
//!
//! Strict Grok CLI clients deserialize `output_text.annotations`,
//! `function_call.arguments` and every Responses event's `sequence_number` as
//! required fields. Some compatible native Responses upstreams omit them
//! intermittently. These fixes only add fields that are missing; existing
//! values are never overwritten.

use super::codex_responses::{
    rewrite_sse_block_data_preserving_framing, take_sse_block_preserving_delimiter,
};
use super::super::http_io::DebugBodyStream;
use crate::coding::proxy_gateway::transformer::{
    append_utf8_safe, split_sse_lines, strip_sse_field, MAX_SSE_EVENT_BYTES,
};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::pin::Pin;

/// Add fields Grok CLI deserializes as required wherever an upstream omitted
/// them, anywhere in a response body or SSE event:
/// - `annotations: []` on `output_text` content parts;
/// - `arguments: ""` on `function_call` items and
///   `response.function_call_arguments.done` events.
pub(super) fn ensure_required_response_fields(value: &mut Value) -> bool {
    let mut changed = false;
    match value {
        Value::Array(items) => {
            for item in items {
                changed |= ensure_required_response_fields(item);
            }
        }
        Value::Object(object) => {
            match object.get("type").and_then(Value::as_str) {
                Some("output_text") => {
                    changed |= insert_if_missing(object, "annotations", json!([]))
                }
                Some("function_call" | "response.function_call_arguments.done") => {
                    changed |= insert_if_missing(object, "arguments", json!(""))
                }
                _ => {}
            }
            for child in object.values_mut() {
                changed |= ensure_required_response_fields(child);
            }
        }
        _ => {}
    }
    changed
}

fn insert_if_missing(object: &mut Map<String, Value>, key: &str, value: Value) -> bool {
    if object.contains_key(key) {
        return false;
    }
    object.insert(key.to_string(), value);
    true
}

/// Per-stream `sequence_number` filler. Existing numeric sequence numbers are
/// preserved and the counter advances past them so filled numbers stay
/// strictly increasing and never reuse an upstream-sent number.
#[derive(Default)]
pub(super) struct SequenceNumbers {
    next: u64,
}

impl SequenceNumbers {
    pub(super) fn ensure(&mut self, event: &mut Value) -> bool {
        let Some(object) = event.as_object_mut() else {
            return false;
        };
        if !object.get("type").is_some_and(Value::is_string) {
            return false;
        }
        match object.get("sequence_number") {
            Some(existing) => {
                if let Some(number) = existing.as_u64() {
                    self.next = self.next.max(number.saturating_add(1));
                }
                false
            }
            None => {
                object.insert("sequence_number".to_string(), json!(self.next));
                self.next = self.next.saturating_add(1);
                true
            }
        }
    }
}

/// Fill required fields in a non-streaming JSON Responses body. Returns the
/// (possibly rewritten) bytes and whether anything changed. Invalid JSON is
/// returned unchanged.
pub(in crate::coding::proxy_gateway::runtime) fn ensure_required_fields_in_json_body(body: Vec<u8>) -> (Vec<u8>, bool) {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return (body, false);
    };
    if !ensure_required_response_fields(&mut value) {
        return (body, false);
    }
    match serde_json::to_vec(&value) {
        Ok(serialized) => (serialized, true),
        Err(_) => (body, false),
    }
}

pub(in crate::coding::proxy_gateway::runtime) fn wrap_grok_responses_sse_stream(
    stream: DebugBodyStream,
) -> DebugBodyStream {
    wrap_grok_responses_sse_stream_with_limit(stream, MAX_SSE_EVENT_BYTES)
}

fn wrap_grok_responses_sse_stream_with_limit(
    stream: DebugBodyStream,
    max_event_bytes: usize,
) -> DebugBodyStream {
    struct State {
        inner: DebugBodyStream,
        sequence_numbers: SequenceNumbers,
        buffer: String,
        utf8_remainder: Vec<u8>,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    fn rewrite_block(
        block: &str,
        delimiter: &str,
        sequence_numbers: &mut SequenceNumbers,
    ) -> Vec<u8> {
        let unchanged = || format!("{block}{delimiter}").into_bytes();
        let data = split_sse_lines(block)
            .into_iter()
            .filter_map(|line| strip_sse_field(line, "data"))
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() || data.trim() == "[DONE]" {
            return unchanged();
        }
        let Ok(mut event) = serde_json::from_str::<Value>(&data) else {
            return unchanged();
        };
        let fields_changed = ensure_required_response_fields(&mut event);
        let sequence_changed = sequence_numbers.ensure(&mut event);
        if !fields_changed && !sequence_changed {
            return unchanged();
        }
        let Ok(data) = serde_json::to_string(&event) else {
            return unchanged();
        };
        rewrite_sse_block_data_preserving_framing(block, delimiter, &data)
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            sequence_numbers: SequenceNumbers::default(),
            buffer: String::new(),
            utf8_remainder: Vec::new(),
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
                            let rewritten = rewrite_block(
                                &block,
                                delimiter,
                                &mut state.sequence_numbers,
                            );
                            state.pending.push_back(Ok(rewritten));
                        }
                        if state
                            .buffer
                            .len()
                            .saturating_add(state.utf8_remainder.len())
                            > max_event_bytes
                        {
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
                                state.pending.push_back(Ok(tail.into_bytes()));
                            } else {
                                let rewritten = rewrite_block(
                                    &tail,
                                    "",
                                    &mut state.sequence_numbers,
                                );
                                state.pending.push_back(Ok(rewritten));
                            }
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

    #[test]
    fn adds_required_fields_recursively_without_overwriting() {
        let mut response = json!({
            "type": "response.completed",
            "response": {
                "output": [
                    {"type":"message","content":[{"type":"output_text","text":"hello"}]},
                    {"type":"output_text","text":"cited","annotations":[{"type":"url_citation"}]},
                    {"type":"function_call","id":"fc_1","name":"ls"},
                    {"type":"function_call","id":"fc_2","name":"ls","arguments":"{}"}
                ]
            }
        });
        assert!(ensure_required_response_fields(&mut response));
        assert_eq!(response["response"]["output"][0]["content"][0]["annotations"], json!([]));
        assert_eq!(
            response["response"]["output"][1]["annotations"],
            json!([{"type":"url_citation"}])
        );
        assert_eq!(response["response"]["output"][2]["arguments"], "");
        assert_eq!(response["response"]["output"][3]["arguments"], "{}");
        assert!(!ensure_required_response_fields(&mut response));

        let mut done = json!({"type":"response.function_call_arguments.done","item_id":"fc_1"});
        assert!(ensure_required_response_fields(&mut done));
        assert_eq!(done["arguments"], "");
    }

    #[test]
    fn sequence_numbers_fill_gaps_and_follow_upstream_numbers() {
        let mut numbers = SequenceNumbers::default();
        let mut events = [
            json!({"type": "response.created"}),
            json!({"type": "response.in_progress"}),
            json!({"type": "response.output_text.delta", "sequence_number": 7}),
            json!({"type": "response.output_text.delta"}),
            json!({"type": "response.output_text.delta", "sequence_number": 3}),
            json!({"type": "response.completed"}),
        ];
        let changed: Vec<bool> = events.iter_mut().map(|e| numbers.ensure(e)).collect();
        assert_eq!(changed, [true, true, false, true, false, true]);
        let seq: Vec<Value> = events.iter().map(|e| e["sequence_number"].clone()).collect();
        assert_eq!(seq, [json!(0), json!(1), json!(7), json!(8), json!(3), json!(9)]);
        let mut untyped = json!({"delta": "x"});
        assert!(!numbers.ensure(&mut untyped));
        assert!(untyped.get("sequence_number").is_none());
    }

    #[tokio::test]
    async fn sse_wrapper_fills_fields_sequences_and_preserves_framing() {
        let created = format!(
            "event: response.created\ndata: {}\n\n",
            json!({"type":"response.created"})
        );
        let done = format!(
            "event: response.function_call_arguments.done\ndata: {}\n\n",
            json!({"type":"response.function_call_arguments.done","item_id":"fc_1"})
        );
        let input: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok(created.into_bytes()),
            Ok(done.into_bytes()),
            Ok(b"data: [DONE]\n\n".to_vec()),
        ]));
        let out = wrap_grok_responses_sse_stream(input);
        futures_util::pin_mut!(out);
        let mut collected = String::new();
        while let Some(chunk) = out.next().await {
            collected.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        }
        assert!(collected.contains("event: response.created"), "{collected}");
        assert!(collected.contains("\"sequence_number\":0"), "{collected}");
        assert!(collected.contains("\"sequence_number\":1"), "{collected}");
        assert!(collected.contains("\"arguments\":\"\""), "{collected}");
        assert!(collected.contains("data: [DONE]\n\n"), "{collected}");
    }

    #[tokio::test]
    async fn sse_wrapper_handles_bare_cr_events_with_double_cr_delimiters_across_chunks() {
        let created = format!(
            "event: response.created\rdata: {}\r\r",
            json!({"type":"response.created"})
        );
        let done = format!(
            "event: response.function_call_arguments.done\rdata: {}\r\r",
            json!({"type":"response.function_call_arguments.done","item_id":"fc_1"})
        );
        let input = format!("{created}{done}data: [DONE]\r\r");
        let split = created.len() - 1;
        let input_stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok(input.as_bytes()[..split].to_vec()),
            Ok(input.as_bytes()[split..].to_vec()),
        ]));
        let out = wrap_grok_responses_sse_stream(input_stream);
        futures_util::pin_mut!(out);
        let mut collected = String::new();
        while let Some(chunk) = out.next().await {
            collected.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        }
        assert!(collected.contains("event: response.created\r"), "{collected:?}");
        assert!(collected.contains("\"sequence_number\":0"), "{collected}");
        assert!(collected.contains("\"sequence_number\":1"), "{collected}");
        assert!(collected.contains("\"arguments\":\"\""), "{collected}");
        assert!(collected.contains("data: [DONE]\r\r"), "{collected:?}");
        assert!(!collected.contains('\n'), "bare-CR framing must be preserved: {collected:?}");
    }

    #[test]
    fn json_body_fills_fields_and_preserves_invalid_json() {
        let body = br#"{"type":"response.completed","response":{"output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}]}}"#;
        let (rewritten, changed) = ensure_required_fields_in_json_body(body.to_vec());
        assert!(changed);
        let value: Value = serde_json::from_slice(&rewritten).unwrap();
        assert_eq!(value["response"]["output"][0]["content"][0]["annotations"], json!([]));
        let invalid = b"not json".to_vec();
        assert_eq!(ensure_required_fields_in_json_body(invalid.clone()), (invalid, false));
    }
}
