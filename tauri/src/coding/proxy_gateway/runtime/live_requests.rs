//! Pure in-memory registry of gateway requests that are still in flight.
//!
//! The registry is the only source of the live request list: nothing here is
//! persisted. A [`LiveRequestGuard`] is created when a business request enters
//! routing, updated as it moves through provider selection / retries / first
//! output, and removed when the request has been written to
//! `proxy_request_logs` (or dropped, which covers cancellations and gateway
//! shutdown). Every mutation emits the full sorted snapshot through the
//! `gateway-live-requests-changed` event.
//!
//! The guard's `trace_id` must be identical to the final
//! `proxy_request_logs.request_id`. The entrance pre-generates it and
//! observability reuses it as the usage-id fallback; when the final id is
//! derived from the upstream envelope instead, observability retags the live
//! entry before removing it.

use super::super::types::{
    GatewayLiveRequestItem, GatewayLiveRequestPhase, GatewayRequestKind, GatewayRequestTransport,
    GatewayUsageTool,
};
use crate::host::{AppHandle, Emitter};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Emitted with the full `Vec<GatewayLiveRequestItem>` snapshot on every change.
pub(super) const LIVE_REQUESTS_EVENT: &str = "gateway-live-requests-changed";

/// Everything known about a request before provider selection.
#[derive(Debug, Clone)]
pub(super) struct LiveRequestInit {
    pub trace_id: String,
    pub cli_key: Option<GatewayUsageTool>,
    pub app_type: String,
    pub route_name: String,
    pub method: String,
    pub path: String,
    pub requested_model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
    pub request_kind: GatewayRequestKind,
    pub transport: GatewayRequestTransport,
    pub phase: GatewayLiveRequestPhase,
    pub is_streaming: bool,
    pub client_ip: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Default)]
struct RegistryState {
    entries: HashMap<String, GatewayLiveRequestItem>,
    app_handle: Option<AppHandle>,
}

pub(super) struct LiveRequestRegistry {
    state: Mutex<RegistryState>,
}

impl LiveRequestRegistry {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(RegistryState::default()),
        }
    }

    /// Attach the app handle used to emit change events. Contexts built without
    /// one (tests, in-process connectivity checks) still track requests.
    pub(super) fn set_app_handle(&self, app_handle: AppHandle) {
        if let Ok(mut state) = self.state.lock() {
            state.app_handle = Some(app_handle);
        }
    }

    pub(super) fn begin(self: &Arc<Self>, init: LiveRequestInit) -> Arc<LiveRequestGuard> {
        let now = now_millis();
        let trace_id = init.trace_id.clone();
        let item = GatewayLiveRequestItem {
            trace_id: trace_id.clone(),
            cli_key: init.cli_key,
            app_type: init.app_type,
            provider_id: None,
            provider_name: None,
            route_name: init.route_name,
            method: init.method,
            path: init.path,
            requested_model: init.requested_model,
            upstream_model: None,
            upstream_model_name: None,
            reasoning_effort: init.reasoning_effort,
            service_tier: init.service_tier,
            request_kind: init.request_kind,
            transport: init.transport,
            phase: init.phase,
            started_at_ms: now,
            phase_started_at_ms: now,
            first_token_ms: None,
            attempt_count: 0,
            is_streaming: init.is_streaming,
            client_ip: init.client_ip,
            user_agent: init.user_agent,
            auth_outcome: None,
            api_key_name: None,
        };
        if let Ok(mut state) = self.state.lock() {
            state.entries.insert(trace_id.clone(), item);
        }
        self.emit_snapshot();
        Arc::new(LiveRequestGuard {
            registry: self.clone(),
            trace_id: Mutex::new(trace_id),
            finished: AtomicBool::new(false),
        })
    }

    /// Current snapshot, newest request first.
    pub(super) fn snapshot(&self) -> Vec<GatewayLiveRequestItem> {
        let Ok(state) = self.state.lock() else {
            return Vec::new();
        };
        sorted_snapshot(&state.entries)
    }

    /// Drop every entry and publish the empty list (gateway stopped/restarted).
    pub(super) fn clear(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.entries.clear();
        }
        self.emit_snapshot();
    }

    fn update(&self, trace_id: &str, mutate: impl FnOnce(&mut GatewayLiveRequestItem) -> bool) {
        let changed = match self.state.lock() {
            Ok(mut state) => match state.entries.get_mut(trace_id) {
                Some(item) => mutate(item),
                None => false,
            },
            Err(_) => false,
        };
        if changed {
            self.emit_snapshot();
        }
    }

    fn remove(&self, trace_id: &str) {
        let removed = match self.state.lock() {
            Ok(mut state) => state.entries.remove(trace_id).is_some(),
            Err(_) => false,
        };
        if removed {
            self.emit_snapshot();
        }
    }

    fn retag(&self, old_trace_id: &str, new_trace_id: &str) {
        let moved = match self.state.lock() {
            Ok(mut state) => match state.entries.remove(old_trace_id) {
                Some(mut item) => {
                    item.trace_id = new_trace_id.to_string();
                    state.entries.insert(new_trace_id.to_string(), item);
                    true
                }
                None => false,
            },
            Err(_) => false,
        };
        if moved {
            self.emit_snapshot();
        }
    }

    fn emit_snapshot(&self) {
        let (app_handle, snapshot) = match self.state.lock() {
            Ok(state) => (state.app_handle.clone(), sorted_snapshot(&state.entries)),
            Err(_) => return,
        };
        let Some(app_handle) = app_handle else {
            return;
        };
        if let Err(error) = app_handle.emit(LIVE_REQUESTS_EVENT, snapshot) {
            log::warn!("Failed to emit gateway live request snapshot: {error}");
        }
    }
}

/// RAII handle for one in-flight request. Dropping without `finish()` removes
/// the entry, so cancellations, early returns and gateway shutdowns never leave
/// a stuck row behind.
pub(super) struct LiveRequestGuard {
    registry: Arc<LiveRequestRegistry>,
    trace_id: Mutex<String>,
    finished: AtomicBool,
}

impl LiveRequestGuard {
    /// The trace id this entry is currently filed under.
    pub(super) fn trace_id(&self) -> String {
        self.trace_id
            .lock()
            .map(|trace_id| trace_id.clone())
            .unwrap_or_default()
    }

    /// Adopt the final usage id once observability has resolved it, so the live
    /// row and the persisted row share one `trace_id`.
    pub(super) fn retag(&self, trace_id: &str) {
        let trace_id = trace_id.trim();
        if trace_id.is_empty() || self.finished.load(Ordering::SeqCst) {
            return;
        }
        let old_trace_id = {
            let Ok(mut current) = self.trace_id.lock() else {
                return;
            };
            if current.as_str() == trace_id {
                return;
            }
            std::mem::replace(&mut *current, trace_id.to_string())
        };
        self.registry.retag(&old_trace_id, trace_id);
    }

    pub(super) fn set_phase(&self, phase: GatewayLiveRequestPhase) {
        self.update(|item| {
            if item.phase == phase {
                return false;
            }
            item.phase = phase;
            item.phase_started_at_ms = now_millis();
            true
        });
    }

    /// A new upstream attempt is about to be sent to `provider_id`.
    pub(super) fn note_attempt_start(
        &self,
        provider_id: &str,
        provider_name: &str,
        upstream_model: &str,
        upstream_model_name: Option<&str>,
        attempt_count: u32,
    ) {
        self.update(|item| {
            let mut changed = false;
            if item.provider_id.as_deref() != Some(provider_id) {
                item.provider_id = Some(provider_id.to_string());
                changed = true;
            }
            if item.provider_name.as_deref() != Some(provider_name) {
                item.provider_name = Some(provider_name.to_string());
                changed = true;
            }
            if item.upstream_model.as_deref() != Some(upstream_model) {
                item.upstream_model = Some(upstream_model.to_string());
                changed = true;
            }
            let normalized_model_name = upstream_model_name
                .map(str::trim)
                .filter(|name| !name.is_empty());
            if item.upstream_model_name.as_deref() != normalized_model_name {
                item.upstream_model_name = normalized_model_name.map(str::to_string);
                changed = true;
            }
            if item.attempt_count != attempt_count {
                item.attempt_count = attempt_count;
                changed = true;
            }
            if item.phase != GatewayLiveRequestPhase::Waiting {
                item.phase = GatewayLiveRequestPhase::Waiting;
                item.phase_started_at_ms = now_millis();
                changed = true;
            }
            changed
        });
    }

    /// A retry / failover delay is about to start.
    pub(super) fn note_retrying(&self) {
        self.set_phase(GatewayLiveRequestPhase::Retrying);
    }

    /// The upstream produced its first semantically meaningful output.
    pub(super) fn note_first_token(&self, first_token_ms: u64) {
        self.update(|item| {
            let mut changed = false;
            if item.first_token_ms != Some(first_token_ms) {
                item.first_token_ms = Some(first_token_ms);
                changed = true;
            }
            if item.phase != GatewayLiveRequestPhase::Streaming {
                item.phase = GatewayLiveRequestPhase::Streaming;
                item.phase_started_at_ms = now_millis();
                changed = true;
            }
            changed
        });
    }

    /// Record the authentication outcome and API key name snapshot once the
    /// route layer has resolved them.
    pub(super) fn note_auth_outcome(
        &self,
        auth_outcome: Option<&str>,
        api_key_name: Option<&str>,
    ) {
        self.update(|item| {
            let mut changed = false;
            if item.auth_outcome.as_deref() != auth_outcome {
                item.auth_outcome = auth_outcome.map(str::to_string);
                changed = true;
            }
            if item.api_key_name.as_deref() != api_key_name {
                item.api_key_name = api_key_name.map(str::to_string);
                changed = true;
            }
            changed
        });
    }

    /// Remove the entry and publish the new snapshot.
    pub(super) fn finish(&self) {
        if self.finished.swap(true, Ordering::SeqCst) {
            return;
        }
        self.registry.remove(&self.trace_id());
    }

    fn update(&self, mutate: impl FnOnce(&mut GatewayLiveRequestItem) -> bool) {
        if self.finished.load(Ordering::SeqCst) {
            return;
        }
        self.registry.update(&self.trace_id(), mutate);
    }
}

impl Drop for LiveRequestGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

impl std::fmt::Debug for LiveRequestGuard {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveRequestGuard")
            .field("trace_id", &self.trace_id())
            .field("finished", &self.finished.load(Ordering::SeqCst))
            .finish()
    }
}

fn sorted_snapshot(
    entries: &HashMap<String, GatewayLiveRequestItem>,
) -> Vec<GatewayLiveRequestItem> {
    let mut items: Vec<GatewayLiveRequestItem> = entries.values().cloned().collect();
    items.sort_by(|left, right| {
        right
            .started_at_ms
            .cmp(&left.started_at_ms)
            .then_with(|| left.trace_id.cmp(&right.trace_id))
    });
    items
}

fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Everything the initial live row needs from the client body.
///
/// The four fields used to be extracted by four helpers that each deserialized
/// the complete body, so a large context was parsed four times before routing
/// even began. One `Value` now feeds every field.
pub(super) struct LiveRequestBodyHints {
    /// Best-effort `model`: JSON body first, then the Gemini path form
    /// (`/v1beta/models/<model>:generateContent`).
    pub requested_model: Option<String>,
    /// Best-effort reasoning effort from the client body (all four protocol
    /// dialects). The authoritative value is read from the final upstream body
    /// by observability; this only feeds the live row.
    pub reasoning_effort: Option<String>,
    /// Best-effort billed service tier from the client body.
    pub service_tier: Option<String>,
    /// Whether the client asked for a streamed response.
    pub is_streaming: bool,
}

impl LiveRequestBodyHints {
    /// Parse `body` exactly once and read every hint from that one document.
    pub(super) fn extract(body: &[u8], forwarded_path: &str, request_path: &str) -> Self {
        let (forwarded_route_path, _) = super::routes::split_request_target(forwarded_path);
        let is_responses_api = matches!(
            forwarded_route_path.as_str(),
            "/v1/responses" | "/v1/responses/compact"
        );
        let value = serde_json::from_slice::<Value>(body).ok();
        let requested_model = value
            .as_ref()
            .and_then(super::upstream::extract_model_from_json_value)
            .or_else(|| super::upstream::extract_gemini_model_from_path(forwarded_path));
        let reasoning_effort = value
            .as_ref()
            .and_then(|value| reasoning_effort_from_value(value, is_responses_api));
        let service_tier = value.as_ref().and_then(service_tier_from_value);
        // Path-based streaming markers stay authoritative even when the body is
        // not JSON, matching the previous helper's fallback.
        let is_streaming = value
            .as_ref()
            .is_some_and(|value| value.get("stream").and_then(Value::as_bool) == Some(true))
            || request_path.contains("streamGenerateContent")
            || request_path.contains("alt=sse");
        Self {
            requested_model,
            reasoning_effort,
            service_tier,
            is_streaming,
        }
    }
}

fn reasoning_effort_from_value(value: &Value, is_responses_api: bool) -> Option<String> {
    // Codex records a mid-session effort change only as a trailing
    // `configuration_update` input item, leaving the top-level value at the
    // session start; prefer the latest update for live rows.
    if is_responses_api {
        if let Some(effort) =
            super::compat::codex_responses::codex_configuration_update_effort(value)
                .map(str::trim)
                .filter(|effort| !effort.is_empty())
                .map(str::to_ascii_lowercase)
        {
            if effort == "disabled" {
                return Some("persistent".to_string());
            }
            return Some(effort);
        }
    }
    [
        "/reasoning/effort",
        "/reasoning_effort",
        "/output_config/effort",
        "/generationConfig/thinkingConfig/thinkingLevel",
        "/generation_config/thinking_config/thinking_level",
    ]
    .iter()
    .find_map(|path| {
        let effort = value
            .pointer(path)?
            .as_str()
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
            .map(str::to_ascii_lowercase)?;
        // On the Responses API `disabled` is the wire spelling of Codex's
        // persistent tier (openai/codex#40799); Chat/Anthropic/Gemini keep
        // their own `disabled` meaning.
        if is_responses_api && *path == "/reasoning/effort" && effort == "disabled" {
            return Some("persistent".to_string());
        }
        Some(effort)
    })
}

fn service_tier_from_value(value: &Value) -> Option<String> {
    value
        .pointer("/service_tier")
        .and_then(Value::as_str)
        .and_then(super::super::types::normalize_service_tier)
        .map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init(trace_id: &str, started_phase: GatewayLiveRequestPhase) -> LiveRequestInit {
        LiveRequestInit {
            trace_id: trace_id.to_string(),
            cli_key: Some(GatewayUsageTool::Claude),
            app_type: "claude".to_string(),
            route_name: "anthropic".to_string(),
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            requested_model: Some("claude-sonnet".to_string()),
            reasoning_effort: Some("high".to_string()),
            service_tier: None,
            request_kind: GatewayRequestKind::Request,
            transport: GatewayRequestTransport::Http,
            phase: started_phase,
            is_streaming: true,
            client_ip: None,
            user_agent: None,
        }
    }

    fn registry() -> Arc<LiveRequestRegistry> {
        Arc::new(LiveRequestRegistry::new())
    }

    #[test]
    fn a_guard_registers_updates_and_removes_its_request() {
        let registry = registry();
        let guard = registry.begin(init("gw-1", GatewayLiveRequestPhase::Connecting));

        let snapshot = registry.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].trace_id, "gw-1");
        assert_eq!(snapshot[0].phase, GatewayLiveRequestPhase::Connecting);
        assert_eq!(
            snapshot[0].requested_model.as_deref(),
            Some("claude-sonnet")
        );
        assert_eq!(snapshot[0].attempt_count, 0);

        guard.note_attempt_start(
            "provider-a",
            "Provider A",
            "upstream-model",
            Some("Upstream Model Alias"),
            1,
        );
        let snapshot = registry.snapshot();
        assert_eq!(snapshot[0].phase, GatewayLiveRequestPhase::Waiting);
        assert_eq!(snapshot[0].provider_id.as_deref(), Some("provider-a"));
        assert_eq!(snapshot[0].provider_name.as_deref(), Some("Provider A"));
        assert_eq!(
            snapshot[0].upstream_model.as_deref(),
            Some("upstream-model")
        );
        assert_eq!(
            snapshot[0].upstream_model_name.as_deref(),
            Some("Upstream Model Alias")
        );
        assert_eq!(snapshot[0].attempt_count, 1);

        guard.note_first_token(120);
        let snapshot = registry.snapshot();
        assert_eq!(snapshot[0].phase, GatewayLiveRequestPhase::Streaming);
        assert_eq!(snapshot[0].first_token_ms, Some(120));

        guard.finish();
        assert!(registry.snapshot().is_empty());
        // A second finish (or the Drop afterwards) is a no-op.
        guard.finish();
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn dropping_an_unfinished_guard_removes_the_entry() {
        let registry = registry();
        {
            let _guard = registry.begin(init("gw-drop", GatewayLiveRequestPhase::Waiting));
            assert_eq!(registry.snapshot().len(), 1);
        }
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn a_phase_change_updates_the_phase_timestamp_but_a_same_phase_update_does_not() {
        let registry = registry();
        let guard = registry.begin(init("gw-phase", GatewayLiveRequestPhase::Connecting));
        let started = registry.snapshot()[0].phase_started_at_ms;

        std::thread::sleep(std::time::Duration::from_millis(2));
        guard.set_phase(GatewayLiveRequestPhase::Connecting);
        assert_eq!(registry.snapshot()[0].phase_started_at_ms, started);

        std::thread::sleep(std::time::Duration::from_millis(2));
        guard.note_retrying();
        let snapshot = registry.snapshot()[0].clone();
        assert_eq!(snapshot.phase, GatewayLiveRequestPhase::Retrying);
        assert!(snapshot.phase_started_at_ms > started);
    }

    #[test]
    fn retag_moves_the_entry_so_the_live_and_final_ids_match() {
        let registry = registry();
        let guard = registry.begin(init("gw-live", GatewayLiveRequestPhase::Waiting));

        guard.retag("SESSION:codex:provider:resp_1");

        let snapshot = registry.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].trace_id, "SESSION:codex:provider:resp_1");
        assert_eq!(guard.trace_id(), "SESSION:codex:provider:resp_1");

        guard.finish();
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn snapshots_are_sorted_newest_first() {
        let registry = registry();
        let older = registry.begin(init("gw-older", GatewayLiveRequestPhase::Waiting));
        std::thread::sleep(std::time::Duration::from_millis(2));
        let newer = registry.begin(init("gw-newer", GatewayLiveRequestPhase::Waiting));

        let snapshot = registry.snapshot();
        assert_eq!(
            snapshot
                .iter()
                .map(|item| item.trace_id.as_str())
                .collect::<Vec<_>>(),
            vec!["gw-newer", "gw-older"]
        );

        newer.finish();
        older.finish();
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn clear_removes_every_entry() {
        let registry = registry();
        let first = registry.begin(init("gw-a", GatewayLiveRequestPhase::Waiting));
        let second = registry.begin(init("gw-b", GatewayLiveRequestPhase::Waiting));

        registry.clear();
        assert!(registry.snapshot().is_empty());

        // Guards finished afterwards must not resurrect anything.
        first.finish();
        second.finish();
        assert!(registry.snapshot().is_empty());
    }

    #[test]
    fn body_hints_extract_every_field_from_a_single_parse() {
        let hints = LiveRequestBodyHints::extract(
            br#"{"model":"claude-sonnet-4","reasoning":{"effort":"XHigh"},"service_tier":"priority","stream":true}"#,
            "/anthropic/v1/messages",
            "/anthropic/v1/messages",
        );
        assert_eq!(hints.requested_model.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(hints.reasoning_effort.as_deref(), Some("xhigh"));
        assert_eq!(hints.service_tier.as_deref(), Some("fast"));
        assert!(hints.is_streaming);

        // The Gemini path form supplies the model when the body has none.
        let hints = LiveRequestBodyHints::extract(
            b"{}",
            "/v1beta/models/gemini-3-pro:generateContent",
            "/v1beta/models/gemini-3-pro:streamGenerateContent",
        );
        assert_eq!(hints.requested_model.as_deref(), Some("gemini-3-pro"));
        assert_eq!(hints.reasoning_effort, None);
        assert_eq!(hints.service_tier, None);
        assert!(hints.is_streaming);

        let hints = LiveRequestBodyHints::extract(b"{}", "/v1/messages", "/v1/messages");
        assert_eq!(hints.requested_model, None);
        assert_eq!(hints.reasoning_effort, None);
        assert_eq!(hints.service_tier, None);
        assert!(!hints.is_streaming);

        // Undecodable bodies keep the path-based streaming verdict.
        assert!(
            LiveRequestBodyHints::extract(b"not json", "/v1/messages", "/v1/messages?alt=sse")
                .is_streaming
        );
    }

    #[test]
    fn body_hints_normalize_responses_disabled_effort_to_persistent() {
        let effort = |body: &[u8], forwarded_path: &str| {
            LiveRequestBodyHints::extract(body, forwarded_path, forwarded_path).reasoning_effort
        };
        // Responses `disabled` is the wire spelling of Codex's persistent tier.
        assert_eq!(
            effort(br#"{"reasoning":{"effort":"disabled"}}"#, "/v1/responses").as_deref(),
            Some("persistent")
        );
        assert_eq!(
            effort(
                br#"{"reasoning":{"effort":" Disabled "}}"#,
                "/v1/responses?trace=1"
            )
            .as_deref(),
            Some("persistent")
        );
        assert_eq!(
            effort(
                br#"{"reasoning":{"effort":"disabled"}}"#,
                "/v1/responses/compact"
            )
            .as_deref(),
            Some("persistent")
        );
        // Only `/reasoning/effort` and only Responses routes are normalized.
        assert_eq!(
            effort(br#"{"reasoning_effort":"disabled"}"#, "/v1/responses").as_deref(),
            Some("disabled")
        );
        assert_eq!(
            effort(
                br#"{"reasoning":{"effort":"disabled"}}"#,
                "/v1/chat/completions"
            )
            .as_deref(),
            Some("disabled")
        );
        assert_eq!(
            effort(
                br#"{"reasoning_effort":"disabled"}"#,
                "/v1/chat/completions"
            )
            .as_deref(),
            Some("disabled")
        );
        assert_eq!(
            effort(
                br#"{"output_config":{"effort":"disabled"}}"#,
                "/v1/messages"
            )
            .as_deref(),
            Some("disabled")
        );
    }

    #[test]
    fn body_hints_prefer_latest_configuration_update_effort() {
        let effort = |body: &[u8], forwarded_path: &str| {
            LiveRequestBodyHints::extract(body, forwarded_path, forwarded_path).reasoning_effort
        };
        let with_updates = br#"{
            "reasoning": {"effort": "medium"},
            "input": [
                {"type": "configuration_update", "reasoning": {"effort": "high"}},
                {"type": "configuration_update", "reasoning": {"effort": " Low "}}
            ]
        }"#;
        assert_eq!(
            effort(with_updates, "/v1/responses").as_deref(),
            Some("low")
        );
        assert_eq!(
            effort(with_updates, "/v1/responses/compact").as_deref(),
            Some("low")
        );
        // Responses `disabled` is the wire spelling of Codex's persistent tier.
        assert_eq!(
            effort(
                br#"{"reasoning":{"effort":"medium"},"input":[{"type":"configuration_update","reasoning":{"effort":"disabled"}}]}"#,
                "/v1/responses"
            )
            .as_deref(),
            Some("persistent")
        );
        // Empty trailing updates are ignored and the top-level effort wins.
        assert_eq!(
            effort(
                br#"{"reasoning":{"effort":"medium"},"input":[{"type":"configuration_update","reasoning":{"effort":" "}}]}"#,
                "/v1/responses"
            )
            .as_deref(),
            Some("medium")
        );
        // Non-Responses routes never read configuration_update items.
        assert_eq!(
            effort(with_updates, "/v1/messages").as_deref(),
            Some("medium")
        );
    }
}
