//! Copilot Responses stream compatibility: stable item IDs per output index.
//!
//! Copilot can reissue an opaque item ID between Responses lifecycle events.
//! Keep the first non-empty upstream-issued ID for each output index so a
//! client can merge streamed text with its completed item. Existing SSE
//! framing, `[DONE]`, invalid JSON and blank/comment blocks are preserved.

use super::codex_responses::{
    rewrite_sse_block_data_preserving_framing, take_sse_block_preserving_delimiter,
};
use super::super::http_io::DebugBodyStream;
use crate::coding::proxy_gateway::transformer::{
    append_utf8_safe, split_sse_lines, strip_sse_field, MAX_SSE_EVENT_BYTES,
};
use futures_util::StreamExt;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;

#[derive(Default)]
struct StableItemIds {
    by_output_index: HashMap<u64, String>,
}

impl StableItemIds {
    fn stabilize_id(&mut self, output_index: u64, id: &mut Value) -> bool {
        let Some(current) = id.as_str().filter(|id| !id.is_empty()) else {
            return false;
        };
        let stable = self
            .by_output_index
            .entry(output_index)
            .or_insert_with(|| current.to_string());
        if current == stable {
            return false;
        }
        *id = Value::String(stable.clone());
        true
    }

    fn rewrite_event(&mut self, kind: &str, event: &mut Value) -> bool {
        if kind == "response.created" {
            self.by_output_index.clear();
        }

        let mut changed = false;
        if let Some(index) = event.get("output_index").and_then(Value::as_u64) {
            if matches!(
                kind,
                "response.output_item.added" | "response.output_item.done"
            ) {
                if let Some(id) = event.pointer_mut("/item/id") {
                    changed |= self.stabilize_id(index, id);
                }
            }
            if let Some(stable) = self.by_output_index.get(&index) {
                if let Some(Value::String(id)) = event.get_mut("item_id") {
                    if id != stable {
                        id.clone_from(stable);
                        changed = true;
                    }
                }
            }
        }

        if let Some(output) = event
            .pointer_mut("/response/output")
            .and_then(Value::as_array_mut)
        {
            for (index, item) in output.iter_mut().enumerate() {
                if let Some(id) = item.get_mut("id") {
                    changed |= self.stabilize_id(index as u64, id);
                }
            }
        }
        changed
    }

    /// Returns rewritten bytes and whether the block changed.
    fn rewrite_block(&mut self, block: &str, delimiter: &str) -> (Vec<u8>, bool) {
        let unchanged = || format!("{block}{delimiter}").into_bytes();
        let data = split_sse_lines(block)
            .into_iter()
            .filter_map(|line| strip_sse_field(line, "data"))
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() || data.trim() == "[DONE]" {
            return (unchanged(), false);
        }
        let mut event: Value = match serde_json::from_str(&data) {
            Ok(event) => event,
            Err(_) => return (unchanged(), false),
        };
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| {
                split_sse_lines(block)
                    .into_iter()
                    .find_map(|line| strip_sse_field(line, "event"))
            })
            .unwrap_or_default()
            .to_string();
        if !self.rewrite_event(&kind, &mut event) {
            return (unchanged(), false);
        }
        let Ok(data) = serde_json::to_string(&event) else {
            return (unchanged(), false);
        };
        (
            rewrite_sse_block_data_preserving_framing(block, delimiter, &data),
            true,
        )
    }
}

pub(in crate::coding::proxy_gateway::runtime) fn wrap_copilot_responses_stable_item_id_sse_stream(
    stream: DebugBodyStream,
) -> DebugBodyStream {
    wrap_copilot_responses_stable_item_id_sse_stream_with_limit(stream, MAX_SSE_EVENT_BYTES)
}

fn wrap_copilot_responses_stable_item_id_sse_stream_with_limit(
    stream: DebugBodyStream,
    max_event_bytes: usize,
) -> DebugBodyStream {
    struct State {
        inner: DebugBodyStream,
        ids: StableItemIds,
        buffer: String,
        utf8_remainder: Vec<u8>,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            ids: StableItemIds::default(),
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
                            let (rewritten, _) = state.ids.rewrite_block(&block, delimiter);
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
                                let (rewritten, _) = state.ids.rewrite_block(&tail, "");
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
    use serde_json::json;

    async fn collect(input: Vec<&str>) -> String {
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(
            input
                .into_iter()
                .map(|chunk| Ok(chunk.as_bytes().to_vec()))
                .collect::<Vec<_>>(),
        ));
        let out = wrap_copilot_responses_stable_item_id_sse_stream(stream);
        futures_util::pin_mut!(out);
        let mut collected = String::new();
        while let Some(chunk) = out.next().await {
            collected.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
        }
        collected
    }

    #[tokio::test]
    async fn stabilizes_item_ids_across_lifecycle_events() {
        let added = format!(
            "event: response.output_item.added\ndata: {}\n\n",
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_first"}})
        );
        let delta = format!(
            "event: response.output_text.delta\ndata: {}\n\n",
            json!({"type":"response.output_text.delta","output_index":0,"item_id":"msg_second","delta":"hi"})
        );
        let done = format!(
            "event: response.output_item.done\ndata: {}\n\n",
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message","id":"msg_third"}})
        );
        let completed = format!(
            "event: response.completed\ndata: {}\n\n",
            json!({"type":"response.completed","response":{"output":[{"type":"message","id":"msg_fourth"}]}})
        );
        let out = collect(vec![
            &added,
            &delta,
            &done,
            &completed,
            "data: [DONE]\n\n",
        ])
        .await;
        assert!(out.contains("\"item_id\":\"msg_first\""), "{out}");
        assert!(out.contains("\"id\":\"msg_first\""), "{out}");
        assert!(!out.contains("msg_second"));
        assert!(!out.contains("msg_third"));
        assert!(!out.contains("msg_fourth"));
        assert!(out.contains("data: [DONE]\n\n"));
    }

    #[tokio::test]
    async fn rewrites_bare_cr_events_with_double_cr_delimiters_across_chunks() {
        let added = format!(
            "event: response.output_item.added\rdata: {}\r\r",
            json!({"type":"response.output_item.added","output_index":0,"item":{"type":"message","id":"msg_first"}})
        );
        let delta = format!(
            "event: response.output_text.delta\rdata: {}\r\r",
            json!({"type":"response.output_text.delta","output_index":0,"item_id":"msg_second","delta":"hi"})
        );
        let input = format!("{added}{delta}");
        let split = added.len() - 1;
        let out = collect(vec![&input[..split], &input[split..]]).await;
        assert!(out.contains("\"item_id\":\"msg_first\""), "{out}");
        assert!(out.contains("\"id\":\"msg_first\""), "{out}");
        assert!(!out.contains("msg_second"), "{out}");
        assert!(out.contains("\r\r"), "delimiter must be preserved: {out:?}");
        assert!(!out.contains('\n'), "bare-CR framing must stay newline-free: {out:?}");
    }

    #[tokio::test]
    async fn resets_on_response_created_and_preserves_invalid_json() {
        let created = format!(
            "event: response.created\ndata: {}\n\n",
            json!({"type":"response.created"})
        );
        let first = format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"a1"}})
        );
        let second = format!(
            "data: {}\n\n",
            json!({"type":"response.output_item.added","output_index":0,"item":{"id":"a2"}})
        );
        let out = collect(vec![
            &first, &created, &first, &second, "data: {not json}\n\n",
        ])
        .await;
        assert_eq!(out.matches("\"id\":\"a1\"").count(), 3, "{out}");
        assert!(out.contains("data: {not json}\n\n"));
    }
}
