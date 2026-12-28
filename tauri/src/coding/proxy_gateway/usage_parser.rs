use super::transformer::{
    find_sse_block_delimiter as shared_find_sse_block_delimiter, split_sse_lines,
};
use super::types::{normalize_service_tier, GatewayCliKey};
use serde_json::Value;

const MAX_SSE_USAGE_BUFFER_BYTES: usize = 256 * 1024;
const MAX_SSE_EVENT_BUFFER_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    /// Subset of `cache_creation_tokens` written at Anthropic's 1-hour TTL
    /// (`usage.cache_creation.ephemeral_1h_input_tokens`), billed at 1.6x the
    /// 5-minute cache-write rate (2x base input vs 1.25x for 5m).
    pub cache_creation_1h_tokens: Option<u64>,
    /// Upstream envelope id when available (Claude message id, OpenAI/Codex response id,
    /// Gemini responseId). Used to build stable usage request keys.
    pub envelope_id: Option<String>,
}

impl TokenUsage {
    pub fn total_tokens(&self) -> Option<u64> {
        let input = self.input_tokens.unwrap_or(0);
        let output = self.output_tokens.unwrap_or(0);
        let cache_read = self.cache_read_tokens.unwrap_or(0);
        let cache_creation = self.cache_creation_tokens.unwrap_or(0);
        let total = input
            .saturating_add(output)
            .saturating_add(cache_read)
            .saturating_add(cache_creation);
        (total > 0).then_some(total)
    }

    /// Apply an Anthropic cumulative snapshot (`message_delta.usage`), which
    /// Anthropic defines as the total for the whole message.
    ///
    /// `input_from_delta` says whether the accumulated input already came from
    /// an earlier delta. A delta input is adopted when it fills a placeholder
    /// (`current == 0`), when it is smaller (a correction of a `message_start`
    /// context estimate), or when a previous delta set it and this one repeats
    /// the same value (the block may still carry the final cache counters). A
    /// larger count is stale noise and takes its cache counters with it —
    /// cc-switch `from_claude_stream_events`.
    ///
    /// Returns whether this snapshot set the input count.
    pub(crate) fn apply_snapshot(
        &mut self,
        other: TokenUsage,
        input_from_delta: bool,
        start_input_placeholder: bool,
    ) -> bool {
        let current_input = self.input_tokens.unwrap_or(0);
        let adopts_input = match other.input_tokens {
            None => false,
            // A placeholder start has no authority at all: the latest positive
            // snapshot wins, even when it is larger than an intermediate one.
            Some(tokens) if start_input_placeholder && tokens > 0 => true,
            Some(tokens) => {
                current_input == 0
                    || tokens < current_input
                    || (input_from_delta && tokens <= current_input)
            }
        };
        if adopts_input || other.input_tokens.is_none() {
            if let Some(tokens) = other.input_tokens {
                self.input_tokens = Some(tokens);
            }
            if other.cache_read_tokens.is_some() {
                self.cache_read_tokens = other.cache_read_tokens;
            }
            if let Some(creation) = other.cache_creation_tokens {
                self.cache_creation_tokens = Some(creation);
                // The 1h share belongs to this snapshot: a stale 1h count from
                // `message_start` would bill the corrected write tokens at the
                // 1.6x 1h rate.
                self.cache_creation_1h_tokens = other.cache_creation_1h_tokens.or(Some(0));
            }
        } else if other.input_tokens == Some(current_input) && current_input > 0 {
            // An uncorrected block that repeats the authoritative start input
            // is normally ignored (it may be a stale snapshot), but Vertex
            // reports the cache counters only in that trailing block while the
            // start carries empty buckets. Fill only empty buckets; a real
            // start measurement is never overwritten.
            if self.cache_read_tokens.unwrap_or(0) == 0
                && other.cache_read_tokens.is_some_and(|tokens| tokens > 0)
            {
                self.cache_read_tokens = other.cache_read_tokens;
            }
            if self.cache_creation_tokens.unwrap_or(0) == 0
                && other.cache_creation_tokens.is_some_and(|tokens| tokens > 0)
            {
                self.cache_creation_tokens = other.cache_creation_tokens;
                self.cache_creation_1h_tokens = other.cache_creation_1h_tokens.or(Some(0));
            }
        }
        // Output is cumulative and non-decreasing; a lower snapshot is stale.
        if let Some(output) = other.output_tokens {
            if output >= self.output_tokens.unwrap_or(0) {
                self.output_tokens = Some(output);
            }
        }
        if self.envelope_id.is_none() {
            self.envelope_id = other.envelope_id;
        }
        // Filling a placeholder start is the normal case, not a correction.
        adopts_input && !start_input_placeholder
    }

    pub(crate) fn merge_max(&mut self, other: TokenUsage) {
        self.input_tokens = max_option(self.input_tokens, other.input_tokens);
        self.output_tokens = max_option(self.output_tokens, other.output_tokens);
        self.cache_read_tokens = max_option(self.cache_read_tokens, other.cache_read_tokens);
        self.cache_creation_tokens =
            max_option(self.cache_creation_tokens, other.cache_creation_tokens);
        self.cache_creation_1h_tokens = max_option(
            self.cache_creation_1h_tokens,
            other.cache_creation_1h_tokens,
        );
        if self.envelope_id.is_none() {
            self.envelope_id = other.envelope_id;
        }
    }

    /// Merge a non-Anthropic usage event as a whole snapshot.
    ///
    /// Chat/Responses/Gemini streams report cumulative totals, but the split
    /// between fresh and cached input may change between chunks: an early
    /// chunk can report `fresh=1000, cached=0` and the tail `fresh=200,
    /// cached=800`. Field-wise `merge_max` would keep 1000 fresh and add 800
    /// cached, double-counting the prompt. Replacing the whole input side with
    /// the latest snapshot keeps fresh + cached consistent; output stays a
    /// running max because some providers only report it in the tail.
    ///
    /// A snapshot whose input side is absent or all-zero is a placeholder (or
    /// carries no measurement) and must not erase real counters already seen.
    pub(crate) fn merge_non_anthropic_snapshot(&mut self, other: TokenUsage) {
        let self_input_total = self
            .input_tokens
            .unwrap_or(0)
            .saturating_add(self.cache_read_tokens.unwrap_or(0))
            .saturating_add(self.cache_creation_tokens.unwrap_or(0));
        let other_input_total = other
            .input_tokens
            .unwrap_or(0)
            .saturating_add(other.cache_read_tokens.unwrap_or(0))
            .saturating_add(other.cache_creation_tokens.unwrap_or(0));
        let other_has_input_side = other.input_tokens.is_some()
            || other.cache_read_tokens.is_some()
            || other.cache_creation_tokens.is_some();
        if other_has_input_side && (other_input_total > 0 || self_input_total == 0) {
            self.input_tokens = other.input_tokens;
            self.cache_read_tokens = other.cache_read_tokens;
            self.cache_creation_tokens = other.cache_creation_tokens;
            self.cache_creation_1h_tokens = other.cache_creation_1h_tokens;
        }
        self.output_tokens = max_option(self.output_tokens, other.output_tokens);
        if self.envelope_id.is_none() {
            self.envelope_id = other.envelope_id;
        }
    }
}

/// Build a stable usage `request_id` from an upstream envelope id for a raw
/// `app_type` attribution.
///
/// Only native Claude (`app_type == "claude"`) keeps bare `SESSION:{id}` so
/// proxy rows converge with Claude Code session JSONL import. Every other
/// attribution — including `/plugin/*` and `/agent/*` traffic whose conversion
/// pipeline borrows `GatewayCliKey::Claude` — is scoped by app + provider so
/// it cannot collide with a Claude Code session id.
pub fn stable_usage_request_id_for_app_type(
    app_type: &str,
    provider_id: Option<&str>,
    envelope_id: Option<&str>,
    fallback: &str,
) -> String {
    let Some(envelope_id) = envelope_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return fallback.to_string();
    };
    if app_type == "claude" {
        return format!("SESSION:{envelope_id}");
    }
    let provider = provider_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("unknown");
    format!("SESSION:{app_type}:{provider}:{envelope_id}")
}

/// Build a stable usage `request_id` from an upstream envelope id.
///
/// Claude keeps bare `SESSION:{id}` so proxy rows converge with session JSONL import.
/// Other CLIs scope by app + provider to avoid cross-provider envelope collisions.
pub fn stable_usage_request_id(
    cli_key: GatewayCliKey,
    provider_id: Option<&str>,
    envelope_id: Option<&str>,
    fallback: &str,
) -> String {
    stable_usage_request_id_for_app_type(cli_key.as_str(), provider_id, envelope_id, fallback)
}

/// Canonical service tier an upstream confirmed in a protocol envelope.
///
/// Accepts both a bare response object (`/service_tier`, Chat and non-streaming
/// Responses) and a Responses stream event that nests the snapshot under
/// `response` (`/response/service_tier`). Values the gateway does not bill —
/// including the explicit `default` an upstream that never implements the echo
/// returns — map to `None`, so callers fall back to the requested tier instead
/// of silently dropping the premium.
pub fn served_service_tier(body: &[u8]) -> Option<&'static str> {
    let value: Value = serde_json::from_slice(body).ok()?;
    service_tier_from_value(&value)
}

fn service_tier_from_value(value: &Value) -> Option<&'static str> {
    ["/service_tier", "/response/service_tier"]
        .iter()
        .find_map(|path| value.pointer(path)?.as_str())
        .and_then(normalize_service_tier)
}

#[derive(Debug)]
pub struct SseUsageCollector {
    buffer: Vec<u8>,
    next_flattened_scan_at: usize,
    discarding_oversized_block: bool,
    usage: TokenUsage,
    provider_type: Option<String>,
    /// The protocol-level terminal event kind observed in any SSE block pushed
    /// so far (first-wins: terminal events are mutually exclusive). Mirrors
    /// axonhub's `IsTerminalStreamEvent` so the gateway can decide "did the
    /// stream actually end" independent of the already-written 200 status code.
    /// Distinct from `GatewayStreamOutcome`: this is *what the upstream terminal
    /// said*, which feeds `classify_stream_outcome` together with write success.
    terminal_kind: Option<SseTerminalKind>,
    /// Last canonical service tier seen in the stream (last-wins: the terminal
    /// snapshot is the upstream's final word, while `response.created` can still
    /// carry the requested tier).
    service_tier: Option<&'static str>,
    /// Set once an Anthropic `message_delta` snapshot replaced the accumulated
    /// input count. A later delta repeating that same input may still bring the
    /// final cache counters, while a larger one stays stale noise.
    anthropic_input_from_delta: bool,
    /// Whether the bytes were written by our own conversion layer. Those
    /// streams carry a client-facing request estimate in `message_start`
    /// (never measured usage) and the real final totals in `message_delta`,
    /// so `message_start` usage must not be recorded and the upstream
    /// "start may be a context estimate" heuristic must not run on them.
    gateway_generated: bool,
    /// True when the stream's `message_start` reported no usable input count
    /// (absent or zero). A placeholder start accepts any later positive delta,
    /// including a larger one — a real start only accepts a smaller correction.
    anthropic_start_input_placeholder: bool,
    /// Gemini-protocol stream tracking (cc-switch 7d5eaa6df): whether only
    /// thought parts have been seen so far, to spot an upstream that closes
    /// naturally after thoughts without a finish/block/error reason.
    gemini_thought_state: GeminiThoughtStreamState,
    /// A non-null Gemini SSE `error` envelope was observed after HTTP 200
    /// (cc-switch 6da6f679f); its status code is logged as the row status.
    gemini_sse_error_seen: bool,
    /// Last valid Gemini SSE `error.code` in 400..=599, if any.
    gemini_sse_error_code: Option<u16>,
    /// An oversized SSE event was discarded, so Gemini stream classification
    /// (thought-only / error envelope) may be incomplete.
    dropped_oversized_event: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum GeminiThoughtStreamState {
    #[default]
    Nothing,
    OnlyThoughts,
    Other,
}

/// The protocol-level terminal event kind carried by an SSE block. Required so
/// `response.completed` + `response.status = "incomplete"` (the gateway's own
/// cross-protocol Responses-incomplete signal, see
/// `transformer/stream.rs:2351`) maps to `Incomplete`, not `Completed` — two
/// booleans (`terminal_event_seen` + `error_event_seen`) cannot express the four
/// distinct terminal outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SseTerminalKind {
    /// `message_stop` / `[DONE]` / `response.completed` (normal) /
    /// non-empty `finish_reason` / `finishReason` / `speech.audio.done` /
    /// `transcript.text.done`.
    Success,
    /// `error` / `response.failed` / `response.completed`+`status=failed` /
    /// non-empty top-level `error` / nested `response.error` / `status=failed`.
    Failed,
    /// `response.incomplete` / `response.completed`+`status=incomplete` /
    /// `status=incomplete`.
    Incomplete,
    /// `response.cancelled` / `response.canceled` / `status=cancelled|canceled`.
    Canceled,
}

impl Default for SseUsageCollector {
    fn default() -> Self {
        Self::with_provider_type(None)
    }
}

impl SseUsageCollector {
    pub fn with_provider_type(provider_type: Option<&str>) -> Self {
        Self::with_provider_type_and_origin(provider_type, false)
    }

    /// `gateway_generated` marks bytes produced by our own conversion layer;
    /// their `message_start` usage is a client-only request estimate (never
    /// recorded), so the upstream estimate-correction rule must not apply.
    pub fn with_provider_type_and_origin(
        provider_type: Option<&str>,
        gateway_generated: bool,
    ) -> Self {
        Self {
            buffer: Vec::new(),
            next_flattened_scan_at: MAX_SSE_USAGE_BUFFER_BYTES,
            discarding_oversized_block: false,
            usage: TokenUsage::default(),
            provider_type: provider_type
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string),
            terminal_kind: None,
            service_tier: None,
            anthropic_input_from_delta: false,
            gateway_generated,
            // A stream that never sends `message_start` has no authoritative
            // start either, so the first delta fills it.
            anthropic_start_input_placeholder: true,
            gemini_thought_state: GeminiThoughtStreamState::Nothing,
            gemini_sse_error_seen: false,
            gemini_sse_error_code: None,
            dropped_oversized_event: false,
        }
    }

    pub fn push_chunk(&mut self, cli_key: GatewayCliKey, chunk: &[u8]) {
        self.ingest_chunk(Some(cli_key), chunk);
    }

    pub fn finish(mut self, cli_key: GatewayCliKey) -> TokenUsage {
        if !self.buffer.is_empty() && !self.discarding_oversized_block {
            let block = std::mem::take(&mut self.buffer);
            self.observe_block(&block);
            if let Some(value) = parse_sse_data_block(&block) {
                self.merge_event(cli_key, &value);
            }
            // Degenerate flattened framing never forms a `\n\n` block, so the
            // trailing events above are invisible to `parse_sse_data_block`.
            // Scan them again with the flattened reader so terminal events and
            // usage delivered in the residual buffer are still captured.
            self.merge_flattened_usage(cli_key, &block);
        }
        self.usage
    }

    /// Whether a terminal event has been observed in any pushed SSE block.
    pub fn terminal_event_seen(&self) -> bool {
        self.terminal_kind.is_some()
    }

    /// Whether an error terminal event (`error` / `response.failed`) has been
    /// observed. These end the stream properly — the client received an explicit
    /// protocol error — but the request is a failure, not a success.
    pub fn error_event_seen(&self) -> bool {
        matches!(self.terminal_kind, Some(SseTerminalKind::Failed))
    }

    /// The terminal event kind observed so far, if any. Drives
    /// `classify_stream_outcome` so the four distinct terminal outcomes
    /// (Success / Failed / Incomplete / Canceled) map to the right
    /// `GatewayStreamOutcome` instead of collapsing into two booleans.
    pub fn terminal_kind(&self) -> Option<SseTerminalKind> {
        self.terminal_kind
    }

    /// Canonical service tier the upstream confirmed while streaming, if any.
    /// MUST be read before [`Self::finish`], which consumes the collector.
    pub fn service_tier(&self) -> Option<&'static str> {
        self.service_tier
    }

    /// Whether every non-empty Gemini candidate part observed so far was a
    /// thought part (`thought: true` with no `functionCall`) and no finish,
    /// block or error reason concluded the stream.
    pub fn gemini_thoughts_only(&self) -> bool {
        self.gemini_thought_state == GeminiThoughtStreamState::OnlyThoughts
    }

    /// Whether a Gemini SSE `error` envelope was observed in the stream.
    pub fn gemini_sse_error_seen(&self) -> bool {
        self.gemini_sse_error_seen
    }

    /// Last valid Gemini SSE `error.code` (400..=599) observed in the stream.
    pub fn gemini_sse_error_code(&self) -> Option<u16> {
        self.gemini_sse_error_code
    }

    /// Whether an oversized SSE event was discarded before it could be
    /// classified.
    pub fn dropped_oversized_event(&self) -> bool {
        self.dropped_oversized_event
    }

    /// Ingest a chunk for terminal-event tracking only, without a cli identity
    /// to merge usage for. Same block splitting as [`push_chunk`].
    pub fn observe_chunk(&mut self, chunk: &[u8]) {
        self.ingest_chunk(None, chunk);
    }

    fn ingest_chunk(&mut self, cli_key: Option<GatewayCliKey>, mut chunk: &[u8]) {
        let oversized_chunk = chunk.len() > MAX_SSE_USAGE_BUFFER_BYTES;
        while !chunk.is_empty() {
            let append_len = chunk
                .len()
                .min(MAX_SSE_USAGE_BUFFER_BYTES)
                .min(MAX_SSE_EVENT_BUFFER_BYTES - self.buffer.len());
            let mut search_from = self.buffer.len().saturating_sub(3);
            self.buffer.extend_from_slice(&chunk[..append_len]);
            chunk = &chunk[append_len..];

            while let Some((position, delimiter_len)) =
                find_sse_block_delimiter(&self.buffer[search_from..])
            {
                let block_end = search_from + position;
                let remainder = self.buffer.split_off(block_end + delimiter_len);
                let mut block = std::mem::replace(&mut self.buffer, remainder);
                block.truncate(block_end);
                if !self.discarding_oversized_block {
                    self.observe_block(&block);
                    if let Some(cli_key) = cli_key {
                        self.merge_block_usage(cli_key, &block);
                    }
                }
                self.discarding_oversized_block = false;
                self.next_flattened_scan_at = MAX_SSE_USAGE_BUFFER_BYTES;
                search_from = 0;
            }

            if self.discarding_oversized_block {
                let keep_from = self.buffer.len().saturating_sub(3);
                self.buffer.drain(..keep_from);
                continue;
            }

            if self.buffer.len() >= self.next_flattened_scan_at {
                self.flush_complete_flattened_events(cli_key);
                if self.buffer.len() >= MAX_SSE_EVENT_BUFFER_BYTES {
                    let keep_from = self.buffer.len().saturating_sub(3);
                    self.buffer.drain(..keep_from);
                    self.discarding_oversized_block = true;
                    self.dropped_oversized_event = true;
                }
                self.next_flattened_scan_at = self
                    .buffer
                    .len()
                    .saturating_add(MAX_SSE_USAGE_BUFFER_BYTES)
                    .min(MAX_SSE_EVENT_BUFFER_BYTES);
            }
        }
        if oversized_chunk && !self.discarding_oversized_block {
            self.flush_complete_flattened_events(cli_key);
        }
    }

    fn flush_complete_flattened_events(&mut self, cli_key: Option<GatewayCliKey>) {
        let boundary = flattened_flush_boundary(&self.buffer);
        if boundary == 0 {
            return;
        }
        let remainder = self.buffer.split_off(boundary);
        let complete = std::mem::replace(&mut self.buffer, remainder);
        self.observe_bytes(cli_key, &complete);
    }

    /// Observe terminal + usage for bytes that bypass the bounded residual
    /// buffer. Complete blocks are observed individually; the undelimited
    /// remainder (partial block or flattened framing) goes through the
    /// flattened reader so nothing terminal-shaped is lost.
    fn observe_bytes(&mut self, cli_key: Option<GatewayCliKey>, bytes: &[u8]) {
        let mut rest = bytes;
        while let Some((position, delimiter_len)) =
            find_sse_block_delimiter_with_complete(rest, true)
        {
            let block = &rest[..position];
            self.observe_block(block);
            if let Some(cli_key) = cli_key {
                self.merge_block_usage(cli_key, block);
            }
            rest = &rest[position + delimiter_len..];
        }
        if rest.is_empty() {
            return;
        }
        if let Some(cli_key) = cli_key {
            self.merge_flattened_usage(cli_key, rest);
        }
        if self.terminal_kind.is_none() {
            self.terminal_kind = sse_block_classify_terminal(rest);
        }
        self.observe_gemini_metadata(rest);
    }

    fn merge_block_usage(&mut self, cli_key: GatewayCliKey, bytes: &[u8]) {
        if let Some(value) = parse_sse_data_block(bytes) {
            self.merge_event(cli_key, &value);
        } else {
            self.merge_flattened_usage(cli_key, bytes);
        }
    }

    /// Merge usage from every flattened-framing event inside `bytes`.
    fn merge_flattened_usage(&mut self, cli_key: GatewayCliKey, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        for_each_flattened_sse_field(&text, |_event_name, data| {
            if let Ok(value) = serde_json::from_str::<Value>(data) {
                self.merge_event(cli_key, &value);
            }
            false
        });
    }

    /// Update the terminal kind from a complete SSE block (first-wins), and
    /// collect Gemini stream metadata (error envelope / thought-only shape)
    /// regardless of whether a terminal was already seen.
    fn observe_block(&mut self, block: &[u8]) {
        if self.terminal_kind.is_none() {
            if let Some(kind) = sse_block_classify_terminal(block) {
                self.terminal_kind = Some(kind);
            }
        }
        self.observe_gemini_metadata(block);
    }

    /// Inspect a complete or residual SSE block for Gemini stream metadata.
    fn observe_gemini_metadata(&mut self, block: &[u8]) {
        if let Some(value) = parse_sse_data_block(block) {
            self.observe_gemini_value(&value);
            return;
        }
        let text = String::from_utf8_lossy(block);
        let mut values = Vec::new();
        for_each_flattened_sse_field(&text, |_event_name, data| {
            if let Ok(value) = serde_json::from_str::<Value>(data) {
                values.push(value);
            }
            false
        });
        for value in &values {
            self.observe_gemini_value(value);
        }
    }

    /// Track Gemini thought-only streams and SSE error envelopes from one
    /// JSON event. Mirrors cc-switch 7d5eaa6df (`ThoughtOnlyStream.observe`)
    /// and 6da6f679f (`/error/code`). Non-Gemini events leave the tracker in
    /// `Other` only if they lack the expected candidates shape without being
    /// empty; callers gate the verdict on `source_protocol == GeminiNative`.
    fn observe_gemini_value(&mut self, value: &Value) {
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            self.gemini_sse_error_seen = true;
            if let Some(code) = error
                .get("code")
                .and_then(Value::as_u64)
                .filter(|code| (400..=599).contains(code))
            {
                self.gemini_sse_error_code = Some(code as u16);
            }
        } else if let Some(code) = value
            .pointer("/error/code")
            .and_then(Value::as_u64)
            .filter(|code| (400..=599).contains(code))
        {
            // Defensive: an envelope may carry a null top-level error with a
            // nested object; keep the same valid-code extraction.
            self.gemini_sse_error_code = Some(code as u16);
        }
        if self.gemini_thought_state == GeminiThoughtStreamState::Other {
            return;
        }
        let candidates = value
            .get("candidates")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut parts = candidates
            .iter()
            .filter_map(|candidate| candidate.pointer("/content/parts")?.as_array())
            .flatten()
            .peekable();
        // Some gateways send null or "" placeholders for these fields.
        let given = |field: Option<&Value>| {
            field
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty() && text != "FINISH_REASON_UNSPECIFIED")
        };
        let concluded = json_value_non_empty(value.get("error"))
            || given(value.pointer("/promptFeedback/blockReason"))
            || candidates
                .iter()
                .any(|candidate| given(candidate.get("finishReason")));
        let has_parts = parts.peek().is_some();
        let only_thoughts = parts.all(|part| {
            part.get("thought").and_then(Value::as_bool) == Some(true)
                && part.get("functionCall").is_none_or(Value::is_null)
        });
        if concluded || !only_thoughts {
            self.gemini_thought_state = GeminiThoughtStreamState::Other;
        } else if has_parts {
            self.gemini_thought_state = GeminiThoughtStreamState::OnlyThoughts;
        }
    }

    /// Drain any terminal marker, Gemini metadata or error envelope still
    /// sitting in the residual buffer (a final SSE event that arrived without a
    /// trailing blank-line separator, so `push_chunk` could not extract it).
    /// Called after the stream loop ends so the verdict reflects a terminal
    /// event whose bytes were already written to the client inside an earlier
    /// chunk, even though the collector only parsed it on EOF. Does not consume
    /// the buffer — `finish` still merges any usage carried by that trailing
    /// block.
    pub fn drain_terminal(&mut self) {
        if self.buffer.is_empty() || self.discarding_oversized_block {
            return;
        }
        let block = std::mem::take(&mut self.buffer);
        self.observe_block(&block);
        self.buffer = block;
    }

    fn merge_event(&mut self, cli_key: GatewayCliKey, value: &Value) {
        if let Some(tier) = service_tier_from_value(value) {
            self.service_tier = Some(tier);
        }
        // OpenAI image-generation streams carry usage on the terminal
        // `image_generation.completed` event, in the same non-chat `usage`
        // shape (prompt/input + total tokens) as the non-streaming endpoint.
        if matches!(
            value.get("type").and_then(Value::as_str),
            Some("image_generation.completed")
        ) {
            let parsed = non_chat_usage(value);
            self.usage.merge_non_anthropic_snapshot(parsed);
            return;
        }
        // A converted stream's `message_start` carries the client-facing
        // request estimate, not upstream usage; recording it would replace the
        // real trailing counts with a guess (the estimate can exceed them).
        // Drop only the usage so the envelope id (which Claude clients record
        // in their session log) still reaches cost reconciliation.
        let estimate_stripped;
        let value = if self.gateway_generated
            && value.get("type").and_then(Value::as_str) == Some("message_start")
        {
            estimate_stripped = strip_message_start_usage(value);
            &estimate_stripped
        } else {
            value
        };
        if let Some(placeholder) = anthropic_start_input_placeholder(value) {
            self.anthropic_start_input_placeholder = placeholder;
        }
        let mut parsed =
            from_json_response_with_provider_type(cli_key, value, self.provider_type.as_deref());
        if parsed.envelope_id.is_none() {
            parsed.envelope_id = extract_envelope_id(cli_key, value);
        }
        if !self.gateway_generated && is_anthropic_cumulative_usage_snapshot(value) {
            self.anthropic_input_from_delta |= self.usage.apply_snapshot(
                parsed,
                self.anthropic_input_from_delta,
                self.anthropic_start_input_placeholder,
            );
        } else if matches!(
            cli_key,
            GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop
        ) {
            self.usage.merge_max(parsed);
        } else {
            // Non-Anthropic streams may change the fresh/cached split between
            // chunks, so field-wise max-merging would double-count the cache.
            self.usage.merge_non_anthropic_snapshot(parsed);
        }
    }
}

/// Whether an SSE block is an Anthropic `message_delta` that reports the
/// cumulative input count.
///
/// Anthropic defines `message_delta.usage` as the total for the whole message,
/// while `message_start` may carry only a context estimate (some upstreams report
/// the full window there and the corrected fresh input at the end). Such a block
/// must replace the accumulated input/cache counts instead of max-merging with
/// them; a delta without a positive `input_tokens` (the official shape) leaves
/// the `message_start` numbers alone.
fn is_anthropic_cumulative_usage_snapshot(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("message_delta")
        && value
            .pointer("/usage/input_tokens")
            .and_then(Value::as_u64)
            .is_some_and(|tokens| tokens > 0)
}

/// Removes the client-facing request estimate from a converted
/// `message_start` while keeping the message id for envelope tracking.
fn strip_message_start_usage(value: &Value) -> Value {
    let mut stripped = value.clone();
    if let Some(message) = stripped.get_mut("message").and_then(Value::as_object_mut) {
        message.remove("usage");
    }
    stripped
}

/// `Some(true)` when the block is an Anthropic `message_start` whose usage
/// carries no usable input count (absent or zero). Such a start is a
/// placeholder: any later positive snapshot wins, even a larger one. `None`
/// for every other block.
fn anthropic_start_input_placeholder(value: &Value) -> Option<bool> {
    if value.get("type").and_then(Value::as_str) != Some("message_start") {
        return None;
    }
    let input = value
        .pointer("/message/usage")
        .or_else(|| value.pointer("/usage"))
        .and_then(|usage| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    Some(matches!(input, None | Some(0)))
}

/// Bytes variant of [`anthropic_start_input_placeholder`] for the privacy
/// redactor, which sees one SSE `data` payload at a time.
pub(crate) fn anthropic_start_input_placeholder_bytes(bytes: &[u8]) -> Option<bool> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|value| anthropic_start_input_placeholder(&value))
}

/// Bytes variant for callers that merge usage event by event instead of through
/// [`SseUsageCollector`] (the privacy redactor sees one SSE `data` payload at a
/// time). Unparseable input — e.g. a raw multi-event chunk — is not a snapshot;
/// those go through `from_response_body`, which runs the collector itself.
pub(crate) fn is_anthropic_cumulative_usage_snapshot_bytes(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .is_some_and(|value| is_anthropic_cumulative_usage_snapshot(&value))
}

/// Whether an SSE block carries a protocol-level terminal marker. Thin wrapper
/// over [`sse_block_classify_terminal`] kept for call sites that only need the
/// boolean "did the stream end" verdict.
pub fn sse_block_is_terminal(block: &[u8]) -> bool {
    sse_block_classify_terminal(block).is_some()
}

/// Whether an SSE block carries a non-success terminal event. Thin wrapper over
/// [`sse_block_classify_terminal`]: `error` / `response.failed` (and the
/// terminal-but-not-success `response.incomplete` / `response.cancelled`) end
/// the stream properly but mark a failure.
pub fn sse_block_is_error_event(block: &[u8]) -> bool {
    matches!(
        sse_block_classify_terminal(block),
        Some(SseTerminalKind::Failed | SseTerminalKind::Incomplete | SseTerminalKind::Canceled)
    )
}

/// Map a Responses `response.status` / top-level `status` string to a terminal
/// kind. This is the key to distinguishing the gateway's own cross-protocol
/// signals: `response.completed` + `status=incomplete` (see
/// `transformer/stream.rs:2351`) must read as `Incomplete`, not `Completed`.
/// `completed` / unknown return `None` so the caller can fall back to the
/// event-name decision (Success) or continue inspecting `response.error`.
fn classify_response_status(status: &str) -> Option<SseTerminalKind> {
    match status.trim() {
        "failed" => Some(SseTerminalKind::Failed),
        "incomplete" => Some(SseTerminalKind::Incomplete),
        "cancelled" | "canceled" => Some(SseTerminalKind::Canceled),
        _ => None,
    }
}

/// Whether a JSON value is present and non-empty (mirrors cc-switch
/// `json_value_non_empty` used to ignore null/"" placeholders).
fn json_value_non_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(_) => true,
    }
}

/// Whether a JSON value carries a non-null `error` field (top-level or nested
/// under `response`). Mirrors the `value.error` / `response.error` arms of
/// `upstream.rs` `gateway_json_reports_error`.
fn json_carries_error(value: &Value) -> bool {
    value.get("error").is_some_and(|error| !error.is_null())
        || value
            .get("response")
            .and_then(|response| response.get("error"))
            .is_some_and(|error| !error.is_null())
}

/// Classify a single complete SSE block into a terminal kind. The check is flat
/// (not dispatched by protocol) because `source_protocol_from_route` returns
/// `None` for unknown paths and compatible upstreams often omit the SSE
/// `event:` field. Semantically aligned with `upstream.rs:9746`
/// `gateway_json_reports_error` (top-level `error`/`status`/`type`, nested
/// `response.error`/`response.status`), but extended to distinguish the three
/// non-success terminal outcomes (`Failed` / `Incomplete` / `Canceled`) that two
/// booleans could not express.
///
/// When the standard line-based parse finds nothing, a flattened-framing
/// fallback scans the block for degenerate single-line SSE (see
/// [`for_each_flattened_sse_field`]) before giving up.
pub fn sse_block_classify_terminal(block: &[u8]) -> Option<SseTerminalKind> {
    let text = String::from_utf8_lossy(block);
    let mut event_name: Option<&str> = None;
    let mut data_lines: Vec<&str> = Vec::new();
    for line in split_sse_lines(&text) {
        if let Some(event) = line.strip_prefix("event:") {
            event_name = Some(event.trim());
        } else if let Some(data) = line.strip_prefix("data:") {
            data_lines.push(data.strip_prefix(' ').unwrap_or(data));
        }
    }

    // OpenAI Chat `[DONE]` sentinel.
    if data_lines.iter().any(|data| data.trim() == "[DONE]") {
        return Some(SseTerminalKind::Success);
    }

    if let Some(kind) = classify_sse_event_fields(event_name, &data_lines.join("\n")) {
        return Some(kind);
    }

    // Degenerate flattened framing: several upstream relays concatenate every
    // event onto one whitespace-separated line, so the line-based parse above
    // sees a single giant `event:` field and no data at all. Scan field pairs
    // instead; first terminal wins, mirroring the block-level first-wins rule.
    let mut flattened: Option<SseTerminalKind> = None;
    for_each_flattened_sse_field(&text, |event_name, data| {
        match classify_sse_event_fields(event_name, data) {
            Some(kind) => {
                flattened = Some(kind);
                true
            }
            None => false,
        }
    });
    flattened
}

/// Classify one `(event_name, data)` pair using the shared terminal rules. The
/// data is either a JSON payload span or the `[DONE]` sentinel.
pub(crate) fn classify_sse_event_fields(
    event_name: Option<&str>,
    data: &str,
) -> Option<SseTerminalKind> {
    if data.trim() == "[DONE]" {
        return Some(SseTerminalKind::Success);
    }

    // SSE `event:` field — take precedence over JSON when present.
    if let Some(event_name) = event_name {
        if let Some(kind) = classify_terminal_event_name(event_name) {
            return Some(kind);
        }
    }

    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return None;
    };

    // Fallback: JSON `type` field when `event:` is absent.
    if let Some(event_type) = value.get("type").and_then(Value::as_str) {
        if let Some(kind) = classify_terminal_event_name(event_type) {
            return Some(kind);
        }
    }

    // `response.completed` may carry a non-success `response.status` (the
    // gateway's own cross-protocol incomplete/cancelled/failed signal). Inspect
    // before treating it as a plain success terminal.
    if event_name
        .map(|name| name == "response.completed")
        .unwrap_or_else(|| {
            value
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t == "response.completed")
        })
    {
        let status = value
            .get("response")
            .and_then(|r| r.get("status"))
            .and_then(Value::as_str)
            .or_else(|| value.get("status").and_then(Value::as_str));
        if let Some(kind) = status.and_then(classify_response_status) {
            return Some(kind);
        }
        return Some(SseTerminalKind::Success);
    }

    // OpenAI Chat completions: choices[].finish_reason non-empty.
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        if choices.iter().any(|choice| {
            choice
                .get("finish_reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty())
        }) {
            return Some(SseTerminalKind::Success);
        }
    }

    // Gemini generateContent: candidates[].finishReason non-empty.
    // `FINISH_REASON_UNSPECIFIED` is the proto enum zero value (not set);
    // treat it like an empty placeholder so a thought-only stream ending
    // with only that field is not classified as a completed turn.
    if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
        if candidates.iter().any(|candidate| {
            candidate
                .get("finishReason")
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.is_empty() && reason != "FINISH_REASON_UNSPECIFIED")
        }) {
            return Some(SseTerminalKind::Success);
        }
    }

    // JSON fallback aligned with gateway_json_reports_error: a non-null error
    // envelope (top-level or nested) makes this a Failed terminal even when the
    // event name was absent or non-terminal.
    if json_carries_error(&value) {
        return Some(SseTerminalKind::Failed);
    }

    // Top-level / nested `status` string for non-Responses envelopes. Responses-API
    // delta/part events (e.g. `response.reasoning_summary_part.done`) carry an
    // item-level `status` that is NOT a stream-terminal signal — observed in the
    // wild: `"status":"incomplete"` on a reasoning-summary part, meaning "this part
    // is not the final one". Treating that as a stream Incomplete prematurely locks
    // the verdict before the real `response.completed` arrives, marking a healthy
    // 200 stream as an error (issue #318, 2026-09 regression).
    //
    // But only `status:"incomplete"` is observed as item-level noise on deltas;
    // `status:"failed"` / `status:"cancelled"` are stream-level terminal signals that
    // no standard Responses delta carries as an item status, so a non-standard
    // `response.*` event carrying `status:"failed"` (without an `error` field, which
    // the earlier `json_carries_error` check would have caught) is still a genuine
    // failure. Block only the `Incomplete` outcome on Responses deltas, and let
    // `Failed`/`Canceled` through so custom non-standard failure events are not
    // swallowed.
    let is_responses_delta = is_responses_delta_event(event_name, &value);
    let allow_status =
        |kind: SseTerminalKind| !is_responses_delta || kind != SseTerminalKind::Incomplete;
    if let Some(kind) = value
        .get("status")
        .and_then(Value::as_str)
        .and_then(classify_response_status)
        .filter(|&kind| allow_status(kind))
    {
        return Some(kind);
    }
    if let Some(kind) = value
        .get("response")
        .and_then(|r| r.get("status"))
        .and_then(Value::as_str)
        .and_then(classify_response_status)
        .filter(|&kind| allow_status(kind))
    {
        return Some(kind);
    }

    None
}

/// Whether an SSE event is a Responses-API delta/part event whose top-level
/// `status` field is item-level (not a stream terminal). All Responses terminal
/// envelopes (`response.completed` / `response.incomplete` / `response.failed` /
/// `response.cancelled`) are classified earlier in
/// [`classify_sse_event_fields`], so a `response.`-prefixed event reaching the
/// `status` fallback is by construction a non-terminal delta whose `status`
/// (e.g. `"incomplete"` on `response.reasoning_summary_part.done`) must not be
/// treated as a stream outcome.
fn is_responses_delta_event(event_name: Option<&str>, value: &Value) -> bool {
    let name = event_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| value.get("type").and_then(Value::as_str).map(str::trim))
        .filter(|name| !name.is_empty());
    match name {
        // `response.`-prefixed events other than the four terminal envelopes are
        // deltas/parts. The terminal envelopes never reach this function (they
        // return earlier), but list them explicitly so future event names under
        // `response.` cannot accidentally re-open the path.
        Some(name) => {
            name.starts_with("response.")
                && !matches!(
                    name,
                    "response.completed"
                        | "response.incomplete"
                        | "response.failed"
                        | "response.cancelled"
                        | "response.canceled"
                )
        }
        None => false,
    }
}

/// Map an SSE `event:` / JSON `type` name to a terminal kind. `response.completed`
/// deliberately returns `None` so the caller falls through to the
/// `response.status` inspection — the gateway emits
/// `response.completed` + `status=incomplete`/`cancelled`/`failed` for
/// cross-protocol non-success outcomes, and those must not collapse to Success.
fn classify_terminal_event_name(name: &str) -> Option<SseTerminalKind> {
    match name.trim() {
        "message_stop"
        | "speech.audio.done"
        | "transcript.text.done"
        | "image_generation.completed" => Some(SseTerminalKind::Success),
        "error" | "response.failed" | "image_generation.failed" => Some(SseTerminalKind::Failed),
        "response.incomplete" => Some(SseTerminalKind::Incomplete),
        "response.cancelled" | "response.canceled" => Some(SseTerminalKind::Canceled),
        "response.completed" => None,
        _ => None,
    }
}

/// Locate the next SSE field token (`event:` / `data:`) at or after `from`.
/// A token only counts when preceded by whitespace or the text start, so
/// `data:` inside URLs or identifiers is not mistaken for a field.
fn find_sse_field_token(text: &str, from: usize) -> Option<(usize, &'static str)> {
    let bytes = text.as_bytes();
    let mut cursor = from;
    while cursor <= bytes.len() {
        let event = text[cursor..].find("event:").map(|offset| cursor + offset);
        let data = text[cursor..].find("data:").map(|offset| cursor + offset);
        let (index, token) = match (event, data) {
            (Some(event_index), Some(data_index)) => {
                if event_index <= data_index {
                    (event_index, "event:")
                } else {
                    (data_index, "data:")
                }
            }
            (Some(event_index), None) => (event_index, "event:"),
            (None, Some(data_index)) => (data_index, "data:"),
            (None, None) => return None,
        };
        if index == 0 || bytes[index - 1].is_ascii_whitespace() {
            return Some((index, token));
        }
        cursor = index + 1;
    }
    None
}

/// Visit `(event_name, data)` pairs from text that may use degenerate
/// flattened SSE framing: multiple events concatenated onto one line and
/// separated by whitespace, with no blank-line delimiters (observed on Codex
/// mirror relays since 2026-08). The `data` value is either an exact JSON span
/// (parsed with a streaming deserializer so an ` event: ` sequence inside a
/// JSON string cannot split it) or the `[DONE]` sentinel. Visiting stops early
/// when the callback returns true.
///
/// [`SseUsageCollector`] (terminal + usage) and the gateway's first-chunk
/// semantic probe (`runtime::upstream`) share this reader; the probe must judge
/// content in flattened framing too, otherwise a live relay stream never looks
/// like it produced anything and dies on the probe bounds (issue #404).
pub(super) fn for_each_flattened_sse_field(
    text: &str,
    mut visit: impl FnMut(Option<&str>, &str) -> bool,
) {
    let bytes = text.as_bytes();
    let mut position = 0usize;
    let mut current_event: Option<String> = None;
    while let Some((index, token)) = find_sse_field_token(text, position) {
        let mut value_start = index + token.len();
        if bytes.get(value_start) == Some(&b' ') {
            value_start += 1;
        }
        if token == "event:" {
            // Event names never contain whitespace in any supported protocol.
            let name_end = bytes[value_start..]
                .iter()
                .position(u8::is_ascii_whitespace)
                .map_or(bytes.len(), |offset| value_start + offset);
            current_event = Some(text[value_start..name_end].to_string());
            position = name_end;
            continue;
        }
        let rest = &text[value_start..];
        let mut json_stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        position = match json_stream.next() {
            Some(Ok(_value)) => {
                let json_end = value_start + json_stream.byte_offset();
                if visit(current_event.as_deref(), &text[value_start..json_end]) {
                    return;
                }
                json_end
            }
            Some(Err(error)) if error.is_eof() => break,
            _ => {
                let trimmed = rest.trim_start();
                if trimmed.starts_with("[DONE]") && visit(current_event.as_deref(), "[DONE]") {
                    return;
                }
                // Not JSON: skip this token and keep scanning.
                value_start
            }
        };
    }
}

/// Byte offset up to which an overflow flush may cut a buffered flattened-SSE
/// stream: the end of the last complete event JSON value. Everything after it
/// belongs to an event whose JSON is still incomplete, so it must stay buffered
/// until later chunks complete it — a flush cut anywhere else would split an
/// event into two unparseable halves and lose its usage and terminal verdict
/// (issue #318: a flush landing inside `response.completed`'s JSON lost both).
///
/// The first-chunk semantic probe uses the same boundary to drop the events it
/// has already judged, so its residual buffer is the same "still incomplete"
/// tail and each chunk costs O(new bytes) instead of rescanning the whole trace.
pub(super) fn flattened_flush_boundary(buffer: &[u8]) -> usize {
    // Operate on a UTF-8 string whose byte offsets stay aligned with the
    // original buffer. `String::from_utf8_lossy` would replace invalid bytes
    // with the 3-byte U+FFFD, making the lossy string longer than `buffer`;
    // a `boundary` computed on it could then exceed `buffer.len()` and panic
    // the caller's `&buffer[..boundary]` slice (issue #318 review finding).
    // Invalid UTF-8 in an SSE stream is itself malformed framing — flushing
    // nothing (boundary 0) and letting the bounded window retry later is the
    // safe fallback, matching `for_each_flattened_sse_field`'s lossy path
    // which never indexes back into the original bytes.
    let text = match std::str::from_utf8(buffer) {
        Ok(text) => text,
        Err(_) => return 0,
    };
    let bytes = text.as_bytes();
    let mut boundary = 0usize;
    let mut cursor = 0usize;
    while let Some((index, token)) = find_sse_field_token(text, cursor) {
        let mut value_start = index + token.len();
        if bytes.get(value_start) == Some(&b' ') {
            value_start += 1;
        }
        if token == "event:" {
            // Event names never contain whitespace in any supported protocol.
            cursor = bytes[value_start..]
                .iter()
                .position(u8::is_ascii_whitespace)
                .map_or(text.len(), |offset| value_start + offset);
            continue;
        }
        let mut json_stream =
            serde_json::Deserializer::from_str(&text[value_start..]).into_iter::<Value>();
        cursor = match json_stream.next() {
            Some(Ok(_value)) => {
                let json_end = value_start + json_stream.byte_offset();
                boundary = json_end;
                json_end
            }
            Some(Err(error)) if error.is_eof() => break,
            _ if text[value_start..].trim_start().starts_with("[DONE]") => {
                let leading = text[value_start..].len() - text[value_start..].trim_start().len();
                boundary = value_start + leading + "[DONE]".len();
                boundary
            }
            _ => value_start,
        };
    }
    boundary
}

/// Parse usage from a non-chat JSON or SSE response body.
///
/// Supports the `usage` envelope used by embeddings, rerank, SystemOne,
/// decisions and image generation (`prompt_tokens` / `input_tokens`,
/// `completion_tokens` / `output_tokens`, `total_tokens`) as well as Gemini's
/// `usageMetadata`. When one side is omitted but `total_tokens` is present, the
/// missing side is derived so the recorded total stays equal to the upstream
/// total.
pub fn from_non_chat_response_body(body: &[u8]) -> TokenUsage {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        return non_chat_usage(&value);
    }
    let text = String::from_utf8_lossy(body).replace("\r\n", "\n");
    let mut usage = TokenUsage::default();
    for block in text.split("\n\n") {
        let data = block
            .lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|line| line.strip_prefix(' ').unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        if data.trim().is_empty() || data.trim() == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(&data) {
            usage.merge_non_anthropic_snapshot(non_chat_usage(&value));
        }
    }
    usage
}

fn non_chat_usage(value: &Value) -> TokenUsage {
    if value.get("usageMetadata").is_some() {
        return gemini_usage(value);
    }
    let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) else {
        return TokenUsage::default();
    };
    let prompt = first_u64_at_paths(usage, &["/prompt_tokens", "/input_tokens"]);
    let completion = first_u64_at_paths(usage, &["/completion_tokens", "/output_tokens"]);
    let total = first_u64_at_paths(usage, &["/total_tokens"]);
    let (input_tokens, output_tokens) = match (prompt, completion, total) {
        (Some(input), Some(output), _) => (Some(input), Some(output)),
        (Some(input), None, Some(total)) => (Some(input), Some(total.saturating_sub(input))),
        (None, Some(output), Some(total)) => (Some(total.saturating_sub(output)), Some(output)),
        (Some(input), None, None) => (Some(input), None),
        (None, Some(output), None) => (None, Some(output)),
        (None, None, Some(total)) => (Some(total), Some(0)),
        (None, None, None) => (None, None),
    };
    TokenUsage {
        input_tokens,
        output_tokens,
        ..Default::default()
    }
}

pub fn from_response_body(cli_key: GatewayCliKey, body: &[u8]) -> TokenUsage {
    from_response_body_with_provider_type(cli_key, None, body)
}

pub fn from_response_body_with_provider_type(
    cli_key: GatewayCliKey,
    provider_type: Option<&str>,
    body: &[u8],
) -> TokenUsage {
    from_response_body_with_provider_type_and_origin(cli_key, provider_type, false, body)
}

/// Origin-aware variant for bytes produced by our own conversion layer. A
/// single `message_start` JSON payload has its client-facing estimate stripped;
/// a multi-event SSE remainder (the privacy restorer scans one on failure)
/// goes through a collector that ignores that frame's usage but keeps its id.
pub(crate) fn from_response_body_with_provider_type_and_origin(
    cli_key: GatewayCliKey,
    provider_type: Option<&str>,
    gateway_generated: bool,
    body: &[u8],
) -> TokenUsage {
    if let Ok(mut value) = serde_json::from_slice::<Value>(body) {
        if is_chat_completion_envelope(&value) {
            value = unwrap_chat_completion_envelope(value);
        }
        if gateway_generated && value.get("type").and_then(Value::as_str) == Some("message_start") {
            let stripped = strip_message_start_usage(&value);
            return from_json_response_with_provider_type(cli_key, &stripped, provider_type);
        }
        return from_json_response_with_provider_type(cli_key, &value, provider_type);
    }

    let mut collector =
        SseUsageCollector::with_provider_type_and_origin(provider_type, gateway_generated);
    collector.push_chunk(cli_key, body);
    collector.finish(cli_key)
}

fn is_chat_completion_envelope(body: &Value) -> bool {
    !body.get("choices").is_some_and(Value::is_array)
        && body
            .get("data")
            .and_then(|data| data.get("choices"))
            .is_some_and(Value::is_array)
}

fn unwrap_chat_completion_envelope(body: Value) -> Value {
    if !is_chat_completion_envelope(&body) {
        return body;
    }
    let Value::Object(mut outer) = body else {
        unreachable!("envelope check requires an object");
    };
    let Some(Value::Object(mut completion)) = outer.remove("data") else {
        unreachable!("envelope check requires an object `data`");
    };
    for (key, value) in outer {
        if key != "choices" && !value.is_null() {
            completion.insert(key, value);
        }
    }
    Value::Object(completion)
}

fn from_json_response_with_provider_type(
    cli_key: GatewayCliKey,
    value: &Value,
    provider_type: Option<&str>,
) -> TokenUsage {
    let mut usage = match cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => claude_usage(value, provider_type),
        GatewayCliKey::Codex | GatewayCliKey::Grok | GatewayCliKey::OpenCode => openai_usage(value),
        // Moonshot-style OpenAI-compatible upstreams report the cached portion
        // as top-level `usage.cached_tokens` (no `prompt_tokens_details`). The
        // extra read path stays Kimi-only so the other OpenAI-compatible CLIs
        // keep the exact shared parsing behavior; the fresh-input subtraction
        // semantics come from the shared inclusive-input handling.
        GatewayCliKey::Kimi => openai_usage_with_extra_cache_read_paths(
            value,
            &["/usage/cached_tokens", "/response/usage/cached_tokens"],
        ),
        // OpenAI Chat, same as the other compatible CLIs; no extra cache path.
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => openai_usage(value),
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => gemini_usage(value),
    };
    if usage.envelope_id.is_none() {
        usage.envelope_id = extract_envelope_id(cli_key, value);
    }
    usage
}

fn extract_envelope_id(cli_key: GatewayCliKey, value: &Value) -> Option<String> {
    let paths: &[&str] = match cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => &[
            "/message/id",
            "/id",
            "/response/id",
            "/message_id",
            "/messageId",
        ],
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            &["/id", "/response/id", "/responseId"]
        }
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => {
            &["/responseId", "/response/responseId", "/id"]
        }
        GatewayCliKey::Codex
        | GatewayCliKey::Grok
        | GatewayCliKey::Kimi
        | GatewayCliKey::OpenCode => &["/response/id", "/id", "/responseId"],
    };
    first_non_empty_string_at_paths(value, paths)
}

fn first_non_empty_string_at_paths(value: &Value, paths: &[&str]) -> Option<String> {
    paths.iter().find_map(|path| {
        value
            .pointer(path)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    })
}

fn claude_usage(value: &Value, provider_type: Option<&str>) -> TokenUsage {
    let usage = value.pointer("/usage").or_else(|| {
        value
            .pointer("/message/usage")
            .or_else(|| value.pointer("/delta/usage"))
    });
    let usage_value = usage.unwrap_or(value);
    let input_tokens = first_u64_at_paths(usage_value, &["/input_tokens", "/prompt_tokens"])
        .or_else(|| {
            first_u64_at_paths(
                value,
                &[
                    "/usage/input_tokens",
                    "/message/usage/input_tokens",
                    "/delta/usage/input_tokens",
                ],
            )
        });
    let signed_input_tokens = first_i64_at_paths(usage_value, &["/input_tokens", "/prompt_tokens"])
        .or_else(|| {
            first_i64_at_paths(
                value,
                &[
                    "/usage/input_tokens",
                    "/message/usage/input_tokens",
                    "/delta/usage/input_tokens",
                ],
            )
        });
    let cache_read_tokens = first_nonzero_u64_across(&[
        (
            usage_value,
            &[
                "/cache_read_input_tokens",
                "/cache_read_tokens",
                "/cached_tokens",
            ],
        ),
        (
            value,
            &[
                "/usage/cache_read_input_tokens",
                "/usage/cached_tokens",
                "/message/usage/cache_read_input_tokens",
                "/message/usage/cached_tokens",
                "/delta/usage/cache_read_input_tokens",
                "/delta/usage/cached_tokens",
            ],
        ),
    ]);
    let flat_cache_creation_tokens = first_nonzero_u64_across(&[
        (
            usage_value,
            &[
                "/cache_creation_input_tokens",
                "/cache_creation_tokens",
                "/cache_write_input_tokens",
            ],
        ),
        (
            value,
            &[
                "/usage/cache_creation_input_tokens",
                "/message/usage/cache_creation_input_tokens",
                "/delta/usage/cache_creation_input_tokens",
            ],
        ),
    ]);
    let cache_creation_5m_tokens = first_nonzero_u64_across(&[
        (usage_value, &["/cache_creation/ephemeral_5m_input_tokens"]),
        (
            value,
            &[
                "/usage/cache_creation/ephemeral_5m_input_tokens",
                "/message/usage/cache_creation/ephemeral_5m_input_tokens",
                "/delta/usage/cache_creation/ephemeral_5m_input_tokens",
            ],
        ),
    ]);
    let cache_creation_1h_tokens = first_nonzero_u64_across(&[
        (usage_value, &["/cache_creation/ephemeral_1h_input_tokens"]),
        (
            value,
            &[
                "/usage/cache_creation/ephemeral_1h_input_tokens",
                "/message/usage/cache_creation/ephemeral_1h_input_tokens",
                "/delta/usage/cache_creation/ephemeral_1h_input_tokens",
            ],
        ),
    ]);
    let cache_creation_tokens = match flat_cache_creation_tokens {
        Some(total) if total > 0 => Some(total),
        other => match (cache_creation_5m_tokens, cache_creation_1h_tokens) {
            (None, None) => other,
            (t5m, t1h) => {
                let sum = t5m.unwrap_or(0).saturating_add(t1h.unwrap_or(0));
                if sum > 0 {
                    Some(sum)
                } else {
                    other.or(Some(0))
                }
            }
        },
    };
    let input_tokens = if is_moonshot_provider_type(provider_type) {
        moonshot_fresh_input_tokens(signed_input_tokens, input_tokens, cache_read_tokens)
    } else {
        input_tokens
    };

    TokenUsage {
        input_tokens,
        output_tokens: first_u64_at_paths(usage_value, &["/output_tokens", "/completion_tokens"])
            .or_else(|| {
                first_u64_at_paths(
                    value,
                    &[
                        "/usage/output_tokens",
                        "/message/usage/output_tokens",
                        "/delta/usage/output_tokens",
                    ],
                )
            }),
        cache_read_tokens,
        cache_creation_tokens,
        cache_creation_1h_tokens,
        envelope_id: extract_envelope_id(GatewayCliKey::Claude, value),
    }
}

fn is_moonshot_provider_type(provider_type: Option<&str>) -> bool {
    provider_type
        .map(|value| value.trim().to_ascii_lowercase().replace('_', "-"))
        .is_some_and(|value| matches!(value.as_str(), "moonshot" | "kimi"))
}

fn moonshot_fresh_input_tokens(
    signed_input_tokens: Option<i64>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
) -> Option<u64> {
    let cache_read = cache_read_tokens.unwrap_or(0);
    if cache_read == 0 {
        return input_tokens;
    }
    if let Some(signed_input) = signed_input_tokens {
        if signed_input < 0 {
            return Some((signed_input + cache_read as i64).max(0) as u64);
        }
    }
    let input = input_tokens?;
    if input < cache_read {
        Some(input)
    } else {
        Some(input.saturating_sub(cache_read))
    }
}

fn openai_usage(value: &Value) -> TokenUsage {
    openai_usage_with_extra_cache_read_paths(value, &[])
}

/// `openai_usage` with additional envelope-rooted fallback paths for
/// `cache_read_tokens`. Kimi uses this for Moonshot-style top-level
/// `usage.cached_tokens`; the other OpenAI-compatible CLIs pass no extra
/// paths and keep the exact shared parsing behavior.
fn openai_usage_with_extra_cache_read_paths(
    value: &Value,
    extra_cache_read_paths: &[&str],
) -> TokenUsage {
    let usage = value
        .pointer("/usage")
        .or_else(|| value.pointer("/response/usage"))
        .unwrap_or(value);
    let raw_input_tokens =
        first_u64_at_paths(usage, &["/input_tokens", "/prompt_tokens"]).or_else(|| {
            first_u64_at_paths(
                value,
                &[
                    "/usage/input_tokens",
                    "/usage/prompt_tokens",
                    "/response/usage/input_tokens",
                    "/response/usage/prompt_tokens",
                ],
            )
        });
    // Explicit 0 in an earlier cache-read field (e.g. a relay stubbing
    // `cached_tokens: 0` while reporting the real hit count in DeepSeek's
    // `prompt_cache_hit_tokens`) must fall through instead of masking the
    // real count (cc-switch 5667b287 / 46f19a15).
    let cache_read_tokens = first_nonzero_u64_across(&[
        (
            usage,
            &[
                "/input_tokens_details/cached_tokens",
                "/prompt_tokens_details/cached_tokens",
                "/prompt_cache_hit_tokens",
                // Some OpenAI-compatible relays surface Anthropic-style cache
                // counters at the usage root. Never add bare `cached_tokens`
                // here: that stays Kimi-only via `extra_cache_read_paths`.
                "/cache_read_input_tokens",
            ],
        ),
        (
            value,
            &[
                "/usage/input_tokens_details/cached_tokens",
                "/usage/prompt_tokens_details/cached_tokens",
                "/response/usage/input_tokens_details/cached_tokens",
                "/response/usage/prompt_tokens_details/cached_tokens",
                "/usage/prompt_cache_hit_tokens",
                "/response/usage/prompt_cache_hit_tokens",
                "/usage/cache_read_input_tokens",
                "/response/usage/cache_read_input_tokens",
            ],
        ),
        (value, extra_cache_read_paths),
    ]);
    // Responses API cache writes (AxonHub 94704784) and Chat-compatible aliases.
    // OpenAI/Responses `input_tokens` / `prompt_tokens` are treated as cache-inclusive
    // totals: fresh input = raw - cache_read - cache_write. Providers that already
    // report fresh-only input would undercount if they also emit cache write details.
    let cache_creation_tokens = first_nonzero_u64_across(&[
        (
            usage,
            &[
                "/input_tokens_details/cache_write_tokens",
                "/prompt_tokens_details/cache_write_tokens",
                "/input_tokens_details/cache_creation_tokens",
                "/prompt_tokens_details/cache_creation_tokens",
                // Anthropic-style top-level aliases on OpenAI-compatible relays.
                "/cache_creation_input_tokens",
                "/cache_write_tokens",
            ],
        ),
        (
            value,
            &[
                "/usage/input_tokens_details/cache_write_tokens",
                "/usage/prompt_tokens_details/cache_write_tokens",
                "/response/usage/input_tokens_details/cache_write_tokens",
                "/response/usage/prompt_tokens_details/cache_write_tokens",
                "/usage/input_tokens_details/cache_creation_tokens",
                "/usage/prompt_tokens_details/cache_creation_tokens",
                "/response/usage/input_tokens_details/cache_creation_tokens",
                "/response/usage/prompt_tokens_details/cache_creation_tokens",
                "/usage/cache_creation_input_tokens",
                "/response/usage/cache_creation_input_tokens",
                "/usage/cache_write_tokens",
                "/response/usage/cache_write_tokens",
            ],
        ),
    ]);
    TokenUsage {
        input_tokens: subtract_cache_from_inclusive_input(
            raw_input_tokens,
            cache_read_tokens,
            cache_creation_tokens,
        ),
        output_tokens: first_u64_at_paths(usage, &["/output_tokens", "/completion_tokens"])
            .or_else(|| {
                first_u64_at_paths(
                    value,
                    &[
                        "/usage/output_tokens",
                        "/usage/completion_tokens",
                        "/response/usage/output_tokens",
                        "/response/usage/completion_tokens",
                    ],
                )
            }),
        cache_read_tokens,
        cache_creation_tokens,
        cache_creation_1h_tokens: None,
        envelope_id: extract_envelope_id(GatewayCliKey::Codex, value),
    }
}

fn gemini_usage(value: &Value) -> TokenUsage {
    let usage = value.pointer("/usageMetadata").unwrap_or(value);
    let base_prompt_tokens = first_u64_at_paths(usage, &["/promptTokenCount", "/prompt_tokens"])
        .or_else(|| {
            first_u64_at_paths(
                value,
                &[
                    "/usageMetadata/promptTokenCount",
                    "/response/usageMetadata/promptTokenCount",
                ],
            )
        });
    // Gemini reports server-side tool retrieval tokens (Google Search, URL Context)
    // in `toolUsePromptTokenCount` separately from `promptTokenCount` (AxonHub 84533aba).
    let tool_use_prompt_tokens =
        first_u64_at_paths(usage, &["/toolUsePromptTokenCount"]).or_else(|| {
            first_u64_at_paths(
                value,
                &[
                    "/usageMetadata/toolUsePromptTokenCount",
                    "/response/usageMetadata/toolUsePromptTokenCount",
                ],
            )
        });
    let input_tokens = match (base_prompt_tokens, tool_use_prompt_tokens) {
        (Some(base), Some(tool)) => Some(base.saturating_add(tool)),
        (Some(base), None) => Some(base),
        (None, Some(tool)) => Some(tool),
        (None, None) => None,
    };
    let candidates_tokens = first_u64_at_paths(
        usage,
        &[
            "/candidatesTokenCount",
            "/completion_tokens",
            "/output_tokens",
        ],
    )
    .or_else(|| {
        first_u64_at_paths(
            value,
            &[
                "/usageMetadata/candidatesTokenCount",
                "/response/usageMetadata/candidatesTokenCount",
            ],
        )
    });
    // Thinking tokens are billed as output but are excluded from
    // `candidatesTokenCount`; report them as part of the output total.
    let thoughts_tokens = first_u64_at_paths(usage, &["/thoughtsTokenCount", "/thoughts_tokens"])
        .or_else(|| {
            first_u64_at_paths(
                value,
                &[
                    "/usageMetadata/thoughtsTokenCount",
                    "/response/usageMetadata/thoughtsTokenCount",
                ],
            )
        });
    let output_tokens = match (candidates_tokens, thoughts_tokens) {
        (Some(candidates), Some(thoughts)) => Some(candidates.saturating_add(thoughts)),
        (Some(candidates), None) => Some(candidates),
        (None, Some(thoughts)) => Some(thoughts),
        (None, None) => None,
    };

    let cache_read_tokens =
        first_u64_at_paths(usage, &["/cachedContentTokenCount", "/cache_read_tokens"]).or_else(
            || {
                first_u64_at_paths(
                    value,
                    &[
                        "/usageMetadata/cachedContentTokenCount",
                        "/response/usageMetadata/cachedContentTokenCount",
                    ],
                )
            },
        );

    TokenUsage {
        input_tokens: subtract_cache_from_inclusive_input(input_tokens, cache_read_tokens, None),
        output_tokens,
        cache_read_tokens,
        cache_creation_tokens: None,
        cache_creation_1h_tokens: None,
        envelope_id: extract_envelope_id(GatewayCliKey::Gemini, value),
    }
}

fn json_value_as_u64(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        // Vertex AI serializes protobuf int64 token counts as JSON strings (cc-switch 7d5fb657).
        value.as_str()?.trim().parse::<u64>().ok()
    })
}

fn first_u64_at_paths(value: &Value, paths: &[&str]) -> Option<u64> {
    paths
        .iter()
        .find_map(|path| value.pointer(path).and_then(json_value_as_u64))
}

/// Prefer the first non-zero candidate across groups; fall back to `Some(0)` if
/// every present field was `0`, or `None` if no candidate existed.
fn first_nonzero_u64_across(groups: &[(&Value, &[&str])]) -> Option<u64> {
    let mut saw_zero = false;
    for (root, paths) in groups {
        for path in *paths {
            if let Some(count) = root.pointer(path).and_then(json_value_as_u64) {
                if count > 0 {
                    return Some(count);
                }
                saw_zero = true;
            }
        }
    }
    saw_zero.then_some(0)
}

fn first_i64_at_paths(value: &Value, paths: &[&str]) -> Option<i64> {
    paths
        .iter()
        .find_map(|path| value.pointer(path).and_then(Value::as_i64))
}

fn subtract_cache_from_inclusive_input(
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_creation_tokens: Option<u64>,
) -> Option<u64> {
    input_tokens.map(|tokens| {
        tokens
            .saturating_sub(cache_read_tokens.unwrap_or(0))
            .saturating_sub(cache_creation_tokens.unwrap_or(0))
    })
}

fn max_option(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

#[cfg(test)]
fn take_sse_block(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    let (position, delimiter_len) = find_sse_block_delimiter_with_complete(buffer, true)?;
    let block = buffer[..position].to_vec();
    buffer.drain(..position + delimiter_len);
    Some(block)
}

/// Locate the earliest SSE block delimiter and return its position plus
/// delimiter length. Accepts LF/CRLF/mixed and bare-CR (`\r\r`) framing.
fn find_sse_block_delimiter(bytes: &[u8]) -> Option<(usize, usize)> {
    find_sse_block_delimiter_with_complete(bytes, false)
}

fn find_sse_block_delimiter_with_complete(bytes: &[u8], complete: bool) -> Option<(usize, usize)> {
    let (block_end, next_start) = shared_find_sse_block_delimiter(bytes, complete)?;
    Some((block_end, next_start - block_end))
}

fn parse_sse_data_block(block: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(block);
    let mut data_lines = Vec::new();
    for line in split_sse_lines(&text) {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.strip_prefix(' ').unwrap_or(data);
        if data.trim() == "[DONE]" {
            return None;
        }
        data_lines.push(data);
    }
    if data_lines.is_empty() {
        return None;
    }
    let data = data_lines.join("\n");
    serde_json::from_str::<Value>(&data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_stream_usage_with_cache_tokens() {
        let body = br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":120,"output_tokens":1,"cache_read_input_tokens":40,"cache_creation_input_tokens":8}}}

event: message_delta
data: {"type":"message_delta","usage":{"output_tokens":35}}

"#;

        let usage = from_response_body(GatewayCliKey::Claude, body);

        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.output_tokens, Some(35));
        assert_eq!(usage.cache_read_tokens, Some(40));
        assert_eq!(usage.cache_creation_tokens, Some(8));
        assert_eq!(usage.total_tokens(), Some(203));
    }

    #[test]
    fn sse_usage_collector_treats_anthropic_delta_usage_as_cumulative_snapshot() {
        // Same-protocol passthrough (Claude -> Anthropic-compatible upstream)
        // never reaches the transformer, so the collector itself must apply the
        // cumulative `message_delta` total instead of max-merging it with the
        // `message_start` context estimate.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":26161,\"cache_read_input_tokens\":18000,\"output_tokens\":0}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":6737,\"cache_read_input_tokens\":51968,\"output_tokens\":200}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(6737));
        assert_eq!(usage.cache_read_tokens, Some(51968));
        assert_eq!(usage.output_tokens, Some(200));
    }

    #[test]
    fn sse_usage_collector_equal_delta_input_backfills_zero_start_cache() {
        // Vertex shape: the start repeats the authoritative input with empty
        // cache buckets; only the trailing delta reports the real cache
        // counters. The equal input is not a correction, but it may fill what
        // the start left empty.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25979,\"cache_read_input_tokens\":0,\"output_tokens\":0}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":25979,\"cache_read_input_tokens\":42870,\"output_tokens\":985}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(25979));
        assert_eq!(usage.cache_read_tokens, Some(42870));
        assert_eq!(usage.output_tokens, Some(985));

        // A real start cache measurement is never overwritten by an equal-input
        // tail block.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":25979,\"cache_read_input_tokens\":18000}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":25979,\"cache_read_input_tokens\":100}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(25979));
        assert_eq!(usage.cache_read_tokens, Some(18000));
    }

    #[test]
    fn sse_usage_collector_gemini_multi_chunk_replaces_input_without_doubling_cache() {
        // Gemini reports cumulative prompt tokens where a later chunk can move
        // tokens from fresh input into the cached bucket. Max-merging would
        // keep the early fresh count and add the tail cache count, counting the
        // same prompt twice.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Gemini,
            b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}],\"usageMetadata\":{\"promptTokenCount\":1000,\"cachedContentTokenCount\":0,\"candidatesTokenCount\":10}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Gemini,
            b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"!\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":1000,\"cachedContentTokenCount\":800,\"candidatesTokenCount\":50,\"thoughtsTokenCount\":114}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Gemini);
        assert_eq!(usage.input_tokens, Some(200));
        assert_eq!(usage.cache_read_tokens, Some(800));
        assert_eq!(usage.output_tokens, Some(164));
    }

    #[test]
    fn sse_usage_collector_keeps_start_input_when_delta_reports_placeholder_input() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":120,\"cache_read_input_tokens\":40}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":0,\"cache_read_input_tokens\":0,\"output_tokens\":35}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.cache_read_tokens, Some(40));
        assert_eq!(usage.output_tokens, Some(35));
    }

    #[test]
    fn sse_usage_collector_keeps_converted_stream_totals_over_start_placeholder() {
        // Our own Anthropic writer starts every converted stream with the fixed
        // `1 / 1` placeholder and puts the real totals in `message_delta`. The
        // upstream estimate-correction rule must stay off for those bytes, or
        // the larger final count would be rejected as noise.
        let start = b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0,\"output_tokens\":1}}}\n\n";
        let delta = b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}\n\n";

        let mut converted = SseUsageCollector::with_provider_type_and_origin(None, true);
        converted.push_chunk(GatewayCliKey::Claude, start);
        converted.push_chunk(GatewayCliKey::Claude, delta);
        let usage = converted.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(12));
        assert_eq!(usage.output_tokens, Some(3));

        let mut upstream = SseUsageCollector::default();
        upstream.push_chunk(GatewayCliKey::Claude, start);
        upstream.push_chunk(GatewayCliKey::Claude, delta);
        let usage = upstream.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(1));
    }

    #[test]
    fn sse_usage_collector_ignores_converted_stream_prompt_estimate() {
        // The converted `message_start` carries a client-facing request
        // estimate that can exceed the real prompt count. It must not be
        // recorded, or the larger guess would survive the max-merge.
        let mut converted = SseUsageCollector::with_provider_type_and_origin(None, true);
        converted.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_estimate\",\"usage\":{\"input_tokens\":900,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":0,\"output_tokens\":1}}}\n\n",
        );
        converted.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}\n\n",
        );
        let usage = converted.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(12));
        assert_eq!(usage.output_tokens, Some(3));
        assert_eq!(usage.envelope_id.as_deref(), Some("msg_estimate"));
    }

    #[test]
    fn sse_usage_collector_keeps_increasing_snapshots_after_placeholder_start() {
        // With a zero start every delta is the new cumulative total, even a
        // larger one; rejecting the final 62,765 snapshot would lose almost the
        // whole turn.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":111,\"output_tokens\":3,\"cache_read_input_tokens\":4}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":62765,\"output_tokens\":200,\"cache_read_input_tokens\":9,\"cache_creation_input_tokens\":6}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(62765));
        assert_eq!(usage.cache_read_tokens, Some(9));
        assert_eq!(usage.cache_creation_tokens, Some(6));
        assert_eq!(usage.output_tokens, Some(200));
    }

    #[test]
    fn sse_usage_collector_rejects_stale_anthropic_delta_snapshot() {
        // A larger input in `message_delta` is a stale snapshot (some providers
        // emit intermediate totals); it must not revert the start counts or
        // bring its own cache counters.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":17,\"cache_read_input_tokens\":2,\"cache_creation_input_tokens\":3}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":99,\"cache_read_input_tokens\":88,\"cache_creation_input_tokens\":77,\"output_tokens\":5}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(17));
        assert_eq!(usage.cache_read_tokens, Some(2));
        assert_eq!(usage.cache_creation_tokens, Some(3));
        assert_eq!(usage.output_tokens, Some(5));
    }

    #[test]
    fn sse_usage_collector_repeated_corrected_input_adopts_final_cache() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":26161,\"cache_read_input_tokens\":18000}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":6737,\"output_tokens\":50}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":6737,\"cache_read_input_tokens\":51968,\"output_tokens\":200}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.input_tokens, Some(6737));
        assert_eq!(usage.cache_read_tokens, Some(51968));
        assert_eq!(usage.output_tokens, Some(200));
    }

    #[test]
    fn sse_usage_collector_resets_one_hour_share_with_cumulative_snapshot() {
        // The snapshot's cache-write count replaces the start estimate, so the
        // start's 1h share must not survive and bill the new count at 1.6x.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":26161,\"cache_creation_input_tokens\":5000,\"cache_creation\":{\"ephemeral_1h_input_tokens\":5000}}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":6737,\"cache_read_input_tokens\":51968,\"cache_creation_input_tokens\":1000,\"output_tokens\":200}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.cache_creation_tokens, Some(1000));
        assert_eq!(usage.cache_creation_1h_tokens, Some(0));
    }

    #[test]
    fn sse_usage_collector_does_not_regress_output_tokens_on_lower_snapshot() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":26161}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":6737,\"output_tokens\":200}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"data: {\"type\":\"message_delta\",\"usage\":{\"input_tokens\":6737,\"output_tokens\":0}}\n\n",
        );
        let usage = collector.finish(GatewayCliKey::Claude);
        assert_eq!(usage.output_tokens, Some(200));
    }

    #[test]
    fn parses_moonshot_anthropic_cached_tokens_as_cache_read() {
        let usage = from_response_body_with_provider_type(
            GatewayCliKey::Claude,
            Some("moonshot"),
            br#"{"usage":{"input_tokens":100,"output_tokens":10,"cached_tokens":80}}"#,
        );

        assert_eq!(usage.input_tokens, Some(20));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(80));
        assert_eq!(usage.total_tokens(), Some(110));
    }

    #[test]
    fn parses_kimi_moonshot_style_top_level_cached_tokens() {
        // Moonshot-style OpenAI-compatible upstreams report the cached portion
        // as top-level `usage.cached_tokens` without
        // `prompt_tokens_details.cached_tokens`. Input is treated as a
        // cache-inclusive total: fresh = raw - cached.
        let usage = from_response_body(
            GatewayCliKey::Kimi,
            br#"{"id":"chatcmpl-1","usage":{"prompt_tokens":100,"completion_tokens":10,"cached_tokens":80}}"#,
        );

        assert_eq!(usage.input_tokens, Some(20));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(80));
        assert_eq!(usage.total_tokens(), Some(110));
    }

    #[test]
    fn parses_kimi_nested_response_top_level_cached_tokens() {
        let usage = from_response_body(
            GatewayCliKey::Kimi,
            br#"{"response":{"id":"resp_1","usage":{"prompt_tokens":90,"completion_tokens":12,"cached_tokens":30}}}"#,
        );

        assert_eq!(usage.input_tokens, Some(60));
        assert_eq!(usage.output_tokens, Some(12));
        assert_eq!(usage.cache_read_tokens, Some(30));
    }

    #[test]
    fn non_kimi_openai_usage_ignores_top_level_cached_tokens() {
        let usage = from_response_body(
            GatewayCliKey::Codex,
            br#"{"id":"chatcmpl-1","usage":{"prompt_tokens":100,"completion_tokens":10,"cached_tokens":80}}"#,
        );

        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, None);
    }

    #[test]
    fn openai_usage_reads_top_level_anthropic_cache_fields() {
        // Anthropic-style relays expose cache counters at the usage root
        // instead of OpenAI's `*_tokens_details`. Input stays a
        // cache-inclusive total, so both counters are deducted from prompt.
        let usage = from_response_body(
            GatewayCliKey::Codex,
            br#"{"id":"resp_cache_alias","usage":{"prompt_tokens":100,"completion_tokens":10,"cache_read_input_tokens":30,"cache_creation_input_tokens":8}}"#,
        );
        assert_eq!(usage.input_tokens, Some(62));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(30));
        assert_eq!(usage.cache_creation_tokens, Some(8));
        assert_eq!(usage.total_tokens(), Some(110));

        // `cache_write_tokens` is the Chat-style alias of cache creation.
        let usage = from_response_body(
            GatewayCliKey::Codex,
            br#"{"usage":{"prompt_tokens":50,"completion_tokens":5,"cache_write_tokens":12}}"#,
        );
        assert_eq!(usage.input_tokens, Some(38));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.cache_read_tokens, None);
        assert_eq!(usage.cache_creation_tokens, Some(12));
    }

    #[test]
    fn parses_moonshot_negative_input_cache_discount() {
        let usage = from_response_body_with_provider_type(
            GatewayCliKey::Claude,
            Some("kimi"),
            br#"{"usage":{"input_tokens":-40,"output_tokens":10,"cached_tokens":80}}"#,
        );

        // fresh = signed + 1×cache = -40 + 80 = 40; total = fresh+output+cache = 130
        assert_eq!(usage.input_tokens, Some(40));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(80));
        assert_eq!(usage.total_tokens(), Some(130));
    }

    #[test]
    fn parses_moonshot_positive_input_less_than_cache_as_fresh() {
        // Branch: positive input < cache → treat input as already-fresh (no subtract).
        let usage = from_response_body_with_provider_type(
            GatewayCliKey::Claude,
            Some("moonshot"),
            br#"{"usage":{"input_tokens":30,"output_tokens":5,"cached_tokens":80}}"#,
        );
        assert_eq!(usage.input_tokens, Some(30));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.cache_read_tokens, Some(80));
        assert_eq!(usage.total_tokens(), Some(115));
    }

    #[test]
    fn default_anthropic_usage_keeps_input_tokens_as_fresh_input() {
        let usage = from_response_body_with_provider_type(
            GatewayCliKey::Claude,
            Some("anthropic"),
            br#"{"usage":{"input_tokens":100,"output_tokens":10,"cached_tokens":80}}"#,
        );

        assert_eq!(usage.input_tokens, Some(100));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(80));
        assert_eq!(usage.total_tokens(), Some(190));
    }

    #[test]
    fn parses_openai_stream_usage_with_cached_prompt_tokens() {
        let body = br#"data: {"type":"response.completed","response":{"id":"resp_abc","usage":{"input_tokens":90,"output_tokens":12,"input_tokens_details":{"cached_tokens":30}}}}

data: [DONE]

"#;

        let usage = from_response_body(GatewayCliKey::Codex, body);

        assert_eq!(usage.input_tokens, Some(60));
        assert_eq!(usage.output_tokens, Some(12));
        assert_eq!(usage.cache_read_tokens, Some(30));
        assert_eq!(usage.cache_creation_tokens, None);
        assert_eq!(usage.total_tokens(), Some(102));
        assert_eq!(usage.envelope_id.as_deref(), Some("resp_abc"));
    }

    #[test]
    fn parses_responses_cache_write_tokens_as_cache_creation() {
        // AxonHub 94704784: input_tokens_details.cache_write_tokens.
        let usage = from_response_body(
            GatewayCliKey::Codex,
            br#"{"id":"resp_cw","usage":{"input_tokens":100,"output_tokens":10,"input_tokens_details":{"cached_tokens":20,"cache_write_tokens":8}}}"#,
        );
        // Inclusive OpenAI/Responses semantics: fresh input = 100 - 20 - 8 = 72
        assert_eq!(usage.input_tokens, Some(72));
        assert_eq!(usage.output_tokens, Some(10));
        assert_eq!(usage.cache_read_tokens, Some(20));
        assert_eq!(usage.cache_creation_tokens, Some(8));
        assert_eq!(usage.total_tokens(), Some(110));
        assert_eq!(usage.envelope_id.as_deref(), Some("resp_cw"));
    }

    #[test]
    fn parses_responses_cache_write_only_without_cache_read() {
        let usage = from_response_body(
            GatewayCliKey::Codex,
            br#"{"id":"resp_cw_only","usage":{"input_tokens":50,"output_tokens":5,"input_tokens_details":{"cache_write_tokens":12}}}"#,
        );
        assert_eq!(usage.input_tokens, Some(38));
        assert_eq!(usage.cache_read_tokens, None);
        assert_eq!(usage.cache_creation_tokens, Some(12));
        assert_eq!(usage.total_tokens(), Some(55));
    }

    #[test]
    fn stable_usage_request_id_scopes_non_claude_and_keeps_claude_bare() {
        assert_eq!(
            stable_usage_request_id(
                GatewayCliKey::Claude,
                Some("provider-a"),
                Some("msg_123"),
                "gw-fallback"
            ),
            "SESSION:msg_123"
        );
        assert_eq!(
            stable_usage_request_id(
                GatewayCliKey::Codex,
                Some("provider-a"),
                Some("resp_123"),
                "gw-fallback"
            ),
            "SESSION:codex:provider-a:resp_123"
        );
        assert_eq!(
            stable_usage_request_id(GatewayCliKey::Gemini, Some("p1"), None, "gw-fallback"),
            "gw-fallback"
        );
        assert_eq!(
            stable_usage_request_id(GatewayCliKey::Codex, Some("p1"), Some(""), "gw-fallback"),
            "gw-fallback"
        );
    }

    #[test]
    fn stable_usage_request_id_for_app_type_namespaces_plugin_and_agent_rows() {
        assert_eq!(
            stable_usage_request_id_for_app_type(
                "plugin",
                Some("provider-a"),
                Some("msg_123"),
                "gw-fallback"
            ),
            "SESSION:plugin:provider-a:msg_123"
        );
        assert_eq!(
            stable_usage_request_id_for_app_type(
                "agent:my-cli",
                Some("provider-a"),
                Some("msg_123"),
                "gw-fallback"
            ),
            "SESSION:agent:my-cli:provider-a:msg_123"
        );
        assert_eq!(
            stable_usage_request_id_for_app_type("plugin", None, Some("resp_123"), "gw-fallback"),
            "SESSION:plugin:unknown:resp_123"
        );
        // Only native Claude keeps the bare spelling for session convergence.
        assert_eq!(
            stable_usage_request_id_for_app_type(
                "claude",
                Some("provider-a"),
                Some("msg_123"),
                "gw-fallback"
            ),
            "SESSION:msg_123"
        );
        assert_eq!(
            stable_usage_request_id_for_app_type("plugin", Some("p1"), None, "gw-fallback"),
            "gw-fallback"
        );
    }

    #[test]
    fn extracts_gemini_response_id_as_envelope() {
        let usage = from_response_body(
            GatewayCliKey::Gemini,
            br#"{"responseId":"gemini_1","usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":7}}"#,
        );
        assert_eq!(usage.envelope_id.as_deref(), Some("gemini_1"));
    }

    #[test]
    fn extracts_claude_message_id_as_envelope() {
        let usage = from_response_body(
            GatewayCliKey::Claude,
            br#"{"id":"msg_9","usage":{"input_tokens":1,"output_tokens":2}}"#,
        );
        assert_eq!(usage.envelope_id.as_deref(), Some("msg_9"));
        assert_eq!(
            stable_usage_request_id(
                GatewayCliKey::Claude,
                Some("p"),
                usage.envelope_id.as_deref(),
                "gw-x"
            ),
            "SESSION:msg_9"
        );
    }

    #[test]
    fn parses_gemini_json_usage_metadata() {
        let usage = from_response_body(
            GatewayCliKey::Gemini,
            br#"{"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":7,"cachedContentTokenCount":3}}"#,
        );

        assert_eq!(usage.input_tokens, Some(7));
        assert_eq!(usage.output_tokens, Some(7));
        assert_eq!(usage.cache_read_tokens, Some(3));
        assert_eq!(usage.total_tokens(), Some(17));
    }

    #[test]
    fn gemini_usage_does_not_infer_output_from_total_tokens() {
        let usage = from_response_body(
            GatewayCliKey::Gemini,
            br#"{"usageMetadata":{"promptTokenCount":10,"totalTokenCount":17}}"#,
        );

        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, None);
        assert_eq!(usage.total_tokens(), Some(10));
    }

    #[test]
    fn gemini_usage_adds_thoughts_token_count_to_output() {
        // Gemini bills thinking tokens as output but excludes them from
        // `candidatesTokenCount`, so the reported output must include both.
        let usage = from_response_body(
            GatewayCliKey::Gemini,
            br#"{"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":7,"thoughtsTokenCount":100}}"#,
        );
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(107));

        // Vertex serializes protobuf int64 counts as JSON strings.
        let usage = from_response_body(
            GatewayCliKey::Gemini,
            br#"{"usageMetadata":{"promptTokenCount":"1000","candidatesTokenCount":"50","thoughtsTokenCount":"114"}}"#,
        );
        assert_eq!(usage.input_tokens, Some(1000));
        assert_eq!(usage.output_tokens, Some(164));

        // A thoughts-only snapshot still reports the thinking output.
        let usage = from_response_body(
            GatewayCliKey::Gemini,
            br#"{"usageMetadata":{"promptTokenCount":10,"thoughtsTokenCount":25}}"#,
        );
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(25));
    }

    #[test]
    fn sse_usage_collector_keeps_buffer_bounded() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            &vec![b'a'; MAX_SSE_EVENT_BUFFER_BYTES + 1],
        );
        assert!(collector.buffer.len() <= 3);
        assert!(collector.discarding_oversized_block);
        collector.drain_terminal();
        assert_eq!(collector.terminal_kind(), None);
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"\n\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        assert!(!collector.discarding_oversized_block);
        assert_eq!(collector.terminal_kind(), Some(SseTerminalKind::Success));
    }

    #[test]
    fn served_service_tier_reads_bare_and_nested_envelopes() {
        // Chat / non-streaming Responses put the field at the top level.
        assert_eq!(
            served_service_tier(br#"{"service_tier":"priority"}"#),
            Some("fast")
        );
        assert_eq!(
            served_service_tier(br#"{"service_tier":"fast"}"#),
            Some("fast")
        );
        assert_eq!(
            served_service_tier(br#"{"service_tier":"ultrafast"}"#),
            Some("ultrafast")
        );
        // Responses stream events nest the response snapshot.
        assert_eq!(
            served_service_tier(
                br#"{"type":"response.completed","response":{"service_tier":"priority"}}"#
            ),
            Some("fast")
        );
        // Non-premium / unusable values never bill.
        assert_eq!(served_service_tier(br#"{"service_tier":"default"}"#), None);
        assert_eq!(served_service_tier(br#"{"service_tier":"auto"}"#), None);
        assert_eq!(served_service_tier(br#"{"service_tier":"flex"}"#), None);
        assert_eq!(served_service_tier(br#"{"service_tier":null}"#), None);
        assert_eq!(served_service_tier(br#"{"service_tier":1}"#), None);
        assert_eq!(
            served_service_tier(br#"{"response":{"service_tier":"scale"}}"#),
            None
        );
        assert_eq!(served_service_tier(b"not json"), None);
        assert_eq!(served_service_tier(br#"{"model":"gpt-5.6-sol"}"#), None);
    }

    #[test]
    fn sse_usage_collector_keeps_the_last_confirmed_service_tier() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Codex,
            b"data: {\"type\":\"response.created\",\"response\":{\"service_tier\":\"priority\"}}\n\n",
        );
        assert_eq!(collector.service_tier(), Some("fast"));
        collector.push_chunk(
            GatewayCliKey::Codex,
            b"data: {\"type\":\"response.completed\",\"response\":{\"service_tier\":\"ultrafast\"}}\n\n",
        );
        assert_eq!(collector.service_tier(), Some("ultrafast"));
        // A later unusable echo (`default`) must not erase the confirmed tier.
        collector.push_chunk(
            GatewayCliKey::Codex,
            b"data: {\"type\":\"response.completed\",\"response\":{\"service_tier\":\"default\"}}\n\n",
        );
        assert_eq!(collector.service_tier(), Some("ultrafast"));
        let _ = collector.finish(GatewayCliKey::Codex);
    }

    #[test]
    fn take_sse_block_consumes_physically_earliest_delimiter() {
        // LF event first, CRLF later: must not drain through the later CRLF.
        let mut buffer = b"data: {\"a\":1}\n\ndata: {\"b\":2}\r\n\r\n".to_vec();
        let first = take_sse_block(&mut buffer).expect("first block");
        assert_eq!(String::from_utf8_lossy(&first), "data: {\"a\":1}");
        let second = take_sse_block(&mut buffer).expect("second block");
        assert_eq!(String::from_utf8_lossy(&second), "data: {\"b\":2}");
        assert!(buffer.is_empty());

        // CRLF first, LF later.
        let mut buffer = b"data: {\"c\":3}\r\n\r\ndata: {\"d\":4}\n\n".to_vec();
        let first = take_sse_block(&mut buffer).expect("crlf-first block");
        assert_eq!(String::from_utf8_lossy(&first), "data: {\"c\":3}");
        let second = take_sse_block(&mut buffer).expect("lf-second block");
        assert_eq!(String::from_utf8_lossy(&second), "data: {\"d\":4}");
    }

    #[test]
    fn bare_cr_and_double_cr_blocks_are_framed_and_classified_across_chunks() {
        let stream = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_cr\",\"usage\":{\"input_tokens\":10,\"output_tokens\":4}}}\r\r";
        let split = stream.find("\r\r").expect("delimiter") + 1;
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(GatewayCliKey::Codex, stream.as_bytes()[..split].as_ref());
        assert!(!collector.terminal_event_seen());
        collector.push_chunk(GatewayCliKey::Codex, stream.as_bytes()[split..].as_ref());
        assert!(collector.terminal_event_seen());
        let usage = collector.finish(GatewayCliKey::Codex);
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(4));
        assert_eq!(usage.envelope_id.as_deref(), Some("resp_cr"));

        assert_eq!(
            sse_block_classify_terminal(
                b"event: response.completed\rdata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\r"
            ),
            Some(SseTerminalKind::Success)
        );
        let parsed = parse_sse_data_block(
            b"event: message_delta\rdata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\r",
        )
        .expect("bare CR block data should parse");
        assert_eq!(parsed["usage"]["output_tokens"], 7);

        let mut buffer = b"data: {\"a\":1}\r\revent: ping\rdata: {\"b\":2}\r\rdata: tail".to_vec();
        assert_eq!(
            String::from_utf8_lossy(&take_sse_block(&mut buffer).expect("first cr block")),
            "data: {\"a\":1}"
        );
        assert_eq!(
            String::from_utf8_lossy(&take_sse_block(&mut buffer).expect("second cr block")),
            "event: ping\rdata: {\"b\":2}"
        );
        assert!(take_sse_block(&mut buffer).is_none());
        assert_eq!(buffer, b"data: tail");
    }

    #[test]
    fn sse_usage_collector_parses_mixed_lf_crlf_events() {
        let mut collector = SseUsageCollector::default();
        // First event ends with LF, second with CRLF; wrong priority would merge both.
        collector.push_chunk(
            GatewayCliKey::Codex,
            b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_a\",\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
        );
        collector.push_chunk(
            GatewayCliKey::Codex,
            b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_b\",\"usage\":{\"input_tokens\":90,\"output_tokens\":12,\"input_tokens_details\":{\"cached_tokens\":30}}}}\r\n\r\n",
        );
        let usage = collector.finish(GatewayCliKey::Codex);
        assert_eq!(usage.input_tokens, Some(60));
        assert_eq!(usage.output_tokens, Some(12));
        assert_eq!(usage.cache_read_tokens, Some(30));
        assert_eq!(usage.envelope_id.as_deref(), Some("resp_a"));
    }

    #[test]
    fn sse_block_is_terminal_detects_openai_done_sentinel() {
        assert!(sse_block_is_terminal(b"data: [DONE]\n\n"));
    }

    #[test]
    fn sse_block_is_terminal_detects_anthropic_message_stop_event_field() {
        assert!(sse_block_is_terminal(
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        ));
    }

    #[test]
    fn sse_block_is_terminal_detects_responses_completed_via_json_type_fallback() {
        // Compatible upstreams omit the SSE `event:` field; only JSON `type`.
        assert!(sse_block_is_terminal(
            b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_x\"}}\n\n"
        ));
    }

    #[test]
    fn sse_block_is_terminal_detects_openai_chat_finish_reason() {
        assert!(sse_block_is_terminal(
            b"data: {\"choices\":[{\"finish_reason\":\"stop\",\"delta\":{}}]}\n\n"
        ));
    }

    #[test]
    fn sse_block_is_terminal_ignores_null_finish_reason() {
        assert!(!sse_block_is_terminal(
            b"data: {\"choices\":[{\"finish_reason\":null,\"delta\":{\"content\":\"hi\"}}]}\n\n"
        ));
    }

    #[test]
    fn sse_block_is_terminal_detects_gemini_finish_reason() {
        assert!(sse_block_is_terminal(
            b"data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[{\"text\":\"ok\"}]}}]}\n\n"
        ));
    }

    #[test]
    fn sse_block_is_terminal_detects_mid_stream_error_event() {
        assert!(sse_block_is_terminal(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"overloaded\"}}\n\n"
        ));
    }

    #[test]
    fn sse_block_is_error_event_distinguishes_error_terminal_from_success_terminal() {
        // `error` / `response.failed` end the stream but mark a failure.
        assert!(sse_block_is_error_event(
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"boom\"}}\n\n"
        ));
        assert!(sse_block_is_error_event(
            b"data: {\"type\":\"response.failed\",\"response\":{\"id\":\"r\",\"status\":\"failed\"}}\n\n"
        ));
        // `response.incomplete` / `response.cancelled` are terminal-but-not-success
        // (mirrors upstream.rs:488-494), so they count as error terminals.
        assert!(sse_block_is_error_event(
            b"data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\"}}\n\n"
        ));
        assert!(sse_block_is_error_event(
            b"event: response.cancelled\ndata: {\"type\":\"response.cancelled\",\"response\":{\"id\":\"r\",\"status\":\"canceled\"}}\n\n"
        ));
        // `message_stop` / `response.completed` / `[DONE]` end the stream as a
        // success terminal, not an error terminal.
        assert!(!sse_block_is_error_event(
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        ));
        assert!(!sse_block_is_error_event(
            b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\"}}\n\n"
        ));
        assert!(!sse_block_is_error_event(b"data: [DONE]\n\n"));
    }

    #[test]
    fn sse_usage_collector_tracks_error_event_independently_from_terminal() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"event: message_delta\ndata: {\"type\":\"message_delta\"}\n\n",
        );
        assert!(!collector.terminal_event_seen());
        assert!(!collector.error_event_seen());
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"boom\"}}\n\n",
        );
        assert!(collector.terminal_event_seen());
        assert!(collector.error_event_seen());
    }

    #[test]
    fn sse_block_is_terminal_rejects_delta_events() {
        assert!(!sse_block_is_terminal(
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hello\"}}\n\n"
        ));
        assert!(!sse_block_is_terminal(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n"
        ));
    }

    #[test]
    fn sse_usage_collector_tracks_terminal_event_across_chunks() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n",
        );
        assert!(!collector.terminal_event_seen());
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        assert!(collector.terminal_event_seen());
    }

    #[test]
    fn sse_usage_collector_finish_detects_terminal_in_trailing_buffer() {
        // Terminal event arrives without a trailing blank-line separator, so it
        // stays in the buffer until finish() drains it.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(GatewayCliKey::Codex, b"data: [DONE]");
        assert!(!collector.terminal_event_seen());
        let _ = collector.finish(GatewayCliKey::Codex);
        // finish() consumes self; assert via a fresh collector that sees it.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(GatewayCliKey::Codex, b"data: [DONE]\n\n");
        assert!(collector.terminal_event_seen());
    }

    #[test]
    fn sse_usage_collector_drain_terminal_recovers_unseparated_final_event() {
        // A real stream often ends with the terminal event and immediate EOF,
        // no trailing blank line. push_chunk cannot extract the block, so the
        // verdict must still surface via drain_terminal — otherwise the stream
        // is misclassified as incomplete and the client gets a spurious error.
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n",
        );
        assert!(!collector.terminal_event_seen());
        // Final message_stop arrives without a trailing blank-line separator.
        collector.push_chunk(
            GatewayCliKey::Claude,
            b"event: message_stop\ndata: {\"type\":\"message_stop\"}",
        );
        assert!(
            !collector.terminal_event_seen(),
            "unseparated block must not be parsed by push_chunk"
        );
        collector.drain_terminal();
        assert!(
            collector.terminal_event_seen(),
            "drain_terminal must recover the terminal marker from the residual buffer"
        );
    }

    /// Realistic degenerate framing observed on Codex mirror relays (issue #318):
    /// every event concatenated onto one whitespace-separated line, including
    /// relay-injected `codex.*` events, with no blank-line delimiters at all.
    fn flattened_codex_relay_stream() -> String {
        [
            "event: codex.rate_limits data: {\"type\":\"codex.rate_limits\",\"rate_limits\":{\"allowed\":true}}",
            "event: codex.response.metadata data: {\"type\":\"codex.response.metadata\",\"headers\":{\"x-codex-safety-buffering-enabled\":\"true\"}}",
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_x\",\"status\":\"in_progress\"}}",
            "event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}",
            "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_x\",\"status\":\"completed\",\"usage\":{\"input_tokens\":120,\"output_tokens\":40}}}",
        ]
        .join(" ")
    }

    #[test]
    fn sse_block_classify_terminal_flattened_codex_relay_stream_is_success() {
        assert_eq!(
            sse_block_classify_terminal(flattened_codex_relay_stream().as_bytes()),
            Some(SseTerminalKind::Success)
        );
    }

    #[test]
    fn sse_block_classify_terminal_flattened_stream_without_terminal_is_none() {
        let text = [
            "event: codex.rate_limits data: {\"type\":\"codex.rate_limits\",\"rate_limits\":{\"allowed\":true}}",
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_x\"}}",
            "event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}",
        ]
        .join(" ");
        assert_eq!(sse_block_classify_terminal(text.as_bytes()), None);
    }

    #[test]
    fn sse_block_classify_terminal_flattened_failed_terminal_is_failed() {
        let text = [
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_x\"}}",
            "event: response.failed data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_x\",\"error\":{\"message\":\"boom\"}}}",
        ]
        .join(" ");
        assert_eq!(
            sse_block_classify_terminal(text.as_bytes()),
            Some(SseTerminalKind::Failed)
        );
    }

    #[test]
    fn sse_block_classify_terminal_flattened_done_sentinel_is_success() {
        let text = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]} data: [DONE]";
        assert_eq!(
            sse_block_classify_terminal(text.as_bytes()),
            Some(SseTerminalKind::Success)
        );
    }

    #[test]
    fn sse_block_classify_terminal_flattened_json_with_embedded_event_marker_is_none() {
        // A JSON string value containing an ` event: ` sequence must not be
        // split: the streaming parser consumes the whole value, so the embedded
        // marker never produces a fake terminal.
        let text = "event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"run event: response.completed data: {\\\"type\\\":\\\"response.completed\\\"}\"}";
        assert_eq!(sse_block_classify_terminal(text.as_bytes()), None);
    }

    #[test]
    fn sse_block_classify_terminal_flattened_completed_with_status_incomplete_is_incomplete() {
        let text = "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\"}}";
        assert_eq!(
            sse_block_classify_terminal(text.as_bytes()),
            Some(SseTerminalKind::Incomplete)
        );
    }

    #[test]
    fn large_terminal_event_survives_every_network_chunk_size() {
        let padding = "中文".repeat(90_000);
        let body = format!(
            "event: response.created data: {{\"type\":\"response.created\"}} event: response.completed data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_large\",\"status\":\"completed\",\"note\":\"{padding}\",\"usage\":{{\"input_tokens\":120,\"output_tokens\":40}}}}}}"
        );
        for chunk_size in [1024, 65536, 262144, 300000, body.len()] {
            let mut collector = SseUsageCollector::default();
            for chunk in body.as_bytes().chunks(chunk_size) {
                collector.push_chunk(GatewayCliKey::Codex, chunk);
            }
            collector.drain_terminal();
            assert_eq!(
                collector.terminal_kind(),
                Some(SseTerminalKind::Success),
                "chunk size {chunk_size}"
            );
            let usage = collector.finish(GatewayCliKey::Codex);
            assert_eq!(usage.input_tokens, Some(120), "chunk size {chunk_size}");
            assert_eq!(usage.output_tokens, Some(40), "chunk size {chunk_size}");
        }
    }

    #[test]
    fn flattened_events_with_a_final_blank_line_keep_usage() {
        for delimiter in ["\n\n", "\r\n\r\n"] {
            let body = format!(
                "event: response.created data: {{\"type\":\"response.created\"}} event: response.completed data: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"completed\",\"usage\":{{\"input_tokens\":120,\"output_tokens\":40}}}}}}{delimiter}"
            );
            for chunk_size in [1, 13, body.len()] {
                let mut collector = SseUsageCollector::default();
                for chunk in body.as_bytes().chunks(chunk_size) {
                    collector.push_chunk(GatewayCliKey::Codex, chunk);
                }
                assert_eq!(collector.terminal_kind(), Some(SseTerminalKind::Success));
                let usage = collector.finish(GatewayCliKey::Codex);
                assert_eq!(usage.input_tokens, Some(120), "chunk size {chunk_size}");
                assert_eq!(usage.output_tokens, Some(40), "chunk size {chunk_size}");
            }
        }
    }

    #[test]
    fn partial_flattened_json_does_not_classify_quoted_field_tokens() {
        let partial = b"event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"quoted event: error data: {} unfinished";
        assert_eq!(sse_block_classify_terminal(partial), None);
        assert_eq!(flattened_flush_boundary(partial), 0);
        let mut collector = SseUsageCollector::default();
        collector.observe_chunk(partial);
        collector.drain_terminal();
        assert_eq!(collector.terminal_kind(), None);
        collector.observe_chunk(
            b"\"} event: response.completed data: {\"type\":\"response.completed\"}",
        );
        collector.drain_terminal();
        assert_eq!(collector.terminal_kind(), Some(SseTerminalKind::Success));
    }

    #[test]
    fn flattened_stream_terminal_survives_oversized_single_chunk() {
        // Regression for issue #318: a flattened stream makes the outbound
        // pipeline buffer the whole body and emit it as one oversized final
        // chunk. The old code dropped oversized chunks, so the terminal verdict
        // was lost and every such 200 response was misclassified as incomplete.
        let padding = "x".repeat(MAX_SSE_USAGE_BUFFER_BYTES + 1024);
        let stream = format!(
            "{} {}",
            flattened_codex_relay_stream().replace("\"hello\"", &format!("\"{padding}\"")),
            "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_x\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}"
        );
        let mut collector = SseUsageCollector::default();
        collector.observe_chunk(stream.as_bytes());
        assert_eq!(
            collector.terminal_kind(),
            Some(SseTerminalKind::Success),
            "oversized flattened chunk must still yield its terminal event"
        );
    }

    #[test]
    fn flattened_stream_usage_recovered_from_oversized_single_chunk() {
        let padding = "x".repeat(MAX_SSE_USAGE_BUFFER_BYTES + 1024);
        let stream = format!(
            "{} {}",
            flattened_codex_relay_stream().replace("\"hello\"", &format!("\"{padding}\"")),
            "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_final\",\"status\":\"completed\",\"usage\":{\"input_tokens\":120,\"output_tokens\":40}}}"
        );
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(GatewayCliKey::Codex, stream.as_bytes());
        let usage = collector.finish(GatewayCliKey::Codex);
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.output_tokens, Some(40));
        // First envelope wins (`resp_x` from the head's own response.completed).
        assert_eq!(usage.envelope_id.as_deref(), Some("resp_x"));
    }

    #[test]
    fn flattened_stream_terminal_survives_buffer_overflow_before_trailing_events() {
        // Terminal lands mid-stream; a later oversized chunk overflows the
        // bounded buffer. The pre-discard observation must keep the verdict.
        let padding = "x".repeat(MAX_SSE_USAGE_BUFFER_BYTES);
        let head = flattened_codex_relay_stream();
        let tail = format!(
            "event: codex.event.balance data: {{\"type\":\"codex.event.balance\",\"note\":\"{padding}\"}}"
        );
        let mut collector = SseUsageCollector::default();
        collector.observe_chunk(head.as_bytes());
        assert!(
            collector.terminal_kind().is_none(),
            "a sub-cap flattened head stays in the residual buffer before drain"
        );
        collector.observe_chunk(tail.as_bytes());
        assert_eq!(
            collector.terminal_kind(),
            Some(SseTerminalKind::Success),
            "overflow pre-discard observation must keep the earlier terminal verdict"
        );
    }

    #[test]
    fn flattened_stream_classified_when_streamed_in_small_chunks() {
        // The same flattened stream delivered in small slices: blocks never
        // form, the buffer overflows repeatedly, and the terminal must still
        // surface by the time the collector is drained.
        let stream = flattened_codex_relay_stream();
        let mut collector = SseUsageCollector::default();
        for chunk in stream.as_bytes().chunks(64) {
            collector.observe_chunk(chunk);
        }
        assert!(
            collector.terminal_kind().is_none(),
            "no terminal verdict before drain for an unseparated residual"
        );
        collector.drain_terminal();
        assert_eq!(
            collector.terminal_kind(),
            Some(SseTerminalKind::Success),
            "drain_terminal must classify the flattened residual"
        );
    }

    #[test]
    fn flattened_stream_usage_merged_from_finish_residual() {
        let stream = flattened_codex_relay_stream();
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(GatewayCliKey::Codex, stream.as_bytes());
        let usage = collector.finish(GatewayCliKey::Codex);
        assert_eq!(usage.input_tokens, Some(120));
        assert_eq!(usage.output_tokens, Some(40));
        assert_eq!(usage.envelope_id.as_deref(), Some("resp_x"));
    }

    #[test]
    fn flattened_stream_terminal_found_mid_stream_before_long_tail() {
        // A flattened stream whose `response.completed` is followed by a long
        // relay tail: the tail must not push the terminal out of the window.
        let padding = "y".repeat(MAX_SSE_USAGE_BUFFER_BYTES + 4096);
        let tail = format!(
            "event: codex.event.balance data: {{\"type\":\"codex.event.balance\",\"note\":\"{padding}\"}}"
        );
        let stream = format!("{} {}", flattened_codex_relay_stream(), tail);
        let mut collector = SseUsageCollector::default();
        collector.observe_chunk(stream.as_bytes());
        assert_eq!(
            collector.terminal_kind(),
            Some(SseTerminalKind::Success),
            "terminal before an oversized tail must be found during in-place scan"
        );
    }

    #[test]
    fn flattened_stream_with_line_break_separators_is_classified() {
        // A milder relay quirk: events separated by a single newline but with no
        // blank-line delimiter between events. take_sse_block still never forms
        // a block; the flattened scanner must handle it because a field token at
        // a line start is preceded by whitespace.
        let stream = flattened_codex_relay_stream()
            .split(" event: ")
            .collect::<Vec<_>>()
            .join("\nevent: ");
        assert_eq!(
            sse_block_classify_terminal(stream.as_bytes()),
            Some(SseTerminalKind::Success)
        );
    }

    #[test]
    fn flattened_scanner_survives_adversarial_inputs() {
        // Degenerate or truncated inputs must classify without panicking; a
        // trailing `event:`/`data:` token with no value is simply ignored.
        let inputs: &[&[u8]] = &[
            b"",
            b"data:",
            b"data: ",
            b"event:",
            b"event: ",
            b"event: data: {}",
            b"data: {invalid json",
            b"data: {\"error\":",
            b"event: response.completed data: ",
            b"event: response.completed data: {\"type\":\"response.completed\"",
            b"\xff\xfe data: {}",
            b"data: {} data: [DONE] data: {",
        ];
        for input in inputs {
            let _ = sse_block_classify_terminal(input);
            let mut collector = SseUsageCollector::default();
            collector.push_chunk(GatewayCliKey::Codex, input);
            collector.observe_chunk(input);
            let _ = collector.finish(GatewayCliKey::Codex);
        }
        // Invalid UTF-8 before a genuine terminal still classifies (lossy read);
        // a truncated completed payload stays None instead of guessing Success.
        assert_eq!(
            sse_block_classify_terminal(b"\xff\xfe event: error data: {}"),
            Some(SseTerminalKind::Failed)
        );
        assert_eq!(
            sse_block_classify_terminal(
                b"event: response.completed data: {\"type\":\"response.completed\""
            ),
            None
        );
    }

    #[test]
    fn sse_block_classify_terminal_response_completed_with_status_failed_is_failed() {
        // The gateway's own cross-protocol signal: a `response.completed` event
        // whose payload carries `status=failed` must read as Failed, not Success.
        assert_eq!(
            sse_block_classify_terminal(
                b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"failed\",\"error\":{\"message\":\"boom\"}}}\n\n"
            ),
            Some(SseTerminalKind::Failed)
        );
    }

    #[test]
    fn sse_block_classify_terminal_response_completed_with_status_incomplete_is_incomplete() {
        // `transformer/stream.rs` emits `response.completed` + `status=incomplete`
        // for cross-protocol Responses-incomplete. This must NOT collapse to
        // Completed (the original bug) or Failed.
        assert_eq!(
            sse_block_classify_terminal(
                b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\"}}\n\n"
            ),
            Some(SseTerminalKind::Incomplete)
        );
    }

    #[test]
    fn sse_block_classify_terminal_response_completed_with_status_cancelled_is_canceled() {
        assert_eq!(
            sse_block_classify_terminal(
                b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"cancelled\"}}\n\n"
            ),
            Some(SseTerminalKind::Canceled)
        );
    }

    #[test]
    fn sse_block_classify_terminal_response_incomplete_event_is_incomplete() {
        assert_eq!(
            sse_block_classify_terminal(
                b"event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\"}}\n\n"
            ),
            Some(SseTerminalKind::Incomplete)
        );
    }

    #[test]
    fn sse_block_classify_terminal_top_level_error_field_is_failed() {
        // Aligned with gateway_json_reports_error: a non-null top-level `error`
        // makes this a Failed terminal even with no terminal event name.
        assert_eq!(
            sse_block_classify_terminal(b"data: {\"error\":{\"message\":\"boom\"}}\n\n"),
            Some(SseTerminalKind::Failed)
        );
    }

    #[test]
    fn sse_block_classify_terminal_nested_response_error_is_failed() {
        assert_eq!(
            sse_block_classify_terminal(
                b"data: {\"response\":{\"error\":{\"message\":\"boom\"}}}\n\n"
            ),
            Some(SseTerminalKind::Failed)
        );
    }

    #[test]
    fn sse_block_classify_terminal_top_level_status_failed_is_failed() {
        assert_eq!(
            sse_block_classify_terminal(b"data: {\"status\":\"failed\"}\n\n"),
            Some(SseTerminalKind::Failed)
        );
    }

    #[test]
    fn sse_block_classify_terminal_nested_response_status_incomplete_is_incomplete() {
        assert_eq!(
            sse_block_classify_terminal(b"data: {\"response\":{\"status\":\"incomplete\"}}\n\n"),
            Some(SseTerminalKind::Incomplete)
        );
    }

    #[test]
    fn sse_block_classify_terminal_success_terminals_map_to_success() {
        assert_eq!(
            sse_block_classify_terminal(b"data: [DONE]\n\n"),
            Some(SseTerminalKind::Success)
        );
        assert_eq!(
            sse_block_classify_terminal(
                b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ),
            Some(SseTerminalKind::Success)
        );
        assert_eq!(
            sse_block_classify_terminal(
                b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\"}}\n\n"
            ),
            Some(SseTerminalKind::Success)
        );
    }

    #[test]
    fn sse_block_classify_terminal_delta_events_are_none() {
        assert_eq!(
            sse_block_classify_terminal(
                b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n"
            ),
            None
        );
    }

    /// Regression for issue #318 (2026-09-06): a `response.reasoning_summary_part.done`
    /// delta carries an item-level `"status":"incomplete"` (meaning "this reasoning
    /// part is not the final one"). That top-level `status` must NOT be treated as
    /// a stream-terminal Incomplete, otherwise a healthy stream is misclassified
    /// before the real `response.completed` arrives.
    #[test]
    fn sse_block_classify_terminal_ignores_responses_delta_status_incomplete() {
        let delta = b"event: response.reasoning_summary_part.done data: {\"type\":\"response.reasoning_summary_part.done\",\"status\":\"incomplete\",\"item_id\":\"rs_x\",\"output_index\":0,\"part\":{\"type\":\"summary_text\",\"text\":\"hi\"}}";
        assert_eq!(
            sse_block_classify_terminal(delta),
            None,
            "delta item-level status:incomplete must not be a terminal"
        );
        // Same delta without the `event:` field (JSON `type` fallback path).
        let delta_no_event =
            b"data: {\"type\":\"response.reasoning_summary_part.done\",\"status\":\"incomplete\"}";
        assert_eq!(
            sse_block_classify_terminal(delta_no_event),
            None,
            "JSON-only delta item-level status:incomplete must not be a terminal"
        );
        // A genuine top-level `status:incomplete` on a non-Responses envelope is
        // still recognized (the guard is scoped to `response.*` deltas only).
        assert_eq!(
            sse_block_classify_terminal(b"data: {\"status\":\"incomplete\"}\n\n"),
            Some(SseTerminalKind::Incomplete)
        );
        // A non-standard `response.*` delta carrying `status:"failed"` (no `error`
        // field) is still a genuine failure: only item-level `status:"incomplete"`
        // is suppressed on deltas, never Failed/Canceled.
        assert_eq!(
            sse_block_classify_terminal(
                b"event: response.custom_reject data: {\"type\":\"response.custom_reject\",\"status\":\"failed\",\"reason\":\"policy\"}"
            ),
            Some(SseTerminalKind::Failed)
        );
        assert_eq!(
            sse_block_classify_terminal(
                b"event: response.custom_cancel data: {\"type\":\"response.custom_cancel\",\"status\":\"cancelled\"}"
            ),
            Some(SseTerminalKind::Canceled)
        );
    }

    /// End-to-end guard: a delimiter-free stream larger than the bounded window
    /// whose terminal event straddles the 256 KiB overflow boundary (its JSON
    /// is ~97 KiB, so the overflow flush lands inside it) must still yield
    /// Success and its full usage. The aligned overflow flush
    /// ([`flattened_flush_boundary`]) retains the incomplete terminal JSON and
    /// buffers later chunks until it completes, so the collector itself
    /// recovers the verdict without help — `write_streaming_body`'s snapshot
    /// re-scan remains as a defensive backstop for degenerate streams whose
    /// incomplete tail alone would fill the window.
    #[test]
    fn oversized_completed_json_straddling_overflow_boundary_yields_success() {
        let delta = "event: response.custom_tool_call_input.delta data: {\"type\":\"response.custom_tool_call_input.delta\",\"delta\":\"x\",\"item_id\":\"ctc_1\"} ";
        let mut body = String::new();
        // Start the terminal near 184 KiB (like the real krill relay bodies),
        // and make its JSON ~97 KiB (padding inside a string field) so it
        // straddles the 256 KiB overflow boundary — the exact failure shape.
        while body.len() < 184 * 1024 {
            body.push_str(delta);
        }
        let padding = "x".repeat(97 * 1024);
        body.push_str("event: response.completed data: ");
        body.push_str(&format!(
            "{{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"status\":\"completed\",\"note\":\"{padding}\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":50,\"total_tokens\":150}}}},\"sequence_number\":9}}"
        ));
        let bytes = body.into_bytes();

        // The whole-body flattened scan reliably finds the terminal.
        assert_eq!(
            sse_block_classify_terminal(&bytes),
            Some(SseTerminalKind::Success)
        );

        // The bounded chunked collector recovers the verdict too: the overflow
        // flush cuts after the last complete event and keeps the incomplete
        // terminal JSON buffered until the trailing chunks finish it.
        let mut collector = SseUsageCollector::with_provider_type(None);
        for chunk in bytes.chunks(64 * 1024) {
            collector.observe_chunk(chunk);
        }
        collector.drain_terminal();
        assert_eq!(
            collector.terminal_kind(),
            Some(SseTerminalKind::Success),
            "aligned overflow flush must preserve the straddling terminal event"
        );

        // Usage rides in the same terminal JSON, so it must survive as well.
        let mut collector = SseUsageCollector::with_provider_type(None);
        for chunk in bytes.chunks(64 * 1024) {
            collector.push_chunk(GatewayCliKey::Codex, chunk);
        }
        let usage = collector.finish(GatewayCliKey::Codex);
        assert_eq!(
            usage.total_tokens(),
            Some(150),
            "usage inside the straddling terminal JSON must be recovered"
        );
    }

    /// The overflow flush must cut after the last complete event JSON, so a
    /// complete terminal is observed immediately while an incomplete trailing
    /// event stays buffered; a `data:` sequence inside a JSON string without
    /// leading whitespace is not a field token and must not become a cut point.
    #[test]
    fn flattened_flush_boundary_cuts_after_last_complete_event() {
        let buffer =
            b"event: a data: {\"x\":1} event: b data: {\"y\":2} event: response.completed data: {";
        let complete_prefix = "event: a data: {\"x\":1} event: b data: {\"y\":2}";
        assert_eq!(flattened_flush_boundary(buffer), complete_prefix.len());

        let tricky = b"event: a data: {\"s\":\"nodata: here\"} event: b data: {";
        let tricky_complete = "event: a data: {\"s\":\"nodata: here\"}";
        assert_eq!(
            flattened_flush_boundary(tricky),
            tricky_complete.len(),
            "boundary must skip the in-string non-whitespace-prefixed data: token"
        );

        // No complete event at all: nothing can be flushed safely.
        assert_eq!(flattened_flush_boundary(b"{\"just\":\"json bytes\"}"), 0);
        assert_eq!(flattened_flush_boundary(b"event: a data: {\"cut"), 0);
        assert_eq!(flattened_flush_boundary(b""), 0);
    }

    /// Regression: invalid UTF-8 in the buffered flattened stream must not
    /// panic `flattened_flush_boundary` (issue #318 review). The lossy-string
    /// path made the string longer than the original buffer, so a boundary
    /// computed on it could exceed `buffer.len()` and panic the caller's slice.
    /// Now invalid UTF-8 returns boundary 0 (flush nothing) and the overflow
    /// path observes the raw residual without slicing past its end.
    #[test]
    fn flattened_flush_boundary_invalid_utf8_does_not_panic() {
        let mut buffer: Vec<u8> = Vec::new();
        // A complete event followed by an invalid UTF-8 byte, sized past the
        // 256 KiB overflow threshold so the flush path runs.
        let event = b"event: a data: {\"x\":1} ";
        while buffer.len() < MAX_SSE_USAGE_BUFFER_BYTES {
            buffer.extend_from_slice(event);
        }
        buffer.push(0xff);
        buffer.push(0xfe);
        // No panic; boundary never exceeds the original buffer length.
        let boundary = flattened_flush_boundary(&buffer);
        assert!(
            boundary <= buffer.len(),
            "boundary {boundary} must not exceed buffer len {}",
            buffer.len()
        );

        // The chunked collector itself must not panic on the same input.
        let mut collector = SseUsageCollector::with_provider_type(None);
        collector.observe_chunk(&buffer);
        collector.drain_terminal();
    }

    #[test]
    fn openai_usage_falls_back_to_prompt_cache_hit_tokens_and_skips_stub_zero() {
        let body = serde_json::json!({
            "id": "chatcmpl-ds-1",
            "usage": {
                "prompt_tokens": 1000,
                "completion_tokens": 50,
                "prompt_tokens_details": { "cached_tokens": 0 },
                "prompt_cache_hit_tokens": 800,
                "prompt_cache_miss_tokens": 200
            }
        });
        let parsed = from_response_body(GatewayCliKey::Codex, &serde_json::to_vec(&body).unwrap());
        assert_eq!(parsed.cache_read_tokens, Some(800));
        assert_eq!(parsed.input_tokens, Some(200));
        assert_eq!(parsed.output_tokens, Some(50));

        // Explicit all-zero chain still reports Some(0).
        let all_zero = serde_json::json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 10,
                "prompt_tokens_details": { "cached_tokens": 0 },
                "prompt_cache_hit_tokens": 0
            }
        });
        let parsed_zero = from_response_body(
            GatewayCliKey::Codex,
            &serde_json::to_vec(&all_zero).unwrap(),
        );
        assert_eq!(parsed_zero.cache_read_tokens, Some(0));
        assert_eq!(parsed_zero.input_tokens, Some(100));
    }

    #[test]
    fn gemini_usage_parses_vertex_string_int64_and_adds_tool_use_prompt_tokens() {
        let body = serde_json::json!({
            "responseId": "gem-resp-1",
            "usageMetadata": {
                "promptTokenCount": "1000",
                "toolUsePromptTokenCount": "250",
                "candidatesTokenCount": "120",
                "cachedContentTokenCount": "400"
            }
        });
        let parsed = from_response_body(GatewayCliKey::Gemini, &serde_json::to_vec(&body).unwrap());
        // (1000 + 250) - 400 = 850 fresh input
        assert_eq!(parsed.input_tokens, Some(850));
        assert_eq!(parsed.output_tokens, Some(120));
        assert_eq!(parsed.cache_read_tokens, Some(400));
    }

    #[test]
    fn claude_usage_extracts_ephemeral_1h_cache_creation_tokens() {
        let body = serde_json::json!({
            "id": "msg_1h",
            "usage": {
                "input_tokens": 20,
                "output_tokens": 10,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 1000,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 400,
                    "ephemeral_1h_input_tokens": 600
                }
            }
        });
        let parsed = from_response_body(GatewayCliKey::Claude, &serde_json::to_vec(&body).unwrap());
        assert_eq!(parsed.cache_creation_tokens, Some(1000));
        assert_eq!(parsed.cache_creation_1h_tokens, Some(600));
    }

    #[test]
    fn clinepass_chat_envelope_usage_is_parsed_for_openai_compatible_clis() {
        let envelope = serde_json::json!({
            "success": true,
            "usage": {"prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25},
            "data": {
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "hi"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
            }
        });
        let parsed = from_response_body(
            GatewayCliKey::Workbuddy,
            &serde_json::to_vec(&envelope).unwrap(),
        );
        assert_eq!(parsed.input_tokens, Some(20));
        assert_eq!(parsed.output_tokens, Some(5));

        let data_usage_only = serde_json::json!({
            "success": true,
            "data": {
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": "hi"},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10}
            }
        });
        let parsed = from_response_body(
            GatewayCliKey::Codex,
            &serde_json::to_vec(&data_usage_only).unwrap(),
        );
        assert_eq!(parsed.input_tokens, Some(7));
        assert_eq!(parsed.output_tokens, Some(3));
    }

    #[test]
    fn non_chat_usage_parses_prompt_total_and_input_tokens() {
        let full = serde_json::to_vec(&serde_json::json!({
            "data": [{"embedding": [0.1]}],
            "usage": {"prompt_tokens": 12, "total_tokens": 12}
        }))
        .unwrap();
        let usage = from_non_chat_response_body(&full);
        assert_eq!(usage.input_tokens, Some(12));
        assert_eq!(usage.output_tokens, Some(0));
        assert_eq!(usage.total_tokens(), Some(12));

        let input_only = serde_json::to_vec(&serde_json::json!({
            "answers": {},
            "usage": {"input_tokens": 40, "output_tokens": 5}
        }))
        .unwrap();
        let usage = from_non_chat_response_body(&input_only);
        assert_eq!(usage.input_tokens, Some(40));
        assert_eq!(usage.output_tokens, Some(5));
        assert_eq!(usage.total_tokens(), Some(45));

        let total_only = serde_json::to_vec(&serde_json::json!({
            "usage": {"total_tokens": 33}
        }))
        .unwrap();
        let usage = from_non_chat_response_body(&total_only);
        assert_eq!(usage.input_tokens, Some(33));
        assert_eq!(usage.total_tokens(), Some(33));

        let derived = serde_json::to_vec(&serde_json::json!({
            "usage": {"input_tokens": 10, "total_tokens": 25}
        }))
        .unwrap();
        let usage = from_non_chat_response_body(&derived);
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(15));
        assert_eq!(usage.total_tokens(), Some(25));

        let sse = b"event: image_generation.partial_image\ndata: {\"type\":\"image_generation.partial_image\",\"b64_json\":\"AA\"}\n\n\
event: image_generation.completed\ndata: {\"type\":\"image_generation.completed\",\"b64_json\":\"BB\",\"usage\":{\"input_tokens\":10,\"output_tokens\":90,\"total_tokens\":100}}\n\n";
        let usage = from_non_chat_response_body(sse);
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(90));
        assert_eq!(usage.total_tokens(), Some(100));
    }

    #[test]
    fn image_generation_stream_completed_event_is_terminal_success() {
        let mut collector = SseUsageCollector::default();
        collector.push_chunk(
            GatewayCliKey::OpenCode,
            b"event: image_generation.completed\ndata: {\"type\":\"image_generation.completed\",\"b64_json\":\"BB\",\"usage\":{\"total_tokens\":100,\"input_tokens\":10,\"output_tokens\":90}}\n\n",
        );
        assert_eq!(collector.terminal_kind(), Some(SseTerminalKind::Success));
        let usage = collector.finish(GatewayCliKey::OpenCode);
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(90));
        assert_eq!(usage.total_tokens(), Some(100));

        let mut failed = SseUsageCollector::default();
        failed.push_chunk(
            GatewayCliKey::OpenCode,
            b"event: image_generation.failed\ndata: {\"type\":\"image_generation.failed\",\"error\":{\"message\":\"boom\"}}\n\n",
        );
        assert_eq!(failed.terminal_kind(), Some(SseTerminalKind::Failed));
    }

    #[test]
    fn sse_usage_collector_tracks_gemini_thought_only_and_error_envelopes() {
        const THOUGHT: &str = r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"checking","thought":true}]}}]}"#;
        const ANSWER: &str =
            r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]}}]}"#;
        const USAGE: &str = r#"data: {"candidates":[],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#;
        const ERROR: &str = r#"data: {"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Mock exhausted"}}"#;

        let mut collector = SseUsageCollector::default();
        collector.push_chunk(GatewayCliKey::Gemini, format!("{THOUGHT}\n\n").as_bytes());
        assert!(collector.gemini_thoughts_only());
        assert!(!collector.gemini_sse_error_seen());
        assert_eq!(collector.terminal_kind(), None);

        // Placeholder fields (null / empty / UNSPECIFIED) do not conclude the stream.
        let placeholder = r#"data: {"error":null,"promptFeedback":{"blockReason":null},"candidates":[{"finishReason":""}]}"#;
        collector.push_chunk(
            GatewayCliKey::Gemini,
            format!("{placeholder}\n\n").as_bytes(),
        );
        collector.push_chunk(
            GatewayCliKey::Gemini,
            b"data: {\"candidates\":[{\"finishReason\":\"FINISH_REASON_UNSPECIFIED\"}]}\n\n",
        );
        assert!(collector.gemini_thoughts_only());
        assert_eq!(collector.terminal_kind(), None);

        // An unterminated final usage event is still observed/merged after drain.
        collector.push_chunk(GatewayCliKey::Gemini, USAGE.as_bytes());
        assert_eq!(collector.terminal_kind(), None);
        collector.drain_terminal();
        assert!(collector.gemini_thoughts_only());
        assert_eq!(collector.terminal_kind(), None);
        let usage = collector.finish(GatewayCliKey::Gemini);
        assert_eq!(usage.input_tokens, Some(10));
        assert_eq!(usage.output_tokens, Some(2));

        // Any answer, tool call, finish, block reason or error concludes it.
        for last in [
            ANSWER,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"f","args":{}}}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"thought":true,"functionCall":{"name":"f","args":{}}}]}}]}"#,
            r#"data: {"candidates":[{},{"index":1,"finishReason":"STOP"}]}"#,
            r#"data: {"promptFeedback":{"blockReason":"SAFETY"}}"#,
            ERROR,
        ] {
            let mut collector = SseUsageCollector::default();
            collector.push_chunk(
                GatewayCliKey::Gemini,
                format!("{THOUGHT}\n\n{last}\n\n").as_bytes(),
            );
            assert!(!collector.gemini_thoughts_only(), "{last}");
        }

        // Unterminated final error / STOP events are parsed by drain_terminal.
        let mut error = SseUsageCollector::default();
        error.push_chunk(
            GatewayCliKey::Gemini,
            format!("{THOUGHT}\n\n{ERROR}").as_bytes(),
        );
        error.drain_terminal();
        assert_eq!(error.terminal_kind(), Some(SseTerminalKind::Failed));
        assert!(error.gemini_sse_error_seen());
        assert_eq!(error.gemini_sse_error_code(), Some(429));
        assert!(!error.gemini_thoughts_only());

        let mut stop = SseUsageCollector::default();
        stop.push_chunk(
            GatewayCliKey::Gemini,
            format!("{THOUGHT}\n\ndata: {{\"candidates\":[{{\"finishReason\":\"STOP\"}}]}}")
                .as_bytes(),
        );
        stop.drain_terminal();
        assert_eq!(stop.terminal_kind(), Some(SseTerminalKind::Success));
        assert!(!stop.gemini_thoughts_only());
        assert!(!stop.gemini_sse_error_seen());

        // A later valid error code wins over an earlier one; error without a
        // valid 4xx/5xx code still counts as seen but leaves code unset.
        let mut errors = SseUsageCollector::default();
        errors.push_chunk(
            GatewayCliKey::Gemini,
            b"data: {\"error\":{\"code\":500,\"message\":\"one\"}}\n\ndata: {\"error\":{\"code\":503,\"message\":\"two\"}}\n\n",
        );
        assert!(errors.gemini_sse_error_seen());
        assert_eq!(errors.gemini_sse_error_code(), Some(503));
        let mut code_missing = SseUsageCollector::default();
        code_missing.push_chunk(
            GatewayCliKey::Gemini,
            b"data: {\"error\":{\"message\":\"no code\"}}\n\n",
        );
        assert!(code_missing.gemini_sse_error_seen());
        assert_eq!(code_missing.gemini_sse_error_code(), None);
    }

    #[test]
    fn sse_usage_collector_drains_unterminated_gemini_terminal_for_existing_callers() {
        let mut collector = SseUsageCollector::default();
        collector.observe_chunk(b"data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}");
        assert_eq!(collector.terminal_kind(), None);
        collector.drain_terminal();
        assert_eq!(collector.terminal_kind(), Some(SseTerminalKind::Success));
    }
}
