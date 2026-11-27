use super::compat::codex_aux_response::{build_aux_sse, shape_aux_response};
use super::compat::codex_aux_task::{classify_codex_aux_task, CodexAuxTask};
use super::compat::codex_remote_compaction::{
    self as codex_remote_compaction, RemoteCompactionCompat, COMPACTION_MODE_FALLBACK,
    COMPACTION_MODE_LOCAL, COMPACTION_MODE_NATIVE, COMPACTION_MODE_SIMULATED,
};
use super::compat::codex_responses::{
    apply_third_party_native_responses_request_compat,
    strip_reasoning_summary_delivery_stream_option, wrap_late_arguments_repair_sse_stream,
};
use super::compat::codex_responses_compact::{
    CodexResponsesCompactCompat, CODEX_RESPONSES_COMPACT_COMPAT_HEADER,
};
use super::compat::provider_kind::ProviderBodyCompat;
use super::compat::xai_responses::{
    apply_xai_responses_passthrough, namespace_restore_map, restore_xai_responses_value,
    rewrite_xai_hosted_web_search_tool_choice, wrap_namespace_restore_sse_stream, NamespacedName,
};
use super::content_encoding::{
    get_content_encoding_from_header_map, maybe_decompress_encoded_body,
    strip_decoded_entity_headers, MAX_DECOMPRESSED_BODY_BYTES,
};
use super::header_preserving_client::{
    append_preserved_header, append_preserved_header_value, global_hyper_client,
    send_header_preserving_request, HeaderPreservingResponse, PreservedHeader,
};
use super::http_io::{
    empty_response, json_response, DebugBodyStream, DebugHttpRequest, DebugHttpResponse,
    SharedBodySnapshot,
};
use super::middleware::{
    BillingHeaderCchMiddleware, EnsureMaxTokensMiddleware, Middleware, PipelineContext,
};
use super::pipeline::Pipeline;
use super::providers::{
    resolve_aggregate_route_with_selection, AggregateRoute, GatewayProviderSelection,
    ProviderAuthStrategy, UpstreamModelMapping, UpstreamProvider,
};
use super::routes::{
    build_target_url, match_gateway_route, match_plugin_route, split_request_target, GatewayRoute,
    PluginRoute, PluginRouteKind,
};
use super::side_stores::{
    record_gemini_sse_stream, record_responses_sse_stream, GeminiShadowSessionKey,
};
use super::GatewayRuntimeContext;
use super::{cache_injector, thinking_budget};
use crate::coding::proxy_gateway::model_health::{self, GatewayFailureKind};
use crate::coding::proxy_gateway::privacy::PrivacyRequest;
use crate::coding::proxy_gateway::transformer::{
    append_utf8_safe, check_lossy_conversion, convert_error_response_body,
    convert_request_body_with_context, convert_response_body_with_context,
    convert_sse_stream_with_context, merge_gemini_function_call_part,
    normalize_chat_system_messages, placement_for_protocol, strip_sse_field, AiProtocol,
    ConversionContext, ConversionRoute, InstructionPlacement,
};
use crate::coding::proxy_gateway::types::{
    normalize_service_tier, service_tier_wire_value, CodexChatReasoningMeta,
    GatewayAuxiliaryMetadata, GatewayCliKey, GatewayFailoverEvent, GatewayProviderAttempt,
    GatewayProxyMode, GatewayStreamOutcome, ProviderGatewayMeta, ProviderModelHealthKey,
    ProxyGatewaySettings,
};
use crate::coding::proxy_gateway::usage_parser::{
    flattened_flush_boundary, for_each_flattened_sse_field, from_response_body_with_provider_type,
    served_service_tier, TokenUsage,
};
use crate::db::SqliteDbState;
use crate::http_client::{self, ProxyMode};
use crate::plugins::gateway_bridge::{
    self, PluginAccountStrategy, PluginGatewayBody, PluginProviderRef,
};
use crate::plugins::middleware_rt::{
    EventOutcome, EventSession, MiddlewareState, ProviderTarget, RequestInfo, RequestOutcome,
};
use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONNECTION,
    CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HOST, PROXY_AUTHENTICATE, PROXY_AUTHORIZATION,
    TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Emitter;
use uuid::Uuid;

const ONE_M_CONTEXT_MARKER: &str = "[1m]";
const ENCODED_ONE_M_CONTEXT_MARKER: &str = "%5b1m%5d";
const UNSUPPORTED_IMAGE_MARKER: &str = "[Unsupported Image]";
const DEFAULT_COPILOT_WARMUP_MODEL: &str = "gpt-5-mini";
const DEFAULT_COPILOT_TOKEN_ENDPOINT: &str = "https://api.github.com/copilot_internal/v2/token";
const COPILOT_TOKEN_EXPIRY_BUFFER_SECS: i64 = 300;
const COPILOT_TOKEN_CACHE_MAX_ENTRIES: usize = 256;
// Bounds on the pre-commit first-chunk probe (see
// `validate_streaming_first_chunk`). They exist to cap what a *degenerate*
// upstream can make the gateway buffer and scan, not to decide whether a stream
// is empty: the configured `streaming_first_byte_timeout_secs` (default 90s,
// heartbeats do not reset it) is what bounds a live-but-still-silent stream.
// Sizing rationale: at realistic keepalive rates (<= 1 frame/s, and ~1 frame per
// 50ms for a spammy relay) the deadline always fires long before 1024 frames, so
// no live provider is cut short, while a tiny-chunk stream still cannot make the
// block/flattened scans quadratic beyond `chunks x bytes`. The byte bound covers
// the fat pre-content control events real Responses streams send (a
// `response.created` / `response.in_progress` echoes `instructions` and `tools`)
// and bounds the retained `pre_read_chunks` replay memory to
// `MAX_BYTES x MAX_CONCURRENT_CONNECTIONS` (= 128, `runtime.rs`).
const STREAM_SEMANTIC_PROBE_MAX_CHUNKS: usize = 1024;
const STREAM_SEMANTIC_PROBE_MAX_BYTES: usize = 1024 * 1024;

/// Hard cap for the body a plugin host hands back as `wire_request.body`.
/// Mirrors the host-side default; the setting can only lower it.
const MAX_PLUGIN_CAPTURE_BODY_BYTES: usize = 256 * 1024;

/// Request-side detail captured from the final upstream attempt.
///
/// A plugin provider (Bun host) can report the request it really sent, while a
/// plain HTTP forward has no such report and simply records the headers the
/// gateway built. Both paths store raw values here; redaction happens when the
/// JSONL detail is written (`runtime/observability.rs`).
#[derive(Clone, Debug, Default)]
struct CapturedUpstreamRequest {
    /// Redacted URL the plugin reported; `None` keeps the gateway-built URL.
    upstream_url_override: Option<String>,
    /// Headers actually sent upstream, when header storage is enabled.
    request_headers: Option<Vec<(String, String)>>,
    /// Plugin-sent body, only when it differs from the gateway body.
    plugin_body: Option<Vec<u8>>,
    /// Original (pre-truncation) plugin body length.
    plugin_body_bytes: u64,
    /// The plugin host's 256 KiB capture cap cut `plugin_body`, so the stored
    /// bytes are only a prefix of the body the plugin really sent.
    plugin_body_truncated: bool,
    /// The plugin changed the URL, headers, or body beyond what the gateway
    /// itself built.
    plugin_rewrote: bool,
}

/// Capture switches derived from the log settings.
///
/// Both switches off returns `None`, so an installation that never stores
/// headers or bodies pays no capture cost at all.
fn plugin_request_capture(
    settings: &ProxyGatewaySettings,
) -> Option<gateway_bridge::PluginRequestCapture> {
    if !settings.request_log_enabled || (!settings.store_headers && !settings.store_request_body) {
        return None;
    }
    Some(gateway_bridge::PluginRequestCapture {
        headers: settings.store_headers,
        body: settings.store_request_body,
        max_body_bytes: (settings.log_max_body_size_kb.max(1) as usize)
            .saturating_mul(1024)
            .min(MAX_PLUGIN_CAPTURE_BODY_BYTES),
    })
}

fn sorted_header_pairs(mut pairs: Vec<(String, String)>) -> Vec<(String, String)> {
    pairs.sort();
    pairs
}

fn header_map_pairs(map: &HeaderMap) -> Vec<(String, String)> {
    sorted_header_pairs(
        map.iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value
                        .to_str()
                        .map(str::to_string)
                        .unwrap_or_else(|_| {
                            String::from_utf8_lossy(value.as_bytes()).into_owned()
                        }),
                )
            })
            .collect(),
    )
}

fn normalized_pair_list(pairs: &[(String, String)]) -> Vec<(String, String)> {
    sorted_header_pairs(
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    name.trim().to_ascii_lowercase(),
                    value.trim().to_string(),
                )
            })
            .collect(),
    )
}

/// Header comparison for the `plugin_provider_fetch` marker.
///
/// `gateway_bridge` strips the client's credentials before handing the request
/// to the Bun host, and `host.js::sdkHeaders` re-injects the account's real
/// credentials. Those differences are expected on every direct plugin call, so
/// they must not count as a plugin rewrite. Authentication headers are still
/// recorded verbatim in `request_headers` (redacted later when the detail is
/// written); they are only excluded from the difference test.
fn comparable_header_pairs(pairs: &[(String, String)]) -> Vec<(String, String)> {
    normalized_pair_list(
        &pairs
            .iter()
            .filter(|(name, _)| {
                !crate::coding::proxy_gateway::request_log::is_sensitive_header(
                    &name.trim().to_ascii_lowercase(),
                )
            })
            .cloned()
            .collect::<Vec<_>>(),
    )
}

/// Capture for a plain HTTP forward: the gateway has no wire report, so the
/// request headers it built are the truth.
fn captured_gateway_request(
    headers: &HeaderMap,
    settings: &ProxyGatewaySettings,
) -> CapturedUpstreamRequest {
    CapturedUpstreamRequest {
        request_headers: settings.store_headers.then(|| header_map_pairs(headers)),
        ..Default::default()
    }
}

/// Capture for a plugin-host reply. `gateway_body`/`gateway_url` are what the
/// gateway handed to the host; the wire request is what the host really sent.
fn captured_plugin_request(
    wire: Option<&gateway_bridge::CapturedPluginRequest>,
    gateway_body: &[u8],
    gateway_url: &str,
    gateway_headers: &HeaderMap,
    settings: &ProxyGatewaySettings,
) -> CapturedUpstreamRequest {
    let Some(wire) = wire else {
        // No wire report (for example a host that cannot capture it): fall
        // back to the headers the gateway itself built.
        return captured_gateway_request(gateway_headers, settings);
    };
    let url_changed = !wire.url.trim().is_empty() && wire.url != gateway_url;
    let body_changed = wire.body.as_deref().is_some_and(|body| {
        if wire.truncated {
            wire.body_bytes != gateway_body.len() as u64 || !gateway_body.starts_with(body)
        } else {
            body != gateway_body
        }
    });
    let headers_changed = settings.request_log_enabled
        && settings.store_headers
        && !wire.headers.is_empty()
        && comparable_header_pairs(&wire.headers)
            != comparable_header_pairs(&header_map_pairs(gateway_headers));
    CapturedUpstreamRequest {
        upstream_url_override: url_changed
            .then(|| crate::coding::proxy_gateway::request_log::redact_request_path(&wire.url)),
        // Headers are recorded whenever a capture exists, even when they match
        // what the gateway built: they are the truth about the final request.
        request_headers: (settings.request_log_enabled
            && settings.store_headers
            && !wire.headers.is_empty())
            .then(|| sorted_header_pairs(wire.headers.clone())),
        plugin_body: body_changed.then(|| wire.body.clone().unwrap_or_default()),
        plugin_body_bytes: if body_changed { wire.body_bytes } else { 0 },
        plugin_body_truncated: body_changed && wire.truncated,
        plugin_rewrote: url_changed || body_changed || headers_changed,
    }
}

#[derive(Debug, Clone)]
struct CopilotTokenCacheEntry {
    token: String,
    expires_at: i64,
}

static COPILOT_TOKEN_CACHE: LazyLock<Mutex<HashMap<String, CopilotTokenCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Default)]
pub(super) struct GatewayRequestOptions {
    pub(super) provider_override_id: Option<String>,
    pub(super) disable_health_mutation: bool,
}

#[derive(Debug)]
struct GatewayForwardError {
    message: String,
    kind: GatewayFailureKind,
    upstream_request_body: Option<Vec<u8>>,
    upstream_response_body: Option<Vec<u8>>,
    upstream_response_body_bytes: u64,
}

impl GatewayForwardError {
    fn new(message: impl Into<String>, kind: GatewayFailureKind) -> Self {
        Self {
            message: message.into(),
            kind,
            upstream_request_body: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        }
    }
}

struct PreReadChunkStream {
    pending_chunks: VecDeque<Vec<u8>>,
    inner: super::http_io::DebugBodyStream,
}

impl Unpin for PreReadChunkStream {}

impl futures_util::Stream for PreReadChunkStream {
    type Item = Result<Vec<u8>, String>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if let Some(chunk) = self.pending_chunks.pop_front() {
            return std::task::Poll::Ready(Some(Ok(chunk)));
        }
        self.inner.as_mut().poll_next(cx)
    }
}

fn snapshot_response_stream(
    inner: DebugBodyStream,
    snapshot: SharedBodySnapshot,
) -> DebugBodyStream {
    Box::pin(inner.map(move |chunk_result| {
        if let Ok(chunk) = &chunk_result {
            snapshot.push(chunk);
        }
        chunk_result
    }))
}

#[derive(Clone)]
pub(super) struct UpstreamHeaders {
    pub(super) map: HeaderMap,
    preserved: Vec<PreservedHeader>,
}

#[cfg(test)]
impl UpstreamHeaders {
    pub(super) fn contains_key<K>(&self, key: K) -> bool
    where
        K: reqwest::header::AsHeaderName,
    {
        self.map.contains_key(key)
    }

    pub(super) fn get<K>(&self, key: K) -> Option<&HeaderValue>
    where
        K: reqwest::header::AsHeaderName,
    {
        self.map.get(key)
    }
}

enum UpstreamResponse {
    Reqwest(reqwest::Response),
    HeaderPreserving(HeaderPreservingResponse),
    Hyper(hyper::Response<hyper::body::Incoming>),
    /// A reply whose body was already read and reassembled in memory.
    ///
    /// Used when a turn has to be inspected before it can be trusted — a
    /// pass-through compaction turn must tell a native `compaction` item apart
    /// from an ordinary assistant message — and the decision was to relay it
    /// after all. The caller normalizes the headers to match the reassembled
    /// body (`application/json`, no content encoding) so downstream response
    /// handling treats it exactly like an upstream that answered in one piece.
    Buffered {
        status: reqwest::StatusCode,
        headers: HeaderMap,
        body: Vec<u8>,
    },
    /// A reply streamed by the plugin host. Headers and status are the
    /// plugin's own; the body already carries decoded bytes (Bun decompresses
    /// any content encoding), so no `content-encoding` header is kept.
    PluginStream {
        status: reqwest::StatusCode,
        headers: HeaderMap,
        body: PluginGatewayBody,
    },
}

impl UpstreamResponse {
    fn status(&self) -> reqwest::StatusCode {
        match self {
            Self::Reqwest(response) => response.status(),
            Self::HeaderPreserving(response) => response.status(),
            Self::Hyper(response) => response.status(),
            Self::Buffered { status, .. } => *status,
            Self::PluginStream { status, .. } => *status,
        }
    }

    fn headers(&self) -> &HeaderMap {
        match self {
            Self::Reqwest(response) => response.headers(),
            Self::HeaderPreserving(response) => response.headers(),
            Self::Hyper(response) => response.headers(),
            Self::Buffered { headers, .. } => headers,
            Self::PluginStream { headers, .. } => headers,
        }
    }

    async fn bytes_with_timeout(
        self,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, GatewayForwardError> {
        match self {
            // Already in memory; there is nothing left to time out on.
            Self::Buffered { body, .. } => Ok(body),
            Self::PluginStream { body, .. } => {
                let timeout = timeout.unwrap_or_else(|| Duration::from_secs(60));
                let collected = tokio::time::timeout(timeout, async {
                    let mut out = Vec::new();
                    let mut body = body;
                    while let Some(chunk) = body.next().await {
                        let chunk = chunk.map_err(|error| GatewayForwardError {
                            message: format!("Failed to read plugin response body: {error}"),
                            kind: GatewayFailureKind::Connection,
                            upstream_request_body: None,
                            upstream_response_body: None,
                            upstream_response_body_bytes: 0,
                        })?;
                        if out.len().saturating_add(chunk.len())
                            > super::header_preserving_client::MAX_HEADER_PRESERVING_BODY_BYTES
                        {
                            return Err(GatewayForwardError {
                                message: format!(
                                    "Plugin response body exceeded {} bytes",
                                    super::header_preserving_client::MAX_HEADER_PRESERVING_BODY_BYTES
                                ),
                                kind: GatewayFailureKind::GatewayParse,
                                upstream_request_body: None,
                                upstream_response_body: None,
                                upstream_response_body_bytes: 0,
                            });
                        }
                        out.extend_from_slice(&chunk);
                    }
                    Ok(out)
                })
                .await
                .map_err(|_| GatewayForwardError {
                    message: format!(
                        "Timed out reading plugin response body after {} seconds",
                        timeout.as_secs()
                    ),
                    kind: GatewayFailureKind::Timeout,
                    upstream_request_body: None,
                    upstream_response_body: None,
                    upstream_response_body_bytes: 0,
                })??;
                Ok(collected)
            }
            Self::Reqwest(response) => {
                let future = response.bytes();
                let result = if let Some(timeout) = timeout {
                    tokio::time::timeout(timeout, future).await.map_err(|_| {
                        GatewayForwardError {
                            message: format!(
                                "Timed out reading upstream response body after {} seconds",
                                timeout.as_secs()
                            ),
                            kind: GatewayFailureKind::Timeout,
                            upstream_request_body: None,
                            upstream_response_body: None,
                            upstream_response_body_bytes: 0,
                        }
                    })?
                } else {
                    future.await
                };
                result
                    .map(|bytes| bytes.to_vec())
                    .map_err(|error| GatewayForwardError {
                        message: format!("Failed to read upstream response body: {error}"),
                        kind: classify_reqwest_error(&error),
                        upstream_request_body: None,
                        upstream_response_body: None,
                        upstream_response_body_bytes: 0,
                    })
            }
            Self::HeaderPreserving(response) => {
                // Header-preserving path already applies body_timeout inside bytes().
                response.bytes().await.map_err(|error| {
                    GatewayForwardError::new(error, GatewayFailureKind::Connection)
                })
            }
            Self::Hyper(response) => {
                let timeout = timeout.unwrap_or_else(|| Duration::from_secs(60));
                let mut body = response.into_body();
                let collected = tokio::time::timeout(timeout, async {
                    let mut out = Vec::new();
                    loop {
                        match body.frame().await {
                            Some(Ok(frame)) => {
                                if let Ok(data) = frame.into_data() {
                                    if out.len().saturating_add(data.len())
                                        > super::header_preserving_client::MAX_HEADER_PRESERVING_BODY_BYTES
                                    {
                                        return Err(format!(
                                            "Upstream response body exceeded {} bytes",
                                            super::header_preserving_client::MAX_HEADER_PRESERVING_BODY_BYTES
                                        ));
                                    }
                                    out.extend_from_slice(&data);
                                }
                            }
                            Some(Err(error)) => {
                                return Err(format!(
                                    "Failed to read upstream response body: {error}"
                                ));
                            }
                            None => return Ok(out),
                        }
                    }
                })
                .await
                .map_err(|_| GatewayForwardError {
                    message: format!(
                        "Timed out reading upstream response body after {} seconds",
                        timeout.as_secs()
                    ),
                    kind: GatewayFailureKind::Timeout,
                    upstream_request_body: None,
                    upstream_response_body: None,
                    upstream_response_body_bytes: 0,
                })?
                .map_err(|error| GatewayForwardError {
                    message: error,
                    kind: GatewayFailureKind::Connection,
                    upstream_request_body: None,
                    upstream_response_body: None,
                    upstream_response_body_bytes: 0,
                })?;
                Ok(collected)
            }
        }
    }

    fn bytes_stream(self) -> super::http_io::DebugBodyStream {
        match self {
            // One chunk, exactly as the body was reassembled.
            Self::Buffered { body, .. } => {
                Box::pin(futures_util::stream::once(async move { Ok(body) }))
            }
            Self::PluginStream { body, .. } => body,
            Self::Reqwest(response) => {
                let body_stream = response.bytes_stream().map(|chunk| {
                    chunk
                        .map(|bytes| bytes.to_vec())
                        .map_err(|error| format!("Failed to read upstream response body: {error}"))
                });
                Box::pin(body_stream)
            }
            Self::HeaderPreserving(response) => Box::pin(response.bytes_stream()),
            Self::Hyper(response) => {
                let body = response.into_body();
                let stream = futures_util::stream::unfold(body, |mut body| async move {
                    match body.frame().await {
                        Some(Ok(frame)) => {
                            if let Ok(data) = frame.into_data() {
                                if data.is_empty() {
                                    Some((Ok(Vec::new()), body))
                                } else {
                                    Some((Ok(data.to_vec()), body))
                                }
                            } else {
                                Some((Ok(Vec::new()), body))
                            }
                        }
                        Some(Err(error)) => Some((
                            Err(format!("Failed to read upstream response body: {error}")),
                            body,
                        )),
                        None => None,
                    }
                })
                .filter(|result| {
                    futures_util::future::ready(!matches!(result, Ok(ref v) if v.is_empty()))
                });
                Box::pin(stream)
            }
        }
    }
}

const FIRST_CHUNK_PROTOCOL_ERROR_MESSAGE: &str =
    "Upstream streaming response reported a protocol error envelope";

async fn validate_streaming_first_chunk(
    response: &mut DebugHttpResponse,
    first_byte_timeout_secs: u64,
) -> Result<(), GatewayForwardError> {
    let Some(mut body_stream) = response.body_stream.take() else {
        return Ok(());
    };
    let timeout_duration = Duration::from_secs(first_byte_timeout_secs.max(1));
    let deadline = tokio::time::Instant::now() + timeout_duration;
    let semantic_probe = response_is_sse_header_pairs(&response.headers);
    let mut pre_read_chunks = VecDeque::new();
    let mut probe = StreamingSemanticProbe::new(semantic_probe);
    // Every pre-commit failure carries what the upstream actually sent; without
    // it a request detail cannot show whether the stream was empty, a failure
    // envelope, or framing the probe could not read (issue #404).
    let pre_read_snapshot = |chunks: &VecDeque<Vec<u8>>| -> (Vec<u8>, u64) {
        let snapshot: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| chunk.iter().copied())
            .collect();
        let snapshot_bytes = snapshot.len() as u64;
        (snapshot, snapshot_bytes)
    };
    loop {
        let next_chunk = tokio::time::timeout_at(deadline, body_stream.next())
            .await
            .map_err(|_| {
                GatewayForwardError::new(
                    format!(
                        "Timed out waiting for upstream streaming first chunk after {} seconds",
                        timeout_duration.as_secs()
                    ),
                    GatewayFailureKind::Timeout,
                )
            })?;
        match next_chunk {
            Some(Ok(chunk)) if !chunk.is_empty() => {
                let decision = probe.push_chunk(&chunk);
                pre_read_chunks.push_back(chunk);
                match decision {
                    StreamingProbeDecision::ProtocolError => {
                        let (snapshot, snapshot_bytes) = pre_read_snapshot(&pre_read_chunks);
                        return Err(GatewayForwardError {
                            message: FIRST_CHUNK_PROTOCOL_ERROR_MESSAGE.to_string(),
                            kind: GatewayFailureKind::UpstreamBadRequest,
                            upstream_request_body: None,
                            upstream_response_body: Some(snapshot),
                            upstream_response_body_bytes: snapshot_bytes,
                        });
                    }
                    StreamingProbeDecision::Meaningful => {
                        response.body_stream = Some(Box::pin(PreReadChunkStream {
                            pending_chunks: pre_read_chunks,
                            inner: body_stream,
                        }));
                        return Ok(());
                    }
                    StreamingProbeDecision::Continue => {
                        if probe.exceeded_limits() {
                            let (snapshot, snapshot_bytes) = pre_read_snapshot(&pre_read_chunks);
                            return Err(GatewayForwardError {
                                message: "Upstream streaming response exceeded the first-chunk probe limit before meaningful content".to_string(),
                                kind: GatewayFailureKind::EmptyResponse,
                                upstream_request_body: None,
                                upstream_response_body: Some(snapshot),
                                upstream_response_body_bytes: snapshot_bytes,
                            });
                        }
                    }
                }
            }
            Some(Ok(_)) => continue,
            Some(Err(error)) => {
                return Err(GatewayForwardError::new(
                    error,
                    GatewayFailureKind::Connection,
                ));
            }
            None => {
                if pre_read_chunks.is_empty() {
                    return Err(GatewayForwardError::new(
                        "Upstream streaming response ended before first chunk",
                        GatewayFailureKind::Timeout,
                    ));
                }
                match probe.finish() {
                    StreamingProbeDecision::ProtocolError => {
                        let (snapshot, snapshot_bytes) = pre_read_snapshot(&pre_read_chunks);
                        return Err(GatewayForwardError {
                            message: FIRST_CHUNK_PROTOCOL_ERROR_MESSAGE.to_string(),
                            kind: GatewayFailureKind::UpstreamBadRequest,
                            upstream_request_body: None,
                            upstream_response_body: Some(snapshot),
                            upstream_response_body_bytes: snapshot_bytes,
                        });
                    }
                    StreamingProbeDecision::Meaningful => {
                        response.body_stream = Some(Box::pin(PreReadChunkStream {
                            pending_chunks: pre_read_chunks,
                            inner: body_stream,
                        }));
                        return Ok(());
                    }
                    StreamingProbeDecision::Continue => {
                        let (snapshot, snapshot_bytes) = pre_read_snapshot(&pre_read_chunks);
                        return Err(GatewayForwardError {
                            message: "Upstream streaming response ended before meaningful content"
                                .to_string(),
                            kind: GatewayFailureKind::EmptyResponse,
                            upstream_request_body: None,
                            upstream_response_body: Some(snapshot),
                            upstream_response_body_bytes: snapshot_bytes,
                        });
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamingProbeDecision {
    Continue,
    Meaningful,
    /// 2xx stream delivered a failure envelope (`response.failed`, nested error, etc.).
    ProtocolError,
}

struct StreamingSemanticProbe {
    enabled: bool,
    buffer: Vec<u8>,
    chunk_count: usize,
    byte_count: usize,
    saw_protocol_error: bool,
}

impl StreamingSemanticProbe {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            buffer: Vec::new(),
            chunk_count: 0,
            byte_count: 0,
            saw_protocol_error: false,
        }
    }

    fn push_chunk(&mut self, chunk: &[u8]) -> StreamingProbeDecision {
        self.chunk_count = self.chunk_count.saturating_add(1);
        self.byte_count = self.byte_count.saturating_add(chunk.len());
        if gateway_body_reports_error(chunk) {
            self.saw_protocol_error = true;
            return StreamingProbeDecision::ProtocolError;
        }
        if !self.enabled {
            return StreamingProbeDecision::Meaningful;
        }

        self.buffer.extend_from_slice(chunk);
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            if gateway_body_reports_error(&block) {
                self.saw_protocol_error = true;
                return StreamingProbeDecision::ProtocolError;
            }
            if sse_block_has_meaningful_content(&block) {
                return StreamingProbeDecision::Meaningful;
            }
        }
        // Block framing is exhausted (drained) or never present; whatever the
        // flattened reader concludes from the residual is this chunk's verdict.
        self.scan_flattened_events()
    }

    /// Judge degenerate flattened framing: Codex mirror relays concatenate
    /// `event: X data: {...}` pairs without blank-line delimiters, so the block
    /// loop above never sees a complete block and a perfectly live stream would
    /// otherwise sit at `Continue` until the probe bounds killed it (issue #404).
    /// The reader and the per-event predicate are the same ones the terminal and
    /// usage collectors use (`usage_parser::for_each_flattened_sse_field`), so
    /// both framings classify a given event identically.
    ///
    /// Events already judged here are dropped from the analysis buffer up to
    /// `flattened_flush_boundary`, so a long flattened trace neither rescans its
    /// prefix on every chunk nor grows without bound. The buffer is analysis-only
    /// — the client is replayed from `pre_read_chunks` — so dropping judged bytes
    /// cannot change what the client receives. Bytes are dropped only while the
    /// verdict is still `Continue`; a content-bearing or error event returns
    /// immediately with the whole pre-read trace intact.
    ///
    /// Payloads that are not JSON spans are skipped rather than treated as text
    /// content (the block helper's `sse_block_has_meaningful_content` does the
    /// opposite for an unparseable `data:` line). That asymmetry only shows up
    /// for a relay whose *flattened* payloads are not JSON at all, where the
    /// stream still fails closed on the probe bounds / first-byte deadline.
    fn scan_flattened_events(&mut self) -> StreamingProbeDecision {
        if self.buffer.is_empty() {
            return StreamingProbeDecision::Continue;
        }
        let mut decision = StreamingProbeDecision::Continue;
        if let Ok(text) = std::str::from_utf8(&self.buffer) {
            // Invalid UTF-8 is malformed framing: skip the scan and keep the
            // buffer, exactly like `flattened_flush_boundary`'s fallback.
            for_each_flattened_sse_field(text, |event_name, data| {
                if data == "[DONE]" {
                    return false;
                }
                let Ok(value) = serde_json::from_str::<Value>(data) else {
                    return false;
                };
                if gateway_json_reports_error(&value)
                    || event_name.is_some_and(gateway_event_reports_error)
                {
                    decision = StreamingProbeDecision::ProtocolError;
                    self.saw_protocol_error = true;
                    return true;
                }
                if sse_value_has_meaningful_content(event_name, &value) {
                    decision = StreamingProbeDecision::Meaningful;
                    return true;
                }
                false
            });
        }
        if decision != StreamingProbeDecision::Continue {
            return decision;
        }
        let boundary = flattened_flush_boundary(&self.buffer);
        if boundary > 0 {
            self.buffer.drain(..boundary);
        }
        StreamingProbeDecision::Continue
    }

    fn finish(&mut self) -> StreamingProbeDecision {
        if self.saw_protocol_error {
            return StreamingProbeDecision::ProtocolError;
        }
        if !self.enabled {
            return if self.byte_count > 0 {
                StreamingProbeDecision::Meaningful
            } else {
                StreamingProbeDecision::Continue
            };
        }
        if self.buffer.is_empty() {
            return StreamingProbeDecision::Continue;
        }
        let block = std::mem::take(&mut self.buffer);
        if gateway_body_reports_error(&block) {
            StreamingProbeDecision::ProtocolError
        } else if sse_block_has_meaningful_content(&block) {
            StreamingProbeDecision::Meaningful
        } else {
            StreamingProbeDecision::Continue
        }
    }

    fn exceeded_limits(&self) -> bool {
        self.chunk_count >= STREAM_SEMANTIC_PROBE_MAX_CHUNKS
            || self.byte_count >= STREAM_SEMANTIC_PROBE_MAX_BYTES
    }
}

fn response_is_sse_header_pairs(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case(CONTENT_TYPE.as_str())
            && value.to_ascii_lowercase().contains("text/event-stream")
    })
}

fn sse_block_has_meaningful_content(block: &[u8]) -> bool {
    let block = String::from_utf8_lossy(block);
    let event_name = sse_event_name(&block);
    let Some(data) = sse_data_payload(&block) else {
        return false;
    };
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed == "[DONE]" {
        return false;
    }
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return true;
    };
    sse_value_has_meaningful_content(event_name.as_deref(), &value)
}

fn sse_event_name(block: &str) -> Option<String> {
    block.lines().find_map(|line| {
        line.strip_prefix("event:")
            .map(str::trim)
            .filter(|event| !event.is_empty())
            .map(ToString::to_string)
    })
}

fn sse_value_has_meaningful_content(event_name: Option<&str>, value: &Value) -> bool {
    // Failure envelopes are NOT "meaningful success content". They are detected
    // separately by gateway_body_reports_error / classify_success_protocol_error.
    if gateway_json_reports_error(value)
        || event_name.is_some_and(gateway_event_reports_error)
        || value
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(gateway_event_reports_error)
    {
        return false;
    }

    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .or(event_name)
        .unwrap_or_default();
    if matches!(
        event_type,
        "response.incomplete" | "response.cancelled" | "response.canceled"
    ) {
        // These are terminal provider outcomes, not provider failures. They
        // must commit the stream even when the output list is empty.
        return true;
    }
    match event_type {
        "response.created"
        | "response.in_progress"
        | "response.output_item.added"
        | "response.content_part.added"
        | "response.output_text.done"
        | "response.reasoning_summary_text.done"
        | "response.function_call_arguments.done"
        | "response.custom_tool_call_input.done"
        | "response.content_part.done"
        | "response.output_item.done"
        | "response.completed" => responses_sse_event_has_meaningful_content(event_type, value),
        "response.output_text.delta"
        | "response.reasoning_summary_text.delta"
        | "response.function_call_arguments.delta"
        | "response.custom_tool_call_input.delta" => {
            responses_sse_event_has_meaningful_content(event_type, value)
        }
        "message_start"
        | "content_block_start"
        | "content_block_delta"
        | "message_delta"
        | "message_stop"
        | "ping" => anthropic_sse_event_has_meaningful_content(event_type, value),
        _ => generic_sse_value_has_meaningful_content(value),
    }
}

fn responses_sse_event_has_meaningful_content(event_type: &str, value: &Value) -> bool {
    match event_type {
        "response.created" | "response.in_progress" | "response.content_part.added" => false,
        "response.output_text.delta" | "response.reasoning_summary_text.delta" => value
            .get("delta")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty()),
        "response.function_call_arguments.delta" => value
            .get("delta")
            .or_else(|| value.get("arguments"))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty()),
        "response.custom_tool_call_input.delta" => value
            .get("delta")
            .or_else(|| value.get("input"))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty()),
        "response.output_item.added" | "response.output_item.done" => value
            .get("item")
            .is_some_and(output_item_has_meaningful_content),
        "response.completed" => value
            .get("response")
            .and_then(|response| response.get("output"))
            .and_then(Value::as_array)
            .is_some_and(|output| output.iter().any(output_item_has_meaningful_content)),
        _ => false,
    }
}

fn anthropic_sse_event_has_meaningful_content(event_type: &str, value: &Value) -> bool {
    match event_type {
        "ping" | "message_start" | "message_stop" => false,
        "content_block_start" => value
            .get("content_block")
            .is_some_and(content_part_has_meaningful_content),
        "content_block_delta" => value
            .get("delta")
            .is_some_and(content_part_has_meaningful_content),
        "message_delta" => value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| matches!(reason, "tool_use" | "refusal")),
        _ => false,
    }
}

fn generic_sse_value_has_meaningful_content(value: &Value) -> bool {
    if gemini_prompt_feedback_has_block_reason(value) {
        return true;
    }
    if let Some(choices) = value.get("choices").and_then(Value::as_array) {
        return choices.iter().any(choice_has_meaningful_content);
    }
    if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
        return candidates.iter().any(candidate_has_meaningful_content);
    }
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        return content.iter().any(content_part_has_meaningful_content);
    }
    if let Some(output) = value.get("output").and_then(Value::as_array) {
        return output.iter().any(output_item_has_meaningful_content);
    }
    true
}

fn emit_failover_event_if_needed(
    context: &GatewayRuntimeContext,
    cli_key: GatewayCliKey,
    previous_response: Option<&DebugHttpResponse>,
    response: &DebugHttpResponse,
) {
    if !response.failover {
        return;
    }
    let Some(app_handle) = context.app_handle.as_ref() else {
        return;
    };
    let Some(previous_response) = previous_response else {
        return;
    };
    let (Some(from_provider_id), Some(to_provider_id)) = (
        previous_response.provider_id.clone(),
        response.provider_id.clone(),
    ) else {
        return;
    };
    let payload = GatewayFailoverEvent {
        cli_key,
        from_provider_id,
        from_provider_name: previous_response.provider_name.clone(),
        to_provider_id,
        to_provider_name: response.provider_name.clone(),
    };
    if let Err(error) = app_handle.emit("gateway-failover", payload) {
        log::warn!("Failed to emit gateway failover event: {error}");
    }
}

pub(super) async fn route_request(
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
) -> DebugHttpResponse {
    route_request_with_options(request, context, &GatewayRequestOptions::default()).await
}

fn privacy_error_value(route: &GatewayRoute, status: u16, code: &str, message: &str) -> Value {
    match source_protocol_from_route(route) {
        Some(AiProtocol::AnthropicMessages) => json!({
            "type":"error",
            "error":{"type":if status < 500 { "invalid_request_error" } else { "api_error" },"message":message,"code":code}
        }),
        Some(AiProtocol::GeminiNative) => {
            crate::coding::proxy_gateway::transformer::gemini_stream_error(
                &status.to_string(),
                message,
            )
        }
        _ => {
            json!({"error":{"type":if status < 500 { "invalid_request_error" } else { "server_error" },"message":message,"code":code}})
        }
    }
}

pub(super) async fn route_request_with_options(
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    let (request_path, _) = split_request_target(&request.path);
    if request.method == "GET" && request_path == "/health" {
        return json_response(
            200,
            "OK",
            json!({"ok": true}),
            "health",
            None,
            "local health endpoint",
        );
    }

    if let Some(plugin_route) = match_plugin_route(&request.path) {
        return route_plugin_request(request, context, &plugin_route).await;
    }

    let Some(route) = match_gateway_route(&request.path) else {
        return json_response(
            404,
            "Not Found",
            json!({"error": "not_found"}),
            "unknown",
            None,
            "no gateway route matched this path",
        );
    };

    if is_cli_route_probe(request, &route) {
        let mut response = empty_response(
            204,
            "No Content",
            route.route_name,
            "local CLI route probe endpoint",
        );
        response.cli_key = Some(route.cli_key);
        return response;
    }

    if is_gateway_hello_probe(request, &route) {
        // Anthropic Messages gateways (Claude Desktop 3P, Claude Code) send a
        // best-effort `HEAD/GET /api/hello` connection-warming probe. Answer it
        // locally with 200 OK like cc-switch's local proxy instead of forwarding
        // to upstream providers that don't implement the path.
        let mut response = json_response(
            200,
            "OK",
            json!({"ok": true}),
            route.route_name,
            None,
            "gateway hello probe answered locally",
        );
        response.cli_key = Some(route.cli_key);
        return response;
    }

    // Gateway middleware may rewrite or reject the request before any
    // protocol conversion or provider selection happens. A plugin-free
    // installation pays one atomic read here.
    let middleware_state = MiddlewareState::new();
    let mut middleware_request: Option<DebugHttpRequest> = None;
    if let Some(middleware) = context.middleware() {
        if middleware.has_request_hooks() {
            let info = middleware_request_info(request, &route, source_protocol_from_route(&route));
            match middleware
                .run_on_request(&request.body, &info, &middleware_state)
                .await
            {
                RequestOutcome::Continue(body) => {
                    if body != request.body {
                        let mut rewritten = request.clone();
                        rewritten.body = body;
                        middleware_request = Some(rewritten);
                    }
                }
                RequestOutcome::Reject { status, message } => {
                    return middleware_reject_response(&route, status, &message, &middleware_state);
                }
            }
        }
    }
    let request = middleware_request.as_ref().unwrap_or(request);

    // Count external arrivals once, before provider selection/retries and completion.
    // Local probes return above; in-app connectivity tests use a provider override.
    if options.provider_override_id.is_none() {
        context.record_request_arrival(route.cli_key);
    }

    let Some(db) = context.db.as_ref() else {
        return finalize_middleware_response(
            json_response(
                503,
                "Service Unavailable",
                json!({
                    "error": "gateway_provider_state_missing",
                    "message": "Proxy gateway was started without database access, so it cannot resolve upstream providers."
                }),
                route.route_name,
                None,
                "matched CLI gateway route, but runtime has no database handle",
            ),
            middleware_request.as_ref(),
            &middleware_state,
        );
    };

    let privacy =
        match if matches!(request.method.as_str(), "GET" | "HEAD") && request.body.is_empty() {
            Ok(None)
        } else {
            context.privacy.begin(
                route.cli_key.as_str(),
                &request.headers,
                &request.body,
                None,
            )
        } {
            Ok(privacy) => privacy,
            Err(error) => {
                let mut response = json_response(
                    400,
                    "Bad Request",
                    privacy_error_value(&route, 400, "privacy_request_blocked", &error),
                    route.route_name,
                    None,
                    &error,
                );
                response.cli_key = Some(route.cli_key);
                response.error_category = Some("privacy_request_blocked".into());
                return finalize_middleware_response(
                    response,
                    middleware_request.as_ref(),
                    &middleware_state,
                );
            }
        };
    let mut response = forward_to_upstream(
        request,
        db,
        context,
        &route,
        options,
        privacy.as_ref(),
        &middleware_state,
    )
    .await;
    if let Some(task) = (route.cli_key == GatewayCliKey::Codex)
        .then(|| {
            crate::coding::proxy_gateway::runtime::compat::codex_aux_task::classify_codex_aux_task(
                request,
            )
        })
        .flatten()
    {
        if response.aux_task.is_none() {
            response.aux_task = Some(task.kind());
        }
        if response.aux_route_source.is_none() {
            response.aux_route_source = Some("none".to_string());
        }
        if response.auxiliary.is_none() {
            response.auxiliary = Some(GatewayAuxiliaryMetadata {
                // The provider was never reached, so the configured mode is not
                // knowable here; the detail still records the wire task.
                configured_mode: None,
                raw_kind: Some(task.raw_kind()),
                target_protocol: response
                    .target_protocol
                    .map(|protocol| protocol.as_str().to_string()),
                shaped: false,
                route_applied: response.provider_id.is_some(),
                route_error: None,
            });
        }
    }
    if let Some(privacy) = privacy {
        privacy.set_usage_provider(response.provider_type.clone());
        privacy.set_usage_gateway_generated(matches!(
            (response.source_protocol, response.target_protocol),
            (Some(source), Some(target)) if source != target
        ));
        if let Some(stream) = response.body_stream.take() {
            response.body_stream = Some(
                crate::coding::proxy_gateway::privacy::stream::restore_sse_stream(
                    stream,
                    privacy.clone(),
                ),
            );
        } else {
            if let Ok(value) = serde_json::from_slice(&response.body) {
                privacy.remember_response(&value);
            }
            match privacy.restore(&response.body) {
                Ok(body) => {
                    let original = std::mem::replace(&mut response.body, body);
                    if original != response.body && response.upstream_response_body.is_none() {
                        response.upstream_response_body_bytes = original.len() as u64;
                        response.upstream_response_body = Some(original);
                    }
                    response.response_body_bytes = response.body.len() as u64;
                    response.headers.retain(|(name, _)| {
                        !name.eq_ignore_ascii_case("content-length")
                            && !name.eq_ignore_ascii_case("etag")
                    });
                }
                Err(error) => {
                    privacy.fail();
                    if response.upstream_url.is_some() && response.upstream_status_code.is_none() {
                        response.upstream_status_code = Some(response.status_code);
                    }
                    response.status_code = 502;
                    response.status_text = "Bad Gateway".into();
                    response.body =
                        privacy_error_value(&route, 502, "privacy_restore_failed", &error)
                            .to_string()
                            .into_bytes();
                    response.response_body_bytes = response.body.len() as u64;
                    response.headers = vec![("Content-Type".into(), "application/json".into())];
                    response.error_category = Some("privacy_restore_failed".into());
                    response.note = error;
                }
            }
        }
        response.privacy = Some(privacy);
    }
    apply_response_middleware(context, request, &route, &mut response, &middleware_state).await;
    finalize_middleware_response(response, middleware_request.as_ref(), &middleware_state)
}

/// Build the gateway route view of a `/plugin/<provider_id>/...` request.
/// The CLI key only selects the matching source protocol; provider selection
/// never runs for these routes.
fn plugin_gateway_route(plugin_route: &PluginRoute) -> GatewayRoute {
    let cli_key = match plugin_route.kind {
        PluginRouteKind::Probe | PluginRouteKind::Models { .. } => GatewayCliKey::OpenCode,
        PluginRouteKind::Inference { cli_key, .. } => cli_key,
    };
    GatewayRoute {
        cli_key,
        route_name: "plugin",
        forwarded_path: plugin_route.forwarded_path.clone(),
        query: plugin_route.query.clone(),
    }
}

/// Answer a direct plugin route: local probe, model list, or a forwarded
/// inference request that reuses the gateway's conversion pipeline.
async fn route_plugin_request(
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
    plugin_route: &PluginRoute,
) -> DebugHttpResponse {
    let route = plugin_gateway_route(plugin_route);
    if plugin_route.kind == PluginRouteKind::Probe {
        // Health probes are answered locally and never touch a provider, so a
        // file-configured CLI can verify its base URL without side effects.
        if matches!(request.method.as_str(), "GET" | "HEAD") {
            return empty_response(
                200,
                "OK",
                route.route_name,
                "local plugin route probe endpoint",
            );
        }
        return json_response(
            405,
            "Method Not Allowed",
            json!({"error": "method_not_allowed"}),
            route.route_name,
            None,
            "plugin probe endpoints only accept GET and HEAD",
        );
    }

    if matches!(plugin_route.kind, PluginRouteKind::Inference { .. })
        && request.method != "POST"
    {
        // A count_tokens / compact / messages path is an inference action, not
        // a health probe; only POST may reach a provider.
        return json_response(
            405,
            "Method Not Allowed",
            json!({"error": "method_not_allowed"}),
            route.route_name,
            None,
            "plugin inference endpoints only accept POST",
        );
    }

    let Some(manager) = context.plugin_manager.as_ref() else {
        return plugin_failure_response(
            &route,
            503,
            "plugin_runtime_missing",
            "The plugin runtime is not available in this build session.",
        );
    };

    match plugin_route.kind {
        PluginRouteKind::Probe => unreachable!("probe handled above"),
        PluginRouteKind::Models { gemini } => {
            if !matches!(request.method.as_str(), "GET" | "HEAD") {
                return json_response(
                    405,
                    "Method Not Allowed",
                    json!({"error": "method_not_allowed"}),
                    route.route_name,
                    None,
                    "the plugin model list only accepts GET and HEAD",
                );
            }
            match gateway_bridge::resolve_plugin_provider_endpoint(
                manager,
                None,
                &plugin_route.provider_id,
                "",
                AiProtocol::OpenAiChat,
            )
            .await
            {
                Ok(endpoint) if gemini => plugin_gemini_models_response(&endpoint),
                Ok(endpoint) => plugin_models_response(&endpoint),
                Err(message) => {
                    plugin_failure_response(&route, 502, "plugin_provider_unavailable", &message)
                }
            }
        }
        PluginRouteKind::Inference { .. } => {
            let Some(db) = context.db.as_ref() else {
                return plugin_failure_response(
                    &route,
                    503,
                    "gateway_provider_state_missing",
                    "Proxy gateway was started without database access",
                );
            };
            forward_plugin_inference(request, db, context, &route, plugin_route).await
        }
    }
}

pub(super) fn plugin_models_response(
    endpoint: &gateway_bridge::PluginProviderEndpoint,
) -> DebugHttpResponse {
    let data = endpoint
        .models
        .iter()
        .map(|model| {
            let name = if model.name.trim().is_empty() {
                model.id.as_str()
            } else {
                model.name.as_str()
            };
            json!({
                "id": model.id,
                "object": "model",
                "created": 0,
                "owned_by": endpoint.provider_id,
                "name": name,
            })
        })
        .collect::<Vec<_>>();
    json_response(
        200,
        "OK",
        json!({"object": "list", "data": data}),
        "plugin",
        None,
        "plugin provider model list",
    )
}

/// Gemini's native catalog shape (`GET /v1beta/models`).
pub(super) fn plugin_gemini_models_response(
    endpoint: &gateway_bridge::PluginProviderEndpoint,
) -> DebugHttpResponse {
    let models = endpoint
        .models
        .iter()
        .map(|model| {
            let display_name = if model.name.trim().is_empty() {
                model.id.as_str()
            } else {
                model.name.as_str()
            };
            json!({
                "name": format!("models/{}", model.id),
                "displayName": display_name,
            })
        })
        .collect::<Vec<_>>();
    json_response(
        200,
        "OK",
        json!({"models": models}),
        "plugin",
        None,
        "plugin provider Gemini model list",
    )
}

fn plugin_failure_response(
    route: &GatewayRoute,
    status: u16,
    code: &str,
    message: &str,
) -> DebugHttpResponse {
    let mut response = json_response(
        status,
        status_text_for(status),
        json!({"error": code, "message": message}),
        route.route_name,
        None,
        message,
    );
    response.cli_key = Some(route.cli_key);
    response.error_category = Some(code.to_string());
    response
}

fn status_text_for(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    }
}

/// Forward one `/plugin/<provider_id>` inference request. The provider is
/// synthesized from the plugin listing; conversion, SSE rewriting, usage
/// parsing and response shaping all come from `send_upstream_request`.
async fn forward_plugin_inference(
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    plugin_route: &PluginRoute,
) -> DebugHttpResponse {
    let middleware_state = MiddlewareState::new();
    let mut middleware_request: Option<DebugHttpRequest> = None;
    if let Some(middleware) = context.middleware() {
        if middleware.has_request_hooks() {
            let info = middleware_request_info(request, route, source_protocol_from_route(route));
            match middleware
                .run_on_request(&request.body, &info, &middleware_state)
                .await
            {
                RequestOutcome::Continue(body) => {
                    if body != request.body {
                        let mut rewritten = request.clone();
                        rewritten.body = body;
                        middleware_request = Some(rewritten);
                    }
                }
                RequestOutcome::Reject { status, message } => {
                    return middleware_reject_response(route, status, &message, &middleware_state);
                }
            }
        }
    }
    let request = middleware_request.as_ref().unwrap_or(request);

    // Direct plugin routes are real inference traffic: the same privacy
    // policy, blocking and restore path as the CLI takeover routes applies.
    let privacy = match if matches!(request.method.as_str(), "GET" | "HEAD")
        && request.body.is_empty()
    {
        Ok(None)
    } else {
        context
            .privacy
            .begin(route.cli_key.as_str(), &request.headers, &request.body, None)
    } {
        Ok(privacy) => privacy,
        Err(error) => {
            let mut response = json_response(
                400,
                "Bad Request",
                privacy_error_value(route, 400, "privacy_request_blocked", &error),
                route.route_name,
                None,
                &error,
            );
            response.cli_key = Some(route.cli_key);
            response.error_category = Some("privacy_request_blocked".to_string());
            return finalize_middleware_response(
                response,
                middleware_request.as_ref(),
                &middleware_state,
            );
        }
    };

    let Some(manager) = context.plugin_manager.as_ref() else {
        return finalize_middleware_response(
            plugin_failure_response(
                route,
                503,
                "plugin_runtime_missing",
                "The plugin runtime is not available in this build session.",
            ),
            middleware_request.as_ref(),
            &middleware_state,
        );
    };
    let requested_model =
        extract_requested_model(request, route).unwrap_or_else(|| "unknown".to_string());
    let endpoint = match gateway_bridge::resolve_plugin_provider_endpoint(
        manager,
        None,
        &plugin_route.provider_id,
        &requested_model,
        AiProtocol::OpenAiChat,
    )
    .await
    {
        Ok(endpoint) => endpoint,
        Err(message) => {
            return finalize_middleware_response(
                plugin_failure_response(route, 502, "plugin_provider_unavailable", &message),
                middleware_request.as_ref(),
                &middleware_state,
            )
        }
    };

    // Anthropic `count_tokens` must never be silently converted into a billable
    // non-Anthropic generation call; only Anthropic-protocol plugin endpoints
    // support it natively.
    let raw_request_path = request.path.split('?').next().unwrap_or_default();
    if raw_request_path.ends_with("/count_tokens")
        && endpoint.target_protocol != AiProtocol::AnthropicMessages
    {
        return finalize_middleware_response(
            plugin_failure_response(
                route,
                501,
                "unsupported_endpoint",
                &format!(
                    "Plugin provider '{}' uses {} protocol and does not support /v1/messages/count_tokens.",
                    endpoint.provider_id,
                    endpoint.target_protocol.as_str()
                ),
            ),
            middleware_request.as_ref(),
            &middleware_state,
        );
    }

    let mut provider = UpstreamProvider {
        supports_websockets: None,
        cli_key: route.cli_key,
        id: endpoint.provider_id.clone(),
        name: if endpoint.provider_name.trim().is_empty() {
            endpoint.provider_id.clone()
        } else {
            endpoint.provider_name.clone()
        },
        base_url: endpoint.base_url.clone(),
        api_key: "plugin-managed".to_string(),
        target_protocol: endpoint.target_protocol,
        auth_strategy: ProviderAuthStrategy::Bearer,
        is_full_url: false,
        sort_index: None,
        meta: ProviderGatewayMeta::default(),
        model_mapping: UpstreamModelMapping::default(),
        plugin_provider: Some(PluginProviderRef {
            plugin_spec: endpoint.plugin_spec.clone(),
            provider_id: endpoint.provider_id.clone(),
            account_key: None,
            account_strategy: PluginAccountStrategy::AutoRotate,
        }),
    };

    let settings = context.settings_snapshot();
    let app_config = settings.effective_app_config(route.cli_key);
    let upstream_response_snapshot_limit = settings
        .store_response_body
        .then(|| settings.log_max_body_size_kb.saturating_mul(1024) as usize);
    let result = send_upstream_request(
        context,
        request,
        db,
        route,
        &mut provider,
        &requested_model,
        &requested_model,
        settings.thinking_rectifier_enabled,
        settings.responses_encrypted_content_rectifier_enabled,
        settings.thinking_budget_rectifier_enabled,
        settings.cache_injection_enabled,
        settings.codex_compaction_native_passthrough_enabled,
        None,
        app_config.non_streaming_timeout_secs,
        app_config.streaming_idle_timeout_secs,
        upstream_response_snapshot_limit,
        privacy.as_ref(),
        &middleware_state,
    )
    .await;

    let mut response = match result {
        Ok(mut response) => {
            response.cli_key = Some(route.cli_key);
            response.provider_id = Some(provider.id.clone());
            response.provider_name = Some(provider.name.clone());
            response.provider_type = provider.meta.provider_type.clone();
            response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
            response.pricing_model_source = Some(provider.meta.pricing_model_source.clone());
            response.requested_model = Some(requested_model.clone());
            response.upstream_model_id = Some(requested_model.clone());
            response.attempt_count = 1;
            response.provider_attempt_count = 1;
            response
        }
        Err(error) => {
            if matches!(
                error.kind,
                GatewayFailureKind::RequestSchema | GatewayFailureKind::GatewayParse
            ) {
                local_request_schema_failure_response(
                    route,
                    &provider,
                    &requested_model,
                    &requested_model,
                    error,
                    1,
                    1,
                    false,
                )
            } else {
                let category = model_health::classify_failure(error.kind).category;
                let mut response = json_response(
                    502,
                    "Bad Gateway",
                    json!({
                        "error": "upstream_forward_failed",
                        "message": error.message,
                    }),
                    route.route_name,
                    None,
                    "plugin upstream forwarding failed before a response was available",
                );
                response.cli_key = Some(route.cli_key);
                response.provider_id = Some(provider.id.clone());
                response.provider_name = Some(provider.name.clone());
                response.requested_model = Some(requested_model.clone());
                response.upstream_model_id = Some(requested_model.clone());
                response.upstream_request_body = error.upstream_request_body;
                response.target_protocol = Some(provider.target_protocol);
                response.upstream_response_body = error.upstream_response_body;
                response.upstream_response_body_bytes = error.upstream_response_body_bytes;
                response.error_category = Some(category.to_string());
                response.attempt_count = 1;
                response.provider_attempt_count = 1;
                response
            }
        }
    };
    if let Some(privacy) = privacy {
        privacy.set_usage_provider(response.provider_type.clone());
        privacy.set_usage_gateway_generated(matches!(
            (response.source_protocol, response.target_protocol),
            (Some(source), Some(target)) if source != target
        ));
        if let Some(stream) = response.body_stream.take() {
            response.body_stream = Some(
                crate::coding::proxy_gateway::privacy::stream::restore_sse_stream(
                    stream,
                    privacy.clone(),
                ),
            );
        } else {
            if let Ok(value) = serde_json::from_slice(&response.body) {
                privacy.remember_response(&value);
            }
            match privacy.restore(&response.body) {
                Ok(body) => {
                    let original = std::mem::replace(&mut response.body, body);
                    if original != response.body && response.upstream_response_body.is_none() {
                        response.upstream_response_body_bytes = original.len() as u64;
                        response.upstream_response_body = Some(original);
                    }
                    response.response_body_bytes = response.body.len() as u64;
                    response.headers.retain(|(name, _)| {
                        !name.eq_ignore_ascii_case("content-length")
                            && !name.eq_ignore_ascii_case("etag")
                    });
                }
                Err(error) => {
                    privacy.fail();
                    if response.upstream_url.is_some() && response.upstream_status_code.is_none() {
                        response.upstream_status_code = Some(response.status_code);
                    }
                    response.status_code = 502;
                    response.status_text = "Bad Gateway".into();
                    response.body = privacy_error_value(
                        route,
                        502,
                        "privacy_restore_failed",
                        &error,
                    )
                    .to_string()
                    .into_bytes();
                    response.response_body_bytes = response.body.len() as u64;
                    response.headers =
                        vec![("Content-Type".into(), "application/json".into())];
                    response.error_category = Some("privacy_restore_failed".into());
                    response.note = error;
                }
            }
        }
        response.privacy = Some(privacy);
    }
    apply_response_middleware(context, request, route, &mut response, &middleware_state).await;
    finalize_middleware_response(response, middleware_request.as_ref(), &middleware_state)
}

/// Build the middleware request context shared by every hook.
fn middleware_request_info(
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    source_protocol: Option<AiProtocol>,
) -> RequestInfo {
    RequestInfo {
        protocol: source_protocol
            .map(middleware_protocol_name)
            .unwrap_or_else(|| route.route_name.to_string()),
        model: extract_requested_model(request, route).unwrap_or_default(),
        stream: request_declares_streaming(request) || route_declares_streaming(route),
        path: route.forwarded_path.clone(),
        // Magpie's `ctx.agent` is the CLI family the request came from.
        agent: route.cli_key.as_str().to_string(),
        caller: None,
    }
}

/// Magpie's middleware protocol vocabulary (`gwmw.Info.Protocol`), which is
/// not the gateway's internal `AiProtocol::as_str()` spelling.
fn middleware_protocol_name(protocol: AiProtocol) -> String {
    match protocol {
        AiProtocol::AnthropicMessages => "anthropic",
        AiProtocol::OpenAiChat => "chat",
        AiProtocol::OpenAiResponses => "responses",
        AiProtocol::GeminiNative => "gemini",
    }
    .to_string()
}

fn middleware_reject_response(
    route: &GatewayRoute,
    status: u16,
    message: &str,
    middleware_state: &MiddlewareState,
) -> DebugHttpResponse {
    let mut response = json_response(
        status,
        status_text_for(status),
        privacy_error_value(route, status, "middleware_rejected", message),
        route.route_name,
        None,
        "gateway middleware rejected the request",
    );
    response.cli_key = Some(route.cli_key);
    response.error_category = Some("middleware_rejected".to_string());
    // `RequestOutcome::Reject` does not carry the body a preceding `onRequest`
    // module rewrote, so only the rewrite markers can be preserved here.
    response.observations.merge_middleware_rewrites(
        &middleware_state.request_rewrites(),
        &middleware_state.provider_rewrites(),
        &middleware_state.response_rewrites(),
    );
    response.middleware_state = Some(middleware_state.clone());
    response
}

/// Attach middleware bookkeeping to a local (pre-upstream) failure.
///
/// When `onRequest` rewrote the body but routing/provider selection failed
/// before the request was sent, the detail must still show the rewritten
/// body; that is the only way to explain why the client's original body is
/// not what the upstream would have received. The client-facing
/// `request_body` intentionally stays the original inbound body.
fn finalize_middleware_response(
    mut response: DebugHttpResponse,
    rewritten_request: Option<&DebugHttpRequest>,
    middleware_state: &MiddlewareState,
) -> DebugHttpResponse {
    if response.upstream_url.is_none() && response.upstream_request_body.is_none() {
        if let Some(rewritten) = rewritten_request {
            response.upstream_request_body = Some(rewritten.body.clone());
        }
    }
    response.observations.merge_middleware_rewrites(
        &middleware_state.request_rewrites(),
        &middleware_state.provider_rewrites(),
        &middleware_state.response_rewrites(),
    );
    response.middleware_state = Some(middleware_state.clone());
    response
}

/// Apply `onResponse` (non-streaming) or wrap the body with `onEvent`
/// (streaming). Fail-open: a middleware that cannot run leaves the response
/// untouched (`run_on_*` already returns its input on failure).
pub(super) async fn apply_response_middleware(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    response: &mut DebugHttpResponse,
    state: &MiddlewareState,
) {
    let Some(middleware) = context.middleware() else {
        return;
    };
    if response.body_stream.is_some() {
        // Only SSE has frames to hand to `onEvent`; an NDJSON/plain stream
        // must be forwarded chunk by chunk, never buffered until its end.
        if middleware.has_event_hooks() && response_is_sse_header_pairs(&response.headers) {
            let info = middleware_request_info(request, route, source_protocol_from_route(route));
            if let Some(stream) = response.body_stream.take() {
                if let Some(session) = middleware.open_event_session(&info, state).await {
                    response.body_stream = Some(sse_middleware_stream(stream, session));
                } else {
                    response.body_stream = Some(stream);
                }
            }
        }
        return;
    }
    if !middleware.has_response_hooks() || response.body.is_empty() {
        return;
    }
    let info = middleware_request_info(request, route, source_protocol_from_route(route));
    let body = middleware
        .run_on_response(&response.body, &info, response.status_code, state)
        .await;
    if body != response.body {
        response.response_body_bytes = body.len() as u64;
        response.body = body;
        response
            .headers
            .retain(|(name, _)| !name.eq_ignore_ascii_case(CONTENT_LENGTH.as_str()));
    }
}

struct SseMiddlewareState {
    inner: DebugBodyStream,
    buffer: Vec<u8>,
    /// One compiled `onEvent` runtime per middleware, kept for the stream.
    session: EventSession,
    finished: bool,
    output: std::collections::VecDeque<Vec<u8>>,
}

impl SseMiddlewareState {
    /// Split one complete SSE frame (terminated by a blank line) off the
    /// buffer. An unterminated tail waits for the next chunk.
    fn take_frame(&mut self) -> Option<Vec<u8>> {
        let delimiter = self
            .buffer
            .windows(2)
            .position(|window| window == b"\n\n")
            .map(|index| (index, 2))
            .or_else(|| {
                self.buffer
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|index| (index, 4))
            })?;
        let end = delimiter.0 + delimiter.1;
        Some(self.buffer.drain(..end).collect())
    }
}

pub(super) fn sse_middleware_stream(inner: DebugBodyStream, session: EventSession) -> DebugBodyStream {
    let state = SseMiddlewareState {
        inner,
        buffer: Vec::new(),
        session,
        finished: false,
        output: std::collections::VecDeque::new(),
    };
    Box::pin(futures_util::stream::unfold(
        state,
        |mut state| async move {
            loop {
                if let Some(chunk) = state.output.pop_front() {
                    return Some((Ok(chunk), state));
                }
                if let Some(frame) = state.take_frame() {
                    if let Some(rewritten) = rewrite_sse_frame(&state.session, &frame).await {
                        state.output.push_back(rewritten);
                    }
                    continue;
                }
                if state.finished {
                    if state.buffer.is_empty() {
                        return None;
                    }
                    let tail = std::mem::take(&mut state.buffer);
                    return Some((Ok(tail), state));
                }
                match state.inner.next().await {
                    Some(Ok(chunk)) => state.buffer.extend_from_slice(&chunk),
                    Some(Err(error)) => return Some((Err(error), state)),
                    None => state.finished = true,
                }
            }
        },
    ))
}

/// Run `onEvent` for one frame. `None` means the middleware dropped it.
async fn rewrite_sse_frame(session: &EventSession, frame: &[u8]) -> Option<Vec<u8>> {
    let Ok(text) = std::str::from_utf8(frame) else {
        return Some(frame.to_vec());
    };
    let mut event_name = String::new();
    let mut data = String::new();
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_name = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    if data.is_empty() {
        return Some(frame.to_vec());
    }
    let name = if event_name.is_empty() {
        "message"
    } else {
        event_name.as_str()
    };
    match session.run_frame(name, data.as_bytes()).await {
        EventOutcome::Keep => Some(frame.to_vec()),
        EventOutcome::Drop => None,
        EventOutcome::Replace(replacement) => {
            let text = String::from_utf8_lossy(&replacement);
            Some(format!("event: {name}\ndata: {text}\n\n").into_bytes())
        }
    }
}

fn is_cli_route_probe(request: &DebugHttpRequest, route: &GatewayRoute) -> bool {
    if !matches!(request.method.as_str(), "GET" | "HEAD") {
        return false;
    }
    match route.cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => route.forwarded_path == "/",
        GatewayCliKey::Codex => route.forwarded_path == "/v1",
        GatewayCliKey::Grok => route.forwarded_path == "/v1",
        GatewayCliKey::Kimi => route.forwarded_path == "/v1",
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => route.forwarded_path == "/v1",
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => route.forwarded_path == "/v1beta",
        GatewayCliKey::OpenCode => false,
    }
}

/// Anthropic Messages gateways receive a best-effort connection-warming probe
/// (`HEAD/GET /api/hello`) from both Claude Desktop (3P gateway) and Claude
/// Code. Return 200 locally without touching any upstream provider.
fn is_gateway_hello_probe(request: &DebugHttpRequest, route: &GatewayRoute) -> bool {
    matches!(request.method.as_str(), "GET" | "HEAD")
        && route.forwarded_path == "/api/hello"
        && matches!(
            route.cli_key,
            GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop
        )
}

async fn forward_to_upstream(
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    options: &GatewayRequestOptions,
    privacy: Option<&PrivacyRequest>,
    middleware_state: &MiddlewareState,
) -> DebugHttpResponse {
    let requested_model =
        extract_requested_model(request, route).unwrap_or_else(|| "unknown".to_string());
    let aux_task = (route.cli_key == GatewayCliKey::Codex)
        .then(|| {
            crate::coding::proxy_gateway::runtime::compat::codex_aux_task::classify_codex_aux_task(
                request,
            )
        })
        .flatten();
    let mut provider_candidates = match context.load_candidate_providers(db, route.cli_key).await {
        Ok(provider_candidates) if !provider_candidates.providers.is_empty() => provider_candidates,
        Ok(_) => {
            let mut response = json_response(
                502,
                "Bad Gateway",
                json!({
                    "error": "gateway_provider_missing",
                    "message": format!("No enabled provider for {}", route.cli_key.as_str()),
                }),
                route.route_name,
                None,
                "matched CLI gateway route, but no enabled upstream provider is configured",
            );
            response.cli_key = Some(route.cli_key);
            response.requested_model = Some(requested_model);
            response.error_category = Some("provider_missing".to_string());
            return response;
        }
        Err(error) => {
            let mut response = json_response(
                502,
                "Bad Gateway",
                json!({
                    "error": "gateway_provider_load_failed",
                    "message": error,
                }),
                route.route_name,
                None,
                "failed to resolve upstream provider candidates",
            );
            response.cli_key = Some(route.cli_key);
            response.requested_model = Some(requested_model);
            response.error_category = Some("provider_load_failed".to_string());
            return response;
        }
    };
    if let Some(provider_override_id) = options.provider_override_id.as_deref() {
        provider_candidates
            .providers
            .retain(|provider| provider.id == provider_override_id);
        if provider_candidates.providers.is_empty() {
            let mut response = json_response(
                502,
                "Bad Gateway",
                json!({
                    "error": "gateway_provider_missing",
                    "message": format!(
                        "Provider '{}' is not an enabled Gateway candidate for {}",
                        provider_override_id,
                        route.cli_key.as_str(),
                    ),
                }),
                route.route_name,
                None,
                "test request specified a provider that is not available for this CLI route",
            );
            response.cli_key = Some(route.cli_key);
            response.requested_model = Some(requested_model);
            response.error_category = Some("provider_missing".to_string());
            return response;
        }
    }
    // Connectivity tests pin a provider and model; never rewrite those requests.
    let allow_provider_model_mapping = options.provider_override_id.is_none();
    // Aggregate mode resolves the target site from the model prefix instead of
    // from the manifest's primary provider. The prefix is authoritative, so the
    // per-channel default/family mapping must not run for it.
    let aggregate_selection = provider_candidates
        .selection
        .as_ref()
        .filter(|selection| selection.mode == GatewayProxyMode::Aggregate);
    // Claude family + Codex default-model rewrite only run in failover mode.
    // Grok always rewrites when allowed (CLI takeover hardcodes model=grok-build).
    let apply_failover_model_mapping = allow_provider_model_mapping
        && aggregate_selection.is_none()
        && !provider_candidates
            .selection
            .as_ref()
            .is_some_and(|selection| selection.mode == GatewayProxyMode::Single);
    let mut providers = provider_candidates.providers;

    // Aggregate routing is shared with the Responses WebSocket transport so
    // HTTP requests use the persisted slug table, bare-name ambiguity policy,
    // and candidate ordering shared by this request pipeline.
    let mut aggregate_upstream_model: Option<String> = None;
    let mut aggregate_model_is_explicit = false;
    if let Some(selection) = aggregate_selection {
        let aggregate = match resolve_aggregate_request_candidates(
            &requested_model,
            selection,
            providers,
            allow_provider_model_mapping,
        ) {
            Ok(aggregate) => aggregate,
            Err(AggregateRoutingError::Unknown(message)) => {
                let mut response = json_response(
                    404,
                    "Not Found",
                    json!({
                        "error": "gateway_aggregate_model_unknown",
                        "message": message,
                    }),
                    route.route_name,
                    None,
                    "aggregate model did not resolve to an enabled candidate",
                );
                response.cli_key = Some(route.cli_key);
                response.requested_model = Some(requested_model);
                response.error_category = Some("model_not_found".to_string());
                return response;
            }
            Err(AggregateRoutingError::Ambiguous {
                model,
                provider_names,
            }) => {
                let message = format!(
                    "Bare aggregate model '{}' is declared by multiple selected sites ({}); use a site-qualified model slug.",
                    model,
                    provider_names.join(", "),
                );
                let mut response = json_response(
                    409,
                    "Conflict",
                    json!({
                        "error": "gateway_aggregate_model_ambiguous",
                        "message": message,
                    }),
                    route.route_name,
                    None,
                    "bare aggregate model is declared by multiple selected sites",
                );
                response.cli_key = Some(route.cli_key);
                response.requested_model = Some(requested_model);
                response.error_category = Some("model_ambiguous".to_string());
                return response;
            }
        };
        aggregate_upstream_model = Some(aggregate.route.upstream_model);
        aggregate_model_is_explicit = aggregate.route.explicit;
        providers = aggregate.providers;
    }

    let settings = context.settings_snapshot();
    let app_config = settings.effective_app_config(route.cli_key);
    // Settings are normalized before they reach runtime; parse errors here only
    // cover corrupted in-memory state and should not be a normal save path.
    let retryable_status_codes =
        crate::coding::proxy_gateway::retryable_status::retryable_status_code_set(
            &settings.retryable_status_codes,
        )
        .unwrap_or_else(|_| {
            crate::coding::proxy_gateway::retryable_status::default_retryable_status_codes()
                .into_iter()
                .collect()
        });
    let upstream_response_snapshot_limit = settings
        .store_response_body
        .then(|| settings.log_max_body_size_kb.saturating_mul(1024) as usize);
    refresh_health_registry(context);
    let mut health_changed = false;
    let mut attempt_count = 0_u32;
    let mut retry_count = 0_u32;
    let mut attempted_provider_count = 0_u32;
    let mut last_failure_response = None;
    let mut provider_attempts = Vec::new();
    let mut skipped_by_health = Vec::new();
    let mut skipped_by_declaration = Vec::new();
    // The single-provider shortcut below means "this deployment has one
    // candidate site", not "the cross-site gate pinned *this* request to one
    // site". With cross-site failover disabled the list is narrowed on purpose,
    // so the cooldown filter has to stay on: otherwise a cooling site would be
    // hammered with requests it is expected to fail, instead of answering
    // `model_temporarily_unavailable` (`error_category: cooling_down`) as the
    // request-level policy intends.
    let is_single_provider = providers.len() == 1
        && aggregate_selection.is_none_or(|selection| selection.cross_site_failover);
    // Catalog filtering (issue #414) only engages when at least one candidate
    // declares a catalog at all. A provider without one declares nothing, and
    // treating that as "serves nothing" would refuse every request for every
    // CLI whose config carries no model catalog (Claude, Gemini, …). Requiring a
    // maintained catalog somewhere keeps those deployments on the old behavior.
    //
    // This guard deliberately looks at `declared_models` only, *not* at
    // `default_model`, even though the skip predicate below counts both. Every
    // provider carries some default model (Grok hardcodes `grok-build`, Kimi
    // and Codex read their own config), so widening the guard would arm the
    // filter for exactly the catalog-less CLIs it exists to protect. (Kimi and
    // Grok configs do carry `modelCatalog.models`, so they are protected by the
    // same-source `default_model` branch instead, not by this guard.)
    let any_candidate_declares_models = settings.skip_undeclared_models
        && providers
            .iter()
            .any(|provider| !provider.meta.declared_models.is_empty());
    let candidate_count = providers.len();
    let mut skipped_by_aux_config: Vec<(String, String, Option<String>)> = Vec::new();

    'providers: for provider in providers {
        // Aggregate mode never runs the per-CLI default/family mapping: the
        // prefix (or the published slug) already names the exact upstream
        // model. A bare model name, though, is a user-typed model id exactly
        // like in the other modes, so its per-channel rewrite rules still apply.
        //
        // Auxiliary resolution judges the model this request resolves to on the
        // candidate, never the raw requested name: an aggregate slug never
        // appears in a site's `declared_models`, so judging the slug would
        // make every automatic-mode auxiliary turn fall back to the site
        // default (or forward the slug itself when the site has no catalog).
        let aux_requested_model = aggregate_upstream_model
            .as_deref()
            .unwrap_or(requested_model.as_str());
        let aux_resolution = match aux_task.as_ref() {
            Some(task) => match resolve_codex_aux_model(
                aux_requested_model,
                &provider,
                task,
                allow_provider_model_mapping,
            ) {
                Ok(resolution) => resolution,
                Err(error) => {
                    // A per-candidate config error must not poison another
                    // candidate that can serve this auxiliary call.
                    if candidate_count > 1 {
                        skipped_by_aux_config.push((
                            provider.name.clone(),
                            error,
                            aux_configured_mode(task, &provider),
                        ));
                        continue;
                    }
                    let mut response = json_response(
                        400,
                        "Bad Request",
                        json!({
                            "error": error,
                            "message": format!(
                                "Codex auxiliary task '{}' (requested model '{}') cannot use provider '{}': {error}",
                                task.raw_kind(),
                                requested_model,
                                provider.name,
                            ),
                        }),
                        route.route_name,
                        None,
                        "auxiliary model route is incomplete for the selected provider",
                    );
                    response.cli_key = Some(route.cli_key);
                    response.requested_model = Some(requested_model.clone());
                    response.aux_task = Some(task.kind());
                    response.aux_route_source = Some("none".to_string());
                    response.auxiliary = Some(aux_error_metadata(task, &provider, error));
                    return response;
                }
            },
            None => None,
        };
        let aux_route_source = aux_resolution
            .as_ref()
            .map(|resolution| resolution.source.to_string());
        let upstream_model_id = match aux_resolution {
            Some(resolution) => resolution.model,
            None => match aggregate_upstream_model.as_deref() {
                Some(model) => resolve_aggregate_upstream_model(
                    model,
                    aggregate_model_is_explicit,
                    &provider,
                    allow_provider_model_mapping,
                ),
                None => resolve_upstream_model_id(
                    request,
                    &requested_model,
                    &provider,
                    apply_failover_model_mapping,
                    allow_provider_model_mapping,
                ),
            },
        };
        // Both configured routes name an exact upstream model; only automatic
        // mode is subject to the catalog filter.
        let aux_model_is_configured =
            matches!(aux_route_source.as_deref(), Some("explicit" | "main"));
        let health_key = ProviderModelHealthKey {
            cli_key: route.cli_key,
            provider_id: provider.id.clone(),
            upstream_model_id: upstream_model_id.clone(),
        };

        // 单渠道代理跳过健康过滤，始终尝试转发；但“跨站故障转移已禁用”把本次
        // 请求收窄到单站点时不算单渠道部署，冷却过滤必须继续生效（见上）。
        if !is_single_provider && !is_model_available(context, &health_key) {
            skipped_by_health.push(provider.name.clone());
            continue;
        }

        // Catalog filter (issue #414): a site that does not list this model is
        // skipped rather than tried and failed, so failover no longer spends a
        // wasted request on every channel that was never going to serve it.
        // Same shape as the cooldown skip above — no attempt counted, no health
        // penalty — and the single-provider shortcut applies for the same
        // reason: with one candidate there is nothing to fail over to.
        if !aux_model_is_configured
            && !is_single_provider
            && is_undeclared_model_skip(
                settings.skip_undeclared_models,
                any_candidate_declares_models,
                &provider,
                &upstream_model_id,
            )
        {
            skipped_by_declaration.push(provider.name.clone());
            continue;
        }

        attempted_provider_count = attempted_provider_count.saturating_add(1);
        let mut provider_retry_count = 0_u32;
        let mut force_strip_responses_opaque_state: Option<bool> = None;
        let mut is_opaque_state_rectifier_retry = false;
        loop {
            if !is_opaque_state_rectifier_retry
                && attempt_count > 0
                && retry_count >= app_config.max_retry_count
            {
                break 'providers;
            }

            let current_attempt_is_rectifier_retry =
                std::mem::take(&mut is_opaque_state_rectifier_retry);
            if !current_attempt_is_rectifier_retry {
                attempt_count = attempt_count.saturating_add(1);
                if attempt_count > 1 {
                    retry_count = retry_count.saturating_add(1);
                }
            }

            // Resolve once per attempt so forwarding and every failure path
            // share the actual model and protocol, including Copilot warmups.
            let upstream_model_id =
                effective_upstream_model_id_for_request(&provider, &upstream_model_id, request)
                    .into_owned();
            let mut provider =
                effective_upstream_provider_for_request(&provider, &upstream_model_id);
            match send_upstream_request(
                context,
                request,
                db,
                route,
                &mut provider,
                &requested_model,
                &upstream_model_id,
                settings.thinking_rectifier_enabled,
                settings.responses_encrypted_content_rectifier_enabled,
                settings.thinking_budget_rectifier_enabled,
                settings.cache_injection_enabled,
                settings.codex_compaction_native_passthrough_enabled,
                force_strip_responses_opaque_state,
                app_config.non_streaming_timeout_secs,
                app_config.streaming_idle_timeout_secs,
                upstream_response_snapshot_limit,
                privacy,
                middleware_state,
            )
            .await
            {
                Ok(mut response) => {
                    response.cli_key = Some(route.cli_key);
                    response.provider_id = Some(provider.id.clone());
                    response.provider_name = Some(provider.name.clone());
                    response.provider_type = provider.meta.provider_type.clone();
                    response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
                    response.pricing_model_source =
                        Some(provider.meta.pricing_model_source.clone());
                    response.requested_model = Some(requested_model.clone());
                    response.upstream_model_id = Some(upstream_model_id.clone());
                    response.aux_task = aux_task.as_ref().map(|task| task.kind());
                    response.aux_route_source = aux_route_source.clone();
                    response.attempt_count = attempt_count;
                    response.provider_attempt_count = provider_retry_count.saturating_add(1);
                    response.failover = attempted_provider_count > 1;

                    if response.is_streaming {
                        match validate_streaming_first_chunk(
                            &mut response,
                            app_config.streaming_first_byte_timeout_secs,
                        )
                        .await
                        {
                            Ok(()) => {}
                            Err(error) => {
                                let failure_kind = error.kind;
                                let category =
                                    model_health::classify_failure(failure_kind).category;
                                // A protocol failure envelope is a valid HTTP/SSE delivery
                                // from the selected upstream, not evidence that its model is
                                // unhealthy. Keep the failure response/category unchanged,
                                // but do not let repeated 2xx SSE envelopes cool the model.
                                let is_2xx_sse_protocol_error = failure_kind
                                    == GatewayFailureKind::UpstreamBadRequest
                                    && error.message == FIRST_CHUNK_PROTOCOL_ERROR_MESSAGE
                                    && (200..300).contains(&response.status_code)
                                    && response_is_sse_header_pairs(&response.headers);
                                // HTTP 200 SSE pre-first-output opaque-state rejection
                                // (e.g. Azure foreign resource, invalid encrypted_content,
                                // or foreign item id prefix): strip opaque state and retry
                                // once on the same provider without cooling health.
                                if is_2xx_sse_protocol_error
                                    && force_strip_responses_opaque_state.is_none()
                                    && settings.responses_encrypted_content_rectifier_enabled
                                    && provider.target_protocol == AiProtocol::OpenAiResponses
                                    && !route_is_openai_responses_compact(route)
                                {
                                    if let Some(opaque_err) = error
                                        .upstream_response_body
                                        .as_deref()
                                        .and_then(detect_responses_opaque_state_error_in_sse)
                                    {
                                        if let Some(sent_body) =
                                            response.upstream_request_body.as_deref()
                                        {
                                            if opaque_err.should_cache_cipher {
                                                context
                                                    .side_stores
                                                    .remember_rejected_responses_ciphers(
                                                        provider_config_identity(&provider),
                                                        sent_body,
                                                        opaque_err
                                                            .message
                                                            .as_deref()
                                                            .unwrap_or_default(),
                                                    );
                                            }
                                            if build_responses_encrypted_content_rectified_body(
                                                sent_body,
                                                opaque_err.strip_item_ids,
                                            )
                                            .ok()
                                            .flatten()
                                            .is_some()
                                            {
                                                force_strip_responses_opaque_state =
                                                    Some(opaque_err.strip_item_ids);
                                                is_opaque_state_rectifier_retry = true;
                                                continue;
                                            }
                                        }
                                    }
                                }
                                if !options.disable_health_mutation && !is_2xx_sse_protocol_error {
                                    health_changed |=
                                        record_health_failure(context, &health_key, failure_kind);
                                }
                                let failure_response = streaming_first_chunk_failure_response(
                                    route,
                                    &provider,
                                    &requested_model,
                                    &upstream_model_id,
                                    response,
                                    error,
                                    category,
                                    attempt_count,
                                    provider_retry_count.saturating_add(1),
                                    attempted_provider_count > 1,
                                );
                                provider_attempts.push(provider_attempt_log(&failure_response));
                                last_failure_response = Some(failure_response);
                                if can_retry_current_provider(
                                    failure_kind,
                                    provider_retry_count,
                                    app_config.per_provider_retry_count,
                                    retry_count,
                                    app_config.max_retry_count,
                                ) {
                                    provider_retry_count = provider_retry_count.saturating_add(1);
                                    wait_before_retry(app_config.retry_interval_secs).await;
                                    continue;
                                }
                                continue 'providers;
                            }
                        }
                    }

                    if let Some(failure_kind) = classify_success_protocol_error(&response)
                        .or_else(|| classify_empty_success_response(&response))
                        .or_else(|| classify_status_failure(response.status_code))
                    {
                        let category = model_health::classify_failure(failure_kind).category;
                        if failure_kind == GatewayFailureKind::EmptyResponse {
                            response = empty_success_failure_response(
                                route,
                                &provider,
                                &requested_model,
                                &upstream_model_id,
                                response,
                                attempt_count,
                                provider_retry_count.saturating_add(1),
                                attempted_provider_count > 1,
                            );
                        }
                        response.error_category = Some(category.to_string());
                        if !options.disable_health_mutation {
                            health_changed |=
                                record_health_failure(context, &health_key, failure_kind);
                        }
                        if should_retry_status_or_kind(
                            Some(response.status_code),
                            failure_kind,
                            &retryable_status_codes,
                        ) {
                            provider_attempts.push(provider_attempt_log(&response));
                            last_failure_response = Some(response);
                            if can_retry_current_provider(
                                failure_kind,
                                provider_retry_count,
                                app_config.per_provider_retry_count,
                                retry_count,
                                app_config.max_retry_count,
                            ) {
                                provider_retry_count = provider_retry_count.saturating_add(1);
                                wait_before_retry(app_config.retry_interval_secs).await;
                                continue;
                            }
                            continue 'providers;
                        }
                    } else {
                        if !options.disable_health_mutation {
                            health_changed |= record_health_success(context, &health_key);
                        }
                    }

                    save_health_registry_if_needed(context, health_changed);
                    emit_failover_event_if_needed(
                        context,
                        route.cli_key,
                        last_failure_response.as_ref(),
                        &response,
                    );
                    provider_attempts.push(provider_attempt_log(&response));
                    response.provider_attempts = provider_attempts;
                    return response;
                }
                Err(error) => {
                    // Local deterministic errors must not same-provider retry or failover.
                    if matches!(
                        error.kind,
                        GatewayFailureKind::RequestSchema | GatewayFailureKind::GatewayParse
                    ) {
                        save_health_registry_if_needed(context, health_changed);
                        let mut response = local_request_schema_failure_response(
                            route,
                            &provider,
                            &requested_model,
                            &upstream_model_id,
                            error,
                            attempt_count,
                            provider_retry_count.saturating_add(1),
                            attempted_provider_count > 1,
                        );
                        response.provider_attempts = provider_attempts;
                        return response;
                    }
                    let category = model_health::classify_failure(error.kind).category;
                    if !options.disable_health_mutation {
                        health_changed |= record_health_failure(context, &health_key, error.kind);
                    }
                    let mut response = json_response(
                        502,
                        "Bad Gateway",
                        json!({
                            "error": "upstream_forward_failed",
                            "message": error.message,
                        }),
                        route.route_name,
                        None,
                        "upstream forwarding failed before a response was available",
                    );
                    response.cli_key = Some(route.cli_key);
                    response.provider_id = Some(provider.id.clone());
                    response.provider_name = Some(provider.name.clone());
                    response.provider_type = provider.meta.provider_type.clone();
                    response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
                    response.pricing_model_source =
                        Some(provider.meta.pricing_model_source.clone());
                    response.requested_model = Some(requested_model.clone());
                    response.upstream_model_id = Some(upstream_model_id.clone());
                    response.aux_task = aux_task.as_ref().map(|task| task.kind());
                    response.aux_route_source = aux_route_source.clone();
                    response.auxiliary = aux_task
                        .as_ref()
                        .map(|task| aux_metadata(task, &provider, false));
                    response.upstream_request_body = error.upstream_request_body;
                    response.target_protocol = Some(provider.target_protocol);
                    response.upstream_response_body = error.upstream_response_body;
                    response.upstream_response_body_bytes = error.upstream_response_body_bytes;
                    response.error_category = Some(category.to_string());
                    response.attempt_count = attempt_count;
                    response.provider_attempt_count = provider_retry_count.saturating_add(1);
                    response.failover = attempted_provider_count > 1;
                    provider_attempts.push(provider_attempt_log(&response));
                    last_failure_response = Some(response);
                    if can_retry_current_provider(
                        error.kind,
                        provider_retry_count,
                        app_config.per_provider_retry_count,
                        retry_count,
                        app_config.max_retry_count,
                    ) {
                        provider_retry_count = provider_retry_count.saturating_add(1);
                        wait_before_retry(app_config.retry_interval_secs).await;
                        continue;
                    }
                    continue 'providers;
                }
            }
        }
    }

    save_health_registry_if_needed(context, health_changed);
    if let Some(mut response) = last_failure_response {
        response.provider_attempts = provider_attempts;
        return response;
    }

    if let Some((provider_name, error, configured_mode)) = skipped_by_aux_config.first() {
        let task_label = aux_task
            .as_ref()
            .map(CodexAuxTask::raw_kind)
            .unwrap_or_else(|| "unknown".to_string());
        let mut response = json_response(
            400,
            "Bad Request",
            json!({
                "error": error,
                "message": format!(
                    "Codex auxiliary task '{task_label}' (requested model '{requested_model}') cannot use provider '{provider_name}': {error}",
                ),
            }),
            route.route_name,
            None,
            "every candidate failed to resolve the auxiliary model",
        );
        response.cli_key = Some(route.cli_key);
        response.requested_model = Some(requested_model);
        if let Some(task) = aux_task.as_ref() {
            response.aux_task = Some(task.kind());
            response.auxiliary = Some(GatewayAuxiliaryMetadata {
                configured_mode: configured_mode.clone(),
                raw_kind: Some(task.raw_kind()),
                target_protocol: None,
                shaped: false,
                // No upstream attempt was made, so the route was never applied.
                route_applied: false,
                route_error: Some(error.clone()),
            });
        }
        response.aux_route_source = Some("none".to_string());
        response.error_category = Some("aux_task_model_missing".to_string());
        response.provider_attempts = provider_attempts;
        return response;
    }

    // Every candidate was skipped before any request went out. Report which
    // filter did it: a catalog miss is a configuration problem the user can fix
    // (add the model to the site's catalog, or turn the filter off), while a
    // cooldown clears by itself — telling them apart is the difference between
    // a diagnosable 503 and a mystery.
    if skipped_by_health.is_empty() && !skipped_by_declaration.is_empty() {
        let mut response = json_response(
            503,
            "Service Unavailable",
            json!({
                "error": "model_not_declared_by_any_candidate",
                "message": format!(
                    "No candidate provider declares the model '{requested_model}'; no upstream request was attempted. Add it to a site's model catalog, or turn off 'skip undeclared models'.",
                ),
                "skipped_providers": skipped_by_declaration,
            }),
            route.route_name,
            None,
            "no candidate provider declares the requested model",
        );
        response.cli_key = Some(route.cli_key);
        response.requested_model = Some(requested_model);
        response.error_category = Some("model_not_declared".to_string());
        response.provider_attempts = provider_attempts;
        return response;
    }

    let mut response = json_response(
        503,
        "Service Unavailable",
        json!({
            "error": "model_temporarily_unavailable",
            "message": "All provider candidates for this model are cooling down; no upstream request was attempted.",
            "skipped_providers": skipped_by_health,
            "skipped_undeclared_providers": skipped_by_declaration,
        }),
        route.route_name,
        None,
        "all provider candidates are cooling down",
    );
    response.cli_key = Some(route.cli_key);
    response.requested_model = Some(requested_model);
    response.error_category = Some("cooling_down".to_string());
    response.provider_attempts = provider_attempts;
    response
}

fn force_aux_non_streaming_body(body: Vec<u8>) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    object.insert("stream".to_string(), Value::Bool(false));
    object.remove("stream_options");
    serde_json::to_vec(&value).unwrap_or(body)
}

fn force_aux_non_streaming_headers(headers: &mut UpstreamHeaders) {
    headers
        .map
        .insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers
        .preserved
        .retain(|header| !header.name.eq_ignore_ascii_case("accept"));
    headers.preserved.push(PreservedHeader {
        name: ACCEPT.as_str().to_string(),
        value: HeaderValue::from_static("application/json"),
    });
}

async fn send_upstream_request(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    db: &SqliteDbState,
    route: &GatewayRoute,
    provider: &mut UpstreamProvider,
    requested_model: &str,
    upstream_model_id: &str,
    thinking_rectifier_enabled: bool,
    responses_encrypted_content_rectifier_enabled: bool,
    thinking_budget_rectifier_enabled: bool,
    cache_injection_enabled: bool,
    codex_compaction_native_passthrough_enabled: bool,
    force_strip_responses_opaque_state: Option<bool>,
    non_streaming_timeout_secs: u64,
    streaming_idle_timeout_secs: u64,
    upstream_response_snapshot_limit: Option<usize>,
    privacy: Option<&PrivacyRequest>,
    middleware_state: &MiddlewareState,
) -> Result<DebugHttpResponse, GatewayForwardError> {
    let aux_task = (route.cli_key == GatewayCliKey::Codex)
        .then(|| classify_codex_aux_task(request))
        .flatten();
    let aux_shaping = aux_task.as_ref().is_some_and(CodexAuxTask::is_shaped);
    // Plugin providers delegate the transport, not the routing: resolve the
    // endpoint and its protocol first so conversion, URL building and headers
    // all see the effective provider. Also recognize custom providers whose
    // `base_url` explicitly targets this gateway's `/plugin/<provider_id>`
    // route so they dispatch in-process to the Bun host instead of looping
    // back over HTTP.
    if provider.plugin_provider.is_none() {
        let mut gateway_addrs = Vec::new();
        if let Some(listen_addr) = context.listen_addr() {
            gateway_addrs.push(listen_addr);
        }
        let settings_snapshot = context.settings_snapshot();
        for addr in super::super::self_loop::gateway_addrs_from_status_and_settings(
            None,
            Some(&settings_snapshot),
        ) {
            if !gateway_addrs.contains(&addr) {
                gateway_addrs.push(addr);
            }
        }
        if let Some(provider_id) =
            super::super::self_loop::extract_local_gateway_plugin_provider_id(
                &provider.base_url,
                &gateway_addrs,
            )
        {
            provider.plugin_provider = Some(PluginProviderRef {
                plugin_spec: String::new(),
                provider_id,
                account_key: None,
                account_strategy: crate::plugins::gateway_bridge::PluginAccountStrategy::AutoRotate,
            });
            // `##` marked the local `/plugin/<id>` URL as full; the plugin
            // endpoint replaces it with a base URL that still needs the
            // protocol path appended.
            provider.is_full_url = false;
        }
    }
    let mut plugin_endpoint: Option<gateway_bridge::PluginProviderEndpoint> = None;
    let mut plugin_account: Option<String> = None;
    if let Some(reference) = provider.plugin_provider.clone() {
        let Some(manager) = context.plugin_manager.as_ref() else {
            return Err(GatewayForwardError::new(
                format!(
                    "Plugin provider '{}' requires the plugin runtime, which is not available",
                    provider.name
                ),
                GatewayFailureKind::Connection,
            ));
        };
        let endpoint = gateway_bridge::resolve_plugin_provider_endpoint(
            manager,
            Some(&reference.plugin_spec),
            &reference.provider_id,
            requested_model,
            provider.target_protocol,
        )
        .await
        .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::Connection))?;
        provider.target_protocol = endpoint.target_protocol;
        provider.base_url = endpoint.base_url.clone();
        // The plugin endpoint is always a base URL; never keep the `##`
        // full-URL marker from the placeholder/local route.
        provider.is_full_url = false;
        plugin_account = Some(gateway_bridge::select_plugin_account(manager, &reference));
        plugin_endpoint = Some(endpoint);
    }
    let compact_compat = CodexResponsesCompactCompat::new(route, provider);
    let remote_compaction = RemoteCompactionCompat::resolve(
        route,
        Some(provider),
        codex_compaction_native_passthrough_enabled
            && should_attempt_native_remote_compaction(context, provider),
        &request.body,
    );
    let source_protocol = source_protocol_from_route(route);
    let conversion_route = compact_compat.conversion_route().or_else(|| {
        source_protocol.and_then(|source_protocol| conversion_route(source_protocol, provider))
    });
    if let Err(message) = compact_compat.validate_request(route, &request.body) {
        return Err(GatewayForwardError::new(
            message,
            GatewayFailureKind::RequestSchema,
        ));
    }
    let method = reqwest::Method::from_bytes(request.method.as_bytes()).map_err(|error| {
        GatewayForwardError::new(
            format!("Invalid HTTP method '{}': {error}", request.method),
            GatewayFailureKind::RequestSchema,
        )
    })?;
    let prepared_upstream_body = build_upstream_body_for_provider(
        request,
        requested_model,
        upstream_model_id,
        false,
        cache_injection_enabled,
        route.cli_key,
        source_protocol,
        provider.target_protocol,
        conversion_route,
        Some(&provider.meta),
        Some(context),
        Some(provider),
        route_declares_streaming(route),
        compact_compat,
        remote_compaction,
    )?;
    let mut upstream_body = prepared_upstream_body.body;
    if aux_shaping {
        upstream_body = force_aux_non_streaming_body(upstream_body);
    }
    let conversion_context = prepared_upstream_body.conversion_context;
    let lossy_warnings = prepared_upstream_body.lossy_warnings;
    let pipeline = prepared_upstream_body.pipeline;
    let pipeline_context = prepared_upstream_body.pipeline_context;
    let xai_namespace_restore_map = prepared_upstream_body.xai_namespace_restore_map;
    let observations = prepared_upstream_body.observations;
    if should_filter_known_invalid_responses_ciphers(
        responses_encrypted_content_rectifier_enabled,
        provider.target_protocol,
        compact_compat,
    ) {
        strip_known_invalid_responses_ciphers(context, provider, &mut upstream_body)?;
    }
    if let Some(strip_item_ids) = force_strip_responses_opaque_state {
        if let Some(rectified) =
            build_responses_encrypted_content_rectified_body(&upstream_body, strip_item_ids)?
        {
            upstream_body = rectified;
        }
    }
    let pre_on_provider_body = upstream_body.clone();
    if let Some(middleware) = context.middleware() {
        if middleware.has_provider_hooks() {
            let info = middleware_request_info(request, route, source_protocol);
            let target = ProviderTarget {
                id: provider.id.clone(),
                name: provider.name.clone(),
                account: plugin_account.clone().unwrap_or_default(),
                model: upstream_model_id.to_string(),
            };
            upstream_body = middleware
                .run_on_provider(&upstream_body, &info, &target, middleware_state)
                .await;
        }
    }
    if let Some(privacy) = privacy {
        upstream_body = privacy
            .prepare(&upstream_body, &provider.id)
            .map_err(|message| {
                privacy.fail();
                GatewayForwardError::new(message, GatewayFailureKind::RequestSchema)
            })?;
    }
    let upstream_body_snapshot = upstream_body.clone();
    let target_streaming =
        !aux_shaping && (request_declares_streaming(request) || route_declares_streaming(route));
    // Streaming must not use a total Client::timeout that covers the whole SSE body.
    let client = if target_streaming {
        http_client::client_streaming_no_compression(db).await
    } else {
        http_client::client_with_timeout_no_compression(db, non_streaming_timeout_secs.max(1)).await
    }
    .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::Connection))?;
    if let Some(copilot_token) = resolve_copilot_token_for_provider(&client, provider)
        .await
        .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::Connection))?
    {
        provider.api_key = copilot_token;
        provider.auth_strategy = ProviderAuthStrategy::Bearer;
    }
    let mut headers =
        build_upstream_headers(request, provider, Some(&upstream_body)).map_err(|message| {
            GatewayForwardError {
                message,
                kind: GatewayFailureKind::GatewayParse,
                upstream_request_body: None,
                upstream_response_body: None,
                upstream_response_body_bytes: 0,
            }
        })?;
    if aux_shaping {
        force_aux_non_streaming_headers(&mut headers);
    }
    let forwarded_path = upstream_forwarded_path(
        route,
        provider,
        conversion_route,
        upstream_model_id,
        target_streaming,
    );
    let upstream_url = build_provider_target_url(
        provider,
        forwarded_path.as_ref(),
        route.query.as_deref(),
        conversion_route,
        target_streaming,
        upstream_model_id,
    )
    .map_err(|message| GatewayForwardError::new(message, GatewayFailureKind::GatewayParse))?;

    if let Err(message) = ensure_not_self_loopback(&upstream_url, context.listen_addr()) {
        return Err(GatewayForwardError::new(
            message,
            GatewayFailureKind::RequestSchema,
        ));
    }

    let header_preserving_proxy = header_preserving_proxy(db).await;

    // Request-side capture is driven entirely by the log settings: both
    // switches off means the host is not asked for a wire request at all.
    let capture_settings = context.settings_snapshot();
    let plugin_capture = plugin_request_capture(&capture_settings);
    let captured_request: CapturedUpstreamRequest;
    let response = if let (Some(endpoint), Some(manager), Some(reference)) = (
        plugin_endpoint.as_ref(),
        context.plugin_manager.as_ref(),
        provider.plugin_provider.as_ref(),
    ) {
        // The plugin host owns the connection: pass the proxy the gateway
        // resolved for this database, if any.
        let plugin_proxy = match header_preserving_proxy.clone() {
            Some(Some(url)) => Some(url),
            _ => None,
        };
        let reply = gateway_bridge::send_via_plugin_host_with_capture(
            manager,
            reference,
            &endpoint.npm,
            upstream_model_id,
            upstream_url.as_str(),
            method.as_str(),
            &headers.map,
            &upstream_body,
            plugin_proxy.as_deref(),
            plugin_account.as_deref().unwrap_or(&reference.provider_id),
            plugin_capture,
        )
        .await
        .map_err(|message| {
            let mut error = GatewayForwardError::new(
                format!("Plugin upstream request failed: {message}"),
                GatewayFailureKind::Connection,
            );
            error.upstream_request_body = Some(upstream_body_snapshot.clone());
            error
        })?;
        captured_request = captured_plugin_request(
            reply.wire_request.as_ref(),
            &upstream_body,
            upstream_url.as_str(),
            &headers.map,
            &capture_settings,
        );
        UpstreamResponse::PluginStream {
            status: reqwest::StatusCode::from_u16(reply.status)
                .unwrap_or(reqwest::StatusCode::BAD_GATEWAY),
            headers: reply.headers,
            body: reply.body,
        }
    } else {
        captured_request = captured_gateway_request(&headers.map, &capture_settings);
        send_request_once(
            &client,
            method.clone(),
            &upstream_url,
            headers.clone(),
            upstream_body.clone(),
            non_streaming_timeout_secs.max(1),
            streaming_idle_timeout_secs.max(1),
            header_preserving_proxy.clone(),
        )
        .await
        .map_err(|mut error| {
            error.upstream_request_body = Some(upstream_body_snapshot.clone());
            error
        })?
    };

    let status = response.status();

    // Codex remote compaction v2 is served natively first and summarized only
    // when the upstream refuses it.
    //
    // `compaction_trigger` is an uncommon input item, and an upstream reached
    // through a Responses route is free to ignore it and answer an ordinary
    // assistant message — which Codex rejects with `got 0 from 1 output items`,
    // and which was never written under the summarization instruction anyway.
    // The reply therefore cannot be relayed on trust, and one that is not
    // exactly one `compaction` item is dropped in favour of a second,
    // summarizing request. Same shape as the rectifiers below: at most one
    // retry, never recursive.
    if remote_compaction.is_passthrough()
        && should_read_pass_through_compaction_reply(status.as_u16())
    {
        let status_code = status.as_u16();
        let response_is_sse_body =
            response_is_sse(response.headers()) && (200..400).contains(&status_code);
        // Headers for the relay case, taken before the body is consumed. The
        // reassembled body is decoded JSON, so it must not advertise an SSE or
        // encoded entity: both would send downstream handling looking for a
        // stream or a compression layer that is no longer there.
        let mut relay_headers = response.headers().clone();
        relay_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        relay_headers.remove(CONTENT_ENCODING);
        relay_headers.remove(CONTENT_LENGTH);
        let body = if response_is_sse_body {
            // A native item may arrive as SSE: Codex always asks for streaming
            // and the trigger rides along in that same request. Reassemble it
            // into the one-piece JSON the native check reads.
            let (_, aggregated) = aggregate_sse_stream_for_non_streaming_client(
                SseAggregateKind::from_protocol(provider.target_protocol),
                response.bytes_stream(),
                upstream_response_snapshot_limit,
            )
            .await
            .map_err(|mut error| {
                error.upstream_request_body = Some(upstream_body_snapshot.clone());
                error
            })?;
            aggregated
        } else {
            let encoding = get_content_encoding_from_header_map(response.headers());
            let raw_body = response
                .bytes_with_timeout(Some(Duration::from_secs(non_streaming_timeout_secs.max(1))))
                .await
                .map_err(|mut error| {
                    error.upstream_request_body = Some(upstream_body_snapshot.clone());
                    error
                })?;
            match maybe_decompress_encoded_body(
                encoding.as_deref(),
                raw_body,
                MAX_DECOMPRESSED_BODY_BYTES,
            ) {
                Ok((body, _)) => body,
                Err(error) => {
                    return Err(GatewayForwardError {
                        message: format!("Failed to decompress upstream response body: {error}"),
                        kind: GatewayFailureKind::GatewayParse,
                        upstream_request_body: Some(upstream_body_snapshot.clone()),
                        upstream_response_body: None,
                        upstream_response_body_bytes: 0,
                    });
                }
            }
        };

        if codex_remote_compaction::is_native_compaction_response(&body) {
            // The upstream implements v2 itself. Hand the reassembled reply back
            // as if it had arrived in one piece, so every downstream step
            // (pipelines, side stores, usage, the SSE re-render Codex waits on)
            // runs exactly as it does on any other Responses turn. The logged
            // upstream body is therefore the reassembled JSON rather than the
            // SSE it came in as — the same content, in the shape the rest of the
            // gateway reasons about.
            return build_gateway_response(
                request,
                route,
                provider,
                UpstreamResponse::Buffered {
                    status,
                    headers: relay_headers,
                    body,
                },
                upstream_body_snapshot,
                upstream_url.to_string(),
                conversion_route,
                Some(conversion_context.clone()),
                lossy_warnings.clone(),
                pipeline.clone(),
                pipeline_context.clone(),
                upstream_response_snapshot_limit,
                non_streaming_timeout_secs.max(1),
                Some(context),
                compact_compat,
                remote_compaction,
                xai_namespace_restore_map.clone(),
                observations.clone(),
                captured_request.clone(),
            )
            .await;
        }

        // The upstream does not understand the trigger. Remember that so the
        // second request is paid once instead of on every compaction; the
        // memory is volatile and keyed by configuration, so a chain that starts
        // supporting v2 is picked up again after a restart or a config change.
        //
        // A reply that reports a failed or truncated turn is not a refusal:
        // the upstream processed the request but could not finish it, so the
        // next compaction probes natively again instead of being remembered as
        // unsupported by a transient failure.
        if !codex_remote_compaction::is_failed_or_truncated_response(&body) {
            context
                .side_stores
                .remember_native_compaction_rejection(provider_config_identity(provider));
        }
        let retried = build_retry_upstream_body(
            request,
            requested_model,
            upstream_model_id,
            false,
            cache_injection_enabled,
            route,
            source_protocol,
            provider.target_protocol,
            conversion_route,
            Some(&provider.meta),
            Some(context),
            Some(provider),
            route_declares_streaming(route),
            compact_compat,
            RemoteCompactionCompat::Fallback,
            &pre_on_provider_body,
        )?;
        // Unreachable for a v2 turn — the trigger is always rewritten — but a
        // retry that would resend the same request is not a retry.
        let Some(retried) = retried else {
            let upstream_response_body_bytes = body.len() as u64;
            return Err(GatewayForwardError {
                message:
                    "Codex remote compaction v2: could not rewrite the trigger into a summarization request"
                        .to_string(),
                kind: GatewayFailureKind::EmptyResponse,
                upstream_request_body: Some(upstream_body_snapshot.clone()),
                upstream_response_body: Some(body),
                upstream_response_body_bytes,
            });
        };
        let mut retried_body = retried.body;
        if let Some(middleware) = context.middleware() {
            if middleware.has_provider_hooks() {
                let info = middleware_request_info(request, route, source_protocol);
                let target = ProviderTarget {
                    id: provider.id.clone(),
                    name: provider.name.clone(),
                    account: plugin_account.clone().unwrap_or_default(),
                    model: upstream_model_id.to_string(),
                };
                retried_body = middleware
                    .run_on_provider(&retried_body, &info, &target, middleware_state)
                    .await;
            }
        }
        let retried_body = match privacy {
            Some(privacy) => privacy
                .prepare(&retried_body, &provider.id)
                .map_err(|message| {
                    privacy.fail();
                    GatewayForwardError::new(message, GatewayFailureKind::RequestSchema)
                })?,
            None => retried_body,
        };
        let (response, captured_attempt) = send_retry_attempt(
            context,
            provider,
            plugin_endpoint.as_ref(),
            plugin_account.as_deref(),
            &client,
            &method,
            upstream_model_id,
            &upstream_url,
            &headers,
            &retried_body,
            non_streaming_timeout_secs,
            streaming_idle_timeout_secs,
            &header_preserving_proxy,
        )
        .await
        .map_err(|mut error| {
            error.upstream_request_body = Some(retried_body.clone());
            error
        })?;
        return build_gateway_response(
            request,
            route,
            provider,
            response,
            retried_body,
            upstream_url.to_string(),
            conversion_route,
            Some(retried.conversion_context),
            retried.lossy_warnings,
            retried.pipeline,
            retried.pipeline_context,
            upstream_response_snapshot_limit,
            non_streaming_timeout_secs.max(1),
            Some(context),
            compact_compat,
            // The summarization happened only because the trigger was refused,
            // which is what separates this turn from a provider that could
            // never have served it natively.
            RemoteCompactionCompat::Fallback,
            xai_namespace_restore_map.clone(),
            retried.observations,
            captured_attempt,
        )
        .await;
    }

    let should_attempt_thinking_signature_rectifier = should_attempt_thinking_signature_rectifier(
        thinking_rectifier_enabled,
        request,
        route,
        response.headers(),
        status.as_u16(),
    );
    let should_attempt_responses_encrypted_content_rectifier =
        should_attempt_responses_encrypted_content_rectifier(
            responses_encrypted_content_rectifier_enabled,
            provider.target_protocol,
            request,
            route,
            response.headers(),
            status.as_u16(),
        );
    let should_attempt_thinking_budget_rectifier = should_attempt_thinking_budget_rectifier(
        thinking_budget_rectifier_enabled,
        provider.target_protocol,
        request,
        route,
        response.headers(),
        status.as_u16(),
    );
    let should_attempt_unsupported_media_rectifier =
        should_attempt_unsupported_media_rectifier(status.as_u16());
    if should_attempt_thinking_signature_rectifier
        || should_attempt_responses_encrypted_content_rectifier
        || should_attempt_thinking_budget_rectifier
        || should_attempt_unsupported_media_rectifier
    {
        let status_code = status.as_u16();
        let status_text = status.canonical_reason().unwrap_or("Unknown").to_string();
        let mut response_headers = filtered_response_headers(response.headers());
        let encoding = get_content_encoding_from_header_map(response.headers());
        let body = response
            .bytes_with_timeout(Some(Duration::from_secs(non_streaming_timeout_secs.max(1))))
            .await
            .map_err(|mut error| {
                error.upstream_request_body = Some(upstream_body_snapshot.clone());
                error
            })?;
        let body = match maybe_decompress_encoded_body(
            encoding.as_deref(),
            body,
            MAX_DECOMPRESSED_BODY_BYTES,
        ) {
            Ok((body, true)) => {
                strip_decoded_entity_headers(&mut response_headers);
                body
            }
            Ok((body, false)) => body,
            Err(error) => {
                return Err(GatewayForwardError {
                    message: format!("Failed to decompress upstream response body: {error}"),
                    kind: GatewayFailureKind::GatewayParse,
                    upstream_request_body: Some(upstream_body_snapshot.clone()),
                    upstream_response_body: None,
                    upstream_response_body_bytes: 0,
                });
            }
        };

        if should_attempt_thinking_signature_rectifier
            && should_rectify_thinking_signature(status_code, &body)
        {
            if let Some(rectified) = build_retry_upstream_body(
                request,
                requested_model,
                upstream_model_id,
                true,
                cache_injection_enabled,
                route,
                source_protocol,
                provider.target_protocol,
                conversion_route,
                Some(&provider.meta),
                Some(context),
                Some(provider),
                route_declares_streaming(route),
                compact_compat,
                remote_compaction,
                &pre_on_provider_body,
            )? {
                let mut rectified_body = rectified.body;
                if let Some(middleware) = context.middleware() {
                    if middleware.has_provider_hooks() {
                        let info = middleware_request_info(request, route, source_protocol);
                        let target = ProviderTarget {
                            id: provider.id.clone(),
                            name: provider.name.clone(),
                            account: plugin_account.clone().unwrap_or_default(),
                            model: upstream_model_id.to_string(),
                        };
                        rectified_body = middleware
                            .run_on_provider(&rectified_body, &info, &target, middleware_state)
                            .await;
                    }
                }
                let rectified_body = match privacy {
                    Some(privacy) => {
                        privacy
                            .prepare(&rectified_body, &provider.id)
                            .map_err(|message| {
                                privacy.fail();
                                GatewayForwardError::new(message, GatewayFailureKind::RequestSchema)
                            })?
                    }
                    None => rectified_body,
                };
                let rectified_context = rectified.conversion_context;
                let rectified_lossy_warnings = rectified.lossy_warnings;
                let rectified_pipeline = rectified.pipeline;
                let rectified_pipeline_context = rectified.pipeline_context;
                let rectified_observations = rectified.observations;
                let (response, captured_attempt) = send_retry_attempt(
                    context,
                    provider,
                    plugin_endpoint.as_ref(),
                    plugin_account.as_deref(),
                    &client,
                    &method,
                    upstream_model_id,
                    &upstream_url,
                    &headers,
                    &rectified_body,
                    non_streaming_timeout_secs,
                    streaming_idle_timeout_secs,
                    &header_preserving_proxy,
                )
                .await
                .map_err(|mut error| {
                    error.upstream_request_body = Some(rectified_body.clone());
                    error
                })?;
                return build_gateway_response(
                    request,
                    route,
                    provider,
                    response,
                    rectified_body,
                    upstream_url.to_string(),
                    conversion_route,
                    Some(rectified_context),
                    rectified_lossy_warnings,
                    rectified_pipeline,
                    rectified_pipeline_context,
                    upstream_response_snapshot_limit,
                    non_streaming_timeout_secs.max(1),
                    Some(context),
                    compact_compat,
                    remote_compaction,
                    xai_namespace_restore_map.clone(),
                    rectified_observations,
                    captured_attempt,
                )
                .await;
            }
        }

        if should_attempt_responses_encrypted_content_rectifier {
            let encrypted_content_error =
                detect_responses_encrypted_content_error(status_code, &body);
            if let Some(encrypted_content_error) = encrypted_content_error {
                if encrypted_content_error.should_cache_cipher {
                    context.side_stores.remember_rejected_responses_ciphers(
                        provider_config_identity(provider),
                        &upstream_body_snapshot,
                        encrypted_content_error
                            .message
                            .as_deref()
                            .unwrap_or_default(),
                    );
                }
                if let Some(rectified_body) = build_responses_encrypted_content_rectified_body(
                    &upstream_body_snapshot,
                    encrypted_content_error.strip_item_ids,
                )? {
                    let (response, captured_attempt) = send_retry_attempt(
                        context,
                        provider,
                        plugin_endpoint.as_ref(),
                        plugin_account.as_deref(),
                        &client,
                        &method,
                        upstream_model_id,
                        &upstream_url,
                        &headers,
                        &rectified_body,
                        non_streaming_timeout_secs,
                        streaming_idle_timeout_secs,
                        &header_preserving_proxy,
                    )
                    .await
                    .map_err(|mut error| {
                        error.upstream_request_body = Some(rectified_body.clone());
                        error
                    })?;
                    return build_gateway_response(
                        request,
                        route,
                        provider,
                        response,
                        rectified_body,
                        upstream_url.to_string(),
                        conversion_route,
                        Some(conversion_context.clone()),
                        lossy_warnings.clone(),
                        pipeline.clone(),
                        pipeline_context.clone(),
                        upstream_response_snapshot_limit,
                        non_streaming_timeout_secs.max(1),
                        Some(context),
                        compact_compat,
                        remote_compaction,
                        xai_namespace_restore_map.clone(),
                        observations.clone(),
                        captured_attempt,
                    )
                    .await;
                }
            }
        }

        if should_attempt_thinking_budget_rectifier {
            let rectified_body =
                if thinking_budget::should_rectify_thinking_budget(status_code, &body) {
                    thinking_budget::rectify_thinking_budget(&upstream_body_snapshot)
                } else if thinking_budget::should_rectify_thinking_disabled(status_code, &body) {
                    thinking_budget::rectify_thinking_disabled(&upstream_body_snapshot)
                } else {
                    None
                };
            if let Some(rectified_body) = rectified_body {
                let (response, captured_attempt) = send_retry_attempt(
                    context,
                    provider,
                    plugin_endpoint.as_ref(),
                    plugin_account.as_deref(),
                    &client,
                    &method,
                    upstream_model_id,
                    &upstream_url,
                    &headers,
                    &rectified_body,
                    non_streaming_timeout_secs,
                    streaming_idle_timeout_secs,
                    &header_preserving_proxy,
                )
                .await
                .map_err(|mut error| {
                    error.upstream_request_body = Some(rectified_body.clone());
                    error
                })?;
                return build_gateway_response(
                    request,
                    route,
                    provider,
                    response,
                    rectified_body,
                    upstream_url.to_string(),
                    conversion_route,
                    Some(conversion_context.clone()),
                    lossy_warnings.clone(),
                    pipeline.clone(),
                    pipeline_context.clone(),
                    upstream_response_snapshot_limit,
                    non_streaming_timeout_secs.max(1),
                    Some(context),
                    compact_compat,
                    remote_compaction,
                    xai_namespace_restore_map.clone(),
                    observations.clone(),
                    captured_attempt,
                )
                .await;
            }
        }

        if should_attempt_unsupported_media_rectifier
            && should_rectify_unsupported_media(status_code, &body)
        {
            if let Some(rectified_body) =
                build_unsupported_media_rectified_body(&upstream_body_snapshot)?
            {
                let (response, captured_attempt) = send_retry_attempt(
                    context,
                    provider,
                    plugin_endpoint.as_ref(),
                    plugin_account.as_deref(),
                    &client,
                    &method,
                    upstream_model_id,
                    &upstream_url,
                    &headers,
                    &rectified_body,
                    non_streaming_timeout_secs,
                    streaming_idle_timeout_secs,
                    &header_preserving_proxy,
                )
                .await
                .map_err(|mut error| {
                    error.upstream_request_body = Some(rectified_body.clone());
                    error
                })?;
                return build_gateway_response(
                    request,
                    route,
                    provider,
                    response,
                    rectified_body,
                    upstream_url.to_string(),
                    conversion_route,
                    Some(conversion_context.clone()),
                    lossy_warnings.clone(),
                    pipeline.clone(),
                    pipeline_context.clone(),
                    upstream_response_snapshot_limit,
                    non_streaming_timeout_secs.max(1),
                    Some(context),
                    compact_compat,
                    remote_compaction,
                    xai_namespace_restore_map.clone(),
                    observations.clone(),
                    captured_attempt,
                )
                .await;
            }
        }
        let upstream_response_body = body.clone();
        let body = convert_buffered_error_body(
            conversion_route,
            compact_compat,
            body,
            &mut response_headers,
        );
        append_compact_compat_header(&mut response_headers, compact_compat);
        let stored_upstream_response_body =
            (upstream_response_body != body).then_some(upstream_response_body);
        return Ok(buffered_gateway_response(
            status_code,
            status_text,
            response_headers,
            body,
            provider,
            route,
            upstream_body_snapshot,
            stored_upstream_response_body,
            upstream_url.to_string(),
            // This branch is the buffered *error* body: no `compaction` item was
            // written by either side, so the label stays absent. The turn is
            // still identifiable as a compaction turn by its path and category.
            None,
            observations,
            captured_request.clone(),
        ));
    }

    build_gateway_response(
        request,
        route,
        provider,
        response,
        upstream_body_snapshot,
        upstream_url.to_string(),
        conversion_route,
        Some(conversion_context),
        lossy_warnings,
        pipeline,
        pipeline_context,
        upstream_response_snapshot_limit,
        non_streaming_timeout_secs.max(1),
        Some(context),
        compact_compat,
        remote_compaction,
        xai_namespace_restore_map,
        observations,
        captured_request,
    )
    .await
}

/// Result of one WebSocket auxiliary turn sent through the HTTP Responses
/// path. The relay turns `body` into bare JSON WebSocket frames; keeping the
/// HTTP request off the pinned WebSocket avoids New API's per-connection model
/// lock when the auxiliary model differs from the main turn.
pub(super) struct WebSocketAuxHttpOutcome {
    pub(super) success: bool,
    pub(super) status_code: u16,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
    pub(super) token_usage: TokenUsage,
    pub(super) upstream_request_body: Option<Vec<u8>>,
    pub(super) upstream_response_body: Option<Vec<u8>>,
    pub(super) upstream_response_body_bytes: u64,
    pub(super) upstream_url: Option<String>,
    pub(super) served_service_tier: Option<String>,
    pub(super) observations: super::observations::RequestObservations,
    pub(super) auxiliary_shaped: bool,
    pub(super) error_category: Option<String>,
    pub(super) error_message: Option<String>,
    pub(super) failure_kind: Option<GatewayFailureKind>,
}

fn websocket_aux_failure(
    status_code: u16,
    error_category: impl Into<String>,
    error_message: impl Into<String>,
    failure_kind: GatewayFailureKind,
    upstream_request_body: Option<Vec<u8>>,
    upstream_response_body: Option<Vec<u8>>,
    upstream_response_body_bytes: u64,
) -> WebSocketAuxHttpOutcome {
    WebSocketAuxHttpOutcome {
        success: false,
        status_code,
        headers: Vec::new(),
        body: Vec::new(),
        token_usage: TokenUsage::default(),
        upstream_request_body,
        upstream_response_body,
        upstream_response_body_bytes,
        upstream_url: None,
        served_service_tier: None,
        observations: crate::coding::proxy_gateway::runtime::observations::RequestObservations::default(),
        auxiliary_shaped: false,
        error_category: Some(error_category.into()),
        error_message: Some(error_message.into()),
        failure_kind: Some(failure_kind),
    }
}

/// Preserve everything the request detail already knows about the upstream
/// attempt while still turning the failed HTTP response into a synthesized
/// WebSocket `response.failed`.
fn websocket_aux_failure_from_response(
    response: &mut DebugHttpResponse,
    error_category: impl Into<String>,
    error_message: impl Into<String>,
    failure_kind: GatewayFailureKind,
) -> WebSocketAuxHttpOutcome {
    let mut outcome = websocket_aux_failure(
        response.status_code,
        error_category,
        error_message,
        failure_kind,
        response.upstream_request_body.take(),
        response.upstream_response_body.take(),
        response.upstream_response_body_bytes,
    );
    outcome.headers = std::mem::take(&mut response.headers);
    outcome.token_usage = std::mem::take(&mut response.token_usage);
    outcome.upstream_url = response.upstream_url.take();
    outcome.served_service_tier = response.served_service_tier.take();
    outcome.observations = std::mem::take(&mut response.observations);
    outcome
}

fn websocket_aux_error_category(kind: GatewayFailureKind) -> String {
    match kind {
        GatewayFailureKind::EmptyResponse => "aux_task_empty_response".to_string(),
        GatewayFailureKind::GatewayParse => "aux_task_unexpected_response".to_string(),
        _ => format!("aux_task_{}", model_health::classify_failure(kind).category),
    }
}

/// `send_upstream_request` folds both shaping variants into `EmptyResponse` so
/// HTTP retry/failover semantics stay unchanged. The WebSocket error frame has
/// a stable code per variant, and these two messages are the only empty-text
/// failures `shape_aux_response` produces.
fn websocket_aux_shaping_category(message: &str) -> &'static str {
    if message.contains("no output text") || message.contains("empty assistant message") {
        "aux_task_empty_response"
    } else {
        "aux_task_unexpected_response"
    }
}

fn upstream_error_message(body: &[u8]) -> Option<String> {
    let value = serde_json::from_slice::<Value>(body).ok()?;
    value
        .pointer("/error/message")
        .or_else(|| value.pointer("/response/error/message"))
        .or_else(|| value.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(str::to_string)
}

/// Send one auxiliary `response.create` over the HTTP Responses path.
///
/// This deliberately does not touch the relay's pinned WebSocket: the
/// auxiliary model commonly differs from the main model, and a New API-family
/// relay would reject that switch with a model-lock error and force a
/// reconnect. HTTP also lets us reuse the existing non-streaming aggregation
/// and `shape_aux_response` pipeline; the relay only has to synthesize frames.
pub(super) async fn run_websocket_aux_http(
    context: &GatewayRuntimeContext,
    provider: &UpstreamProvider,
    route: &GatewayRoute,
    request: &DebugHttpRequest,
    requested_model: &str,
    upstream_model_id: &str,
    privacy: Option<&PrivacyRequest>,
) -> WebSocketAuxHttpOutcome {
    let Some(db) = context.db.as_ref() else {
        return websocket_aux_failure(
            503,
            "aux_task_upstream_error",
            "Gateway database is unavailable",
            GatewayFailureKind::Connection,
            None,
            None,
            0,
        );
    };
    let settings = context.settings_snapshot();
    let app_config = settings.effective_app_config(route.cli_key);
    let upstream_response_snapshot_limit = settings
        .store_response_body
        .then(|| settings.log_max_body_size_kb.saturating_mul(1024) as usize);
    let mut provider = provider.clone();
    if let Some(privacy) = privacy {
        privacy.set_usage_provider(provider.meta.provider_type.clone());
    }
    let middleware_state = MiddlewareState::new();

    let result = send_upstream_request(
        context,
        request,
        db,
        route,
        &mut provider,
        requested_model,
        upstream_model_id,
        settings.thinking_rectifier_enabled,
        settings.responses_encrypted_content_rectifier_enabled,
        settings.thinking_budget_rectifier_enabled,
        settings.cache_injection_enabled,
        settings.codex_compaction_native_passthrough_enabled,
        None,
        app_config.non_streaming_timeout_secs,
        app_config.streaming_idle_timeout_secs,
        upstream_response_snapshot_limit,
        privacy,
        &middleware_state,
    )
    .await;

    let mut response = match result {
        Ok(response) => response,
        Err(error) => {
            let mut kind = error.kind;
            let mut message = error.message;
            // A shaped task parses and shapes before `run_websocket_aux_http`
            // sees the response. A 2xx protocol-error envelope therefore
            // arrives here as "no output text"; prefer the upstream's own
            // error so the synthesized `response.failed` remains actionable.
            if error
                .upstream_response_body
                .as_deref()
                .is_some_and(gateway_body_reports_error)
            {
                kind = GatewayFailureKind::UpstreamBadRequest;
                message = error
                    .upstream_response_body
                    .as_deref()
                    .and_then(upstream_error_message)
                    .unwrap_or(message);
            }
            let category = if kind == GatewayFailureKind::EmptyResponse {
                websocket_aux_shaping_category(&message).to_string()
            } else {
                websocket_aux_error_category(kind)
            };
            return websocket_aux_failure(
                0,
                category,
                message,
                kind,
                error.upstream_request_body,
                error.upstream_response_body,
                error.upstream_response_body_bytes,
            );
        }
    };

    if let Some(privacy) = privacy {
        privacy.set_usage_provider(response.provider_type.clone());
    }
    if response.body_stream.is_some() {
        return websocket_aux_failure_from_response(
            &mut response,
            "aux_task_unexpected_response",
            "Auxiliary HTTP response unexpectedly streamed",
            GatewayFailureKind::GatewayParse,
        );
    }
    // The pinned single-provider path does not run the batch path's 2xx
    // protocol-error / empty-body classification. Shaped tasks fail earlier
    // inside `send_upstream_request` (handled in the Err arm above); detect the
    // same envelopes here for tasks such as memory that return unshaped JSON.
    if let Some(kind) = classify_success_protocol_error(&response) {
        let message = upstream_error_message(&response.body)
            .unwrap_or_else(|| "Auxiliary upstream returned a protocol error".to_string());
        return websocket_aux_failure_from_response(
            &mut response,
            websocket_aux_error_category(kind),
            message,
            kind,
        );
    }
    if let Some(kind) = classify_empty_success_response(&response) {
        return websocket_aux_failure_from_response(
            &mut response,
            websocket_aux_error_category(kind),
            "Auxiliary upstream returned an empty response",
            kind,
        );
    }
    if !(200..400).contains(&response.status_code) {
        let status_code = response.status_code;
        let kind = classify_status_failure(status_code).unwrap_or(GatewayFailureKind::Upstream5xx);
        let message = upstream_error_message(&response.body)
            .unwrap_or_else(|| format!("Auxiliary upstream returned HTTP {status_code}"));
        return websocket_aux_failure_from_response(
            &mut response,
            websocket_aux_error_category(kind),
            message,
            kind,
        );
    }

    let status_code = response.status_code;
    let mut body = std::mem::take(&mut response.body);
    let value = match serde_json::from_slice::<Value>(&body) {
        Ok(value) => value,
        Err(error) => {
            return websocket_aux_failure_from_response(
                &mut response,
                "aux_task_unexpected_response",
                format!("Auxiliary HTTP response was not JSON: {error}"),
                GatewayFailureKind::GatewayParse,
            );
        }
    };
    if let Some(privacy) = privacy {
        privacy.remember_response(&value);
        match privacy.restore(&body) {
            Ok(restored) => body = restored,
            Err(error) => {
                privacy.fail();
                return websocket_aux_failure_from_response(
                    &mut response,
                    "privacy_restore_failed",
                    error,
                    GatewayFailureKind::GatewayParse,
                );
            }
        }
    }

    WebSocketAuxHttpOutcome {
        success: true,
        status_code,
        headers: std::mem::take(&mut response.headers),
        body,
        token_usage: std::mem::take(&mut response.token_usage),
        upstream_request_body: response.upstream_request_body.take(),
        upstream_response_body: response.upstream_response_body.take(),
        upstream_response_body_bytes: response.upstream_response_body_bytes,
        upstream_url: response.upstream_url.take(),
        served_service_tier: response.served_service_tier.take(),
        observations: std::mem::take(&mut response.observations),
        auxiliary_shaped: response
            .auxiliary
            .as_ref()
            .is_some_and(|auxiliary| auxiliary.shaped),
        error_category: None,
        error_message: None,
        failure_kind: None,
    }
}

/// One retry attempt. Plugin providers must go back through the host: the
/// gateway has no credentials for their vendor, so a direct `send_request_once`
/// would send an unauthenticated request to the vendor.
#[allow(clippy::too_many_arguments)]
async fn send_retry_attempt(
    context: &GatewayRuntimeContext,
    provider: &UpstreamProvider,
    plugin_endpoint: Option<&gateway_bridge::PluginProviderEndpoint>,
    plugin_account: Option<&str>,
    client: &reqwest::Client,
    method: &reqwest::Method,
    upstream_model_id: &str,
    upstream_url: &reqwest::Url,
    headers: &UpstreamHeaders,
    upstream_body: &[u8],
    non_streaming_timeout_secs: u64,
    streaming_idle_timeout_secs: u64,
    header_preserving_proxy: &Option<Option<String>>,
) -> Result<(UpstreamResponse, CapturedUpstreamRequest), GatewayForwardError> {
    let capture_settings = context.settings_snapshot();
    if let (Some(endpoint), Some(manager), Some(reference)) = (
        plugin_endpoint,
        context.plugin_manager.as_ref(),
        provider.plugin_provider.as_ref(),
    ) {
        let plugin_proxy = match header_preserving_proxy.clone() {
            Some(Some(url)) => Some(url),
            _ => None,
        };
        let reply = gateway_bridge::send_via_plugin_host_with_capture(
            manager,
            reference,
            &endpoint.npm,
            upstream_model_id,
            upstream_url.as_str(),
            method.as_str(),
            &headers.map,
            upstream_body,
            plugin_proxy.as_deref(),
            plugin_account.unwrap_or(&reference.provider_id),
            plugin_request_capture(&capture_settings),
        )
        .await
        .map_err(|message| {
            GatewayForwardError::new(
                format!("Plugin upstream request failed: {message}"),
                GatewayFailureKind::Connection,
            )
        })?;
        let captured = captured_plugin_request(
            reply.wire_request.as_ref(),
            upstream_body,
            upstream_url.as_str(),
            &headers.map,
            &capture_settings,
        );
        return Ok((
            UpstreamResponse::PluginStream {
                status: reqwest::StatusCode::from_u16(reply.status)
                    .unwrap_or(reqwest::StatusCode::BAD_GATEWAY),
                headers: reply.headers,
                body: reply.body,
            },
            captured,
        ));
    }
    let response = send_request_once(
        client,
        method.clone(),
        upstream_url,
        headers.clone(),
        upstream_body.to_vec(),
        non_streaming_timeout_secs.max(1),
        streaming_idle_timeout_secs.max(1),
        header_preserving_proxy.clone(),
    )
    .await?;
    Ok((
        response,
        captured_gateway_request(&headers.map, &capture_settings),
    ))
}

async fn send_request_once(
    client: &reqwest::Client,
    method: reqwest::Method,
    upstream_url: &reqwest::Url,
    headers: UpstreamHeaders,
    upstream_body: Vec<u8>,
    timeout_secs: u64,
    stream_idle_timeout_secs: u64,
    header_preserving_proxy: Option<Option<String>>,
) -> Result<UpstreamResponse, GatewayForwardError> {
    if should_use_header_preserving_raw(upstream_url) {
        if let Some(proxy_url) = header_preserving_proxy {
            // proxy_url is the inner Option<String>:
            //   Some(None)     = Direct mode (no proxy) → fall back to reqwest on failure
            //   Some(Some(_))  = Custom proxy mode    → do not fall back (would bypass the
            //                                          user's explicitly configured proxy),
            //                                          mirroring cc-switch's `proxy_url.is_some()`
            //   None (outer)   = System mode           → never reaches this branch
            let has_custom_proxy = proxy_url.is_some();
            match send_header_preserving_request(
                upstream_url,
                method.clone(),
                &headers.preserved,
                upstream_body.clone(),
                Duration::from_secs(timeout_secs.max(1)),
                Duration::from_secs(stream_idle_timeout_secs.max(1)),
                proxy_url.as_deref(),
            )
            .await
            {
                Ok(response) => return Ok(UpstreamResponse::HeaderPreserving(response)),
                Err(error) if !has_custom_proxy => {
                    // Indiscriminate fallback (PreWrite + PostWrite both fall back), mirroring
                    // cc-switch. A PostWrite failure means the request bytes already left this
                    // process, so re-sending could result in duplicate billing; the log line
                    // below calls that out explicitly. The trade-off is deliberate: users report
                    // "direct connection works, gateway mode always fails", so tolerating a
                    // potential double-bill is preferable to a hard failure.
                    //
                    // The fallback uses a hyper-util Client (not reqwest) configured with
                    // `http1_title_case_headers` + `http1_preserve_header_case` so request
                    // headers are sent in Title-Case, preserving compatibility with
                    // case-sensitive upstream relays — mirroring cc-switch's fallback.
                    if error.request_body_written() {
                        log::warn!(
                            "Header-preserving upstream request failed after write; \
                             falling back to hyper-util client (note: upstream request may \
                             have been received, re-send could result in duplicate billing): {}",
                            error.message()
                        );
                    } else {
                        log::warn!(
                            "Header-preserving upstream request failed before write; \
                             falling back to hyper-util client: {}",
                            error.message()
                        );
                    }
                    let uri = upstream_url.as_str().parse::<http::Uri>().map_err(|e| {
                        GatewayForwardError {
                            message: format!("Failed to parse upstream URL as URI: {e}"),
                            kind: GatewayFailureKind::GatewayParse,
                            upstream_request_body: None,
                            upstream_response_body: None,
                            upstream_response_body_bytes: 0,
                        }
                    })?;
                    let req = http::Request::builder()
                        .method(method.as_str())
                        .uri(&uri)
                        .body(http_body_util::Full::new(Bytes::from(upstream_body)))
                        .map_err(|e| GatewayForwardError {
                            message: format!("Failed to build hyper-util fallback request: {e}"),
                            kind: GatewayFailureKind::GatewayParse,
                            upstream_request_body: None,
                            upstream_response_body: None,
                            upstream_response_body_bytes: 0,
                        })?;
                    let mut req = req;
                    *req.headers_mut() = headers.map;
                    let resp = tokio::time::timeout(
                        Duration::from_secs(timeout_secs.max(1)),
                        global_hyper_client().request(req),
                    )
                    .await
                    .map_err(|_| GatewayForwardError {
                        message: format!(
                            "Timed out sending upstream request after {} seconds",
                            timeout_secs
                        ),
                        kind: GatewayFailureKind::Timeout,
                        upstream_request_body: None,
                        upstream_response_body: None,
                        upstream_response_body_bytes: 0,
                    })?
                    .map_err(|error| GatewayForwardError {
                        message: format!(
                            "Failed to send upstream request: {}",
                            describe_error_chain(&error)
                        ),
                        kind: GatewayFailureKind::Connection,
                        upstream_request_body: None,
                        upstream_response_body: None,
                        upstream_response_body_bytes: 0,
                    })?;
                    return Ok(UpstreamResponse::Hyper(resp));
                }
                Err(error) => {
                    // A custom proxy is configured; do not bypass it with a direct reqwest
                    // retry. Surface the original header-preserving failure instead.
                    return Err(GatewayForwardError {
                        message: format!(
                            "Header-preserving upstream request failed: {}",
                            error.message()
                        ),
                        kind: GatewayFailureKind::Connection,
                        upstream_request_body: None,
                        upstream_response_body: None,
                        upstream_response_body_bytes: 0,
                    });
                }
            }
        }
    }
    let response = client
        .request(method, upstream_url.clone())
        .headers(headers.map)
        .body(upstream_body)
        .send()
        .await
        .map_err(|error| GatewayForwardError {
            message: format!(
                "Failed to send upstream request: {}",
                describe_reqwest_error(&error)
            ),
            kind: classify_reqwest_error(&error),
            upstream_request_body: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })?;
    Ok(UpstreamResponse::Reqwest(response))
}

/// Walk `Error::source()` to surface DNS/TCP/TLS root causes that reqwest and
/// hyper hide behind generic outer messages (cc-switch 0d326a4c).
pub(super) fn describe_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        let text = err.to_string();
        let trimmed = text.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing: &String| existing == trimmed) {
            parts.push(trimmed.to_string());
        }
        current = err.source();
    }
    parts.join(": ")
}

/// Describe a `reqwest::Error` with its full source chain while stripping the
/// URL so query-string API keys never leak into logs.
pub(super) fn describe_reqwest_error(error: &reqwest::Error) -> String {
    let redacted_url = error
        .url()
        .map(|url| url.as_str())
        .filter(|s| !s.is_empty());
    let mut parts = Vec::new();
    // Strip URL from the outermost reqwest error and inner source chain so
    // query-string API keys never leak into logs.
    let redact = |raw: String| -> String {
        match redacted_url {
            Some(url_str) => raw.replace(url_str, "<redacted-url>"),
            None => raw,
        }
    };
    let outer = redact(error.to_string());
    let outer_trimmed = outer.trim();
    if !outer_trimmed.is_empty() {
        parts.push(outer_trimmed.to_string());
    }
    let mut current: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(err) = current {
        let text = redact(err.to_string());
        let trimmed = text.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_string());
        }
        current = err.source();
    }
    parts.join(": ")
}

async fn build_gateway_response(
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    response: UpstreamResponse,
    upstream_body_snapshot: Vec<u8>,
    upstream_url: String,
    conversion_route: Option<ConversionRoute>,
    conversion_context: Option<ConversionContext>,
    lossy_warnings: Vec<String>,
    pipeline: Pipeline,
    pipeline_context: PipelineContext,
    upstream_response_snapshot_limit: Option<usize>,
    body_read_timeout_secs: u64,
    context: Option<&GatewayRuntimeContext>,
    compact_compat: CodexResponsesCompactCompat,
    remote_compaction: RemoteCompactionCompat,
    xai_namespace_restore_map: HashMap<String, NamespacedName>,
    mut observations: super::observations::RequestObservations,
    captured_request: CapturedUpstreamRequest,
) -> Result<DebugHttpResponse, GatewayForwardError> {
    let status = response.status();
    // A plugin host may report a URL the SDK normalized or rewrote (and which
    // can carry a query-string key); always log the redacted wire URL.
    let upstream_url = captured_request
        .upstream_url_override
        .clone()
        .unwrap_or(upstream_url);
    if captured_request.plugin_rewrote {
        let detail = if provider.name.trim().is_empty() {
            provider.id.clone()
        } else {
            provider.name.clone()
        };
        observations.push_rewrite(
            super::observations::REWRITE_PLUGIN_PROVIDER_FETCH,
            Some(detail),
        );
    }
    let aux_task = (provider.cli_key == GatewayCliKey::Codex)
        .then(|| classify_codex_aux_task(request))
        .flatten();
    let aux_shaped_task = aux_task.as_ref().filter(|task| task.is_shaped());
    let mut response_headers = filtered_response_headers(response.headers());
    append_lossy_warning_header(&mut response_headers, &lossy_warnings);
    // Client-facing protocol of this route, used to render a protocol-dialect
    // error event when a stream ends abnormally after headers were written.
    let source_protocol = source_protocol_from_route(route);
    let provider_kind =
        ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol);
    let ollama_wants_stream = provider_kind == Some(ProviderBodyCompat::Ollama)
        && (response_is_ndjson(response.headers())
            || (!response_is_sse(response.headers())
                && upstream_body_requests_stream(&upstream_body_snapshot)));
    let should_stream = aux_shaped_task.is_none()
        && (should_stream_response(request, route, response.headers(), status.as_u16())
            || ((200..400).contains(&status.as_u16()) && ollama_wants_stream));
    let response_conversion_route = conversion_route.map(ConversionRoute::reverse);
    // Align with cc-switch / design: restore only on HTTP 2xx, not 3xx.
    // For xAI native Responses, also wrap even with an empty namespace map so
    // completed whole-float tool arguments (e.g. `92116.0`) are normalized.
    let should_restore_xai_namespaces = status.is_success()
        && (!xai_namespace_restore_map.is_empty()
            || (provider_kind == Some(ProviderBodyCompat::Xai)
                && source_protocol == Some(AiProtocol::OpenAiResponses)
                && response_conversion_route.is_none()
                && provider.target_protocol == AiProtocol::OpenAiResponses));
    let should_repair_late_responses_args = status.is_success()
        && source_protocol == Some(AiProtocol::OpenAiResponses)
        && response_conversion_route.is_none()
        && provider.target_protocol == AiProtocol::OpenAiResponses
        && provider_kind != Some(ProviderBodyCompat::CodexOfficial);

    let aggregation_kind = sse_aggregation_kind_for_non_streaming_client(
        request,
        route,
        provider,
        response.headers(),
        status.as_u16(),
    )
    .or_else(|| {
        compaction_sse_aggregation_kind(
            remote_compaction,
            provider,
            response.headers(),
            status.as_u16(),
        )
    })
    .or_else(|| {
        aux_sse_aggregation_kind(
            aux_shaped_task,
            provider,
            response.headers(),
            status.as_u16(),
        )
    });
    if let Some(aggregate_kind) = aggregation_kind {
        let (upstream_response_body, mut body) = aggregate_sse_stream_for_non_streaming_client(
            aggregate_kind,
            response.bytes_stream(),
            upstream_response_snapshot_limit,
        )
        .await
        .map_err(|mut error| {
            error.upstream_request_body = Some(upstream_body_snapshot.clone());
            error
        })?;
        let upstream_response_body_bytes = upstream_response_body.len() as u64;
        let target_response_body = body.clone();
        if compact_compat.is_compact() {
            body = compact_compat
                .convert_response_body(&body, conversion_context.as_ref())
                .map_err(|error| GatewayForwardError {
                    message: error.to_string(),
                    kind: GatewayFailureKind::GatewayParse,
                    upstream_request_body: Some(upstream_body_snapshot.clone()),
                    upstream_response_body: Some(upstream_response_body.clone()),
                    upstream_response_body_bytes,
                })?;
        } else if let Some(route) = response_conversion_route {
            body = convert_response_body_with_context(route, &body, conversion_context.as_ref())
                .map_err(|error| GatewayForwardError {
                    message: error.to_string(),
                    kind: GatewayFailureKind::GatewayParse,
                    upstream_request_body: Some(upstream_body_snapshot.clone()),
                    upstream_response_body: Some(upstream_response_body.clone()),
                    upstream_response_body_bytes,
                })?;
        }
        // A pass-through turn whose upstream really implements v2 already
        // answered with the item Codex wants; anything else (an ordinary
        // assistant message, an empty or doubled reply) is what an upstream that
        // does not implement it returns, so the Gateway seals its own. Recorded
        // either way, so the log says which side wrote the item.
        let native_compaction = remote_compaction.is_passthrough()
            && codex_remote_compaction::is_native_compaction_response(&body);
        let compaction_mode = compaction_mode_label(
            remote_compaction,
            native_compaction,
            request_is_local_compaction(request),
        );
        if remote_compaction.is_compaction_turn() {
            if !native_compaction {
                // Usage is read from the aggregated body (the provider's own
                // protocol shape) — the raw bytes above are SSE text and carry
                // no `usage` to find.
                body = build_remote_compaction_response_body(&body, &target_response_body)
                    .map_err(|message| GatewayForwardError {
                        // A 2xx whose summary cannot be sealed is an upstream failure, not
                        // a client schema rejection. `GatewayParse` would answer 400 and
                        // throw away the retry Codex classifies from the error; this class
                        // retries the same provider, then fails over, and reports 502.
                        message,
                        kind: GatewayFailureKind::EmptyResponse,
                        upstream_request_body: Some(upstream_body_snapshot.clone()),
                        upstream_response_body: Some(upstream_response_body.clone()),
                        upstream_response_body_bytes,
                    })?;
            }
        }
        let mut aux_shaped = false;
        if let Some(task) = aux_shaped_task {
            let outcome = shape_aux_response(task, &request.body, &body, &upstream_response_body)
                .map_err(|error| GatewayForwardError {
                message: error.message().to_string(),
                kind: GatewayFailureKind::EmptyResponse,
                upstream_request_body: Some(upstream_body_snapshot.clone()),
                upstream_response_body: Some(upstream_response_body.clone()),
                upstream_response_body_bytes,
            })?;
            body = outcome.body;
            aux_shaped = outcome.shaped;
        }
        if should_restore_xai_namespaces {
            body = restore_xai_namespace_json_body(&body, &xai_namespace_restore_map);
        }
        // Hosted-tool usage is read before the client-facing reverse pass: a
        // cross-protocol reply may already have dropped the marker, and the
        // question is what the upstream actually ran.
        if let Ok(target_value) = serde_json::from_slice::<Value>(&target_response_body) {
            observations.observe_used(provider.target_protocol, &target_value);
        }
        // Client-facing reverse middleware (same request-scoped pipeline + context).
        body = apply_provider_pipeline_outbound_response(
            body,
            &pipeline,
            &pipeline_context,
            Some(upstream_body_snapshot.clone()),
        )?;
        set_response_content_type(&mut response_headers, "application/json");
        append_compact_compat_header(&mut response_headers, compact_compat);
        record_side_store_response(
            context,
            provider,
            request,
            &upstream_body_snapshot,
            &upstream_response_body,
            &target_response_body,
            &body,
            response_conversion_route,
        );
        let token_usage = from_response_body_with_provider_type(
            provider.cli_key,
            provider.meta.provider_type.as_deref(),
            &body,
        );
        // Pre-conversion body, same reason as the non-streaming branch below:
        // the tier echo lives in the upstream dialect, not the converted one.
        let served_tier = served_service_tier(&target_response_body).map(ToString::to_string);

        // Aggregation decided how the *upstream* answer is read, not how the
        // client-facing reply is rendered: a compaction turn whose client asked
        // for a stream still leaves as the SSE lifecycle it waits on.
        let (body, body_stream, is_streaming) = if aux_shaped_task.is_some() {
            render_aux_sse_if_streaming(
                request,
                body,
                &upstream_response_body,
                status.as_u16(),
                &mut response_headers,
            )?
        } else {
            render_compaction_sse_if_streaming(
                request,
                body,
                remote_compaction,
                status.as_u16(),
                &mut response_headers,
            )
        };
        let response_body_bytes = if is_streaming { 0 } else { body.len() as u64 };

        return Ok(DebugHttpResponse {
            privacy: None,
            status_code: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("Unknown").to_string(),
            headers: response_headers,
            response_body_bytes,
            body,
            body_stream,
            token_usage,
            first_token_ms: None,
            is_streaming,
            cli_key: Some(provider.cli_key),
            route_name: route.route_name.to_string(),
            provider_id: Some(provider.id.clone()),
            provider_name: Some(provider.name.clone()),
            requested_model: None,
            upstream_model_id: None,
            aux_task: aux_task.as_ref().map(|task| task.kind()),
            aux_route_source: None,
            auxiliary: aux_task
                .as_ref()
                .map(|task| aux_metadata(task, provider, aux_shaped)),
            served_service_tier: served_tier,
            compaction_mode,
            fast_cost_multiplier: provider.meta.fast_cost_multiplier.clone(),
            ultrafast_cost_multiplier: provider.meta.ultrafast_cost_multiplier.clone(),
            upstream_request_body: Some(upstream_body_snapshot),
            upstream_request_headers: captured_request.request_headers.clone(),
            plugin_request_body: captured_request.plugin_body.clone(),
            plugin_request_body_bytes: captured_request.plugin_body_bytes,
            plugin_request_body_truncated: captured_request.plugin_body_truncated,
            middleware_state: None,
            target_protocol: Some(provider.target_protocol),
            upstream_response_body: Some(upstream_response_body),
            upstream_response_body_bytes,
            upstream_response_body_stream_snapshot: None,
            upstream_status_code: None,
            provider_type: provider.meta.provider_type.clone(),
            cost_multiplier: Some(provider.meta.cost_multiplier.clone()),
            pricing_model_source: Some(provider.meta.pricing_model_source.clone()),
            upstream_url: Some(upstream_url),
            error_category: None,
            attempt_count: 1,
            provider_attempt_count: 1,
            provider_attempts: Vec::new(),
            failover: false,
            // A compaction turn can leave this branch as SSE, and the writer
            // renders its error dialect from this. `write_streaming_body`
            // overwrites `stream_outcome` once it has consumed the stream.
            source_protocol,
            stream_outcome: GatewayStreamOutcome::NotStreaming,
            observations,
            note: format!(
                "aggregated {} streaming response from provider id={} name={}",
                aggregate_kind.label(),
                provider.id,
                provider.name
            ),
        });
    }

    if should_stream {
        let converts_ollama_stream = (200..400).contains(&status.as_u16()) && ollama_wants_stream;
        if response_conversion_route.is_some() || converts_ollama_stream {
            set_response_content_type(&mut response_headers, "text/event-stream");
        }
        let upstream_response_body_stream_snapshot = (response_conversion_route.is_some()
            || converts_ollama_stream)
            .then(|| upstream_response_snapshot_limit)
            .flatten()
            .map(SharedBodySnapshot::new);
        let raw_body_stream = match upstream_response_body_stream_snapshot.clone() {
            Some(snapshot) => snapshot_response_stream(response.bytes_stream(), snapshot),
            None => response.bytes_stream(),
        };
        // Repair late tool-call arguments on third-party native Responses SSE streams.
        let raw_body_stream = if should_repair_late_responses_args {
            wrap_late_arguments_repair_sse_stream(raw_body_stream)
        } else {
            raw_body_stream
        };
        // Restore before other stream wrappers (native Responses passthrough only).
        let raw_body_stream = if should_restore_xai_namespaces {
            wrap_namespace_restore_sse_stream(raw_body_stream, xai_namespace_restore_map)
        } else {
            raw_body_stream
        };
        let raw_body_stream = maybe_record_gemini_sse_stream(
            raw_body_stream,
            context,
            provider,
            request,
            &upstream_body_snapshot,
        );
        let raw_body_stream =
            maybe_filter_bailian_openai_chat_sse_stream(raw_body_stream, provider);
        let raw_body_stream = maybe_filter_xai_openai_chat_sse_stream(raw_body_stream, provider);
        let raw_body_stream = if converts_ollama_stream {
            convert_ollama_ndjson_stream_to_openai_chat_sse(raw_body_stream)
        } else {
            raw_body_stream
        };
        let body_stream = match response_conversion_route {
            Some(route) => {
                convert_sse_stream_with_context(route, raw_body_stream, conversion_context.clone())
            }
            None => raw_body_stream,
        };
        let body_stream = maybe_record_codex_responses_sse_stream(
            body_stream,
            context,
            request,
            response_conversion_route,
        );
        // Client-facing reverse stream middleware (same request-scoped pipeline + context).
        let body_stream = wrap_pipeline_outbound_sse_stream(
            body_stream,
            pipeline.clone(),
            pipeline_context.clone(),
        );
        let gateway_response = DebugHttpResponse {
            privacy: None,
            status_code: status.as_u16(),
            status_text: status.canonical_reason().unwrap_or("Unknown").to_string(),
            headers: response_headers,
            body: Vec::new(),
            body_stream: Some(Box::pin(body_stream)),
            response_body_bytes: 0,
            token_usage: TokenUsage::default(),
            first_token_ms: None,
            is_streaming: true,
            cli_key: Some(provider.cli_key),
            route_name: route.route_name.to_string(),
            provider_id: Some(provider.id.clone()),
            provider_name: Some(provider.name.clone()),
            requested_model: None,
            upstream_model_id: None,
            aux_task: aux_task.as_ref().map(|task| task.kind()),
            aux_route_source: None,
            auxiliary: aux_task
                .as_ref()
                .map(|task| aux_metadata(task, provider, false)),
            served_service_tier: None,
            compaction_mode: None,
            fast_cost_multiplier: provider.meta.fast_cost_multiplier.clone(),
            ultrafast_cost_multiplier: provider.meta.ultrafast_cost_multiplier.clone(),
            upstream_request_body: Some(upstream_body_snapshot),
            upstream_request_headers: captured_request.request_headers.clone(),
            plugin_request_body: captured_request.plugin_body.clone(),
            plugin_request_body_bytes: captured_request.plugin_body_bytes,
            plugin_request_body_truncated: captured_request.plugin_body_truncated,
            middleware_state: None,
            target_protocol: Some(provider.target_protocol),
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
            upstream_response_body_stream_snapshot,
            upstream_status_code: None,
            provider_type: provider.meta.provider_type.clone(),
            cost_multiplier: Some(provider.meta.cost_multiplier.clone()),
            pricing_model_source: Some(provider.meta.pricing_model_source.clone()),
            upstream_url: Some(upstream_url),
            error_category: None,
            attempt_count: 1,
            provider_attempt_count: 1,
            provider_attempts: Vec::new(),
            failover: false,
            source_protocol,
            stream_outcome: GatewayStreamOutcome::NotStreaming,
            // Request-side markers were collected before the upstream answered;
            // the streaming writer adds the used ones once the stream ends.
            observations,
            note: format!(
                "streaming forwarded to provider id={} name={}",
                provider.id, provider.name
            ),
        };
        return Ok(gateway_response);
    }

    let encoding = get_content_encoding_from_header_map(response.headers());
    // Stream-oriented clients have no total Client::timeout; always bound JSON body reads.
    let upstream_response_body = response
        .bytes_with_timeout(Some(Duration::from_secs(body_read_timeout_secs.max(1))))
        .await
        .map_err(|mut error| {
            error.upstream_request_body = Some(upstream_body_snapshot.clone());
            error
        })?;
    let upstream_response_body = match maybe_decompress_encoded_body(
        encoding.as_deref(),
        upstream_response_body,
        MAX_DECOMPRESSED_BODY_BYTES,
    ) {
        Ok((body, true)) => {
            strip_decoded_entity_headers(&mut response_headers);
            body
        }
        Ok((body, false)) => body,
        Err(error) => {
            return Err(GatewayForwardError {
                message: format!("Failed to decompress upstream response body: {error}"),
                kind: GatewayFailureKind::GatewayParse,
                upstream_request_body: Some(upstream_body_snapshot.clone()),
                upstream_response_body: None,
                upstream_response_body_bytes: 0,
            });
        }
    };
    let upstream_response_body_bytes = upstream_response_body.len() as u64;
    // Hosted-tool usage is read from the upstream's own body, before any
    // conversion can drop a marker this dialect does not share.
    if (200..400).contains(&status.as_u16()) {
        if let Ok(upstream_value) = serde_json::from_slice::<Value>(&upstream_response_body) {
            observations.observe_used(provider.target_protocol, &upstream_value);
        }
    }
    let mut body = upstream_response_body.clone();
    if (200..400).contains(&status.as_u16()) && provider_kind == Some(ProviderBodyCompat::Ollama) {
        body = convert_ollama_chat_response_to_openai_chat(&body).map_err(|message| {
            GatewayForwardError {
                message,
                kind: GatewayFailureKind::GatewayParse,
                upstream_request_body: Some(upstream_body_snapshot.clone()),
                upstream_response_body: Some(upstream_response_body.clone()),
                upstream_response_body_bytes,
            }
        })?;
        set_response_content_type(&mut response_headers, "application/json");
    }
    if compact_compat.is_compact() && (200..400).contains(&status.as_u16()) {
        body = compact_compat
            .convert_response_body(&body, conversion_context.as_ref())
            .map_err(|error| GatewayForwardError {
                message: error.to_string(),
                kind: GatewayFailureKind::GatewayParse,
                upstream_request_body: Some(upstream_body_snapshot.clone()),
                upstream_response_body: Some(upstream_response_body.clone()),
                upstream_response_body_bytes,
            })?;
        set_response_content_type(&mut response_headers, "application/json");
    } else if compact_compat.is_compact() {
        let converted_error_body = compact_compat.convert_error_response_body(&body);
        if converted_error_body != body {
            body = converted_error_body;
            set_response_content_type(&mut response_headers, "application/json");
        }
    } else if let Some(route) = response_conversion_route {
        if (200..400).contains(&status.as_u16()) {
            body = convert_response_body_with_context(route, &body, conversion_context.as_ref())
                .map_err(|error| GatewayForwardError {
                    message: error.to_string(),
                    kind: GatewayFailureKind::GatewayParse,
                    upstream_request_body: Some(upstream_body_snapshot.clone()),
                    upstream_response_body: Some(upstream_response_body.clone()),
                    upstream_response_body_bytes,
                })?;
            set_response_content_type(&mut response_headers, "application/json");
        } else {
            let converted_error_body = convert_error_response_body(route, &body);
            if converted_error_body != body {
                body = converted_error_body;
                set_response_content_type(&mut response_headers, "application/json");
            }
        }
    }
    // See the aggregated branch above: a native answer is already the item Codex
    // installs, anything else is sealed into one this Gateway can read back on
    // later turns.
    let served = (200..400).contains(&status.as_u16());
    let native_compaction = remote_compaction.is_passthrough()
        && served
        && codex_remote_compaction::is_native_compaction_response(&body);
    // A turn that failed produced no item at all, so there is no side to
    // report and the label stays absent.
    let compaction_mode = served
        .then(|| {
            compaction_mode_label(
                remote_compaction,
                native_compaction,
                request_is_local_compaction(request),
            )
        })
        .flatten();
    if remote_compaction.is_compaction_turn() && served {
        if !native_compaction {
            body = build_remote_compaction_response_body(&body, &upstream_response_body).map_err(
                |message| GatewayForwardError {
                    // Same class as the aggregated path above: the upstream answered, but
                    // not with a summary this Gateway can hand to Codex.
                    message,
                    kind: GatewayFailureKind::EmptyResponse,
                    upstream_request_body: Some(upstream_body_snapshot.clone()),
                    upstream_response_body: Some(upstream_response_body.clone()),
                    upstream_response_body_bytes,
                },
            )?;
        }
        set_response_content_type(&mut response_headers, "application/json");
    }
    let mut aux_shaped = false;
    if let Some(task) = aux_shaped_task {
        if served {
            let outcome = shape_aux_response(task, &request.body, &body, &upstream_response_body)
                .map_err(|error| GatewayForwardError {
                message: error.message().to_string(),
                kind: GatewayFailureKind::EmptyResponse,
                upstream_request_body: Some(upstream_body_snapshot.clone()),
                upstream_response_body: Some(upstream_response_body.clone()),
                upstream_response_body_bytes,
            })?;
            body = outcome.body;
            aux_shaped = outcome.shaped;
        }
    }
    if should_restore_xai_namespaces {
        body = restore_xai_namespace_json_body(&body, &xai_namespace_restore_map);
    }
    // Client-facing reverse middleware (same request-scoped pipeline + context).
    body = apply_provider_pipeline_outbound_response(
        body,
        &pipeline,
        &pipeline_context,
        Some(upstream_body_snapshot.clone()),
    )?;
    append_compact_compat_header(&mut response_headers, compact_compat);
    record_side_store_response(
        context,
        provider,
        request,
        &upstream_body_snapshot,
        &upstream_response_body,
        &upstream_response_body,
        &body,
        response_conversion_route,
    );
    let token_usage = from_response_body_with_provider_type(
        provider.cli_key,
        provider.meta.provider_type.as_deref(),
        &body,
    );
    // Read the tier off the *pre-conversion* upstream body: cross-protocol
    // conversion re-renders the body in the client's dialect and the IR has no
    // `service_tier` response field, so the converted body would silently drop
    // the upstream's echo.
    let served_tier = served_service_tier(&upstream_response_body).map(ToString::to_string);
    let stored_upstream_response_body =
        (upstream_response_body != body).then_some(upstream_response_body);
    let stored_upstream_response_body_bytes = stored_upstream_response_body
        .as_ref()
        .map(|_| upstream_response_body_bytes)
        .unwrap_or(0);

    // Codex always streams its compaction request, but the summary was fetched
    // in one piece so the item could be sealed before anything was emitted.
    // Render the finished item as the SSE stream the client is waiting for —
    // only when it actually asked for one, so a non-streaming caller still gets
    // the JSON item instead of a `text/event-stream` body it cannot parse.
    let aux_upstream_body = stored_upstream_response_body
        .clone()
        .unwrap_or_else(|| body.clone());
    let (body, body_stream, is_streaming) = if aux_shaped_task.is_some() {
        render_aux_sse_if_streaming(
            request,
            body,
            &aux_upstream_body,
            status.as_u16(),
            &mut response_headers,
        )?
    } else {
        render_compaction_sse_if_streaming(
            request,
            body,
            remote_compaction,
            status.as_u16(),
            &mut response_headers,
        )
    };
    let response_body_bytes = if is_streaming { 0 } else { body.len() as u64 };

    let gateway_response = DebugHttpResponse {
        privacy: None,
        status_code: status.as_u16(),
        status_text: status.canonical_reason().unwrap_or("Unknown").to_string(),
        headers: response_headers,
        response_body_bytes,
        body,
        body_stream,
        token_usage,
        first_token_ms: None,
        is_streaming,
        cli_key: Some(provider.cli_key),
        route_name: route.route_name.to_string(),
        provider_id: Some(provider.id.clone()),
        provider_name: Some(provider.name.clone()),
        requested_model: None,
        upstream_model_id: None,
        aux_task: aux_task.as_ref().map(|task| task.kind()),
        aux_route_source: None,
        auxiliary: aux_task
            .as_ref()
            .map(|task| aux_metadata(task, provider, aux_shaped)),
        served_service_tier: served_tier,
        compaction_mode,
        fast_cost_multiplier: provider.meta.fast_cost_multiplier.clone(),
        ultrafast_cost_multiplier: provider.meta.ultrafast_cost_multiplier.clone(),
        upstream_request_body: Some(upstream_body_snapshot),
        upstream_request_headers: captured_request.request_headers.clone(),
        plugin_request_body: captured_request.plugin_body.clone(),
        plugin_request_body_bytes: captured_request.plugin_body_bytes,
        plugin_request_body_truncated: captured_request.plugin_body_truncated,
        middleware_state: None,
        target_protocol: Some(provider.target_protocol),
        upstream_response_body: stored_upstream_response_body,
        upstream_response_body_bytes: stored_upstream_response_body_bytes,
        upstream_response_body_stream_snapshot: None,
        upstream_status_code: None,
        provider_type: provider.meta.provider_type.clone(),
        cost_multiplier: Some(provider.meta.cost_multiplier.clone()),
        pricing_model_source: Some(provider.meta.pricing_model_source.clone()),
        upstream_url: Some(upstream_url),
        error_category: None,
        attempt_count: 1,
        provider_attempt_count: 1,
        provider_attempts: Vec::new(),
        failover: false,
        source_protocol: source_protocol_from_route(route),
        stream_outcome: GatewayStreamOutcome::NotStreaming,
        observations,
        note: format!(
            "forwarded to provider id={} name={}",
            provider.id, provider.name
        ),
    };
    Ok(gateway_response)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SseAggregateKind {
    OpenAiResponses,
    OpenAiChat,
    AnthropicMessages,
    GeminiNative,
}

impl SseAggregateKind {
    fn label(self) -> &'static str {
        match self {
            Self::OpenAiResponses => "OpenAI Responses",
            Self::OpenAiChat => "OpenAI Chat",
            Self::AnthropicMessages => "Anthropic Messages",
            Self::GeminiNative => "Gemini Native",
        }
    }

    /// The aggregator that reads a target protocol's own stream dialect.
    fn from_protocol(protocol: AiProtocol) -> Self {
        match protocol {
            AiProtocol::OpenAiResponses => Self::OpenAiResponses,
            AiProtocol::OpenAiChat => Self::OpenAiChat,
            AiProtocol::AnthropicMessages => Self::AnthropicMessages,
            AiProtocol::GeminiNative => Self::GeminiNative,
        }
    }
}

fn sse_aggregation_kind_for_non_streaming_client(
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    headers: &HeaderMap,
    status_code: u16,
) -> Option<SseAggregateKind> {
    if !(200..400).contains(&status_code)
        || !response_is_sse(headers)
        || request_declares_streaming(request)
        || route_declares_streaming(route)
    {
        return None;
    }
    Some(SseAggregateKind::from_protocol(provider.target_protocol))
}

/// Whether a compaction turn must buffer an upstream SSE answer.
///
/// The Gateway asks upstream for the summary in one piece (`stream: false`), but
/// a relay is free to ignore that and answer with SSE anyway. Such an answer
/// cannot be relayed: the client counts `compaction` items, and an ordinary
/// assistant summary counts zero of them, so the whole reply has to be read
/// before the item can be sealed. Unlike
/// [`sse_aggregation_kind_for_non_streaming_client`], the client's own `stream`
/// flag does not matter here — Codex always sets it, and buffering is the only
/// way to satisfy the contract either way.
/// The request-log label for a compaction turn, or `None` on every other turn.
///
/// The values answer the only question a user has about a compaction turn: who
/// produced the summary. On a v2 turn that is which side wrote the `compaction`
/// item; on a local turn Codex asked for a plain summary on the ordinary
/// `/responses` path and installs it itself, so the Gateway only labels the
/// turn — it never rewrites that reply.
pub(super) fn compaction_mode_label(
    remote_compaction: RemoteCompactionCompat,
    native: bool,
    local_compaction: bool,
) -> Option<String> {
    match remote_compaction {
        // Only a pass-through turn can be native. Reaching here without one
        // means the upstream was offered the trigger but the Gateway sealed its
        // own item from that very reply — the shape the retry below replaces.
        RemoteCompactionCompat::Passthrough => Some(
            if native {
                COMPACTION_MODE_NATIVE
            } else {
                COMPACTION_MODE_SIMULATED
            }
            .to_string(),
        ),
        RemoteCompactionCompat::Summarize => Some(COMPACTION_MODE_SIMULATED.to_string()),
        RemoteCompactionCompat::Fallback => Some(COMPACTION_MODE_FALLBACK.to_string()),
        // A v2 shape always wins: the trigger is real even if Codex also marked
        // the turn, and the two must not be reported as one label.
        //
        // `ReplayCapsules` belongs here rather than on its own arm: it says the
        // *history* carries a capsule this Gateway wrote, which is orthogonal to
        // what the turn is. Codex keeps `Compaction` items, so a local compaction
        // whose earlier summary we sealed still replays one — and that turn is a
        // local compaction, which is exactly what `local_compaction` reports.
        RemoteCompactionCompat::None | RemoteCompactionCompat::ReplayCapsules => {
            local_compaction.then(|| COMPACTION_MODE_LOCAL.to_string())
        }
    }
}

/// Whether Codex marked this request as a local checkpoint compaction.
///
/// Read from the canonical `client_metadata["x-codex-turn-metadata"]` blob, so
/// it works for HTTP and WebSocket turns alike. Label-only: it never feeds the
/// compaction rewrite decision, which must keep treating such a turn as an
/// ordinary request.
pub(super) fn request_is_local_compaction(request: &DebugHttpRequest) -> bool {
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return false;
    };
    // The body copy travels with the turn and survives on both transports; the
    // header only exists for HTTP.
    codex_remote_compaction::is_local_compaction_request(
        &body,
        header_value_ci(&request.headers, "x-codex-turn-metadata"),
    )
}

/// Whether a pass-through compaction turn's reply has to be read and decided on.
///
/// Two shapes qualify. A 2xx may or may not carry a `compaction` item, and the
/// difference is invisible from the status alone. A 400/422 is the other way an
/// upstream says "I do not understand this item": for a turn whose only unusual
/// feature is the trigger, a request-level rejection is far more likely to be
/// about that item than about anything else, and refusing to retry it would
/// leave a relay unusable for compaction.
///
/// Rate limits, auth failures, missing routes and upstream faults are
/// deliberately excluded. Retrying those with a different body would not
/// address them, and would replace the real error with a second failure. So
/// are redirects: a 3xx is not the upstream answering the trigger, and
/// recording it as a refusal would poison the provider until a restart.
fn should_read_pass_through_compaction_reply(status_code: u16) -> bool {
    (200..300).contains(&status_code) || matches!(status_code, 400 | 422)
}

fn aux_sse_aggregation_kind(
    task: Option<&CodexAuxTask>,
    provider: &UpstreamProvider,
    headers: &HeaderMap,
    status_code: u16,
) -> Option<SseAggregateKind> {
    let task = task?;
    if !task.is_shaped() || !(200..400).contains(&status_code) || !response_is_sse(headers) {
        return None;
    }
    Some(SseAggregateKind::from_protocol(provider.target_protocol))
}

fn compaction_sse_aggregation_kind(
    remote_compaction: RemoteCompactionCompat,
    provider: &UpstreamProvider,
    headers: &HeaderMap,
    status_code: u16,
) -> Option<SseAggregateKind> {
    if !remote_compaction.is_compaction_turn()
        || !(200..400).contains(&status_code)
        || !response_is_sse(headers)
    {
        return None;
    }
    Some(SseAggregateKind::from_protocol(provider.target_protocol))
}

#[cfg(test)]
fn should_aggregate_openai_responses_sse_for_non_streaming_client(
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    headers: &HeaderMap,
    status_code: u16,
) -> bool {
    sse_aggregation_kind_for_non_streaming_client(request, route, provider, headers, status_code)
        == Some(SseAggregateKind::OpenAiResponses)
}

#[cfg(test)]
fn should_aggregate_openai_chat_sse_for_non_streaming_client(
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    headers: &HeaderMap,
    status_code: u16,
) -> bool {
    sse_aggregation_kind_for_non_streaming_client(request, route, provider, headers, status_code)
        == Some(SseAggregateKind::OpenAiChat)
}

async fn aggregate_sse_stream_for_non_streaming_client(
    kind: SseAggregateKind,
    stream: DebugBodyStream,
    raw_body_limit: Option<usize>,
) -> Result<(Vec<u8>, Vec<u8>), GatewayForwardError> {
    match kind {
        SseAggregateKind::OpenAiResponses => {
            aggregate_openai_responses_sse_stream(stream, raw_body_limit).await
        }
        SseAggregateKind::OpenAiChat => {
            aggregate_openai_chat_sse_stream(stream, raw_body_limit).await
        }
        SseAggregateKind::AnthropicMessages => {
            aggregate_anthropic_sse_stream(stream, raw_body_limit).await
        }
        SseAggregateKind::GeminiNative => aggregate_gemini_sse_stream(stream, raw_body_limit).await,
    }
}

async fn aggregate_openai_responses_sse_stream(
    mut stream: DebugBodyStream,
    raw_body_limit: Option<usize>,
) -> Result<(Vec<u8>, Vec<u8>), GatewayForwardError> {
    let mut raw_body = Vec::new();
    let mut aggregate = OpenAiResponsesSseAggregate::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| GatewayForwardError::new(error, GatewayFailureKind::Connection))?;
        append_bounded_raw_body(&mut raw_body, &chunk, raw_body_limit);
        aggregate.push_chunk(&chunk);
    }
    let body = aggregate.finish()?;
    Ok((raw_body, body))
}

async fn aggregate_openai_chat_sse_stream(
    mut stream: DebugBodyStream,
    raw_body_limit: Option<usize>,
) -> Result<(Vec<u8>, Vec<u8>), GatewayForwardError> {
    let mut raw_body = Vec::new();
    let mut aggregate = OpenAiChatSseAggregate::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| GatewayForwardError::new(error, GatewayFailureKind::Connection))?;
        append_bounded_raw_body(&mut raw_body, &chunk, raw_body_limit);
        aggregate.push_chunk(&chunk);
    }
    let body = aggregate.finish()?;
    Ok((raw_body, body))
}

async fn aggregate_anthropic_sse_stream(
    mut stream: DebugBodyStream,
    raw_body_limit: Option<usize>,
) -> Result<(Vec<u8>, Vec<u8>), GatewayForwardError> {
    let mut raw_body = Vec::new();
    let mut aggregate = AnthropicSseAggregate::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| GatewayForwardError::new(error, GatewayFailureKind::Connection))?;
        append_bounded_raw_body(&mut raw_body, &chunk, raw_body_limit);
        aggregate.push_chunk(&chunk);
    }
    let body = aggregate.finish()?;
    Ok((raw_body, body))
}

async fn aggregate_gemini_sse_stream(
    mut stream: DebugBodyStream,
    raw_body_limit: Option<usize>,
) -> Result<(Vec<u8>, Vec<u8>), GatewayForwardError> {
    let mut raw_body = Vec::new();
    let mut aggregate = GeminiSseAggregate::default();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|error| GatewayForwardError::new(error, GatewayFailureKind::Connection))?;
        append_bounded_raw_body(&mut raw_body, &chunk, raw_body_limit);
        aggregate.push_chunk(&chunk);
    }
    let body = aggregate.finish()?;
    Ok((raw_body, body))
}

/// Fallback only when caller did not pass store_response_body snapshot limit.
const FORCED_STREAM_RAW_BODY_FALLBACK_LIMIT: usize = 16 * 1024 * 1024;

fn append_bounded_raw_body(raw_body: &mut Vec<u8>, chunk: &[u8], raw_body_limit: Option<usize>) {
    let limit = raw_body_limit.unwrap_or(FORCED_STREAM_RAW_BODY_FALLBACK_LIMIT);
    let remaining = limit.saturating_sub(raw_body.len());
    if remaining == 0 {
        return;
    }
    let take = chunk.len().min(remaining);
    raw_body.extend_from_slice(&chunk[..take]);
}

fn convert_ollama_chat_response_to_openai_chat(body: &[u8]) -> Result<Vec<u8>, String> {
    let value = serde_json::from_slice::<Value>(body)
        .map_err(|error| format!("Failed to parse Ollama chat response body: {error}"))?;
    let response = ollama_chat_response_value_to_openai_chat(value);
    serde_json::to_vec(&response)
        .map_err(|error| format!("Failed to serialize Ollama chat response body: {error}"))
}

fn ollama_chat_response_value_to_openai_chat(value: Value) -> Value {
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let message = value.get("message").cloned().unwrap_or_else(|| json!({}));
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("assistant")
        .to_string();
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let thinking = message
        .get("thinking")
        .and_then(Value::as_str)
        .filter(|thinking| !thinking.trim().is_empty())
        .map(str::to_string);
    let tool_calls = ollama_tool_calls_to_openai_chat(&message, 0, false);
    let finish_reason = ollama_done_reason_to_openai(
        value
            .get("done_reason")
            .and_then(Value::as_str)
            .unwrap_or("stop"),
        !tool_calls.is_empty(),
    );

    let mut openai_message = serde_json::Map::new();
    openai_message.insert("role".to_string(), Value::String(role));
    openai_message.insert("content".to_string(), Value::String(content));
    if let Some(thinking) = thinking {
        openai_message.insert("reasoning_content".to_string(), Value::String(thinking));
    }
    if !tool_calls.is_empty() {
        openai_message.insert("tool_calls".to_string(), Value::Array(tool_calls));
    }

    json!({
        "id": "chatcmpl-ollama",
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": Value::Object(openai_message),
                "finish_reason": finish_reason
            }
        ],
        "usage": ollama_usage_value(&value)
    })
}

fn ollama_usage_value(value: &Value) -> Value {
    let prompt_tokens = value
        .get("prompt_eval_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion_tokens = value.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
    json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens + completion_tokens
    })
}

fn ollama_tool_calls_to_openai_chat(
    message: &Value,
    first_index: usize,
    streaming: bool,
) -> Vec<Value> {
    message
        .get("tool_calls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(position, call)| {
            let function = call.get("function")?;
            let name = function.get("name")?.as_str()?;
            let arguments = function
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let arguments = arguments
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| arguments.to_string());
            let index = first_index + position;
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_ollama_{index}"));
            let mut call =
                json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments}});
            if streaming {
                call["index"] = json!(index);
            }
            Some(call)
        })
        .collect()
}

fn ollama_done_reason_to_openai(reason: &str, has_tool_calls: bool) -> &'static str {
    match reason.trim().to_ascii_lowercase().as_str() {
        "length" | "max_tokens" | "limit" => "length",
        _ if has_tool_calls => "tool_calls",
        _ => "stop",
    }
}

struct OllamaNdjsonSseState {
    inner: DebugBodyStream,
    buffer: Vec<u8>,
    pending: VecDeque<Vec<u8>>,
    sent_role: bool,
    done: bool,
    next_tool_index: usize,
}

fn convert_ollama_ndjson_stream_to_openai_chat_sse(stream: DebugBodyStream) -> DebugBodyStream {
    Box::pin(futures_util::stream::unfold(
        OllamaNdjsonSseState {
            inner: stream,
            buffer: Vec::new(),
            pending: VecDeque::new(),
            sent_role: false,
            done: false,
            next_tool_index: 0,
        },
        |mut state| async move {
            loop {
                if let Some(chunk) = state.pending.pop_front() {
                    return Some((Ok(chunk), state));
                }
                let Some(chunk) = state.inner.next().await else {
                    if !state.buffer.is_empty() {
                        let tail = std::mem::take(&mut state.buffer);
                        state.push_line(&tail);
                        continue;
                    }
                    if !state.done {
                        state.done = true;
                        return Some((
                            Err("Ollama stream ended without a done event".into()),
                            state,
                        ));
                    }
                    return None;
                };
                match chunk {
                    Ok(chunk) => {
                        state.buffer.extend_from_slice(&chunk);
                        while let Some(position) =
                            state.buffer.iter().position(|byte| *byte == b'\n')
                        {
                            let line = state.buffer.drain(..=position).collect::<Vec<_>>();
                            state.push_line(&line);
                        }
                    }
                    Err(error) => return Some((Err(error), state)),
                }
            }
        },
    ))
}

impl OllamaNdjsonSseState {
    fn push_line(&mut self, line: &[u8]) {
        if self.done {
            return;
        }
        let trimmed = trim_ascii_line(line);
        if trimmed.is_empty() {
            return;
        }
        let Ok(value) = serde_json::from_slice::<Value>(trimmed) else {
            return;
        };
        if let Some(error) = value
            .get("error")
            .and_then(Value::as_str)
            .filter(|error| !error.trim().is_empty())
        {
            self.done = true;
            self.pending.push_back(
                format!(
                    "data: {}\n\n",
                    json!({"error":{"message":error,"type":"server_error","code":"ollama_error"}})
                )
                .into_bytes(),
            );
            return;
        }
        let model = value.get("model").and_then(Value::as_str).unwrap_or("");
        let mut delta = serde_json::Map::new();
        if !self.sent_role {
            delta.insert("role".to_string(), Value::String("assistant".to_string()));
            self.sent_role = true;
        }
        if let Some(content) = value
            .pointer("/message/content")
            .and_then(Value::as_str)
            .filter(|content| !content.is_empty())
        {
            delta.insert("content".to_string(), Value::String(content.to_string()));
        }
        if let Some(thinking) = value
            .pointer("/message/thinking")
            .and_then(Value::as_str)
            .filter(|thinking| !thinking.is_empty())
        {
            delta.insert(
                "reasoning_content".to_string(),
                Value::String(thinking.to_string()),
            );
        }
        let tool_calls = ollama_tool_calls_to_openai_chat(
            value.get("message").unwrap_or(&Value::Null),
            self.next_tool_index,
            true,
        );
        self.next_tool_index += tool_calls.len();
        if !tool_calls.is_empty() {
            delta.insert("tool_calls".into(), Value::Array(tool_calls));
        }
        let done = value.get("done").and_then(Value::as_bool).unwrap_or(false);
        let emitted_delta = !delta.is_empty();
        if !delta.is_empty() || !done {
            let finish_reason = if done {
                Some(ollama_done_reason_to_openai(
                    value
                        .get("done_reason")
                        .and_then(Value::as_str)
                        .unwrap_or("stop"),
                    self.next_tool_index > 0,
                ))
            } else {
                None
            };
            self.pending.push_back(openai_chat_sse_chunk(
                model,
                Value::Object(delta),
                finish_reason,
            ));
        }
        if done {
            self.done = true;
            if !emitted_delta {
                self.pending.push_back(openai_chat_sse_chunk(
                    model,
                    json!({}),
                    Some(ollama_done_reason_to_openai(
                        value
                            .get("done_reason")
                            .and_then(Value::as_str)
                            .unwrap_or("stop"),
                        self.next_tool_index > 0,
                    )),
                ));
            }
            if let Some(usage) = ollama_stream_usage_chunk(model, &value) {
                self.pending.push_back(usage);
            }
            self.pending.push_back(b"data: [DONE]\n\n".to_vec());
        }
    }
}

fn trim_ascii_line(line: &[u8]) -> &[u8] {
    let mut start = 0;
    let mut end = line.len();
    while start < end && line[start].is_ascii_whitespace() {
        start += 1;
    }
    while end > start && line[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    &line[start..end]
}

fn ollama_stream_usage_chunk(model: &str, value: &Value) -> Option<Vec<u8>> {
    value.get("prompt_eval_count").and_then(Value::as_u64)?;
    Some(
        format!(
            "data: {}\n\n",
            json!({
                "id": "chatcmpl-ollama",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": model,
                "choices": [],
                "usage": ollama_usage_value(value)
            })
        )
        .into_bytes(),
    )
}

fn openai_chat_sse_chunk(model: &str, delta: Value, finish_reason: Option<&str>) -> Vec<u8> {
    let chunk = json!({
        "id": "chatcmpl-ollama",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": model,
        "choices": [
            {
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason
            }
        ]
    });
    let mut bytes = b"data: ".to_vec();
    bytes.extend_from_slice(
        serde_json::to_string(&chunk)
            .unwrap_or_else(|_| "{}".to_string())
            .as_bytes(),
    );
    bytes.extend_from_slice(b"\n\n");
    bytes
}

#[derive(Debug, Default)]
struct AnthropicSseAggregate {
    buffer: Vec<u8>,
    message: Option<Value>,
    content_blocks: HashMap<i64, AnthropicContentBlockAggregate>,
    stop_reason: Option<String>,
    stop_sequence: Option<Value>,
    usage: Option<Value>,
    /// Set once a `message_delta` corrected the `message_start` input count, so
    /// a repeat of that input may still carry the final cache counters.
    usage_input_corrected: bool,
    /// Set when `message_start` reported a positive input count. A placeholder
    /// start (absent or zero) accepts any later positive delta, even a larger
    /// one, because it carries no measurement.
    usage_start_input_authoritative: bool,
}

#[derive(Debug)]
struct AnthropicContentBlockAggregate {
    index: i64,
    block: Value,
    partial_json: String,
}

impl AnthropicSseAggregate {
    fn push_chunk(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            self.push_block(&block);
        }
    }

    fn finish(mut self) -> Result<Vec<u8>, GatewayForwardError> {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.push_block(&tail);
        }
        let has_terminal = self
            .stop_reason
            .as_ref()
            .is_some_and(|reason| !reason.is_empty());
        // Fail-closed: a stream that ends without any terminal stop_reason is
        // treated as a connection failure even when no content block arrived,
        // so a truncated/empty stream is never surfaced to the non-streaming
        // client as a 200 with an empty `{}` body.
        if !has_terminal {
            return Err(GatewayForwardError::new(
                "Anthropic Messages SSE ended without a terminal stop_reason",
                GatewayFailureKind::Connection,
            ));
        }
        let response = self.response_value();
        Ok(serde_json::to_vec(&response).unwrap_or_else(|_| b"{}".to_vec()))
    }

    fn push_block(&mut self, block: &[u8]) {
        let block_text = String::from_utf8_lossy(block);
        let Some(data) = sse_data_payload(&block_text) else {
            return;
        };
        if data.trim() == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                // Only accept an object `message`: a malformed upstream can send
                // a scalar/array here. `response_value` reads fields off
                // `self.message` with an object guard, so a non-object would
                // fail the guard and yield an otherwise empty/odd envelope.
                // Treat a non-object as absent so the aggregate falls back to
                // its default message envelope.
                if let Some(message) = value.get("message").filter(|message| message.is_object()) {
                    if let Some(usage) = message.get("usage") {
                        merge_usage_snapshot(&mut self.usage, usage);
                        self.usage_start_input_authoritative = usage
                            .get("input_tokens")
                            .and_then(Value::as_u64)
                            .is_some_and(|tokens| tokens > 0);
                        self.usage_input_corrected = false;
                    }
                    self.message = Some(message.clone());
                }
            }
            Some("content_block_start") => {
                let index = value.get("index").and_then(Value::as_i64).unwrap_or(0);
                // Sanitize to an object: `append_string_field` / `set_string_field`
                // require a JSON object, so a malformed non-object block from the
                // upstream cannot be stored verbatim (it would silently drop the
                // text of the deltas that follow). Recovering as a `text` block
                // keeps the common case flowing; a tool-use block still yields
                // nothing, exactly as before.
                let block = value
                    .get("content_block")
                    .filter(|block| block.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "text", "text": ""}));
                self.content_blocks
                    .insert(index, AnthropicContentBlockAggregate::new(index, block));
            }
            Some("content_block_delta") => {
                let index = value.get("index").and_then(Value::as_i64).unwrap_or(0);
                let delta = value.get("delta").unwrap_or(&Value::Null);
                self.push_delta(index, delta);
            }
            Some("message_delta") => {
                if let Some(delta) = value.get("delta") {
                    if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                        if !reason.trim().is_empty() {
                            self.stop_reason = Some(reason.to_string());
                        }
                    }
                    if let Some(sequence) = delta.get("stop_sequence") {
                        self.stop_sequence = Some(sequence.clone());
                    }
                }
                if let Some(usage) = value.get("usage") {
                    merge_anthropic_delta_usage(
                        &mut self.usage,
                        usage,
                        self.usage_start_input_authoritative,
                        &mut self.usage_input_corrected,
                    );
                }
            }
            _ => {}
        }
    }

    fn push_delta(&mut self, index: i64, delta: &Value) {
        if let Some(text) = delta.get("text").and_then(Value::as_str) {
            self.block_entry(index, "text")
                .append_string_field("text", text);
        }
        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
            self.block_entry(index, "thinking")
                .append_string_field("thinking", thinking);
        }
        if let Some(signature) = delta.get("signature").and_then(Value::as_str) {
            self.block_entry(index, "thinking")
                .set_string_field("signature", signature);
        }
        if let Some(partial_json) = delta.get("partial_json").and_then(Value::as_str) {
            self.block_entry(index, "tool_use")
                .partial_json
                .push_str(partial_json);
        }
    }

    fn block_entry(&mut self, index: i64, block_type: &str) -> &mut AnthropicContentBlockAggregate {
        self.content_blocks.entry(index).or_insert_with(|| {
            let block = match block_type {
                "thinking" => json!({"type": "thinking", "thinking": ""}),
                "tool_use" => json!({"type": "tool_use", "id": "", "name": "", "input": {}}),
                _ => json!({"type": "text", "text": ""}),
            };
            AnthropicContentBlockAggregate::new(index, block)
        })
    }

    fn response_value(mut self) -> Value {
        let mut response = self.message.take().unwrap_or_else(|| {
            json!({
                "id": "msg_gateway_aggregated",
                "type": "message",
                "role": "assistant",
                "model": ""
            })
        });
        let mut blocks = self.content_blocks.into_values().collect::<Vec<_>>();
        blocks.sort_by_key(|block| block.index);
        let content = blocks
            .into_iter()
            .map(AnthropicContentBlockAggregate::into_block)
            .collect::<Vec<_>>();
        if let Some(object) = response.as_object_mut() {
            object
                .entry("type")
                .or_insert_with(|| Value::String("message".to_string()));
            object
                .entry("role")
                .or_insert_with(|| Value::String("assistant".to_string()));
            object.insert("content".to_string(), Value::Array(content));
            object.insert(
                "stop_reason".to_string(),
                self.stop_reason.map(Value::String).unwrap_or(Value::Null),
            );
            object.insert(
                "stop_sequence".to_string(),
                self.stop_sequence.unwrap_or(Value::Null),
            );
            if let Some(usage) = self.usage {
                object.insert("usage".to_string(), usage);
            }
        }
        response
    }
}

impl AnthropicContentBlockAggregate {
    fn new(index: i64, block: Value) -> Self {
        Self {
            index,
            block,
            partial_json: String::new(),
        }
    }

    fn append_string_field(&mut self, field: &str, value: &str) {
        let Some(object) = self.block.as_object_mut() else {
            return;
        };
        let current = object
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        object.insert(
            field.to_string(),
            Value::String(format!("{current}{value}")),
        );
    }

    fn set_string_field(&mut self, field: &str, value: &str) {
        if let Some(object) = self.block.as_object_mut() {
            object.insert(field.to_string(), Value::String(value.to_string()));
        }
    }

    fn into_block(mut self) -> Value {
        if !self.partial_json.is_empty() {
            let input = serde_json::from_str::<Value>(&self.partial_json)
                .unwrap_or_else(|_| Value::String(self.partial_json));
            if let Some(object) = self.block.as_object_mut() {
                object.insert("input".to_string(), input);
            }
        }
        self.block
    }
}

#[derive(Debug, Default)]
struct GeminiSseAggregate {
    buffer: Vec<u8>,
    response_id: Option<String>,
    model_version: Option<String>,
    usage_metadata: Option<Value>,
    prompt_feedback: Option<Value>,
    candidates: HashMap<i64, GeminiCandidateAggregate>,
}

#[derive(Debug, Default)]
struct GeminiCandidateAggregate {
    index: i64,
    role: Option<String>,
    parts: Vec<Value>,
    finish_reason: Option<String>,
    extra_fields: serde_json::Map<String, Value>,
}

impl GeminiSseAggregate {
    fn push_chunk(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            self.push_block(&block);
        }
    }

    fn finish(mut self) -> Result<Vec<u8>, GatewayForwardError> {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.push_block(&tail);
        }
        let has_terminal_finish = self.candidates.values().any(|candidate| {
            candidate
                .finish_reason
                .as_ref()
                .is_some_and(|reason| !reason.is_empty())
        });
        let has_blocked_prompt_feedback = self
            .prompt_feedback
            .as_ref()
            .and_then(|feedback| feedback.get("blockReason"))
            .and_then(Value::as_str)
            .is_some_and(|reason| !reason.trim().is_empty());
        // Fail-closed: a stream that ends without any terminal finishReason is
        // treated as a connection failure so a truncated/empty stream is never
        // surfaced as a 200 with an empty `{}` body. Gemini safety blocks are
        // the protocol-level exception: promptFeedback.blockReason is the
        // terminal result for blocked prompts and may arrive with no candidates.
        if !has_terminal_finish && !has_blocked_prompt_feedback {
            return Err(GatewayForwardError::new(
                "Gemini Native SSE ended without a terminal finishReason",
                GatewayFailureKind::Connection,
            ));
        }
        let response = self.response_value();
        Ok(serde_json::to_vec(&response).unwrap_or_else(|_| b"{}".to_vec()))
    }

    fn push_block(&mut self, block: &[u8]) {
        let block_text = String::from_utf8_lossy(block);
        let Some(data) = sse_data_payload(&block_text) else {
            return;
        };
        if data.trim() == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        if self.response_id.is_none() {
            self.response_id = value
                .get("responseId")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if self.model_version.is_none() {
            self.model_version = value
                .get("modelVersion")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if let Some(usage) = value.get("usageMetadata") {
            self.usage_metadata = Some(usage.clone());
        }
        if let Some(prompt_feedback) = value.get("promptFeedback") {
            self.prompt_feedback = Some(prompt_feedback.clone());
        }
        let Some(candidates) = value.get("candidates").and_then(Value::as_array) else {
            return;
        };
        for candidate in candidates {
            self.push_candidate(candidate);
        }
    }

    fn push_candidate(&mut self, candidate: &Value) {
        let index = candidate.get("index").and_then(Value::as_i64).unwrap_or(0);
        let entry = self
            .candidates
            .entry(index)
            .or_insert_with(|| GeminiCandidateAggregate {
                index,
                ..GeminiCandidateAggregate::default()
            });
        if let Some(finish_reason) = candidate.get("finishReason").and_then(Value::as_str) {
            if !finish_reason.trim().is_empty() {
                entry.finish_reason = Some(finish_reason.to_string());
            }
        }
        if let Some(content) = candidate.get("content") {
            if let Some(role) = content.get("role").and_then(Value::as_str) {
                entry.role = Some(role.to_string());
            }
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for part in parts {
                    entry.merge_part(part);
                }
            }
        }
        if let Some(object) = candidate.as_object() {
            for (key, value) in object {
                if matches!(key.as_str(), "index" | "content" | "finishReason") {
                    continue;
                }
                entry.extra_fields.insert(key.clone(), value.clone());
            }
        }
    }

    fn response_value(self) -> Value {
        let mut candidates = self.candidates.into_values().collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| candidate.index);
        let mut response = serde_json::Map::new();
        if let Some(response_id) = self.response_id {
            response.insert("responseId".to_string(), Value::String(response_id));
        }
        if let Some(model_version) = self.model_version {
            response.insert("modelVersion".to_string(), Value::String(model_version));
        }
        response.insert(
            "candidates".to_string(),
            Value::Array(
                candidates
                    .into_iter()
                    .map(GeminiCandidateAggregate::into_value)
                    .collect(),
            ),
        );
        if let Some(usage) = self.usage_metadata {
            response.insert("usageMetadata".to_string(), usage);
        }
        if let Some(prompt_feedback) = self.prompt_feedback {
            response.insert("promptFeedback".to_string(), prompt_feedback);
        }
        Value::Object(response)
    }
}

impl GeminiCandidateAggregate {
    fn merge_part(&mut self, part: &Value) {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            let thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(last) = self.parts.iter_mut().rev().find(|candidate_part| {
                candidate_part.get("text").is_some()
                    && candidate_part
                        .get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        == thought
            }) {
                append_json_string_field(last, "text", text);
                if let Some(signature) = part.get("thoughtSignature").cloned() {
                    if let Some(object) = last.as_object_mut() {
                        object.insert("thoughtSignature".to_string(), signature);
                    }
                }
                return;
            }
        }
        if part.get("functionCall").is_some() {
            merge_gemini_function_call_part(&mut self.parts, part);
            return;
        }
        self.parts.push(part.clone());
    }

    fn into_value(self) -> Value {
        let mut candidate = self.extra_fields;
        candidate.insert("index".to_string(), json!(self.index));
        candidate.insert(
            "content".to_string(),
            json!({
                "role": self.role.unwrap_or_else(|| "model".to_string()),
                "parts": self.parts
            }),
        );
        if let Some(finish_reason) = self.finish_reason {
            candidate.insert("finishReason".to_string(), Value::String(finish_reason));
        }
        Value::Object(candidate)
    }
}

fn append_json_string_field(value: &mut Value, field: &str, suffix: &str) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let current = object
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    object.insert(
        field.to_string(),
        Value::String(format!("{current}{suffix}")),
    );
}

/// Anthropic usage fields are cumulative snapshots, not per-event deltas.
/// Chat/Responses may still sum deltas via local helpers; Anthropic uses overwrite.
/// `message_delta.usage` is the cumulative total for the whole message, so a
/// positive `input_tokens` there replaces the `message_start` input and cache
/// counts instead of merging field-by-field. Compatible providers rely on this:
/// some upstreams report the whole context window in `message_start` (26,161) and the
/// corrected fresh input only in the final delta (6,737 + 51,968 cached).
///
/// A block that reports `input_tokens: 0` (placeholder) or a larger stale count
/// keeps the start input and only updates the output counters; a block without
/// any `input_tokens` (the official Anthropic shape) merges every field it has.
fn merge_anthropic_delta_usage(
    target: &mut Option<Value>,
    usage: &Value,
    start_input_authoritative: bool,
    input_corrected: &mut bool,
) {
    let Some(usage_object) = usage.as_object() else {
        return;
    };
    let reported_input = usage.get("input_tokens").and_then(Value::as_u64);
    let current_input = target
        .as_ref()
        .and_then(|value| value.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let adopt_input = reported_input.is_some_and(|tokens| {
        tokens > 0
            && (!start_input_authoritative
                || current_input == 0
                || tokens < current_input
                || (*input_corrected && tokens <= current_input))
    });
    // A positive count that lost the comparison is a stale block: its cache
    // counters belong to the same outdated snapshot. `input_tokens: 0` is not
    // stale — it is a placeholder (a fully cached turn reports no fresh input)
    // and its cache counters are still the final measurement.
    let stale_block = reported_input.is_some_and(|tokens| tokens > 0) && !adopt_input;

    let target_value = target.get_or_insert_with(|| json!({}));
    let Some(target_object) = target_value.as_object_mut() else {
        *target = Some(usage.clone());
        return;
    };
    for (key, value) in usage_object {
        if value.is_null() {
            continue;
        }
        let is_input_key = matches!(
            key.as_str(),
            "input_tokens"
                | "cache_read_input_tokens"
                | "cache_creation_input_tokens"
                | "cache_creation"
        );
        if is_input_key {
            if stale_block {
                continue;
            }
            if key == "input_tokens" {
                // Never let a placeholder overwrite a legal snapshot count.
                if !adopt_input {
                    continue;
                }
            } else if adopt_input {
                let legal = if key == "cache_creation" {
                    value.is_object()
                } else {
                    value.as_u64().is_some()
                };
                if !legal {
                    continue;
                }
            } else {
                // Placeholder/absent input in this block: its cache counters
                // may only fill an empty slot, never clear or shrink a real
                // measurement carried by an earlier snapshot. The TTL
                // breakdown object has no numeric form, so it is only adopted
                // together with an adopted input.
                if key == "cache_creation" {
                    continue;
                }
                let Some(incoming) = value.as_u64() else {
                    continue;
                };
                let current = target_object.get(key).and_then(Value::as_u64).unwrap_or(0);
                if incoming == 0 || current > 0 {
                    continue;
                }
            }
        }
        target_object.insert(key.clone(), value.clone());
    }
    // Only a replacement of a real start count is a correction; filling a
    // placeholder start is the normal case and needs no special follow-up.
    if adopt_input && start_input_authoritative {
        *input_corrected = true;
    }
}

fn merge_usage_snapshot(target: &mut Option<Value>, usage: &Value) {
    let Some(usage_object) = usage.as_object() else {
        if !usage.is_null() {
            *target = Some(usage.clone());
        }
        return;
    };
    let target_value = target.get_or_insert_with(|| json!({}));
    let Some(target_object) = target_value.as_object_mut() else {
        *target = Some(usage.clone());
        return;
    };
    for (key, value) in usage_object {
        if value.is_null() {
            continue;
        }
        target_object.insert(key.clone(), value.clone());
    }
}

#[derive(Debug, Default)]
struct OpenAiChatSseAggregate {
    buffer: Vec<u8>,
    id: Option<String>,
    created: Option<i64>,
    model: Option<String>,
    system_fingerprint: Option<Value>,
    citations: Option<Value>,
    usage: Option<Value>,
    /// Last premium service tier a Chat chunk confirmed (last-wins). Rendered
    /// into the aggregated body so the tier reader finds it before any
    /// cross-protocol conversion re-renders the body.
    service_tier: Option<String>,
    choices: HashMap<i64, OpenAiChatChoiceAggregate>,
}

#[derive(Debug, Default)]
struct OpenAiChatChoiceAggregate {
    index: i64,
    role: Option<String>,
    content: String,
    reasoning_content: String,
    refusal: String,
    finish_reason: Option<Value>,
    tool_calls: HashMap<i64, OpenAiChatToolCallAggregate>,
    next_tool_call_index: i64,
    last_tool_call_index: Option<i64>,
    tool_call_index_by_id: HashMap<String, i64>,
}

#[derive(Debug, Default)]
struct OpenAiChatToolCallAggregate {
    index: i64,
    id: Option<String>,
    call_type: Option<String>,
    function_name: Option<String>,
    arguments: String,
}

impl OpenAiChatSseAggregate {
    fn push_chunk(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            self.push_block(&block);
        }
    }

    fn finish(mut self) -> Result<Vec<u8>, GatewayForwardError> {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.push_block(&tail);
        }
        let has_terminal = self.choices.values().any(|choice| {
            choice
                .finish_reason
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|reason| !reason.trim().is_empty())
        });
        // Fail-closed: a stream that ends without any terminal finish_reason
        // is treated as a connection failure even when no choice content
        // arrived, so a truncated/empty stream is never surfaced as a 200 with
        // an empty `{}` body.
        if !has_terminal {
            return Err(GatewayForwardError::new(
                "OpenAI Chat SSE ended without a terminal finish_reason",
                GatewayFailureKind::Connection,
            ));
        }
        let response = self.response_value();
        Ok(serde_json::to_vec(&response).unwrap_or_else(|_| b"{}".to_vec()))
    }

    fn push_block(&mut self, block: &[u8]) {
        let block_text = String::from_utf8_lossy(block);
        let Some(data) = sse_data_payload(&block_text) else {
            return;
        };
        if data.trim() == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        self.capture_top_level_fields(&value);
        if let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = Some(usage.clone());
        }
        if let Some(tier) = served_service_tier(data.as_bytes()) {
            self.service_tier = Some(tier.to_string());
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return;
        };
        for choice in choices {
            self.push_choice(choice);
        }
    }

    fn capture_top_level_fields(&mut self, value: &Value) {
        if self.id.is_none() {
            self.id = value.get("id").and_then(Value::as_str).map(str::to_string);
        }
        if self.created.is_none() {
            self.created = value.get("created").and_then(Value::as_i64);
        }
        if self.model.is_none() {
            self.model = value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if self.system_fingerprint.is_none() {
            self.system_fingerprint = value.get("system_fingerprint").cloned();
        }
        if let Some(citations) = value
            .get("citations")
            .filter(|citations| !citations.is_null())
        {
            self.citations = Some(citations.clone());
        }
    }

    fn push_choice(&mut self, choice: &Value) {
        let index = choice.get("index").and_then(Value::as_i64).unwrap_or(0);
        let entry = self
            .choices
            .entry(index)
            .or_insert_with(|| OpenAiChatChoiceAggregate {
                index,
                ..OpenAiChatChoiceAggregate::default()
            });
        if let Some(finish_reason) = choice.get("finish_reason") {
            if !finish_reason.is_null()
                && finish_reason
                    .as_str()
                    .is_none_or(|value| !value.trim().is_empty())
            {
                entry.finish_reason = Some(finish_reason.clone());
            }
        }
        let Some(delta) = choice.get("delta").and_then(Value::as_object) else {
            return;
        };
        if let Some(role) = delta.get("role").and_then(Value::as_str) {
            entry.role = Some(role.to_string());
        }
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            entry.content.push_str(content);
        }
        if let Some(reasoning) = ["reasoning_content", "reasoning", "reasoning_text"]
            .into_iter()
            .find_map(|field| {
                delta
                    .get(field)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
            })
        {
            entry.reasoning_content.push_str(reasoning);
        }
        if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
            entry.refusal.push_str(refusal);
        }
        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tool_call in tool_calls {
                entry.push_tool_call(tool_call);
            }
        }
    }

    fn response_value(self) -> Value {
        let mut choices = self.choices.into_values().collect::<Vec<_>>();
        choices.sort_by_key(|choice| choice.index);
        let choices = choices
            .into_iter()
            .map(OpenAiChatChoiceAggregate::into_value)
            .collect::<Vec<_>>();
        let mut response = serde_json::Map::new();
        response.insert(
            "id".to_string(),
            Value::String(
                self.id
                    .unwrap_or_else(|| "chatcmpl_gateway_aggregated".to_string()),
            ),
        );
        response.insert(
            "object".to_string(),
            Value::String("chat.completion".to_string()),
        );
        response.insert("created".to_string(), json!(self.created.unwrap_or(0)));
        response.insert(
            "model".to_string(),
            Value::String(self.model.unwrap_or_default()),
        );
        response.insert("choices".to_string(), Value::Array(choices));
        if let Some(usage) = self.usage {
            response.insert("usage".to_string(), usage);
        }
        if let Some(service_tier) = self.service_tier {
            response.insert("service_tier".to_string(), Value::String(service_tier));
        }
        if let Some(system_fingerprint) = self.system_fingerprint {
            response.insert("system_fingerprint".to_string(), system_fingerprint);
        }
        if let Some(citations) = self.citations {
            response.insert("citations".to_string(), citations);
        }
        Value::Object(response)
    }
}

impl OpenAiChatChoiceAggregate {
    fn resolve_tool_call_index(&mut self, value: &Value) -> i64 {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        if let Some(explicit) = value.get("index").and_then(Value::as_i64) {
            self.next_tool_call_index = self.next_tool_call_index.max(explicit.saturating_add(1));
            self.last_tool_call_index = Some(explicit);
            if let Some(id) = id {
                self.tool_call_index_by_id.insert(id.to_string(), explicit);
            }
            return explicit;
        }
        if let Some(id) = id {
            if let Some(&existing) = self.tool_call_index_by_id.get(id) {
                self.last_tool_call_index = Some(existing);
                return existing;
            }
            let index = self.next_tool_call_index;
            self.next_tool_call_index = self.next_tool_call_index.saturating_add(1);
            self.tool_call_index_by_id.insert(id.to_string(), index);
            self.last_tool_call_index = Some(index);
            return index;
        }
        let has_name = value
            .pointer("/function/name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.is_empty());
        if let Some(last) = self.last_tool_call_index {
            let last_has_name = self
                .tool_calls
                .get(&last)
                .and_then(|tool| tool.function_name.as_deref())
                .is_some_and(|name| !name.is_empty());
            if !has_name || !last_has_name {
                return last;
            }
        }
        let index = self.next_tool_call_index;
        self.next_tool_call_index = self.next_tool_call_index.saturating_add(1);
        self.last_tool_call_index = Some(index);
        index
    }

    fn push_tool_call(&mut self, value: &Value) {
        let index = self.resolve_tool_call_index(value);
        let entry = self
            .tool_calls
            .entry(index)
            .or_insert_with(|| OpenAiChatToolCallAggregate {
                index,
                ..OpenAiChatToolCallAggregate::default()
            });
        if let Some(id) = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            entry.id = Some(id.to_string());
        }
        if let Some(call_type) = value
            .get("type")
            .and_then(Value::as_str)
            .filter(|call_type| !call_type.is_empty())
        {
            entry.call_type = Some(call_type.to_string());
        }
        if let Some(function) = value.get("function").and_then(Value::as_object) {
            if let Some(name) = function
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
            {
                entry.function_name = Some(name.to_string());
            }
            if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                entry.arguments.push_str(arguments);
            }
        }
    }

    fn into_value(self) -> Value {
        let mut message = serde_json::Map::new();
        message.insert(
            "role".to_string(),
            Value::String(self.role.unwrap_or_else(|| "assistant".to_string())),
        );
        if self.content.is_empty() && !self.tool_calls.is_empty() {
            message.insert("content".to_string(), Value::Null);
        } else {
            message.insert("content".to_string(), Value::String(self.content));
        }
        if !self.reasoning_content.is_empty() {
            message.insert(
                "reasoning_content".to_string(),
                Value::String(self.reasoning_content),
            );
        }
        if !self.refusal.is_empty() {
            message.insert("refusal".to_string(), Value::String(self.refusal));
        }
        let mut tool_calls = self.tool_calls.into_values().collect::<Vec<_>>();
        tool_calls.sort_by_key(|tool_call| tool_call.index);
        if !tool_calls.is_empty() {
            message.insert(
                "tool_calls".to_string(),
                Value::Array(
                    tool_calls
                        .into_iter()
                        .map(OpenAiChatToolCallAggregate::into_value)
                        .collect(),
                ),
            );
        }
        json!({
            "index": self.index,
            "message": Value::Object(message),
            "finish_reason": self.finish_reason.unwrap_or(Value::Null)
        })
    }
}

impl OpenAiChatToolCallAggregate {
    fn into_value(self) -> Value {
        json!({
            "id": self.id.unwrap_or_else(|| format!("call_gateway_{}", self.index)),
            "type": self.call_type.unwrap_or_else(|| "function".to_string()),
            "function": {
                "name": self.function_name.unwrap_or_default(),
                "arguments": self.arguments
            }
        })
    }
}

#[derive(Debug, Default)]
struct OpenAiResponsesSseAggregate {
    buffer: Vec<u8>,
    response_base: Option<Value>,
    terminal_response: Option<Value>,
    output_items: Vec<(i64, Value)>,
}

fn merge_responses_response_snapshot(base: Option<&Value>, snapshot: &Value) -> Value {
    let mut response = base
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "id": "resp_gateway_aggregated",
                "object": "response"
            })
        });
    let Some(snapshot_object) = snapshot.as_object() else {
        return response;
    };
    let Some(response_object) = response.as_object_mut() else {
        return response;
    };

    for (key, value) in snapshot_object {
        if value.is_null() || value.as_str().is_some_and(|text| text.is_empty()) {
            continue;
        }
        // Empty object/array snapshots must not clobber previously merged non-empty values.
        if value.as_object().is_some_and(|object| object.is_empty())
            || value.as_array().is_some_and(|array| array.is_empty())
        {
            let keep_existing = response_object.get(key).is_some_and(|existing| {
                existing
                    .as_object()
                    .is_some_and(|object| !object.is_empty())
                    || existing.as_array().is_some_and(|array| !array.is_empty())
            });
            if keep_existing {
                continue;
            }
        }
        response_object.insert(key.clone(), value.clone());
    }
    response
}

impl OpenAiResponsesSseAggregate {
    fn push_chunk(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            self.push_block(&block);
        }
    }

    fn finish(mut self) -> Result<Vec<u8>, GatewayForwardError> {
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            self.push_block(&tail);
        }
        let Some(mut response) = self.terminal_response else {
            return Err(GatewayForwardError::new(
                "OpenAI Responses SSE ended without a terminal event",
                GatewayFailureKind::Connection,
            ));
        };
        self.output_items.sort_by_key(|(index, _)| *index);
        if let Some(object) = response.as_object_mut() {
            if !object.contains_key("output") {
                object.insert(
                    "output".to_string(),
                    Value::Array(
                        self.output_items
                            .into_iter()
                            .map(|(_, item)| item)
                            .collect(),
                    ),
                );
            }
        }
        Ok(serde_json::to_vec(&response).unwrap_or_else(|_| b"{}".to_vec()))
    }

    fn push_block(&mut self, block: &[u8]) {
        let block_text = String::from_utf8_lossy(block);
        let Some(data) = sse_data_payload(&block_text) else {
            return;
        };
        if data.trim() == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("response.created") | Some("response.in_progress") => {
                if let Some(response) = value
                    .get("response")
                    .filter(|response| response.is_object())
                {
                    self.response_base = Some(merge_responses_response_snapshot(
                        self.response_base.as_ref(),
                        response,
                    ));
                }
            }
            Some("response.output_item.done") => {
                if let Some(item) = value.get("item").cloned() {
                    let output_index = value
                        .get("output_index")
                        .and_then(Value::as_i64)
                        .unwrap_or(self.output_items.len() as i64);
                    self.output_items.push((output_index, item));
                }
            }
            Some("response.completed")
            | Some("response.failed")
            | Some("response.incomplete")
            | Some("response.cancelled")
            | Some("response.canceled") => {
                let terminal_status = match value.get("type").and_then(Value::as_str) {
                    Some("response.completed") => "completed",
                    Some("response.failed") => "failed",
                    Some("response.incomplete") => "incomplete",
                    Some("response.cancelled") | Some("response.canceled") => "canceled",
                    _ => unreachable!("matched Responses terminal event"),
                };
                let response_from_event = value
                    .get("response")
                    .filter(|response| response.is_object())
                    .cloned();
                let terminal_response_has_status = response_from_event
                    .as_ref()
                    .and_then(|response| response.get("status"))
                    .and_then(Value::as_str)
                    .is_some_and(|status| !status.is_empty());
                let terminal_response_has_nonempty_output = response_from_event
                    .as_ref()
                    .and_then(|response| response.get("output"))
                    .and_then(Value::as_array)
                    .is_some_and(|output| !output.is_empty());
                let mut response = response_from_event
                    .as_ref()
                    .map(|snapshot| {
                        merge_responses_response_snapshot(self.response_base.as_ref(), snapshot)
                    })
                    .or_else(|| self.response_base.clone())
                    .unwrap_or_else(|| {
                        json!({
                            "id": "resp_gateway_aggregated",
                            "object": "response"
                        })
                    });
                let should_rebuild_output =
                    !terminal_response_has_nonempty_output && !self.output_items.is_empty();
                if let Some(object) = response.as_object_mut() {
                    if !terminal_response_has_status {
                        object.insert(
                            "status".to_string(),
                            Value::String(terminal_status.to_string()),
                        );
                    }
                    if should_rebuild_output {
                        object.remove("output");
                    }
                    if !object.get("error").is_some_and(|error| !error.is_null()) {
                        if let Some(error) =
                            value.get("error").filter(|error| !error.is_null()).cloned()
                        {
                            object.insert("error".to_string(), error);
                        }
                    }
                }
                self.terminal_response = Some(response);
            }
            _ => {}
        }
    }
}

fn maybe_record_gemini_sse_stream(
    stream: DebugBodyStream,
    context: Option<&GatewayRuntimeContext>,
    provider: &UpstreamProvider,
    request: &DebugHttpRequest,
    upstream_body: &[u8],
) -> DebugBodyStream {
    if provider.target_protocol != AiProtocol::GeminiNative {
        return stream;
    }
    let Some(context) = context else {
        return stream;
    };
    let body = serde_json::from_slice::<Value>(upstream_body).unwrap_or(Value::Null);
    let Some(key) = gemini_shadow_session_key(provider, request, &body) else {
        return stream;
    };
    record_gemini_sse_stream(stream, context.side_stores.gemini_shadow(), key)
}

fn append_lossy_warning_header(
    response_headers: &mut Vec<(String, String)>,
    lossy_warnings: &[String],
) {
    if lossy_warnings.is_empty() {
        return;
    }
    response_headers.push((
        "X-Transformer-Lossy".to_string(),
        lossy_warnings.join(" | "),
    ));
}

fn append_compact_compat_header(
    response_headers: &mut Vec<(String, String)>,
    compact_compat: CodexResponsesCompactCompat,
) {
    if let Some(value) = compact_compat.header_value() {
        response_headers.push((
            CODEX_RESPONSES_COMPACT_COMPAT_HEADER.to_string(),
            value.to_string(),
        ));
    }
}

fn maybe_record_codex_responses_sse_stream(
    stream: DebugBodyStream,
    context: Option<&GatewayRuntimeContext>,
    request: &DebugHttpRequest,
    response_conversion_route: Option<ConversionRoute>,
) -> DebugBodyStream {
    if !response_conversion_route.is_some_and(|route| route.target == AiProtocol::OpenAiResponses) {
        return stream;
    }
    let Some(context) = context else {
        return stream;
    };
    let session_scope = codex_history_session_scope(request);
    record_responses_sse_stream(stream, context.side_stores.codex_history(), session_scope)
}

fn codex_history_session_scope(request: &DebugHttpRequest) -> Option<String> {
    for header_name in [
        "session_id",
        "x-session-id",
        "x-codex-thread-id",
        "x-conversation-id",
        "x-ai-toolbox-session-id",
    ] {
        if let Some(value) = header_value_ci(&request.headers, header_name)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Some(value.to_string());
        }
    }
    None
}

fn maybe_filter_bailian_openai_chat_sse_stream(
    stream: DebugBodyStream,
    provider: &UpstreamProvider,
) -> DebugBodyStream {
    if provider.target_protocol != AiProtocol::OpenAiChat {
        return stream;
    }
    if ProviderBodyCompat::from_provider_type(
        provider.meta.provider_type.as_deref(),
        provider.target_protocol,
    ) != Some(ProviderBodyCompat::Bailian)
    {
        return stream;
    }
    filter_bailian_openai_chat_sse_stream(stream)
}

fn filter_bailian_openai_chat_sse_stream(stream: DebugBodyStream) -> DebugBodyStream {
    struct State {
        inner: DebugBodyStream,
        filter: BailianChatStreamFilterState,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            filter: BailianChatStreamFilterState::default(),
            pending: VecDeque::new(),
            finished: false,
        },
        |mut state| async move {
            loop {
                if let Some(chunk) = state.pending.pop_front() {
                    return Some((chunk, state));
                }
                if state.finished {
                    return None;
                }
                match state.inner.next().await {
                    Some(Ok(chunk)) => {
                        state
                            .pending
                            .extend(state.filter.push_chunk(&chunk).into_iter().map(Ok));
                    }
                    Some(Err(error)) => return Some((Err(error), state)),
                    None => {
                        state.finished = true;
                        state
                            .pending
                            .extend(state.filter.finish().into_iter().map(Ok));
                    }
                }
            }
        },
    ))
}

fn maybe_filter_xai_openai_chat_sse_stream(
    stream: DebugBodyStream,
    provider: &UpstreamProvider,
) -> DebugBodyStream {
    if provider.target_protocol != AiProtocol::OpenAiChat {
        return stream;
    }
    if ProviderBodyCompat::from_provider_type(
        provider.meta.provider_type.as_deref(),
        provider.target_protocol,
    ) != Some(ProviderBodyCompat::Xai)
    {
        return stream;
    }
    filter_xai_openai_chat_sse_stream(stream)
}

fn filter_xai_openai_chat_sse_stream(stream: DebugBodyStream) -> DebugBodyStream {
    struct State {
        inner: DebugBodyStream,
        filter: XaiChatStreamFilterState,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            filter: XaiChatStreamFilterState::default(),
            pending: VecDeque::new(),
            finished: false,
        },
        |mut state| async move {
            loop {
                if let Some(chunk) = state.pending.pop_front() {
                    return Some((chunk, state));
                }
                if state.finished {
                    return None;
                }
                match state.inner.next().await {
                    Some(Ok(chunk)) => {
                        state
                            .pending
                            .extend(state.filter.push_chunk(&chunk).into_iter().map(Ok));
                    }
                    Some(Err(error)) => return Some((Err(error), state)),
                    None => {
                        state.finished = true;
                        state
                            .pending
                            .extend(state.filter.finish().into_iter().map(Ok));
                    }
                }
            }
        },
    ))
}

#[derive(Debug, Default)]
struct XaiChatStreamFilterState {
    buffer: Vec<u8>,
}

impl XaiChatStreamFilterState {
    fn push_chunk(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            out.extend(self.filter_block(&block));
        }
        out
    }

    fn finish(&mut self) -> Vec<Vec<u8>> {
        if self.buffer.is_empty() {
            return Vec::new();
        }
        let tail = std::mem::take(&mut self.buffer);
        self.filter_block(&tail)
    }

    fn filter_block(&self, block: &[u8]) -> Vec<Vec<u8>> {
        let block_text = String::from_utf8_lossy(block);
        let Some(data) = sse_data_payload(&block_text) else {
            return vec![block.to_vec()];
        };
        if data.trim() == "[DONE]" {
            return vec![block.to_vec()];
        }
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return vec![block.to_vec()];
        };
        if is_xai_empty_chat_delta_chunk(&value) {
            return Vec::new();
        }

        vec![block.to_vec()]
    }
}

fn is_xai_empty_chat_delta_chunk(value: &Value) -> bool {
    if value.get("usage").is_some_and(|usage| !usage.is_null()) {
        return false;
    }
    let Some(choices) = value.get("choices").and_then(Value::as_array) else {
        return false;
    };
    if choices.is_empty() {
        return false;
    }

    choices.iter().all(|choice| {
        if choice
            .get("finish_reason")
            .is_some_and(|finish_reason| !finish_reason.is_null())
        {
            return false;
        }
        choice
            .get("delta")
            .and_then(Value::as_object)
            .is_some_and(|delta| delta.is_empty())
    })
}

#[derive(Debug, Default)]
struct BailianChatStreamFilterState {
    buffer: Vec<u8>,
    saw_tool_calls: bool,
    buffered_text: String,
    last_text_choice: i64,
    last_chunk_base: Option<Value>,
    tool_args: HashMap<(i64, i64), String>,
}

impl BailianChatStreamFilterState {
    fn push_chunk(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some((end, delimiter_len)) = find_sse_block_delimiter(&self.buffer) {
            let block = self.buffer.drain(..end + delimiter_len).collect::<Vec<_>>();
            out.extend(self.filter_block(&block));
        }
        out
    }

    fn finish(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if !self.buffer.is_empty() {
            let tail = std::mem::take(&mut self.buffer);
            out.extend(self.filter_block(&tail));
        }
        if !self.buffered_text.is_empty() {
            if let Some(base) = self.last_chunk_base.as_ref() {
                out.push(sse_data_json(&self.build_text_chunk(base)));
            }
            self.buffered_text.clear();
        }
        out
    }

    fn filter_block(&mut self, block: &[u8]) -> Vec<Vec<u8>> {
        let block_text = String::from_utf8_lossy(block);
        let Some(data) = sse_data_payload(&block_text) else {
            return vec![block.to_vec()];
        };
        if data.trim() == "[DONE]" {
            return vec![block.to_vec()];
        }
        let Ok(mut value) = serde_json::from_str::<Value>(&data) else {
            return vec![block.to_vec()];
        };
        let Some(choices) = value.get_mut("choices").and_then(Value::as_array_mut) else {
            return vec![block.to_vec()];
        };

        for choice in choices.iter_mut() {
            let choice_index = choice.get("index").and_then(Value::as_i64).unwrap_or(0);
            if let Some(tool_calls) = choice
                .get_mut("delta")
                .and_then(Value::as_object_mut)
                .and_then(|delta| delta.get_mut("tool_calls"))
                .and_then(Value::as_array_mut)
            {
                if !tool_calls.is_empty() {
                    self.saw_tool_calls = true;
                    self.filter_tool_calls(choice_index, tool_calls);
                }
            }
        }

        if !self.saw_tool_calls {
            return vec![block.to_vec()];
        }

        let mut has_finish = false;
        for choice in choices.iter_mut() {
            let choice_index = choice.get("index").and_then(Value::as_i64).unwrap_or(0);
            if choice
                .get("finish_reason")
                .is_some_and(|reason| !reason.is_null())
            {
                has_finish = true;
            }
            if let Some(delta) = choice.get_mut("delta").and_then(Value::as_object_mut) {
                let text = extract_bailian_text_delta(delta);
                if !text.is_empty() {
                    self.last_text_choice = choice_index;
                    self.buffered_text.push_str(&text);
                }
            }
        }

        self.last_chunk_base = Some(value.clone());
        if has_finish && !self.buffered_text.is_empty() {
            let text_chunk = self.build_text_chunk(&value);
            self.buffered_text.clear();
            return vec![sse_data_json(&text_chunk), sse_data_json(&value)];
        }

        vec![sse_data_json(&value)]
    }

    fn filter_tool_calls(&mut self, choice_index: i64, tool_calls: &mut [Value]) {
        for (fallback_index, tool_call) in tool_calls.iter_mut().enumerate() {
            let call_index = tool_call
                .get("index")
                .and_then(Value::as_i64)
                .unwrap_or(fallback_index as i64);
            let Some(arguments) = tool_call
                .get_mut("function")
                .and_then(Value::as_object_mut)
                .and_then(|function| function.get_mut("arguments"))
                .and_then(|arguments| arguments.as_str())
                .map(str::to_string)
            else {
                continue;
            };
            if arguments.is_empty() {
                continue;
            }

            let key = (choice_index, call_index);
            let accumulated = self.tool_args.entry(key).or_default();
            if arguments.trim() == "{}" && !accumulated.trim().is_empty() {
                if let Some(function) = tool_call.get_mut("function").and_then(Value::as_object_mut)
                {
                    function.insert("arguments".to_string(), Value::String(String::new()));
                }
                continue;
            }
            accumulated.push_str(&arguments);
        }
    }

    fn build_text_chunk(&self, base: &Value) -> Value {
        let mut chunk = base.clone();
        let text = self.buffered_text.clone();
        chunk["choices"] = json!([{
            "index": self.last_text_choice,
            "delta": {
                "content": text
            }
        }]);
        if let Some(object) = chunk.as_object_mut() {
            object.remove("usage");
        }
        chunk
    }
}

fn find_sse_block_delimiter(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer.windows(4).position(|window| window == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(lf), Some(crlf)) if crlf < lf => Some((crlf, 4)),
        (Some(lf), _) => Some((lf, 2)),
        (None, Some(crlf)) => Some((crlf, 4)),
        (None, None) => None,
    }
}

fn sse_data_payload(block: &str) -> Option<String> {
    let mut lines = Vec::new();
    for line in block.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        lines.push(data.trim_start().to_string());
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn sse_data_json(value: &Value) -> Vec<u8> {
    format!("data: {}\n\n", value).into_bytes()
}

/// Best-effort extraction of the upstream failure envelope's `(type, message)`
/// from a captured response-body snapshot.
///
/// The snapshot may be a plain JSON envelope (`{"error":{"message":"...","type":"..."}}`)
/// or an SSE stream carrying such an envelope on a `data:` line (possibly with an
/// `event: error` line). Many upstreams wrap the human-readable message as a
/// stringified JSON value inside `error.message` (e.g.
/// `data: {"error":{"message":"{\"message\":\"Too many requests...\"}","type":"invalidrequesterror"}}`),
/// so the inner `message` is unwrapped when it parses.
///
/// When the snapshot is an SSE stream, every block's payload is scanned (mirroring
/// `gateway_body_reports_error`) so a late error envelope is still surfaced even
/// when earlier blocks carried normal content.
///
/// Returns `None` only when no envelope is found; never panicks on malformed input.
fn extract_upstream_error_detail(body: &[u8]) -> Option<(String, String)> {
    // Plain JSON envelope (non-SSE 2xx body or a single self-contained chunk).
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        if let Some(detail) = extract_error_detail_from_value(&value) {
            return Some(detail);
        }
    }
    let text = String::from_utf8_lossy(body);
    // Walk every SSE block and surface the first payload that carries an `error`.
    let mut rest = text.as_ref();
    while let Some((index, delimiter_len)) = find_sse_block_delimiter(rest.as_bytes()) {
        let block = &rest[..index + delimiter_len];
        if let Some(detail) = sse_block_error_detail(block) {
            return Some(detail);
        }
        rest = &rest[index + delimiter_len..];
    }
    if !rest.trim().is_empty() {
        if let Some(detail) = sse_block_error_detail(rest) {
            return Some(detail);
        }
    }
    // Fall back to scanning line-by-line for a `data:` line that parses as JSON,
    // covering delimiterless single-block snapshots.
    for line in text.lines() {
        let payload = line
            .trim()
            .strip_prefix("data:")
            .map(str::trim)
            .unwrap_or_else(|| line.trim());
        if let Ok(value) = serde_json::from_str::<Value>(payload) {
            if let Some(detail) = extract_error_detail_from_value(&value) {
                return Some(detail);
            }
        }
    }
    None
}

/// Extract `(type, message)` from a single SSE block's `data:` payload.
fn sse_block_error_detail(block: &str) -> Option<(String, String)> {
    let payload = sse_data_payload(block)?;
    let value = serde_json::from_str::<Value>(payload.trim()).ok()?;
    extract_error_detail_from_value(&value)
}

/// Pull `(type, message)` out of a parsed envelope value, unwrapping a
/// stringified-JSON `error.message` when present.
fn extract_error_detail_from_value(value: &Value) -> Option<(String, String)> {
    let error = value.get("error").filter(|error| !error.is_null())?;
    let raw_type = error
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let raw_message = error
        .get("message")
        .and_then(|message| message.as_str())
        .unwrap_or("");
    // Some upstreams wrap the human-readable text as a stringified JSON object
    // inside `error.message` (e.g. `"{\"message\":\"Too many requests...\"}"`).
    // Unwrap it when it parses so the surfaced text is the real reason.
    if let Ok(inner) = serde_json::from_str::<Value>(raw_message) {
        let inner_type = inner
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or(&raw_type)
            .to_string();
        let inner_message = inner
            .get("message")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or(raw_message);
        if !inner_message.is_empty() {
            return Some((inner_type, inner_message.to_string()));
        }
    }
    let message = raw_message.trim();
    (!message.is_empty()).then(|| (raw_type, message.to_string()))
}

fn extract_bailian_text_delta(delta: &mut serde_json::Map<String, Value>) -> String {
    let mut text = String::new();
    if let Some(content) = delta.remove("content") {
        match content {
            Value::String(value) => text.push_str(&value),
            Value::Array(parts) => {
                let mut kept = Vec::new();
                for part in parts {
                    if part.get("type").and_then(Value::as_str) == Some("text") {
                        if let Some(part_text) = part.get("text").and_then(Value::as_str) {
                            text.push_str(part_text);
                        }
                    } else {
                        kept.push(part);
                    }
                }
                if !kept.is_empty() {
                    delta.insert("content".to_string(), Value::Array(kept));
                }
            }
            other => {
                delta.insert("content".to_string(), other);
            }
        }
    }
    text
}

fn record_side_store_response(
    context: Option<&GatewayRuntimeContext>,
    provider: &UpstreamProvider,
    request: &DebugHttpRequest,
    upstream_body: &[u8],
    upstream_response_body: &[u8],
    target_response_body: &[u8],
    final_body: &[u8],
    response_conversion_route: Option<ConversionRoute>,
) {
    let Some(context) = context else {
        return;
    };
    if provider.target_protocol == AiProtocol::GeminiNative {
        if let Ok(request_value) = serde_json::from_slice::<Value>(upstream_body) {
            if let Some(key) = gemini_shadow_session_key(provider, request, &request_value) {
                let response_value = serde_json::from_slice::<Value>(upstream_response_body)
                    .or_else(|_| serde_json::from_slice::<Value>(target_response_body));
                if let Ok(response_value) = response_value {
                    context
                        .side_stores
                        .record_gemini_response(key, &response_value);
                }
            }
        }
    }
    if response_conversion_route.is_some_and(|route| route.target == AiProtocol::OpenAiResponses) {
        if let Ok(response_value) = serde_json::from_slice::<Value>(final_body) {
            let session_scope = codex_history_session_scope(request);
            context
                .side_stores
                .record_codex_response_scoped(session_scope.as_deref(), &response_value);
        }
    }
}

fn buffered_gateway_response(
    status_code: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    provider: &UpstreamProvider,
    route: &GatewayRoute,
    upstream_body_snapshot: Vec<u8>,
    upstream_response_body: Option<Vec<u8>>,
    upstream_url: String,
    compaction_mode: Option<String>,
    observations: super::observations::RequestObservations,
    captured_request: CapturedUpstreamRequest,
) -> DebugHttpResponse {
    let token_usage = from_response_body_with_provider_type(
        provider.cli_key,
        provider.meta.provider_type.as_deref(),
        &body,
    );
    // Prefer the pre-conversion upstream body for the tier echo: the callers
    // that converted the body already pass the original in
    // `upstream_response_body`, and the converted client body may be in a
    // dialect the tier reader cannot parse.
    let served_tier = upstream_response_body
        .as_deref()
        .or(Some(body.as_slice()))
        .and_then(served_service_tier)
        .map(ToString::to_string);
    let upstream_response_body_bytes = upstream_response_body
        .as_ref()
        .map(|body| body.len() as u64)
        .unwrap_or(0);
    DebugHttpResponse {
        privacy: None,
        status_code,
        status_text,
        headers,
        response_body_bytes: body.len() as u64,
        body,
        body_stream: None,
        token_usage,
        first_token_ms: None,
        is_streaming: false,
        cli_key: Some(provider.cli_key),
        route_name: route.route_name.to_string(),
        provider_id: Some(provider.id.clone()),
        provider_name: Some(provider.name.clone()),
        provider_type: provider.meta.provider_type.clone(),
        cost_multiplier: Some(provider.meta.cost_multiplier.clone()),
        pricing_model_source: Some(provider.meta.pricing_model_source.clone()),
        requested_model: None,
        upstream_model_id: None,
        aux_task: None,
        aux_route_source: None,
        auxiliary: None,
        served_service_tier: served_tier,
        compaction_mode,
        fast_cost_multiplier: provider.meta.fast_cost_multiplier.clone(),
        ultrafast_cost_multiplier: provider.meta.ultrafast_cost_multiplier.clone(),
        upstream_request_body: Some(upstream_body_snapshot),
        upstream_request_headers: captured_request.request_headers.clone(),
        plugin_request_body: captured_request.plugin_body.clone(),
        plugin_request_body_bytes: captured_request.plugin_body_bytes,
        plugin_request_body_truncated: captured_request.plugin_body_truncated,
        middleware_state: None,
        target_protocol: Some(provider.target_protocol),
        upstream_response_body,
        upstream_response_body_bytes,
        upstream_response_body_stream_snapshot: None,
        upstream_status_code: None,
        upstream_url: Some(upstream_url),
        error_category: None,
        attempt_count: 1,
        provider_attempt_count: 1,
        provider_attempts: Vec::new(),
        failover: false,
        source_protocol: source_protocol_from_route(route),
        stream_outcome: GatewayStreamOutcome::NotStreaming,
        observations,
        note: format!(
            "forwarded to provider id={} name={}",
            provider.id, provider.name
        ),
    }
}

fn streaming_first_chunk_failure_response(
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    requested_model: &str,
    upstream_model_id: &str,
    mut response: DebugHttpResponse,
    error: GatewayForwardError,
    category: &str,
    attempt_count: u32,
    provider_attempt_count: u32,
    failover: bool,
) -> DebugHttpResponse {
    // Prefer the probe-captured envelope, then any snapshot already on the response.
    let captured_upstream_body = error.upstream_response_body.clone().or_else(|| {
        response
            .upstream_response_body_snapshot()
            .map(|(body, _)| body)
    });
    // Surface the upstream's own failure reason (error.message / error.type) when the
    // snapshot carries an envelope; otherwise keep the generic probe message. This does
    // not affect probing, retry, or failover — those are driven by `GatewayFailureKind`.
    let surfaced_message = captured_upstream_body
        .as_deref()
        .and_then(extract_upstream_error_detail)
        .map(|(error_type, error_message)| {
            if error_type.is_empty() {
                format!("Upstream streaming error: {error_message}")
            } else {
                format!("Upstream streaming error ({error_type}): {error_message}")
            }
        })
        .unwrap_or_else(|| error.message.clone());

    let mut failure_response = json_response(
        502,
        "Bad Gateway",
        json!({
            "error": "upstream_stream_first_chunk_failed",
            "message": surfaced_message,
        }),
        route.route_name,
        response.upstream_url.clone(),
        "upstream streaming failed before first chunk",
    );
    failure_response.cli_key = Some(route.cli_key);
    failure_response.provider_id = Some(provider.id.clone());
    failure_response.provider_name = Some(provider.name.clone());
    failure_response.provider_type = provider.meta.provider_type.clone();
    failure_response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
    failure_response.pricing_model_source = Some(provider.meta.pricing_model_source.clone());
    failure_response.requested_model = Some(requested_model.to_string());
    failure_response.upstream_model_id = Some(upstream_model_id.to_string());
    failure_response.target_protocol = response.target_protocol;
    failure_response.upstream_request_body = response
        .upstream_request_body
        .take()
        .or(error.upstream_request_body);
    // The gateway rewrites the upstream's real status into a synthetic 502; record
    // the original code so request detail can still surface it.
    failure_response.upstream_status_code = Some(response.status_code);
    if let Some(body) = error.upstream_response_body {
        let body_bytes = if error.upstream_response_body_bytes > 0 {
            error.upstream_response_body_bytes
        } else {
            body.len() as u64
        };
        failure_response.upstream_response_body = Some(body);
        failure_response.upstream_response_body_bytes = body_bytes;
    } else if let Some((body, body_bytes)) = response.upstream_response_body_snapshot() {
        failure_response.upstream_response_body = Some(body);
        failure_response.upstream_response_body_bytes = body_bytes;
    }
    failure_response.error_category = Some(category.to_string());
    failure_response.attempt_count = attempt_count;
    failure_response.provider_attempt_count = provider_attempt_count;
    failure_response.failover = failover;
    failure_response.observations = response.observations;
    // A failed request is exactly where a user wants to see which auxiliary
    // task it was and which route was chosen; carry the markers over like the
    // empty-success builder below does.
    failure_response.aux_task = response.aux_task;
    failure_response.aux_route_source = response.aux_route_source;
    failure_response.auxiliary = response.auxiliary;
    failure_response
}

fn empty_success_failure_response(
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    requested_model: &str,
    upstream_model_id: &str,
    mut response: DebugHttpResponse,
    attempt_count: u32,
    provider_attempt_count: u32,
    failover: bool,
) -> DebugHttpResponse {
    let mut failure_response = json_response(
        502,
        "Bad Gateway",
        json!({
            "error": "upstream_empty_response",
            "message": "Upstream returned a successful response without meaningful content.",
        }),
        route.route_name,
        response.upstream_url.clone(),
        "upstream returned an empty successful response",
    );
    failure_response.cli_key = Some(route.cli_key);
    failure_response.provider_id = Some(provider.id.clone());
    failure_response.provider_name = Some(provider.name.clone());
    failure_response.provider_type = provider.meta.provider_type.clone();
    failure_response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
    failure_response.pricing_model_source = Some(provider.meta.pricing_model_source.clone());
    failure_response.requested_model = Some(requested_model.to_string());
    failure_response.upstream_model_id = Some(upstream_model_id.to_string());
    failure_response.target_protocol = response.target_protocol;
    failure_response.upstream_request_body = response.upstream_request_body.take();
    // The gateway rewrites the upstream's real status into a synthetic 502; record
    // the original code so request detail can still surface it.
    failure_response.upstream_status_code = Some(response.status_code);
    if let Some((body, body_bytes)) = response.upstream_response_body_snapshot() {
        failure_response.upstream_response_body = Some(body);
        failure_response.upstream_response_body_bytes = body_bytes;
    }
    failure_response.attempt_count = attempt_count;
    failure_response.provider_attempt_count = provider_attempt_count;
    failure_response.failover = failover;
    // The request-side markers were already collected before the failure, and a
    // failed request is exactly where a user wants to see what was rewritten.
    failure_response.observations = response.observations;
    failure_response.aux_task = response.aux_task;
    failure_response.aux_route_source = response.aux_route_source;
    failure_response.auxiliary = response.auxiliary;
    failure_response
}

fn local_request_schema_failure_response(
    route: &GatewayRoute,
    provider: &UpstreamProvider,
    requested_model: &str,
    upstream_model_id: &str,
    error: GatewayForwardError,
    attempt_count: u32,
    provider_attempt_count: u32,
    failover: bool,
) -> DebugHttpResponse {
    let message = error.message.clone();
    let body = if message.starts_with("privacy_") {
        privacy_error_value(route, 400, "privacy_request_blocked", &message)
    } else {
        CodexResponsesCompactCompat::new(route, provider)
            .request_schema_error_value(&message)
            .unwrap_or_else(|| {
                json!({
                    "error": "gateway_request_schema_rejected",
                    "message": message,
                })
            })
    };
    let mut response = json_response(
        400,
        "Bad Request",
        body,
        route.route_name,
        None,
        "gateway rejected request before upstream forwarding",
    );
    append_compact_compat_header(
        &mut response.headers,
        CodexResponsesCompactCompat::new(route, provider),
    );
    response.cli_key = Some(route.cli_key);
    response.provider_id = Some(provider.id.clone());
    response.provider_name = Some(provider.name.clone());
    response.provider_type = provider.meta.provider_type.clone();
    response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
    response.pricing_model_source = Some(provider.meta.pricing_model_source.clone());
    response.requested_model = Some(requested_model.to_string());
    response.upstream_model_id = Some(upstream_model_id.to_string());
    response.upstream_request_body = error.upstream_request_body;
    response.target_protocol = Some(provider.target_protocol);
    response.upstream_response_body = error.upstream_response_body;
    response.upstream_response_body_bytes = error.upstream_response_body_bytes;
    response.error_category = Some(
        if message.starts_with("privacy_") {
            "privacy_request_blocked"
        } else {
            "request_schema"
        }
        .to_string(),
    );
    response.attempt_count = attempt_count;
    response.provider_attempt_count = provider_attempt_count;
    response.failover = failover;
    response
}

fn provider_attempt_log(response: &DebugHttpResponse) -> GatewayProviderAttempt {
    GatewayProviderAttempt {
        provider_id: response.provider_id.clone(),
        provider_name: response.provider_name.clone(),
        upstream_model_id: response.upstream_model_id.clone(),
        status_code: Some(response.status_code),
        success: (200..400).contains(&response.status_code) && response.error_category.is_none(),
        error_category: response.error_category.clone(),
        error_message: response
            .error_category
            .as_ref()
            .map(|_| response.note.clone())
            .filter(|message| !message.trim().is_empty()),
        attempt_count: response.provider_attempt_count.max(1),
        total_attempt_count: response.attempt_count.max(1),
    }
}

fn should_stream_response(
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    headers: &HeaderMap,
    status_code: u16,
) -> bool {
    if !(200..400).contains(&status_code) {
        return false;
    }
    if response_is_sse(headers) {
        return true;
    }
    !response_has_content_type(headers)
        && (request_declares_streaming(request) || route_declares_streaming(route))
}

fn response_is_sse(headers: &HeaderMap) -> bool {
    response_content_type_contains(headers, "text/event-stream")
}

fn response_is_ndjson(headers: &HeaderMap) -> bool {
    response_content_type_contains(headers, "application/x-ndjson")
        || response_content_type_contains(headers, "application/x-json-stream")
}

fn response_has_content_type(headers: &HeaderMap) -> bool {
    headers.get(CONTENT_TYPE).is_some()
}

fn response_content_type_contains(headers: &HeaderMap, needle: &str) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains(needle))
}

fn request_declares_streaming(request: &DebugHttpRequest) -> bool {
    serde_json::from_slice::<Value>(&request.body)
        .ok()
        .and_then(|value| value.get("stream").and_then(Value::as_bool))
        .unwrap_or(false)
}

fn route_declares_streaming(route: &GatewayRoute) -> bool {
    (route.cli_key == GatewayCliKey::Gemini || route.cli_key == GatewayCliKey::Antigravity)
        && (route.forwarded_path.contains(":streamGenerateContent")
            || route
                .query
                .as_deref()
                .is_some_and(|query| query.contains("alt=sse")))
}

fn route_is_openai_responses_compact(route: &GatewayRoute) -> bool {
    super::compat::codex_responses_compact::is_codex_responses_compact_route(route)
}

fn should_attempt_thinking_budget_rectifier(
    enabled: bool,
    target_protocol: AiProtocol,
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    headers: &HeaderMap,
    status_code: u16,
) -> bool {
    enabled
        && target_protocol == AiProtocol::AnthropicMessages
        && !should_stream_response(request, route, headers, status_code)
        && (400..500).contains(&status_code)
}

fn should_attempt_responses_encrypted_content_rectifier(
    enabled: bool,
    target_protocol: AiProtocol,
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    headers: &HeaderMap,
    status_code: u16,
) -> bool {
    enabled
        && target_protocol == AiProtocol::OpenAiResponses
        && !route_is_openai_responses_compact(route)
        && !should_stream_response(request, route, headers, status_code)
        && (400..500).contains(&status_code)
}

/// Renders a sealed compaction item as the SSE lifecycle a streaming client waits on.
///
/// The summary has to be complete before anything can be emitted, so the item is
/// built first and only then unwrapped into events. A client that did not ask for
/// a stream keeps the JSON item instead of a `text/event-stream` body it cannot
/// parse. Both response paths end here: whether the upstream answer arrived as
/// SSE or as one JSON body says nothing about how the client asked to receive it.
///
/// Only a 2xx body was rewritten into an item, so only a 2xx body can be
/// rendered: an error envelope is passed through for the client to read.
fn render_aux_sse_if_streaming(
    request: &DebugHttpRequest,
    body: Vec<u8>,
    upstream_body: &[u8],
    status_code: u16,
    response_headers: &mut Vec<(String, String)>,
) -> Result<(Vec<u8>, Option<DebugBodyStream>, bool), GatewayForwardError> {
    if !(200..400).contains(&status_code) || !request_declares_streaming(request) {
        return Ok((body, None, false));
    }
    let stream = build_aux_sse(&body, upstream_body).map_err(|error| GatewayForwardError {
        message: error.message().to_string(),
        kind: GatewayFailureKind::EmptyResponse,
        upstream_request_body: None,
        upstream_response_body: Some(upstream_body.to_vec()),
        upstream_response_body_bytes: upstream_body.len() as u64,
    })?;
    set_response_content_type(response_headers, "text/event-stream");
    let bytes = stream.into_bytes();
    let stream = futures_util::stream::once(async move { Ok(bytes) });
    Ok((Vec::new(), Some(Box::pin(stream) as DebugBodyStream), true))
}

fn render_compaction_sse_if_streaming(
    request: &DebugHttpRequest,
    body: Vec<u8>,
    remote_compaction: RemoteCompactionCompat,
    status_code: u16,
    response_headers: &mut Vec<(String, String)>,
) -> (Vec<u8>, Option<DebugBodyStream>, bool) {
    let stream = if remote_compaction.is_compaction_turn()
        && (200..400).contains(&status_code)
        && request_declares_streaming(request)
    {
        serde_json::from_slice::<Value>(&body)
            .ok()
            .map(|response| codex_remote_compaction::build_compaction_sse(&response))
            .filter(|stream| !stream.is_empty())
    } else {
        None
    };
    match stream {
        Some(stream) => {
            set_response_content_type(response_headers, "text/event-stream");
            let bytes = stream.into_bytes();
            let stream = futures_util::stream::once(async move { Ok(bytes) });
            (Vec::new(), Some(Box::pin(stream) as DebugBodyStream), true)
        }
        None => (body, None, false),
    }
}

/// Turns an upstream summarization reply into the `compaction` item Codex installs.
///
/// `converted_body` is already in the client-facing Responses shape (the normal
/// conversion ran first), so the summary is read from it, while `upstream_body`
/// supplies usage in whichever protocol the provider actually speaks.
fn build_remote_compaction_response_body(
    converted_body: &[u8],
    upstream_body: &[u8],
) -> Result<Vec<u8>, String> {
    let converted: Value = serde_json::from_slice(converted_body)
        .map_err(|error| format!("Failed to parse compaction response: {error}"))?;
    let upstream: Value = serde_json::from_slice(upstream_body).unwrap_or(Value::Null);

    let summary = codex_remote_compaction::extract_summary_text(&converted).map_err(|error| {
        use codex_remote_compaction::CompactionSummaryError;
        match error {
            CompactionSummaryError::Truncated => {
                "Upstream truncated the compaction summary".to_string()
            }
            CompactionSummaryError::Empty => {
                "Upstream returned an empty compaction summary".to_string()
            }
            // Reachable on a 2xx whose own status says the turn failed: the
            // forced-stream aggregator hands an upstream `response.failed` back
            // as a body, by which time the 200 headers are already out.
            CompactionSummaryError::Failed => "Upstream failed the compaction turn".to_string(),
        }
    })?;

    // Every target protocol's response carries its model, and the converted
    // body is always in the Responses shape by the time it gets here.
    let model = converted
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default();

    let item = codex_remote_compaction::build_compaction_item(&summary, model)
        .ok_or_else(|| "Failed to seal the compaction summary".to_string())?;
    let response = codex_remote_compaction::build_compaction_response(&item, model, &upstream);

    serde_json::to_vec(&response)
        .map_err(|error| format!("Failed to serialize compaction response: {error}"))
}

/// Whether a native remote-compaction v2 attempt is still worth making for this
/// provider, i.e. this exact configuration has not already refused one.
///
/// The memory behind this is volatile and keyed by configuration, so a chain
/// that starts implementing v2 — or an operator who fixes it — is re-probed
/// after a restart or any change to the provider's identity.
pub(super) fn should_attempt_native_remote_compaction(
    context: &GatewayRuntimeContext,
    provider: &UpstreamProvider,
) -> bool {
    !context
        .side_stores
        .has_native_compaction_rejection(provider_config_identity(provider))
}

fn should_filter_known_invalid_responses_ciphers(
    enabled: bool,
    target_protocol: AiProtocol,
    compact_compat: CodexResponsesCompactCompat,
) -> bool {
    enabled && target_protocol == AiProtocol::OpenAiResponses && !compact_compat.is_compact()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResponsesEncryptedContentError {
    message: Option<String>,
    /// True when the upstream rejected foreign item IDs (Azure resource mismatch,
    /// MiniMax/OpenAI `invalid_id_prefix`, or input-scoped `array_above_max_length`)
    /// so the retry should also strip non-`item_reference` top-level `id` fields.
    strip_item_ids: bool,
    /// True only when the error indicates rejected encrypted reasoning/cipher
    /// state that should be cached in `InvalidResponsesCipherStore`.
    should_cache_cipher: bool,
}

fn detect_responses_encrypted_content_error(
    status_code: u16,
    body: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    if !(400..500).contains(&status_code) {
        return None;
    }
    detect_responses_opaque_state_error_body(body)
}

fn detect_responses_opaque_state_error_body(body: &[u8]) -> Option<ResponsesEncryptedContentError> {
    let parsed_body = serde_json::from_slice::<Value>(body).ok();
    let message = parsed_body
        .as_ref()
        .and_then(extract_error_message_from_value)
        .or_else(|| extract_error_message_from_body(body));
    let error_code = parsed_body
        .as_ref()
        .and_then(|value| string_at_error_or_top_level(value, "code"));
    let error_param = parsed_body
        .as_ref()
        .and_then(|value| string_at_error_or_top_level(value, "param"));
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("invalid_encrypted_content")) {
        return Some(ResponsesEncryptedContentError {
            message,
            strip_item_ids: false,
            should_cache_cipher: true,
        });
    }
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("invalid_id_prefix")) {
        return Some(ResponsesEncryptedContentError {
            message,
            strip_item_ids: true,
            should_cache_cipher: false,
        });
    }
    if error_code.is_some_and(|code| code.eq_ignore_ascii_case("array_above_max_length")) {
        let targets_input = error_param
            .is_some_and(|param| param.to_ascii_lowercase().contains("input"))
            || message.as_deref().is_some_and(|msg| {
                let lower = msg.to_ascii_lowercase();
                lower.contains("input") || lower.contains("encrypted")
            });
        if targets_input {
            return Some(ResponsesEncryptedContentError {
                message,
                strip_item_ids: true,
                should_cache_cipher: false,
            });
        }
    }
    if error_param.is_some_and(|param| param.eq_ignore_ascii_case("encrypted_content")) {
        return Some(ResponsesEncryptedContentError {
            message,
            strip_item_ids: false,
            should_cache_cipher: true,
        });
    }

    let message = message?;
    let lower = message.to_ascii_lowercase();
    if lower.contains("different azure openai resource") {
        return Some(ResponsesEncryptedContentError {
            message: Some(message),
            strip_item_ids: true,
            should_cache_cipher: true,
        });
    }
    if lower.contains("expected an id that begins with") {
        return Some(ResponsesEncryptedContentError {
            message: Some(message),
            strip_item_ids: true,
            should_cache_cipher: false,
        });
    }
    let mentions_encrypted_content = lower.contains("encrypted content")
        || lower.contains("encrypted_content")
        || lower.contains("encrypted function output content");
    let verification_failed = lower.contains("could not be verified");
    let decryption_failed = lower.contains("could not be decrypted")
        || lower.contains("could not be decrypted or parsed");

    (mentions_encrypted_content && (verification_failed || decryption_failed)).then_some(
        ResponsesEncryptedContentError {
            message: Some(message),
            strip_item_ids: false,
            should_cache_cipher: true,
        },
    )
}

fn detect_responses_opaque_state_error_in_sse(
    sse_bytes: &[u8],
) -> Option<ResponsesEncryptedContentError> {
    let text = std::str::from_utf8(sse_bytes).ok()?;
    let check_payload = |raw: &str| -> Option<ResponsesEncryptedContentError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return None;
        }
        let value = serde_json::from_str::<Value>(trimmed).ok()?;
        let candidate = value
            .pointer("/response/error")
            .filter(|v| !v.is_null())
            .or_else(|| value.get("error").filter(|v| !v.is_null()))
            .unwrap_or(&value);
        let bytes = serde_json::to_vec(candidate).ok()?;
        detect_responses_opaque_state_error_body(&bytes)
    };

    let mut remaining = text.to_string();
    let mut saw_block = false;
    while let Some(block) =
        crate::coding::proxy_gateway::transformer::take_sse_block(&mut remaining)
    {
        saw_block = true;
        let data_lines: Vec<&str> = block
            .lines()
            .filter_map(|line| strip_sse_field(line.trim(), "data"))
            .collect();
        if !data_lines.is_empty() {
            if let Some(found) = check_payload(&data_lines.join("\n")) {
                return Some(found);
            }
        }
    }
    if !remaining.trim().is_empty() {
        let data_lines: Vec<&str> = remaining
            .lines()
            .filter_map(|line| strip_sse_field(line.trim(), "data"))
            .collect();
        if !data_lines.is_empty() {
            if let Some(found) = check_payload(&data_lines.join("\n")) {
                return Some(found);
            }
        }
        if !saw_block {
            let mut found = None;
            for_each_flattened_sse_field(&remaining, |_event_name, data| {
                if let Some(err) = check_payload(data) {
                    found = Some(err);
                    return true;
                }
                false
            });
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

fn string_at_error_or_top_level<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value
        .get("error")
        .and_then(|error| error.get(field))
        .or_else(|| value.get(field))
        .and_then(Value::as_str)
}

#[cfg(test)]
fn should_rectify_responses_encrypted_content(status_code: u16, body: &[u8]) -> bool {
    detect_responses_encrypted_content_error(status_code, body).is_some()
}

fn build_responses_encrypted_content_rectified_body(
    body: &[u8],
    strip_item_ids: bool,
) -> Result<Option<Vec<u8>>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let mut changed = false;
    if strip_item_ids {
        if let Some(obj) = value.as_object_mut() {
            changed |= obj.remove("previous_response_id").is_some();
        }
    }
    if let Some(input) = value.get_mut("input").and_then(Value::as_array_mut) {
        let original_len = input.len();
        input.retain(|item| {
            let is_reasoning = item.get("type").and_then(Value::as_str) == Some("reasoning");
            let has_encrypted_content = item
                .get("encrypted_content")
                .and_then(Value::as_str)
                .is_some_and(|encrypted_content| !encrypted_content.trim().is_empty());
            !(is_reasoning && has_encrypted_content)
        });
        changed |= input.len() != original_len;

        for item in input.iter_mut() {
            let Some(item_obj) = item.as_object_mut() else {
                continue;
            };
            let item_type = item_obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_compaction = item_type == "compaction";
            let is_item_reference = item_type == "item_reference";
            let has_non_empty_encrypted_content = item_obj
                .get("encrypted_content")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !is_compaction && has_non_empty_encrypted_content {
                changed |= item_obj.remove("encrypted_content").is_some();
            }
            changed |= item_obj.remove("encrypted_function_args").is_some();
            if strip_item_ids && !is_item_reference {
                // Keep `call_id` intact so function_call / function_call_output pairing survives.
                changed |= item_obj.remove("id").is_some();
            }
        }
    }
    if !changed {
        return Ok(None);
    }

    serde_json::to_vec(&value)
        .map(Some)
        .map_err(|error| GatewayForwardError {
            message: format!(
                "Failed to serialize Responses encrypted-content rectified body: {error}"
            ),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })
}

fn strip_known_invalid_responses_ciphers(
    context: &GatewayRuntimeContext,
    provider: &UpstreamProvider,
    body: &mut Vec<u8>,
) -> Result<usize, GatewayForwardError> {
    let provider_config_identity = provider_config_identity(provider);
    if !context
        .side_stores
        .has_known_invalid_responses_ciphers(provider_config_identity)
    {
        return Ok(0);
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(0);
    };
    let removed = context
        .side_stores
        .strip_known_invalid_responses_ciphers(provider_config_identity, &mut value);
    if removed == 0 {
        return Ok(0);
    }
    *body = serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!(
            "Failed to serialize Responses body after filtering known invalid encrypted content: {error}"
        ),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })?;
    Ok(removed)
}

/// Identifies "the same upstream, as the user has configured it".
///
/// Every volatile side-store memory that must be invalidated by a configuration
/// change keys on this: rewriting the base URL, rotating the API key, switching
/// the profile or the provider id all produce a different digest, so a stale
/// conclusion cannot outlive the configuration that produced it.
pub(super) fn provider_config_identity(provider: &UpstreamProvider) -> [u8; 32] {
    fn update_component(hasher: &mut Sha256, value: &str) {
        hasher.update(value.len().to_le_bytes());
        hasher.update(value.as_bytes());
    }

    let mut hasher = Sha256::new();
    update_component(&mut hasher, provider.cli_key.as_str());
    update_component(&mut hasher, &provider.id);
    update_component(&mut hasher, &provider.base_url);
    update_component(&mut hasher, provider.target_protocol.as_str());
    update_component(
        &mut hasher,
        if provider.is_full_url {
            "full_url"
        } else {
            "base_url"
        },
    );
    update_component(
        &mut hasher,
        provider.meta.provider_type.as_deref().unwrap_or_default(),
    );
    update_component(
        &mut hasher,
        provider.meta.api_format.as_deref().unwrap_or_default(),
    );
    if let Some(profile) = provider.meta.gateway_profile.as_ref() {
        update_component(&mut hasher, profile.tool.as_deref().unwrap_or_default());
        update_component(&mut hasher, &profile.profile_id);
        update_component(&mut hasher, &profile.endpoint_id);
    }
    update_component(&mut hasher, &provider.api_key);
    hasher.finalize().into()
}

fn should_rectify_thinking_signature(status_code: u16, body: &[u8]) -> bool {
    if !(400..500).contains(&status_code) {
        return false;
    }
    let Some(message) = extract_error_message_from_body(body) else {
        return false;
    };
    let lower = message.to_ascii_lowercase();

    if lower.contains("invalid")
        && lower.contains("signature")
        && lower.contains("thinking")
        && lower.contains("block")
    {
        return true;
    }
    if lower.contains("thought signature")
        && (lower.contains("not valid") || lower.contains("invalid"))
    {
        return true;
    }
    if lower.contains("must start with a thinking block") {
        return true;
    }
    if lower.contains("expected")
        && (lower.contains("thinking") || lower.contains("redacted_thinking"))
        && lower.contains("found")
        && lower.contains("tool_use")
    {
        return true;
    }
    if lower.contains("signature") && lower.contains("field required") {
        return true;
    }
    if lower.contains("signature") && lower.contains("extra inputs are not permitted") {
        return true;
    }
    if (lower.contains("thinking") || lower.contains("redacted_thinking"))
        && lower.contains("cannot be modified")
    {
        return true;
    }
    lower.contains("非法请求")
        || lower.contains("illegal request")
        || lower.contains("invalid request")
}

fn should_attempt_unsupported_media_rectifier(status_code: u16) -> bool {
    matches!(status_code, 400 | 415 | 422 | 501)
}

fn should_rectify_unsupported_media(status_code: u16, body: &[u8]) -> bool {
    if !should_attempt_unsupported_media_rectifier(status_code) {
        return false;
    }
    let Some(message) = extract_error_message_from_body(body) else {
        return false;
    };
    let lower = message.to_ascii_lowercase();

    // Self-evident text-only rejections assert modality limits without mentioning
    // image/media. Domestic gateways often omit the third-person "s"
    // (e.g. Volcano "Model only support text input", issue #5025 / cc-switch 52534618).
    // Keep "text only"/"text-only" as self-evident too so short messages like
    // "model is text-only" still trigger reactive strip without an image word.
    const TEXT_ONLY_SELF_EVIDENT_HINTS: &[&str] = &[
        "only support text",
        "only supports text",
        "text only",
        "text-only",
    ];
    if TEXT_ONLY_SELF_EVIDENT_HINTS
        .iter()
        .any(|hint| lower.contains(hint))
        || (lower.contains("content.type 参数非法") && lower.contains("取值范围 ['text']"))
    {
        return true;
    }

    let mentions_media = [
        "image",
        "vision",
        "multimodal",
        "multi-modal",
        "modality",
        "modalities",
        "media",
        "attachment",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    if !mentions_media {
        return false;
    }

    [
        "unsupported",
        "not supported",
        "does not support",
        "doesn't support",
        "do not support",
        "don't support",
        "text only",
        "text-only",
        "invalid content type",
        "invalid message content",
        "unknown variant",
        "unknown content type",
        "unrecognized content type",
        "cannot process",
        "cannot handle",
        "can't process",
        "can't handle",
        "unable to process",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn build_unsupported_media_rectified_body(
    body: &[u8],
) -> Result<Option<Vec<u8>>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    let mut changed = replace_unsupported_image_parts(&mut value);
    changed |= strip_non_image_media_parts(&mut value);
    if !changed {
        return Ok(None);
    }
    serde_json::to_vec(&value)
        .map(Some)
        .map_err(|error| GatewayForwardError {
            message: format!("Failed to serialize unsupported media rectified body: {error}"),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })
}

const UNSUPPORTED_NON_IMAGE_MEDIA_MARKER: &str = "[Unsupported Media]";

fn is_non_image_media_block_type(block_type: Option<&str>) -> bool {
    matches!(
        block_type,
        Some("file" | "input_file" | "input_audio" | "document")
    )
}

fn value_contains_non_image_media_parts(value: &Value) -> bool {
    let in_messages = value
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                matches!(
                    message.get("role").and_then(Value::as_str),
                    Some("user" | "assistant")
                ) && message
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts.iter().any(|part| {
                            is_non_image_media_block_type(part.get("type").and_then(Value::as_str))
                        })
                    })
            })
        });
    let in_input = value
        .get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                matches!(
                    item.get("role").and_then(Value::as_str),
                    Some("user" | "assistant")
                ) && item
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts.iter().any(|part| {
                            is_non_image_media_block_type(part.get("type").and_then(Value::as_str))
                        })
                    })
            })
        });
    in_messages || in_input
}

/// Replace `file`/`input_file`/`input_audio`/`document` content blocks in
/// user/assistant messages with `[Unsupported Media]` text markers (cc-switch 4a0baf69).
fn strip_non_image_media_parts(value: &mut Value) -> bool {
    let mut changed = false;
    if let Some(messages) = value.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages {
            if !matches!(
                message.get("role").and_then(Value::as_str),
                Some("user" | "assistant")
            ) {
                continue;
            }
            if let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) {
                for part in parts {
                    if is_non_image_media_block_type(part.get("type").and_then(Value::as_str)) {
                        let mut replacement = json!({
                            "type": "text",
                            "text": UNSUPPORTED_NON_IMAGE_MEDIA_MARKER
                        });
                        if let Some(cache_control) = part.get("cache_control").cloned() {
                            replacement["cache_control"] = cache_control;
                        }
                        *part = replacement;
                        changed = true;
                    }
                }
            }
        }
    }
    if let Some(input) = value.get_mut("input").and_then(Value::as_array_mut) {
        for item in input {
            if !matches!(
                item.get("role").and_then(Value::as_str),
                Some("user" | "assistant")
            ) {
                continue;
            }
            let replacement_type = if item.get("role").and_then(Value::as_str) == Some("assistant")
            {
                "output_text"
            } else {
                "input_text"
            };
            if let Some(parts) = item.get_mut("content").and_then(Value::as_array_mut) {
                for part in parts {
                    if is_non_image_media_block_type(part.get("type").and_then(Value::as_str)) {
                        *part = json!({
                            "type": replacement_type,
                            "text": UNSUPPORTED_NON_IMAGE_MEDIA_MARKER
                        });
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

fn replace_unsupported_image_parts(value: &mut Value) -> bool {
    if let Some(replacement) = unsupported_image_replacement(value) {
        *value = replacement;
        return true;
    }

    match value {
        Value::Object(object) => {
            let mut changed = false;
            for child in object.values_mut() {
                changed |= replace_unsupported_image_parts(child);
            }
            changed
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                changed |= replace_unsupported_image_parts(item);
            }
            changed
        }
        _ => false,
    }
}

fn unsupported_image_replacement(value: &Value) -> Option<Value> {
    let object = value.as_object()?;

    if let Some(content_type) = object.get("type").and_then(Value::as_str) {
        if matches!(content_type, "image" | "image_url") {
            return Some(unsupported_image_text_part(value, "text"));
        }
        if content_type == "input_image" {
            return Some(unsupported_image_text_part(value, "input_text"));
        }
    }

    if gemini_part_is_image(object.get("inlineData"))
        || gemini_part_is_image(object.get("fileData"))
        || gemini_part_is_image(object.get("inline_data"))
        || gemini_part_is_image(object.get("file_data"))
    {
        return Some(json!({ "text": UNSUPPORTED_IMAGE_MARKER }));
    }

    None
}

fn unsupported_image_text_part(original: &Value, content_type: &str) -> Value {
    let mut replacement = json!({
        "type": content_type,
        "text": UNSUPPORTED_IMAGE_MARKER,
    });
    if let Some(cache_control) = original.get("cache_control").cloned() {
        if let Value::Object(object) = &mut replacement {
            object.insert("cache_control".to_string(), cache_control);
        }
    }
    replacement
}

fn gemini_part_is_image(part: Option<&Value>) -> bool {
    part.and_then(Value::as_object)
        .and_then(|object| {
            object
                .get("mimeType")
                .or_else(|| object.get("mime_type"))
                .and_then(Value::as_str)
        })
        .is_some_and(|mime_type| mime_type.to_ascii_lowercase().starts_with("image/"))
}

fn extract_error_message_from_body(body: &[u8]) -> Option<String> {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        return extract_error_message_from_value(&value)
            .or_else(|| Some(value.to_string()))
            .filter(|message| !message.trim().is_empty());
    }

    std::str::from_utf8(body)
        .ok()
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(ToString::to_string)
}

fn extract_error_message_from_value(value: &Value) -> Option<String> {
    if let Some(message) = value.as_str().filter(|message| !message.trim().is_empty()) {
        return Some(message.to_string());
    }

    for pointer in [
        "/error/message",
        "/message",
        "/detail",
        "/msg",
        "/status_msg",
        "/base_resp/status_msg",
    ] {
        if let Some(message) = value
            .pointer(pointer)
            .and_then(Value::as_str)
            .filter(|message| !message.trim().is_empty())
        {
            return Some(message.to_string());
        }
    }

    value
        .get("error")
        .and_then(Value::as_str)
        .filter(|message| !message.trim().is_empty())
        .map(ToString::to_string)
}

fn should_attempt_thinking_signature_rectifier(
    enabled: bool,
    request: &DebugHttpRequest,
    route: &GatewayRoute,
    headers: &HeaderMap,
    status_code: u16,
) -> bool {
    enabled
        && route.cli_key == GatewayCliKey::Claude
        && !should_stream_response(request, route, headers, status_code)
        && (400..500).contains(&status_code)
}

fn convert_buffered_error_body(
    conversion_route: Option<ConversionRoute>,
    compact_compat: CodexResponsesCompactCompat,
    mut body: Vec<u8>,
    response_headers: &mut Vec<(String, String)>,
) -> Vec<u8> {
    if compact_compat.is_compact() {
        let converted_error_body = compact_compat.convert_error_response_body(&body);
        if converted_error_body != body {
            body = converted_error_body;
            set_response_content_type(response_headers, "application/json");
        }
    } else if let Some(route) = conversion_route.map(ConversionRoute::reverse) {
        let converted_error_body = convert_error_response_body(route, &body);
        if converted_error_body != body {
            body = converted_error_body;
            set_response_content_type(response_headers, "application/json");
        }
    }
    body
}

pub(super) fn can_retry_current_provider(
    failure_kind: GatewayFailureKind,
    provider_retry_count: u32,
    per_provider_retry_count: u32,
    retry_count: u32,
    max_retry_count: u32,
) -> bool {
    // HTTP 401/402/403 (GatewayFailureKind::Auth) is a credential/quota rejection
    // that cannot recover by retrying the exact same provider; fail over immediately
    // (cc-switch 984394c0).
    failure_kind != GatewayFailureKind::Auth
        && should_retry_failure(failure_kind)
        && provider_retry_count < per_provider_retry_count
        && retry_count < max_retry_count
}

async fn wait_before_retry(retry_interval_secs: u64) {
    if retry_interval_secs > 0 {
        tokio::time::sleep(Duration::from_secs(retry_interval_secs)).await;
    }
}

/// Keep the aggregate candidates that can serve `model`.
///
/// Membership is decided on the id that will actually be forwarded, so this
/// must agree with `resolve_aggregate_upstream_model`: a site picked by slug or
/// prefix is matched on the model verbatim, while a bare model name is matched
/// on that site's own rewrite result. A provider that declares no catalog is
/// dropped either way — there is nothing to match against, and the published
/// Codex catalog only ever lists declared models.
fn aggregate_model_candidates(
    providers: Vec<UpstreamProvider>,
    model: &str,
    explicit: bool,
    allow_provider_model_mapping: bool,
) -> Vec<UpstreamProvider> {
    providers
        .into_iter()
        .filter(|provider| {
            let forwarded = resolve_aggregate_upstream_model(
                model,
                explicit,
                provider,
                allow_provider_model_mapping,
            );
            provider
                .meta
                .declared_models
                .iter()
                .any(|declared| declared == &forwarded)
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AggregateRoutingError {
    Unknown(String),
    Ambiguous {
        model: String,
        provider_names: Vec<String>,
    },
}

pub(super) struct AggregateRequestCandidates {
    pub(super) route: AggregateRoute,
    pub(super) providers: Vec<UpstreamProvider>,
}

/// Resolve one aggregate request into its exact eligible provider order.
///
/// This is the routing source of truth for aggregate HTTP/SSE requests: the
/// selected site, persisted slug semantics, bare-name ambiguity check, and
/// cross-site fallback candidates are resolved together before any upstream call.
pub(super) fn resolve_aggregate_request_candidates(
    requested_model: &str,
    selection: &GatewayProviderSelection,
    mut providers: Vec<UpstreamProvider>,
    allow_provider_model_mapping: bool,
) -> Result<AggregateRequestCandidates, AggregateRoutingError> {
    let route = resolve_aggregate_route_with_selection(requested_model, selection, &providers)
        .map_err(AggregateRoutingError::Unknown)?;
    let target_site_id =
        resolve_aggregate_target_site(&route, &providers, selection, allow_provider_model_mapping)
            .map_err(|provider_names| AggregateRoutingError::Ambiguous {
                model: route.upstream_model.clone(),
                provider_names,
            })?;
    let target = target_site_id
        .as_deref()
        .and_then(|site_id| providers.iter().position(|provider| provider.id == site_id))
        .map(|index| providers.remove(index));
    let mut fallbacks = aggregate_model_candidates(
        providers,
        &route.upstream_model,
        route.explicit,
        allow_provider_model_mapping,
    );
    let providers = if selection.cross_site_failover {
        match target {
            Some(target) => {
                let mut ordered = Vec::with_capacity(fallbacks.len() + 1);
                ordered.push(target);
                ordered.append(&mut fallbacks);
                ordered
            }
            None => fallbacks,
        }
    } else {
        // With the cross-site gate closed, only a currently enabled explicit
        // target or unique selected bare-name target may serve the request.
        target.into_iter().collect()
    };
    if providers.is_empty() {
        return Err(AggregateRoutingError::Unknown(format!(
            "No enabled aggregate site declares model '{}'. Pick a model from the Codex model list.",
            route.upstream_model,
        )));
    }
    Ok(AggregateRequestCandidates { route, providers })
}

/// Resolve a target site for an aggregate request without widening the
/// cross-site failover policy.
///
/// When cross-site failover is enabled, bare models keep the historical
/// candidate-order behavior. With it disabled, bare models may target only one
/// currently available selected site that declares the model (after that
/// site's normal rewrite); explicit slugs/prefixes always keep their named
/// site.
fn resolve_aggregate_target_site(
    route: &AggregateRoute,
    providers: &[UpstreamProvider],
    selection: &GatewayProviderSelection,
    allow_provider_model_mapping: bool,
) -> Result<Option<String>, Vec<String>> {
    if route.site_id.is_some() || selection.cross_site_failover {
        return Ok(route.site_id.clone());
    }

    let selected_matches = aggregate_model_candidates(
        providers
            .iter()
            .filter(|provider| selection.aggregate_provider_ids.contains(&provider.id))
            .cloned()
            .collect(),
        &route.upstream_model,
        route.explicit,
        allow_provider_model_mapping,
    );
    match selected_matches.as_slice() {
        [] => Ok(None),
        [provider] => Ok(Some(provider.id.clone())),
        matches => Err(matches
            .iter()
            .map(|provider| provider.name.clone())
            .collect()),
    }
}

/// Resolve the upstream model for one aggregate-mode attempt.
///
/// Aggregate mode never runs the per-CLI family/default mapping: an explicit
/// slug or `<site><sep><model>` prefix already names the exact upstream model.
/// A bare model name is a user-typed model id, so it still honours the
/// provider's `modelRewrites` exactly like the non-aggregate paths do.
fn resolve_aggregate_upstream_model(
    model: &str,
    explicit: bool,
    provider: &UpstreamProvider,
    allow_provider_model_mapping: bool,
) -> String {
    if explicit {
        return strip_one_m_context_marker(model).to_string();
    }
    resolve_model_rewrite_rule(provider, model, allow_provider_model_mapping)
        .unwrap_or_else(|| strip_one_m_context_marker(model).to_string())
}

/// Apply one provider's user-defined exact model rewrite rule (`modelRewrites`).
///
/// Returns the mapped upstream model, or `None` when no rule matches. Kept
/// separate from `resolve_upstream_model_id` because aggregate mode wants the
/// rewrite but not the per-CLI family/default mapping that follows it.
fn resolve_model_rewrite_rule(
    provider: &UpstreamProvider,
    requested_model: &str,
    allow_provider_model_mapping: bool,
) -> Option<String> {
    if !allow_provider_model_mapping {
        return None;
    }
    let normalized_model = strip_one_m_context_marker(requested_model)
        .trim()
        .to_ascii_lowercase();
    if normalized_model.is_empty() {
        return None;
    }
    provider
        .model_mapping
        .rewrite_rules
        .iter()
        .find(|rule| rule.from.trim().to_ascii_lowercase() == normalized_model)
        .map(|rule| strip_one_m_context_marker(rule.to.trim()).to_string())
}

/// Whether a candidate should be skipped because its model catalog does not
/// list the model this request resolves to (issue #414).
///
/// `any_candidate_declares_models` is the guard that keeps the filter honest:
/// a provider with no catalog declares nothing, and reading that as "serves
/// nothing" would refuse every request for any CLI whose config carries no
/// model catalog at all. Callers pass `false` when no candidate declares
/// anything, which disables the filter for that request.
///
/// The provider's own `default_model` always counts as declared, even when it
/// is absent from `meta.declared_models`. The two are collected by different
/// rules: `declared_models` reads only the **root-level** `model`, while
/// `default_model` prefers `[chat].model` (`codex_model_from_config`). The
/// provider editor still writes the `[chat]` form, so a site configured that
/// way would otherwise be filtered out by the very request this gateway
/// rewrites *to* its default — a false skip of a working channel.
fn is_undeclared_model_skip(
    enabled: bool,
    any_candidate_declares_models: bool,
    provider: &UpstreamProvider,
    upstream_model_id: &str,
) -> bool {
    if !enabled || !any_candidate_declares_models {
        return false;
    }
    let declares = provider
        .meta
        .declared_models
        .iter()
        .any(|declared| declared == upstream_model_id)
        || provider.model_mapping.default_model.as_deref() == Some(upstream_model_id)
        // A provider whose auto-review override resolves to this model serves
        // it by explicit configuration (`settingsConfig.autoReviewModelOverride`
        // takes precedence over `default_model` when the gateway rewrites an
        // auto-review turn) — skipping it would refuse a model the site was
        // explicitly set up to serve.
        || provider
            .model_mapping
            .auto_review_model
            .as_deref()
            .is_some_and(|model| model == upstream_model_id);
    !declares
}

/// Resolve the forced service (speed) tier for `upstream_model_id`, if the
/// provider declares one (`modelServiceTiers`, issue #414).
///
/// Matched trim + case-insensitively after stripping the `[1M]` context marker,
/// the same normalization `modelRewrites` uses. The returned value is the
/// canonical **wire** value, not the raw configured spelling.
fn resolve_service_tier_override(
    provider_meta: Option<&ProviderGatewayMeta>,
    upstream_model_id: &str,
) -> Option<&'static str> {
    let normalized_model = strip_one_m_context_marker(upstream_model_id)
        .trim()
        .to_ascii_lowercase();
    if normalized_model.is_empty() {
        return None;
    }
    let rule = provider_meta?
        .model_service_tiers
        .as_deref()?
        .iter()
        .find(|rule| {
            strip_one_m_context_marker(&rule.model)
                .trim()
                .to_ascii_lowercase()
                == normalized_model
        })?;
    service_tier_wire_value(&rule.service_tier)
}

/// Force the provider's declared service tier onto an upstream request body.
///
/// `service_tier` is a Responses / Chat field, so non-OpenAI targets are left
/// untouched. A body that already asks for a premium tier keeps the CLI's own
/// choice: Codex's Fast / Ultrafast pick is a deliberate user action, and the
/// provider rule only fills in the tier the CLI did not send. Billing reads the
/// final upstream body (`observability::final_upstream_service_tier`), so the
/// forced tier is charged at its own multiplier.
fn apply_model_service_tier_override(
    upstream_body: Vec<u8>,
    provider_meta: Option<&ProviderGatewayMeta>,
    upstream_model_id: &str,
    target_protocol: AiProtocol,
) -> Vec<u8> {
    if !matches!(
        target_protocol,
        AiProtocol::OpenAiResponses | AiProtocol::OpenAiChat
    ) {
        return upstream_body;
    }
    let Some(forced_tier) = resolve_service_tier_override(provider_meta, upstream_model_id) else {
        return upstream_body;
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&upstream_body) else {
        return upstream_body;
    };
    if value
        .get("service_tier")
        .and_then(Value::as_str)
        .and_then(normalize_service_tier)
        .is_some()
    {
        return upstream_body;
    }
    let Some(object) = value.as_object_mut() else {
        return upstream_body;
    };
    object.insert(
        "service_tier".to_string(),
        Value::String(forced_tier.to_string()),
    );
    // `forced_tier` is already the canonical wire value (`priority` /
    // `ultrafast`), so a user spelling of `fast` never reaches the upstream.
    serde_json::to_vec(&value).unwrap_or(upstream_body)
}

fn is_codex_auto_review_request(request: &DebugHttpRequest) -> bool {
    header_value_ci(&request.headers, "x-openai-subagent")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some_and(|value| {
            value.eq_ignore_ascii_case("guardian") || value.eq_ignore_ascii_case("auto_review")
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AuxModelResolution {
    pub(super) model: String,
    /// `explicit` / `main` / `auto_kept` / `auto_fallback`.
    pub(super) source: &'static str,
}

/// Resolve a Codex auxiliary request's model inside one candidate provider.
///
/// This intentionally runs before [`resolve_upstream_model_id`]: an explicit or
/// `main` route is an exact upstream model and must not be replaced by the
/// provider's family/default mapping. Automatic mode keeps the requested model
/// when the channel declares it, and only falls back to `default_model` when it
/// does not.
pub(super) fn resolve_codex_aux_model(
    requested_model: &str,
    provider: &UpstreamProvider,
    task: &crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxTask,
    allow_provider_model_mapping: bool,
) -> Result<Option<AuxModelResolution>, String> {
    use crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxiliaryModelRoute;

    if !allow_provider_model_mapping {
        return Ok(None);
    }
    let Some(route_key) = task.route_key() else {
        return Ok(None);
    };
    let normalized_requested = strip_one_m_context_marker(requested_model).trim();
    if let Some(route) = provider.model_mapping.auxiliary_models.get(route_key) {
        let model = match route {
            CodexAuxiliaryModelRoute::Main => provider
                .model_mapping
                .default_model
                .clone()
                .ok_or_else(|| "aux_task_main_model_missing".to_string())?,
            CodexAuxiliaryModelRoute::Model { model } => model.clone(),
        };
        return Ok(Some(AuxModelResolution {
            model: resolve_aux_model_rewrite(provider, &model, allow_provider_model_mapping),
            source: if route.configured_mode() == "main" {
                "main"
            } else {
                "explicit"
            },
        }));
    }

    if *task == crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxTask::Memory
        && provider
            .model_mapping
            .native_memory_models
            .iter()
            .any(|model| model == normalized_requested)
    {
        return Ok(Some(AuxModelResolution {
            model: resolve_aux_model_rewrite(
                provider,
                normalized_requested,
                allow_provider_model_mapping,
            ),
            source: "auto_kept",
        }));
    }

    if !provider.meta.declared_models.is_empty()
        && !provider
            .meta
            .declared_models
            .iter()
            .any(|model| model == normalized_requested)
    {
        if let Some(default_model) = provider.model_mapping.default_model.as_deref() {
            return Ok(Some(AuxModelResolution {
                model: resolve_aux_model_rewrite(
                    provider,
                    default_model,
                    allow_provider_model_mapping,
                ),
                source: "auto_fallback",
            }));
        }
    }

    Ok(Some(AuxModelResolution {
        model: resolve_aux_model_rewrite(
            provider,
            normalized_requested,
            allow_provider_model_mapping,
        ),
        source: "auto_kept",
    }))
}

fn resolve_aux_model_rewrite(
    provider: &UpstreamProvider,
    model: &str,
    allow_provider_model_mapping: bool,
) -> String {
    resolve_model_rewrite_rule(provider, model, allow_provider_model_mapping)
        .unwrap_or_else(|| strip_one_m_context_marker(model).to_string())
}

fn aux_configured_mode(task: &CodexAuxTask, provider: &UpstreamProvider) -> Option<String> {
    task.route_key()
        .and_then(|key| provider.model_mapping.auxiliary_models.get(key))
        .map(|route| route.configured_mode().to_string())
        .or_else(|| task.route_key().map(|_| "auto".to_string()))
}

pub(super) fn aux_metadata(
    task: &CodexAuxTask,
    provider: &UpstreamProvider,
    shaped: bool,
) -> GatewayAuxiliaryMetadata {
    GatewayAuxiliaryMetadata {
        configured_mode: aux_configured_mode(task, provider),
        raw_kind: Some(task.raw_kind()),
        target_protocol: Some(provider.target_protocol.as_str().to_string()),
        shaped,
        // Auto-review has its own provider-level override; review/compact and
        // unknown markers are observed but have no route to apply.
        route_applied: task.route_key().is_some() || matches!(task, CodexAuxTask::AutoReview),
        route_error: None,
    }
}

pub(super) fn aux_error_metadata(
    task: &crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxTask,
    provider: &UpstreamProvider,
    error: String,
) -> GatewayAuxiliaryMetadata {
    let configured_mode = aux_configured_mode(task, provider);
    GatewayAuxiliaryMetadata {
        configured_mode,
        raw_kind: Some(task.raw_kind()),
        target_protocol: Some(provider.target_protocol.as_str().to_string()),
        shaped: false,
        // The model could not be resolved, so nothing was rewritten.
        route_applied: false,
        route_error: Some(error),
    }
}

fn resolve_upstream_model_id(
    request: &DebugHttpRequest,
    requested_model: &str,
    provider: &UpstreamProvider,
    apply_failover_model_mapping: bool,
    allow_provider_model_mapping: bool,
) -> String {
    // User-defined exact rewrites (provider meta.modelRewrites, issue #321)
    // apply in every proxy mode: single-mode CLI passthrough and failover
    // family/default mapping both yield to an explicit rule. Connectivity
    // tests keep the pinned model. [1M] is stripped before matching and again
    // before forwarding so both the match key and the mapped target stay
    // clean upstream model IDs.
    if let Some(mapped) =
        resolve_model_rewrite_rule(provider, requested_model, allow_provider_model_mapping)
    {
        return mapped;
    }
    match provider.cli_key {
        GatewayCliKey::Claude => {
            if !apply_failover_model_mapping {
                return strip_one_m_context_marker(requested_model).to_string();
            }
            let resolved_model = resolve_claude_upstream_model_id(
                requested_model,
                &provider.model_mapping,
                is_claude_reasoning_request(request, requested_model),
            )
            .unwrap_or_else(|| requested_model.to_string());
            strip_one_m_context_marker(&resolved_model).to_string()
        }
        // Codex only rewrites in failover: CLI config already carries the real
        // P0 model in single mode. Without a default model, passthrough.
        // Auto-review/guardian requests resolve per candidate channel:
        // channel autoReview override -> channel default_model -> request model.
        GatewayCliKey::Codex => {
            if !apply_failover_model_mapping {
                return strip_one_m_context_marker(requested_model).to_string();
            }
            let resolved_model = if is_codex_auto_review_request(request) {
                provider
                    .model_mapping
                    .auto_review_model
                    .as_deref()
                    .or(provider.model_mapping.default_model.as_deref())
                    .unwrap_or(requested_model)
            } else {
                provider
                    .model_mapping
                    .default_model
                    .as_deref()
                    .unwrap_or(requested_model)
            };
            strip_one_m_context_marker(resolved_model).to_string()
        }
        // Grok takeover always writes model=grok-build into CLI config for both
        // single and failover. Rewrite whenever provider mapping is allowed so
        // the real provider default reaches upstream without restarting CLI.
        // Connectivity tests set provider_override and must keep the pinned model.
        GatewayCliKey::Grok => {
            if !allow_provider_model_mapping {
                return strip_one_m_context_marker(requested_model).to_string();
            }
            let resolved_model = provider
                .model_mapping
                .default_model
                .as_deref()
                .unwrap_or(requested_model);
            strip_one_m_context_marker(resolved_model).to_string()
        }
        // Claude Desktop always sends the profile route IDs (claude-sonnet-5
        // etc.) — the 3P app never holds the real upstream model, so the
        // gateway must rewrite by provider family in every mode, unlike Claude
        // code where the CLI carries the real model in single mode. Only
        // connectivity-test requests (provider_override) pass through.
        GatewayCliKey::ClaudeDesktop => {
            if !allow_provider_model_mapping {
                return strip_one_m_context_marker(requested_model).to_string();
            }
            let resolved_model = resolve_claude_upstream_model_id(
                requested_model,
                &provider.model_mapping,
                is_claude_reasoning_request(request, requested_model),
            )
            .unwrap_or_else(|| requested_model.to_string());
            strip_one_m_context_marker(&resolved_model).to_string()
        }
        // Kimi only rewrites in failover (same rule as Codex): single-mode CLI
        // config already carries the real model via defaultModelKey, while a
        // failover candidate channel may use a different model naming scheme
        // (e.g. relay station vs Moonshot official) and receives the candidate
        // channel's default_model instead of the P0 request's model id.
        GatewayCliKey::Kimi => {
            if !apply_failover_model_mapping {
                return strip_one_m_context_marker(requested_model).to_string();
            }
            let resolved_model = provider
                .model_mapping
                .default_model
                .as_deref()
                .unwrap_or(requested_model);
            strip_one_m_context_marker(resolved_model).to_string()
        }
        // The takeover rewrites each entry's `url`/`apiKey` but leaves its `id`
        // untouched, so the model name the product sends is already the upstream
        // name. Failover candidates may differ, hence the same failover-only rule
        // as Kimi.
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            if !apply_failover_model_mapping {
                return strip_one_m_context_marker(requested_model).to_string();
            }
            let resolved_model = provider
                .model_mapping
                .default_model
                .as_deref()
                .unwrap_or(requested_model);
            strip_one_m_context_marker(resolved_model).to_string()
        }
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity | GatewayCliKey::OpenCode => {
            strip_one_m_context_marker(requested_model).to_string()
        }
    }
}

fn resolve_claude_upstream_model_id(
    requested_model: &str,
    model_mapping: &UpstreamModelMapping,
    is_reasoning_request: bool,
) -> Option<String> {
    let normalized_model = requested_model.trim().to_ascii_lowercase();
    if is_reasoning_request
        || normalized_model.contains("reasoning")
        || normalized_model.contains("thinking")
    {
        return model_mapping
            .reasoning_model
            .clone()
            .or_else(|| family_model_fallback(&normalized_model, model_mapping));
    }
    family_model_fallback(&normalized_model, model_mapping)
}

fn family_model_fallback(
    normalized_model: &str,
    model_mapping: &UpstreamModelMapping,
) -> Option<String> {
    if normalized_model.contains("fable") {
        return model_mapping
            .fable_model
            .clone()
            .or_else(|| model_mapping.opus_model.clone())
            .or_else(|| model_mapping.default_model.clone());
    }
    if normalized_model.contains("opus") {
        return model_mapping
            .opus_model
            .clone()
            .or_else(|| model_mapping.default_model.clone());
    }
    if normalized_model.contains("sonnet") {
        return model_mapping
            .sonnet_model
            .clone()
            .or_else(|| model_mapping.default_model.clone());
    }
    if normalized_model.contains("haiku") {
        return model_mapping
            .haiku_model
            .clone()
            .or_else(|| model_mapping.default_model.clone());
    }
    model_mapping.default_model.clone()
}

fn is_claude_reasoning_request(request: &DebugHttpRequest, requested_model: &str) -> bool {
    let normalized_model = requested_model.trim().to_ascii_lowercase();
    if normalized_model.contains("reasoning") || normalized_model.contains("thinking") {
        return true;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&request.body) else {
        return false;
    };
    value
        .get("thinking")
        .filter(|thinking| !thinking.is_null() && *thinking != &Value::Bool(false))
        .is_some()
}

#[cfg(test)]
fn build_upstream_body(
    request: &DebugHttpRequest,
    _requested_model: &str,
    upstream_model_id: &str,
    strip_thinking_for_retry: bool,
    cache_injection_enabled: bool,
    cli_key: GatewayCliKey,
    target_protocol: AiProtocol,
    conversion_route: Option<ConversionRoute>,
    route_streaming: bool,
) -> Result<Vec<u8>, GatewayForwardError> {
    build_upstream_body_for_provider(
        request,
        _requested_model,
        upstream_model_id,
        strip_thinking_for_retry,
        cache_injection_enabled,
        cli_key,
        conversion_route
            .map(|route| route.source)
            .or(Some(target_protocol)),
        target_protocol,
        conversion_route,
        None,
        None,
        None,
        route_streaming,
        CodexResponsesCompactCompat::none(),
        RemoteCompactionCompat::none(),
    )
    .map(|prepared| prepared.body)
}

#[derive(Debug, Clone)]
struct PreparedUpstreamBody {
    body: Vec<u8>,
    conversion_context: ConversionContext,
    /// Runtime-owned lossy policy warnings (not part of transformer ConversionContext).
    lossy_warnings: Vec<String>,
    /// Same request-scoped pipeline used for inbound/outbound request hooks.
    /// Reused for client-facing reverse response/stream hooks so stateful middleware
    /// stays consistent (do not rebuild a second pipeline with different skip flags).
    pipeline: Pipeline,
    /// Same request-scoped pipeline context used for inbound/outbound request hooks.
    /// Must survive through client-facing reverse response hooks (e.g. billing_cch).
    pipeline_context: PipelineContext,
    /// Request-scoped only: flat tool name → namespace identity for native xAI
    /// Responses passthrough restore. Empty when not applicable.
    xai_namespace_restore_map: HashMap<String, NamespacedName>,
    /// Native-tool and rewrite markers for the JSONL request detail.
    observations: super::observations::RequestObservations,
}

/// Prepare a Responses event using the same model/provider policy as HTTP,
/// while keeping WebSocket control fields owned by the transport.
pub(super) fn prepare_websocket_request(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    context: &GatewayRuntimeContext,
    apply_failover_model_mapping: bool,
    remote_compaction: RemoteCompactionCompat,
) -> Result<PreparedWebSocketRequest, String> {
    let original: Value =
        serde_json::from_slice(&request.body).map_err(|error| error.to_string())?;
    let requested_model = original.get("model").and_then(Value::as_str).unwrap_or("");
    if requested_model.trim().is_empty() {
        return Err("response.create requires a model".to_string());
    }
    let upstream_model = resolve_upstream_model_id(
        request,
        requested_model,
        provider,
        apply_failover_model_mapping,
        true,
    );
    prepare_websocket_request_with_model(
        request,
        provider,
        context,
        upstream_model,
        remote_compaction,
    )
}

/// Rebuilds a `response.create` frame as a plain summarization turn.
///
/// The relay offers a `compaction_trigger` to the upstream first; this is what
/// it sends instead once that upstream is known to answer an ordinary message
/// rather than a `compaction` item. The frame keeps its envelope (`stream_id`,
/// `event_id`, …) so the reply still binds to the same turn, and the model is
/// the one the first attempt already resolved — a pinned WebSocket must not
/// resolve it a second time.
pub(super) fn prepare_websocket_compaction_retry(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    context: &GatewayRuntimeContext,
    upstream_model: &str,
) -> Result<PreparedWebSocketRequest, String> {
    prepare_websocket_request_with_model(
        request,
        provider,
        context,
        upstream_model.to_string(),
        RemoteCompactionCompat::Fallback,
    )
}

/// A prepared `response.create` frame plus the request-side markers collected
/// while it was built.
pub(super) struct PreparedWebSocketRequest {
    pub(super) body: Vec<u8>,
    pub(super) upstream_model: String,
    pub(super) xai_namespace_restore_map: HashMap<String, NamespacedName>,
    pub(super) observations: super::observations::RequestObservations,
}

fn prepare_websocket_request_with_model(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    context: &GatewayRuntimeContext,
    upstream_model: String,
    remote_compaction: RemoteCompactionCompat,
) -> Result<PreparedWebSocketRequest, String> {
    let original: Value =
        serde_json::from_slice(&request.body).map_err(|error| error.to_string())?;
    let requested_model = original.get("model").and_then(Value::as_str).unwrap_or("");
    if requested_model.trim().is_empty() {
        return Err("response.create requires a model".to_string());
    }
    let prepared = build_upstream_body_for_provider(
        request,
        requested_model,
        &upstream_model,
        false,
        false,
        GatewayCliKey::Codex,
        Some(AiProtocol::OpenAiResponses),
        AiProtocol::OpenAiResponses,
        None,
        Some(&provider.meta),
        Some(context),
        Some(provider),
        false,
        CodexResponsesCompactCompat::none(),
        remote_compaction,
    )
    .map_err(|error| error.message)?;
    let mut payload: Value =
        serde_json::from_slice(&prepared.body).map_err(|error| error.to_string())?;
    let object = payload
        .as_object_mut()
        .ok_or("response.create must be a JSON object")?;
    object.remove("stream");
    object.remove("background");
    for key in [
        "type",
        "generate",
        "stream_id",
        "previous_response_id",
        "event_id",
    ] {
        if let Some(value) = original.get(key) {
            object.insert(key.to_string(), value.clone());
        }
    }
    Ok(PreparedWebSocketRequest {
        body: serde_json::to_vec(&payload).map_err(|error| error.to_string())?,
        upstream_model,
        xai_namespace_restore_map: prepared.xai_namespace_restore_map,
        observations: prepared.observations,
    })
}

pub(super) fn websocket_provider_url(
    provider: &UpstreamProvider,
    route: &GatewayRoute,
) -> Result<reqwest::Url, String> {
    build_provider_target_url(
        provider,
        &route.forwarded_path,
        route.query.as_deref(),
        None,
        true,
        "",
    )
}

fn build_upstream_body_for_provider(
    request: &DebugHttpRequest,
    _requested_model: &str,
    upstream_model_id: &str,
    strip_thinking_for_retry: bool,
    cache_injection_enabled: bool,
    cli_key: GatewayCliKey,
    source_protocol: Option<AiProtocol>,
    target_protocol: AiProtocol,
    conversion_route: Option<ConversionRoute>,
    provider_meta: Option<&ProviderGatewayMeta>,
    context: Option<&GatewayRuntimeContext>,
    provider: Option<&UpstreamProvider>,
    route_streaming: bool,
    compact_compat: CodexResponsesCompactCompat,
    remote_compaction: RemoteCompactionCompat,
) -> Result<PreparedUpstreamBody, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&request.body) else {
        if let Some(route) = conversion_route {
            return convert_request_body_with_context(route, &request.body)
                .map(|converted| PreparedUpstreamBody {
                    body: converted.body,
                    conversion_context: converted.context,
                    lossy_warnings: Vec::new(),
                    pipeline: Pipeline::default(),
                    pipeline_context: PipelineContext::default(),
                    xai_namespace_restore_map: HashMap::new(),
                    observations: crate::coding::proxy_gateway::runtime::observations::RequestObservations::default(),
                })
                .map_err(|error| GatewayForwardError {
                    message: error.to_string(),
                    kind: GatewayFailureKind::GatewayParse,
                    upstream_request_body: Some(request.body.clone()),
                    upstream_response_body: None,
                    upstream_response_body_bytes: 0,
                });
        }
        return Ok(PreparedUpstreamBody {
            body: request.body.clone(),
            conversion_context: ConversionContext::default(),
            lossy_warnings: Vec::new(),
            pipeline: Pipeline::default(),
            pipeline_context: PipelineContext::default(),
            xai_namespace_restore_map: HashMap::new(),
            observations: crate::coding::proxy_gateway::runtime::observations::RequestObservations::default(),
        });
    };
    // Declared tools are read from the body the client sent, before any
    // gateway rewrite. The forwarded side is read again at the end, from the
    // body actually sent upstream, so a declaration the gateway filtered is
    // visible in the detail dialog.
    let mut observations = crate::coding::proxy_gateway::runtime::observations::RequestObservations::default();
    if let Some(source_protocol) = source_protocol {
        observations.observe_declared(source_protocol, &value);
    }
    let pipeline = build_provider_pipeline(
        provider_meta,
        conversion_route,
        target_protocol,
        is_openai_legacy_completion_request(cli_key, &request.path),
    );
    let mut pipeline_context = build_pipeline_context(provider_meta, target_protocol);
    pipeline
        .run_inbound_request(&mut value, &mut pipeline_context)
        .map_err(|error| GatewayForwardError {
            message: format!("Gateway request pipeline inbound failed: {error}"),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: Some(request.body.clone()),
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })?;
    if compact_compat.should_use_codex_chat_history()
        || conversion_route.is_some_and(should_enrich_codex_history_before_conversion)
    {
        if let Some(context) = context {
            let session_scope = codex_history_session_scope(request);
            context
                .side_stores
                .enrich_codex_request_scoped(session_scope.as_deref(), &mut value);
        }
    }
    let lossy_warnings = if let Some(route) = conversion_route {
        check_lossy_conversion_policy(context, request, route, &value)?
    } else {
        Vec::new()
    };
    let upstream_model_for_body = strip_one_m_context_marker(upstream_model_id);
    if let Some(model_value) = value.get_mut("model") {
        if model_value.is_string() {
            *model_value = Value::String(upstream_model_for_body.to_string());
        }
    } else if conversion_route.is_some_and(|route| route.source == AiProtocol::GeminiNative) {
        if let Value::Object(object) = &mut value {
            object.insert(
                "model".to_string(),
                Value::String(upstream_model_for_body.to_string()),
            );
        }
    }
    if route_streaming
        && conversion_route.is_some_and(|route| {
            route.source == AiProtocol::GeminiNative && route.target != AiProtocol::GeminiNative
        })
    {
        if let Value::Object(object) = &mut value {
            object.insert("stream".to_string(), Value::Bool(true));
        }
    }
    // Identity Chat→Chat passthrough (Kimi) skips the outbound transformer,
    // which is where cross-protocol conversions inject
    // `stream_options.include_usage`. OpenAI-strict upstreams omit the usage
    // chunk without it, silently zeroing streaming usage stats — mirror the
    // transformer's semantics (explicit CLI value always wins).
    if cli_key == GatewayCliKey::Kimi
        && conversion_route.is_none()
        && value.get("stream").and_then(Value::as_bool) == Some(true)
    {
        if let Some(object) = value.as_object_mut() {
            let include_usage = object
                .get("stream_options")
                .and_then(|options| options.get("include_usage"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            object.insert(
                "stream_options".to_string(),
                serde_json::json!({ "include_usage": include_usage }),
            );
        }
    }
    if cli_key == GatewayCliKey::Claude && strip_thinking_for_retry {
        strip_thinking_blocks(&mut value);
    }
    // Expanding this Gateway's capsules is not the replay turn's private step.
    // Codex keeps the compaction item at the head of its history, so the *next*
    // compaction carries it alongside a fresh `compaction_trigger` — and a
    // summarization turn still travels to an upstream. A capsule is ciphertext
    // only this Gateway can open, so forwarding it is a guaranteed
    // `invalid_encrypted_content` from an upstream that validates it, and
    // meaningless context for one that does not. Items written by anyone else
    // are left untouched.
    if remote_compaction.expands_capsules() {
        if codex_remote_compaction::expand_compaction_capsules(&mut value) > 0 {
            observations.push_rewrite(super::observations::REWRITE_CAPSULE_EXPANDED, None);
        }
    }
    if remote_compaction.is_summarize() {
        // The upstream must see a plain summarization turn: Codex's
        // `compaction_trigger` is a private control item no third-party provider
        // understands, and its base instructions would otherwise make the model
        // resume the coding task instead of summarizing it.
        if let Some(summary_request) =
            codex_remote_compaction::build_compaction_summary_request(&value)
        {
            value = summary_request;
            observations.push_rewrite(super::observations::REWRITE_COMPACTION_SUMMARIZED, None);
        }
    }
    let rewritten_body = serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to rewrite upstream request model: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })?;
    let (mut upstream_body, conversion_context) = if compact_compat.is_compact() {
        compact_compat
            .convert_request_body(&rewritten_body)
            .map_err(|error| GatewayForwardError {
                message: error.to_string(),
                kind: GatewayFailureKind::GatewayParse,
                upstream_request_body: Some(rewritten_body.clone()),
                upstream_response_body: None,
                upstream_response_body_bytes: 0,
            })?
    } else if let Some(route) = conversion_route {
        let converted =
            convert_request_body_with_context(route, &rewritten_body).map_err(|error| {
                GatewayForwardError {
                    message: error.to_string(),
                    kind: GatewayFailureKind::GatewayParse,
                    upstream_request_body: Some(rewritten_body.clone()),
                    upstream_response_body: None,
                    upstream_response_body_bytes: 0,
                }
            })?;
        (converted.body, converted.context)
    } else {
        (rewritten_body, ConversionContext::default())
    };
    let mut lossy_warnings = lossy_warnings;
    if let Some(warning) = compact_compat.warning() {
        lossy_warnings.push(warning.to_string());
    }
    if target_protocol == AiProtocol::GeminiNative {
        if let (Some(context), Some(provider)) = (context, provider) {
            upstream_body =
                enrich_gemini_upstream_request(context, provider, request, &upstream_body)?;
        }
    }
    if target_protocol == AiProtocol::OpenAiResponses {
        upstream_body = apply_openai_responses_prompt_cache_key_fallback(request, &upstream_body)
            .inspect(|body| {
            if body.len() != upstream_body.len() || body.as_slice() != upstream_body.as_slice() {
                observations.push_rewrite(
                    super::observations::REWRITE_PROMPT_CACHE_KEY,
                    Some("injected from the session id".to_string()),
                );
            }
        })?;
    }
    // Capture Chat prompt_cache_key before outbound strip so allowlisted providers can reinject.
    let chat_prompt_cache_key_before_strip = if target_protocol == AiProtocol::OpenAiChat {
        extract_nonempty_prompt_cache_key(&upstream_body)
    } else {
        None
    };
    let mut upstream_body = apply_provider_pipeline_outbound_body(
        upstream_body,
        &pipeline,
        &pipeline_context,
        request.body.clone(),
    )?;
    if target_protocol == AiProtocol::OpenAiChat {
        let before_reinject = upstream_body.clone();
        upstream_body = apply_openai_chat_prompt_cache_key_reinject(
            request,
            provider_meta,
            &upstream_body,
            chat_prompt_cache_key_before_strip,
        )?;
        if upstream_body != before_reinject {
            observations.push_rewrite(
                super::observations::REWRITE_PROMPT_CACHE_KEY,
                Some("reinjected for this provider".to_string()),
            );
        }
    }
    // Third-party native OpenAI Responses passthrough compat (all non-CodexOfficial
    // Responses upstreams): scrub OpenAI-only Codex fields, normalize call_id-less
    // tool outputs, regroup interleaved notices, repair strict Kimi/DeepSeek history,
    // and deduplicate duplicate JSON keys in historical function_call arguments.
    apply_third_party_native_responses_passthrough_if_needed(
        &mut upstream_body,
        source_protocol,
        conversion_route,
        target_protocol,
        provider_meta,
    )?;
    // Native OpenAI Responses → xAI only: flatten namespace tools then scrub private
    // fields. Conversion paths (source!=target) rely on IR and must not run this.
    let xai_namespace_restore_map = apply_xai_responses_passthrough_if_needed(
        &mut upstream_body,
        source_protocol,
        conversion_route,
        target_protocol,
        provider_meta,
    )?;
    // Cross-protocol -> xAI Responses: rewrite forced hosted `web_search`
    // tool_choice after IR conversion (native Responses passthrough already ran
    // it at the end of `apply_xai_responses_passthrough`, after namespace
    // flattening and `additional_tools` promotion).
    if conversion_route.is_some()
        && target_protocol == AiProtocol::OpenAiResponses
        && ProviderBodyCompat::from_provider_meta(provider_meta, target_protocol)
            == Some(ProviderBodyCompat::Xai)
    {
        if let Ok(mut parsed) = serde_json::from_slice::<Value>(&upstream_body) {
            if rewrite_xai_hosted_web_search_tool_choice(&mut parsed) {
                if let Ok(encoded) = serde_json::to_vec(&parsed) {
                    upstream_body = encoded;
                }
            }
        }
    }
    // Per-model forced speed tier (issue #414): applied last, after every
    // protocol conversion and outbound pipeline pass, so the injected tier is
    // exactly what reaches the upstream.
    let body_before_service_tier = upstream_body.clone();
    let upstream_body = apply_model_service_tier_override(
        upstream_body,
        provider_meta,
        upstream_model_id,
        target_protocol,
    );
    if upstream_body != body_before_service_tier {
        observations.push_rewrite(super::observations::REWRITE_SERVICE_TIER, None);
    }
    // Final pass: whatever reached the upstream body is what "forwarded" means.
    // Read it in the target protocol, which is the dialect actually sent.
    if let Ok(forwarded) = serde_json::from_slice::<Value>(&upstream_body) {
        observations.observe_forwarded(target_protocol, &forwarded);
    }
    observations.push_filtered_tools();
    observations.push_lossy_warnings(&lossy_warnings);
    // The value itself is a dynamic billing token; only the fact that it was
    // stripped belongs in a log that users can export.
    if pipeline_context
        .billing_cch
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        observations.push_rewrite(super::observations::REWRITE_CCH_STRIPPED, None);
    }
    if cache_injection_enabled && target_protocol == AiProtocol::AnthropicMessages {
        return inject_cache_control_into_body(upstream_body).map(|body| PreparedUpstreamBody {
            body,
            conversion_context,
            lossy_warnings,
            pipeline,
            pipeline_context,
            xai_namespace_restore_map: HashMap::new(),
            observations,
        });
    }
    Ok(PreparedUpstreamBody {
        body: upstream_body,
        conversion_context,
        lossy_warnings,
        pipeline,
        pipeline_context,
        xai_namespace_restore_map,
        observations,
    })
}

fn should_apply_third_party_native_responses_passthrough(
    source_protocol: Option<AiProtocol>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<&ProviderGatewayMeta>,
) -> bool {
    source_protocol == Some(AiProtocol::OpenAiResponses)
        && conversion_route.is_none()
        && target_protocol == AiProtocol::OpenAiResponses
        && ProviderBodyCompat::from_provider_meta(provider_meta, target_protocol)
            != Some(ProviderBodyCompat::CodexOfficial)
}

fn apply_third_party_native_responses_passthrough_if_needed(
    upstream_body: &mut Vec<u8>,
    source_protocol: Option<AiProtocol>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<&ProviderGatewayMeta>,
) -> Result<(), GatewayForwardError> {
    if !should_apply_third_party_native_responses_passthrough(
        source_protocol,
        conversion_route,
        target_protocol,
        provider_meta,
    ) {
        return Ok(());
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(upstream_body) else {
        return Ok(());
    };
    let provider_kind = ProviderBodyCompat::from_provider_meta(provider_meta, target_protocol);
    if !apply_third_party_native_responses_request_compat(&mut value, provider_kind) {
        return Ok(());
    }
    *upstream_body = serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize third-party native Responses body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: Some(upstream_body.clone()),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })?;
    Ok(())
}

fn upstream_body_requests_stream(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("stream").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Gate: native Responses → xAI only.
///
/// Requires explicit `source == OpenAiResponses` (not merely `conversion_route`
/// absent — that would also fire when the source protocol is unknown). Runtime
/// binds via `providerType=xai|x-ai|grok` (`ProviderBodyCompat::Xai`); profile
/// catalog rule `xai_responses_passthrough` is registration/docs only (same
/// pattern as existing xAI Chat scrub rules).
fn should_apply_xai_responses_passthrough(
    source_protocol: Option<AiProtocol>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<&ProviderGatewayMeta>,
) -> bool {
    source_protocol == Some(AiProtocol::OpenAiResponses)
        && conversion_route.is_none()
        && target_protocol == AiProtocol::OpenAiResponses
        && ProviderBodyCompat::from_provider_meta(provider_meta, target_protocol)
            == Some(ProviderBodyCompat::Xai)
}

/// Returns the restore map derived from the body **before** flatten (empty when
/// not gated or no namespace tools). Mutates `upstream_body` in place on success.
fn apply_xai_responses_passthrough_if_needed(
    upstream_body: &mut Vec<u8>,
    source_protocol: Option<AiProtocol>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<&ProviderGatewayMeta>,
) -> Result<HashMap<String, NamespacedName>, GatewayForwardError> {
    if !should_apply_xai_responses_passthrough(
        source_protocol,
        conversion_route,
        target_protocol,
        provider_meta,
    ) {
        return Ok(HashMap::new());
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(upstream_body) else {
        return Ok(HashMap::new());
    };
    // Map from pre-flatten tools so restore matches Chat naming without threading
    // state through ConversionContext.
    let restore_map = namespace_restore_map(&value);
    apply_xai_responses_passthrough(&mut value).map_err(|message| GatewayForwardError {
        message: format!("xAI Responses passthrough failed: {message}"),
        kind: GatewayFailureKind::RequestSchema,
        upstream_request_body: Some(upstream_body.clone()),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })?;
    *upstream_body = serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize xAI Responses passthrough body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: Some(upstream_body.clone()),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })?;
    Ok(restore_map)
}

pub(super) fn restore_xai_namespace_json_body(
    body: &[u8],
    map: &HashMap<String, NamespacedName>,
) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if !restore_xai_responses_value(&mut value, map) {
        return body.to_vec();
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn should_enrich_codex_history_before_conversion(route: ConversionRoute) -> bool {
    route.source == AiProtocol::OpenAiResponses
        && matches!(
            route.target,
            AiProtocol::OpenAiChat | AiProtocol::AnthropicMessages
        )
}

fn build_provider_pipeline(
    provider_meta: Option<&ProviderGatewayMeta>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    skip_outbound_adapter: bool,
) -> Pipeline {
    let mut middleware: Vec<Arc<dyn Middleware>> = vec![
        Arc::new(OutboundAdapterCompatMiddleware {
            conversion_route,
            target_protocol,
            provider_meta: provider_meta.cloned(),
            skip: skip_outbound_adapter,
        }),
        Arc::new(BillingHeaderCchMiddleware),
    ];
    if let Some(default_max_tokens) = provider_meta
        .and_then(|meta| meta.default_max_tokens)
        .filter(|value| *value > 0)
    {
        middleware.push(Arc::new(EnsureMaxTokensMiddleware::new(default_max_tokens)));
    }
    Pipeline::new(middleware)
}

fn build_pipeline_context(
    provider_meta: Option<&ProviderGatewayMeta>,
    target_protocol: AiProtocol,
) -> PipelineContext {
    PipelineContext {
        provider_type: provider_meta.and_then(|meta| meta.provider_type.clone()),
        target_protocol: Some(target_protocol),
        ..PipelineContext::default()
    }
}

fn apply_provider_pipeline_outbound_body(
    body: Vec<u8>,
    pipeline: &Pipeline,
    pipeline_context: &PipelineContext,
    fallback_snapshot: Vec<u8>,
) -> Result<Vec<u8>, GatewayForwardError> {
    let mut value =
        serde_json::from_slice::<Value>(&body).map_err(|error| GatewayForwardError {
            message: format!(
                "Failed to parse upstream request body for provider pipeline: {error}"
            ),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: Some(body.clone()),
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })?;
    pipeline
        .run_outbound_body(&mut value, pipeline_context)
        .map_err(|error| GatewayForwardError {
            message: format!("Gateway request pipeline outbound failed: {error}"),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: Some(fallback_snapshot),
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })?;
    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize provider pipeline request body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: Some(body),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

/// Run client-facing reverse middleware on a final JSON response body.
/// Non-JSON bodies pass through unchanged.
/// Uses the same request-scoped pipeline + context as inbound/outbound request hooks
/// so captured fields like `billing_cch` survive into the client-facing response.
/// Do not rebuild a different pipeline here (skip flags / middleware set must match).
fn apply_provider_pipeline_outbound_response(
    body: Vec<u8>,
    pipeline: &Pipeline,
    pipeline_context: &PipelineContext,
    upstream_request_body: Option<Vec<u8>>,
) -> Result<Vec<u8>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return Ok(body);
    };
    pipeline
        .run_outbound_response(&mut value, pipeline_context)
        .map_err(|error| GatewayForwardError {
            message: format!("Gateway response pipeline outbound failed: {error}"),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: upstream_request_body.clone(),
            upstream_response_body: Some(body.clone()),
            upstream_response_body_bytes: body.len() as u64,
        })?;
    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize provider pipeline response body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body,
        upstream_response_body: Some(body),
        upstream_response_body_bytes: 0,
    })
}

/// Edge-stream reverse middleware over SSE: parse each complete block, rewrite JSON
/// `data:` payloads via `run_outbound_stream` (reverse order), re-emit without full-buffer.
/// Blocks that the pipeline does not change are returned byte-for-byte.
fn wrap_pipeline_outbound_sse_stream(
    stream: DebugBodyStream,
    pipeline: Pipeline,
    pipeline_context: PipelineContext,
) -> DebugBodyStream {
    if !pipeline.needs_outbound_stream(&pipeline_context) {
        return stream;
    }

    struct State {
        inner: DebugBodyStream,
        pipeline: Pipeline,
        pipeline_context: PipelineContext,
        buffer: String,
        utf8_remainder: Vec<u8>,
        pending: VecDeque<Result<Vec<u8>, String>>,
        finished: bool,
    }

    Box::pin(futures_util::stream::unfold(
        State {
            inner: stream,
            pipeline,
            pipeline_context,
            buffer: String::new(),
            utf8_remainder: Vec::new(),
            pending: VecDeque::new(),
            finished: false,
        },
        |mut state| async move {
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
                        while let Some(block) = take_sse_block_with_delimiter(&mut state.buffer) {
                            match rewrite_sse_block_with_outbound_stream(
                                &block,
                                &state.pipeline,
                                &mut state.pipeline_context,
                            ) {
                                Ok(bytes) => state.pending.push_back(Ok(bytes)),
                                Err(error) => state.pending.push_back(Err(error)),
                            }
                        }
                    }
                    Some(Err(error)) => {
                        state.finished = true;
                        state.pending.push_back(Err(error));
                    }
                    None => state.finished = true,
                }
                if state.finished {
                    if !state.utf8_remainder.is_empty() {
                        state
                            .buffer
                            .push_str(&String::from_utf8_lossy(&state.utf8_remainder));
                        state.utf8_remainder.clear();
                    }
                    let tail = std::mem::take(&mut state.buffer);
                    if !tail.is_empty() {
                        match rewrite_sse_block_with_outbound_stream(
                            &tail,
                            &state.pipeline,
                            &mut state.pipeline_context,
                        ) {
                            Ok(bytes) => state.pending.push_front(Ok(bytes)),
                            Err(error) => state.pending.push_front(Err(error)),
                        }
                    }
                }
            }
        },
    ))
}

fn rewrite_sse_block_with_outbound_stream(
    block: &str,
    pipeline: &Pipeline,
    pipeline_context: &mut PipelineContext,
) -> Result<Vec<u8>, String> {
    let mut data_parts: Vec<&str> = Vec::new();
    for line in block.lines() {
        if let Some(data) = strip_sse_field(line, "data") {
            data_parts.push(data);
        }
    }
    if data_parts.is_empty() {
        return Ok(block.as_bytes().to_vec());
    }
    let data = data_parts.join("\n");
    if data.trim() == "[DONE]" {
        return Ok(block.as_bytes().to_vec());
    }
    let Ok(mut event) = serde_json::from_str::<Value>(&data) else {
        return Ok(block.as_bytes().to_vec());
    };
    let original_event = event.clone();
    pipeline
        .run_outbound_stream(&mut event, pipeline_context)
        .map_err(|error| format!("Gateway stream pipeline outbound failed: {error}"))?;
    if event == original_event {
        return Ok(block.as_bytes().to_vec());
    }
    let restored = serde_json::to_string(&event)
        .map_err(|error| format!("Failed to serialize outbound stream event: {error}"))?;
    Ok(rewrite_sse_data_payload(block, &restored))
}

fn take_sse_block_with_delimiter(buffer: &mut String) -> Option<String> {
    let (index, delimiter_len) = find_sse_text_delimiter(buffer)?;
    let block_end = index + delimiter_len;
    let block = buffer[..block_end].to_string();
    buffer.replace_range(..block_end, "");
    Some(block)
}

fn find_sse_text_delimiter(buffer: &str) -> Option<(usize, usize)> {
    let bytes = buffer.as_bytes();
    let crlf = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| (index, 4));
    let lf = bytes
        .windows(2)
        .position(|window| window == b"\n\n")
        .map(|index| (index, 2));
    match (crlf, lf) {
        (Some(crlf), Some(lf)) => Some(if crlf.0 <= lf.0 { crlf } else { lf }),
        (Some(delimiter), None) | (None, Some(delimiter)) => Some(delimiter),
        (None, None) => None,
    }
}

fn rewrite_sse_data_payload(block: &str, restored: &str) -> Vec<u8> {
    let (body, delimiter) = split_sse_trailing_delimiter(block);
    let line_ending =
        first_line_ending(body).unwrap_or_else(
            || {
                if block.contains("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                }
            },
        );
    let delimiter = if delimiter.is_empty() {
        format!("{line_ending}{line_ending}")
    } else {
        delimiter.to_string()
    };

    let mut out = String::new();
    let mut wrote_data = false;
    let mut rest = body;
    while !rest.is_empty() {
        let (line, ending, next) = split_first_sse_line(rest);
        if strip_sse_field(line, "data").is_some() {
            if !wrote_data {
                out.push_str("data: ");
                out.push_str(restored);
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
        out.push_str(restored);
    }

    out.push_str(&delimiter);
    out.into_bytes()
}

fn first_line_ending(text: &str) -> Option<&'static str> {
    let lf_index = text.as_bytes().iter().position(|byte| *byte == b'\n')?;
    if lf_index > 0 && text.as_bytes().get(lf_index - 1) == Some(&b'\r') {
        Some("\r\n")
    } else {
        Some("\n")
    }
}

fn split_first_sse_line(text: &str) -> (&str, &'static str, &str) {
    let Some(lf_index) = text.as_bytes().iter().position(|byte| *byte == b'\n') else {
        return (text, "", "");
    };
    if lf_index > 0 && text.as_bytes().get(lf_index - 1) == Some(&b'\r') {
        (&text[..lf_index - 1], "\r\n", &text[lf_index + 1..])
    } else {
        (&text[..lf_index], "\n", &text[lf_index + 1..])
    }
}

fn split_sse_trailing_delimiter(block: &str) -> (&str, &str) {
    if let Some(body) = block.strip_suffix("\r\n\r\n") {
        (body, "\r\n\r\n")
    } else if let Some(body) = block.strip_suffix("\n\n") {
        (body, "\n\n")
    } else {
        (block, "")
    }
}

#[derive(Debug, Clone)]
struct OutboundAdapterCompatMiddleware {
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<ProviderGatewayMeta>,
    skip: bool,
}

impl Middleware for OutboundAdapterCompatMiddleware {
    fn needs_outbound_stream(&self, _ctx: &PipelineContext) -> bool {
        false
    }

    fn on_outbound_body(&self, body: &mut Value, _ctx: &PipelineContext) -> Result<(), String> {
        if self.skip {
            return Ok(());
        }
        apply_outbound_adapter_compat_value(
            body,
            self.conversion_route,
            self.target_protocol,
            self.provider_meta.as_ref(),
        )
        .map_err(|error| error.message)
    }
}

fn enrich_gemini_upstream_request(
    context: &GatewayRuntimeContext,
    provider: &UpstreamProvider,
    request: &DebugHttpRequest,
    upstream_body: &[u8],
) -> Result<Vec<u8>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(upstream_body) else {
        return Ok(upstream_body.to_vec());
    };
    let Some(key) = gemini_shadow_session_key(provider, request, &value) else {
        return Ok(upstream_body.to_vec());
    };
    let changed = context.side_stores.enrich_gemini_request(&key, &mut value);
    if changed == 0 {
        return Ok(upstream_body.to_vec());
    }
    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize Gemini shadow enriched request body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: Some(upstream_body.to_vec()),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

fn check_lossy_conversion_policy(
    context: Option<&GatewayRuntimeContext>,
    request: &DebugHttpRequest,
    route: ConversionRoute,
    value: &Value,
) -> Result<Vec<String>, GatewayForwardError> {
    let issues = check_lossy_conversion(route, value);
    if issues.is_empty() {
        return Ok(Vec::new());
    }
    let warnings = issues
        .iter()
        .map(|issue| format!("{}: {}", issue.path, issue.message))
        .collect::<Vec<_>>();
    let enabled = context
        .map(|context| context.settings_snapshot().lossy_rejection_enabled)
        .unwrap_or(false);
    if !enabled || request_allows_lossy_conversion(request) {
        return Ok(warnings);
    }
    let message = warnings.join("; ");
    Err(GatewayForwardError {
        message: format!("Lossy protocol conversion rejected: {message}"),
        kind: GatewayFailureKind::RequestSchema,
        upstream_request_body: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

fn request_allows_lossy_conversion(request: &DebugHttpRequest) -> bool {
    header_value_ci(&request.headers, "x-allow-lossy").is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes"
        )
    })
}

fn gemini_shadow_session_key(
    provider: &UpstreamProvider,
    request: &DebugHttpRequest,
    body: &Value,
) -> Option<GeminiShadowSessionKey> {
    gateway_session_id_hint(request, body)
        .map(|session_id| GeminiShadowSessionKey::new(provider.id.clone(), session_id))
}

fn gateway_session_id_hint(request: &DebugHttpRequest, body: &Value) -> Option<String> {
    for header_name in [
        "x-ai-toolbox-session-id",
        "x-session-id",
        "x-conversation-id",
        "chatgpt-conversation-id",
        // Do not use chatgpt-account-id: account-level ids would share shadow store /
        // prompt_cache_key across concurrent sessions on the same account.
    ] {
        if let Some(value) =
            header_value_ci(&request.headers, header_name).filter(|value| !value.trim().is_empty())
        {
            return Some(value.trim().to_string());
        }
    }
    for pointer in [
        "/metadata/session_id",
        "/metadata/conversation_id",
        "/extra_body/session_id",
        "/previous_response_id",
        "/cachedContent",
    ] {
        if let Some(value) = body
            .pointer(pointer)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            return Some(value.trim().to_string());
        }
    }
    None
}

fn apply_openai_responses_prompt_cache_key_fallback(
    request: &DebugHttpRequest,
    body: &[u8],
) -> Result<Vec<u8>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(body.to_vec());
    };
    let Some(session_id) = gateway_session_id_hint(request, &value) else {
        return Ok(body.to_vec());
    };
    let Value::Object(object) = &mut value else {
        return Ok(body.to_vec());
    };
    let has_prompt_cache_key = object
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    if has_prompt_cache_key {
        return Ok(body.to_vec());
    }
    object.insert("prompt_cache_key".to_string(), Value::String(session_id));
    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize Responses prompt_cache_key fallback body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: Some(body.to_vec()),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

fn extract_nonempty_prompt_cache_key(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("prompt_cache_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
        })
}

/// Chat outbound strips `prompt_cache_key` by default. Reinject for allowlisted
/// providers only: explicit (pre-strip) > session hint. Never write `"default"`
/// or a random UUID. Does not overwrite meta `prompt_cache_key` string semantics.
fn apply_openai_chat_prompt_cache_key_reinject(
    request: &DebugHttpRequest,
    provider_meta: Option<&ProviderGatewayMeta>,
    body: &[u8],
    explicit_key: Option<String>,
) -> Result<Vec<u8>, GatewayForwardError> {
    if !should_send_openai_chat_prompt_cache_key(provider_meta) {
        return Ok(body.to_vec());
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(body.to_vec());
    };
    let has_prompt_cache_key = value
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    if has_prompt_cache_key {
        return Ok(body.to_vec());
    }
    let key = explicit_key
        .filter(|value| !value.trim().is_empty())
        .or_else(|| gateway_session_id_hint(request, &value));
    let Some(key) = key else {
        return Ok(body.to_vec());
    };
    let Value::Object(object) = &mut value else {
        return Ok(body.to_vec());
    };
    object.insert("prompt_cache_key".to_string(), Value::String(key));
    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize Chat prompt_cache_key reinject body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: Some(body.to_vec()),
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

fn should_send_openai_chat_prompt_cache_key(provider_meta: Option<&ProviderGatewayMeta>) -> bool {
    let Some(provider_type) = provider_meta
        .and_then(|meta| meta.provider_type.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return false;
    };
    let normalized = provider_type.to_ascii_lowercase().replace('_', "-");
    matches!(
        normalized.as_str(),
        "openai"
            | "openai-chat"
            | "kimi"
            | "kimi-coding"
            | "moonshot"
            | "moonshot-v1"
            | "moonshot-coding"
    )
}

fn header_value_ci<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[cfg(test)]
fn apply_outbound_adapter_compat(
    body: Vec<u8>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
) -> Result<Vec<u8>, GatewayForwardError> {
    apply_outbound_adapter_compat_for_provider(body, conversion_route, target_protocol, None)
}

#[cfg(test)]
fn apply_outbound_adapter_compat_for_provider_type(
    body: Vec<u8>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_type: &str,
) -> Result<Vec<u8>, GatewayForwardError> {
    let meta = ProviderGatewayMeta {
        provider_type: Some(provider_type.to_string()),
        ..ProviderGatewayMeta::default()
    };
    apply_outbound_adapter_compat_for_provider(body, conversion_route, target_protocol, Some(&meta))
}

#[cfg(test)]
fn apply_outbound_adapter_compat_for_provider(
    body: Vec<u8>,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<&ProviderGatewayMeta>,
) -> Result<Vec<u8>, GatewayForwardError> {
    let mut value =
        serde_json::from_slice::<Value>(&body).map_err(|error| GatewayForwardError {
            message: format!("Failed to parse upstream request body for outbound adapter: {error}"),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: Some(body.clone()),
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })?;
    apply_outbound_adapter_compat_value(
        &mut value,
        conversion_route,
        target_protocol,
        provider_meta,
    )?;

    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to serialize outbound adapter request body: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

fn apply_outbound_adapter_compat_value(
    value: &mut Value,
    conversion_route: Option<ConversionRoute>,
    target_protocol: AiProtocol,
    provider_meta: Option<&ProviderGatewayMeta>,
) -> Result<(), GatewayForwardError> {
    filter_private_outbound_fields(value, false);
    let provider_kind = ProviderBodyCompat::from_provider_meta(provider_meta, target_protocol);
    let reasoning_policy = ReasoningFieldPolicy::from_provider_meta(provider_meta);
    let inferred_codex_chat_reasoning;
    let codex_chat_reasoning =
        if let Some(config) = provider_meta.and_then(|meta| meta.codex_chat_reasoning.as_ref()) {
            Some(config)
        } else {
            inferred_codex_chat_reasoning =
                infer_codex_chat_reasoning_config(provider_meta, target_protocol, value);
            inferred_codex_chat_reasoning.as_ref()
        };

    apply_provider_body_compat_before_generic(value, target_protocol, provider_kind);
    if target_protocol == AiProtocol::OpenAiChat {
        apply_codex_chat_reasoning_config(value, codex_chat_reasoning);
    }

    if target_protocol == AiProtocol::OpenAiChat {
        // Anthropic (Claude Code) sources must keep instruction order: Codex's
        // `developer` instruction blocks are stable and safe to merge, Claude Code's
        // per-turn `<total_tokens>` reminders are not. See
        // `transformer/shared/system_messages.rs`.
        let placement = conversion_route.map_or(InstructionPlacement::MergeToHead, |route| {
            placement_for_protocol(route.source)
        });
        // An explicit provider-form opt-in wins over the vendor-derived default:
        // custom OpenAI Chat providers have no `codexChatReasoning` dialect, so
        // without it the generic cleanup would drop the client's effort.
        let preserve_reasoning_effort = provider_meta
            .and_then(|meta| meta.preserve_reasoning_effort)
            .unwrap_or_else(|| {
                should_preserve_chat_reasoning_effort(provider_kind, codex_chat_reasoning)
            });
        normalize_openai_chat_for_provider_compat(
            value,
            provider_kind,
            preserve_reasoning_effort,
            placement,
        );
    }

    if let Some(route) = conversion_route {
        if let Value::Object(object) = value {
            if route.source != AiProtocol::GeminiNative {
                if target_protocol == AiProtocol::OpenAiChat
                    || target_protocol == AiProtocol::OpenAiResponses
                {
                    remove_tool_controls_without_tools(
                        object,
                        &["tool_choice", "parallel_tool_calls"],
                    );
                } else if target_protocol == AiProtocol::AnthropicMessages {
                    remove_tool_controls_without_tools(object, &["tool_choice"]);
                }
            }
            if target_protocol == AiProtocol::AnthropicMessages {
                remove_anthropic_thinking_when_tool_choice_forces_tool_use(object);
            }
        }
    }

    apply_provider_body_compat_after_generic(value, target_protocol, provider_kind);
    if target_protocol == AiProtocol::OpenAiChat {
        apply_openai_chat_reasoning_field_policy(value, reasoning_policy);
        apply_deepseek_openai_chat_reasoning_policy_after_generic(value, provider_kind);
    }
    apply_predictive_unsupported_media_policy(value, provider_meta);
    if provider_kind == Some(ProviderBodyCompat::Ollama)
        && target_protocol == AiProtocol::OpenAiChat
    {
        let converted = convert_openai_chat_request_to_ollama_chat(std::mem::take(value));
        *value = converted;
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnthropicPlatform {
    Direct,
    Bedrock,
    Vertex,
    LongCat,
}

impl AnthropicPlatform {
    fn from_provider(provider: &UpstreamProvider) -> Option<Self> {
        if provider.target_protocol != AiProtocol::AnthropicMessages {
            return None;
        }
        // Prefer the shared ProviderBodyCompat normalization so long_cat / aws bedrock
        // aliases stay consistent across platform header injection and body adapters.
        match ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
        {
            Some(ProviderBodyCompat::AnthropicBedrock) => Some(Self::Bedrock),
            Some(ProviderBodyCompat::AnthropicVertex) => Some(Self::Vertex),
            Some(ProviderBodyCompat::Longcat) => Some(Self::LongCat),
            _ => {
                let normalized = provider
                    .meta
                    .provider_type
                    .as_deref()
                    .map(|value| value.trim().to_ascii_lowercase().replace(['_', ' '], "-"));
                match normalized.as_deref() {
                    Some("anthropic" | "claude" | "direct" | "claude-code") | None => {
                        // Unknown or empty providerType on Anthropic target: Direct semantics.
                        Some(Self::Direct)
                    }
                    Some("long-cat") => Some(Self::LongCat),
                    Some("bedrock" | "anthropic-bedrock" | "aws-bedrock") => Some(Self::Bedrock),
                    Some("vertex" | "anthropic-vertex" | "claude-vertex") => Some(Self::Vertex),
                    _ => Some(Self::Direct),
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningFieldPolicy {
    ReasoningContent,
    Reasoning,
    None,
    All,
}

impl ReasoningFieldPolicy {
    fn from_provider_meta(meta: Option<&ProviderGatewayMeta>) -> Self {
        if let Some(policy) =
            Self::from_meta_value(meta.and_then(|meta| meta.reasoning_field.as_deref()))
        {
            return policy;
        }
        match meta
            .and_then(|meta| meta.provider_type.as_deref())
            .map(|value| {
                value
                    .trim()
                    .to_ascii_lowercase()
                    .replace('_', "")
                    .replace('-', "")
            })
            .as_deref()
        {
            Some("openrouter" | "nanogpt") => Self::Reasoning,
            _ => Self::ReasoningContent,
        }
    }

    fn from_meta_value(value: Option<&str>) -> Option<Self> {
        match value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_ascii_lowercase().replace('-', "_"))
            .as_deref()
        {
            Some("reasoning") => Some(Self::Reasoning),
            Some("none") => Some(Self::None),
            Some("all") => Some(Self::All),
            Some("content" | "reasoning_content") => Some(Self::ReasoningContent),
            _ => None,
        }
    }
}

fn apply_provider_body_compat_before_generic(
    value: &mut Value,
    target_protocol: AiProtocol,
    provider_kind: Option<ProviderBodyCompat>,
) {
    let Value::Object(object) = value else {
        return;
    };

    match target_protocol {
        AiProtocol::OpenAiChat => {
            apply_openai_chat_provider_body_compat_before_generic(object, provider_kind);
        }
        AiProtocol::OpenAiResponses => {
            apply_openai_responses_provider_body_compat(object, provider_kind);
        }
        AiProtocol::AnthropicMessages => {
            apply_anthropic_provider_body_compat(object, provider_kind);
        }
        AiProtocol::GeminiNative => {
            apply_gemini_provider_body_compat(object, provider_kind);
        }
    }
}

fn apply_gemini_provider_body_compat(
    object: &mut serde_json::Map<String, Value>,
    provider_kind: Option<ProviderBodyCompat>,
) {
    if provider_kind != Some(ProviderBodyCompat::GeminiVertex) {
        return;
    }
    clear_gemini_vertex_function_ids(object);
}

fn clear_gemini_vertex_function_ids(object: &mut serde_json::Map<String, Value>) {
    let Some(contents) = object.get_mut("contents").and_then(Value::as_array_mut) else {
        return;
    };
    let mut tool_calls = Vec::new();
    for content in contents {
        let Some(parts) = content.get_mut("parts").and_then(Value::as_array_mut) else {
            continue;
        };
        if parts.iter().any(|part| part.get("functionCall").is_some()) {
            tool_calls = parts
                .iter()
                .filter_map(|part| part.get("functionCall"))
                .map(|call| {
                    (
                        call.get("id")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                            .map(ToString::to_string),
                        call.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    )
                })
                .collect();
        }
        reorder_gemini_vertex_function_responses(parts, &tool_calls);
        for part in parts {
            if let Some(function_call) = part.get_mut("functionCall").and_then(Value::as_object_mut)
            {
                function_call.remove("id");
            }
            if let Some(function_response) = part
                .get_mut("functionResponse")
                .and_then(Value::as_object_mut)
            {
                function_response.remove("id");
            }
        }
    }
}

fn reorder_gemini_vertex_function_responses(
    parts: &mut Vec<Value>,
    tool_calls: &[(Option<String>, String)],
) {
    if tool_calls.is_empty()
        || parts
            .iter()
            .filter(|part| part.get("functionResponse").is_some())
            .count()
            < 2
    {
        return;
    }
    let mut prefix = Vec::new();
    let mut groups: Vec<(Option<usize>, Vec<Value>)> = Vec::new();
    for part in std::mem::take(parts) {
        if part.get("functionResponse").is_some() {
            groups.push((None, vec![part]));
        } else if let Some((_, group)) = groups.last_mut() {
            // Keep Gemini 2.x marker/media parts attached to their result.
            group.push(part);
        } else {
            prefix.push(part);
        }
    }
    let mut pending_calls = tool_calls.iter().enumerate().collect::<Vec<_>>();
    for (order, group) in &mut groups {
        let Some(id) = group[0]
            .pointer("/functionResponse/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if let Some(position) = pending_calls
            .iter()
            .position(|(_, (call_id, _))| call_id.as_deref() == Some(id))
        {
            *order = Some(pending_calls.remove(position).0);
        }
    }
    // The transformer may already have removed synthetic IDs. Reserve native
    // matches first, then place anonymous results in the remaining call slots.
    for (order, group) in &mut groups {
        let result = &group[0]["functionResponse"];
        if result
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
        {
            continue;
        }
        let name = result
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(position) = pending_calls
            .iter()
            .position(|(_, (_, call_name))| call_name == name)
        {
            *order = Some(pending_calls.remove(position).0);
        }
    }
    groups.sort_by_key(|(order, _)| order.unwrap_or(usize::MAX));
    prefix.extend(groups.into_iter().flat_map(|(_, group)| group));
    *parts = prefix;
}

fn apply_provider_body_compat_after_generic(
    value: &mut Value,
    target_protocol: AiProtocol,
    provider_kind: Option<ProviderBodyCompat>,
) {
    let Value::Object(object) = value else {
        return;
    };

    if target_protocol == AiProtocol::OpenAiChat {
        apply_openai_chat_provider_body_compat_after_generic(object, provider_kind);
    }
}

fn apply_openai_chat_provider_body_compat_before_generic(
    object: &mut serde_json::Map<String, Value>,
    provider_kind: Option<ProviderBodyCompat>,
) {
    // `stream_options.reasoning_summary_delivery` is Codex/OpenAI-Responses-only;
    // never let it leak to Chat Completions upstreams.
    strip_reasoning_summary_delivery_stream_option(object);

    match provider_kind {
        Some(ProviderBodyCompat::DeepSeek) => {
            convert_response_format_json_schema_to_json_object(object);
            apply_deepseek_openai_chat_thinking_compat(object);
        }
        Some(ProviderBodyCompat::Moonshot) => {
            convert_response_format_json_schema_to_json_object(object);
            strip_moonshot_fixed_sampling_params(object);
            backfill_tool_call_reasoning_content(object);
        }
        Some(ProviderBodyCompat::Zai) => {
            convert_response_format_json_schema_to_json_object(object);
            extract_metadata_to_vendor_ids(object);
            ensure_vendor_request_id(object);
            force_tool_choice_auto(object);
            apply_zai_openai_chat_thinking_compat(object);
        }
        Some(ProviderBodyCompat::Doubao) => {
            extract_metadata_to_vendor_ids(object);
            ensure_vendor_request_id(object);
            apply_doubao_openai_chat_thinking_compat(object);
        }
        Some(ProviderBodyCompat::Xai) => {
            strip_xai_unsupported_openai_chat_fields(object);
        }
        Some(ProviderBodyCompat::ModelScope) => {
            object.remove("metadata");
        }
        Some(ProviderBodyCompat::Bailian) => {
            merge_consecutive_tool_call_messages(object);
        }
        Some(ProviderBodyCompat::Mimo) => {
            backfill_tool_call_reasoning_content(object);
        }
        Some(ProviderBodyCompat::OpenRouter) => {
            apply_openrouter_openai_chat_reasoning_effort(object);
        }
        Some(ProviderBodyCompat::Copilot) => {
            apply_copilot_model_normalization(object);
            strip_copilot_openai_chat_thinking_blocks(object);
            sanitize_copilot_openai_chat_orphan_tool_messages(object);
            // Copilot Chat Completions rejects `stop` on several backends (cc-switch 56df6513).
            object.remove("stop");
        }
        Some(
            ProviderBodyCompat::AnthropicBedrock
            | ProviderBodyCompat::AnthropicVertex
            | ProviderBodyCompat::Longcat
            | ProviderBodyCompat::GeminiVertex
            | ProviderBodyCompat::CodexOfficial
            | ProviderBodyCompat::Ollama
            | ProviderBodyCompat::OpenCodeGo,
        )
        | None => {}
    }
}

fn strip_moonshot_fixed_sampling_params(object: &mut serde_json::Map<String, Value>) {
    let Some(model) = object.get("model").and_then(Value::as_str) else {
        return;
    };
    let tail = model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .trim()
        .to_ascii_lowercase();
    let has_fixed_sampling = tail == "kimi-k2.6"
        || tail.starts_with("kimi-k2.7-code")
        || tail == "kimi-k3"
        || tail.starts_with("kimi-k3.");
    if has_fixed_sampling {
        for field in [
            "temperature",
            "top_p",
            "presence_penalty",
            "frequency_penalty",
        ] {
            object.remove(field);
        }
    }
}

fn apply_openai_chat_provider_body_compat_after_generic(
    object: &mut serde_json::Map<String, Value>,
    provider_kind: Option<ProviderBodyCompat>,
) {
    if provider_kind == Some(ProviderBodyCompat::Longcat) {
        normalize_longcat_message_content_arrays(object);
    }
}

fn apply_openai_responses_provider_body_compat(
    object: &mut serde_json::Map<String, Value>,
    provider_kind: Option<ProviderBodyCompat>,
) {
    if provider_kind == Some(ProviderBodyCompat::CodexOfficial) {
        apply_codex_official_responses_body_compat(object);
    }
    if provider_kind == Some(ProviderBodyCompat::Copilot) {
        apply_copilot_model_normalization(object);
        sanitize_copilot_responses_orphan_tool_outputs(object);
        normalize_copilot_responses_function_call_item_ids(object);
    }
    if matches!(
        provider_kind,
        Some(ProviderBodyCompat::Doubao | ProviderBodyCompat::ModelScope)
    ) {
        object.remove("metadata");
    }
}

fn apply_codex_official_responses_body_compat(object: &mut serde_json::Map<String, Value>) {
    object.insert("stream".to_string(), Value::Bool(true));
    object.insert("store".to_string(), Value::Bool(false));
    object.insert("parallel_tool_calls".to_string(), Value::Bool(true));
    object.remove("max_tokens");
    object.remove("max_completion_tokens");
    object.remove("metadata");
    // The ChatGPT Codex backend rejects `user` with a 400 Bad Request
    // (AxonHub 147e6791); Chat-source clients may still set it.
    object.remove("user");

    let include_value = object
        .entry("include".to_string())
        .or_insert_with(|| Value::Array(Vec::new()));
    match include_value {
        Value::Array(items) => {
            if !items
                .iter()
                .any(|item| item.as_str() == Some("reasoning.encrypted_content"))
            {
                items.push(Value::String("reasoning.encrypted_content".to_string()));
            }
        }
        _ => {
            *include_value = json!(["reasoning.encrypted_content"]);
        }
    }

    let reasoning = object
        .entry("reasoning".to_string())
        .or_insert_with(|| json!({}));
    if let Value::Object(reasoning_object) = reasoning {
        reasoning_object
            .entry("summary".to_string())
            .or_insert_with(|| Value::String("auto".to_string()));
    }
}

fn apply_copilot_model_normalization(object: &mut serde_json::Map<String, Value>) {
    let Some(model) = object
        .get("model")
        .and_then(Value::as_str)
        .and_then(normalize_to_copilot_model_id)
    else {
        return;
    };
    object.insert("model".to_string(), Value::String(model));
}

fn normalize_to_copilot_model_id(client_id: &str) -> Option<String> {
    let trimmed = client_id.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 8 || !bytes[..7].eq_ignore_ascii_case(b"claude-") {
        return None;
    }

    let has_one_m_suffix = ends_with_ascii_ci(bytes, b"[1m]") || ends_with_ascii_ci(bytes, b"-1m");
    if trimmed.contains('.') && !has_one_m_suffix {
        return None;
    }

    let (base, has_one_m_suffix) = split_copilot_one_m_suffix(trimmed);
    let stripped = strip_copilot_trailing_date(base);
    let dotted = dashes_to_dot_in_last_copilot_version(stripped);
    if dotted.is_none() && !has_one_m_suffix {
        return None;
    }

    let mut candidate = dotted.unwrap_or_else(|| stripped.to_string());
    if has_one_m_suffix {
        candidate.push_str("-1m");
    }
    (candidate != trimmed).then_some(candidate)
}

fn ends_with_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && haystack[haystack.len() - needle.len()..].eq_ignore_ascii_case(needle)
}

fn split_copilot_one_m_suffix(id: &str) -> (&str, bool) {
    let bytes = id.as_bytes();
    if ends_with_ascii_ci(bytes, b"[1m]") {
        return (&id[..bytes.len() - 4], true);
    }
    if ends_with_ascii_ci(bytes, b"-1m") {
        return (&id[..bytes.len() - 3], true);
    }
    (id, false)
}

fn strip_copilot_trailing_date(id: &str) -> &str {
    let Some(last_dash) = id.rfind('-') else {
        return id;
    };
    let suffix = &id[last_dash + 1..];
    if suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        &id[..last_dash]
    } else {
        id
    }
}

fn dashes_to_dot_in_last_copilot_version(id: &str) -> Option<String> {
    let last_dash = id.rfind('-')?;
    let last_segment = &id[last_dash + 1..];
    if last_segment.is_empty() || !last_segment.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let head = &id[..last_dash];
    let prev_dash = head.rfind('-')?;
    let prev_segment = &head[prev_dash + 1..];
    if prev_segment.is_empty() || !prev_segment.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(format!("{head}.{last_segment}"))
}

fn strip_copilot_openai_chat_thinking_blocks(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            continue;
        };
        if message_object.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(parts) = message_object
            .get_mut("content")
            .and_then(Value::as_array_mut)
        {
            parts.retain(|part| {
                !matches!(
                    part.get("type").and_then(Value::as_str),
                    Some("thinking" | "redacted_thinking")
                )
            });
            if parts.is_empty() {
                message_object.insert("content".to_string(), Value::String(String::new()));
            }
        }
    }
}

fn sanitize_copilot_openai_chat_orphan_tool_messages(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };

    let mut previous_assistant_tool_call_ids: HashSet<String> = HashSet::new();
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            previous_assistant_tool_call_ids.clear();
            continue;
        };
        match message_object.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                previous_assistant_tool_call_ids = message_object
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .map(|tool_calls| {
                        tool_calls
                            .iter()
                            .filter_map(|tool_call| tool_call.get("id").and_then(Value::as_str))
                            .filter(|id| !id.trim().is_empty())
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
            }
            Some("tool") => {
                let tool_call_id = message_object
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if tool_call_id.is_empty()
                    || !previous_assistant_tool_call_ids.contains(&tool_call_id)
                {
                    let content = chat_message_content_to_text(message_object.get("content"));
                    message_object.insert("role".to_string(), Value::String("user".to_string()));
                    message_object.remove("tool_call_id");
                    message_object.insert(
                        "content".to_string(),
                        Value::String(format!("[Tool result for {tool_call_id}]: {content}")),
                    );
                }
                previous_assistant_tool_call_ids.clear();
            }
            _ => {
                previous_assistant_tool_call_ids.clear();
            }
        }
    }
}

fn sanitize_copilot_responses_orphan_tool_outputs(object: &mut serde_json::Map<String, Value>) {
    let Some(input) = object.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };

    let mut known_call_ids = HashSet::new();
    for item in input.iter() {
        if item.get("type").and_then(Value::as_str) == Some("function_call") {
            if let Some(call_id) = item.get("call_id").and_then(Value::as_str) {
                known_call_ids.insert(call_id.to_string());
            }
        }
    }

    for item in input {
        let Some(item_object) = item.as_object_mut() else {
            continue;
        };
        if item_object.get("type").and_then(Value::as_str) != Some("function_call_output") {
            continue;
        }
        let call_id = item_object
            .get("call_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !call_id.is_empty() && known_call_ids.contains(&call_id) {
            continue;
        }
        let output = chat_message_content_to_text(item_object.get("output"));
        item_object.clear();
        item_object.insert("type".to_string(), Value::String("message".to_string()));
        item_object.insert("role".to_string(), Value::String("user".to_string()));
        item_object.insert(
            "content".to_string(),
            json!([{
                "type": "input_text",
                "text": format!("[Tool result for {call_id}]: {output}")
            }]),
        );
    }
}

fn normalize_copilot_responses_function_call_item_ids(object: &mut serde_json::Map<String, Value>) {
    for field in ["input", "output"] {
        let Some(items) = object.get_mut(field).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items {
            let Some(item_object) = item.as_object_mut() else {
                continue;
            };
            if item_object.get("type").and_then(Value::as_str) != Some("function_call") {
                continue;
            }
            let Some(call_id) = item_object
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|call_id| !call_id.trim().is_empty())
                .map(ToString::to_string)
            else {
                continue;
            };
            item_object.insert("id".to_string(), Value::String(call_id));
            if item_object
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(|name| name.trim().is_empty())
            {
                item_object.insert("name".to_string(), Value::String("function".to_string()));
            }
        }
    }
}

fn chat_message_content_to_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .or_else(|| part.get("content"))
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(value) => value
            .as_str()
            .map(ToString::to_string)
            .unwrap_or_else(|| value.to_string()),
        None => String::new(),
    }
}

fn convert_openai_chat_request_to_ollama_chat(value: Value) -> Value {
    let Value::Object(mut object) = value else {
        return value;
    };
    let model = object
        .remove("model")
        .unwrap_or(Value::String(String::new()));
    let stream = object.remove("stream");
    let messages = object
        .remove("messages")
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(openai_chat_message_to_ollama_message)
        .collect::<Vec<_>>();

    let mut ollama = serde_json::Map::new();
    ollama.insert("model".to_string(), model);
    ollama.insert("messages".to_string(), Value::Array(messages));
    if let Some(tools) = object.remove("tools") {
        ollama.insert("tools".to_string(), tools);
    }
    if let Some(Value::Bool(stream)) = stream {
        ollama.insert("stream".to_string(), Value::Bool(stream));
    } else {
        ollama.insert("stream".to_string(), Value::Bool(false));
    }
    if let Some(options) = ollama_options_from_openai_chat(&mut object) {
        ollama.insert("options".to_string(), options);
    }
    if let Some(format) = ollama_format_from_response_format(object.remove("response_format")) {
        ollama.insert("format".to_string(), format);
    }
    Value::Object(ollama)
}

fn openai_chat_message_to_ollama_message(message: Value) -> Option<Value> {
    let Value::Object(mut message_object) = message else {
        return None;
    };
    let role = message_object
        .remove("role")
        .and_then(|value| value.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "user".to_string());
    let content = message_object.remove("content");
    let mut ollama_message = serde_json::Map::new();
    ollama_message.insert("role".to_string(), Value::String(role));
    ollama_message.insert(
        "content".to_string(),
        Value::String(chat_message_content_to_text(content.as_ref())),
    );
    let images = ollama_images_from_chat_content(content.as_ref());
    if !images.is_empty() {
        ollama_message.insert("images".to_string(), Value::Array(images));
    }
    if let Some(reasoning) = first_reasoning_field_text(&message_object) {
        ollama_message.insert("thinking".to_string(), Value::String(reasoning));
    }
    if let Some(Value::Array(calls)) = message_object.remove("tool_calls") {
        let calls = calls
            .into_iter()
            .filter_map(|call| {
                let mut function = call.get("function")?.clone();
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    if let Ok(arguments) = serde_json::from_str::<Value>(arguments) {
                        function["arguments"] = arguments;
                    }
                }
                Some(json!({"function":function}))
            })
            .collect::<Vec<_>>();
        ollama_message.insert("tool_calls".to_string(), Value::Array(calls));
    }
    if let Some(name) = message_object
        .remove("name")
        .or_else(|| message_object.remove("tool_name"))
    {
        ollama_message.insert("tool_name".to_string(), name);
    }
    Some(Value::Object(ollama_message))
}

fn ollama_images_from_chat_content(content: Option<&Value>) -> Vec<Value> {
    let Some(Value::Array(parts)) = content else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|part| {
            let image_url = part.get("image_url")?;
            let url = match image_url {
                Value::String(url) => url.as_str(),
                Value::Object(object) => object.get("url").and_then(Value::as_str)?,
                _ => return None,
            };
            let trimmed = url.trim();
            if trimmed.is_empty() {
                return None;
            }
            let image = trimmed
                .strip_prefix("data:")
                .and_then(|data_url| data_url.split_once(',').map(|(_, data)| data))
                .unwrap_or(trimmed);
            (!image.trim().is_empty()).then(|| Value::String(image.to_string()))
        })
        .collect()
}

fn ollama_options_from_openai_chat(object: &mut serde_json::Map<String, Value>) -> Option<Value> {
    let mut options = serde_json::Map::new();
    for (source, target) in [
        ("temperature", "temperature"),
        ("top_p", "top_p"),
        ("top_k", "top_k"),
        ("seed", "seed"),
        ("frequency_penalty", "frequency_penalty"),
        ("presence_penalty", "presence_penalty"),
        ("max_tokens", "num_predict"),
        ("max_completion_tokens", "num_predict"),
    ] {
        if let Some(value) = object.remove(source) {
            options.insert(target.to_string(), value);
        }
    }
    if let Some(stop) = object.remove("stop").and_then(ollama_stop_value) {
        options.insert("stop".to_string(), stop);
    }
    (!options.is_empty()).then(|| Value::Object(options))
}

fn ollama_stop_value(value: Value) -> Option<Value> {
    match value {
        Value::String(stop) if !stop.trim().is_empty() => {
            Some(Value::Array(vec![Value::String(stop)]))
        }
        Value::Array(stops) => {
            let stops = stops
                .into_iter()
                .filter(|item| item.as_str().is_some_and(|text| !text.trim().is_empty()))
                .collect::<Vec<_>>();
            (!stops.is_empty()).then(|| Value::Array(stops))
        }
        _ => None,
    }
}

fn ollama_format_from_response_format(value: Option<Value>) -> Option<Value> {
    let Value::Object(mut object) = value? else {
        return None;
    };
    match object.get("type").and_then(Value::as_str) {
        Some("json_object") => Some(Value::String("json".to_string())),
        Some("json_schema") => object
            .remove("json_schema")
            .and_then(|value| value.get("schema").cloned())
            .or_else(|| object.remove("schema")),
        _ => None,
    }
}

fn apply_anthropic_provider_body_compat(
    object: &mut serde_json::Map<String, Value>,
    provider_kind: Option<ProviderBodyCompat>,
) {
    if provider_kind == Some(ProviderBodyCompat::Zai) {
        clamp_zai_anthropic_user_id(object);
    }
    if matches!(
        provider_kind,
        Some(
            ProviderBodyCompat::DeepSeek | ProviderBodyCompat::Moonshot | ProviderBodyCompat::Mimo
        )
    ) {
        normalize_anthropic_tool_thinking_history(object);
    }
    if provider_kind == Some(ProviderBodyCompat::DeepSeek) {
        strip_deepseek_disabled_thinking_effort(object);
    }
    if provider_kind.is_some_and(|kind| kind != ProviderBodyCompat::AnthropicBedrock) {
        filter_anthropic_native_tools(object);
    }
    match provider_kind {
        Some(ProviderBodyCompat::AnthropicBedrock) => {
            let has_web_search = object
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|tools| tools.iter().any(is_anthropic_native_web_search_tool));
            object.insert(
                "anthropic_version".to_string(),
                Value::String("bedrock-2023-05-31".to_string()),
            );
            if has_web_search {
                object.insert(
                    "anthropic_beta".to_string(),
                    json!(["web-search-2025-03-05"]),
                );
            }
            object.remove("model");
            object.remove("stream");
        }
        Some(ProviderBodyCompat::AnthropicVertex) => {
            object.insert(
                "anthropic_version".to_string(),
                Value::String("vertex-2023-10-16".to_string()),
            );
        }
        _ => {}
    }
}

fn filter_anthropic_native_tools(object: &mut serde_json::Map<String, Value>) {
    let Some(tools) = object.get_mut("tools").and_then(Value::as_array_mut) else {
        return;
    };
    tools.retain(|tool| !is_anthropic_native_web_search_tool(tool));
    if tools.is_empty() {
        object.remove("tools");
    }
}

fn is_anthropic_native_web_search_tool(tool: &Value) -> bool {
    tool.get("type")
        .and_then(Value::as_str)
        .is_some_and(|tool_type| {
            matches!(
                tool_type,
                "web_search_20250305" | "web_search_2025_03_05" | "web_search"
            )
        })
}

fn convert_response_format_json_schema_to_json_object(object: &mut serde_json::Map<String, Value>) {
    let Some(response_format) = object
        .get_mut("response_format")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if response_format.get("type").and_then(Value::as_str) != Some("json_schema") {
        return;
    }
    response_format.insert("type".to_string(), Value::String("json_object".to_string()));
    response_format.remove("json_schema");
}

fn apply_deepseek_openai_chat_thinking_compat(object: &mut serde_json::Map<String, Value>) {
    // Only inject thinking when the request expresses a reasoning intent.
    // Bare Chat requests without reasoning_effort must not force thinking on.
    let Some(effort) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    let thinking_disabled = is_reasoning_disabled_effort(&effort);
    object.insert(
        "thinking".to_string(),
        json!({ "type": if thinking_disabled { "disabled" } else { "enabled" } }),
    );

    if thinking_disabled {
        object.remove("reasoning_effort");
        strip_openai_chat_assistant_reasoning_fields(object);
        return;
    }

    if let Some(mapped) = map_deepseek_reasoning_effort(&effort) {
        object.insert(
            "reasoning_effort".to_string(),
            Value::String(mapped.to_string()),
        );
    }
}

fn apply_zai_openai_chat_thinking_compat(object: &mut serde_json::Map<String, Value>) {
    let Some(effort) = object.get("reasoning_effort").and_then(Value::as_str) else {
        return;
    };
    object.insert(
        "thinking".to_string(),
        json!({ "type": if is_reasoning_disabled_effort(effort) { "disabled" } else { "enabled" } }),
    );
}

fn apply_doubao_openai_chat_thinking_compat(object: &mut serde_json::Map<String, Value>) {
    let Some(effort) = object.get("reasoning_effort").and_then(Value::as_str) else {
        return;
    };
    object.insert(
        "thinking".to_string(),
        json!({ "type": if is_reasoning_disabled_effort(effort) { "disabled" } else { "enabled" } }),
    );
}

fn is_reasoning_disabled_effort(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "none" | "off" | "disabled"
    )
}

fn map_deepseek_reasoning_effort(value: &str) -> Option<&'static str> {
    let normalized = value.trim().to_ascii_lowercase();
    if is_reasoning_disabled_effort(&normalized) {
        return None;
    }
    match normalized.as_str() {
        "minimal" | "low" => Some("low"),
        "max" => Some("max"),
        _ => Some("high"),
    }
}

fn apply_openrouter_openai_chat_reasoning_effort(object: &mut serde_json::Map<String, Value>) {
    let Some(effort) = object
        .remove("reasoning_effort")
        .and_then(|value| value.as_str().map(map_openrouter_reasoning_effort))
        .flatten()
    else {
        return;
    };

    match object.get_mut("reasoning").and_then(Value::as_object_mut) {
        Some(reasoning) => {
            reasoning.insert("effort".to_string(), Value::String(effort.to_string()));
        }
        None => {
            object.insert("reasoning".to_string(), json!({ "effort": effort }));
        }
    }
}

fn map_openrouter_reasoning_effort(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "max" | "xhigh" => Some("xhigh"),
        "high" => Some("high"),
        "medium" => Some("medium"),
        "low" => Some("low"),
        "minimal" => Some("minimal"),
        "none" | "off" | "disabled" => Some("none"),
        _ => None,
    }
}

fn apply_predictive_unsupported_media_policy(
    value: &mut Value,
    provider_meta: Option<&ProviderGatewayMeta>,
) {
    let Some(meta) = provider_meta else {
        return;
    };
    if !should_predictively_replace_media(value, meta) {
        return;
    }
    replace_unsupported_image_parts(value);
    strip_non_image_media_parts(value);
}

fn should_predictively_replace_media(value: &Value, meta: &ProviderGatewayMeta) -> bool {
    if !value_contains_image_parts(value) && !value_contains_non_image_media_parts(value) {
        return false;
    }

    match normalized_image_input_policy(meta.image_input_policy.as_deref()).as_deref() {
        Some("preserve" | "keep" | "vision" | "multimodal" | "image" | "images") => {
            return false;
        }
        Some("strip" | "replace" | "text_only" | "textonly" | "unsupported") => return true,
        Some("auto") | None => {}
        Some(_) => {}
    }

    let Some(model) = value
        .get("model")
        .and_then(Value::as_str)
        .map(normalize_model_id_for_media_policy)
        .filter(|model| !model.is_empty())
    else {
        return false;
    };

    if model_list_contains(&meta.image_capable_models, &model) {
        return false;
    }
    if model_list_contains(&meta.text_only_models, &model) {
        return true;
    }

    meta.allow_text_only_model_heuristic && known_text_only_model(&model)
}

fn normalized_image_input_policy(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase().replace(['-', ' '], "_"))
}

fn model_list_contains(models: &[String], normalized_model: &str) -> bool {
    models
        .iter()
        .map(|model| normalize_model_id_for_media_policy(model))
        .any(|model| {
            model == normalized_model || model.rsplit('/').next() == Some(normalized_model)
        })
}

fn known_text_only_model(model: &str) -> bool {
    let normalized = normalize_model_id_for_media_policy(model);
    let tail = normalized.rsplit('/').next().unwrap_or(normalized.as_str());

    // Exact tails only for glm-5.x so a future multimodal glm-5.2v is not stripped
    // by a prefix match (cc-switch 52534618 / Volcano GLM 5.2).
    const EXACT_TAILS: &[&str] = &[
        "ark-code-latest",
        "deepseek-chat",
        "deepseek-reasoner",
        "deepseek-v4-flash",
        "deepseek-v4-pro",
        "glm-5.1",
        "glm-5.2",
        "kat-coder",
        "kat-coder-pro",
        "kat-coder-pro v1",
        "kat-coder-pro v2",
        "kat-coder-pro-v1",
        "kat-coder-pro-v2",
        "ling-2.5-1t",
        "longcat-flash-chat",
        "mimo-v2.5-pro",
        "us.deepseek.r1-v1",
    ];
    const TAIL_PREFIXES: &[&str] = &["minimax-m2.7", "qwen3-coder", "step-3.5-flash"];

    EXACT_TAILS.contains(&tail) || TAIL_PREFIXES.iter().any(|prefix| tail.starts_with(prefix))
}

fn normalize_model_id_for_media_policy(model: &str) -> String {
    model
        .trim()
        .trim_end_matches("[1M]")
        .trim_end_matches("[1m]")
        .trim()
        .to_ascii_lowercase()
}

fn value_contains_image_parts(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            if unsupported_image_replacement(value).is_some() {
                return true;
            }
            object.values().any(value_contains_image_parts)
        }
        Value::Array(items) => items.iter().any(value_contains_image_parts),
        _ => false,
    }
}

fn normalize_deepseek_openai_chat_reasoning_history(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            continue;
        };
        if message_object.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if assistant_message_has_tool_calls(message_object) {
            let reasoning_text = first_reasoning_field_text(message_object)
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| "tool call".to_string());
            message_object.insert(
                "reasoning_content".to_string(),
                Value::String(reasoning_text),
            );
            message_object.remove("reasoning");
        } else {
            message_object.remove("reasoning_content");
            message_object.remove("reasoning");
        }
    }
}

fn strip_openai_chat_assistant_reasoning_fields(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            continue;
        };
        if message_object.get("role").and_then(Value::as_str) == Some("assistant") {
            message_object.remove("reasoning_content");
            message_object.remove("reasoning");
        }
    }
}

fn assistant_message_has_tool_calls(message_object: &serde_json::Map<String, Value>) -> bool {
    message_object
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|tool_calls| !tool_calls.is_empty())
}

fn first_reasoning_field_text(message_object: &serde_json::Map<String, Value>) -> Option<String> {
    for field in ["reasoning_content", "reasoning"] {
        if let Some(text) = message_object
            .get(field)
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
        {
            return Some(text.to_string());
        }
    }
    for field in ["reasoning_content", "reasoning"] {
        if let Some(text) = message_object.get(field).and_then(Value::as_str) {
            return Some(text.to_string());
        }
    }
    None
}

fn apply_openai_chat_reasoning_field_policy(value: &mut Value, policy: ReasoningFieldPolicy) {
    let Value::Object(object) = value else {
        return;
    };
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            continue;
        };
        if message_object.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let reasoning_text = first_reasoning_field_text(message_object);
        match policy {
            ReasoningFieldPolicy::ReasoningContent => {
                if let Some(text) = reasoning_text {
                    message_object.insert("reasoning_content".to_string(), Value::String(text));
                }
                message_object.remove("reasoning");
            }
            ReasoningFieldPolicy::Reasoning => {
                message_object.remove("reasoning_content");
                if let Some(text) = reasoning_text {
                    message_object.insert("reasoning".to_string(), Value::String(text));
                }
            }
            ReasoningFieldPolicy::None => {
                message_object.remove("reasoning_content");
                message_object.remove("reasoning");
            }
            ReasoningFieldPolicy::All => {
                if let Some(text) = reasoning_text {
                    message_object
                        .insert("reasoning_content".to_string(), Value::String(text.clone()));
                    message_object.insert("reasoning".to_string(), Value::String(text));
                }
            }
        }
    }
}

fn apply_deepseek_openai_chat_reasoning_policy_after_generic(
    value: &mut Value,
    provider_kind: Option<ProviderBodyCompat>,
) {
    if provider_kind != Some(ProviderBodyCompat::DeepSeek) {
        return;
    }
    let Value::Object(object) = value else {
        return;
    };
    let thinking_disabled = object
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|thinking_type| thinking_type == "disabled");
    if thinking_disabled {
        strip_openai_chat_assistant_reasoning_fields(object);
    } else {
        normalize_deepseek_openai_chat_reasoning_history(object);
    }
}

fn extract_metadata_to_vendor_ids(object: &mut serde_json::Map<String, Value>) {
    let metadata = object.remove("metadata");
    let Some(metadata_object) = metadata.and_then(|metadata| metadata.as_object().cloned()) else {
        return;
    };
    for (metadata_key, vendor_key) in [("user_id", "user_id"), ("request_id", "request_id")] {
        if let Some(value) = metadata_object
            .get(metadata_key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            object.insert(vendor_key.to_string(), Value::String(value.to_string()));
        }
    }
}

fn ensure_vendor_request_id(object: &mut serde_json::Map<String, Value>) {
    let has_request_id = object
        .get("request_id")
        .and_then(Value::as_str)
        .is_some_and(|request_id| !request_id.trim().is_empty());
    if has_request_id {
        return;
    }

    let timestamp_ms = chrono::Utc::now().timestamp_millis();
    object.insert(
        "request_id".to_string(),
        Value::String(format!("req_{timestamp_ms}")),
    );
}

/// GLM/Zai's Anthropic-compatible endpoint validates `metadata.user_id` as
/// 6-128 characters (HTTP 1214). Clients like Claude Code send a ~150-char
/// JSON blob here; clamp long values to 128 chars and drop short ones so the
/// request is accepted without losing the field entirely. Operates in place
/// on the Anthropic body (the field stays under `metadata.user_id`).
fn clamp_zai_anthropic_user_id(object: &mut serde_json::Map<String, Value>) {
    let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(user_id) = metadata.get("user_id").and_then(Value::as_str) else {
        return;
    };
    let char_count = user_id.chars().count();
    if (MIN_ZAI_USER_ID_LEN..=MAX_ZAI_USER_ID_LEN).contains(&char_count) {
        return;
    }
    if char_count > MAX_ZAI_USER_ID_LEN {
        let clamped: String = user_id.chars().take(MAX_ZAI_USER_ID_LEN).collect();
        metadata.insert("user_id".to_string(), Value::String(clamped));
    } else {
        // Below the minimum: drop rather than emit a value the upstream rejects.
        metadata.remove("user_id");
    }
}

/// GLM/Zai accept `user_id` values of 6-128 characters (error 1214).
const MIN_ZAI_USER_ID_LEN: usize = 6;
const MAX_ZAI_USER_ID_LEN: usize = 128;

fn force_tool_choice_auto(object: &mut serde_json::Map<String, Value>) {
    if object.get("tool_choice").is_some() {
        object.insert("tool_choice".to_string(), Value::String("auto".to_string()));
    }
}

fn strip_xai_unsupported_openai_chat_fields(object: &mut serde_json::Map<String, Value>) {
    let Some(model) = object
        .get("model")
        .and_then(Value::as_str)
        .map(normalize_xai_chat_model_id)
    else {
        return;
    };
    if matches!(model.as_str(), "grok-4.5" | "grok-4") {
        for field in [
            "reasoning_effort",
            "presence_penalty",
            "frequency_penalty",
            "stop",
        ] {
            object.remove(field);
        }
    } else if matches!(model.as_str(), "grok-3" | "grok-3-mini")
        || (model.starts_with("grok-4") && !model.contains("non-reasoning"))
    {
        // All grok-4.x reasoning variants (except explicit *-non-reasoning) reject
        // presence_penalty, frequency_penalty and stop (AxonHub eb020516).
        for field in ["presence_penalty", "frequency_penalty", "stop"] {
            object.remove(field);
        }
    }
}

/// Strip provider prefix (`xai/grok-4.5` → `grok-4.5`) and lowercase for Chat xAI scrub matching.
fn normalize_xai_chat_model_id(model: &str) -> String {
    let mut model = model.trim();
    if let Some(idx) = model.rfind('/') {
        model = model[idx + 1..].trim();
    }
    model.to_ascii_lowercase()
}

fn backfill_tool_call_reasoning_content(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            continue;
        };
        let is_assistant_tool_call = message_object.get("role").and_then(Value::as_str)
            == Some("assistant")
            && message_object
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|tool_calls| !tool_calls.is_empty());
        if !is_assistant_tool_call {
            continue;
        }
        let has_reasoning = message_object
            .get("reasoning_content")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
        if !has_reasoning {
            message_object.insert(
                "reasoning_content".to_string(),
                Value::String("tool call".to_string()),
            );
        }
    }
}

fn normalize_longcat_message_content_arrays(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(message_object) = message.as_object_mut() else {
            continue;
        };
        let content = message_object.remove("content");
        let normalized = match content {
            Some(Value::Array(parts)) => Value::Array(parts),
            Some(Value::String(text)) => json!([{ "type": "text", "text": text }]),
            Some(Value::Null) | None => json!([{ "type": "text", "text": "" }]),
            Some(Value::Object(object)) => Value::Array(vec![Value::Object(object)]),
            Some(other) => json!([{ "type": "text", "text": other.to_string() }]),
        };
        message_object.insert("content".to_string(), normalized);
    }
}

fn merge_consecutive_tool_call_messages(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    if messages.len() < 2 {
        return;
    }

    let mut merged_messages = Vec::with_capacity(messages.len());
    let mut pending: Option<Value> = None;

    for message in std::mem::take(messages) {
        if is_bailian_mergeable_tool_call_message(&message) {
            if let Some(pending_message) = pending.as_mut() {
                let additional_tool_calls = message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if let Some(pending_tool_calls) = pending_message
                    .get_mut("tool_calls")
                    .and_then(Value::as_array_mut)
                {
                    pending_tool_calls.extend(additional_tool_calls);
                }
            } else {
                pending = Some(message);
            }
            continue;
        }

        if let Some(pending_message) = pending.take() {
            merged_messages.push(pending_message);
        }
        merged_messages.push(message);
    }

    if let Some(pending_message) = pending {
        merged_messages.push(pending_message);
    }

    *messages = merged_messages;
}

fn is_bailian_mergeable_tool_call_message(message: &Value) -> bool {
    let Some(object) = message.as_object() else {
        return false;
    };
    if object.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    if !object
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|tool_calls| !tool_calls.is_empty())
    {
        return false;
    }
    for field in [
        "tool_call_id",
        "name",
        "message_index",
        "tool_call_name",
        "tool_call_is_error",
        "refusal",
        "reasoning_content",
        "reasoning",
        "reasoning_signature",
        "redacted_reasoning_content",
        "cache_control",
    ] {
        if object
            .get(field)
            .is_some_and(|value| !value_is_empty_chat_payload(value))
        {
            return false;
        }
    }
    object
        .get("content")
        .is_none_or(value_is_empty_chat_payload)
}

fn normalize_anthropic_tool_thinking_history(object: &mut serde_json::Map<String, Value>) {
    let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        if !content
            .iter()
            .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
        {
            continue;
        }

        let mut has_thinking = false;
        for block in content.iter_mut() {
            match block.get("type").and_then(Value::as_str) {
                Some("thinking") => {
                    let has_non_empty_thinking = block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty());
                    if let Some(block_object) = block.as_object_mut() {
                        block_object.remove("signature");
                        if !has_non_empty_thinking {
                            block_object.insert(
                                "thinking".to_string(),
                                Value::String("tool call".to_string()),
                            );
                        }
                    }
                    has_thinking = true;
                }
                Some("redacted_thinking") => {
                    *block = json!({
                        "type": "thinking",
                        "thinking": "[redacted thinking]"
                    });
                    has_thinking = true;
                }
                _ => {}
            }
        }

        if !has_thinking {
            content.insert(
                0,
                json!({
                    "type": "thinking",
                    "thinking": "tool call"
                }),
            );
        }
    }
}

fn strip_deepseek_disabled_thinking_effort(object: &mut serde_json::Map<String, Value>) {
    let thinking_type = object
        .get("thinking")
        .and_then(|thinking| thinking.get("type"))
        .and_then(Value::as_str);
    if thinking_type != Some("disabled") {
        return;
    }

    let should_remove_output_config = object
        .get_mut("output_config")
        .and_then(Value::as_object_mut)
        .is_some_and(|output_config| {
            output_config.remove("effort");
            output_config.is_empty()
        });
    if should_remove_output_config {
        object.remove("output_config");
    }
    object.remove("reasoning_effort");
}

fn normalize_openai_chat_for_provider_compat(
    value: &mut Value,
    provider_kind: Option<ProviderBodyCompat>,
    preserve_reasoning_effort: bool,
    placement: InstructionPlacement,
) {
    let Value::Object(object) = value else {
        return;
    };

    for field in ["verbosity", "prompt_cache_key"] {
        object.remove(field);
    }
    if provider_kind != Some(ProviderBodyCompat::DeepSeek) && !preserve_reasoning_effort {
        object.remove("reasoning_effort");
    }

    sanitize_openai_chat_tools(object);
    if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
        sanitize_openai_chat_messages(messages, placement);
    }
}

fn sanitize_openai_chat_tools(object: &mut serde_json::Map<String, Value>) {
    let mut should_remove_tools = false;
    if let Some(Value::Array(tools)) = object.get_mut("tools") {
        tools.retain(is_supported_openai_chat_tool);
        for tool in tools.iter_mut() {
            if let Value::Object(tool_object) = tool {
                tool_object.remove("response_custom_tool");
            }
        }
        should_remove_tools = tools.is_empty();
    }
    if should_remove_tools {
        object.remove("tools");
    }
}

fn is_supported_openai_chat_tool(tool: &Value) -> bool {
    tool.get("type").and_then(Value::as_str) == Some("function")
        && tool
            .pointer("/function/name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.trim().is_empty())
}

fn sanitize_openai_chat_messages(messages: &mut Vec<Value>, placement: InstructionPlacement) {
    let mut removed_tool_call_ids = Vec::new();
    let mut filtered_messages = Vec::with_capacity(messages.len());

    for mut message in std::mem::take(messages) {
        if is_removed_tool_result_message(&message, &removed_tool_call_ids) {
            continue;
        }

        if let Value::Object(object) = &mut message {
            if object.get("role").and_then(Value::as_str) == Some("developer") {
                object.insert("role".to_string(), Value::String("system".to_string()));
            }
            if object.get("role").and_then(Value::as_str) == Some("system") {
                flatten_system_text_parts(object);
            }
            sanitize_openai_chat_tool_calls(object, &mut removed_tool_call_ids);
            if should_drop_empty_assistant_message(object) {
                continue;
            }
        }

        filtered_messages.push(message);
    }

    *messages = normalize_chat_system_messages(filtered_messages, placement);
}

fn is_removed_tool_result_message(message: &Value, removed_tool_call_ids: &[String]) -> bool {
    message.get("role").and_then(Value::as_str) == Some("tool")
        && message
            .get("tool_call_id")
            .and_then(Value::as_str)
            .is_some_and(|tool_call_id| {
                removed_tool_call_ids
                    .iter()
                    .any(|removed_id| removed_id == tool_call_id)
            })
}

fn flatten_system_text_parts(object: &mut serde_json::Map<String, Value>) {
    let Some(parts) = object.get("content").and_then(Value::as_array) else {
        return;
    };
    let texts = parts
        .iter()
        .filter_map(openai_chat_part_text)
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>();
    if !texts.is_empty() {
        object.insert("content".to_string(), Value::String(texts.join("\n\n")));
    }
}

fn openai_chat_part_text(part: &Value) -> Option<String> {
    if let Some(text) = part.as_str() {
        return Some(text.to_string());
    }
    let part_type = part.get("type").and_then(Value::as_str)?;
    if matches!(part_type, "text" | "input_text" | "output_text") {
        return part
            .get("text")
            .and_then(Value::as_str)
            .map(ToString::to_string);
    }
    None
}

fn sanitize_openai_chat_tool_calls(
    object: &mut serde_json::Map<String, Value>,
    removed_tool_call_ids: &mut Vec<String>,
) {
    let mut should_remove_tool_calls = false;
    if let Some(Value::Array(tool_calls)) = object.get_mut("tool_calls") {
        for tool_call in tool_calls.iter_mut() {
            strip_google_thought_signature_extra_content(tool_call);
            normalize_openai_chat_tool_call_arguments(tool_call);
        }
        tool_calls.retain(|tool_call| {
            if is_supported_openai_chat_tool_call(tool_call) {
                return true;
            }
            record_removed_tool_call_ids(tool_call, removed_tool_call_ids);
            false
        });
        should_remove_tool_calls = tool_calls.is_empty();
    }
    if should_remove_tool_calls {
        object.remove("tool_calls");
    }
}

fn strip_google_thought_signature_extra_content(tool_call: &mut Value) {
    let Some(tool_call_object) = tool_call.as_object_mut() else {
        return;
    };

    for key in ["thought_signature", "thoughtSignature"] {
        if tool_call_object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|signature| !signature.trim().is_empty())
        {
            tool_call_object.remove(key);
        }
    }
    if google_object_has_signature(tool_call_object.get("google")) {
        tool_call_object.remove("google");
    }
    for key in ["extra_content", "extraContent"] {
        if google_extra_content_has_signature(tool_call_object.get(key)) {
            tool_call_object.remove(key);
        }
    }
    for key in ["extra_fields", "extraFields"] {
        let has_signature = tool_call_object
            .get(key)
            .and_then(Value::as_object)
            .and_then(|extra_fields| {
                extra_fields
                    .get("extra_content")
                    .or_else(|| extra_fields.get("extraContent"))
            })
            .is_some_and(|extra_content| google_extra_content_has_signature(Some(extra_content)));
        if has_signature {
            tool_call_object.remove(key);
        }
    }
}

fn google_extra_content_has_signature(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_object)
        .and_then(|object| object.get("google"))
        .is_some_and(|google| google_object_has_signature(Some(google)))
}

fn google_object_has_signature(value: Option<&Value>) -> bool {
    value.and_then(Value::as_object).is_some_and(|google| {
        google
            .get("thought_signature")
            .or_else(|| google.get("thoughtSignature"))
            .and_then(Value::as_str)
            .is_some_and(|signature| !signature.trim().is_empty())
    })
}

fn normalize_openai_chat_tool_call_arguments(tool_call: &mut Value) {
    let Some(function) = tool_call.get_mut("function").and_then(Value::as_object_mut) else {
        return;
    };
    let has_non_empty_arguments = function
        .get("arguments")
        .and_then(Value::as_str)
        .is_some_and(|arguments| !arguments.trim().is_empty());
    if !has_non_empty_arguments {
        function.insert("arguments".to_string(), Value::String("{}".to_string()));
    }
}

fn is_supported_openai_chat_tool_call(tool_call: &Value) -> bool {
    tool_call.get("type").and_then(Value::as_str) == Some("function")
        && tool_call.get("response_custom_tool_call").is_none()
        && tool_call
            .pointer("/function/name")
            .and_then(Value::as_str)
            .is_some_and(|name| !name.trim().is_empty())
}

fn record_removed_tool_call_ids(tool_call: &Value, removed_tool_call_ids: &mut Vec<String>) {
    for pointer in ["/id", "/response_custom_tool_call/call_id"] {
        if let Some(id) = tool_call.pointer(pointer).and_then(Value::as_str) {
            if !removed_tool_call_ids
                .iter()
                .any(|removed_id| removed_id == id)
            {
                removed_tool_call_ids.push(id.to_string());
            }
        }
    }
}

fn should_drop_empty_assistant_message(object: &serde_json::Map<String, Value>) -> bool {
    if object.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    if object.get("tool_calls").is_some() {
        return false;
    }
    for field in ["content", "refusal", "reasoning_content", "reasoning"] {
        if object
            .get(field)
            .is_some_and(|value| !value_is_empty_chat_payload(value))
        {
            return false;
        }
    }
    true
}

fn apply_codex_chat_reasoning_config(value: &mut Value, config: Option<&CodexChatReasoningMeta>) {
    let Some(config) = config else {
        return;
    };
    let Value::Object(object) = value else {
        return;
    };
    let Some(reasoning_enabled) = codex_chat_reasoning_requested(object) else {
        return;
    };
    let supports_effort = config.supports_effort.unwrap_or(false);
    let supports_thinking = config.supports_thinking.unwrap_or(false) || supports_effort;

    if supports_thinking {
        match normalized_meta_string(config.thinking_param.as_deref())
            .unwrap_or_else(|| "thinking".to_string())
            .as_str()
        {
            "thinking" => {
                object.insert(
                    "thinking".to_string(),
                    json!({ "type": if reasoning_enabled { "enabled" } else { "disabled" } }),
                );
            }
            "enable_thinking" => {
                object.insert(
                    "enable_thinking".to_string(),
                    Value::Bool(reasoning_enabled),
                );
            }
            "reasoning_split" => {
                object.insert(
                    "reasoning_split".to_string(),
                    Value::Bool(reasoning_enabled),
                );
            }
            "none" | "" => {}
            _ => {}
        }
    }

    let effort_param = normalized_meta_string(config.effort_param.as_deref())
        .unwrap_or_else(|| "reasoning_effort".to_string());
    if !reasoning_enabled {
        object.remove("reasoning_effort");
        if effort_param == "reasoning.effort" {
            object.insert("reasoning".to_string(), json!({ "effort": "none" }));
        }
        return;
    }
    if !supports_effort {
        object.remove("reasoning_effort");
        return;
    }
    let Some(effort) = codex_chat_reasoning_effort(object) else {
        return;
    };
    let Some(mapped) = map_codex_chat_reasoning_effort(
        &effort,
        normalized_meta_string(config.effort_value_mode.as_deref()).as_deref(),
    ) else {
        object.remove("reasoning_effort");
        return;
    };
    match effort_param.as_str() {
        "reasoning_effort" => {
            object.insert(
                "reasoning_effort".to_string(),
                Value::String(mapped.to_string()),
            );
            object.remove("reasoning");
        }
        "reasoning.effort" => {
            object.remove("reasoning_effort");
            object.insert("reasoning".to_string(), json!({ "effort": mapped }));
        }
        _ => {
            object.remove("reasoning_effort");
        }
    }
}

fn infer_codex_chat_reasoning_config(
    provider_meta: Option<&ProviderGatewayMeta>,
    target_protocol: AiProtocol,
    value: &Value,
) -> Option<CodexChatReasoningMeta> {
    if target_protocol != AiProtocol::OpenAiChat {
        return None;
    }
    let provider_meta = provider_meta?;
    let object = value.as_object()?;
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let provider_type = provider_meta
        .provider_type
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let api_format = provider_meta
        .api_format
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let platform = format!("{provider_type} {api_format}");

    if platform.contains("openrouter") {
        return Some(CodexChatReasoningMeta {
            supports_thinking: Some(false),
            supports_effort: Some(true),
            thinking_param: Some("none".to_string()),
            effort_param: Some("reasoning.effort".to_string()),
            effort_value_mode: Some("openrouter".to_string()),
            output_format: Some("auto".to_string()),
        });
    }

    if platform.contains("siliconflow") {
        return Some(CodexChatReasoningMeta {
            supports_thinking: Some(true),
            supports_effort: Some(false),
            thinking_param: Some("enable_thinking".to_string()),
            effort_param: Some("none".to_string()),
            effort_value_mode: None,
            output_format: Some("reasoning_content".to_string()),
        });
    }

    if platform.contains("deepseek") {
        return Some(CodexChatReasoningMeta {
            supports_thinking: Some(true),
            supports_effort: Some(true),
            thinking_param: Some("thinking".to_string()),
            effort_param: Some("reasoning_effort".to_string()),
            effort_value_mode: Some("deepseek".to_string()),
            output_format: Some("reasoning_content".to_string()),
        });
    }

    // StepFun tiers (vendor reasoning guide plus both model pages):
    // step-3.5-flash-2603 supports low/high, step-3.7-flash supports
    // low/medium/high (vendor default medium), and the suffix-less
    // step-3.5-flash exposes no effort. 2603 keeps the low_high collapsing
    // map; 3.7-flash passes the effort through verbatim because reusing
    // low_high would collapse medium into high and create a tier with no wire
    // difference. No StepFun model exposes a thinking switch, so thinking_param
    // stays none. The rule stays in this inference table: a provider-wide
    // codexChatReasoning declaration would lose the per-model gating
    // (cc-switch 3f75bbdf).
    if platform.contains("stepfun") {
        return Some(CodexChatReasoningMeta {
            supports_thinking: Some(true),
            supports_effort: Some(model.contains("2603") || model.contains("step-3.7-flash")),
            thinking_param: Some("none".to_string()),
            effort_param: Some("reasoning_effort".to_string()),
            effort_value_mode: Some(
                if model.contains("2603") {
                    "low_high"
                } else {
                    "passthrough"
                }
                .to_string(),
            ),
            output_format: Some("reasoning".to_string()),
        });
    }

    if platform.contains("kimi") || platform.contains("moonshot") {
        return Some(thinking_only_codex_chat_reasoning_config(
            "thinking",
            "reasoning_content",
        ));
    }

    if platform.contains("glm")
        || platform.contains("zhipu")
        || platform.contains("z.ai")
        || platform.contains("zai")
    {
        return Some(thinking_only_codex_chat_reasoning_config(
            "thinking",
            "reasoning_content",
        ));
    }

    if platform.contains("qwen") || platform.contains("dashscope") || platform.contains("bailian") {
        return Some(thinking_only_codex_chat_reasoning_config(
            "enable_thinking",
            "reasoning_content",
        ));
    }

    if platform.contains("minimax") {
        return Some(thinking_only_codex_chat_reasoning_config(
            "reasoning_split",
            "reasoning_details",
        ));
    }

    if platform.contains("mimo") {
        return Some(thinking_only_codex_chat_reasoning_config(
            "thinking",
            "reasoning_content",
        ));
    }

    None
}

fn thinking_only_codex_chat_reasoning_config(
    thinking_param: &str,
    output_format: &str,
) -> CodexChatReasoningMeta {
    CodexChatReasoningMeta {
        supports_thinking: Some(true),
        supports_effort: Some(false),
        thinking_param: Some(thinking_param.to_string()),
        effort_param: Some("none".to_string()),
        effort_value_mode: None,
        output_format: Some(output_format.to_string()),
    }
}

fn should_preserve_chat_reasoning_effort(
    provider_kind: Option<ProviderBodyCompat>,
    config: Option<&CodexChatReasoningMeta>,
) -> bool {
    if provider_kind == Some(ProviderBodyCompat::DeepSeek) {
        return true;
    }
    let Some(config) = config else {
        return false;
    };
    config.supports_effort.unwrap_or(false)
        && normalized_meta_string(config.effort_param.as_deref()).as_deref()
            == Some("reasoning_effort")
}

fn codex_chat_reasoning_requested(object: &serde_json::Map<String, Value>) -> Option<bool> {
    if let Some(effort) = codex_chat_reasoning_effort(object) {
        return Some(!is_reasoning_disabled_effort(&effort));
    }
    object.get("reasoning").map(|value| !value.is_null())
}

fn codex_chat_reasoning_effort(object: &serde_json::Map<String, Value>) -> Option<String> {
    object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .or_else(|| {
            object
                .get("reasoning")
                .and_then(|value| value.get("effort"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalized_meta_string(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase())
}

fn map_codex_chat_reasoning_effort(effort: &str, mode: Option<&str>) -> Option<&'static str> {
    let effort = effort.trim().to_ascii_lowercase();
    if is_reasoning_disabled_effort(&effort) {
        return None;
    }
    match mode.unwrap_or("passthrough") {
        "deepseek" => match effort.as_str() {
            "minimal" | "low" => Some("low"),
            "max" => Some("max"),
            _ => Some("high"),
        },
        "low_high" => match effort.as_str() {
            "minimal" | "low" => Some("low"),
            _ => Some("high"),
        },
        "openrouter" => match effort.as_str() {
            "max" | "xhigh" => Some("xhigh"),
            "high" => Some("high"),
            "medium" => Some("medium"),
            "low" => Some("low"),
            "minimal" => Some("minimal"),
            _ => None,
        },
        _ => match effort.as_str() {
            "minimal" => Some("minimal"),
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" => Some("xhigh"),
            "max" => Some("max"),
            _ => None,
        },
    }
}

fn value_is_empty_chat_payload(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.trim().is_empty(),
        Value::Array(items) => items.is_empty(),
        _ => false,
    }
}

fn filter_private_outbound_fields(value: &mut Value, preserve_schema_name_keys: bool) {
    match value {
        Value::Object(object) => {
            if !preserve_schema_name_keys {
                object.retain(|key, _| !key.starts_with('_'));
            }
            let is_anthropic_tool_use = matches!(
                object.get("type").and_then(Value::as_str),
                Some("tool_use" | "server_tool_use" | "mcp_tool_use")
            );
            let is_openai_function_call = matches!(
                object.get("type").and_then(Value::as_str),
                Some("function_call" | "function")
            ) || object.contains_key("call_id");
            for (key, child) in object {
                // Tool call & tool response payloads (`tool_use.input`, Gemini
                // `functionCall.args` / `functionResponse.response`, OpenAI
                // `function_call.arguments` / `tool_calls[].function.arguments`)
                // are user/tool data where leading underscores (`_id`, `_meta`,
                // `__typename`) are legitimate fields and must not be stripped
                // (cc-switch 3c9d7765).
                if (is_anthropic_tool_use && key == "input")
                    || (is_openai_function_call && key == "arguments")
                {
                    continue;
                }
                if key == "functionCall" {
                    if let Some(fc_obj) = child.as_object_mut() {
                        fc_obj.retain(|k, _| !k.starts_with('_'));
                        for (fc_key, fc_val) in fc_obj {
                            if fc_key != "args" {
                                filter_private_outbound_fields(fc_val, false);
                            }
                        }
                    }
                    continue;
                }
                if key == "functionResponse" {
                    if let Some(fr_obj) = child.as_object_mut() {
                        fr_obj.retain(|k, _| !k.starts_with('_'));
                        for (fr_key, fr_val) in fr_obj {
                            if fr_key != "response" {
                                filter_private_outbound_fields(fr_val, false);
                            }
                        }
                    }
                    continue;
                }
                if (is_openai_function_call && key == "function") || key == "function_call" {
                    if let Some(fn_obj) = child.as_object_mut() {
                        fn_obj.retain(|k, _| !k.starts_with('_'));
                        for (fn_key, fn_val) in fn_obj {
                            if fn_key != "arguments" {
                                filter_private_outbound_fields(fn_val, false);
                            }
                        }
                    }
                    continue;
                }
                filter_private_outbound_fields(child, is_schema_name_map(key));
            }
        }
        Value::Array(items) => {
            for item in items {
                filter_private_outbound_fields(item, false);
            }
        }
        _ => {}
    }
}

fn is_schema_name_map(key: &str) -> bool {
    matches!(
        key,
        "properties" | "patternProperties" | "definitions" | "$defs"
    )
}

fn remove_tool_controls_without_tools(
    object: &mut serde_json::Map<String, Value>,
    control_fields: &[&str],
) {
    let has_tools = object
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    if has_tools {
        return;
    }
    for field in control_fields {
        object.remove(*field);
    }
}

fn remove_anthropic_thinking_when_tool_choice_forces_tool_use(
    object: &mut serde_json::Map<String, Value>,
) {
    if anthropic_tool_choice_forces_tool_use(object.get("tool_choice")) {
        object.remove("thinking");
    }
}

fn anthropic_tool_choice_forces_tool_use(value: Option<&Value>) -> bool {
    matches!(
        value
            .and_then(Value::as_object)
            .and_then(|object| object.get("type"))
            .and_then(Value::as_str),
        Some("any" | "tool")
    )
}

/// Rebuilds a request that has already been sent once, with one policy changed.
///
/// This is the shared half of every rectifier: the retry differs from the first
/// attempt only in how the body is prepared (a stripped thinking block, a
/// summarized compaction turn), and `remote_compaction` / the flags carry that
/// difference. `None` means the change did not alter the body at all, so
/// re-sending it would fail the same way and the caller must not retry.
#[allow(clippy::too_many_arguments)]
fn build_retry_upstream_body(
    request: &DebugHttpRequest,
    requested_model: &str,
    upstream_model_id: &str,
    strip_thinking_for_retry: bool,
    cache_injection_enabled: bool,
    route: &GatewayRoute,
    source_protocol: Option<AiProtocol>,
    target_protocol: AiProtocol,
    conversion_route: Option<ConversionRoute>,
    provider_meta: Option<&ProviderGatewayMeta>,
    context: Option<&GatewayRuntimeContext>,
    provider: Option<&UpstreamProvider>,
    route_streaming: bool,
    compact_compat: CodexResponsesCompactCompat,
    remote_compaction: RemoteCompactionCompat,
    original_upstream_body: &[u8],
) -> Result<Option<PreparedUpstreamBody>, GatewayForwardError> {
    let prepared = build_upstream_body_for_provider(
        request,
        requested_model,
        upstream_model_id,
        strip_thinking_for_retry,
        cache_injection_enabled,
        route.cli_key,
        source_protocol,
        target_protocol,
        conversion_route,
        provider_meta,
        context,
        provider,
        route_streaming,
        compact_compat,
        remote_compaction,
    )?;

    if prepared.body == original_upstream_body {
        Ok(None)
    } else {
        Ok(Some(prepared))
    }
}

fn inject_cache_control_into_body(body: Vec<u8>) -> Result<Vec<u8>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return Ok(body);
    };
    if !cache_injector::inject_cache_control(&mut value) {
        return Ok(body);
    }
    serde_json::to_vec(&value).map_err(|error| GatewayForwardError {
        message: format!("Failed to inject Anthropic cache_control into upstream request: {error}"),
        kind: GatewayFailureKind::GatewayParse,
        upstream_request_body: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
    })
}

fn strip_one_m_context_marker(model: &str) -> &str {
    let trimmed = model.trim_end();
    let bytes = trimmed.as_bytes();
    for marker in [
        ONE_M_CONTEXT_MARKER.as_bytes(),
        ENCODED_ONE_M_CONTEXT_MARKER.as_bytes(),
    ] {
        if bytes.len() >= marker.len()
            && bytes[bytes.len() - marker.len()..].eq_ignore_ascii_case(marker)
        {
            return trimmed[..trimmed.len() - marker.len()].trim_end();
        }
    }
    model
}

fn source_protocol_from_route(route: &GatewayRoute) -> Option<AiProtocol> {
    match route.cli_key {
        GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => {
            if matches!(
                route.forwarded_path.as_str(),
                "/v1/messages" | "/messages" | "/v1/messages/count_tokens" | "/messages/count_tokens"
            ) {
                Some(AiProtocol::AnthropicMessages)
            } else {
                None
            }
        }
        GatewayCliKey::Codex => {
            let path = route.forwarded_path.as_str();
            if path == "/v1/chat/completions" || path == "/chat/completions" {
                Some(AiProtocol::OpenAiChat)
            } else if path == "/v1/responses"
                || path == "/responses"
                || path == "/v1/responses/compact"
                || path == "/responses/compact"
            {
                Some(AiProtocol::OpenAiResponses)
            } else {
                None
            }
        }
        // Grok's formal route whitelist is /v1 (probe) and /v1/responses; the
        // plugin direct route also serves /v1/responses/compact through the
        // same Responses pipeline.
        GatewayCliKey::Grok => {
            let path = route.forwarded_path.as_str();
            if matches!(
                path,
                "/v1/responses" | "/responses" | "/v1/responses/compact" | "/responses/compact"
            ) {
                Some(AiProtocol::OpenAiResponses)
            } else {
                None
            }
        }
        GatewayCliKey::Kimi => {
            let path = route.forwarded_path.as_str();
            if path == "/v1/chat/completions" || path == "/chat/completions" {
                Some(AiProtocol::OpenAiChat)
            } else {
                None
            }
        }
        // Both family products are OpenAI Chat only: their custom model entries
        // point at a full `/chat/completions` URL and the app sends Chat bodies.
        GatewayCliKey::Workbuddy | GatewayCliKey::Codebuddy => {
            let path = route.forwarded_path.as_str();
            if path == "/v1/chat/completions" || path == "/chat/completions" {
                Some(AiProtocol::OpenAiChat)
            } else {
                None
            }
        }
        GatewayCliKey::Gemini | GatewayCliKey::Antigravity => {
            if route.forwarded_path.contains(":generateContent")
                || route.forwarded_path.contains(":streamGenerateContent")
            {
                Some(AiProtocol::GeminiNative)
            } else {
                None
            }
        }
        GatewayCliKey::OpenCode => None,
    }
}

fn effective_upstream_provider_for_request(
    provider: &UpstreamProvider,
    upstream_model_id: &str,
) -> UpstreamProvider {
    let mut effective = provider.clone();
    if ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
        == Some(ProviderBodyCompat::Copilot)
    {
        effective.target_protocol = if copilot_model_uses_responses_api(upstream_model_id) {
            AiProtocol::OpenAiResponses
        } else {
            AiProtocol::OpenAiChat
        };
    }
    effective
}

fn effective_upstream_model_id_for_request<'a>(
    provider: &UpstreamProvider,
    upstream_model_id: &'a str,
    request: &DebugHttpRequest,
) -> Cow<'a, str> {
    if should_downgrade_copilot_warmup_request(provider, request) {
        Cow::Borrowed(DEFAULT_COPILOT_WARMUP_MODEL)
    } else {
        Cow::Borrowed(upstream_model_id)
    }
}

fn should_downgrade_copilot_warmup_request(
    provider: &UpstreamProvider,
    request: &DebugHttpRequest,
) -> bool {
    if ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
        != Some(ProviderBodyCompat::Copilot)
    {
        return false;
    }
    if header_value_ci(&request.headers, "anthropic-beta").is_none() {
        return false;
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return false;
    };
    if is_copilot_compact_request(&body) || copilot_initiator_from_body(Some(&body)) != "user" {
        return false;
    }
    body.get("tools")
        .and_then(Value::as_array)
        .is_none_or(|tools| tools.is_empty())
}

fn copilot_model_uses_responses_api(model: &str) -> bool {
    let normalized = strip_one_m_context_marker(model)
        .trim()
        .to_ascii_lowercase();
    let Some(rest) = normalized.strip_prefix("gpt-") else {
        return false;
    };
    let major_digits = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>();
    if major_digits.is_empty() {
        return false;
    }
    let Ok(major) = major_digits.parse::<u32>() else {
        return false;
    };
    major >= 5 && !normalized.starts_with("gpt-5-mini")
}

async fn resolve_copilot_token_for_provider(
    client: &reqwest::Client,
    provider: &UpstreamProvider,
) -> Result<Option<String>, String> {
    if !should_exchange_copilot_access_token(provider) {
        return Ok(None);
    }
    let access_token = normalized_copilot_access_token(provider.api_key.trim());
    let token =
        exchange_copilot_access_token(client, DEFAULT_COPILOT_TOKEN_ENDPOINT, &access_token)
            .await?;
    Ok(Some(token))
}

fn should_exchange_copilot_access_token(provider: &UpstreamProvider) -> bool {
    if ProviderBodyCompat::from_provider_type(
        provider.meta.provider_type.as_deref(),
        provider.target_protocol,
    ) != Some(ProviderBodyCompat::Copilot)
    {
        return false;
    }
    let token = normalized_copilot_access_token(provider.api_key.trim());
    if token.is_empty() {
        return false;
    }
    if provider
        .meta
        .api_key_field
        .as_deref()
        .is_some_and(is_copilot_github_token_field)
    {
        return true;
    }
    looks_like_github_access_token(&token)
}

fn normalized_copilot_access_token(value: &str) -> String {
    let trimmed = value.trim();
    trimmed
        .strip_prefix("token ")
        .or_else(|| trimmed.strip_prefix("Token "))
        .or_else(|| trimmed.strip_prefix("Bearer "))
        .or_else(|| trimmed.strip_prefix("bearer "))
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn is_copilot_github_token_field(value: &str) -> bool {
    matches!(
        value
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str(),
        "github_token"
            | "github_access_token"
            | "github_oauth"
            | "github_oauth_token"
            | "copilot_oauth"
            | "copilot_oauth_token"
            | "copilot_github_token"
    )
}

fn looks_like_github_access_token(value: &str) -> bool {
    let trimmed = value.trim();
    ["ghp_", "github_pat_", "gho_", "ghu_", "ghs_", "ghr_"]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

async fn exchange_copilot_access_token(
    client: &reqwest::Client,
    endpoint: &str,
    access_token: &str,
) -> Result<String, String> {
    let cache_key = copilot_token_cache_key(endpoint, access_token);
    if let Some(token) = cached_copilot_token(&cache_key) {
        return Ok(token);
    }

    let response = client
        .get(endpoint)
        .header(AUTHORIZATION, format!("token {access_token}"))
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| format!("Copilot token exchange request failed: {error}"))?;

    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "Copilot token exchange returned non-success status: {status}"
        ));
    }

    let body = response
        .json::<Value>()
        .await
        .map_err(|error| format!("Failed to parse Copilot token exchange response: {error}"))?;
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "Copilot token exchange response did not contain token".to_string())?
        .to_string();
    let expires_at = body
        .get("expires_at")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .ok_or_else(|| "Copilot token exchange response did not contain expires_at".to_string())?;

    cache_copilot_token(cache_key, token.clone(), expires_at);
    Ok(token)
}

fn cached_copilot_token(cache_key: &str) -> Option<String> {
    let now = unix_timestamp_secs();
    let cache = COPILOT_TOKEN_CACHE.lock().ok()?;
    cache.get(cache_key).and_then(|entry| {
        if entry.expires_at > now.saturating_add(COPILOT_TOKEN_EXPIRY_BUFFER_SECS) {
            Some(entry.token.clone())
        } else {
            None
        }
    })
}

fn cache_copilot_token(cache_key: String, token: String, expires_at: i64) {
    if let Ok(mut cache) = COPILOT_TOKEN_CACHE.lock() {
        let now = unix_timestamp_secs();
        cache.retain(|_, entry| {
            entry.expires_at > now.saturating_add(COPILOT_TOKEN_EXPIRY_BUFFER_SECS)
        });
        if cache.len() >= COPILOT_TOKEN_CACHE_MAX_ENTRIES && !cache.contains_key(&cache_key) {
            // Drop an arbitrary expired-or-oldest entry to keep the map bounded.
            if let Some(evict_key) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
            {
                cache.remove(&evict_key);
            }
        }
        cache.insert(cache_key, CopilotTokenCacheEntry { token, expires_at });
    }
}

fn copilot_token_cache_key(endpoint: &str, access_token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(endpoint.as_bytes());
    hasher.update(b"\0");
    hasher.update(access_token.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

fn is_openai_legacy_completion_path(path: &str) -> bool {
    path == "/v1/completions" || path == "/completions"
}

fn is_openai_legacy_completion_request(cli_key: GatewayCliKey, request_target: &str) -> bool {
    if cli_key != GatewayCliKey::Codex {
        return false;
    }
    if let Some(route) = match_gateway_route(request_target) {
        return route.cli_key == GatewayCliKey::Codex
            && is_openai_legacy_completion_path(&route.forwarded_path);
    }
    let (path, _) = split_request_target(request_target);
    is_openai_legacy_completion_path(&path)
}

fn conversion_route(
    source_protocol: AiProtocol,
    provider: &UpstreamProvider,
) -> Option<ConversionRoute> {
    (source_protocol != provider.target_protocol).then_some(ConversionRoute::new(
        source_protocol,
        provider.target_protocol,
    ))
}

fn upstream_forwarded_path<'a>(
    route: &'a GatewayRoute,
    provider: &'a UpstreamProvider,
    conversion_route: Option<ConversionRoute>,
    upstream_model_id: &str,
    target_streaming: bool,
) -> Cow<'a, str> {
    if ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
        == Some(ProviderBodyCompat::Copilot)
    {
        return copilot_forwarded_path(route, provider);
    }

    if conversion_route.is_none() {
        if route.cli_key == GatewayCliKey::Gemini || route.cli_key == GatewayCliKey::Antigravity {
            return gemini_forwarded_path_for_provider(
                &route.forwarded_path,
                provider,
                upstream_model_id,
            );
        }
        return Cow::Borrowed(&route.forwarded_path);
    }

    match provider.target_protocol {
        AiProtocol::AnthropicMessages => Cow::Borrowed("/v1/messages"),
        AiProtocol::OpenAiResponses => Cow::Borrowed("/v1/responses"),
        AiProtocol::OpenAiChat => Cow::Borrowed("/v1/chat/completions"),
        AiProtocol::GeminiNative => Cow::Owned(gemini_native_forwarded_path(
            upstream_model_id,
            target_streaming,
            &provider.base_url,
        )),
    }
}

fn copilot_forwarded_path<'a>(
    route: &'a GatewayRoute,
    provider: &'a UpstreamProvider,
) -> Cow<'a, str> {
    match provider.target_protocol {
        AiProtocol::OpenAiResponses => {
            if route_is_openai_responses_compact(route) {
                Cow::Borrowed("/responses/compact")
            } else {
                Cow::Borrowed("/responses")
            }
        }
        AiProtocol::OpenAiChat => Cow::Borrowed("/chat/completions"),
        _ => Cow::Borrowed(&route.forwarded_path),
    }
}

fn build_provider_target_url(
    provider: &UpstreamProvider,
    forwarded_path: &str,
    route_query: Option<&str>,
    conversion_route: Option<ConversionRoute>,
    target_streaming: bool,
    upstream_model_id: &str,
) -> Result<reqwest::Url, String> {
    if provider.is_full_url {
        let query = converted_route_query(route_query, conversion_route, target_streaming);
        return build_full_target_url(&provider.base_url, query.as_deref());
    }

    if is_deepseek_legacy_completion_forward(provider, forwarded_path) {
        return build_deepseek_completion_beta_url(&provider.base_url, route_query);
    }

    if ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
        == Some(ProviderBodyCompat::Ollama)
    {
        return build_ollama_chat_url(&provider.base_url, route_query);
    }

    if provider.target_protocol == AiProtocol::AnthropicMessages {
        if let Some(path) =
            anthropic_platform_forwarded_path(provider, upstream_model_id, target_streaming)
        {
            return build_target_url(&provider.base_url, &path, None);
        }
    }

    let query = if conversion_route.is_some() {
        converted_route_query(route_query, conversion_route, target_streaming)
    } else {
        route_query.map(str::to_string)
    };
    build_target_url(&provider.base_url, forwarded_path, query.as_deref())
}

fn is_deepseek_legacy_completion_forward(
    provider: &UpstreamProvider,
    forwarded_path: &str,
) -> bool {
    is_openai_legacy_completion_path(forwarded_path)
        && ProviderBodyCompat::from_provider_type(
            provider.meta.provider_type.as_deref(),
            provider.target_protocol,
        ) == Some(ProviderBodyCompat::DeepSeek)
}

fn build_deepseek_completion_beta_url(
    base_url: &str,
    route_query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(base_url)
        .map_err(|error| format!("Invalid upstream base URL '{}': {error}", base_url))?;
    let base_path = url.path().trim_end_matches('/');
    let base_path = base_path.strip_suffix("/v1").unwrap_or(base_path);
    let mut combined_path = String::new();
    combined_path.push_str(base_path.trim_end_matches('/'));
    combined_path.push_str("/beta/completions");
    if !combined_path.starts_with('/') {
        combined_path.insert(0, '/');
    }
    url.set_path(&combined_path);
    url.set_query(route_query);
    Ok(url)
}

fn build_ollama_chat_url(
    base_url: &str,
    route_query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(base_url)
        .map_err(|error| format!("Invalid upstream base URL '{}': {error}", base_url))?;
    let base_path = url.path().trim_end_matches('/');
    let base_path = base_path.strip_suffix("/v1").unwrap_or(base_path);
    let mut combined_path = String::new();
    combined_path.push_str(base_path.trim_end_matches('/'));
    combined_path.push_str("/api/chat");
    if !combined_path.starts_with('/') {
        combined_path.insert(0, '/');
    }
    url.set_path(&combined_path);
    url.set_query(route_query);
    Ok(url)
}

fn anthropic_platform_forwarded_path(
    provider: &UpstreamProvider,
    upstream_model_id: &str,
    target_streaming: bool,
) -> Option<String> {
    match AnthropicPlatform::from_provider(provider)? {
        AnthropicPlatform::Bedrock => {
            let model = upstream_model_id.trim().trim_start_matches("models/");
            let action = if target_streaming {
                "invoke-with-response-stream"
            } else {
                "invoke"
            };
            Some(format!("/model/{model}/{action}"))
        }
        AnthropicPlatform::Vertex => {
            let model = upstream_model_id.trim().trim_start_matches("models/");
            let action = if target_streaming {
                "streamRawPredict"
            } else {
                "rawPredict"
            };
            Some(format!("/publishers/anthropic/models/{model}:{action}"))
        }
        AnthropicPlatform::Direct | AnthropicPlatform::LongCat => None,
    }
}

fn build_full_target_url(
    base_url: &str,
    route_query: Option<&str>,
) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(base_url)
        .map_err(|error| format!("Invalid upstream full URL '{}': {error}", base_url))?;
    if let Some(route_query) = route_query.filter(|query| !query.trim().is_empty()) {
        let merged_query = merge_query(url.query(), Some(route_query));
        url.set_query(merged_query.as_deref());
    }
    Ok(url)
}

fn converted_route_query(
    route_query: Option<&str>,
    conversion_route: Option<ConversionRoute>,
    target_streaming: bool,
) -> Option<String> {
    let mut params: Vec<String> = route_query
        .into_iter()
        .flat_map(|query| query.split('&'))
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter(|pair| !pair.starts_with("beta="))
        .filter(|pair| {
            !conversion_route.is_some_and(|route| {
                route.source == AiProtocol::GeminiNative
                    && route.target != AiProtocol::GeminiNative
                    && (pair.eq_ignore_ascii_case("alt=sse") || pair.starts_with("key="))
            })
        })
        .map(str::to_string)
        .collect();
    if conversion_route.is_some_and(|route| route.target == AiProtocol::GeminiNative)
        && target_streaming
        && !params
            .iter()
            .any(|pair| pair.eq_ignore_ascii_case("alt=sse"))
    {
        params.push("alt=sse".to_string());
    }
    (!params.is_empty()).then(|| params.join("&"))
}

fn merge_query(base_query: Option<&str>, extra_query: Option<&str>) -> Option<String> {
    let params: Vec<String> = base_query
        .into_iter()
        .chain(extra_query)
        .flat_map(|query| query.split('&'))
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .filter(|pair| !pair.starts_with("beta="))
        .map(str::to_string)
        .collect();
    (!params.is_empty()).then(|| params.join("&"))
}

fn strip_one_m_context_marker_from_gemini_path(path: &str) -> Cow<'_, str> {
    let Some((model_start, model_end)) = gemini_model_segment_bounds(path) else {
        return Cow::Borrowed(path);
    };
    let model = &path[model_start..model_end];
    let stripped_model = strip_one_m_context_marker(model);
    if stripped_model == model {
        return Cow::Borrowed(path);
    }

    let mut rewritten_path =
        String::with_capacity(path.len() - (model.len() - stripped_model.len()));
    rewritten_path.push_str(&path[..model_start]);
    rewritten_path.push_str(stripped_model);
    rewritten_path.push_str(&path[model_end..]);
    Cow::Owned(rewritten_path)
}

fn gemini_forwarded_path_for_provider<'a>(
    path: &'a str,
    provider: &UpstreamProvider,
    upstream_model_id: &str,
) -> Cow<'a, str> {
    let stripped_path = strip_one_m_context_marker_from_gemini_path(path);
    let api_version = gemini_api_version_from_base_url(&provider.base_url);
    let versioned_path = rewrite_gemini_api_version(stripped_path, &api_version);
    match rewrite_gemini_path_model_segment(&versioned_path, upstream_model_id) {
        Some(rewritten) => Cow::Owned(rewritten),
        None => versioned_path,
    }
}

/// Replace the `models/<model>` segment with the resolved upstream model so
/// Gemini passthrough forwards the rewritten model in the URL path — the
/// Gemini wire carries the model there, not in the request body. Returns
/// `None` when the path has no model segment (e.g. model listing) or the
/// segment already equals the resolved model.
fn rewrite_gemini_path_model_segment(path: &str, upstream_model_id: &str) -> Option<String> {
    let (model_start, model_end) = gemini_model_segment_bounds(path)?;
    let rewritten_model = strip_one_m_context_marker(upstream_model_id);
    let model = &path[model_start..model_end];
    if model == rewritten_model {
        return None;
    }
    let mut rewritten_path =
        String::with_capacity(path.len() - model.len() + rewritten_model.len());
    rewritten_path.push_str(&path[..model_start]);
    rewritten_path.push_str(rewritten_model);
    rewritten_path.push_str(&path[model_end..]);
    Some(rewritten_path)
}

fn gemini_native_forwarded_path(
    model: &str,
    target_streaming: bool,
    provider_base_url: &str,
) -> String {
    let model = strip_one_m_context_marker(model)
        .trim()
        .strip_prefix("models/")
        .unwrap_or_else(|| strip_one_m_context_marker(model).trim());
    let action = if target_streaming {
        "streamGenerateContent"
    } else {
        "generateContent"
    };
    let api_version = gemini_api_version_from_base_url(provider_base_url);
    format!("/{api_version}/models/{model}:{action}")
}

fn gemini_api_version_from_base_url(base_url: &str) -> String {
    reqwest::Url::parse(base_url)
        .ok()
        .and_then(|url| {
            url.path_segments().and_then(|segments| {
                segments
                    .filter(|segment| {
                        matches!(
                            segment.to_ascii_lowercase().as_str(),
                            "v1" | "v1beta" | "v1alpha"
                        )
                    })
                    .last()
                    .map(str::to_string)
            })
        })
        .unwrap_or_else(|| "v1beta".to_string())
}

fn rewrite_gemini_api_version<'a>(path: Cow<'a, str>, api_version: &str) -> Cow<'a, str> {
    let Some((version_start, version_end)) = gemini_api_version_segment_bounds(&path) else {
        return path;
    };
    if &path[version_start..version_end] == api_version {
        return path;
    }

    let mut rewritten_path =
        String::with_capacity(path.len() + api_version.len() - (version_end - version_start));
    rewritten_path.push_str(&path[..version_start]);
    rewritten_path.push_str(api_version);
    rewritten_path.push_str(&path[version_end..]);
    Cow::Owned(rewritten_path)
}

fn gemini_api_version_segment_bounds(path: &str) -> Option<(usize, usize)> {
    let rest = path.strip_prefix('/')?;
    let version_len = rest.find('/').unwrap_or(rest.len());
    let version = &rest[..version_len];
    if !matches!(
        version.to_ascii_lowercase().as_str(),
        "v1" | "v1beta" | "v1alpha"
    ) {
        return None;
    }
    Some((1, 1 + version_len))
}

fn gemini_model_segment_bounds(path: &str) -> Option<(usize, usize)> {
    let marker = "/models/";
    let model_start = path.find(marker)? + marker.len();
    let model_part = &path[model_start..];
    let model_len = model_part
        .find(|ch| matches!(ch, ':' | '/' | '?'))
        .unwrap_or(model_part.len());
    if model_len == 0 {
        return None;
    }
    Some((model_start, model_start + model_len))
}

fn strip_thinking_blocks(value: &mut Value) {
    if let Value::Object(object) = value {
        object.remove("thinking");
        object.remove("Thinking");
        if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
            for message in messages {
                if let Some(content) = message.get_mut("content") {
                    strip_message_content(content);
                }
            }
        }
    }
}

fn strip_message_content(content: &mut Value) {
    match content {
        Value::Array(blocks) => {
            blocks.retain_mut(|block| {
                let should_remove =
                    block
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|block_type| {
                            matches!(block_type, "thinking" | "redacted_thinking")
                        });
                if should_remove {
                    false
                } else {
                    strip_direct_signature_field(block);
                    true
                }
            });
        }
        Value::Object(_) => strip_direct_signature_field(content),
        _ => {}
    }
}

fn strip_direct_signature_field(value: &mut Value) {
    if let Value::Object(object) = value {
        object.remove("signature");
    }
}

pub(super) fn build_upstream_headers(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    upstream_body: Option<&[u8]>,
) -> Result<UpstreamHeaders, String> {
    let provider_kind =
        ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol);
    let strip_codex_chatgpt_identity = provider.cli_key == GatewayCliKey::Codex
        && provider_kind != Some(ProviderBodyCompat::CodexOfficial);

    let mut headers = HeaderMap::new();
    let mut preserved = Vec::new();
    for (name, value) in &request.headers {
        if should_skip_forwarded_request_header(name) {
            continue;
        }
        if strip_codex_chatgpt_identity && is_codex_chatgpt_identity_header(name) {
            continue;
        }
        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| format!("Invalid request header name '{}': {error}", name))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|error| format!("Invalid request header value for '{}': {error}", name))?;
        headers.insert(header_name, header_value.clone());
        preserved.push(PreservedHeader {
            name: name.clone(),
            value: header_value,
        });
    }
    append_preserved_header(
        &mut headers,
        &mut preserved,
        ACCEPT_ENCODING.as_str(),
        HeaderValue::from_static("identity"),
    )?;
    if provider_kind == Some(ProviderBodyCompat::Ollama)
        && upstream_body.is_some_and(upstream_body_requests_stream)
    {
        remove_header_ci(&mut headers, &mut preserved, ACCEPT.as_str());
        append_preserved_header(
            &mut headers,
            &mut preserved,
            ACCEPT.as_str(),
            HeaderValue::from_static("application/x-ndjson"),
        )?;
    }
    if provider.plugin_provider.is_none() {
        // Plugin providers carry no credential of their own: the host injects
        // the selected account's key after receiving the request.
        inject_provider_auth(provider, &mut headers, &mut preserved)?;
    }
    inject_anthropic_platform_headers(provider, upstream_body, &mut headers, &mut preserved)?;
    inject_codex_official_headers(request, provider, &mut headers, &mut preserved)?;
    inject_copilot_headers(
        request,
        provider,
        upstream_body,
        &mut headers,
        &mut preserved,
    )?;
    inject_opencode_go_headers(
        request,
        provider_kind,
        upstream_body,
        &mut headers,
        &mut preserved,
    )?;
    inject_custom_headers(provider, &mut headers, &mut preserved)?;
    Ok(UpstreamHeaders {
        map: headers,
        preserved,
    })
}

/// ChatGPT/OpenAI account-identity headers emitted by Codex when logged into
/// ChatGPT that must never leak to third-party providers. Keeps `session_id`
/// and `x-codex-turn-state` intact (cc-switch / Codex third-party routing).
fn is_codex_chatgpt_identity_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "chatgpt-account-id" | "openai-organization" | "openai-project" | "version"
    ) || lower.starts_with("x-oai-")
        || lower.starts_with("x-openai-")
        || lower.starts_with("x-responsesapi-")
}

/// Inject `x-opencode-session` and a fallback `User-Agent` when targeting an
/// explicit `providerType=opencode-go` / `opencode-zen` upstream (cc-switch 243cd9a9).
fn inject_opencode_go_headers(
    request: &DebugHttpRequest,
    provider_kind: Option<ProviderBodyCompat>,
    upstream_body: Option<&[u8]>,
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) -> Result<(), String> {
    if provider_kind != Some(ProviderBodyCompat::OpenCodeGo) {
        return Ok(());
    }
    if !headers.contains_key("x-opencode-session") {
        let session_id = opencode_go_session_id(request, upstream_body);
        let value = HeaderValue::from_str(&session_id)
            .map_err(|error| format!("Invalid x-opencode-session header value: {error}"))?;
        append_preserved_header(headers, preserved, "x-opencode-session", value)?;
    }
    if !headers.contains_key("user-agent") {
        append_preserved_header(
            headers,
            preserved,
            "User-Agent",
            HeaderValue::from_static("ai-toolbox"),
        )?;
    }
    Ok(())
}

fn opencode_go_session_id(request: &DebugHttpRequest, upstream_body: Option<&[u8]>) -> String {
    for header in [
        "x-opencode-session",
        "session_id",
        "x-session-id",
        "x-claude-code-session-id",
    ] {
        if let Some(value) = header_value_ci(&request.headers, header)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return value.to_string();
        }
    }
    if let Some(body) = upstream_body.and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
    {
        if let Some(hint) = gateway_session_id_hint(request, &body) {
            return hint;
        }
        let mut seed = Vec::new();
        if let Some(system) = body.get("system").or_else(|| body.get("instructions")) {
            let mut stripped = system.clone();
            strip_cache_control_recursive(&mut stripped);
            if let Ok(bytes) = serde_json::to_vec(&stripped) {
                seed.extend_from_slice(&bytes);
            }
        }
        let first_user = body
            .get("messages")
            .or_else(|| body.get("input"))
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("role").and_then(Value::as_str) == Some("user"))
            });
        if let Some(user_msg) = first_user {
            let mut stripped = user_msg.clone();
            strip_cache_control_recursive(&mut stripped);
            if let Ok(bytes) = serde_json::to_vec(&stripped) {
                seed.push(0);
                seed.extend_from_slice(&bytes);
            }
        }
        if !seed.is_empty() {
            let digest = Sha256::digest(&seed);
            let mut hex = String::with_capacity(32);
            for byte in &digest[..16] {
                let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
            }
            return format!("ses_{hex}");
        }
    }
    format!("ses_{}", uuid::Uuid::new_v4().simple())
}

fn strip_cache_control_recursive(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("cache_control");
            for child in map.values_mut() {
                strip_cache_control_recursive(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_cache_control_recursive(item);
            }
        }
        _ => {}
    }
}

fn inject_codex_official_headers(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) -> Result<(), String> {
    if ProviderBodyCompat::from_provider_type(
        provider.meta.provider_type.as_deref(),
        provider.target_protocol,
    ) != Some(ProviderBodyCompat::CodexOfficial)
    {
        return Ok(());
    }

    append_preserved_header(
        headers,
        preserved,
        ACCEPT.as_str(),
        HeaderValue::from_static("text/event-stream"),
    )?;

    if !headers.contains_key("originator") {
        append_preserved_header(
            headers,
            preserved,
            "Originator",
            HeaderValue::from_static("ai-toolbox"),
        )?;
    }

    if !headers.contains_key("session_id") {
        if let Some(session_id) = codex_session_id_from_request_headers(request) {
            let value = HeaderValue::from_str(&session_id)
                .map_err(|error| format!("Invalid Codex Session_id header value: {error}"))?;
            append_preserved_header(headers, preserved, "Session_id", value)?;
        }
    }

    // Client-supplied Chatgpt-Account-Id is preserved by generic header forward.
    // Only derive from bearer JWT when the header is still missing (multi-account OAuth).
    if !headers.contains_key("chatgpt-account-id") {
        if let Some(account_id) = chatgpt_account_id_from_bearer_token(provider.api_key.trim()) {
            let value = HeaderValue::from_str(&account_id)
                .map_err(|error| format!("Invalid Chatgpt-Account-Id header value: {error}"))?;
            append_preserved_header(headers, preserved, "Chatgpt-Account-Id", value)?;
        }
    }

    Ok(())
}

/// Best-effort parse of ChatGPT OAuth JWT payload (no signature verify).
/// Looks for nested `https://api.openai.com/auth.chatgpt_account_id` and flat claims.
fn chatgpt_account_id_from_bearer_token(token: &str) -> Option<String> {
    let token = token
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| token.trim().strip_prefix("bearer "))
        .unwrap_or(token)
        .trim();
    if token.is_empty() || !token.contains('.') {
        return None;
    }
    let payload_segment = token.split('.').nth(1)?;
    let payload_bytes = decode_jwt_payload_segment(payload_segment)?;
    let payload = serde_json::from_slice::<Value>(&payload_bytes).ok()?;
    payload
        .get("https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .or_else(|| payload.get("chatgpt_account_id").and_then(Value::as_str))
        .or_else(|| payload.get("account_id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn decode_jwt_payload_segment(segment: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let normalized = segment.replace('-', "+").replace('_', "/");
    let padded = match normalized.len() % 4 {
        0 => normalized,
        2 => format!("{normalized}=="),
        3 => format!("{normalized}="),
        _ => return None,
    };
    base64::engine::general_purpose::STANDARD
        .decode(padded.as_bytes())
        .ok()
}

fn codex_session_id_from_request_headers(request: &DebugHttpRequest) -> Option<String> {
    header_value_ci(&request.headers, "session_id")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            header_value_ci(&request.headers, "x-codex-turn-metadata")
                .and_then(extract_codex_session_id_from_turn_metadata)
        })
}

fn extract_codex_session_id_from_turn_metadata(raw: &str) -> Option<String> {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|value| {
            value
                .get("session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_string)
        })
        .filter(|value| !value.is_empty())
}

fn inject_copilot_headers(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    upstream_body: Option<&[u8]>,
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) -> Result<(), String> {
    if ProviderBodyCompat::from_provider_type(
        provider.meta.provider_type.as_deref(),
        provider.target_protocol,
    ) != Some(ProviderBodyCompat::Copilot)
    {
        return Ok(());
    }

    for name in COPILOT_MANAGED_HEADERS {
        remove_header_ci(headers, preserved, name);
    }

    append_preserved_header(
        headers,
        preserved,
        "Editor-Version",
        HeaderValue::from_static("vscode/1.95.0"),
    )?;
    append_preserved_header(
        headers,
        preserved,
        "Editor-Plugin-Version",
        HeaderValue::from_static("copilot-chat/0.38.2"),
    )?;
    append_preserved_header(
        headers,
        preserved,
        "User-Agent",
        HeaderValue::from_static("GitHubCopilotChat/0.38.2"),
    )?;
    append_preserved_header(
        headers,
        preserved,
        "Copilot-Integration-Id",
        HeaderValue::from_static("vscode-chat"),
    )?;
    append_preserved_header(
        headers,
        preserved,
        "Openai-Intent",
        HeaderValue::from_static("conversation-edits"),
    )?;
    append_preserved_header(
        headers,
        preserved,
        "X-Github-Api-Version",
        HeaderValue::from_static("2025-10-01"),
    )?;
    append_preserved_header(
        headers,
        preserved,
        "X-Vscode-User-Agent-Library-Version",
        HeaderValue::from_static("electron-fetch"),
    )?;

    let body = upstream_body.and_then(|body| serde_json::from_slice::<Value>(body).ok());
    if body.as_ref().is_some_and(copilot_body_has_vision_content) {
        append_preserved_header(
            headers,
            preserved,
            "Copilot-Vision-Request",
            HeaderValue::from_static("true"),
        )?;
    }

    let initiator = body
        .as_ref()
        .map(|body| copilot_initiator_from_body(Some(body)))
        .or_else(|| {
            header_value_ci(&request.headers, "x-initiator").and_then(normalize_copilot_initiator)
        })
        .unwrap_or("user");
    append_preserved_header(
        headers,
        preserved,
        "X-Initiator",
        HeaderValue::from_str(initiator)
            .map_err(|error| format!("Invalid Copilot X-Initiator header value: {error}"))?,
    )?;

    if body.as_ref().is_some_and(detect_copilot_subagent) {
        append_preserved_header(
            headers,
            preserved,
            "X-Interaction-Type",
            HeaderValue::from_static("conversation-subagent"),
        )?;
    }

    if let Some(body) = body.as_ref() {
        if let Some(session_id) = gateway_session_id_hint(request, body) {
            if let Some(interaction_id) = deterministic_copilot_interaction_id(&session_id) {
                append_preserved_header(
                    headers,
                    preserved,
                    "X-Interaction-Id",
                    HeaderValue::from_str(&interaction_id).map_err(|error| {
                        format!("Invalid Copilot X-Interaction-Id header value: {error}")
                    })?,
                )?;
            }
            let request_id = deterministic_copilot_request_id(body, &session_id);
            let request_value = HeaderValue::from_str(&request_id)
                .map_err(|error| format!("Invalid Copilot X-Request-Id header value: {error}"))?;
            append_preserved_header(headers, preserved, "X-Request-Id", request_value.clone())?;
            append_preserved_header(headers, preserved, "X-Agent-Task-Id", request_value)?;
        }
    }

    Ok(())
}

/// Parse a header override name/value: empty/whitespace means "unset"
/// (`Ok(None)`); a non-empty value is validated with `HeaderValue::from_str`,
/// whose byte rule (visible ASCII / non-ASCII / tab legal; other control chars
/// illegal) is mirrored on the frontend by `isValidHeaderValue`.
fn parse_header_override_value(
    raw: &str,
) -> Result<Option<HeaderValue>, reqwest::header::InvalidHeaderValue> {
    match nonempty_trim(raw) {
        Some(value) => HeaderValue::from_str(value).map(Some),
        None => Ok(None),
    }
}

/// Whether a header name may be overridden for this provider. Copilot
/// providers must keep `COPILOT_MANAGED_HEADERS` untouched — their
/// fingerprint headers are managed exclusively by `inject_copilot_headers`
/// and overriding them would break Copilot upstream auth.
fn custom_header_override_allowed(is_copilot: bool, name: &str) -> bool {
    !is_copilot
        || !COPILOT_MANAGED_HEADERS
            .iter()
            .any(|managed| managed.eq_ignore_ascii_case(name))
}

/// Trimmed non-empty view of a string; returns `None` for empty/whitespace.
fn nonempty_trim(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Parse a header override name: empty/whitespace means "unset" (`Ok(None)`);
/// non-empty names must also be valid HTTP header names, otherwise the
/// operation is skipped silently to match the frontend's non-blocking hint.
fn parse_header_override_name(raw: &str) -> Option<&str> {
    let Some(name) = nonempty_trim(raw) else {
        return None;
    };
    if HeaderName::from_bytes(name.as_bytes()).is_err() {
        return None;
    }
    Some(name)
}

/// Apply the provider-level custom header overrides. Runs last in
/// `build_upstream_headers`, so overrides win over every preceding injector.
///
/// - `set`: replace `name` with `value` (replacing any client-forwarded value)
/// - `delete`: drop `name`
/// - `rename`: move all `from` values to `to`
/// - `copy`: duplicate all `from` values into `to`
///
/// Invalid names/values and unknown ops are silently ignored to match the
/// frontend's non-blocking validation hint. For Copilot providers, operations
/// touching `COPILOT_MANAGED_HEADERS` names are skipped entirely.
fn inject_custom_headers(
    provider: &UpstreamProvider,
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) -> Result<(), String> {
    let is_copilot = ProviderBodyCompat::from_provider_type(
        provider.meta.provider_type.as_deref(),
        provider.target_protocol,
    ) == Some(ProviderBodyCompat::Copilot);
    let Some(overrides) = provider.meta.custom_headers.as_ref() else {
        return Ok(());
    };
    for entry in overrides {
        let op = entry.op.trim().to_ascii_lowercase();
        match op.as_str() {
            "set" => {
                let Some(name) = parse_header_override_name(&entry.name) else {
                    continue;
                };
                if !custom_header_override_allowed(is_copilot, name) {
                    continue;
                }
                // Invalid value is silently ignored (frontend hints non-blocking).
                let Some(value) = parse_header_override_value(&entry.value).ok().flatten() else {
                    continue;
                };
                remove_header_ci(headers, preserved, name);
                append_preserved_header(headers, preserved, name, value)?;
            }
            "delete" => {
                let Some(name) = parse_header_override_name(&entry.name) else {
                    continue;
                };
                if !custom_header_override_allowed(is_copilot, name) {
                    continue;
                }
                remove_header_ci(headers, preserved, name);
            }
            "rename" | "copy" => {
                let (Some(from), Some(to)) = (
                    parse_header_override_name(&entry.from),
                    parse_header_override_name(&entry.to),
                ) else {
                    continue;
                };
                if !custom_header_override_allowed(is_copilot, from)
                    || !custom_header_override_allowed(is_copilot, to)
                {
                    continue;
                }
                let moved: Vec<HeaderValue> = preserved
                    .iter()
                    .filter(|header| header.name.eq_ignore_ascii_case(from))
                    .map(|header| header.value.clone())
                    .collect();
                if moved.is_empty() {
                    continue;
                }
                if op == "rename" {
                    remove_header_ci(headers, preserved, from);
                }
                for value in moved {
                    append_preserved_header_value(headers, preserved, to, value)?;
                }
            }
            _ => {
                // Unknown op: silently skipped.
            }
        }
    }
    Ok(())
}

const COPILOT_MANAGED_HEADERS: &[&str] = &[
    "user-agent",
    "editor-version",
    "editor-plugin-version",
    "copilot-integration-id",
    "x-github-api-version",
    "openai-intent",
    "x-initiator",
    "x-interaction-type",
    "x-interaction-id",
    "x-vscode-user-agent-library-version",
    "x-request-id",
    "x-agent-task-id",
    "copilot-vision-request",
];

fn remove_header_ci(headers: &mut HeaderMap, preserved: &mut Vec<PreservedHeader>, name: &str) {
    if let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) {
        headers.remove(header_name);
    }
    preserved.retain(|header| !header.name.eq_ignore_ascii_case(name));
}

fn normalize_copilot_initiator(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "user" => Some("user"),
        "agent" => Some("agent"),
        _ => None,
    }
}

fn copilot_initiator_from_body(body: Option<&Value>) -> &'static str {
    let Some(body) = body else {
        return "user";
    };
    if detect_copilot_subagent(body) || is_copilot_compact_request(body) {
        return "agent";
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        return copilot_initiator_from_chat_messages(messages);
    }
    if let Some(input) = body.get("input").and_then(Value::as_array) {
        return copilot_initiator_from_responses_input(input);
    }
    "user"
}

fn copilot_initiator_from_chat_messages(messages: &[Value]) -> &'static str {
    let Some(last_message) = messages.last() else {
        return "user";
    };
    match last_message.get("role").and_then(Value::as_str) {
        Some("tool") => "agent",
        Some("user") => {
            if chat_message_content_contains_tool_result_marker(last_message.get("content")) {
                "agent"
            } else {
                "user"
            }
        }
        Some(_) => "agent",
        None => "user",
    }
}

fn copilot_initiator_from_responses_input(input: &[Value]) -> &'static str {
    let Some(last_item) = input.last() else {
        return "user";
    };
    match last_item.get("type").and_then(Value::as_str) {
        Some("function_call_output" | "tool_result") => "agent",
        Some("message") => {
            if last_item.get("role").and_then(Value::as_str) == Some("user") {
                "user"
            } else {
                "agent"
            }
        }
        Some(_) => "agent",
        None => "user",
    }
}

fn chat_message_content_contains_tool_result_marker(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(text)) => text.contains("[Tool result for "),
        Some(Value::Array(parts)) => parts.iter().any(|part| {
            part.get("type").and_then(Value::as_str) == Some("tool_result")
                || part
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.contains("[Tool result for "))
        }),
        _ => false,
    }
}

fn is_copilot_compact_request(body: &Value) -> bool {
    let system_text = extract_copilot_system_text(body);
    if system_text
        .starts_with("You are a helpful AI assistant tasked with summarizing conversations")
    {
        return true;
    }
    let last_text = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last())
        .map(extract_copilot_message_text)
        .or_else(|| {
            body.get("input")
                .and_then(Value::as_array)
                .and_then(|items| items.last())
                .map(extract_copilot_message_text)
        })
        .unwrap_or_default();
    last_text.contains("CRITICAL: Respond with TEXT ONLY. Do NOT call any tools.")
        || (last_text.contains("Pending Tasks:") && last_text.contains("Current Work:"))
}

fn detect_copilot_subagent(body: &Value) -> bool {
    if extract_copilot_system_text(body).contains("__SUBAGENT_MARKER__") {
        return true;
    }
    if body
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .is_some_and(|user_id| user_id.contains("_agent_"))
    {
        return true;
    }
    for field in ["messages", "input"] {
        let Some(items) = body.get(field).and_then(Value::as_array) else {
            continue;
        };
        if items
            .iter()
            .filter(|item| item.get("role").and_then(Value::as_str) == Some("user"))
            .any(|item| extract_copilot_message_text(item).contains("__SUBAGENT_MARKER__"))
        {
            return true;
        }
    }
    false
}

fn extract_copilot_system_text(body: &Value) -> String {
    match body.get("system").or_else(|| body.get("instructions")) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn extract_copilot_message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .or_else(|| part.get("content"))
                    .and_then(Value::as_str)
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn copilot_body_has_vision_content(value: &Value) -> bool {
    match value {
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("image_url")
                || object.get("image_url").is_some()
                || object
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|item_type| item_type == "input_image")
            {
                return true;
            }
            if object
                .get("url")
                .or_else(|| object.get("image_url"))
                .or_else(|| object.get("file_id"))
                .and_then(Value::as_str)
                .is_some_and(|text| text.starts_with("data:image/"))
            {
                return true;
            }
            object.values().any(copilot_body_has_vision_content)
        }
        Value::Array(items) => items.iter().any(copilot_body_has_vision_content),
        Value::String(text) => text.starts_with("data:image/"),
        _ => false,
    }
}

fn deterministic_copilot_interaction_id(session_id: &str) -> Option<String> {
    if session_id.trim().is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"interaction:");
    hasher.update(session_id.as_bytes());
    Some(uuid_from_sha256(hasher.finalize().as_slice()))
}

fn deterministic_copilot_request_id(body: &Value, session_id: &str) -> String {
    if let Some(last_user_content) = find_last_copilot_user_content(body) {
        let mut hasher = Sha256::new();
        hasher.update(session_id.as_bytes());
        hasher.update(last_user_content.as_bytes());
        uuid_from_sha256(hasher.finalize().as_slice())
    } else {
        Uuid::new_v4().to_string()
    }
}

fn uuid_from_sha256(digest: &[u8]) -> String {
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

fn find_last_copilot_user_content(body: &Value) -> Option<String> {
    for field in ["messages", "input"] {
        let Some(items) = body.get(field).and_then(Value::as_array) else {
            continue;
        };
        for item in items.iter().rev() {
            if item.get("role").and_then(Value::as_str) != Some("user") {
                continue;
            }
            let Some(content) = item.get("content") else {
                continue;
            };
            if let Some(text) = content.as_str() {
                return Some(text.to_string());
            }
            if let Some(parts) = content.as_array() {
                let filtered = parts
                    .iter()
                    .filter(|part| part.get("type").and_then(Value::as_str) != Some("tool_result"))
                    .map(|part| {
                        let mut part = part.clone();
                        if let Some(object) = part.as_object_mut() {
                            object.remove("cache_control");
                        }
                        part
                    })
                    .collect::<Vec<_>>();
                if !filtered.is_empty() {
                    return serde_json::to_string(&filtered).ok();
                }
            }
        }
    }
    None
}

fn inject_anthropic_platform_headers(
    provider: &UpstreamProvider,
    upstream_body: Option<&[u8]>,
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) -> Result<(), String> {
    if provider.target_protocol != AiProtocol::AnthropicMessages
        || AnthropicPlatform::from_provider(provider)
            .is_some_and(|platform| !matches!(platform, AnthropicPlatform::Direct))
    {
        return Ok(());
    }
    if !upstream_body.is_some_and(anthropic_body_contains_native_web_search_tool) {
        return Ok(());
    }
    append_preserved_header(
        headers,
        preserved,
        "anthropic-beta",
        HeaderValue::from_static("web-search-2025-03-05"),
    )
}

fn anthropic_body_contains_native_web_search_tool(body: &[u8]) -> bool {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| value.get("tools").and_then(Value::as_array).cloned())
        .is_some_and(|tools| tools.iter().any(is_anthropic_native_web_search_tool))
}

fn should_skip_forwarded_request_header(name: &str) -> bool {
    [
        HOST.as_str(),
        CONTENT_LENGTH.as_str(),
        // Body is decoded to plain JSON before forward; never re-advertise compression.
        "content-encoding",
        CONNECTION.as_str(),
        "keep-alive",
        "proxy-connection",
        PROXY_AUTHENTICATE.as_str(),
        PROXY_AUTHORIZATION.as_str(),
        TE.as_str(),
        TRAILER.as_str(),
        TRANSFER_ENCODING.as_str(),
        UPGRADE.as_str(),
        ACCEPT_ENCODING.as_str(),
        AUTHORIZATION.as_str(),
        "x-api-key",
        "x-goog-api-key",
        "x-goog-api-client",
    ]
    .iter()
    .any(|skip| name.eq_ignore_ascii_case(skip))
}

fn inject_provider_auth(
    provider: &UpstreamProvider,
    headers: &mut HeaderMap,
    preserved: &mut Vec<PreservedHeader>,
) -> Result<(), String> {
    match provider.auth_strategy {
        ProviderAuthStrategy::AnthropicApiKey => {
            let value = HeaderValue::from_str(provider.api_key.trim())
                .map_err(|error| format!("Invalid Claude API key header value: {error}"))?;
            append_preserved_header(headers, preserved, "x-api-key", value)?;
        }
        ProviderAuthStrategy::Bearer => {
            let value = HeaderValue::from_str(&format!("Bearer {}", provider.api_key.trim()))
                .map_err(|error| format!("Invalid Authorization header value: {error}"))?;
            append_preserved_header(headers, preserved, AUTHORIZATION.as_str(), value)?;
        }
        ProviderAuthStrategy::GoogleApiKey => {
            let value = HeaderValue::from_str(provider.api_key.trim())
                .map_err(|error| format!("Invalid Google API key header value: {error}"))?;
            append_preserved_header(headers, preserved, "x-goog-api-key", value)?;
        }
        ProviderAuthStrategy::GoogleOAuth => {
            let trimmed = provider.api_key.trim();
            let oauth_token = if trimmed.starts_with("ya29.") {
                Some(trimmed.to_string())
            } else if trimmed.starts_with('{') {
                serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("access_token")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
            } else {
                None
            };
            let token = oauth_token.unwrap_or_else(|| trimmed.to_string());
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|error| format!("Invalid Google OAuth header value: {error}"))?;
            append_preserved_header(headers, preserved, AUTHORIZATION.as_str(), value)?;
            append_preserved_header(
                headers,
                preserved,
                "x-goog-api-client",
                HeaderValue::from_static("GeminiCLI/1.0"),
            )?;
        }
    }
    if provider.target_protocol == AiProtocol::AnthropicMessages {
        let anthropic_version = anthropic_header_version(provider);
        let platform = AnthropicPlatform::from_provider(provider);
        // Bedrock/Vertex must always override client-supplied anthropic-version.
        // Direct only injects when missing so client betas can keep their version.
        let should_set = matches!(
            platform,
            Some(AnthropicPlatform::Bedrock | AnthropicPlatform::Vertex)
        ) || !headers.contains_key("anthropic-version");
        if should_set {
            headers.remove("anthropic-version");
            preserved.retain(|header| !header.name.eq_ignore_ascii_case("anthropic-version"));
            append_preserved_header(
                headers,
                preserved,
                "anthropic-version",
                HeaderValue::from_static(anthropic_version),
            )?;
        }
    }
    Ok(())
}

fn anthropic_header_version(provider: &UpstreamProvider) -> &'static str {
    match AnthropicPlatform::from_provider(provider) {
        Some(AnthropicPlatform::Bedrock) => "bedrock-2023-05-31",
        Some(AnthropicPlatform::Vertex) => "vertex-2023-10-16",
        _ => "2023-06-01",
    }
}

fn filtered_response_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            if should_skip_forwarded_response_header(name.as_str()) {
                return None;
            }
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect()
}

fn set_response_content_type(headers: &mut Vec<(String, String)>, content_type: &str) {
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case(CONTENT_TYPE.as_str()));
    headers.push((CONTENT_TYPE.as_str().to_string(), content_type.to_string()));
}

fn should_skip_forwarded_response_header(name: &str) -> bool {
    [
        CONTENT_LENGTH.as_str(),
        CONNECTION.as_str(),
        "keep-alive",
        "proxy-connection",
        PROXY_AUTHENTICATE.as_str(),
        PROXY_AUTHORIZATION.as_str(),
        TE.as_str(),
        TRAILER.as_str(),
        TRANSFER_ENCODING.as_str(),
        UPGRADE.as_str(),
    ]
    .iter()
    .any(|skip| name.eq_ignore_ascii_case(skip))
}

fn extract_requested_model(request: &DebugHttpRequest, route: &GatewayRoute) -> Option<String> {
    extract_model_from_json_body(&request.body).or_else(|| {
        if route.cli_key == GatewayCliKey::Gemini || route.cli_key == GatewayCliKey::Antigravity {
            extract_gemini_model_from_path(&route.forwarded_path)
        } else {
            None
        }
    })
}

fn extract_model_from_json_body(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn extract_gemini_model_from_path(path: &str) -> Option<String> {
    let marker = "/models/";
    let start = path.find(marker)? + marker.len();
    let model_part = &path[start..];
    let end = model_part
        .find(|ch| matches!(ch, ':' | '/' | '?'))
        .unwrap_or(model_part.len());
    Some(model_part[..end].trim().to_string()).filter(|value| !value.is_empty())
}

fn classify_reqwest_error(error: &reqwest::Error) -> GatewayFailureKind {
    if error.is_timeout() {
        GatewayFailureKind::Timeout
    } else {
        GatewayFailureKind::Connection
    }
}

/// 2xx/3xx body that is a protocol failure envelope (response.failed, top-level error, etc.).
/// Maps to UpstreamBadRequest so failover/retry can switch providers — not EmptyResponse.
fn classify_success_protocol_error(response: &DebugHttpResponse) -> Option<GatewayFailureKind> {
    if response.is_streaming || !(200..400).contains(&response.status_code) {
        return None;
    }
    response_body_reports_protocol_error(response).then_some(GatewayFailureKind::UpstreamBadRequest)
}

fn classify_empty_success_response(response: &DebugHttpResponse) -> Option<GatewayFailureKind> {
    if response.is_streaming || !(200..400).contains(&response.status_code) {
        return None;
    }
    if response_body_reports_protocol_error(response) {
        return None;
    }
    (!response_has_meaningful_content(response)).then_some(GatewayFailureKind::EmptyResponse)
}

fn response_body_reports_protocol_error(response: &DebugHttpResponse) -> bool {
    gateway_body_reports_error(&response.body)
        || response
            .upstream_response_body
            .as_deref()
            .is_some_and(gateway_body_reports_error)
}

fn response_has_meaningful_content(response: &DebugHttpResponse) -> bool {
    response_body_has_meaningful_content(&response.body)
        || response
            .upstream_response_body
            .as_deref()
            .is_some_and(response_body_has_meaningful_content)
}

fn response_body_has_meaningful_content(body: &[u8]) -> bool {
    if body.iter().all(u8::is_ascii_whitespace) {
        return false;
    }
    if gateway_body_reports_error(body) {
        return false;
    }
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        let text = String::from_utf8_lossy(body);
        if text.contains("data:") || text.contains("event:") {
            let mut rest = text.as_ref();
            while let Some((index, delimiter_len)) = find_sse_block_delimiter(rest.as_bytes()) {
                let block = &rest[..index + delimiter_len];
                if sse_block_has_meaningful_content(block.as_bytes()) {
                    return true;
                }
                rest = &rest[index + delimiter_len..];
            }
            return !rest.trim().is_empty() && sse_block_has_meaningful_content(rest.as_bytes());
        }
        return true;
    };
    json_value_has_meaningful_content(&value)
}

fn json_value_has_meaningful_content(value: &Value) -> bool {
    if gateway_json_reports_error(value) {
        return false;
    }
    if value
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|event| {
            matches!(
                event,
                "response.incomplete" | "response.cancelled" | "response.canceled"
            )
        })
        || value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| matches!(status, "incomplete" | "cancelled" | "canceled"))
        || value
            .get("response")
            .and_then(|response| response.get("status"))
            .and_then(Value::as_str)
            .is_some_and(|status| matches!(status, "incomplete" | "cancelled" | "canceled"))
        || value
            .get("stop_reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| matches!(reason, "refusal"))
        || value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .is_some_and(|reason| matches!(reason, "refusal"))
    {
        return true;
    }
    match value {
        Value::Null => false,
        Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => items.iter().any(json_value_has_meaningful_content),
        Value::Object(object) => {
            if gemini_prompt_feedback_has_block_reason(value) {
                return true;
            }
            if let Some(choices) = object.get("choices").and_then(Value::as_array) {
                return choices.iter().any(choice_has_meaningful_content);
            }
            if let Some(output) = object.get("output").and_then(Value::as_array) {
                return output.iter().any(output_item_has_meaningful_content);
            }
            if let Some(content) = object.get("content").and_then(Value::as_array) {
                return content.iter().any(content_part_has_meaningful_content);
            }
            if let Some(candidates) = object.get("candidates").and_then(Value::as_array) {
                return candidates.iter().any(candidate_has_meaningful_content);
            }
            object.values().any(json_value_has_meaningful_content)
        }
    }
}

/// Shared with connectivity tests: detect 2xx failure envelopes (JSON or SSE).
pub(super) fn gateway_body_reports_error(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        return gateway_json_reports_error(&value);
    }
    let text = String::from_utf8_lossy(body);
    if gateway_sse_text_reports_error(&text) {
        return true;
    }
    text.lines().any(|line| {
        let trimmed = line.trim();
        if trimmed
            .strip_prefix("event:")
            .map(str::trim)
            .is_some_and(gateway_event_reports_error)
        {
            return true;
        }
        let payload = trimmed
            .strip_prefix("data:")
            .map(str::trim)
            .unwrap_or(trimmed);
        serde_json::from_str::<Value>(payload)
            .ok()
            .is_some_and(|value| gateway_json_reports_error(&value))
    })
}

fn gateway_sse_text_reports_error(text: &str) -> bool {
    let mut rest = text;
    while let Some((index, delimiter_len)) = find_sse_block_delimiter(rest.as_bytes()) {
        let block = &rest[..index + delimiter_len];
        if gateway_sse_block_reports_error(block) {
            return true;
        }
        rest = &rest[index + delimiter_len..];
    }
    if !rest.trim().is_empty() && gateway_sse_block_reports_error(rest) {
        return true;
    }
    false
}

fn gateway_sse_block_reports_error(block: &str) -> bool {
    if sse_event_name(block)
        .as_deref()
        .is_some_and(gateway_event_reports_error)
    {
        return true;
    }
    let Some(payload) = sse_data_payload(block) else {
        return false;
    };
    serde_json::from_str::<Value>(payload.trim())
        .ok()
        .is_some_and(|value| gateway_json_reports_error(&value))
}

fn gateway_json_reports_error(value: &Value) -> bool {
    value.get("error").is_some_and(|error| !error.is_null())
        || value
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(gateway_event_reports_error)
        || value
            .get("event")
            .and_then(Value::as_str)
            .is_some_and(gateway_event_reports_error)
        || value
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(gateway_response_status_reports_error)
        || value.get("response").is_some_and(|response| {
            response.get("error").is_some_and(|error| !error.is_null())
                || response
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(gateway_response_status_reports_error)
        })
}

fn gateway_event_reports_error(event: &str) -> bool {
    matches!(event.trim(), "error" | "response.failed")
}

fn gateway_response_status_reports_error(status: &str) -> bool {
    matches!(status.trim(), "failed")
}

fn choice_has_meaningful_content(choice: &Value) -> bool {
    if choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .is_some_and(|reason| matches!(reason, "content_filter" | "sensitive"))
    {
        return true;
    }
    if choice
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
    {
        return true;
    }
    let message = choice
        .get("message")
        .or_else(|| choice.get("delta"))
        .unwrap_or(&Value::Null);
    message_has_meaningful_content(message)
}

fn message_has_meaningful_content(message: &Value) -> bool {
    if let Some(content) = message.get("content") {
        match content {
            Value::String(text) if !text.trim().is_empty() => return true,
            Value::Array(parts) if parts.iter().any(content_part_has_meaningful_content) => {
                return true;
            }
            _ => {}
        }
    }
    extract_reasoning_like_text(message).is_some()
        || message
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|tool_calls| !tool_calls.is_empty())
        || message.get("function_call").is_some()
        || message
            .get("refusal")
            .and_then(Value::as_str)
            .is_some_and(|refusal| !refusal.trim().is_empty())
}

fn output_item_has_meaningful_content(item: &Value) -> bool {
    match item.get("type").and_then(Value::as_str) {
        Some("message") => item
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|content| content.iter().any(content_part_has_meaningful_content)),
        Some("reasoning") => {
            item.get("summary")
                .and_then(Value::as_array)
                .is_some_and(|summary| summary.iter().any(content_part_has_meaningful_content))
                || item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| !content.trim().is_empty())
        }
        Some("function_call") | Some("custom_tool_call") | Some("tool_search_call") => true,
        _ => json_value_has_meaningful_content(item),
    }
}

fn content_part_has_meaningful_content(part: &Value) -> bool {
    if let Some(text) = part
        .get("text")
        .or_else(|| part.get("content"))
        .or_else(|| part.get("thinking"))
        .or_else(|| part.get("delta"))
        .and_then(Value::as_str)
    {
        return !text.trim().is_empty();
    }
    matches!(
        part.get("type").and_then(Value::as_str),
        Some(
            "tool_use"
                | "function_call"
                | "custom_tool_call"
                | "image"
                | "input_image"
                | "output_image"
                | "document"
                | "refusal"
        )
    ) || part.get("functionCall").is_some()
        || part.get("inlineData").is_some()
        || part.get("fileData").is_some()
}

fn candidate_has_meaningful_content(candidate: &Value) -> bool {
    candidate
        .get("content")
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
        .is_some_and(|parts| parts.iter().any(content_part_has_meaningful_content))
}

fn gemini_prompt_feedback_has_block_reason(value: &Value) -> bool {
    value
        .get("promptFeedback")
        .and_then(|feedback| feedback.get("blockReason"))
        .and_then(Value::as_str)
        .is_some_and(|reason| !reason.trim().is_empty())
}

fn extract_reasoning_like_text(value: &Value) -> Option<&str> {
    [
        "reasoning_content",
        "reasoning",
        "reasoning_text",
        "reasoning_details",
    ]
    .into_iter()
    .find_map(|key| value.get(key).and_then(Value::as_str))
    .filter(|text| !text.trim().is_empty())
}

pub(super) fn classify_status_failure(status_code: u16) -> Option<GatewayFailureKind> {
    match status_code {
        200..=399 => None,
        400 => Some(GatewayFailureKind::UpstreamBadRequest),
        // 402 Payment Required is a provider-side billing/quota failure, not a client
        // request schema error. Treat it like auth so failover can switch providers.
        401 | 402 | 403 => Some(GatewayFailureKind::Auth),
        404 => Some(GatewayFailureKind::ModelNotFound),
        408 => Some(GatewayFailureKind::Timeout),
        429 => Some(GatewayFailureKind::RateLimit),
        500..=599 => Some(GatewayFailureKind::Upstream5xx),
        _ => Some(GatewayFailureKind::RequestSchema),
    }
}

fn should_retry_failure(kind: GatewayFailureKind) -> bool {
    !matches!(
        kind,
        GatewayFailureKind::Timeout
            | GatewayFailureKind::RequestSchema
            | GatewayFailureKind::ClientCancelled
            | GatewayFailureKind::GatewayParse
    )
}

/// Decide whether a failure may trigger same-provider retry or failover.
///
/// HTTP status-code failures honor `retryable_status_codes` from gateway settings.
/// Non-status failures (connection/timeout/empty 2xx) keep the historical kind rules.
fn should_retry_status_or_kind(
    status_code: Option<u16>,
    kind: GatewayFailureKind,
    retryable_status_codes: &std::collections::BTreeSet<u16>,
) -> bool {
    if kind == GatewayFailureKind::EmptyResponse {
        return should_retry_failure(kind);
    }
    if let Some(status) = status_code {
        if classify_status_failure(status).is_some() {
            return retryable_status_codes.contains(&status);
        }
    }
    should_retry_failure(kind)
}

async fn header_preserving_proxy(db: &SqliteDbState) -> Option<Option<String>> {
    let Ok((proxy_mode, proxy_url)) = http_client::get_proxy_from_settings(db).await else {
        return Some(None);
    };
    match proxy_mode {
        ProxyMode::Direct => Some(None),
        ProxyMode::Custom => {
            let normalized = normalize_proxy_url_for_header_preserving_path(&proxy_url)?;
            Some(Some(normalized))
        }
        // System proxy detection is platform-specific. Keep the existing reqwest path so
        // users who rely on OS proxy settings do not get silently bypassed.
        ProxyMode::System => None,
    }
}

fn normalize_proxy_url_for_header_preserving_path(proxy_url: &str) -> Option<String> {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    if normalized.starts_with("http://") || normalized.starts_with("https://") {
        Some(normalized)
    } else {
        None
    }
}

fn should_use_header_preserving_raw(upstream_url: &reqwest::Url) -> bool {
    let Some(host) = upstream_url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    if host
        .parse::<IpAddr>()
        .map(|address| address.is_loopback())
        .unwrap_or(false)
    {
        return false;
    }
    true
}

pub(super) fn refresh_health_registry(context: &GatewayRuntimeContext) {
    let Some(registry) = context.health_registry.as_ref() else {
        return;
    };
    if let Ok(mut registry) = registry.lock() {
        registry.refresh_due_cooldowns(chrono::Utc::now());
    }
}

pub(super) fn is_model_available(
    context: &GatewayRuntimeContext,
    health_key: &ProviderModelHealthKey,
) -> bool {
    let Some(registry) = context.health_registry.as_ref() else {
        return true;
    };
    registry
        .lock()
        .map(|registry| registry.is_model_available(health_key, chrono::Utc::now()))
        .unwrap_or(true)
}

pub(super) fn record_health_failure(
    context: &GatewayRuntimeContext,
    health_key: &ProviderModelHealthKey,
    kind: GatewayFailureKind,
) -> bool {
    let Some(registry) = context.health_registry.as_ref() else {
        return false;
    };
    registry
        .lock()
        .map(|mut registry| registry.record_failure(health_key, kind, chrono::Utc::now()))
        .unwrap_or(false)
}

pub(super) fn record_health_success(
    context: &GatewayRuntimeContext,
    health_key: &ProviderModelHealthKey,
) -> bool {
    let Some(registry) = context.health_registry.as_ref() else {
        return false;
    };
    registry
        .lock()
        .map(|mut registry| registry.record_success(health_key))
        .unwrap_or(false)
}

fn save_health_registry_if_needed(context: &GatewayRuntimeContext, changed: bool) {
    if !changed {
        return;
    }
    context.save_health_registry_async();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::types::{
        CustomHeaderOverride, ModelRewriteRule, ModelServiceTierRule, ProxyGatewaySettings,
    };

    fn debug_request(body: &[u8]) -> DebugHttpRequest {
        DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: body.to_vec(),
        }
    }

    fn debug_request_with_headers(body: &[u8], headers: Vec<(&str, &str)>) -> DebugHttpRequest {
        DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: headers
                .into_iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.to_vec(),
        }
    }

    fn claude_provider(mapping: UpstreamModelMapping) -> UpstreamProvider {
        UpstreamProvider {
            supports_websockets: None,
            cli_key: GatewayCliKey::Claude,
            id: "p1".to_string(),
            name: "Provider".to_string(),
            base_url: "https://api.example.com".to_string(),
            api_key: "key".to_string(),
            target_protocol:
                crate::coding::proxy_gateway::transformer::AiProtocol::AnthropicMessages,
            auth_strategy: ProviderAuthStrategy::AnthropicApiKey,
            is_full_url: false,
            sort_index: Some(0),
            meta: ProviderGatewayMeta::default(),
            model_mapping: mapping,

            plugin_provider: None,
        }
    }

    fn provider_for_cli(cli_key: GatewayCliKey) -> UpstreamProvider {
        UpstreamProvider {
            supports_websockets: None,
            cli_key,
            id: "p1".to_string(),
            name: "Provider".to_string(),
            base_url: "https://api.example.com".to_string(),
            api_key: "key".to_string(),
            target_protocol: match cli_key {
                GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => {
                    crate::coding::proxy_gateway::transformer::AiProtocol::AnthropicMessages
                }
                GatewayCliKey::Codex | GatewayCliKey::Grok => {
                    crate::coding::proxy_gateway::transformer::AiProtocol::OpenAiResponses
                }
                GatewayCliKey::Kimi
                | GatewayCliKey::OpenCode
                | GatewayCliKey::Workbuddy
                | GatewayCliKey::Codebuddy => {
                    crate::coding::proxy_gateway::transformer::AiProtocol::OpenAiChat
                }
                GatewayCliKey::Gemini | GatewayCliKey::Antigravity => {
                    crate::coding::proxy_gateway::transformer::AiProtocol::GeminiNative
                }
            },
            auth_strategy: match cli_key {
                GatewayCliKey::Claude | GatewayCliKey::ClaudeDesktop => {
                    ProviderAuthStrategy::AnthropicApiKey
                }
                GatewayCliKey::Codex
                | GatewayCliKey::Grok
                | GatewayCliKey::Kimi
                | GatewayCliKey::OpenCode
                | GatewayCliKey::Workbuddy
                | GatewayCliKey::Codebuddy => ProviderAuthStrategy::Bearer,
                GatewayCliKey::Gemini | GatewayCliKey::Antigravity => {
                    ProviderAuthStrategy::GoogleApiKey
                }
            },
            is_full_url: false,
            sort_index: Some(0),
            meta: ProviderGatewayMeta::default(),
            model_mapping: UpstreamModelMapping::default(),

            plugin_provider: None,
        }
    }

    fn gateway_route(cli_key: GatewayCliKey, forwarded_path: &str) -> GatewayRoute {
        GatewayRoute {
            cli_key,
            route_name: "test",
            forwarded_path: forwarded_path.to_string(),
            query: None,
        }
    }

    fn responses_to_anthropic_route() -> ConversionRoute {
        ConversionRoute::new(AiProtocol::OpenAiResponses, AiProtocol::AnthropicMessages)
    }

    fn lossy_responses_value() -> Value {
        json!({
            "model": "gpt-5",
            "input": [
                {
                    "type": "code_interpreter_call",
                    "code": "print('not representable in Anthropic Messages')"
                }
            ]
        })
    }

    #[test]
    fn lossy_conversion_policy_allows_by_default() {
        let value = lossy_responses_value();
        let request = debug_request(serde_json::to_vec(&value).unwrap().as_slice());
        let context = GatewayRuntimeContext::new(
            crate::coding::proxy_gateway::types::ProxyGatewaySettings::default(),
            None,
            None,
        );

        let warnings = check_lossy_conversion_policy(
            Some(&context),
            &request,
            responses_to_anthropic_route(),
            &value,
        )
        .expect("lossy conversion should warn by default");

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("code_interpreter_call"));
    }

    #[test]
    fn lossy_conversion_policy_rejects_when_global_rejection_enabled() {
        let value = lossy_responses_value();
        let request = debug_request(serde_json::to_vec(&value).unwrap().as_slice());
        let context = GatewayRuntimeContext::new(
            crate::coding::proxy_gateway::types::ProxyGatewaySettings {
                lossy_rejection_enabled: true,
                ..crate::coding::proxy_gateway::types::ProxyGatewaySettings::default()
            },
            None,
            None,
        );

        let error = check_lossy_conversion_policy(
            Some(&context),
            &request,
            responses_to_anthropic_route(),
            &value,
        )
        .expect_err("enabled lossy rejection should reject lossy conversion");

        assert!(error.message.contains("Lossy protocol conversion rejected"));
        assert!(error.message.contains("code_interpreter_call"));
    }

    #[test]
    fn request_schema_failure_returns_client_error_without_provider_attempt() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let provider = provider_for_cli(GatewayCliKey::Codex);
        let response = local_request_schema_failure_response(
            &route,
            &provider,
            "gpt-5",
            "gpt-5",
            GatewayForwardError::new(
                "Lossy protocol conversion rejected: /input/0: code_interpreter_call",
                GatewayFailureKind::RequestSchema,
            ),
            1,
            1,
            false,
        );
        let body: Value = serde_json::from_slice(&response.body).unwrap();

        assert_eq!(response.status_code, 400);
        assert_eq!(response.status_text, "Bad Request");
        assert_eq!(response.error_category.as_deref(), Some("request_schema"));
        assert!(response.provider_attempts.is_empty());
        assert_eq!(body["error"], "gateway_request_schema_rejected");
        assert!(body["message"]
            .as_str()
            .is_some_and(|message| message.contains("Lossy protocol conversion rejected")));
    }

    #[test]
    fn compact_request_schema_failure_returns_openai_error_shape() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses/compact");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let response = local_request_schema_failure_response(
            &route,
            &provider,
            "gpt-5",
            "gpt-5",
            GatewayForwardError::new(
                "Codex Responses compact compatibility does not support streaming requests",
                GatewayFailureKind::RequestSchema,
            ),
            1,
            1,
            false,
        );
        let body: Value = serde_json::from_slice(&response.body).unwrap();

        assert_eq!(response.status_code, 400);
        assert_eq!(response.status_text, "Bad Request");
        assert_eq!(response.error_category.as_deref(), Some("request_schema"));
        assert_eq!(
            body.pointer("/error/message").and_then(Value::as_str),
            Some("Codex Responses compact compatibility does not support streaming requests")
        );
        assert_eq!(
            body.pointer("/error/type").and_then(Value::as_str),
            Some("invalid_request_error")
        );
        assert_eq!(
            body.pointer("/error/code").and_then(Value::as_str),
            Some("gateway_request_schema_rejected")
        );
    }

    #[test]
    fn lossy_conversion_policy_allows_request_header_bypass() {
        let value = lossy_responses_value();
        let mut request = debug_request(serde_json::to_vec(&value).unwrap().as_slice());
        request
            .headers
            .push(("X-Allow-Lossy".to_string(), "true".to_string()));
        let context = GatewayRuntimeContext::new(
            crate::coding::proxy_gateway::types::ProxyGatewaySettings {
                lossy_rejection_enabled: true,
                ..crate::coding::proxy_gateway::types::ProxyGatewaySettings::default()
            },
            None,
            None,
        );

        let warnings = check_lossy_conversion_policy(
            Some(&context),
            &request,
            responses_to_anthropic_route(),
            &value,
        )
        .expect("header bypass should allow lossy conversion");

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("code_interpreter_call"));
    }

    #[test]
    fn lossy_conversion_policy_allows_when_global_rejection_disabled() {
        let value = lossy_responses_value();
        let request = debug_request(serde_json::to_vec(&value).unwrap().as_slice());
        let context = GatewayRuntimeContext::new(
            crate::coding::proxy_gateway::types::ProxyGatewaySettings {
                lossy_rejection_enabled: false,
                ..crate::coding::proxy_gateway::types::ProxyGatewaySettings::default()
            },
            None,
            None,
        );

        let warnings = check_lossy_conversion_policy(
            Some(&context),
            &request,
            responses_to_anthropic_route(),
            &value,
        )
        .expect("disabled global rejection should allow lossy conversion");

        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("code_interpreter_call"));
    }

    #[test]
    fn lossy_warning_header_is_appended_to_allowed_response() {
        let mut headers = Vec::new();
        let lossy_warnings = vec!["/input/0: code_interpreter_call is lossy".to_string()];

        append_lossy_warning_header(&mut headers, &lossy_warnings);

        assert_eq!(
            headers,
            vec![(
                "X-Transformer-Lossy".to_string(),
                "/input/0: code_interpreter_call is lossy".to_string()
            )]
        );
    }

    #[test]
    fn gemini_shadow_session_key_requires_real_session_hint() {
        let provider = provider_for_cli(GatewayCliKey::Gemini);
        let body = json!({
            "contents": [
                {"role": "user", "parts": [{"text": "hi"}]}
            ]
        });
        let request_without_session = debug_request(serde_json::to_vec(&body).unwrap().as_slice());
        let request_with_session = debug_request_with_headers(
            serde_json::to_vec(&body).unwrap().as_slice(),
            vec![("X-Session-Id", "session-a")],
        );

        assert!(gemini_shadow_session_key(&provider, &request_without_session, &body).is_none());
        assert!(gemini_shadow_session_key(&provider, &request_with_session, &body).is_some());
    }

    #[test]
    fn gemini_shadow_records_from_aggregated_sse_json_body() {
        let context = GatewayRuntimeContext::new(
            crate::coding::proxy_gateway::types::ProxyGatewaySettings::default(),
            None,
            None,
        );
        let provider = provider_for_cli(GatewayCliKey::Gemini);
        let upstream_body = json!({
            "contents": [
                {"role": "user", "parts": [{"text": "call lookup"}]}
            ]
        });
        let request = debug_request_with_headers(
            serde_json::to_vec(&upstream_body).unwrap().as_slice(),
            vec![("X-Session-Id", "session-a")],
        );
        let raw_sse = br#"data: {"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"lookup","args":{"query":"rust"}},"thoughtSignature":"sig_1"}]}}]}"#;
        let aggregated_gemini_json = json!({
            "candidates": [
                {
                    "content": {
                        "role": "model",
                        "parts": [
                            {
                                "functionCall": {
                                    "name": "lookup",
                                    "args": {"query": "rust"}
                                },
                                "thoughtSignature": "sig_1"
                            }
                        ]
                    }
                }
            ]
        });

        record_side_store_response(
            Some(&context),
            &provider,
            &request,
            &serde_json::to_vec(&upstream_body).unwrap(),
            raw_sse,
            &serde_json::to_vec(&aggregated_gemini_json).unwrap(),
            &serde_json::to_vec(&aggregated_gemini_json).unwrap(),
            None,
        );

        let key = gemini_shadow_session_key(&provider, &request, &upstream_body).unwrap();
        let mut follow_up = json!({
            "contents": [
                {
                    "role": "user",
                    "parts": [
                        {
                            "functionResponse": {
                                "name": "lookup",
                                "response": {"result": "ok"}
                            }
                        }
                    ]
                }
            ]
        });

        assert_eq!(
            context
                .side_stores
                .enrich_gemini_request(&key, &mut follow_up),
            1
        );
        assert_eq!(
            follow_up["contents"][0]["parts"][0]["thoughtSignature"],
            "sig_1"
        );
    }

    #[test]
    fn conversion_route_rewrites_codex_responses_to_anthropic_messages_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let provider = UpstreamProvider {
            supports_websockets: None,
            cli_key: GatewayCliKey::Codex,
            id: "p1".to_string(),
            name: "Provider".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            api_key: "key".to_string(),
            target_protocol:
                crate::coding::proxy_gateway::transformer::AiProtocol::AnthropicMessages,
            auth_strategy: ProviderAuthStrategy::AnthropicApiKey,
            is_full_url: false,
            sort_index: Some(0),
            meta: ProviderGatewayMeta::default(),
            model_mapping: UpstreamModelMapping::default(),

            plugin_provider: None,
        };
        let source_protocol = source_protocol_from_route(&route).unwrap();
        let conversion = conversion_route(source_protocol, &provider);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, conversion, "claude-sonnet", false).as_ref(),
            "/v1/messages"
        );
    }

    #[test]
    fn grok_source_protocol_covers_the_formal_route_and_plugin_compact() {
        let responses = gateway_route(GatewayCliKey::Grok, "/v1/responses");
        assert_eq!(
            source_protocol_from_route(&responses),
            Some(AiProtocol::OpenAiResponses)
        );

        // Probe path is accepted by route matching but is not a chat protocol.
        let probe = gateway_route(GatewayCliKey::Grok, "/v1");
        assert_eq!(source_protocol_from_route(&probe), None);

        // Chat is outside Grok's public surface and stays unsupported even for
        // an internally synthesized route.
        let synthetic_chat = gateway_route(GatewayCliKey::Grok, "/v1/chat/completions");
        assert_eq!(source_protocol_from_route(&synthetic_chat), None);

        // The plugin direct route synthesizes `/v1/responses/compact` with the
        // Grok pipeline; the public Grok route matcher still rejects it.
        let synthetic_compact = gateway_route(GatewayCliKey::Grok, "/v1/responses/compact");
        assert_eq!(
            source_protocol_from_route(&synthetic_compact),
            Some(AiProtocol::OpenAiResponses)
        );
    }

    #[test]
    fn direct_route_keeps_original_forwarded_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let provider = provider_for_cli(GatewayCliKey::Codex);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, None, "gpt-5", false).as_ref(),
            "/v1/responses"
        );
    }

    #[test]
    fn responses_compact_direct_route_keeps_compact_endpoint() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses/compact");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiResponses,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let source_protocol = source_protocol_from_route(&route).unwrap();
        let conversion = conversion_route(source_protocol, &provider);
        let compact_compat = CodexResponsesCompactCompat::new(&route, &provider);

        assert!(route_is_openai_responses_compact(&route));
        assert!(compact_compat.is_compact());
        assert!(!compact_compat.is_fallback());
        assert!(conversion.is_none());
        assert_eq!(
            upstream_forwarded_path(&route, &provider, conversion, "gpt-5", false).as_ref(),
            "/v1/responses/compact"
        );
    }

    #[test]
    fn responses_compact_anthropic_fallback_rewrites_to_messages_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses/compact");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::AnthropicMessages,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let source_protocol = source_protocol_from_route(&route).unwrap();
        let generic_conversion = conversion_route(source_protocol, &provider);
        let compact_compat = CodexResponsesCompactCompat::new(&route, &provider);
        let compact_conversion = compact_compat.conversion_route();

        assert!(route_is_openai_responses_compact(&route));
        assert!(generic_conversion.is_some());
        assert!(compact_compat.is_fallback());
        assert_eq!(
            compact_conversion,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::AnthropicMessages
            ))
        );
        assert_eq!(
            upstream_forwarded_path(
                &route,
                &provider,
                compact_conversion,
                "claude-sonnet",
                false
            )
            .as_ref(),
            "/v1/messages"
        );
    }

    #[test]
    fn responses_compact_chat_fallback_rewrites_to_chat_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses/compact");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let compact_compat = CodexResponsesCompactCompat::new(&route, &provider);
        let compact_conversion = compact_compat.conversion_route();

        assert!(compact_compat.is_fallback());
        assert_eq!(
            upstream_forwarded_path(&route, &provider, compact_conversion, "gpt-4o", false)
                .as_ref(),
            "/v1/chat/completions"
        );
    }

    #[test]
    fn responses_compact_gemini_fallback_rewrites_to_generate_content_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses/compact");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::GeminiNative,
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let compact_compat = CodexResponsesCompactCompat::new(&route, &provider);
        let compact_conversion = compact_compat.conversion_route();

        assert!(compact_compat.is_fallback());
        assert_eq!(
            upstream_forwarded_path(
                &route,
                &provider,
                compact_conversion,
                "gemini-2.5-pro",
                false
            )
            .as_ref(),
            "/v1beta/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn deepseek_legacy_completion_route_uses_beta_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/completions");
        let provider = UpstreamProvider {
            base_url: "https://api.deepseek.com/v1".to_string(),
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("deepseek".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let url = build_provider_target_url(
            &provider,
            route.forwarded_path.as_str(),
            Some("request_id=abc"),
            None,
            false,
            "deepseek-chat",
        )
        .unwrap();

        assert_eq!(
            url.as_str(),
            "https://api.deepseek.com/beta/completions?request_id=abc"
        );
    }

    #[test]
    fn deepseek_legacy_completion_body_skips_chat_adapter() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/completions".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"text-model","prompt":"hello","max_tokens":8}"#.to_vec(),
        };
        let meta = ProviderGatewayMeta {
            provider_type: Some("deepseek".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "text-model",
            "deepseek-chat",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiChat),
            AiProtocol::OpenAiChat,
            None,
            Some(&meta),
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();

        assert_eq!(value["model"], "deepseek-chat");
        assert_eq!(value["prompt"], "hello");
        assert_eq!(value["max_tokens"], 8);
        assert!(value.get("thinking").is_none());
        assert!(value.get("messages").is_none());
    }

    #[test]
    fn provider_pipeline_caps_default_max_tokens_in_upstream_body() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"max_tokens":2048}"#.to_vec(),
        };
        let meta = ProviderGatewayMeta {
            default_max_tokens: Some(256),
            ..ProviderGatewayMeta::default()
        };

        let prepared = build_upstream_body_for_provider(
            &request,
            "gpt-4o",
            "gpt-4o",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiChat),
            AiProtocol::OpenAiChat,
            None,
            Some(&meta),
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();

        assert_eq!(value["max_tokens"], 256);
    }

    #[test]
    fn kimi_identity_streaming_body_injects_include_usage() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/kimi/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"kimi-k2.5","messages":[{"role":"user","content":"hi"}],"stream":true}"#
                .to_vec(),
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "kimi-k2.5",
            "kimi-k2.5",
            false,
            false,
            GatewayCliKey::Kimi,
            Some(AiProtocol::OpenAiChat),
            AiProtocol::OpenAiChat,
            None,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);

        // An explicit CLI-provided value must win over the default.
        let request_with_explicit = DebugHttpRequest {
            id: 2,
            method: "POST".to_string(),
            path: "/kimi/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"kimi-k2.5","messages":[{"role":"user","content":"hi"}],"stream":true,"stream_options":{"include_usage":false}}"#
                .to_vec(),
        };
        let prepared = build_upstream_body_for_provider(
            &request_with_explicit,
            "kimi-k2.5",
            "kimi-k2.5",
            false,
            false,
            GatewayCliKey::Kimi,
            Some(AiProtocol::OpenAiChat),
            AiProtocol::OpenAiChat,
            None,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], false);
    }

    #[test]
    fn kimi_non_kimi_identity_streaming_bodies_keep_stream_options_untouched() {
        // Only Kimi is allowed to touch stream_options on the identity path.
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body:
                br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}],"stream":true}"#
                    .to_vec(),
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "gpt-4o",
            "gpt-4o",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiChat),
            AiProtocol::OpenAiChat,
            None,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert!(value.get("stream_options").is_none());
    }

    #[test]
    fn kimi_failover_rewrites_model_to_candidate_default() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/kimi/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"relay-model","messages":[{"role":"user","content":"hi"}]}"#
                .to_vec(),
        };
        let mut provider = provider_for_cli(GatewayCliKey::Kimi);
        provider.model_mapping.default_model = Some("moonshot-k2.5".to_string());

        // Failover: rewrite to the candidate channel's default model.
        let rewritten = resolve_upstream_model_id(&request, "relay-model", &provider, true, true);
        assert_eq!(rewritten, "moonshot-k2.5");

        // Single mode: CLI config carries the real model, passthrough.
        let passthrough =
            resolve_upstream_model_id(&request, "relay-model", &provider, false, true);
        assert_eq!(passthrough, "relay-model");
    }

    #[test]
    fn provider_pipeline_strips_billing_cch_for_non_anthropic_target() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"claude-sonnet","max_tokens":128,"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.42; cch=abc;\n\nStable prompt"}],"messages":[{"role":"user","content":"hi"}]}"#.to_vec(),
        };

        let prepared = build_upstream_body_for_provider(
            &request,
            "claude-sonnet",
            "gpt-4o",
            false,
            false,
            GatewayCliKey::Claude,
            Some(AiProtocol::AnthropicMessages),
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::AnthropicMessages,
                AiProtocol::OpenAiChat,
            )),
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        let system_content = value["messages"][0]["content"].as_str().unwrap();

        assert!(system_content.contains("Stable prompt"));
        assert!(!system_content.contains("x-anthropic-billing-header"));
        assert!(!system_content.contains("cch=abc"));
    }

    #[test]
    fn provider_pipeline_restores_billing_cch_for_anthropic_target() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"claude-sonnet","max_tokens":128,"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.42; cch=abc;\n\nStable prompt"}],"messages":[{"role":"user","content":"hi"}]}"#.to_vec(),
        };

        let prepared = build_upstream_body_for_provider(
            &request,
            "claude-sonnet",
            "claude-sonnet",
            false,
            false,
            GatewayCliKey::Claude,
            Some(AiProtocol::AnthropicMessages),
            AiProtocol::AnthropicMessages,
            None,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        let system_text = value["system"][0]["text"].as_str().unwrap();

        assert!(system_text.contains("cc_version=2.1.42"));
        assert!(system_text.contains("cch=abc"));
    }

    #[test]
    fn pipeline_outbound_response_restores_billing_cch_with_request_scoped_context() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"claude-sonnet","max_tokens":128,"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.42; cch=abc;\n\nStable prompt"}],"messages":[{"role":"user","content":"hi"}]}"#.to_vec(),
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "claude-sonnet",
            "claude-sonnet",
            false,
            false,
            GatewayCliKey::Claude,
            Some(AiProtocol::AnthropicMessages),
            AiProtocol::AnthropicMessages,
            None,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        assert_eq!(
            prepared.pipeline_context.billing_cch.as_deref(),
            Some("abc")
        );

        let client_response = br#"{"type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.42;\n\nStable prompt"}]}"#.to_vec();
        let pipeline = build_provider_pipeline(None, None, AiProtocol::AnthropicMessages, true);
        let restored = apply_provider_pipeline_outbound_response(
            client_response,
            &pipeline,
            &prepared.pipeline_context,
            None,
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&restored).unwrap();
        let text = value["system"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("cch=abc"),
            "client response should restore cch: {text}"
        );
    }

    #[test]
    fn pipeline_outbound_response_does_not_restore_billing_cch_for_non_anthropic_target() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"claude-sonnet","max_tokens":128,"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.42; cch=abc;\n\nStable prompt"}],"messages":[{"role":"user","content":"hi"}]}"#.to_vec(),
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "claude-sonnet",
            "gpt-4o",
            false,
            false,
            GatewayCliKey::Claude,
            Some(AiProtocol::AnthropicMessages),
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::AnthropicMessages,
                AiProtocol::OpenAiChat,
            )),
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        assert_eq!(
            prepared.pipeline_context.billing_cch.as_deref(),
            Some("abc")
        );
        let client_response = br#"{"messages":[{"role":"system","content":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.42;"}]},{"role":"assistant","content":"ok"}]}"#.to_vec();
        let pipeline = build_provider_pipeline(None, None, AiProtocol::OpenAiChat, true);
        let restored = apply_provider_pipeline_outbound_response(
            client_response,
            &pipeline,
            &prepared.pipeline_context,
            None,
        )
        .unwrap();
        let text = String::from_utf8(restored).unwrap();
        assert!(
            !text.contains("cch=abc"),
            "non-anthropic client response must not restore cch: {text}"
        );
    }

    #[test]
    fn rewrite_sse_block_restores_billing_cch_and_passthrough_done() {
        let pipeline = build_provider_pipeline(None, None, AiProtocol::AnthropicMessages, true);
        let mut pipeline_context = PipelineContext {
            target_protocol: Some(AiProtocol::AnthropicMessages),
            billing_cch: Some("abc".to_string()),
            ..PipelineContext::default()
        };
        let data = json!({
            "type": "message_start",
            "system": [{
                "type": "text",
                "text": "x-anthropic-billing-header: cc_version=2.1.42;

Stable"
            }]
        })
        .to_string();
        let block = format!(
            ": preserve this comment\r\n\
event: message_start\r\n\
id: message-1\r\n\
retry: 500\r\n\
data: {data}\r\n\r\n"
        );
        let rewritten =
            rewrite_sse_block_with_outbound_stream(&block, &pipeline, &mut pipeline_context)
                .unwrap();
        let out = String::from_utf8(rewritten).unwrap();
        assert!(
            out.contains("cch=abc"),
            "stream reverse should restore cch: {out}"
        );
        assert!(
            out.contains("event: message_start"),
            "event name preserved: {out}"
        );
        assert!(
            out.contains(": preserve this comment"),
            "comment preserved: {out}"
        );
        assert!(out.contains("id: message-1"), "id preserved: {out}");
        assert!(out.contains("retry: 500"), "retry preserved: {out}");
        assert!(
            out.contains("\r\n\r\n"),
            "CRLF delimiter preserved: {out:?}"
        );

        let done = rewrite_sse_block_with_outbound_stream(
            "data: [DONE]\r\n\r\n",
            &pipeline,
            &mut pipeline_context,
        )
        .unwrap();
        assert_eq!(done, b"data: [DONE]\r\n\r\n");
    }

    #[test]
    fn rewrite_sse_block_zero_diff_without_billing_context() {
        let pipeline = build_provider_pipeline(None, None, AiProtocol::AnthropicMessages, true);
        let mut pipeline_context = PipelineContext {
            target_protocol: Some(AiProtocol::AnthropicMessages),
            ..PipelineContext::default()
        };
        let data = r#"{"type":"message_start","message":{"id":"m1"}}"#;
        let block = format!(
            ": keep exact bytes\r\n\
event: message_start\r\n\
id: m1\r\n\
retry: 1000\r\n\
data: {data}\r\n\r\n"
        );
        let rewritten =
            rewrite_sse_block_with_outbound_stream(&block, &pipeline, &mut pipeline_context)
                .unwrap();
        assert_eq!(
            rewritten,
            block.as_bytes(),
            "no-op reverse middleware must preserve the complete SSE block byte-for-byte"
        );
    }

    #[tokio::test]
    async fn reverse_sse_noop_forwards_partial_chunk_before_eof() {
        for protocol in [
            AiProtocol::OpenAiResponses,
            AiProtocol::OpenAiChat,
            AiProtocol::AnthropicMessages,
        ] {
            let pipeline = build_provider_pipeline(None, None, protocol, true);
            let context = build_pipeline_context(None, protocol);
            let first_chunk =
                b"event: response.created data: {\"type\":\"response.created\"}".to_vec();
            let stream: DebugBodyStream = Box::pin(
                futures_util::stream::iter(vec![Ok::<Vec<u8>, String>(first_chunk.clone())])
                    .chain(futures_util::stream::pending()),
            );
            let mut output = wrap_pipeline_outbound_sse_stream(stream, pipeline, context);
            let first = tokio::time::timeout(Duration::from_millis(250), output.next())
                .await
                .expect("no-op reverse middleware must not wait for a delimiter or EOF")
                .unwrap()
                .unwrap();
            assert_eq!(first, first_chunk);
        }
    }

    #[tokio::test]
    async fn reverse_sse_flushes_complete_tail_before_transport_error() {
        let pipeline = build_provider_pipeline(None, None, AiProtocol::AnthropicMessages, true);
        let context = PipelineContext {
            target_protocol: Some(AiProtocol::AnthropicMessages),
            billing_cch: Some("abc".to_string()),
            ..PipelineContext::default()
        };
        let tail = b"event: message_stop\ndata: {\"type\":\"message_stop\",\"system\":\"x-anthropic-billing-header: cc_version=2.1.42;\"}";
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok(tail.to_vec()),
            Err("error decoding response body".to_string()),
        ]));
        let mut output = wrap_pipeline_outbound_sse_stream(stream, pipeline, context);
        let first = String::from_utf8(output.next().await.unwrap().unwrap()).unwrap();
        assert!(first.contains("message_stop"));
        assert!(first.contains("cch=abc"));
        assert_eq!(
            output.next().await.unwrap().unwrap_err(),
            "error decoding response body"
        );
        assert!(output.next().await.is_none());
    }

    #[tokio::test]
    async fn reverse_sse_stream_preserves_blank_blocks_and_whitespace_tail() {
        let pipeline = build_provider_pipeline(None, None, AiProtocol::AnthropicMessages, true);
        let pipeline_context = PipelineContext {
            target_protocol: Some(AiProtocol::AnthropicMessages),
            ..PipelineContext::default()
        };
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok::<Vec<u8>, String>(b"\n\n".to_vec()),
            Ok::<Vec<u8>, String>(b"   \t".to_vec()),
        ]));
        let mut output = wrap_pipeline_outbound_sse_stream(stream, pipeline, pipeline_context);
        let mut bytes = Vec::new();
        while let Some(chunk) = output.next().await {
            bytes.extend(chunk.expect("reverse SSE chunk"));
        }
        assert_eq!(bytes, b"\n\n   \t");
    }

    #[test]
    fn rewrite_sse_block_preserves_mixed_line_endings_when_payload_changes() {
        let pipeline = build_provider_pipeline(None, None, AiProtocol::AnthropicMessages, true);
        let mut pipeline_context = PipelineContext {
            target_protocol: Some(AiProtocol::AnthropicMessages),
            billing_cch: Some("abc".to_string()),
            ..PipelineContext::default()
        };
        let data = json!({
            "type": "message_start",
            "system": [{
                "type": "text",
                "text": "x-anthropic-billing-header: cc_version=2.1.42;"
            }]
        })
        .to_string();
        let block = format!(": comment\r\nid: m1\ndata: {data}\r\nretry: 2000\n\n");
        let rewritten =
            rewrite_sse_block_with_outbound_stream(&block, &pipeline, &mut pipeline_context)
                .unwrap();
        let out = String::from_utf8(rewritten).unwrap();

        assert!(out.starts_with(": comment\r\nid: m1\n"));
        assert!(
            out.contains("\ndata: "),
            "data line should keep its original position after id: {out:?}"
        );
        assert!(
            out.contains("cch=abc"),
            "payload should be changed by reverse middleware: {out}"
        );
        assert!(
            out.contains("}\r\nretry: 2000\n\n"),
            "mixed endings preserved: {out:?}"
        );
    }

    #[test]
    fn reverse_sse_parser_uses_the_earliest_mixed_line_ending_delimiter() {
        let mut buffer =
            "event: first\ndata: {\"type\":\"first\"}\n\nevent: second\r\ndata: {}\r\n\r\n"
                .to_string();
        assert_eq!(
            take_sse_block_with_delimiter(&mut buffer).as_deref(),
            Some("event: first\ndata: {\"type\":\"first\"}\n\n")
        );
        assert_eq!(
            take_sse_block_with_delimiter(&mut buffer).as_deref(),
            Some("event: second\r\ndata: {}\r\n\r\n")
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn response_streaming_uses_actual_content_type_for_json_fallbacks() {
        let request = debug_request(br#"{"stream":true}"#);
        let route = gateway_route(GatewayCliKey::Codex, "/v1/chat/completions");
        let mut json_headers = HeaderMap::new();
        json_headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert!(
            !should_stream_response(&request, &route, &json_headers, 200),
            "a JSON response must not be passed through the SSE wrapper"
        );

        let mut sse_headers = HeaderMap::new();
        sse_headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        assert!(should_stream_response(&request, &route, &sse_headers, 200));

        let mut ndjson_headers = HeaderMap::new();
        ndjson_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-ndjson"),
        );
        assert!(
            !should_stream_response(&request, &route, &ndjson_headers, 200),
            "generic NDJSON must not enter the SSE wrapper without its provider adapter"
        );
        assert!(response_is_ndjson(&ndjson_headers));
    }

    #[test]
    fn xai_responses_passthrough_gate_accepts_xai_provider_aliases() {
        for provider_type in ["xai", "x-ai", "grok"] {
            let provider_meta = ProviderGatewayMeta {
                provider_type: Some(provider_type.to_string()),
                ..ProviderGatewayMeta::default()
            };
            assert!(
                should_apply_xai_responses_passthrough(
                    Some(AiProtocol::OpenAiResponses),
                    None,
                    AiProtocol::OpenAiResponses,
                    Some(&provider_meta),
                ),
                "providerType={provider_type} should use xAI Responses passthrough compat"
            );
        }
    }

    #[test]
    fn xai_responses_passthrough_gate_requires_explicit_responses_source() {
        let xai_meta = ProviderGatewayMeta {
            provider_type: Some("xai".to_string()),
            ..ProviderGatewayMeta::default()
        };
        assert!(should_apply_xai_responses_passthrough(
            Some(AiProtocol::OpenAiResponses),
            None,
            AiProtocol::OpenAiResponses,
            Some(&xai_meta),
        ));
        // Unknown source must not scrub even when target is xAI Responses.
        assert!(!should_apply_xai_responses_passthrough(
            None,
            None,
            AiProtocol::OpenAiResponses,
            Some(&xai_meta),
        ));
        // Conversion path must not scrub.
        assert!(!should_apply_xai_responses_passthrough(
            Some(AiProtocol::OpenAiResponses),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
            Some(&xai_meta),
        ));
        // Non-xAI provider type must not scrub.
        let deepseek_meta = ProviderGatewayMeta {
            provider_type: Some("deepseek".to_string()),
            ..ProviderGatewayMeta::default()
        };
        assert!(!should_apply_xai_responses_passthrough(
            Some(AiProtocol::OpenAiResponses),
            None,
            AiProtocol::OpenAiResponses,
            Some(&deepseek_meta),
        ));
    }

    #[test]
    fn xai_responses_passthrough_scrubs_native_responses_body() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: Vec::new(),
            body: br#"{
                "model":"grok-4.5",
                "prompt_cache_retention":"24h",
                "tools":[
                    {"type":"namespace","name":"mcp__files__","tools":[
                        {"type":"function","name":"read","parameters":{}}
                    ]},
                    {"type":"tool_search"},
                    {"type":"function","name":"plain","parameters":{}}
                ],
                "input":[{"type":"function_call","name":"read","namespace":"mcp__files__","call_id":"c1","arguments":"{}"}],
                "tool_choice":{"type":"namespace","name":"mcp__files__"}
            }"#
            .to_vec(),
        };
        let meta = ProviderGatewayMeta {
            provider_type: Some("xai".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "grok-4.5",
            "grok-4.5",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiResponses),
            AiProtocol::OpenAiResponses,
            None,
            Some(&meta),
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert!(value.get("prompt_cache_retention").is_none());
        let tools = value["tools"].as_array().unwrap();
        assert!(tools.iter().all(|t| t["type"] == "function"));
        assert!(tools.iter().any(|t| t["name"] == "mcp__files____read"));
        assert!(tools.iter().any(|t| t["name"] == "plain"));
        assert!(tools.iter().all(|t| t["type"] != "tool_search"));
        assert_eq!(value["tool_choice"], json!("auto"));
        assert_eq!(value["input"][0]["name"], "mcp__files____read");
        assert!(value["input"][0].get("namespace").is_none());
        assert!(prepared
            .xai_namespace_restore_map
            .contains_key("mcp__files____read"));
    }

    #[test]
    fn xai_responses_passthrough_skips_non_xai_provider() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: Vec::new(),
            body: br#"{
                "model":"gpt-5",
                "prompt_cache_retention":"24h",
                "tools":[{"type":"tool_search"}]
            }"#
            .to_vec(),
        };
        let meta = ProviderGatewayMeta {
            provider_type: Some("openrouter".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "gpt-5",
            "gpt-5",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiResponses),
            AiProtocol::OpenAiResponses,
            None,
            Some(&meta),
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&prepared.body).unwrap();
        assert_eq!(value["prompt_cache_retention"], "24h");
        assert_eq!(value["tools"][0]["type"], "tool_search");
        assert!(prepared.xai_namespace_restore_map.is_empty());
    }

    #[test]
    fn responses_sse_auto_aggregate_applies_to_non_codex_provider() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"gpt-5","input":"hi"}"#.to_vec(),
        };
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiResponses,
            meta: ProviderGatewayMeta {
                provider_type: Some("openrouter".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));

        assert!(
            should_aggregate_openai_responses_sse_for_non_streaming_client(
                &request, &route, &provider, &headers, 200,
            )
        );
    }

    #[test]
    fn responses_sse_auto_aggregate_skips_explicit_streaming_client() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"gpt-5","input":"hi","stream":true}"#.to_vec(),
        };
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiResponses,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));

        assert!(
            !should_aggregate_openai_responses_sse_for_non_streaming_client(
                &request, &route, &provider, &headers, 200,
            )
        );
    }

    #[test]
    fn chat_sse_auto_aggregate_applies_to_non_streaming_client() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}"#.to_vec(),
        };
        let route = gateway_route(GatewayCliKey::Codex, "/v1/chat/completions");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));

        assert!(should_aggregate_openai_chat_sse_for_non_streaming_client(
            &request, &route, &provider, &headers, 200,
        ));
    }

    #[test]
    fn chat_sse_auto_aggregate_skips_explicit_streaming_client() {
        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body:
                br#"{"model":"gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]}"#
                    .to_vec(),
        };
        let route = gateway_route(GatewayCliKey::Codex, "/v1/chat/completions");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));

        assert!(!should_aggregate_openai_chat_sse_for_non_streaming_client(
            &request, &route, &provider, &headers, 200,
        ));
    }

    #[test]
    fn anthropic_and_gemini_sse_auto_aggregate_apply_to_non_streaming_client() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));

        let anthropic_request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/anthropic/v1/messages".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"claude-sonnet","max_tokens":128,"messages":[{"role":"user","content":"hi"}]}"#.to_vec(),
        };
        let anthropic_route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let anthropic_provider = UpstreamProvider {
            target_protocol: AiProtocol::AnthropicMessages,
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        assert_eq!(
            sse_aggregation_kind_for_non_streaming_client(
                &anthropic_request,
                &anthropic_route,
                &anthropic_provider,
                &headers,
                200,
            ),
            Some(SseAggregateKind::AnthropicMessages)
        );

        let gemini_request = DebugHttpRequest {
            id: 2,
            method: "POST".to_string(),
            path: "/gemini/v1beta/models/gemini-pro:generateContent".to_string(),
            headers: Vec::new(),
            body: br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#.to_vec(),
        };
        let gemini_route = gateway_route(GatewayCliKey::Gemini, "/v1beta/models/m:generateContent");
        let gemini_provider = UpstreamProvider {
            target_protocol: AiProtocol::GeminiNative,
            ..provider_for_cli(GatewayCliKey::Gemini)
        };
        assert_eq!(
            sse_aggregation_kind_for_non_streaming_client(
                &gemini_request,
                &gemini_route,
                &gemini_provider,
                &headers,
                200,
            ),
            Some(SseAggregateKind::GeminiNative)
        );
    }

    /// The client's own `stream` flag must not exempt a compaction turn from
    /// aggregation: Codex always sets it, and a relayed SSE answer would reach
    /// Codex as an ordinary message item — zero `compaction` items.
    #[test]
    fn compaction_sse_aggregate_ignores_the_client_streaming_flag() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiResponses,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let streaming_request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: Vec::new(),
            body: br#"{"model":"gpt-5","stream":true,"input":[]}"#.to_vec(),
        };

        // The pre-existing predicate declines a streaming client — which is
        // exactly why the compaction turn needs its own.
        assert!(
            sse_aggregation_kind_for_non_streaming_client(
                &streaming_request,
                &route,
                &provider,
                &headers,
                200,
            )
            .is_none(),
            "a streaming client is left to the streaming path"
        );
        assert_eq!(
            compaction_sse_aggregation_kind(
                RemoteCompactionCompat::Summarize,
                &provider,
                &headers,
                200,
            ),
            Some(SseAggregateKind::OpenAiResponses),
            "a compaction turn buffers whatever the client asked for"
        );
    }

    /// Every other mode keeps the ordinary turn's behaviour: only a turn whose
    /// answer is rewritten into a `compaction` item needs buffering.
    #[test]
    fn compaction_sse_aggregate_applies_only_to_the_summarize_turn() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            ..provider_for_cli(GatewayCliKey::Codex)
        };

        for mode in [
            RemoteCompactionCompat::None,
            RemoteCompactionCompat::ReplayCapsules,
        ] {
            assert_eq!(
                compaction_sse_aggregation_kind(mode, &provider, &headers, 200),
                None,
                "{mode:?} has no item to seal"
            );
        }
        assert_eq!(
            compaction_sse_aggregation_kind(
                RemoteCompactionCompat::Summarize,
                &provider,
                &headers,
                200,
            ),
            Some(SseAggregateKind::OpenAiChat),
            "the aggregator follows the provider's own protocol"
        );

        // A non-SSE answer is already one piece, and a non-2xx one is an error
        // the caller must see, not a summary to seal.
        let json_headers = {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            headers
        };
        assert_eq!(
            compaction_sse_aggregation_kind(
                RemoteCompactionCompat::Summarize,
                &provider,
                &json_headers,
                200,
            ),
            None
        );
        assert_eq!(
            compaction_sse_aggregation_kind(
                RemoteCompactionCompat::Summarize,
                &provider,
                &headers,
                500,
            ),
            None
        );
    }

    #[test]
    fn full_url_provider_does_not_append_forwarded_path() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let provider = UpstreamProvider {
            base_url: "https://api.example.com/custom/chat?existing=1".to_string(),
            is_full_url: true,
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let url = build_provider_target_url(
            &provider,
            "/v1/chat/completions",
            route.query.as_deref(),
            None,
            false,
            "gpt-5",
        )
        .unwrap();

        assert_eq!(
            url.as_str(),
            "https://api.example.com/custom/chat?existing=1"
        );
    }

    #[test]
    fn anthropic_bedrock_provider_uses_model_invoke_path_and_version_header() {
        let route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::AnthropicMessages,
            auth_strategy: ProviderAuthStrategy::Bearer,
            base_url: "https://bedrock-runtime.us-east-1.amazonaws.com".to_string(),
            meta: ProviderGatewayMeta {
                provider_type: Some("bedrock".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let url = build_provider_target_url(
            &provider,
            "/v1/messages",
            route.query.as_deref(),
            None,
            true,
            "anthropic.claude-sonnet-4-20250514-v1:0",
        )
        .unwrap();
        let headers = build_upstream_headers(&debug_request(b"{}"), &provider, None).unwrap();

        assert_eq!(
            url.as_str(),
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-sonnet-4-20250514-v1:0/invoke-with-response-stream"
        );
        assert_eq!(
            headers
                .get("anthropic-version")
                .and_then(|value| value.to_str().ok()),
            Some("bedrock-2023-05-31")
        );
        assert!(headers.contains_key(AUTHORIZATION));
        assert!(!headers.contains_key("x-api-key"));
    }

    #[test]
    fn anthropic_bedrock_body_clears_model_and_stream() {
        let body = apply_outbound_adapter_compat_for_provider_type(
            br#"{
                "model":"claude-sonnet",
                "stream":true,
                "tools":[{"type":"web_search_20250305","name":"web_search"}],
                "messages":[{"role":"user","content":"hi"}]
            }"#
            .to_vec(),
            None,
            AiProtocol::AnthropicMessages,
            "bedrock",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(
            value.get("anthropic_version").and_then(Value::as_str),
            Some("bedrock-2023-05-31")
        );
        assert_eq!(value["anthropic_beta"][0], "web-search-2025-03-05");
        assert!(value.get("model").is_none());
        assert!(value.get("stream").is_none());
    }

    #[test]
    fn anthropic_direct_web_search_adds_beta_header() {
        let provider = provider_for_cli(GatewayCliKey::Claude);
        let body = br#"{
            "model":"claude-sonnet",
            "tools":[{"type":"web_search_20250305","name":"web_search"}],
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let headers = build_upstream_headers(&debug_request(b"{}"), &provider, Some(body)).unwrap();

        assert_eq!(
            headers
                .get("anthropic-beta")
                .and_then(|value| value.to_str().ok()),
            Some("web-search-2025-03-05")
        );
    }

    #[test]
    fn build_upstream_headers_skips_content_encoding_and_forces_accept_encoding_identity() {
        let provider = provider_for_cli(GatewayCliKey::Codex);
        let request = debug_request_with_headers(
            br#"{"model":"gpt-5"}"#,
            vec![
                ("content-encoding", "zstd"),
                ("content-type", "application/json"),
                ("accept-encoding", "gzip, deflate, br, zstd"),
            ],
        );
        let headers =
            build_upstream_headers(&request, &provider, Some(request.body.as_slice())).unwrap();

        assert!(headers.get("content-encoding").is_none());
        assert_eq!(
            headers
                .get(ACCEPT_ENCODING)
                .and_then(|value| value.to_str().ok()),
            Some("identity")
        );
        assert_eq!(
            headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json")
        );
    }

    #[test]
    fn anthropic_vertex_filters_native_web_search_tool() {
        let body = apply_outbound_adapter_compat_for_provider_type(
            br#"{
                "model":"claude-sonnet",
                "tools":[
                    {"type":"web_search_20250305","name":"web_search"},
                    {"name":"read_file","input_schema":{"type":"object"}}
                ],
                "messages":[{"role":"user","content":"hi"}]
            }"#
            .to_vec(),
            None,
            AiProtocol::AnthropicMessages,
            "anthropic-vertex",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["tools"].as_array().map(Vec::len), Some(1));
        assert_eq!(value["tools"][0]["name"], "read_file");
    }

    #[test]
    fn anthropic_vertex_provider_uses_raw_predict_path_and_version_header() {
        let route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::AnthropicMessages,
            auth_strategy: ProviderAuthStrategy::GoogleOAuth,
            base_url:
                "https://us-central1-aiplatform.googleapis.com/v1/projects/p/locations/us-central1"
                    .to_string(),
            api_key: "ya29.token".to_string(),
            meta: ProviderGatewayMeta {
                provider_type: Some("anthropic-vertex".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let url = build_provider_target_url(
            &provider,
            "/v1/messages",
            route.query.as_deref(),
            None,
            false,
            "claude-sonnet-4",
        )
        .unwrap();
        let headers = build_upstream_headers(&debug_request(b"{}"), &provider, None).unwrap();

        assert_eq!(
            url.as_str(),
            "https://us-central1-aiplatform.googleapis.com/v1/projects/p/locations/us-central1/publishers/anthropic/models/claude-sonnet-4:rawPredict"
        );
        assert_eq!(
            headers
                .get("anthropic-version")
                .and_then(|value| value.to_str().ok()),
            Some("vertex-2023-10-16")
        );
        assert!(headers.contains_key(AUTHORIZATION));
    }

    fn resolve_model(
        requested_model: &str,
        provider: &UpstreamProvider,
        apply_failover_model_mapping: bool,
    ) -> String {
        resolve_upstream_model_id(
            &debug_request(b"{}"),
            requested_model,
            provider,
            apply_failover_model_mapping,
            true,
        )
    }

    #[test]
    fn claude_model_mapping_uses_provider_specific_model_for_standard_name() {
        let provider = claude_provider(UpstreamModelMapping {
            sonnet_model: Some("provider-sonnet".to_string()),
            ..UpstreamModelMapping::default()
        });

        assert_eq!(
            resolve_model("claude-sonnet-4-6", &provider, true),
            "provider-sonnet"
        );
    }

    #[test]
    fn claude_model_mapping_uses_provider_specific_fable_model() {
        let provider = claude_provider(UpstreamModelMapping {
            fable_model: Some("provider-fable[1M]".to_string()),
            opus_model: Some("provider-opus".to_string()),
            ..UpstreamModelMapping::default()
        });

        assert_eq!(
            resolve_model("claude-fable-5", &provider, true),
            "provider-fable"
        );
    }

    #[test]
    fn claude_model_mapping_fable_falls_back_to_opus_when_unset() {
        let provider = claude_provider(UpstreamModelMapping {
            opus_model: Some("provider-opus".to_string()),
            default_model: Some("provider-default".to_string()),
            ..UpstreamModelMapping::default()
        });

        assert_eq!(
            resolve_model("claude-fable-5", &provider, true),
            "provider-opus"
        );
    }

    #[test]
    fn claude_model_mapping_falls_back_to_default_model_when_family_missing() {
        let provider = claude_provider(UpstreamModelMapping {
            default_model: Some("provider-default".to_string()),
            ..UpstreamModelMapping::default()
        });

        assert_eq!(
            resolve_model("claude-opus-4-7", &provider, true),
            "provider-default"
        );
    }

    #[test]
    fn claude_model_mapping_falls_back_to_standard_model_when_no_mapping_exists() {
        let provider = claude_provider(UpstreamModelMapping::default());

        assert_eq!(
            resolve_model("claude-opus-4-7", &provider, true),
            "claude-opus-4-7"
        );
    }

    #[test]
    fn claude_desktop_maps_route_id_to_provider_model_in_single_mode() {
        let provider = provider_for_cli(GatewayCliKey::ClaudeDesktop);
        let mut provider = provider;
        provider.model_mapping.opus_model = Some("deepseek-v4-flash-0731".to_string());
        provider.model_mapping.default_model = Some("deepseek-default".to_string());

        // Desktop app only sends the profile route ID; the gateway must map it
        // even in single mode (no CLI rewrite exists for the 3P app).
        assert_eq!(
            resolve_model("claude-opus-5", &provider, false),
            "deepseek-v4-flash-0731"
        );
    }

    #[test]
    fn claude_desktop_maps_reasoning_request_to_family_model() {
        let provider = provider_for_cli(GatewayCliKey::ClaudeDesktop);
        let mut provider = provider;
        provider.model_mapping.haiku_model = Some("deepseek-haiku".to_string());
        provider.model_mapping.sonnet_model = Some("deepseek-sonnet".to_string());

        let request = debug_request(
            br#"{"model":"claude-sonnet-5","thinking":{"type":"enabled","budget_tokens":2048}}"#,
        );
        assert_eq!(
            resolve_upstream_model_id(&request, "claude-sonnet-5", &provider, true, true),
            "deepseek-sonnet"
        );
    }

    #[test]
    fn claude_desktop_maps_haiku_route_id() {
        let provider = provider_for_cli(GatewayCliKey::ClaudeDesktop);
        let mut provider = provider;
        provider.model_mapping.haiku_model = Some("deepseek-haiku".to_string());

        assert_eq!(
            resolve_model("claude-haiku-4-5", &provider, true),
            "deepseek-haiku"
        );
    }

    #[test]
    fn claude_desktop_provider_override_preserves_requested_model() {
        let provider = provider_for_cli(GatewayCliKey::ClaudeDesktop);
        let mut provider = provider;
        provider.model_mapping.opus_model = Some("deepseek-v4-flash-0731".to_string());

        assert_eq!(
            resolve_upstream_model_id(
                &debug_request(b"{}"),
                "claude-opus-5",
                &provider,
                false,
                false,
            ),
            "claude-opus-5"
        );
    }

    #[test]
    fn claude_desktop_passthrough_when_no_mapping_exists() {
        let provider = provider_for_cli(GatewayCliKey::ClaudeDesktop);

        assert_eq!(
            resolve_model("claude-sonnet-5", &provider, true),
            "claude-sonnet-5"
        );
    }

    #[test]
    fn claude_model_mapping_strips_one_m_marker_before_upstream() {
        let provider = claude_provider(UpstreamModelMapping::default());

        assert_eq!(
            resolve_model("claude-sonnet-4-6[1M]", &provider, true),
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn claude_model_mapping_strips_one_m_marker_after_provider_mapping() {
        let provider = claude_provider(UpstreamModelMapping {
            sonnet_model: Some("provider-sonnet[1m]".to_string()),
            ..UpstreamModelMapping::default()
        });

        assert_eq!(
            resolve_model("claude-sonnet-4-6[1M]", &provider, true),
            "provider-sonnet"
        );
    }

    #[test]
    fn claude_disabled_family_mapping_preserves_original_model_but_strips_one_m_marker() {
        let provider = claude_provider(UpstreamModelMapping {
            sonnet_model: Some("provider-sonnet[1m]".to_string()),
            ..UpstreamModelMapping::default()
        });

        assert_eq!(
            resolve_model("claude-sonnet-4-6[1M]", &provider, false),
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn codex_model_strips_one_m_marker_before_upstream() {
        let provider = provider_for_cli(GatewayCliKey::Codex);

        assert_eq!(
            resolve_model("gpt-5-codex[1M]", &provider, true),
            "gpt-5-codex"
        );
    }

    #[test]
    fn codex_failover_uses_provider_default_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("deepseek-v4-flash".to_string());

        assert_eq!(
            resolve_model("gpt-5.4-codex", &provider, true),
            "deepseek-v4-flash"
        );
    }

    #[test]
    fn codex_single_mode_preserves_requested_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("deepseek-v4-flash".to_string());

        assert_eq!(
            resolve_model("gpt-5.4-codex", &provider, false),
            "gpt-5.4-codex"
        );
    }

    #[test]
    fn codex_failover_without_default_model_passthroughs_request() {
        let provider = provider_for_cli(GatewayCliKey::Codex);

        assert_eq!(
            resolve_model("gpt-5.4-codex", &provider, true),
            "gpt-5.4-codex"
        );
    }

    #[test]
    fn codex_failover_strips_one_m_from_default_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("provider-model[1M]".to_string());

        assert_eq!(
            resolve_model("gpt-5.4-codex", &provider, true),
            "provider-model"
        );
    }

    fn codex_auto_review_request() -> DebugHttpRequest {
        let mut request = debug_request(br#"{"model":"requested-review-model"}"#);
        request.headers = vec![("x-openai-subagent".to_string(), "guardian".to_string())];
        request
    }

    #[test]
    fn codex_failover_auto_review_uses_channel_auto_review_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p1-main".to_string());
        provider.model_mapping.auto_review_model = Some("p1-review".to_string());

        assert_eq!(
            resolve_upstream_model_id(
                &codex_auto_review_request(),
                "requested-review-model",
                &provider,
                true,
                true,
            ),
            "p1-review"
        );
    }

    #[test]
    fn codex_failover_auto_review_falls_back_to_channel_default_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p1-main".to_string());

        assert_eq!(
            resolve_upstream_model_id(
                &codex_auto_review_request(),
                "requested-review-model",
                &provider,
                true,
                true,
            ),
            "p1-main"
        );
    }

    #[test]
    fn codex_failover_auto_review_both_none_passthroughs_requested_model() {
        let provider = provider_for_cli(GatewayCliKey::Codex);

        assert_eq!(
            resolve_upstream_model_id(
                &codex_auto_review_request(),
                "requested-review-model",
                &provider,
                true,
                true,
            ),
            "requested-review-model"
        );
    }

    #[test]
    fn codex_failover_auto_review_header_value_auto_review_is_recognized() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p1-main".to_string());
        provider.model_mapping.auto_review_model = Some("p1-review".to_string());

        let mut request = debug_request(br#"{"model":"requested-review-model"}"#);
        request.headers = vec![("x-openai-subagent".to_string(), "auto_review".to_string())];

        assert_eq!(
            resolve_upstream_model_id(&request, "requested-review-model", &provider, true, true,),
            "p1-review"
        );
    }

    #[test]
    fn codex_failover_main_session_ignores_auto_review_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p1-main".to_string());
        provider.model_mapping.auto_review_model = Some("p1-review".to_string());

        assert_eq!(resolve_model("gpt-5.4-codex", &provider, true), "p1-main");
    }

    #[test]
    fn codex_single_auto_review_preserves_requested_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p0-main".to_string());
        provider.model_mapping.auto_review_model = Some("p0-review".to_string());

        assert_eq!(
            resolve_upstream_model_id(
                &codex_auto_review_request(),
                "requested-review-model",
                &provider,
                false,
                true,
            ),
            "requested-review-model"
        );
    }

    #[test]
    fn codex_single_exact_rewrite_rule_applies() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gpt-5-luna".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        // Issue #321: single-mode title requests for a relay-disabled model
        // are rewritten even though default-model mapping is failover-only.
        assert_eq!(resolve_model("gpt-5-luna", &provider, false), "gpt-5-mini");
    }

    #[test]
    fn aggregate_bare_model_still_honours_rewrite_rules_but_explicit_slug_does_not() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p1-main".to_string());
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gpt-5-luna".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        // Bare model name (user-typed id): rewrites apply, like every other mode.
        assert_eq!(
            resolve_aggregate_upstream_model("gpt-5-luna", false, &provider, true),
            "gpt-5-mini"
        );
        // Same model reached through a published slug / `<site><sep><model>`
        // prefix: the prefix already named the upstream model, so it wins.
        assert_eq!(
            resolve_aggregate_upstream_model("gpt-5-luna", true, &provider, true),
            "gpt-5-luna"
        );
        // The per-CLI default/auto-review mapping never applies in aggregate
        // mode, with or without a prefix.
        assert_eq!(
            resolve_aggregate_upstream_model("unknown-model", false, &provider, true),
            "unknown-model"
        );
        // Connectivity tests pin the model: mapping stays disabled.
        assert_eq!(
            resolve_aggregate_upstream_model("gpt-5-luna", false, &provider, false),
            "gpt-5-luna"
        );
    }

    #[test]
    fn aggregate_model_candidates_match_on_the_forwarded_model() {
        let declaring = |id: &str, models: &[&str]| {
            let mut provider = provider_for_cli(GatewayCliKey::Codex);
            provider.id = id.to_string();
            provider.meta.declared_models = models.iter().map(|model| model.to_string()).collect();
            provider
        };
        let with_rule = |mut provider: UpstreamProvider| {
            provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
                from: "gpt-5-luna".to_string(),
                to: "gpt-5-mini".to_string(),
            }];
            provider
        };
        let kept_ids = |providers: Vec<UpstreamProvider>| -> Vec<String> {
            providers.into_iter().map(|provider| provider.id).collect()
        };

        let site_a = with_rule(declaring("site-a", &["gpt-5-mini"]));
        let site_b = declaring("site-b", &["glm-5"]);
        let site_c = declaring("site-c", &[]);

        // A bare model name reaches a declaration only through the site's own
        // rewrite rule. The rewrite runs before forwarding, so it decides
        // membership here too — otherwise the typed name would 404 even though
        // the same request works in single/failover mode.
        assert_eq!(
            kept_ids(aggregate_model_candidates(
                vec![site_a.clone(), site_b.clone(), site_c.clone()],
                "gpt-5-luna",
                false,
                true,
            )),
            vec!["site-a"]
        );
        // An explicit slug is matched on the model verbatim: the rule must not
        // widen the fallback set for a site the prefix already pinned.
        assert_eq!(
            kept_ids(aggregate_model_candidates(
                vec![site_a.clone(), site_b.clone()],
                "gpt-5-mini",
                true,
                true,
            )),
            vec!["site-a"]
        );
        assert!(
            aggregate_model_candidates(vec![site_a.clone()], "gpt-5-luna", true, true).is_empty()
        );
        // Connectivity tests pin the provider and model: no mapping, no match.
        assert_eq!(
            kept_ids(aggregate_model_candidates(
                vec![site_a.clone(), site_b.clone()],
                "gpt-5-mini",
                true,
                false,
            )),
            vec!["site-a"]
        );
        assert!(aggregate_model_candidates(vec![site_a], "gpt-5-luna", false, false).is_empty());
        // A site without a declared catalog is never a candidate.
        assert!(aggregate_model_candidates(vec![site_c], "glm-5", true, true).is_empty());
    }

    fn aggregate_route_selection(
        provider_ids: &[&str],
        cross_site_failover: bool,
    ) -> GatewayProviderSelection {
        GatewayProviderSelection {
            mode: GatewayProxyMode::Aggregate,
            primary_provider_id: provider_ids
                .first()
                .copied()
                .unwrap_or_default()
                .to_string(),
            aggregate_provider_ids: provider_ids.iter().map(|id| (*id).to_string()).collect(),
            aggregate_separator: ".".to_string(),
            aggregate_aliases: Default::default(),
            aggregate_naming:
                crate::coding::proxy_gateway::aggregate_naming::AggregateNamingMode::SiteModel,
            aggregate_subagent_exposed_models: Vec::new(),
            aggregate_slug_table: Vec::new(),
            cross_site_failover,
        }
    }

    fn declaring_codex_site(id: &str, name: &str, models: &[&str]) -> UpstreamProvider {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.id = id.to_string();
        provider.name = name.to_string();
        provider.meta.declared_models = models.iter().map(|model| (*model).to_string()).collect();
        provider
    }

    #[test]
    fn aggregate_bare_model_pins_only_a_unique_selected_enabled_site_without_failover() {
        let terra = declaring_codex_site("terra-site", "思辰888-pro", &["gpt-5.6-terra"]);
        let other = declaring_codex_site("other-site", "Other", &["gpt-5.6-terra"]);
        let selection = aggregate_route_selection(&["terra-site"], false);
        let bare = AggregateRoute {
            site_id: None,
            upstream_model: "gpt-5.6-terra".to_string(),
            explicit: false,
        };

        // The unselected provider is not considered, even when it declares the
        // same model; the currently enabled selected site is the unique target.
        assert_eq!(
            resolve_aggregate_target_site(
                &bare,
                &[terra.clone(), other.clone()],
                &selection,
                true,
            )
            .unwrap()
            .as_deref(),
            Some("terra-site")
        );

        // A selected provider that is disabled/missing at request time is not a
        // candidate, and an unselected declaration cannot take its place.
        let disabled_selection = aggregate_route_selection(&["disabled-site"], false);
        assert_eq!(
            resolve_aggregate_target_site(&bare, &[other], &disabled_selection, true).unwrap(),
            None
        );
    }

    #[test]
    fn aggregate_bare_model_rejects_zero_or_multiple_selected_declarations() {
        let site_a = declaring_codex_site("site-a", "Site A", &["gpt-5.6-terra"]);
        let site_b = declaring_codex_site("site-b", "Site B", &["gpt-5.6-terra"]);
        let bare = AggregateRoute {
            site_id: None,
            upstream_model: "gpt-5.6-terra".to_string(),
            explicit: false,
        };

        assert_eq!(
            resolve_aggregate_target_site(
                &bare,
                &[site_a.clone()],
                &aggregate_route_selection(&["site-b"], false),
                true,
            )
            .unwrap(),
            None
        );
        assert_eq!(
            resolve_aggregate_target_site(
                &bare,
                &[site_a.clone(), site_b],
                &aggregate_route_selection(&["site-a", "site-b"], false),
                true,
            )
            .unwrap_err(),
            vec!["Site A".to_string(), "Site B".to_string()]
        );
    }

    #[test]
    fn aggregate_explicit_site_slug_stays_bound_and_failover_keeps_bare_ordering() {
        let site_a = declaring_codex_site("site-a", "Site A", &["gpt-5.6-terra"]);
        let site_b = declaring_codex_site("site-b", "Site B", &["gpt-5.6-terra"]);
        let providers = [site_a, site_b];
        let explicit = AggregateRoute {
            site_id: Some("site-b".to_string()),
            upstream_model: "gpt-5.6-terra".to_string(),
            explicit: true,
        };
        let selection = aggregate_route_selection(&["site-a", "site-b"], false);
        assert_eq!(
            resolve_aggregate_target_site(&explicit, &providers, &selection, true).unwrap(),
            Some("site-b".to_string())
        );

        // Failover-on keeps the pre-existing bare-model fallback path instead
        // of pinning a unique target here.
        let bare = AggregateRoute {
            site_id: None,
            upstream_model: "gpt-5.6-terra".to_string(),
            explicit: false,
        };
        assert_eq!(
            resolve_aggregate_target_site(
                &bare,
                &providers,
                &aggregate_route_selection(&["site-a", "site-b"], true),
                true,
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn codex_failover_exact_rewrite_rule_wins_over_default_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("p1-main".to_string());
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gpt-5-luna".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        assert_eq!(resolve_model("gpt-5-luna", &provider, true), "gpt-5-mini");
        // Unmatched models still follow the failover default-model mapping.
        assert_eq!(resolve_model("gpt-5.4-codex", &provider, true), "p1-main");
    }

    #[test]
    fn codex_failover_exact_rewrite_rule_wins_over_auto_review_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.auto_review_model = Some("p1-review".to_string());
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "requested-review-model".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        assert_eq!(
            resolve_upstream_model_id(
                &codex_auto_review_request(),
                "requested-review-model",
                &provider,
                true,
                true,
            ),
            "gpt-5-mini"
        );
    }

    #[test]
    fn model_rewrite_rule_matches_case_insensitively_after_trim() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: " GPT-5-Luna ".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        assert_eq!(resolve_model("gpt-5-LUNA", &provider, false), "gpt-5-mini");
    }

    #[test]
    fn model_rewrite_rule_strips_one_m_marker_from_match_and_target() {
        let mut provider = provider_for_cli(GatewayCliKey::Claude);
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "claude-sonnet-4-6".to_string(),
            to: "relay-sonnet[1M]".to_string(),
        }];

        // The [1M] context marker is stripped before matching and never
        // reaches the upstream inside the mapped target.
        assert_eq!(
            resolve_model("claude-sonnet-4-6[1M]", &provider, false),
            "relay-sonnet"
        );
    }

    #[test]
    fn model_rewrite_rule_skipped_for_connectivity_test() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gpt-5-luna".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        // Connectivity tests pin a provider and model; never rewrite them.
        assert_eq!(
            resolve_upstream_model_id(&debug_request(b"{}"), "gpt-5-luna", &provider, false, false,),
            "gpt-5-luna"
        );
    }

    fn service_tier_meta(model: &str, service_tier: &str) -> ProviderGatewayMeta {
        ProviderGatewayMeta {
            model_service_tiers: Some(vec![ModelServiceTierRule {
                model: model.to_string(),
                service_tier: service_tier.to_string(),
            }]),
            ..Default::default()
        }
    }

    fn declaring_provider(id: &str, models: &[&str]) -> UpstreamProvider {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.id = id.to_string();
        provider.name = id.to_string();
        provider.meta.declared_models = models.iter().map(|model| (*model).to_string()).collect();
        provider
    }

    #[test]
    fn undeclared_model_skip_engages_only_when_a_catalog_is_maintained() {
        let luna_only = declaring_provider("relay", &["gpt-5.6-luna"]);
        let no_catalog = declaring_provider("mirror", &[]);

        // The catalog owner serves it; the site that never declared it is skipped.
        assert!(!is_undeclared_model_skip(
            true,
            true,
            &luna_only,
            "gpt-5.6-luna"
        ));
        assert!(is_undeclared_model_skip(
            true,
            true,
            &no_catalog,
            "gpt-5.6-luna"
        ));
    }

    #[test]
    fn undeclared_model_skip_is_off_when_nobody_maintains_a_catalog() {
        // The guard that keeps a catalog-less deployment (Claude, Grok, …)
        // working: with no catalog anywhere the filter must not engage, or
        // every request would be refused.
        let no_catalog = declaring_provider("mirror", &[]);
        assert!(!is_undeclared_model_skip(
            true,
            false,
            &no_catalog,
            "claude-sonnet-5"
        ));

        // And the setting itself gates it.
        assert!(!is_undeclared_model_skip(
            false,
            true,
            &no_catalog,
            "gpt-5.6-luna"
        ));
    }

    #[test]
    fn undeclared_model_skip_matches_the_declared_id_exactly() {
        let provider = declaring_provider("relay", &["gpt-5.6-luna"]);

        // Exact id match, same rule the aggregate router uses.
        assert!(!is_undeclared_model_skip(
            true,
            true,
            &provider,
            "gpt-5.6-luna"
        ));
        // A near miss is not a match: the user has to declare what they send.
        assert!(is_undeclared_model_skip(
            true,
            true,
            &provider,
            "gpt-5.6-luna-1m"
        ));
        assert!(is_undeclared_model_skip(
            true,
            true,
            &provider,
            "gpt-5.6-astra"
        ));
    }

    /// A provider whose default model lives only in `[chat].model` must not be
    /// skipped: the gateway rewrites this request *to* that model, so it is a
    /// real target. `declared_models` counts only the root-level `model`, so
    /// without an explicit union the site would be filtered out by a request
    /// it was about to serve correctly.
    #[test]
    fn undeclared_model_skip_accepts_a_chat_section_default_model() {
        let mut provider = declaring_provider("legacy-editor", &["gpt-5.6-sol"]);
        provider.model_mapping.default_model = Some("qwen3-coder".to_string());

        // The request resolves to `qwen3-coder` (the provider's own default),
        // so this site is the one that should serve it.
        assert!(!is_undeclared_model_skip(
            true,
            true,
            &provider,
            "qwen3-coder"
        ));
    }

    /// An auto-review turn resolves its model from the provider's
    /// `autoReviewModelOverride` first (`resolve_upstream_model_id`), so a
    /// provider configured that way serves a model neither its declared
    /// catalog nor its default names. Skipping it would 503 a site that was
    /// explicitly set up to run auto-review.
    #[test]
    fn undeclared_model_skip_accepts_the_auto_review_override() {
        let mut provider = declaring_provider("review-site", &["gpt-5.6-luna"]);
        provider.model_mapping.default_model = Some("qwen3-coder".to_string());
        provider.model_mapping.auto_review_model = Some("gpt-5-auto".to_string());

        assert!(!is_undeclared_model_skip(
            true,
            true,
            &provider,
            "gpt-5-auto"
        ));
        // The union only widens: everything not named by any of the three
        // sources is still skipped.
        assert!(is_undeclared_model_skip(
            true,
            true,
            &provider,
            "gpt-5.6-astra"
        ));
    }

    #[test]
    fn forced_service_tier_fills_a_request_that_asked_for_standard() {
        let meta = service_tier_meta("gpt-5.6-sol", "priority");

        let body = apply_model_service_tier_override(
            br#"{"model":"gpt-5.6-sol","service_tier":"default"}"#.to_vec(),
            Some(&meta),
            "gpt-5.6-sol",
            AiProtocol::OpenAiResponses,
        );

        assert_eq!(
            serde_json::from_slice::<Value>(&body)
                .unwrap()
                .get("service_tier"),
            Some(&Value::String("priority".to_string()))
        );
    }

    #[test]
    fn forced_service_tier_fills_a_request_that_omitted_the_tier() {
        let meta = service_tier_meta("gpt-5.6-sol", "ultrafast");

        let body = apply_model_service_tier_override(
            br#"{"model":"gpt-5.6-sol","stream":true}"#.to_vec(),
            Some(&meta),
            "gpt-5.6-sol",
            AiProtocol::OpenAiChat,
        );

        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(
            value.get("service_tier"),
            Some(&Value::String("ultrafast".to_string()))
        );
        assert_eq!(value.get("stream"), Some(&Value::Bool(true)));
    }

    #[test]
    fn forced_service_tier_keeps_the_clis_own_premium_choice() {
        let meta = service_tier_meta("gpt-5.6-sol", "priority");

        let body = apply_model_service_tier_override(
            br#"{"model":"gpt-5.6-sol","service_tier":"ultrafast"}"#.to_vec(),
            Some(&meta),
            "gpt-5.6-sol",
            AiProtocol::OpenAiResponses,
        );

        assert_eq!(
            serde_json::from_slice::<Value>(&body)
                .unwrap()
                .get("service_tier"),
            Some(&Value::String("ultrafast".to_string()))
        );
    }

    #[test]
    fn forced_service_tier_skips_models_without_a_rule_and_non_openai_targets() {
        let meta = service_tier_meta("gpt-5.6-sol", "priority");
        let body = br#"{"model":"gpt-5.6-astra"}"#.to_vec();

        // A different model keeps its body byte for byte.
        assert_eq!(
            apply_model_service_tier_override(
                body.clone(),
                Some(&meta),
                "gpt-5.6-astra",
                AiProtocol::OpenAiResponses,
            ),
            body
        );
        // Anthropic / Gemini targets have no `service_tier` field to set.
        assert_eq!(
            apply_model_service_tier_override(
                br#"{"model":"gpt-5.6-sol"}"#.to_vec(),
                Some(&meta),
                "gpt-5.6-sol",
                AiProtocol::AnthropicMessages,
            ),
            br#"{"model":"gpt-5.6-sol"}"#.to_vec()
        );
    }

    #[test]
    fn forced_service_tier_matches_trim_case_insensitively_after_stripping_one_m() {
        let meta = service_tier_meta(" GPT-5.6-Sol[1M] ", "priority");

        assert_eq!(
            resolve_service_tier_override(Some(&meta), "gpt-5.6-SOL"),
            Some("priority")
        );
        assert_eq!(
            resolve_service_tier_override(Some(&meta), " gpt-5.6-sol[1M]"),
            Some("priority")
        );
        assert_eq!(resolve_service_tier_override(Some(&meta), ""), None);
        assert_eq!(resolve_service_tier_override(None, "gpt-5.6-sol"), None);
    }

    #[test]
    fn forced_service_tier_sends_the_canonical_wire_value_not_the_configured_spelling() {
        // OpenAI rejects a literal `fast` on the request side (Codex normalizes
        // it to `priority` itself), so a hand-written `fast` must not be
        // forwarded verbatim.
        let meta = service_tier_meta("gpt-5.6-sol", "FAST");

        let body = apply_model_service_tier_override(
            br#"{"model":"gpt-5.6-sol"}"#.to_vec(),
            Some(&meta),
            "gpt-5.6-sol",
            AiProtocol::OpenAiResponses,
        );

        assert_eq!(
            serde_json::from_slice::<Value>(&body)
                .unwrap()
                .get("service_tier"),
            Some(&Value::String("priority".to_string()))
        );
    }

    #[test]
    fn claude_single_exact_rewrite_rule_applies_before_passthrough() {
        let mut provider = claude_provider(UpstreamModelMapping::default());
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "claude-haiku-4-5".to_string(),
            to: "relay-haiku".to_string(),
        }];

        assert_eq!(
            resolve_model("claude-haiku-4-5", &provider, false),
            "relay-haiku"
        );
        // Unmatched models keep the single-mode passthrough.
        assert_eq!(
            resolve_model("claude-sonnet-4-6", &provider, false),
            "claude-sonnet-4-6"
        );
    }

    #[test]
    fn claude_failover_unmatched_rule_still_uses_family_mapping() {
        let mut provider = claude_provider(UpstreamModelMapping {
            haiku_model: Some("relay-haiku".to_string()),
            ..UpstreamModelMapping::default()
        });
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gpt-5-luna".to_string(),
            to: "gpt-5-mini".to_string(),
        }];

        assert_eq!(resolve_model("gpt-5-luna", &provider, true), "gpt-5-mini");
        assert_eq!(
            resolve_model("claude-haiku-4-5", &provider, true),
            "relay-haiku"
        );
    }

    #[test]
    fn gemini_exact_rewrite_rule_applies() {
        let mut provider = provider_for_cli(GatewayCliKey::Gemini);
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gemini-2.5-flash-lite".to_string(),
            to: "gemini-2.5-flash".to_string(),
        }];

        assert_eq!(
            resolve_model("gemini-2.5-flash-lite", &provider, false),
            "gemini-2.5-flash"
        );
    }

    #[test]
    fn grok_failover_uses_provider_default_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Grok);
        provider.model_mapping.default_model = Some("grok-3-mini".to_string());

        assert_eq!(resolve_model("grok-build", &provider, true), "grok-3-mini");
    }

    #[test]
    fn grok_single_mode_also_uses_provider_default_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Grok);
        provider.model_mapping.default_model = Some("grok-3-mini".to_string());

        // Grok CLI takeover hardcodes model=grok-build even in single mode.
        assert_eq!(resolve_model("grok-build", &provider, false), "grok-3-mini");
    }

    #[test]
    fn grok_provider_override_preserves_requested_model() {
        let mut provider = provider_for_cli(GatewayCliKey::Grok);
        provider.model_mapping.default_model = Some("grok-3-mini".to_string());

        assert_eq!(
            resolve_upstream_model_id(
                &debug_request(b"{}"),
                "user-pinned-model",
                &provider,
                false,
                false,
            ),
            "user-pinned-model"
        );
    }

    #[test]
    fn gemini_model_strips_encoded_one_m_marker_before_upstream() {
        let provider = provider_for_cli(GatewayCliKey::Gemini);

        assert_eq!(
            resolve_model("gemini-2.5-pro%5B1M%5D", &provider, true),
            "gemini-2.5-pro"
        );
    }

    #[test]
    fn claude_reasoning_request_uses_reasoning_model() {
        let provider = claude_provider(UpstreamModelMapping {
            reasoning_model: Some("provider-reasoning".to_string()),
            sonnet_model: Some("provider-sonnet".to_string()),
            ..UpstreamModelMapping::default()
        });
        let request =
            debug_request(br#"{"model":"claude-sonnet-4-6","thinking":{"type":"enabled"}}"#);

        assert_eq!(
            resolve_upstream_model_id(&request, "claude-sonnet-4-6", &provider, true, true),
            "provider-reasoning"
        );
    }

    #[test]
    fn upstream_body_rewrites_json_model_only() {
        let request = debug_request(br#"{"model":"claude-sonnet-4-6","messages":[]}"#);

        let body = build_upstream_body(
            &request,
            "claude-sonnet-4-6",
            "provider-sonnet",
            false,
            false,
            GatewayCliKey::Claude,
            AiProtocol::AnthropicMessages,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(
            value.get("model").and_then(Value::as_str),
            Some("provider-sonnet")
        );
        assert!(value.get("messages").is_some());
    }

    #[test]
    fn upstream_body_preserves_thinking_blocks_when_model_remapped_normally() {
        let request = debug_request(
            br#"{
                "model":"claude-sonnet-4-6",
                "thinking":{"type":"enabled","budget_tokens":1024},
                "messages":[
                    {
                        "role":"assistant",
                        "content":[
                            {"type":"thinking","thinking":"hidden","signature":"sig-a"},
                            {"type":"redacted_thinking","data":"hidden"},
                            {"type":"text","text":"visible","signature":"sig-b","meta":{"signature":"sig-c"}}
                        ]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "claude-sonnet-4-6",
            "deepseek-chat",
            false,
            false,
            GatewayCliKey::Claude,
            AiProtocol::AnthropicMessages,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let content = value
            .pointer("/messages/0/content")
            .and_then(Value::as_array)
            .unwrap();

        assert_eq!(
            value.get("model").and_then(Value::as_str),
            Some("deepseek-chat")
        );
        assert!(value.get("thinking").is_some());
        assert_eq!(content.len(), 3);
        assert_eq!(
            content[0].get("type").and_then(Value::as_str),
            Some("thinking")
        );
        assert_eq!(
            content[1].get("type").and_then(Value::as_str),
            Some("redacted_thinking")
        );
        assert_eq!(content[2].get("type").and_then(Value::as_str), Some("text"));
        assert!(content[0].get("signature").is_some());
        assert!(content[2].get("signature").is_some());
        assert_eq!(
            content[2]
                .pointer("/meta/signature")
                .and_then(Value::as_str),
            Some("sig-c")
        );
    }

    #[test]
    fn upstream_body_preserves_thinking_reasoning_when_protocol_converted_normally() {
        let request = debug_request(
            br#"{
                "model":"claude-sonnet-4-6",
                "thinking":{"type":"enabled","budget_tokens":1024},
                "messages":[
                    {
                        "role":"assistant",
                        "content":[
                            {"type":"thinking","thinking":"hidden","signature":"sig-a"},
                            {"type":"text","text":"visible","signature":"sig-b"}
                        ]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "claude-sonnet-4-6",
            "claude-sonnet-4-6",
            false,
            false,
            GatewayCliKey::Claude,
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::AnthropicMessages,
                AiProtocol::OpenAiChat,
            )),
            false,
        )
        .unwrap();
        let body_text = String::from_utf8(body.clone()).unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(
            value.get("model").and_then(Value::as_str),
            Some("claude-sonnet-4-6")
        );
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["messages"][0]["reasoning_content"], "hidden");
        assert!(body_text.contains("visible"));
        assert!(body_text.contains("hidden"));
        assert!(!body_text.contains("sig-a"));
    }

    #[test]
    fn outbound_adapter_drops_chat_to_responses_tool_controls_without_valid_tools() {
        let request = debug_request(
            br#"{
                "model":"gpt-5.1-codex-mini",
                "messages":[{"role":"user","content":"hi"}],
                "tools":[{"type":"function","function":{"description":"missing name"}}],
                "tool_choice":"auto",
                "parallel_tool_calls":true
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gpt-5.1-codex-mini",
            "gpt-5.1-codex-mini",
            false,
            false,
            GatewayCliKey::OpenCode,
            AiProtocol::OpenAiResponses,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiChat,
                AiProtocol::OpenAiResponses,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("tools").is_none());
        assert!(value.get("tool_choice").is_none());
        assert!(value.get("parallel_tool_calls").is_none());
    }

    #[test]
    fn responses_prompt_cache_key_falls_back_to_session_header() {
        let request = debug_request_with_headers(
            br#"{
                "model":"gpt-5.1-codex-mini",
                "messages":[{"role":"user","content":"hi"}]
            }"#,
            vec![("X-Session-Id", "shared-session-123")],
        );

        let body = build_upstream_body(
            &request,
            "gpt-5.1-codex-mini",
            "gpt-5.1-codex-mini",
            false,
            false,
            GatewayCliKey::Codex,
            AiProtocol::OpenAiResponses,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiChat,
                AiProtocol::OpenAiResponses,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["prompt_cache_key"], "shared-session-123");
    }

    #[test]
    fn chat_prompt_cache_key_strips_by_default_without_allowlist() {
        let request = debug_request_with_headers(
            br#"{
                "model":"gpt-4o",
                "messages":[{"role":"user","content":"hi"}],
                "prompt_cache_key":"explicit-cache-key"
            }"#,
            vec![("X-Session-Id", "shared-session-123")],
        );
        let body = build_upstream_body(
            &request,
            "gpt-4o",
            "gpt-4o",
            false,
            false,
            GatewayCliKey::Codex,
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(value.get("prompt_cache_key").is_none());
    }

    #[test]
    fn chat_prompt_cache_key_reinjects_explicit_for_allowlisted_provider() {
        let request = debug_request_with_headers(
            br#"{
                "model":"kimi-k2.5",
                "messages":[{"role":"user","content":"hi"}],
                "prompt_cache_key":"explicit-cache-key"
            }"#,
            vec![("X-Session-Id", "shared-session-123")],
        );
        let meta = ProviderGatewayMeta {
            provider_type: Some("kimi".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "kimi-k2.5",
            "kimi-k2.5",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiResponses),
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            Some(&meta),
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&prepared.body).unwrap();
        assert_eq!(value["prompt_cache_key"], "explicit-cache-key");
    }

    #[test]
    fn chat_prompt_cache_key_reinjects_session_when_allowlisted_and_no_explicit() {
        let request = debug_request_with_headers(
            br#"{
                "model":"gpt-4o",
                "messages":[{"role":"user","content":"hi"}]
            }"#,
            vec![("X-Session-Id", "shared-session-123")],
        );
        let meta = ProviderGatewayMeta {
            provider_type: Some("openai".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let prepared = build_upstream_body_for_provider(
            &request,
            "gpt-4o",
            "gpt-4o",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiResponses),
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            Some(&meta),
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&prepared.body).unwrap();
        assert_eq!(value["prompt_cache_key"], "shared-session-123");
    }

    fn protocol_error_debug_response(body: &[u8]) -> DebugHttpResponse {
        DebugHttpResponse {
            privacy: None,
            status_code: 200,
            status_text: "OK".to_string(),
            headers: vec![("Content-Type".to_string(), "application/json".to_string())],
            body: body.to_vec(),
            body_stream: None,
            response_body_bytes: body.len() as u64,
            token_usage: TokenUsage::default(),
            first_token_ms: None,
            is_streaming: false,
            cli_key: None,
            route_name: "test".to_string(),
            provider_id: None,
            provider_name: None,
            provider_type: None,
            cost_multiplier: None,
            pricing_model_source: None,
            requested_model: None,
            upstream_model_id: None,
            aux_task: None,
            aux_route_source: None,
            auxiliary: None,
            served_service_tier: None,
            compaction_mode: None,
            fast_cost_multiplier: None,
            ultrafast_cost_multiplier: None,
            upstream_request_body: None,
            upstream_request_headers: None,
            plugin_request_body: None,
            plugin_request_body_bytes: 0,
            plugin_request_body_truncated: false,
            middleware_state: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
            upstream_response_body_stream_snapshot: None,
            upstream_status_code: None,
            upstream_url: None,
            error_category: None,
            attempt_count: 1,
            provider_attempt_count: 1,
            provider_attempts: Vec::new(),
            failover: false,
            source_protocol: None,
            target_protocol: None,
            stream_outcome: GatewayStreamOutcome::NotStreaming,
            observations: Default::default(),
            note: String::new(),
        }
    }

    fn streaming_debug_response(body_stream: DebugBodyStream) -> DebugHttpResponse {
        let mut response = protocol_error_debug_response(&[]);
        response.headers = vec![(CONTENT_TYPE.to_string(), "text/event-stream".to_string())];
        response.is_streaming = true;
        response.body_stream = Some(body_stream);
        response
    }

    #[test]
    fn success_protocol_error_classifies_failed_envelope_as_upstream_bad_request() {
        let response = protocol_error_debug_response(
            br#"{"id":"resp_1","status":"failed","error":{"message":"boom"},"output":[]}"#,
        );
        assert_eq!(
            classify_success_protocol_error(&response),
            Some(GatewayFailureKind::UpstreamBadRequest)
        );
        assert_eq!(classify_empty_success_response(&response), None);
        assert!(gateway_body_reports_error(&response.body));
        assert!(!response_body_has_meaningful_content(&response.body));
    }

    #[test]
    fn success_protocol_error_classifies_top_level_error_object() {
        let response = protocol_error_debug_response(
            br#"{"error":{"message":"invalid","type":"invalid_request_error"}}"#,
        );
        assert_eq!(
            classify_success_protocol_error(&response),
            Some(GatewayFailureKind::UpstreamBadRequest)
        );
    }

    #[test]
    fn success_protocol_error_checks_original_body_after_response_conversion() {
        let mut response = protocol_error_debug_response(
            br#"{"id":"chat_1","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#,
        );
        response.upstream_response_body = Some(
            br#"{"id":"resp_failed","status":"failed","output":[],"error":{"message":"boom"}}"#
                .to_vec(),
        );
        response.upstream_response_body_bytes =
            response.upstream_response_body.as_ref().unwrap().len() as u64;

        assert_eq!(
            classify_success_protocol_error(&response),
            Some(GatewayFailureKind::UpstreamBadRequest)
        );
        assert_eq!(classify_empty_success_response(&response), None);
    }

    #[test]
    fn empty_converted_body_accepts_legal_cancelled_original_response() {
        for upstream_body in [
            br#"{"id":"resp_cancelled","status":"canceled","output":[]}"#.as_slice(),
            concat!(
                "event: response.created\n",
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_cancelled\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
                "event: response.cancelled\n",
                "data: {\"type\":\"response.cancelled\",\"response\":{\"id\":\"resp_cancelled\",\"status\":\"canceled\",\"output\":[]}}\n\n"
            )
            .as_bytes(),
        ] {
            let mut response = protocol_error_debug_response(b"{}");
            response.upstream_response_body = Some(upstream_body.to_vec());
            response.upstream_response_body_bytes = upstream_body.len() as u64;

            assert_eq!(classify_success_protocol_error(&response), None);
            assert_eq!(classify_empty_success_response(&response), None);
        }
    }

    #[test]
    fn empty_converted_body_rejects_control_only_original_sse() {
        let upstream_body = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_empty\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_empty\",\"status\":\"completed\",\"output\":[]}}\n\n"
        )
        .as_bytes();
        let mut response = protocol_error_debug_response(b"{}");
        response.upstream_response_body = Some(upstream_body.to_vec());
        response.upstream_response_body_bytes = upstream_body.len() as u64;

        assert_eq!(classify_success_protocol_error(&response), None);
        assert_eq!(
            classify_empty_success_response(&response),
            Some(GatewayFailureKind::EmptyResponse)
        );
    }

    #[test]
    fn gateway_body_reports_error_detects_multiline_sse_error_payload() {
        let body = concat!(
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\n",
            "data: \"response\":{\"status\":\"failed\",\n",
            "data: \"error\":{\"message\":\"boom\"}}}\n\n"
        );
        assert!(gateway_body_reports_error(body.as_bytes()));
    }

    #[test]
    fn gateway_body_reports_error_detects_delimiterless_multiline_sse_error_payload() {
        let body = concat!(
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\n",
            "data: \"response\":{\"status\":\"failed\",\n",
            "data: \"error\":{\"message\":\"boom\"}}}"
        );
        assert!(gateway_body_reports_error(body.as_bytes()));
    }

    #[test]
    fn extract_upstream_error_detail_unwraps_stringified_json_message() {
        // Real-world shape: the SSE `data:` payload carries an envelope whose
        // `error.message` is itself a stringified JSON object with the real reason.
        let body = concat!(
            "event: error\n",
            "data: {\"error\":{\"message\":\"{\\\"message\\\":\\\"Too many requests, please wait before trying again. You have sent too many requests. Wait before trying again.\\\"}\",\"type\":\"invalidrequesterror\"},\"type\":\"error\"}"
        );
        let (error_type, message) =
            extract_upstream_error_detail(body.as_bytes()).expect("envelope should be parsed");
        assert_eq!(error_type, "invalidrequesterror");
        assert!(
            message.contains("Too many requests"),
            "should surface the inner reason, got: {message}"
        );
    }

    #[test]
    fn extract_upstream_error_detail_plain_json_envelope() {
        let body = br#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error"}}"#;
        let (error_type, message) =
            extract_upstream_error_detail(body).expect("envelope should be parsed");
        assert_eq!(error_type, "rate_limit_error");
        assert_eq!(message, "rate limit exceeded");
    }

    #[test]
    fn extract_upstream_error_detail_multiline_sse_payload() {
        let body = b"event: error\ndata: {\"error\":{\"message\":\"boom\",\"type\":\"bad\"}}\n\n";
        let (error_type, message) =
            extract_upstream_error_detail(body).expect("envelope should be parsed");
        assert_eq!(error_type, "bad");
        assert_eq!(message, "boom");
    }

    #[test]
    fn extract_upstream_error_detail_envelope_without_type() {
        let body = br#"{"error":{"message":"something broke"}}"#;
        let (error_type, message) =
            extract_upstream_error_detail(body).expect("envelope should be parsed");
        assert!(error_type.is_empty(), "type should default to empty");
        assert_eq!(message, "something broke");
    }

    #[test]
    fn extract_upstream_error_detail_returns_none_when_no_envelope() {
        let body = br#"{"choices":[{"message":{"content":"hello"}}]}"#;
        assert_eq!(extract_upstream_error_detail(body), None);
    }

    #[test]
    fn extract_upstream_error_detail_returns_none_for_empty_body() {
        assert_eq!(extract_upstream_error_detail(b""), None);
    }

    #[test]
    fn extract_upstream_error_detail_surfaces_late_envelope_after_normal_chunk() {
        // The probe may accumulate more than one SSE block before deciding; a normal
        // chunk preceding the error block must not mask the failure envelope.
        let body = concat!(
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"hi\"}}\n\n",
            "event: error\n",
            "data: {\"error\":{\"message\":\"rate limited\",\"type\":\"rate_limit_error\"}}\n\n"
        );
        let (error_type, message) =
            extract_upstream_error_detail(body.as_bytes()).expect("late envelope should be found");
        assert_eq!(error_type, "rate_limit_error");
        assert_eq!(message, "rate limited");
    }

    #[test]
    fn extract_upstream_error_detail_returns_none_when_only_normal_content() {
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n";
        assert_eq!(extract_upstream_error_detail(body.as_bytes()), None);
    }

    #[test]
    fn incomplete_and_cancelled_terminal_responses_are_not_provider_failures() {
        for body in [
            br#"{"id":"resp_incomplete","status":"incomplete","output":[{"type":"message","content":[{"type":"output_text","text":"partial"}]}]}"#.as_slice(),
            br#"{"id":"resp_cancelled","status":"canceled","output":[]}"#.as_slice(),
        ] {
            let response = protocol_error_debug_response(body);
            assert_eq!(classify_success_protocol_error(&response), None);
            assert_eq!(classify_empty_success_response(&response), None);
            assert!(!gateway_body_reports_error(body));
            assert!(response_body_has_meaningful_content(body));
        }
    }

    #[test]
    fn gemini_blocked_prompt_feedback_is_meaningful_with_empty_candidates() {
        let body = br#"{"promptFeedback":{"blockReason":"SAFETY","blockReasonMessage":"blocked by safety filters"},"candidates":[]}"#;
        let response = protocol_error_debug_response(body);

        assert_eq!(classify_success_protocol_error(&response), None);
        assert_eq!(classify_empty_success_response(&response), None);
        assert!(response_body_has_meaningful_content(body));
    }

    #[tokio::test]
    async fn streaming_first_chunk_validation_fails_closed_on_response_failed_envelope() {
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![Ok(concat!(
            "event: response.failed\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_failed\",\"status\":\"failed\",\"error\":{\"message\":\"boom\"},\"output\":[]}}\n\n"
        )
        .as_bytes()
        .to_vec())]));
        let mut response = protocol_error_debug_response(b"");
        response.is_streaming = true;
        response.headers = vec![("Content-Type".to_string(), "text/event-stream".to_string())];
        response.body_stream = Some(stream);

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("response.failed first chunk must fail-closed");
        assert_eq!(error.kind, GatewayFailureKind::UpstreamBadRequest);
        assert!(response.body_stream.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_accepts_gemini_blocked_prompt_feedback() {
        let sse = concat!(
            "data: {\"promptFeedback\":{\"blockReason\":\"SAFETY\",",
            "\"blockReasonMessage\":\"blocked by safety filters\"},\"candidates\":[]}\n\n"
        );
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let mut response = protocol_error_debug_response(b"");
        response.is_streaming = true;
        response.headers = vec![("Content-Type".to_string(), "text/event-stream".to_string())];
        response.body_stream = Some(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("Gemini blocked prompt feedback is meaningful SSE content");
        assert!(response.body_stream.is_some());
    }

    #[tokio::test]
    async fn streaming_first_chunk_accepts_partial_output_with_incomplete_terminal_event() {
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![Ok(concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\",\"item_id\":\"msg_1\",\"output_index\":0}\n\n",
            "event: response.incomplete\n",
            "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_incomplete\",\"status\":\"incomplete\",\"output\":[]}}\n\n"
        )
        .as_bytes()
        .to_vec())]));
        let mut response = protocol_error_debug_response(b"");
        response.is_streaming = true;
        response.headers = vec![("Content-Type".to_string(), "text/event-stream".to_string())];
        response.body_stream = Some(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("incomplete is a valid terminal response");
        assert!(response.body_stream.is_some());
    }

    #[test]
    fn pipeline_outbound_response_reverse_hook_is_wired_for_json_bodies() {
        // Stock middleware no-op: body must round-trip after reverse response hooks.
        let original = br#"{"id":"resp_1","output":[],"status":"completed"}"#.to_vec();
        let pipeline = build_provider_pipeline(None, None, AiProtocol::OpenAiResponses, true);
        let pipeline_context = build_pipeline_context(None, AiProtocol::OpenAiResponses);
        let rewritten = apply_provider_pipeline_outbound_response(
            original.clone(),
            &pipeline,
            &pipeline_context,
            None,
        )
        .expect("outbound response pipeline");
        let before = serde_json::from_slice::<Value>(&original).unwrap();
        let after = serde_json::from_slice::<Value>(&rewritten).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn pipeline_outbound_response_passes_through_non_json() {
        let body = b"not-json-body".to_vec();
        let pipeline = build_provider_pipeline(None, None, AiProtocol::OpenAiChat, true);
        let pipeline_context = build_pipeline_context(None, AiProtocol::OpenAiChat);
        let out = apply_provider_pipeline_outbound_response(
            body.clone(),
            &pipeline,
            &pipeline_context,
            None,
        )
        .unwrap();
        assert_eq!(out, body);
    }

    #[test]
    fn chatgpt_account_id_parses_nested_openai_auth_claim() {
        use base64::Engine;
        let header = base64::engine::general_purpose::STANDARD
            .encode(br#"{"alg":"none"}"#)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_");
        let payload = base64::engine::general_purpose::STANDARD
            .encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct_from_jwt"}}"#)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_");
        let token = format!("{header}.{payload}.sig");
        assert_eq!(
            chatgpt_account_id_from_bearer_token(&token).as_deref(),
            Some("acct_from_jwt")
        );
        assert_eq!(
            chatgpt_account_id_from_bearer_token(&format!("Bearer {token}")).as_deref(),
            Some("acct_from_jwt")
        );
    }

    #[test]
    fn codex_official_headers_derive_account_id_from_jwt_when_missing() {
        use base64::Engine;
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.meta.provider_type = Some("chatgpt-codex".to_string());
        let header = base64::engine::general_purpose::STANDARD
            .encode(br#"{"alg":"none"}"#)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_");
        let payload = base64::engine::general_purpose::STANDARD
            .encode(br#"{"chatgpt_account_id":"acct_derived"}"#)
            .trim_end_matches('=')
            .replace('+', "-")
            .replace('/', "_");
        provider.api_key = format!("{header}.{payload}.sig");
        let request = debug_request(b"{}");
        let headers = build_upstream_headers(&request, &provider, None).unwrap();
        assert_eq!(
            headers
                .get("chatgpt-account-id")
                .and_then(|value| value.to_str().ok()),
            Some("acct_derived")
        );
    }

    #[test]
    fn responses_prompt_cache_key_keeps_explicit_request_value() {
        let request = debug_request_with_headers(
            br#"{
                "model":"gpt-5.1-codex-mini",
                "messages":[{"role":"user","content":"hi"}],
                "prompt_cache_key":"explicit-cache-key"
            }"#,
            vec![("X-Session-Id", "shared-session-123")],
        );

        let body = build_upstream_body(
            &request,
            "gpt-5.1-codex-mini",
            "gpt-5.1-codex-mini",
            false,
            false,
            GatewayCliKey::Codex,
            AiProtocol::OpenAiResponses,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiChat,
                AiProtocol::OpenAiResponses,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["prompt_cache_key"], "explicit-cache-key");
    }

    #[test]
    fn outbound_adapter_drops_responses_to_chat_tool_controls_without_valid_tools() {
        let request = debug_request(
            br#"{
                "model":"gpt-5.1-codex-mini",
                "input":"hi",
                "tools":[{"type":"function","description":"missing name"}],
                "tool_choice":"auto",
                "parallel_tool_calls":true
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gpt-5.1-codex-mini",
            "gpt-5.1-codex-mini",
            false,
            false,
            GatewayCliKey::Codex,
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("tools").is_none());
        assert!(value.get("tool_choice").is_none());
        assert!(value.get("parallel_tool_calls").is_none());
    }

    #[test]
    fn outbound_adapter_sanitizes_converted_responses_body_for_chat_provider_compat() {
        let body = br#"{
            "model":"kimi-k2.7-code",
            "messages":[
                {
                    "role":"system",
                    "content":[
                        {"type":"text","text":"You are Codex."},
                        {"type":"text","text":"Use tools carefully."}
                    ]
                },
                {"role":"user","content":"hi"},
                {
                    "role":"assistant",
                    "content":null,
                    "tool_calls":[
                        {
                            "id":"call_custom",
                            "type":"responses_custom_tool",
                            "function":{"name":""},
                            "response_custom_tool_call":{
                                "call_id":"call_custom",
                                "name":"apply_patch",
                                "input":"*** Begin Patch"
                            }
                        },
                        {
                            "id":"call_fn",
                            "type":"function",
                            "function":{"name":"exec_command","arguments":""}
                        }
                    ]
                },
                {
                    "role":"tool",
                    "tool_call_id":"call_custom",
                    "content":"patched"
                }
            ],
            "verbosity":"high",
            "reasoning_effort":"high",
            "prompt_cache_key":"cache-key",
            "stream":true,
            "stream_options":{"include_usage":true},
            "tools":[
                {
                    "type":"function",
                    "function":{"name":"exec_command","parameters":{}}
                },
                {
                    "type":"responses_custom_tool",
                    "function":{"name":"apply_patch"},
                    "response_custom_tool":{"name":"apply_patch"}
                }
            ],
            "tool_choice":"auto",
            "parallel_tool_calls":true
        }"#;

        let body = apply_outbound_adapter_compat(
            body.to_vec(),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("verbosity").is_none());
        assert!(value.get("reasoning_effort").is_none());
        assert!(value.get("prompt_cache_key").is_none());
        assert_eq!(
            value["messages"][0]["content"],
            "You are Codex.\n\nUse tools carefully."
        );
        assert_eq!(value["tools"].as_array().unwrap().len(), 1);
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(
            value["messages"][2]["tool_calls"].as_array().unwrap().len(),
            1
        );
        assert_eq!(value["messages"][2]["tool_calls"][0]["type"], "function");
        assert_eq!(
            value["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{}"
        );
        assert_eq!(value["messages"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn outbound_adapter_drops_empty_assistant_after_custom_tool_filtering() {
        let body = br#"{
            "model":"kimi-k2.7-code",
            "messages":[
                {"role":"user","content":"apply this patch"},
                {
                    "role":"assistant",
                    "content":null,
                    "tool_calls":[
                        {
                            "id":"call_custom",
                            "type":"responses_custom_tool",
                            "function":{"name":""},
                            "response_custom_tool_call":{
                                "call_id":"call_custom",
                                "name":"apply_patch",
                                "input":"*** Begin Patch"
                            }
                        }
                    ]
                },
                {
                    "role":"tool",
                    "tool_call_id":"call_custom",
                    "content":"patched"
                }
            ],
            "tools":[
                {
                    "type":"responses_custom_tool",
                    "function":{"name":"apply_patch"},
                    "response_custom_tool":{"name":"apply_patch"}
                }
            ],
            "tool_choice":"auto",
            "parallel_tool_calls":true
        }"#;

        let body = apply_outbound_adapter_compat(
            body.to_vec(),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("tools").is_none());
        assert!(value.get("tool_choice").is_none());
        assert!(value.get("parallel_tool_calls").is_none());
        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
    }

    #[test]
    fn outbound_adapter_preserves_visible_assistant_after_custom_tool_filtering() {
        let body = br#"{
            "model":"kimi-k2.7-code",
            "messages":[
                {"role":"user","content":"apply this patch"},
                {
                    "role":"assistant",
                    "content":"I'll update that.",
                    "tool_calls":[
                        {
                            "id":"call_custom",
                            "type":"responses_custom_tool",
                            "function":{"name":""},
                            "response_custom_tool_call":{
                                "call_id":"call_custom",
                                "name":"apply_patch",
                                "input":"*** Begin Patch"
                            }
                        }
                    ]
                },
                {
                    "role":"tool",
                    "tool_call_id":"call_custom",
                    "content":"patched"
                }
            ]
        }"#;

        let body = apply_outbound_adapter_compat(
            body.to_vec(),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["content"], "I'll update that.");
        assert!(messages[1].get("tool_calls").is_none());
    }

    #[test]
    fn outbound_adapter_preserves_reasoning_assistant_after_custom_tool_filtering() {
        let body = br#"{
            "model":"kimi-k2.7-code",
            "messages":[
                {"role":"user","content":"think and patch"},
                {
                    "role":"assistant",
                    "content":null,
                    "reasoning":"Need to edit one file.",
                    "tool_calls":[
                        {
                            "id":"call_custom",
                            "type":"responses_custom_tool",
                            "function":{"name":""},
                            "response_custom_tool_call":{
                                "call_id":"call_custom",
                                "name":"apply_patch",
                                "input":"*** Begin Patch"
                            }
                        }
                    ]
                },
                {
                    "role":"tool",
                    "tool_call_id":"call_custom",
                    "content":"patched"
                }
            ]
        }"#;

        let body = apply_outbound_adapter_compat(
            body.to_vec(),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["role"], "assistant");
        assert_eq!(messages[1]["reasoning_content"], "Need to edit one file.");
        assert!(messages[1].get("reasoning").is_none());
        assert!(messages[1].get("tool_calls").is_none());
    }

    fn late_reminder_chat_body() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "model": "deepseek-v4.1-flash",
            "messages": [
                {"role": "system", "content": "You are Claude Code."},
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there!"},
                {
                    "role": "system",
                    "content": "<total_tokens>14963538 tokens left</total_tokens>"
                },
                {"role": "user", "content": "Continue"}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn outbound_adapter_keeps_claude_code_reminder_in_place_for_anthropic_source() {
        let body = apply_outbound_adapter_compat(
            late_reminder_chat_body(),
            Some(ConversionRoute::new(
                AiProtocol::AnthropicMessages,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();

        // Anthropic (Claude Code) sources keep the reminder at its index with the
        // role downgraded, so the prompt prefix stays stable across turns.
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "You are Claude Code.");
        assert_eq!(messages[3]["role"], "user");
        assert_eq!(
            messages[3]["content"],
            "<total_tokens>14963538 tokens left</total_tokens>"
        );
    }

    #[test]
    fn outbound_adapter_merges_late_system_message_for_non_anthropic_sources() {
        // Direct Chat bodies (and every non-Anthropic source) keep the historical
        // merge: one leading system, no mid-conversation system role.
        for route in [
            None,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
        ] {
            let body = apply_outbound_adapter_compat(
                late_reminder_chat_body(),
                route,
                AiProtocol::OpenAiChat,
            )
            .unwrap();
            let value = serde_json::from_slice::<Value>(&body).unwrap();
            let messages = value["messages"].as_array().unwrap();

            assert_eq!(messages.len(), 4);
            assert_eq!(messages[0]["role"], "system");
            assert_eq!(
                messages[0]["content"],
                "You are Claude Code.\n\n<total_tokens>14963538 tokens left</total_tokens>"
            );
            assert!(messages
                .iter()
                .all(|message| message["role"].as_str() != Some("system")
                    || message["content"].as_str() == messages[0]["content"].as_str()));
        }
    }

    #[test]
    fn outbound_adapter_normalizes_direct_chat_body_for_provider_compat() {
        let body = include_bytes!(
            "../transformer/fixtures/live_provider/openai_chat/codex-chat-identity-developer-empty-tool-arguments.request.json"
        );

        let body =
            apply_outbound_adapter_compat(body.to_vec(), None, AiProtocol::OpenAiChat).unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("verbosity").is_none());
        assert!(value.get("reasoning_effort").is_none());
        assert!(value.get("prompt_cache_key").is_none());
        assert_eq!(value["tools"].as_array().unwrap().len(), 1);
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(value["tool_choice"], "auto");
        assert_eq!(value["parallel_tool_calls"], true);

        let messages = value["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(
            messages[0]["content"],
            "You are Codex, a coding agent. Follow the user's instructions and use tools carefully.\n\nFollow project instructions and use tools carefully."
        );
        assert!(messages
            .iter()
            .all(|message| message.get("role").and_then(Value::as_str) != Some("developer")));
        assert_eq!(messages[2]["tool_calls"][0]["function"]["arguments"], "{}");
        assert_eq!(messages[2]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(messages.len(), 3);
    }

    #[test]
    fn outbound_adapter_strips_google_thought_signature_from_openai_chat_tool_calls() {
        let body = br#"{
            "model":"gpt-4o",
            "messages":[
                {"role":"user","content":"use tools"},
                {
                    "role":"assistant",
                    "content":null,
                    "tool_calls":[
                        {
                            "id":"call_empty_google",
                            "type":"function",
                            "function":{"name":"keep","arguments":"{}"},
                            "extra_content":{"google":{}}
                        },
                        {
                            "id":"call_extra_content",
                            "type":"function",
                            "function":{"name":"strip_extra","arguments":"{}"},
                            "extra_content":{"google":{"thought_signature":"sig-extra"}}
                        },
                        {
                            "id":"call_extra_fields",
                            "type":"function",
                            "function":{"name":"strip_fields","arguments":"{}"},
                            "extra_fields":{"extra_content":{"google":{"thought_signature":"sig-fields"}}}
                        },
                        {
                            "id":"call_direct",
                            "type":"function",
                            "function":{"name":"strip_direct","arguments":"{}"},
                            "google":{"thought_signature":"sig-direct"},
                            "thought_signature":"sig-top"
                        }
                    ]
                }
            ]
        }"#;

        let body =
            apply_outbound_adapter_compat(body.to_vec(), None, AiProtocol::OpenAiChat).unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let tool_calls = value["messages"][1]["tool_calls"].as_array().unwrap();

        assert!(tool_calls[0].get("extra_content").is_some());
        assert!(tool_calls[1].get("extra_content").is_none());
        assert!(tool_calls[2].get("extra_fields").is_none());
        assert!(tool_calls[3].get("google").is_none());
        assert!(tool_calls[3].get("thought_signature").is_none());
    }

    #[test]
    fn outbound_adapter_preserves_function_tools_and_named_tool_choice() {
        let body = br#"{
            "model":"kimi-k2.7-code",
            "messages":[{"role":"user","content":"hi"}],
            "tools":[
                {
                    "type":"function",
                    "function":{"name":"lookup","parameters":{"type":"object"}},
                    "response_custom_tool":{"name":"should_not_leak"}
                }
            ],
            "tool_choice":{"type":"function","function":{"name":"lookup"}},
            "parallel_tool_calls":true
        }"#;

        let body = apply_outbound_adapter_compat(
            body.to_vec(),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::OpenAiChat,
            )),
            AiProtocol::OpenAiChat,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["tools"].as_array().unwrap().len(), 1);
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(value["tools"][0]["function"]["name"], "lookup");
        assert!(value["tools"][0].get("response_custom_tool").is_none());
        assert_eq!(value["tool_choice"]["function"]["name"], "lookup");
        assert_eq!(value["parallel_tool_calls"], true);
    }

    #[test]
    fn outbound_adapter_removes_anthropic_thinking_when_tool_choice_forces_tool_use() {
        let body = br#"{
            "model":"claude-sonnet-4-5",
            "max_tokens":8192,
            "messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}],
            "thinking":{"type":"enabled","budget_tokens":30000},
            "tools":[{"name":"lookup","input_schema":{"type":"object"}}],
            "tool_choice":{"type":"any"}
        }"#;

        let body = apply_outbound_adapter_compat(
            body.to_vec(),
            Some(ConversionRoute::new(
                AiProtocol::OpenAiChat,
                AiProtocol::AnthropicMessages,
            )),
            AiProtocol::AnthropicMessages,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("thinking").is_none());
        assert_eq!(value["tool_choice"]["type"], "any");
    }

    #[test]
    fn outbound_adapter_drops_chat_to_anthropic_tool_choice_without_valid_tools() {
        let request = debug_request(
            br#"{
                "model":"gpt-5.1-codex-mini",
                "messages":[{"role":"user","content":"hi"}],
                "tools":[{"type":"function","function":{"description":"missing name"}}],
                "tool_choice":"required"
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gpt-5.1-codex-mini",
            "claude-sonnet-4-6",
            false,
            false,
            GatewayCliKey::OpenCode,
            AiProtocol::AnthropicMessages,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiChat,
                AiProtocol::AnthropicMessages,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("tools").is_none());
        assert!(value.get("tool_choice").is_none());
    }

    #[test]
    fn codex_history_enriches_responses_follow_up_for_anthropic_target() {
        let context = GatewayRuntimeContext::new(
            crate::coding::proxy_gateway::types::ProxyGatewaySettings::default(),
            None,
            None,
        );
        context.side_stores.record_codex_response(&json!({
            "id": "resp_1",
            "output": [{
                "type": "function_call",
                "call_id": "call_1",
                "name": "read_file",
                "arguments": "{\"path\":\"README.md\"}",
                "status": "completed"
            }]
        }));
        let request = debug_request(
            br#"{
                "model":"gpt-5-codex",
                "previous_response_id":"resp_1",
                "input":[{
                    "type":"function_call_output",
                    "call_id":"call_1",
                    "output":"ok"
                }]
            }"#,
        );

        let prepared = build_upstream_body_for_provider(
            &request,
            "gpt-5-codex",
            "claude-sonnet-4-6",
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiResponses),
            AiProtocol::AnthropicMessages,
            Some(responses_to_anthropic_route()),
            None,
            Some(&context),
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&prepared.body).unwrap();

        assert_eq!(value["messages"][0]["role"], "assistant");
        assert_eq!(value["messages"][0]["content"][0]["type"], "tool_use");
        assert_eq!(value["messages"][0]["content"][0]["id"], "call_1");
        assert_eq!(value["messages"][0]["content"][0]["name"], "read_file");
        assert_eq!(
            value["messages"][0]["content"][0]["input"]["path"],
            "README.md"
        );
        assert_eq!(value["messages"][1]["role"], "user");
        assert_eq!(value["messages"][1]["content"][0]["type"], "tool_result");
        assert_eq!(value["messages"][1]["content"][0]["tool_use_id"], "call_1");
        assert_eq!(value["messages"][1]["content"][0]["content"], "ok");
    }

    #[test]
    fn outbound_adapter_preserves_gemini_derived_tool_choice_without_tools() {
        let request = debug_request(
            br#"{
                "contents":[{"role":"user","parts":[{"text":"hi"}]}],
                "toolConfig":{"functionCallingConfig":{"mode":"AUTO"}}
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gemini-2.5-flash",
            "gpt-5.1-codex-mini",
            false,
            false,
            GatewayCliKey::Gemini,
            AiProtocol::OpenAiChat,
            Some(ConversionRoute::new(
                AiProtocol::GeminiNative,
                AiProtocol::OpenAiChat,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("tools").is_none());
        assert_eq!(value["tool_choice"], "auto");
    }

    #[test]
    fn outbound_adapter_strips_gemini_function_ids_for_vertex() {
        let body = br#"{
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        {
                            "functionCall": {
                                "id": "call_weather",
                                "name": "get_weather",
                                "args": {"location": "Tokyo"}
                            }
                        }
                    ]
                },
                {
                    "role": "user",
                    "parts": [
                        {
                            "functionResponse": {
                                "id": "call_weather",
                                "name": "get_weather",
                                "response": {"ok": true}
                            }
                        }
                    ]
                }
            ]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::GeminiNative,
            "google-vertex",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value["contents"][0]["parts"][0]["functionCall"]
            .get("id")
            .is_none());
        assert_eq!(
            value["contents"][0]["parts"][0]["functionCall"]["name"],
            "get_weather"
        );
        assert!(value["contents"][1]["parts"][0]["functionResponse"]
            .get("id")
            .is_none());
        assert_eq!(
            value["contents"][1]["parts"][0]["functionResponse"]["response"]["ok"],
            true
        );
    }

    #[test]
    fn outbound_adapter_orders_vertex_parallel_results_before_removing_ids() {
        let body = json!({"contents": [
            {"role": "model", "parts": [
                {"functionCall": {"id": "tool_a", "name": "read_file", "args": {"path": "first.txt"}}},
                {"functionCall": {"id": "tool_b", "name": "read_file", "args": {"path": "second.txt"}}}
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"id": "tool_b", "name": "read_file", "response": {"result": "second result"}}},
                {"functionResponse": {"id": "tool_a", "name": "read_file", "response": {"result": "first result"}}}
            ]}
        ]});
        for provider_type in ["google-vertex", "gemini-vertex", "gemini"] {
            let bytes = apply_outbound_adapter_compat_for_provider_type(
                serde_json::to_vec(&body).unwrap(),
                None,
                AiProtocol::GeminiNative,
                provider_type,
            )
            .unwrap();
            let converted: Value = serde_json::from_slice(&bytes).unwrap();
            let parts = converted["contents"][1]["parts"].as_array().unwrap();
            if provider_type == "gemini" {
                assert_eq!(parts[0]["functionResponse"]["id"], "tool_b");
                assert_eq!(
                    parts[0]["functionResponse"]["response"]["result"],
                    "second result"
                );
            } else {
                assert!(parts[0]["functionResponse"].get("id").is_none());
                assert!(parts[1]["functionResponse"].get("id").is_none());
                assert_eq!(
                    parts[0]["functionResponse"]["response"]["result"],
                    "first result"
                );
                assert_eq!(
                    parts[1]["functionResponse"]["response"]["result"],
                    "second result"
                );
            }
        }
    }

    #[test]
    fn outbound_adapter_keeps_vertex_media_attached_when_reordering_results() {
        let body = json!({"contents": [
            {"role": "model", "parts": [
                {"functionCall": {"id": "tool_a", "name": "read_file", "args": {}}},
                {"functionCall": {"id": "tool_b", "name": "read_file", "args": {}}}
            ]},
            {"role": "user", "parts": [
                {"functionResponse": {"id": "tool_b", "name": "read_file", "response": {"result": "b"}}},
                {"text": "media b"}, {"inlineData": {"mimeType": "image/png", "data": "IMAGE_B"}},
                {"functionResponse": {"id": "tool_a", "name": "read_file", "response": {"result": "a"}}},
                {"text": "media a"}, {"inlineData": {"mimeType": "image/png", "data": "IMAGE_A"}}
            ]}
        ]});
        let bytes = apply_outbound_adapter_compat_for_provider_type(
            serde_json::to_vec(&body).unwrap(),
            None,
            AiProtocol::GeminiNative,
            "google-vertex",
        )
        .unwrap();
        let converted: Value = serde_json::from_slice(&bytes).unwrap();
        let parts = converted["contents"][1]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 6);
        assert_eq!(parts[0]["functionResponse"]["response"]["result"], "a");
        assert_eq!(parts[1]["text"], "media a");
        assert_eq!(parts[2]["inlineData"]["data"], "IMAGE_A");
        assert_eq!(parts[3]["functionResponse"]["response"]["result"], "b");
        assert_eq!(parts[4]["text"], "media b");
        assert_eq!(parts[5]["inlineData"]["data"], "IMAGE_B");
    }

    #[test]
    fn outbound_adapter_orders_vertex_mixed_native_and_idless_results() {
        for result_order in [[0, 1, 2], [2, 0, 1]] {
            let calls = (0..3)
                .map(|index| {
                    let mut call = json!({"name": "read_file", "args": {"file": index}});
                    if index > 0 {
                        call["id"] = json!(format!("call_{index}"));
                    }
                    json!({"functionCall": call})
                })
                .collect::<Vec<_>>();
            let results = result_order
                .into_iter()
                .map(|index| {
                    let mut result = json!({"name": "read_file", "response": {"file": index}});
                    if index > 0 {
                        result["id"] = json!(format!("call_{index}"));
                    }
                    json!({"functionResponse": result})
                })
                .collect::<Vec<_>>();
            let body = json!({"contents": [
                {"role": "model", "parts": calls}, {"role": "user", "parts": results}
            ]});
            let bytes = apply_outbound_adapter_compat_for_provider_type(
                serde_json::to_vec(&body).unwrap(),
                None,
                AiProtocol::GeminiNative,
                "google-vertex",
            )
            .unwrap();
            let converted: Value = serde_json::from_slice(&bytes).unwrap();
            for index in 0..3 {
                let result = &converted["contents"][1]["parts"][index]["functionResponse"];
                assert_eq!(result["response"]["file"], index, "{converted}");
                assert!(result.get("id").is_none());
            }
        }
    }

    #[test]
    fn outbound_adapter_filters_private_fields_on_direct_json_body() {
        let request = debug_request(
            br#"{
                "model":"gpt-5.1-codex-mini",
                "_internal":"drop",
                "messages":[
                    {
                        "role":"user",
                        "content":"hi",
                        "_debug":"drop"
                    }
                ],
                "tools":[
                    {
                        "type":"function",
                        "function":{
                            "name":"lookup",
                            "_internal":"drop",
                            "parameters":{
                                "type":"object",
                                "_debug":"drop",
                                "properties":{
                                    "_id":{
                                        "type":"string",
                                        "_internal_note":"drop",
                                        "properties":{
                                            "_nested":{"type":"string"}
                                        }
                                    }
                                },
                                "$defs":{
                                    "_shared":{
                                        "type":"object",
                                        "_internal_note":"drop"
                                    }
                                }
                            }
                        }
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gpt-5.1-codex-mini",
            "gpt-5.1-codex-mini",
            false,
            false,
            GatewayCliKey::OpenCode,
            AiProtocol::OpenAiChat,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("_internal").is_none());
        assert!(value.pointer("/messages/0/_debug").is_none());
        assert!(value.pointer("/tools/0/function/_internal").is_none());
        assert!(value
            .pointer("/tools/0/function/parameters/_debug")
            .is_none());
        assert!(value
            .pointer("/tools/0/function/parameters/properties/_id")
            .is_some());
        assert!(value
            .pointer("/tools/0/function/parameters/properties/_id/_internal_note")
            .is_none());
        assert!(value
            .pointer("/tools/0/function/parameters/properties/_id/properties/_nested")
            .is_some());
        assert!(value
            .pointer("/tools/0/function/parameters/$defs/_shared")
            .is_some());
        assert!(value
            .pointer("/tools/0/function/parameters/$defs/_shared/_internal_note")
            .is_none());
    }

    #[test]
    fn provider_body_compat_detects_canonical_provider_type_aliases() {
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some(" DeepSeek "), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::DeepSeek)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("model_scope"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::ModelScope)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("glm"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::Zai)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("x-ai"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::Xai)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("aliyun"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::Bailian)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("xiaomi_mimo"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::Mimo)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("open_router"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::OpenRouter)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("google-vertex"), AiProtocol::GeminiNative),
            Some(ProviderBodyCompat::GeminiVertex)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(
                Some("openai_codex"),
                AiProtocol::OpenAiResponses
            ),
            Some(ProviderBodyCompat::CodexOfficial)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("github_copilot"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::Copilot)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("ollama"), AiProtocol::OpenAiChat),
            Some(ProviderBodyCompat::Ollama)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_meta(
                Some(&ProviderGatewayMeta {
                    api_format: Some("ollama/chat".to_string()),
                    ..ProviderGatewayMeta::default()
                }),
                AiProtocol::OpenAiChat
            ),
            Some(ProviderBodyCompat::Ollama)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("vertex"), AiProtocol::AnthropicMessages),
            Some(ProviderBodyCompat::AnthropicVertex)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("bedrock"), AiProtocol::AnthropicMessages),
            Some(ProviderBodyCompat::AnthropicBedrock)
        );
        assert_eq!(
            ProviderBodyCompat::from_provider_type(Some("custom"), AiProtocol::OpenAiChat),
            None
        );
    }

    #[test]
    fn provider_compat_moonshot_rewrites_schema_and_backfills_tool_reasoning() {
        let body = br#"{
            "model":"moonshot-v1-128k",
            "response_format":{"type":"json_schema","json_schema":{"name":"answer","schema":{"type":"object"}}},
            "messages":[
                {"role":"user","content":"look up"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}
            ]
        }"#;

        let converted = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "moonshot",
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["response_format"]["type"], "json_object");
        assert!(value["response_format"].get("json_schema").is_none());
        assert_eq!(value["messages"][1]["reasoning_content"], "tool call");
    }

    #[test]
    fn provider_compat_siliconflow_uses_enable_thinking_without_reasoning_effort() {
        let body = br#"{
            "model":"Qwen/Qwen3-32B",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let converted = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "siliconflow",
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["enable_thinking"], true);
        assert!(value.get("reasoning_effort").is_none());
        assert!(value.get("thinking").is_none());
    }

    #[test]
    fn provider_compat_stepfun_uses_per_model_effort_tiers() {
        // StepFun tiers (cc-switch 3f75bbdf): step-3.5-flash-2603 supports
        // low/high, so a medium request collapses to high; step-3.7-flash
        // supports low/medium/high and must pass the effort through verbatim
        // (collapsing medium into high would create a tier with no wire
        // difference); the suffix-less step-3.5-flash exposes no effort at all.
        for (model, requested, expected_effort) in [
            ("step-3.5-2603", "medium", Some("high")),
            ("step-3.5-2603", "low", Some("low")),
            ("step-3.7-flash", "medium", Some("medium")),
            ("step-3.7-flash", "low", Some("low")),
            ("step-3.5", "medium", None),
        ] {
            let body = format!(
                r#"{{"model":"{model}","reasoning_effort":"{requested}","messages":[{{"role":"user","content":"hi"}}]}}"#
            );
            let converted = apply_outbound_adapter_compat_for_provider_type(
                body.into_bytes(),
                None,
                AiProtocol::OpenAiChat,
                "stepfun",
            )
            .unwrap();
            let value: Value = serde_json::from_slice(&converted).unwrap();

            assert_eq!(
                value.get("reasoning_effort").and_then(Value::as_str),
                expected_effort,
                "model {model} with requested effort {requested}"
            );
            assert!(value.get("thinking").is_none());
            assert!(value.get("enable_thinking").is_none());
        }
    }

    #[test]
    fn provider_compat_minimax_uses_reasoning_split_and_reasoning_details_output() {
        let body = br#"{
            "model":"MiniMax-M2.7",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let converted = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "minimax",
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();
        let meta = ProviderGatewayMeta {
            provider_type: Some("minimax".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let config = infer_codex_chat_reasoning_config(Some(&meta), AiProtocol::OpenAiChat, &value)
            .expect("MiniMax reasoning config");

        assert_eq!(value["reasoning_split"], true);
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(config.output_format.as_deref(), Some("reasoning_details"));
    }

    #[test]
    fn provider_compat_mimo_alias_backfills_missing_tool_reasoning_content() {
        let body = br#"{
            "model":"mimo-v2.5-pro",
            "messages":[
                {"role":"user","content":"call a tool"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}}]}
            ]
        }"#;

        let converted = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "xiaomi_mimo",
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["messages"][1]["reasoning_content"], "tool call");
    }

    #[test]
    fn provider_compat_modelscope_removes_metadata_for_chat_and_responses() {
        for target_protocol in [AiProtocol::OpenAiChat, AiProtocol::OpenAiResponses] {
            let body = br#"{
                "model":"Qwen/Qwen3",
                "metadata":{"trace_id":"trace-1"},
                "messages":[{"role":"user","content":"hi"}]
            }"#;
            let converted = apply_outbound_adapter_compat_for_provider_type(
                body.to_vec(),
                None,
                target_protocol,
                "modelscope",
            )
            .unwrap();
            let value: Value = serde_json::from_slice(&converted).unwrap();
            assert!(
                value.get("metadata").is_none(),
                "target={target_protocol:?}"
            );
        }
    }

    #[test]
    fn ollama_chat_url_uses_api_chat_and_strips_v1_base_suffix() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/chat/completions");
        let provider = UpstreamProvider {
            base_url: "http://localhost:11434/v1".to_string(),
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("ollama".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Codex)
        };
        let url = build_provider_target_url(
            &provider,
            &route.forwarded_path,
            Some("trace=1"),
            None,
            false,
            "llama3.2",
        )
        .unwrap();

        assert_eq!(url.as_str(), "http://localhost:11434/api/chat?trace=1");
    }

    #[test]
    fn ollama_body_compat_converts_openai_chat_request_shape() {
        let meta = ProviderGatewayMeta {
            provider_type: Some("ollama".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let body = apply_outbound_adapter_compat_for_provider(
            br#"{
                "model":"llava",
                "stream":true,
                "temperature":0.2,
                "top_p":0.8,
                "max_tokens":128,
                "stop":["</s>"],
                "response_format":{"type":"json_object"},
                "messages":[
                    {"role":"user","content":[
                        {"type":"text","text":"OCR this image."},
                        {"type":"image_url","image_url":{"url":"data:image/png;base64,Zm9v"}}
                    ]},
                    {"role":"assistant","content":"answer","reasoning_content":"thinking"}
                ]
            }"#
            .to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(value["model"], "llava");
        assert_eq!(value["stream"], true);
        assert_eq!(value["format"], "json");
        assert_eq!(value["messages"][0]["content"], "OCR this image.");
        assert_eq!(value["messages"][0]["images"][0], "Zm9v");
        assert_eq!(value["messages"][1]["thinking"], "thinking");
        assert_eq!(value["options"]["temperature"], 0.2);
        assert_eq!(value["options"]["top_p"], 0.8);
        assert_eq!(value["options"]["num_predict"], 128);
        assert_eq!(value["options"]["stop"][0], "</s>");
    }

    #[test]
    fn ollama_json_response_converts_to_openai_chat_response() {
        let body = convert_ollama_chat_response_to_openai_chat(
            br#"{
                "model":"llama3.2",
                "message":{"role":"assistant","content":"hello","thinking":"plan"},
                "done":true,
                "done_reason":"stop",
                "prompt_eval_count":3,
                "eval_count":4
            }"#,
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(value["object"], "chat.completion");
        assert_eq!(value["model"], "llama3.2");
        assert_eq!(value["choices"][0]["message"]["role"], "assistant");
        assert_eq!(value["choices"][0]["message"]["content"], "hello");
        assert_eq!(value["choices"][0]["message"]["reasoning_content"], "plan");
        assert_eq!(value["choices"][0]["finish_reason"], "stop");
        assert_eq!(value["usage"]["prompt_tokens"], 3);
        assert_eq!(value["usage"]["completion_tokens"], 4);
        assert_eq!(value["usage"]["total_tokens"], 7);
    }

    #[test]
    fn ollama_ndjson_stream_converts_to_openai_chat_sse() {
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok::<Vec<u8>, String>(br#"{"model":"llama3.2","message":{"role":"assistant","content":"hel"},"done":false}
"#
            .to_vec()),
            Ok::<Vec<u8>, String>(br#"{"model":"llama3.2","message":{"role":"assistant","content":"lo","thinking":"plan"},"done":false}
{"model":"llama3.2","done":true,"done_reason":"stop","prompt_eval_count":2,"eval_count":3}
"#
            .to_vec()),
        ]));
        let mut converted = convert_ollama_ndjson_stream_to_openai_chat_sse(stream);
        let chunks = tauri::async_runtime::block_on(async move {
            let mut chunks = Vec::new();
            while let Some(chunk) = converted.next().await {
                chunks.push(String::from_utf8(chunk.unwrap()).unwrap());
            }
            chunks
        });
        let joined = chunks.join("");

        assert!(joined.contains("\"object\":\"chat.completion.chunk\""));
        assert!(joined.contains("\"content\":\"hel\""));
        assert!(joined.contains("\"content\":\"lo\""));
        assert!(joined.contains("\"reasoning_content\":\"plan\""));
        assert!(joined.contains("\"finish_reason\":\"stop\""));
        assert!(joined.contains("\"completion_tokens\":3"));
        assert!(joined.contains("\"prompt_tokens\":2"));
        assert!(joined.contains("\"total_tokens\":5"));
        assert!(joined.ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn copilot_model_uses_responses_api_matches_axonhub_rule() {
        for model in [
            "gpt-5",
            "gpt-5.3",
            "gpt-5.4",
            "gpt-5.4-preview",
            "gpt-5.10",
            "gpt-6",
            "gpt-6.1",
            "gpt-6-preview",
            "gpt-5-codex[1M]",
        ] {
            assert!(
                copilot_model_uses_responses_api(model),
                "{model} should use Responses"
            );
        }
        for model in ["gpt-5-mini", "gpt-4o", "claude-sonnet-4.6"] {
            assert!(
                !copilot_model_uses_responses_api(model),
                "{model} should use Chat"
            );
        }
    }

    #[test]
    fn copilot_effective_provider_switches_chat_and_responses_by_model() {
        let provider = UpstreamProvider {
            base_url: "https://api.githubcopilot.com".to_string(),
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("copilot".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };
        let route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let source_protocol = source_protocol_from_route(&route).unwrap();

        let responses_provider = effective_upstream_provider_for_request(&provider, "gpt-5.4");
        assert_eq!(
            responses_provider.target_protocol,
            AiProtocol::OpenAiResponses
        );
        let responses_conversion = conversion_route(source_protocol, &responses_provider);
        assert_eq!(
            upstream_forwarded_path(
                &route,
                &responses_provider,
                responses_conversion,
                "gpt-5.4",
                false
            )
            .as_ref(),
            "/responses"
        );
        let responses_url = build_provider_target_url(
            &responses_provider,
            "/responses",
            route.query.as_deref(),
            responses_conversion,
            false,
            "gpt-5.4",
        )
        .unwrap();
        assert_eq!(
            responses_url.as_str(),
            "https://api.githubcopilot.com/responses"
        );

        let chat_provider = effective_upstream_provider_for_request(&provider, "gpt-5-mini");
        assert_eq!(chat_provider.target_protocol, AiProtocol::OpenAiChat);
        let chat_conversion = conversion_route(source_protocol, &chat_provider);
        assert_eq!(
            upstream_forwarded_path(&route, &chat_provider, chat_conversion, "gpt-5-mini", false)
                .as_ref(),
            "/chat/completions"
        );
        let chat_url = build_provider_target_url(
            &chat_provider,
            "/chat/completions",
            route.query.as_deref(),
            chat_conversion,
            false,
            "gpt-5-mini",
        )
        .unwrap();
        assert_eq!(
            chat_url.as_str(),
            "https://api.githubcopilot.com/chat/completions"
        );
    }

    #[test]
    fn copilot_warmup_downgrades_model_before_route_selection() {
        let provider = UpstreamProvider {
            base_url: "https://api.githubcopilot.com".to_string(),
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("copilot".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };
        let request = debug_request_with_headers(
            br#"{
                "model":"claude-sonnet-4-6",
                "messages":[{"role":"user","content":"warmup"}]
            }"#,
            vec![("anthropic-beta", "claude-code-20250219")],
        );

        let model = effective_upstream_model_id_for_request(&provider, "gpt-5.4", &request);
        assert_eq!(model.as_ref(), DEFAULT_COPILOT_WARMUP_MODEL);
        let effective_provider = effective_upstream_provider_for_request(&provider, model.as_ref());
        assert_eq!(effective_provider.target_protocol, AiProtocol::OpenAiChat);
    }

    #[test]
    fn copilot_warmup_does_not_downgrade_tool_or_agent_requests() {
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("copilot".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };
        let with_tools = debug_request_with_headers(
            br#"{
                "model":"claude-sonnet-4-6",
                "tools":[{"name":"Read","input_schema":{}}],
                "messages":[{"role":"user","content":"warmup"}]
            }"#,
            vec![("anthropic-beta", "claude-code-20250219")],
        );
        let agent = debug_request_with_headers(
            br#"{
                "model":"claude-sonnet-4-6",
                "messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}]
            }"#,
            vec![("anthropic-beta", "claude-code-20250219")],
        );

        assert_eq!(
            effective_upstream_model_id_for_request(&provider, "gpt-5.4", &with_tools).as_ref(),
            "gpt-5.4"
        );
        assert_eq!(
            effective_upstream_model_id_for_request(&provider, "gpt-5.4", &agent).as_ref(),
            "gpt-5.4"
        );
    }

    #[test]
    fn copilot_token_exchange_detection_is_explicit_or_github_token_shaped() {
        let base_provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("github_copilot".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };

        let github_token_provider = UpstreamProvider {
            api_key: "gho_test_access_token".to_string(),
            ..base_provider.clone()
        };
        assert!(should_exchange_copilot_access_token(&github_token_provider));

        let explicit_field_provider = UpstreamProvider {
            api_key: "custom-token-shape".to_string(),
            meta: ProviderGatewayMeta {
                provider_type: Some("github_copilot".to_string()),
                api_key_field: Some("github_access_token".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..base_provider.clone()
        };
        assert!(should_exchange_copilot_access_token(
            &explicit_field_provider
        ));

        let raw_copilot_token_provider = UpstreamProvider {
            api_key: "copilot_token_can_still_be_used_directly".to_string(),
            ..base_provider
        };
        assert!(!should_exchange_copilot_access_token(
            &raw_copilot_token_provider
        ));
    }

    #[tokio::test]
    async fn copilot_token_exchange_sends_github_token_and_caches_response() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!(
            "http://{}/copilot_internal/v2/token",
            listener.local_addr().unwrap()
        );
        let (request_sender, request_receiver) = mpsc::channel::<String>();
        let expires_at = unix_timestamp_secs() + 3600;
        let response_body =
            format!(r#"{{"token":"copilot_token_from_exchange","expires_at":{expires_at}}}"#);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0_u8; 2048];
            let read_len = stream.read(&mut buffer).unwrap();
            request_sender
                .send(String::from_utf8_lossy(&buffer[..read_len]).to_string())
                .unwrap();
            stream.write_all(response.as_bytes()).unwrap();
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let access_token = format!("gho_{}", Uuid::new_v4().simple());
        let first = exchange_copilot_access_token(&client, &endpoint, &access_token)
            .await
            .unwrap();
        let second = exchange_copilot_access_token(&client, &endpoint, &access_token)
            .await
            .unwrap();

        assert_eq!(first, "copilot_token_from_exchange");
        assert_eq!(second, first);
        let request = request_receiver.recv().unwrap();
        assert!(request
            .to_ascii_lowercase()
            .contains(&format!("authorization: token {access_token}")));
        server.join().unwrap();
    }

    #[test]
    fn copilot_openai_chat_body_normalizes_model_and_sanitizes_orphan_tool_message() {
        let body = apply_outbound_adapter_compat_for_provider_type(
            br#"{
                "model":"claude-sonnet-4-6-20250929[1m]",
                "messages":[
                    {"role":"user","content":"run tool"},
                    {"role":"tool","tool_call_id":"missing","content":"orphan output"},
                    {"role":"assistant","content":[
                        {"type":"thinking","text":"hidden"},
                        {"type":"text","text":"visible"}
                    ]}
                ]
            }"#
            .to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "github_copilot",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["model"], "claude-sonnet-4.6-1m");
        assert_eq!(value["messages"][1]["role"], "user");
        assert!(value["messages"][1].get("tool_call_id").is_none());
        assert_eq!(
            value["messages"][1]["content"],
            "[Tool result for missing]: orphan output"
        );
        let assistant_parts = value["messages"][2]["content"].as_array().unwrap();
        assert_eq!(assistant_parts.len(), 1);
        assert_eq!(assistant_parts[0]["text"], "visible");
    }

    #[test]
    fn copilot_responses_body_normalizes_function_item_ids_and_orphan_outputs() {
        let body = apply_outbound_adapter_compat_for_provider_type(
            br#"{
                "model":"claude-haiku-4-5-20251001",
                "input":[
                    {"type":"function_call","id":"random","call_id":"call_ok","name":"","arguments":"{}"},
                    {"type":"function_call_output","call_id":"missing","output":"orphan result"}
                ],
                "output":[
                    {"type":"function_call","id":"random2","call_id":"call_out","arguments":"{}"}
                ]
            }"#
            .to_vec(),
            None,
            AiProtocol::OpenAiResponses,
            "github-copilot",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["model"], "claude-haiku-4.5");
        assert_eq!(value["input"][0]["id"], "call_ok");
        assert_eq!(value["input"][0]["name"], "function");
        assert_eq!(value["input"][1]["type"], "message");
        assert_eq!(value["input"][1]["role"], "user");
        assert_eq!(
            value["input"][1]["content"][0]["text"],
            "[Tool result for missing]: orphan result"
        );
        assert_eq!(value["output"][0]["id"], "call_out");
        assert_eq!(value["output"][0]["name"], "function");
    }

    #[test]
    fn copilot_headers_override_forwarded_fingerprint_and_infer_agent_turn() {
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            auth_strategy: ProviderAuthStrategy::Bearer,
            meta: ProviderGatewayMeta {
                provider_type: Some("github_copilot".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };
        let body = br#"{
            "model":"gpt-5",
            "metadata":{"session_id":"session-a"},
            "messages":[
                {"role":"user","content":"Read"},
                {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"read","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"call_1","content":"done"}
            ]
        }"#;
        let request = debug_request_with_headers(
            body,
            vec![
                ("x-initiator", "user"),
                ("User-Agent", "old-agent"),
                ("x-request-id", "old-request"),
            ],
        );
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        assert_eq!(
            headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok()),
            Some("GitHubCopilotChat/0.38.2")
        );
        assert_eq!(
            headers
                .get("x-initiator")
                .and_then(|value| value.to_str().ok()),
            Some("agent")
        );
        assert!(headers.get("x-interaction-id").is_some());
        assert!(headers.get("x-request-id").is_some());
        assert!(headers.get("x-agent-task-id").is_some());

        let preserved_user_agents = headers
            .preserved
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("user-agent"))
            .count();
        assert_eq!(preserved_user_agents, 1);
    }

    fn ua_set(value: &str) -> CustomHeaderOverride {
        CustomHeaderOverride {
            op: "set".to_string(),
            name: "User-Agent".to_string(),
            value: value.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn custom_header_set_overrides_forwarded_user_agent() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![ua_set("claude-cli/2.1.161 (external, cli)")]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("User-Agent", "old-agent")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        assert_eq!(
            headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok()),
            Some("claude-cli/2.1.161 (external, cli)")
        );
    }

    #[test]
    fn custom_header_set_appended_when_request_has_none() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![ua_set("claude-code/1.0.0")]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request(body);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        assert_eq!(
            headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok()),
            Some("claude-code/1.0.0")
        );
    }

    #[test]
    fn custom_header_absent_preserves_client_user_agent() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta::default(),
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("User-Agent", "client-agent")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        assert_eq!(
            headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok()),
            Some("client-agent")
        );
    }

    #[test]
    fn custom_header_set_skipped_for_copilot_provider() {
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            meta: ProviderGatewayMeta {
                provider_type: Some("github_copilot".to_string()),
                custom_headers: Some(vec![ua_set("claude-cli/2.1.161")]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };
        let body = br#"{"model":"gpt-5","messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("User-Agent", "old-agent")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        // Copilot fingerprint UA must not be overridden by a custom header op.
        assert_eq!(
            headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok()),
            Some("GitHubCopilotChat/0.38.2")
        );
    }

    #[test]
    fn custom_header_set_invalid_value_silently_ignored() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                // Newline is an illegal control char for HeaderValue.
                custom_headers: Some(vec![ua_set("bad\nvalue")]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("User-Agent", "client-agent")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        // Invalid custom value is silently ignored; client UA is preserved.
        assert_eq!(
            headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok()),
            Some("client-agent")
        );
    }

    #[test]
    fn custom_header_set_replaces_preserved_forwarded_entry() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![ua_set("claude-cli/2.1.161")]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("User-Agent", "old-agent")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        let preserved_user_agents = headers
            .preserved
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case("user-agent"))
            .collect::<Vec<_>>();
        assert_eq!(preserved_user_agents.len(), 1);
        assert_eq!(
            preserved_user_agents[0].value.to_str().unwrap(),
            "claude-cli/2.1.161"
        );
    }

    #[test]
    fn custom_header_delete_drops_forwarded_header() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![CustomHeaderOverride {
                    op: "delete".to_string(),
                    name: "X-Custom".to_string(),
                    ..Default::default()
                }]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("X-Custom", "drop-me")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        assert!(headers.get("x-custom").is_none());
        assert!(headers
            .preserved
            .iter()
            .all(|header| !header.name.eq_ignore_ascii_case("x-custom")));
    }

    #[test]
    fn custom_header_rename_moves_values() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![CustomHeaderOverride {
                    op: "rename".to_string(),
                    from: "X-Old".to_string(),
                    to: "X-New".to_string(),
                    ..Default::default()
                }]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("X-Old", "v1")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        assert!(headers.get("x-old").is_none());
        assert_eq!(
            headers.get("x-new").and_then(|value| value.to_str().ok()),
            Some("v1")
        );
    }

    #[test]
    fn custom_header_copy_duplicates_values() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![CustomHeaderOverride {
                    op: "copy".to_string(),
                    from: "X-Src".to_string(),
                    to: "X-Dst".to_string(),
                    ..Default::default()
                }]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("X-Src", "v1")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        // Source survives; destination gains a copy.
        assert_eq!(
            headers.get("x-src").and_then(|value| value.to_str().ok()),
            Some("v1")
        );
        assert_eq!(
            headers.get("x-dst").and_then(|value| value.to_str().ok()),
            Some("v1")
        );
    }

    #[test]
    fn custom_header_unknown_op_silently_skipped() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![CustomHeaderOverride {
                    op: "bogus".to_string(),
                    name: "X-Foo".to_string(),
                    value: "bar".to_string(),
                    ..Default::default()
                }]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("X-Foo", "client")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        // Unknown op is ignored; the forwarded header is preserved.
        assert_eq!(
            headers.get("x-foo").and_then(|value| value.to_str().ok()),
            Some("client")
        );
    }

    #[test]
    fn custom_header_set_invalid_name_silently_ignored() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "bad name".to_string(),
                    value: "should-not-write".to_string(),
                    ..Default::default()
                }]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("X-Custom", "client")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        // Invalid name is ignored; existing headers are preserved.
        assert_eq!(
            headers
                .get("x-custom")
                .and_then(|value| value.to_str().ok()),
            Some("client")
        );
    }

    #[test]
    fn custom_header_rename_invalid_to_silently_ignored() {
        let provider = UpstreamProvider {
            meta: ProviderGatewayMeta {
                custom_headers: Some(vec![CustomHeaderOverride {
                    op: "rename".to_string(),
                    from: "X-Old".to_string(),
                    to: "bad name".to_string(),
                    ..Default::default()
                }]),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#;
        let request = debug_request_with_headers(body, vec![("X-Old", "v1")]);
        let headers = build_upstream_headers(&request, &provider, Some(body)).unwrap();

        // Invalid destination causes the whole op to be skipped; source survives.
        assert_eq!(
            headers.get("x-old").and_then(|value| value.to_str().ok()),
            Some("v1")
        );
    }

    #[test]
    fn parse_header_override_value_validates() {
        // Empty / whitespace -> unset.
        assert!(parse_header_override_value("").unwrap().is_none());
        assert!(parse_header_override_value("   ").unwrap().is_none());
        // Valid value -> Some.
        let value = parse_header_override_value("claude-cli/2.1.161").unwrap();
        assert_eq!(value.unwrap().to_str().unwrap(), "claude-cli/2.1.161");
        // Trim is applied.
        let value = parse_header_override_value("  claude-cli/1.0  ").unwrap();
        assert_eq!(value.unwrap().to_str().unwrap(), "claude-cli/1.0");
        // Control char (newline) -> Err.
        assert!(parse_header_override_value("bad\nvalue").is_err());
        // Tab is legal (HeaderValue byte rule).
        assert!(parse_header_override_value("claude\tcli").is_ok());
    }

    #[test]
    fn copilot_headers_detect_compact_subagent_and_vision() {
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::OpenAiChat,
            auth_strategy: ProviderAuthStrategy::Bearer,
            meta: ProviderGatewayMeta {
                provider_type: Some("copilot".to_string()),
                ..ProviderGatewayMeta::default()
            },
            ..provider_for_cli(GatewayCliKey::OpenCode)
        };
        let body = br#"{
            "model":"gpt-5",
            "system":"You are a helpful AI assistant tasked with summarizing conversations",
            "metadata":{"user_id":"main_agent_sub"},
            "messages":[
                {"role":"user","content":[
                    {"type":"text","text":"__SUBAGENT_MARKER__"},
                    {"type":"image_url","image_url":{"url":"data:image/png;base64,abc"}}
                ]}
            ]
        }"#;
        let headers = build_upstream_headers(&debug_request(body), &provider, Some(body)).unwrap();

        assert_eq!(
            headers
                .get("x-initiator")
                .and_then(|value| value.to_str().ok()),
            Some("agent")
        );
        assert_eq!(
            headers
                .get("x-interaction-type")
                .and_then(|value| value.to_str().ok()),
            Some("conversation-subagent")
        );
        assert_eq!(
            headers
                .get("copilot-vision-request")
                .and_then(|value| value.to_str().ok()),
            Some("true")
        );
    }

    #[test]
    fn provider_body_compat_codex_official_responses_forces_required_fields() {
        let body = json!({
            "model":"gpt-5.1-codex-mini",
            "input":"hi",
            "stream":false,
            "store":true,
            "parallel_tool_calls":false,
            "max_tokens":2048,
            "max_completion_tokens":4096,
            "metadata":{"session_id":"session-a"},
            "user":"user-123",
            "include":["file_search_call.results"],
            "reasoning":{"effort":"high"}
        });
        let body = apply_outbound_adapter_compat_for_provider_type(
            serde_json::to_vec(&body).unwrap(),
            None,
            AiProtocol::OpenAiResponses,
            "openai-codex",
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(value["stream"], true);
        assert_eq!(value["store"], false);
        assert_eq!(value["parallel_tool_calls"], true);
        assert!(value.get("max_tokens").is_none());
        assert!(value.get("max_completion_tokens").is_none());
        assert!(value.get("metadata").is_none());
        // The ChatGPT Codex backend rejects `user` with a 400 (AxonHub 147e6791).
        assert!(value.get("user").is_none());
        assert_eq!(
            value["include"],
            json!(["file_search_call.results", "reasoning.encrypted_content"])
        );
        assert_eq!(value["reasoning"]["effort"], "high");
        assert_eq!(value["reasoning"]["summary"], "auto");
    }

    #[test]
    fn openai_responses_sse_aggregation_only_for_non_streaming_clients() {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.meta.provider_type = Some("openai-codex".to_string());

        assert!(
            should_aggregate_openai_responses_sse_for_non_streaming_client(
                &debug_request(br#"{"model":"gpt-5.1-codex-mini","input":"hi","stream":false}"#),
                &route,
                &provider,
                &headers,
                200,
            )
        );
        assert!(
            !should_aggregate_openai_responses_sse_for_non_streaming_client(
                &debug_request(br#"{"model":"gpt-5.1-codex-mini","input":"hi","stream":true}"#),
                &route,
                &provider,
                &headers,
                200,
            )
        );

        provider.target_protocol = AiProtocol::OpenAiChat;
        assert!(
            !should_aggregate_openai_responses_sse_for_non_streaming_client(
                &debug_request(br#"{"model":"gpt-5.1-codex-mini","input":"hi","stream":false}"#),
                &route,
                &provider,
                &headers,
                200,
            )
        );
    }

    #[tokio::test]
    async fn streaming_first_chunk_validation_rejects_semantically_empty_sse() {
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![Ok(concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_empty\",\"object\":\"response\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_empty\",\"object\":\"response\",\"status\":\"completed\",\"output\":[]}}\n\n"
        )
        .as_bytes()
        .to_vec())]));
        let mut response = DebugHttpResponse {
            privacy: None,
            status_code: 200,
            status_text: "OK".to_string(),
            headers: vec![(CONTENT_TYPE.to_string(), "text/event-stream".to_string())],
            body: Vec::new(),
            body_stream: Some(stream),
            response_body_bytes: 0,
            token_usage: TokenUsage::default(),
            first_token_ms: None,
            is_streaming: true,
            cli_key: None,
            route_name: "test".to_string(),
            provider_id: None,
            provider_name: None,
            provider_type: None,
            cost_multiplier: None,
            pricing_model_source: None,
            requested_model: None,
            upstream_model_id: None,
            aux_task: None,
            aux_route_source: None,
            auxiliary: None,
            served_service_tier: None,
            compaction_mode: None,
            fast_cost_multiplier: None,
            ultrafast_cost_multiplier: None,
            upstream_request_body: None,
            upstream_request_headers: None,
            plugin_request_body: None,
            plugin_request_body_bytes: 0,
            plugin_request_body_truncated: false,
            middleware_state: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
            upstream_response_body_stream_snapshot: None,
            upstream_status_code: None,
            upstream_url: None,
            error_category: None,
            attempt_count: 1,
            provider_attempt_count: 1,
            provider_attempts: Vec::new(),
            failover: false,
            source_protocol: None,
            target_protocol: None,
            stream_outcome: GatewayStreamOutcome::NotStreaming,
            observations: Default::default(),
            note: String::new(),
        };

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("semantic empty SSE should fail before commit");
        assert_eq!(error.kind, GatewayFailureKind::EmptyResponse);
        assert!(response.body_stream.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_uses_one_absolute_deadline_across_heartbeats() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let yielded_chunks = Arc::new(AtomicUsize::new(0));
        let stream_yielded_chunks = yielded_chunks.clone();
        let stream: DebugBodyStream =
            Box::pin(futures_util::stream::unfold(0usize, move |index| {
                let yielded_chunks = stream_yielded_chunks.clone();
                async move {
                    if index >= 8 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    yielded_chunks.fetch_add(1, Ordering::Relaxed);
                    Some((Ok(b": ping\n\n".to_vec()), index + 1))
                }
            }));
        let mut response = streaming_debug_response(stream);

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("heartbeats must not reset the total first-chunk deadline");

        assert_eq!(error.kind, GatewayFailureKind::Timeout);
        assert!(
            yielded_chunks.load(Ordering::Relaxed) >= 2,
            "the timeout must be reached after multiple heartbeat chunks"
        );
        assert!(response.body_stream.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_rejects_probe_chunk_limit_without_meaningful_content() {
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(
            (0..STREAM_SEMANTIC_PROBE_MAX_CHUNKS)
                .map(|_| Ok(b": ping\n\n".to_vec()))
                .collect::<Vec<_>>(),
        ));
        let mut response = streaming_debug_response(stream);

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("control-only SSE at the probe chunk limit must fail closed");

        assert_eq!(error.kind, GatewayFailureKind::EmptyResponse);
        // The pre-read trace is the only evidence a request detail can show for a
        // synthetic 502; without it issue reports are undiagnosable (issue #404).
        let expected = vec![b": ping\n\n".to_vec(); STREAM_SEMANTIC_PROBE_MAX_CHUNKS].concat();
        assert_eq!(error.upstream_response_body_bytes, expected.len() as u64);
        assert_eq!(
            error.upstream_response_body.as_deref(),
            Some(expected.as_slice())
        );
        assert!(response.body_stream.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_rejects_probe_byte_limit_without_meaningful_content() {
        let mut heartbeat = vec![b'x'; STREAM_SEMANTIC_PROBE_MAX_BYTES];
        heartbeat[0] = b':';
        heartbeat.extend_from_slice(b"\n\n");
        let stream: DebugBodyStream =
            Box::pin(futures_util::stream::iter(vec![Ok(heartbeat.clone())]));
        let mut response = streaming_debug_response(stream);

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("oversized control-only SSE must fail closed");

        assert_eq!(error.kind, GatewayFailureKind::EmptyResponse);
        assert_eq!(error.upstream_response_body_bytes, heartbeat.len() as u64);
        assert_eq!(
            error.upstream_response_body.as_deref(),
            Some(heartbeat.as_slice())
        );
        assert!(response.body_stream.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_accepts_meaningful_event_at_probe_limits() {
        let heartbeat = b": ping\n\n".to_vec();
        let prior_bytes = heartbeat.len() * (STREAM_SEMANTIC_PROBE_MAX_CHUNKS - 1);
        let final_chunk_len = STREAM_SEMANTIC_PROBE_MAX_BYTES - prior_bytes;
        let mut meaningful = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}"
        )
        .as_bytes()
        .to_vec();
        assert!(meaningful.len() + 2 <= final_chunk_len);
        meaningful.resize(final_chunk_len - 2, b' ');
        meaningful.extend_from_slice(b"\n\n");
        assert_eq!(meaningful.len(), final_chunk_len);

        let mut chunks = vec![Ok(heartbeat); STREAM_SEMANTIC_PROBE_MAX_CHUNKS - 1];
        chunks.push(Ok(meaningful.clone()));
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(chunks));
        let mut response = streaming_debug_response(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("a meaningful event at both probe limits must be accepted");

        let mut replayed = response.body_stream.take().expect("pre-read stream replay");
        for _ in 0..STREAM_SEMANTIC_PROBE_MAX_CHUNKS - 1 {
            assert_eq!(replayed.next().await.unwrap().unwrap(), b": ping\n\n");
        }
        assert_eq!(replayed.next().await.unwrap().unwrap(), meaningful);
        assert!(replayed.next().await.is_none());
    }

    /// issue #404: a Codex mirror relay's degenerate flattened framing (every
    /// `event: X data: {...}` pair concatenated onto one whitespace-separated line
    /// with no blank-line delimiter, see `usage_parser::flattened_codex_relay_stream`)
    /// used to sit at `Continue` forever and die on the probe bounds even though
    /// the relay streamed a complete answer.
    #[tokio::test]
    async fn streaming_first_chunk_commits_flattened_codex_relay_stream() {
        let flattened = concat!(
            "event: codex.rate_limits data: {\"type\":\"codex.rate_limits\",\"rate_limits\":{\"allowed\":true}} ",
            "event: codex.response.metadata data: {\"type\":\"codex.response.metadata\",\"headers\":{\"x-codex-safety-buffering-enabled\":\"true\"}} ",
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_flat\",\"status\":\"in_progress\"}} ",
            "event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"} ",
            "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_flat\",\"status\":\"completed\"}}",
        )
        .as_bytes()
        .to_vec();
        // The blind spot behind #404: the block helper cannot read a concatenated
        // line at all, so before the flattened scan the probe had no way to see
        // this stream's content.
        assert!(!sse_block_has_meaningful_content(&flattened));
        let stream: DebugBodyStream =
            Box::pin(futures_util::stream::iter(vec![Ok(flattened.clone())]));
        let mut response = streaming_debug_response(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("a live flattened relay stream must commit");

        let mut replayed = response.body_stream.take().expect("pre-read stream replay");
        assert_eq!(replayed.next().await.unwrap().unwrap(), flattened);
        assert!(replayed.next().await.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_commits_flattened_content_split_across_chunks() {
        // The flattened control events are judged and released as they arrive; the
        // content event is still an incomplete JSON span when the first chunk ends,
        // so it must stay buffered until the second chunk completes it.
        let first = concat!(
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_split\",\"status\":\"in_progress\"}} ",
            "event: response.in_progress data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"resp_split\",\"status\":\"in_progress\"}} ",
            "event: response.output_text.delta data: {\"type\":\"response.output_text.delta\",\"delta\":\"he"
        )
        .as_bytes()
        .to_vec();
        let second = b"llo\"} ".to_vec();
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok(first.clone()),
            Ok(second.clone()),
        ]));
        let mut response = streaming_debug_response(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("flattened content completed by a later chunk must commit");

        let mut replayed = response.body_stream.take().expect("pre-read stream replay");
        assert_eq!(replayed.next().await.unwrap().unwrap(), first);
        assert_eq!(replayed.next().await.unwrap().unwrap(), second);
        assert!(replayed.next().await.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_flattened_control_only_still_fails_closed() {
        let flattened = concat!(
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_empty\",\"status\":\"in_progress\",\"output\":[]}} ",
            "event: response.in_progress data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"resp_empty\",\"status\":\"in_progress\",\"output\":[]}} ",
            "event: response.completed data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_empty\",\"status\":\"completed\",\"output\":[]}}"
        )
        .as_bytes()
        .to_vec();
        let stream: DebugBodyStream =
            Box::pin(futures_util::stream::iter(vec![Ok(flattened.clone())]));
        let mut response = streaming_debug_response(stream);

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("flattened control-only events are not content");

        assert_eq!(error.kind, GatewayFailureKind::EmptyResponse);
        assert!(
            error.message.contains("before meaningful content"),
            "unexpected message: {}",
            error.message
        );
        assert_eq!(
            error.upstream_response_body.as_deref(),
            Some(flattened.as_slice())
        );
        assert!(response.body_stream.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_flattened_failure_envelope_is_protocol_error() {
        // `gateway_body_reports_error` cannot read a flattened line (the event name
        // and the payload share it), so the flattened scan's own envelope check is
        // what keeps `response.failed` classified as `UpstreamBadRequest` — the kind
        // that keeps the 2xx-SSE health exemption working.
        let flattened = concat!(
            "event: response.created data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_failed\",\"status\":\"in_progress\"}} ",
            "event: response.failed data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_failed\",\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"flattened upstream failure\"}}}"
        )
        .as_bytes()
        .to_vec();
        let stream: DebugBodyStream =
            Box::pin(futures_util::stream::iter(vec![Ok(flattened.clone())]));
        let mut response = streaming_debug_response(stream);

        let error = validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect_err("a flattened failure envelope must fail the probe");

        assert_eq!(error.kind, GatewayFailureKind::UpstreamBadRequest);
        assert_eq!(error.message, FIRST_CHUNK_PROTOCOL_ERROR_MESSAGE);
        assert_eq!(
            error.upstream_response_body.as_deref(),
            Some(flattened.as_slice())
        );
        assert!(response_is_sse_header_pairs(&response.headers));
    }

    /// issue #404 regression: v1.1.8 failed the stream on the 32nd frame. The
    /// configured first-byte deadline (default 90s) is the documented bound for a
    /// still-silent stream, so a provider that keeps its connection alive with
    /// heartbeats before the first token must not be cut off at 32 frames.
    #[tokio::test]
    async fn streaming_first_chunk_tolerates_control_chunks_past_the_old_probe_limit() {
        let mut chunks: Vec<_> = (0..64).map(|_| Ok(b": ping\n\n".to_vec())).collect();
        let delta = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"after heartbeats\"}\n\n"
        )
        .as_bytes()
        .to_vec();
        chunks.push(Ok(delta.clone()));
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(chunks));
        let mut response = streaming_debug_response(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("heartbeats must not exhaust the probe before the deadline");

        let mut replayed = response.body_stream.take().expect("pre-read stream replay");
        for _ in 0..64 {
            assert_eq!(replayed.next().await.unwrap().unwrap(), b": ping\n\n");
        }
        assert_eq!(replayed.next().await.unwrap().unwrap(), delta);
        assert!(replayed.next().await.is_none());
    }

    /// Responses control events echo the whole response resource: real
    /// `response.created` / `response.in_progress` frames carry `instructions` and
    /// `tools`, and relay echoes of them easily exceed the old 256 KiB bound before
    /// the first delta, while staying far inside the first-byte deadline.
    #[tokio::test]
    async fn streaming_first_chunk_tolerates_fat_control_events_before_content() {
        let filler = "x".repeat(40 * 1024);
        let fat = format!(
            "event: response.in_progress\ndata: {{\"type\":\"response.in_progress\",\"response\":{{\"id\":\"resp_fat\",\"status\":\"in_progress\",\"instructions\":\"{filler}\"}}}}\n\n"
        )
        .into_bytes();
        let mut chunks: Vec<_> = (0..8).map(|_| Ok(fat.clone())).collect();
        assert!(
            fat.len() * 8 > 256 * 1024,
            "the fixture must exceed the old probe byte bound"
        );
        let delta = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"after fat controls\"}\n\n"
        )
        .as_bytes()
        .to_vec();
        chunks.push(Ok(delta.clone()));
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(chunks));
        let mut response = streaming_debug_response(stream);

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("fat control events must not exhaust the probe before the deadline");

        let mut replayed = response.body_stream.take().expect("pre-read stream replay");
        for _ in 0..8 {
            assert_eq!(replayed.next().await.unwrap().unwrap(), fat);
        }
        assert_eq!(replayed.next().await.unwrap().unwrap(), delta);
        assert!(replayed.next().await.is_none());
    }

    #[tokio::test]
    async fn streaming_first_chunk_validation_replays_preread_sse_chunks() {
        let created = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_ok\",\"object\":\"response\",\"status\":\"in_progress\",\"output\":[]}}\n\n"
        )
        .as_bytes()
        .to_vec();
        let delta = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\",\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0}\n\n"
        )
        .as_bytes()
        .to_vec();
        let stream: DebugBodyStream = Box::pin(futures_util::stream::iter(vec![
            Ok(created.clone()),
            Ok(delta.clone()),
        ]));
        let mut response = DebugHttpResponse {
            privacy: None,
            status_code: 200,
            status_text: "OK".to_string(),
            headers: vec![(CONTENT_TYPE.to_string(), "text/event-stream".to_string())],
            body: Vec::new(),
            body_stream: Some(stream),
            response_body_bytes: 0,
            token_usage: TokenUsage::default(),
            first_token_ms: None,
            is_streaming: true,
            cli_key: None,
            route_name: "test".to_string(),
            provider_id: None,
            provider_name: None,
            provider_type: None,
            cost_multiplier: None,
            pricing_model_source: None,
            requested_model: None,
            upstream_model_id: None,
            aux_task: None,
            aux_route_source: None,
            auxiliary: None,
            served_service_tier: None,
            compaction_mode: None,
            fast_cost_multiplier: None,
            ultrafast_cost_multiplier: None,
            upstream_request_body: None,
            upstream_request_headers: None,
            plugin_request_body: None,
            plugin_request_body_bytes: 0,
            plugin_request_body_truncated: false,
            middleware_state: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
            upstream_response_body_stream_snapshot: None,
            upstream_status_code: None,
            upstream_url: None,
            error_category: None,
            attempt_count: 1,
            provider_attempt_count: 1,
            provider_attempts: Vec::new(),
            failover: false,
            source_protocol: None,
            target_protocol: None,
            stream_outcome: GatewayStreamOutcome::NotStreaming,
            observations: Default::default(),
            note: String::new(),
        };

        validate_streaming_first_chunk(&mut response, 1)
            .await
            .expect("meaningful SSE should pass");
        let mut stream = response.body_stream.take().expect("replayed body stream");
        assert_eq!(stream.next().await.unwrap().unwrap(), created);
        assert_eq!(stream.next().await.unwrap().unwrap(), delta);
        assert!(stream.next().await.is_none());
    }

    #[test]
    fn codex_official_sse_aggregate_uses_completed_response_json() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"object\":\"response\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"status\":\"completed\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"gpt-5.1-codex-mini\",\"output\":[{\"id\":\"msg_1\",\"type\":\"message\",\"status\":\"completed\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"hello\"}]}],\"usage\":{\"input_tokens\":3,\"output_tokens\":2,\"total_tokens\":5}}}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let (raw, body) =
            tauri::async_runtime::block_on(aggregate_openai_responses_sse_stream(stream, None))
                .expect("aggregate responses sse");
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(raw, sse.as_bytes());
        assert_eq!(value["id"], "resp_1");
        assert_eq!(value["status"], "completed");
        assert_eq!(value["output"][0]["content"][0]["text"], "hello");
        assert_eq!(value["usage"]["total_tokens"], 5);
    }

    #[test]
    fn codex_official_sse_aggregate_rejects_missing_terminal_event() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_2\",\"object\":\"response\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
            "event: response.output_item.done\n",
            "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"status\":\"completed\",\"call_id\":\"call_1\",\"name\":\"read_file\",\"arguments\":\"{}\"}}\n\n",
            "data: [DONE]\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let error =
            tauri::async_runtime::block_on(aggregate_openai_responses_sse_stream(stream, None))
                .expect_err("missing Responses terminal event must fail closed");

        assert_eq!(error.kind, GatewayFailureKind::Connection);
        assert!(error.message.contains("without a terminal event"));
    }

    #[test]
    fn codex_official_sse_aggregate_preserves_cancelled_terminal_response() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_cancelled\",\"object\":\"response\",\"status\":\"in_progress\",\"output\":[]}}\n\n",
            "event: response.cancelled\n",
            "data: {\"type\":\"response.cancelled\",\"response\":{\"id\":\"resp_cancelled\",\"object\":\"response\",\"status\":\"canceled\",\"output\":[]}}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let (_, body) =
            tauri::async_runtime::block_on(aggregate_openai_responses_sse_stream(stream, None))
                .expect("aggregate responses sse");
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(value["id"], "resp_cancelled");
        assert_eq!(value["status"], "canceled");
        assert!(value["output"].as_array().unwrap().is_empty());
    }

    #[test]
    fn codex_official_sse_aggregate_merges_sparse_response_snapshots() {
        for terminal_event in [
            r#"{"type":"response.incomplete"}"#,
            r#"{"type":"response.incomplete","response":null}"#,
            r#"{"type":"response.incomplete","response":{}}"#,
            r#"{"type":"response.incomplete","response":{"status":null}}"#,
            r#"{"type":"response.incomplete","response":{"status":"incomplete","output":[]}}"#,
        ] {
            let sse = format!(
                concat!(
                    "event: response.created\n",
                    "data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_incomplete\",\"object\":\"response\",\"created_at\":123,\"model\":\"gpt-5.1-codex-mini\",\"status\":\"in_progress\",\"output\":[]}}}}\n\n",
                    "event: response.in_progress\n",
                    "data: {{\"type\":\"response.in_progress\",\"response\":{{\"status\":\"in_progress\",\"usage\":{{\"input_tokens\":3,\"output_tokens\":1,\"total_tokens\":4}}}}}}\n\n",
                    "event: response.output_item.done\n",
                    "data: {{\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{{\"id\":\"msg_1\",\"type\":\"message\",\"status\":\"incomplete\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"partial\"}}]}}}}\n\n",
                    "event: response.incomplete\n",
                    "data: {}\n\n"
                ),
                terminal_event
            );
            let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
                .as_bytes()
                .to_vec())]));
            let (_, body) =
                tauri::async_runtime::block_on(aggregate_openai_responses_sse_stream(stream, None))
                    .expect("aggregate incomplete Responses SSE");
            let value: Value = serde_json::from_slice(&body).unwrap();

            assert_eq!(value["id"], "resp_incomplete");
            assert_eq!(value["object"], "response");
            assert_eq!(value["created_at"], 123);
            assert_eq!(value["model"], "gpt-5.1-codex-mini");
            assert_eq!(value["status"], "incomplete");
            assert_eq!(value["usage"]["total_tokens"], 4);
            assert_eq!(value["output"][0]["id"], "msg_1");
            assert_eq!(value["output"][0]["content"][0]["text"], "partial");
        }
    }

    #[tokio::test]
    async fn openai_chat_sse_aggregate_builds_chat_completion_json() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl_1\",\"object\":\"chat.completion.chunk\",\"created\":123,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"reasoning_content\":\"think \",\"content\":\"hel\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"lookup\",\"arguments\":\"{\\\"query\\\":\"}}]}}]}\n\n",
            "data: {\"id\":\"chatcmpl_1\",\"object\":\"chat.completion.chunk\",\"created\":123,\"model\":\"gpt-4o\",\"service_tier\":\"priority\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"done\",\"content\":\"lo\",\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"rust\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}\n\n",
            "data: [DONE]\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));

        let (raw, body) = aggregate_openai_chat_sse_stream(stream, None)
            .await
            .expect("aggregate chat sse");
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(raw, sse.as_bytes());
        assert_eq!(value["id"], "chatcmpl_1");
        assert_eq!(value["object"], "chat.completion");
        assert_eq!(value["created"], 123);
        assert_eq!(value["model"], "gpt-4o");
        assert_eq!(value["usage"]["total_tokens"], 8);
        // The upstream's tier echo must survive aggregation so the served-tier
        // reader finds it on the pre-conversion body.
        assert_eq!(value["service_tier"], "fast");
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(value["choices"][0]["message"]["role"], "assistant");
        assert_eq!(value["choices"][0]["message"]["content"], "hello");
        assert_eq!(
            value["choices"][0]["message"]["reasoning_content"],
            "think done"
        );
        assert_eq!(
            value["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "lookup"
        );
        assert_eq!(
            value["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            "{\"query\":\"rust\"}"
        );
    }

    #[tokio::test]
    async fn anthropic_sse_aggregate_builds_message_json() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet\",\"content\":[],\"usage\":{\"input_tokens\":4}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"think\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"lookup\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\":\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"rust\\\"}\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":7}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));

        let (raw, body) = aggregate_anthropic_sse_stream(stream, None)
            .await
            .expect("aggregate anthropic sse");
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(raw, sse.as_bytes());
        assert_eq!(value["id"], "msg_1");
        assert_eq!(value["type"], "message");
        assert_eq!(value["role"], "assistant");
        assert_eq!(value["model"], "claude-sonnet");
        assert_eq!(value["content"][0]["type"], "thinking");
        assert_eq!(value["content"][0]["thinking"], "think");
        assert_eq!(value["content"][1]["text"], "hello");
        assert_eq!(value["content"][2]["type"], "tool_use");
        assert_eq!(value["content"][2]["input"]["query"], "rust");
        assert_eq!(value["stop_reason"], "tool_use");
        assert_eq!(value["usage"]["input_tokens"], 4);
        assert_eq!(value["usage"]["output_tokens"], 7);
    }

    #[tokio::test]
    async fn anthropic_sse_aggregate_fails_closed_when_stream_has_no_content_or_terminal() {
        // A stream that is truncated before any content block or stop_reason
        // must fail closed (500) rather than surface an empty `{}` 200 body.
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_trunc\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet\",\"content\":[],\"usage\":{\"input_tokens\":4}}}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let error = aggregate_anthropic_sse_stream(stream, None)
            .await
            .expect_err("empty/truncated Anthropic stream must fail closed");
        assert_eq!(error.kind, GatewayFailureKind::Connection);
        assert!(error.message.contains("without a terminal stop_reason"));
    }

    #[tokio::test]
    async fn anthropic_sse_aggregate_recovers_non_object_content_block_as_text() {
        // A malformed upstream can send a non-object `content_block`; the
        // aggregate must not panic and must keep the text of the deltas that
        // follow, instead of silently dropping it into a completed empty block.
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet\",\"content\":[],\"usage\":{\"input_tokens\":4}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":[1]}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));

        let (_raw, body) = aggregate_anthropic_sse_stream(stream, None)
            .await
            .expect("aggregation must not panic on a non-object content_block");
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            value["content"][0]["text"],
            json!("x"),
            "text recovered from a malformed block must survive to the output"
        );
    }

    #[tokio::test]
    async fn anthropic_sse_aggregate_non_object_message_does_not_panic() {
        // A malformed upstream can send a scalar `message`; the later
        // `response_value` index-assignment would have panicked before the
        // object guard.
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":\"oops\"}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));

        let (_raw, body) = aggregate_anthropic_sse_stream(stream, None)
            .await
            .expect("aggregation must not panic on a non-object message");
        let value: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["content"][0]["text"], json!("hello"));
    }

    #[tokio::test]
    async fn openai_chat_sse_aggregate_fails_closed_when_stream_has_no_content_or_terminal() {
        let sse = "data: {\"id\":\"chatcmpl_trunc\",\"object\":\"chat.completion.chunk\",\"created\":123,\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\"},\"finish_reason\":null}]}\n\n";
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let error = aggregate_openai_chat_sse_stream(stream, None)
            .await
            .expect_err("empty/truncated Chat stream must fail closed");
        assert_eq!(error.kind, GatewayFailureKind::Connection);
        assert!(error.message.contains("without a terminal finish_reason"));
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_fails_closed_when_stream_has_no_candidates_or_terminal() {
        let sse = "data: {\"responseId\":\"resp_trunc\",\"modelVersion\":\"gemini-2.5-flash\",\"candidates\":[]}\n\n";
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));
        let error = aggregate_gemini_sse_stream(stream, None)
            .await
            .expect_err("empty/truncated Gemini stream must fail closed");
        assert_eq!(error.kind, GatewayFailureKind::Connection);
        assert!(error.message.contains("without a terminal finishReason"));
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_allows_blocked_prompt_feedback_without_finish_reason() {
        let sse = concat!(
            "data: {\"responseId\":\"resp_blocked\",\"modelVersion\":\"gemini-2.5-flash\",",
            "\"promptFeedback\":{\"blockReason\":\"SAFETY\",\"blockReasonMessage\":\"blocked by safety filters\"},",
            "\"candidates\":[],",
            "\"usageMetadata\":{\"promptTokenCount\":4,\"totalTokenCount\":4}}\n\n",
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));

        let (raw, body) = aggregate_gemini_sse_stream(stream, None)
            .await
            .expect("blocked prompt feedback is a valid Gemini terminal result");
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(raw, sse.as_bytes());
        assert_eq!(value["responseId"], "resp_blocked");
        assert_eq!(value["modelVersion"], "gemini-2.5-flash");
        assert_eq!(value["promptFeedback"]["blockReason"], "SAFETY");
        assert_eq!(
            value["promptFeedback"]["blockReasonMessage"],
            "blocked by safety filters"
        );
        assert!(value["candidates"].as_array().is_some_and(Vec::is_empty));
        assert_eq!(value["usageMetadata"]["promptTokenCount"], 4);
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_builds_generate_content_json() {
        let sse = concat!(
            "data: {\"responseId\":\"resp_1\",\"modelVersion\":\"gemini-2.5-flash\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"thought\":true,\"text\":\"think \"}]}}]}\n\n",
            "data: {\"responseId\":\"resp_1\",\"modelVersion\":\"gemini-2.5-flash\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"thought\":true,\"text\":\"done\",\"thoughtSignature\":\"sig_1\"},{\"text\":\"hel\"}]}}]}\n\n",
            "data: {\"responseId\":\"resp_1\",\"modelVersion\":\"gemini-2.5-flash\",\"candidates\":[{\"index\":0,\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"lo\"},{\"functionCall\":{\"name\":\"lookup\",\"args\":{\"query\":\"rust\"}}}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":5,\"totalTokenCount\":8}}\n\n"
        );
        let stream = Box::pin(futures_util::stream::iter(vec![Ok(sse
            .as_bytes()
            .to_vec())]));

        let (raw, body) = aggregate_gemini_sse_stream(stream, None)
            .await
            .expect("aggregate gemini sse");
        let value: Value = serde_json::from_slice(&body).unwrap();

        assert_eq!(raw, sse.as_bytes());
        assert_eq!(value["responseId"], "resp_1");
        assert_eq!(value["modelVersion"], "gemini-2.5-flash");
        assert_eq!(value["candidates"][0]["finishReason"], "STOP");
        assert_eq!(value["candidates"][0]["content"]["role"], "model");
        assert_eq!(
            value["candidates"][0]["content"]["parts"][0]["text"],
            "think done"
        );
        assert_eq!(
            value["candidates"][0]["content"]["parts"][0]["thoughtSignature"],
            "sig_1"
        );
        assert_eq!(
            value["candidates"][0]["content"]["parts"][1]["text"],
            "hello"
        );
        assert_eq!(
            value["candidates"][0]["content"]["parts"][2]["functionCall"]["args"]["query"],
            "rust"
        );
        assert_eq!(value["usageMetadata"]["totalTokenCount"], 8);
    }

    async fn aggregate_gemini_tool_parts_for_test(parts: Vec<Value>) -> Value {
        let part_count = parts.len();
        let chunks = parts
            .into_iter()
            .enumerate()
            .map(|(index, part)| {
                let mut candidate =
                    json!({"index": 0, "content": {"role": "model", "parts": [part]}});
                if index + 1 == part_count {
                    candidate["finishReason"] = json!("STOP");
                }
                Ok(format!(
                    "data: {}\n\n",
                    json!({"responseId": "gemini_aggregate_fixture", "candidates": [candidate]})
                )
                .into_bytes())
            })
            .collect::<Vec<Result<Vec<u8>, String>>>();
        let (_, body) =
            aggregate_gemini_sse_stream(Box::pin(futures_util::stream::iter(chunks)), None)
                .await
                .unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_keeps_distinct_ids_for_same_name_parallel_calls() {
        let value = aggregate_gemini_tool_parts_for_test(vec![
            json!({"functionCall": {"id": "tool_a", "name": "read_file", "args": {"path": "first.txt"}}, "thoughtSignature": "signature-a"}),
            json!({"functionCall": {"id": "tool_b", "name": "read_file", "args": {"path": "second.txt"}}, "thoughtSignature": "signature-b"}),
        ]).await;
        let parts = value["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["functionCall"]["id"], "tool_a");
        assert_eq!(parts[0]["functionCall"]["args"]["path"], "first.txt");
        assert_eq!(parts[0]["thoughtSignature"], "signature-a");
        assert_eq!(parts[1]["functionCall"]["id"], "tool_b");
        assert_eq!(parts[1]["functionCall"]["args"]["path"], "second.txt");
        assert_eq!(parts[1]["thoughtSignature"], "signature-b");
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_never_deduplicates_anonymous_calls_by_name_or_arguments() {
        let call = json!({"functionCall": {"name": "read_file", "args": {"path": "same.txt"}}});
        let value = aggregate_gemini_tool_parts_for_test(vec![call.clone(), call.clone()]).await;
        assert_eq!(
            value["candidates"][0]["content"]["parts"],
            json!([call.clone(), call])
        );
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_merges_same_id_snapshots_and_preserves_call_signature() {
        let value = aggregate_gemini_tool_parts_for_test(vec![
            json!({"functionCall": {"id": "tool_a", "name": "read_file", "args": {"path": "first.txt"}}, "thoughtSignature": "signature-a"}),
            json!({"functionCall": {"id": "tool_a", "name": "read_file", "args": {"encoding": "utf8"}}}),
        ]).await;
        let parts = value["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(
            parts[0]["functionCall"]["args"],
            json!({"path": "first.txt", "encoding": "utf8"})
        );
        assert_eq!(parts[0]["thoughtSignature"], "signature-a");
    }

    #[tokio::test]
    async fn gemini_sse_aggregate_keeps_parallel_calls_with_interleaved_text() {
        let value = aggregate_gemini_tool_parts_for_test(vec![
            json!({"text": "before "}),
            json!({"functionCall": {"id": "tool_a", "name": "read_file", "args": {}}}),
            json!({"text": "between "}),
            json!({"functionCall": {"id": "tool_b", "name": "read_file", "args": {}}}),
            json!({"text": "after"}),
        ])
        .await;
        let parts = value["candidates"][0]["content"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["text"], "before between after");
        assert_eq!(parts[1]["functionCall"]["id"], "tool_a");
        assert_eq!(parts[2]["functionCall"]["id"], "tool_b");
    }

    #[test]
    fn codex_official_headers_set_originator_accept_and_session() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.meta.provider_type = Some("codex".to_string());
        let request = debug_request_with_headers(
            b"{}",
            vec![(
                "X-Codex-Turn-Metadata",
                r#"{"session_id":"session-from-turn"}"#,
            )],
        );

        let headers = build_upstream_headers(&request, &provider, None).unwrap();

        assert_eq!(
            headers.get(ACCEPT).and_then(|value| value.to_str().ok()),
            Some("text/event-stream")
        );
        assert_eq!(
            headers
                .get("originator")
                .and_then(|value| value.to_str().ok()),
            Some("ai-toolbox")
        );
        assert_eq!(
            headers
                .get("session_id")
                .and_then(|value| value.to_str().ok()),
            Some("session-from-turn")
        );
        assert_eq!(
            headers
                .get("x-codex-turn-metadata")
                .and_then(|value| value.to_str().ok()),
            Some(r#"{"session_id":"session-from-turn"}"#)
        );
    }

    #[test]
    fn codex_official_headers_preserve_client_originator_and_session() {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.meta.provider_type = Some("chatgpt-codex".to_string());
        let request = debug_request_with_headers(
            b"{}",
            vec![
                ("Originator", "codex_cli_rs"),
                ("Session_id", "client-session"),
                ("Chatgpt-Account-Id", "account-1"),
            ],
        );

        let headers = build_upstream_headers(&request, &provider, None).unwrap();

        assert_eq!(
            headers
                .get("originator")
                .and_then(|value| value.to_str().ok()),
            Some("codex_cli_rs")
        );
        assert_eq!(
            headers
                .get("session_id")
                .and_then(|value| value.to_str().ok()),
            Some("client-session")
        );
        assert_eq!(
            headers
                .get("chatgpt-account-id")
                .and_then(|value| value.to_str().ok()),
            Some("account-1")
        );
    }

    #[test]
    fn codex_chat_reasoning_config_maps_deepseek_effort_and_thinking() {
        let body = br#"{
            "model":"deepseek-reasoner",
            "reasoning_effort":"xhigh",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("deepseek".to_string()),
            codex_chat_reasoning: Some(CodexChatReasoningMeta {
                supports_thinking: Some(true),
                supports_effort: Some(true),
                thinking_param: Some("thinking".to_string()),
                effort_param: Some("reasoning_effort".to_string()),
                effort_value_mode: Some("deepseek".to_string()),
                output_format: Some("reasoning_content".to_string()),
            }),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["thinking"]["type"], "enabled");
        assert_eq!(value["reasoning_effort"], "high");

        assert_eq!(map_deepseek_reasoning_effort("minimal"), Some("low"));
        assert_eq!(map_deepseek_reasoning_effort("low"), Some("low"));
        assert_eq!(map_deepseek_reasoning_effort("medium"), Some("high"));
        assert_eq!(map_deepseek_reasoning_effort("high"), Some("high"));
        assert_eq!(map_deepseek_reasoning_effort("xhigh"), Some("high"));
        assert_eq!(map_deepseek_reasoning_effort("max"), Some("max"));
    }

    #[test]
    fn codex_chat_reasoning_config_maps_openrouter_effort_object() {
        let body = br#"{
            "model":"openrouter/model",
            "reasoning_effort":"max",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("openrouter".to_string()),
            reasoning_field: Some("reasoning".to_string()),
            codex_chat_reasoning: Some(CodexChatReasoningMeta {
                supports_thinking: Some(true),
                supports_effort: Some(true),
                thinking_param: Some("none".to_string()),
                effort_param: Some("reasoning.effort".to_string()),
                effort_value_mode: Some("openrouter".to_string()),
                output_format: Some("auto".to_string()),
            }),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert!(value.get("reasoning_effort").is_none());
        assert!(value.get("thinking").is_none());
        assert_eq!(value["reasoning"]["effort"], "xhigh");
    }

    #[test]
    fn codex_chat_reasoning_config_strips_effort_for_thinking_only_provider() {
        let body = br#"{
            "model":"qwen3-coder",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("dashscope".to_string()),
            codex_chat_reasoning: Some(CodexChatReasoningMeta {
                supports_thinking: Some(true),
                supports_effort: Some(false),
                thinking_param: Some("enable_thinking".to_string()),
                effort_param: Some("none".to_string()),
                effort_value_mode: None,
                output_format: Some("reasoning_content".to_string()),
            }),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["enable_thinking"], true);
    }

    #[test]
    fn codex_chat_reasoning_infers_deepseek_without_explicit_meta() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "reasoning_effort":"xhigh",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("deepseek".to_string()),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["thinking"]["type"], "enabled");
        assert_eq!(value["reasoning_effort"], "high");

        assert_eq!(map_deepseek_reasoning_effort("minimal"), Some("low"));
        assert_eq!(map_deepseek_reasoning_effort("low"), Some("low"));
        assert_eq!(map_deepseek_reasoning_effort("medium"), Some("high"));
        assert_eq!(map_deepseek_reasoning_effort("high"), Some("high"));
        assert_eq!(map_deepseek_reasoning_effort("xhigh"), Some("high"));
        assert_eq!(map_deepseek_reasoning_effort("max"), Some("max"));
    }

    #[test]
    fn codex_chat_reasoning_custom_deepseek_model_does_not_infer_provider_compat() {
        let body = br#"{
            "model":"deepseek-v4-flash",
            "reasoning_effort":"xhigh",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("custom".to_string()),
            api_format: Some("openai_chat".to_string()),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert!(value.get("thinking").is_none());
        assert!(value.get("reasoning_effort").is_none());
    }

    #[test]
    fn codex_chat_reasoning_infers_openrouter_platform_before_model() {
        let body = br#"{
            "model":"deepseek/deepseek-chat-v3.1",
            "reasoning_effort":"max",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("openrouter".to_string()),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert!(value.get("thinking").is_none());
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["reasoning"]["effort"], "xhigh");
    }

    #[test]
    fn codex_chat_reasoning_custom_qwen_model_does_not_infer_provider_compat() {
        let body = br#"{
            "model":"qwen3-coder",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("custom-openai".to_string()),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert!(value.get("enable_thinking").is_none());
        assert!(value.get("reasoning_effort").is_none());
    }

    #[test]
    fn codex_chat_reasoning_custom_provider_model_names_do_not_infer_provider_compat() {
        for (model, provider_specific_fields) in [
            (
                "MiniMax-M2.7",
                ["reasoning_split", "thinking", "enable_thinking"],
            ),
            (
                "mimo-v2.5-pro",
                ["thinking", "reasoning_split", "enable_thinking"],
            ),
            (
                "kimi-k2.7-code",
                ["thinking", "reasoning_split", "enable_thinking"],
            ),
        ] {
            let body = format!(
                r#"{{
                    "model":"{model}",
                    "reasoning_effort":"high",
                    "messages":[{{"role":"user","content":"hi"}}]
                }}"#
            );
            let meta = ProviderGatewayMeta {
                provider_type: Some("custom-openai".to_string()),
                api_format: Some("openai_chat".to_string()),
                ..ProviderGatewayMeta::default()
            };

            let converted = apply_outbound_adapter_compat_for_provider(
                body.into_bytes(),
                None,
                AiProtocol::OpenAiChat,
                Some(&meta),
            )
            .unwrap();
            let value: Value = serde_json::from_slice(&converted).unwrap();

            for field in provider_specific_fields {
                assert!(value.get(field).is_none(), "{model} should not set {field}");
            }
            assert!(
                value.get("reasoning_effort").is_none(),
                "{model} should not preserve generic reasoning_effort"
            );
        }
    }

    #[test]
    fn custom_chat_provider_preserve_reasoning_effort_opt_in_controls_effort() {
        let body = br#"{
            "model":"custom-relay-model",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let base_meta = ProviderGatewayMeta {
            provider_type: Some("custom".to_string()),
            api_format: Some("openai_chat".to_string()),
            ..ProviderGatewayMeta::default()
        };

        // No opt-in: the generic third-party Chat cleanup still strips the field.
        let stripped = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&base_meta),
        )
        .unwrap();
        let stripped: Value = serde_json::from_slice(&stripped).unwrap();
        assert!(stripped.get("reasoning_effort").is_none());

        // Opt-in: the client's explicit effort is forwarded verbatim (issue #412).
        let mut enabled_meta = base_meta.clone();
        enabled_meta.preserve_reasoning_effort = Some(true);
        let kept = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&enabled_meta),
        )
        .unwrap();
        let kept: Value = serde_json::from_slice(&kept).unwrap();
        assert_eq!(kept["reasoning_effort"], "high");

        // Explicit opt-out wins even when the model name looks reasoning-capable.
        let mut disabled_meta = base_meta;
        disabled_meta.preserve_reasoning_effort = Some(false);
        let disabled = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&disabled_meta),
        )
        .unwrap();
        let disabled: Value = serde_json::from_slice(&disabled).unwrap();
        assert!(disabled.get("reasoning_effort").is_none());
    }

    #[test]
    fn codex_chat_reasoning_explicit_meta_overrides_inference() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("custom-openai".to_string()),
            codex_chat_reasoning: Some(CodexChatReasoningMeta {
                supports_thinking: Some(true),
                supports_effort: Some(false),
                thinking_param: Some("enable_thinking".to_string()),
                effort_param: Some("none".to_string()),
                effort_value_mode: None,
                output_format: Some("reasoning_content".to_string()),
            }),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value: Value = serde_json::from_slice(&converted).unwrap();

        assert_eq!(value["enable_thinking"], true);
        assert!(value.get("thinking").is_none());
        assert!(value.get("reasoning_effort").is_none());
    }

    #[test]
    fn provider_body_compat_deepseek_chat_rewrites_json_schema_thinking_and_custom_tools() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "reasoning_effort":"medium",
            "response_format":{
                "type":"json_schema",
                "json_schema":{"name":"answer","schema":{"type":"object"}}
            },
            "messages":[
                {"role":"user","content":"hi"},
                {
                    "role":"assistant",
                    "content":"plain reply",
                    "reasoning_content":"plain hidden reasoning",
                    "reasoning":"plain hidden reasoning"
                },
                {
                    "role":"assistant",
                    "content":null,
                    "tool_calls":[
                        {
                            "id":"call_custom",
                            "type":"responses_custom_tool",
                            "function":{"name":""},
                            "response_custom_tool_call":{"call_id":"call_custom","name":"patch","input":"x"}
                        },
                        {
                            "id":"call_empty_args",
                            "type":"function",
                            "function":{"name":"exec_command","arguments":""}
                        },
                        {
                            "id":"call_fn",
                            "type":"function",
                            "function":{"name":"lookup","arguments":"{}"}
                        }
                    ]
                },
                {"role":"tool","tool_call_id":"call_custom","content":"patched"}
            ],
            "tools":[
                {"type":"responses_custom_tool","function":{"name":"patch"},"response_custom_tool":{"name":"patch"}},
                {"type":"function","function":{"name":"lookup","parameters":{"type":"object"}}}
            ],
            "tool_choice":"auto"
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "deepseek",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["response_format"]["type"], "json_object");
        assert!(value["response_format"].get("json_schema").is_none());
        assert_eq!(value["thinking"]["type"], "enabled");
        assert_eq!(value["reasoning_effort"], "high");
        assert_eq!(value["tools"].as_array().unwrap().len(), 1);
        assert_eq!(value["tools"][0]["type"], "function");
        assert_eq!(
            value["messages"][2]["tool_calls"].as_array().unwrap().len(),
            2
        );
        assert_eq!(
            value["messages"][2]["tool_calls"][0]["id"],
            "call_empty_args"
        );
        assert_eq!(
            value["messages"][2]["tool_calls"][0]["function"]["arguments"],
            "{}"
        );
        assert_eq!(value["messages"][2]["tool_calls"][1]["id"], "call_fn");
        assert!(value["messages"][1].get("reasoning_content").is_none());
        assert!(value["messages"][1].get("reasoning").is_none());
        assert_eq!(value["messages"][2]["reasoning_content"], "tool call");
        assert!(value["messages"][2].get("reasoning").is_none());
        assert_eq!(value["messages"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn provider_body_compat_openai_chat_applies_reasoning_field_policy() {
        let body = br#"{
            "model":"openrouter/deepseek-reasoner",
            "messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"ok","reasoning_content":"hidden"},
                {"role":"assistant","content":"ok","reasoning":"alternate"}
            ]
        }"#;
        let meta = ProviderGatewayMeta {
            provider_type: Some("openrouter".to_string()),
            ..ProviderGatewayMeta::default()
        };

        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&converted).unwrap();
        assert!(value["messages"][1].get("reasoning_content").is_none());
        assert_eq!(value["messages"][1]["reasoning"], "hidden");
        assert!(value["messages"][2].get("reasoning_content").is_none());
        assert_eq!(value["messages"][2]["reasoning"], "alternate");

        let meta = ProviderGatewayMeta {
            reasoning_field: Some("none".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&converted).unwrap();
        assert!(value["messages"][1].get("reasoning_content").is_none());
        assert!(value["messages"][1].get("reasoning").is_none());
        assert!(value["messages"][2].get("reasoning_content").is_none());
        assert!(value["messages"][2].get("reasoning").is_none());

        let meta = ProviderGatewayMeta {
            reasoning_field: Some("all".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let converted = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&converted).unwrap();
        assert_eq!(value["messages"][1]["reasoning_content"], "hidden");
        assert_eq!(value["messages"][1]["reasoning"], "hidden");
        assert_eq!(value["messages"][2]["reasoning_content"], "alternate");
        assert_eq!(value["messages"][2]["reasoning"], "alternate");
    }

    #[test]
    fn provider_pipeline_runs_outbound_adapter_middleware() {
        let meta = ProviderGatewayMeta {
            reasoning_field: Some("reasoning".to_string()),
            ..ProviderGatewayMeta::default()
        };
        let pipeline_context = build_pipeline_context(Some(&meta), AiProtocol::OpenAiChat);
        let mut body = json!({
            "model": "openrouter/deepseek-reasoner",
            "messages": [
                {"role": "assistant", "content": "ok", "reasoning_content": "hidden"}
            ]
        });

        let pipeline = build_provider_pipeline(Some(&meta), None, AiProtocol::OpenAiChat, false);
        pipeline
            .run_outbound_body(&mut body, &pipeline_context)
            .unwrap();

        assert!(body["messages"][0].get("reasoning_content").is_none());
        assert_eq!(body["messages"][0]["reasoning"], "hidden");
    }

    #[test]
    fn provider_body_compat_openrouter_moves_reasoning_effort_to_reasoning_object() {
        let body = br#"{
            "model":"openrouter/deepseek-reasoner",
            "reasoning_effort":"max",
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "openrouter",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["reasoning"]["effort"], "xhigh");

        let body = br#"{
            "model":"openrouter/deepseek-reasoner",
            "reasoning_effort":"disabled",
            "reasoning":{"exclude":false},
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "open-router",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["reasoning"]["effort"], "none");
        assert_eq!(value["reasoning"]["exclude"], false);
    }

    #[test]
    fn provider_body_compat_zai_chat_moves_metadata_and_forces_auto_tool_choice() {
        let body = br#"{
            "model":"glm-4.7",
            "reasoning_effort":"none",
            "metadata":{"user_id":"user-1","request_id":"req-1","ignored":"x"},
            "response_format":{"type":"json_schema","json_schema":{"name":"x","schema":{}}},
            "tool_choice":{"type":"function","function":{"name":"lookup"}},
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "zhipu",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("metadata").is_none());
        assert_eq!(value["user_id"], "user-1");
        assert_eq!(value["request_id"], "req-1");
        assert_eq!(value["tool_choice"], "auto");
        assert_eq!(value["thinking"]["type"], "disabled");
        assert_eq!(value["response_format"]["type"], "json_object");
        assert!(value["response_format"].get("json_schema").is_none());

        let body = br#"{
            "model":"glm-4.7",
            "metadata":{"user_id":"user-1"},
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "glm",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(value["request_id"]
            .as_str()
            .is_some_and(|request_id| request_id.starts_with("req_")));
    }

    #[test]
    fn provider_body_compat_zai_anthropic_clamps_user_id_length() {
        // Claude Code sends a ~150-char JSON blob as metadata.user_id; GLM's
        // anthropic endpoint rejects anything outside 6-128 chars (error 1214).
        let long_user_id = "x".repeat(150);
        let body = format!(
            r#"{{"model":"glm-4.7","metadata":{{"user_id":"{long_user_id}"}},"messages":[{{"role":"user","content":"hi"}}]}}"#
        );
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.into_bytes(),
            None,
            AiProtocol::AnthropicMessages,
            "glm",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let user_id = value["metadata"]["user_id"].as_str().expect("user_id");
        assert_eq!(user_id.chars().count(), 128);
        assert!(user_id.chars().all(|c| c == 'x'));

        // Valid length is preserved verbatim.
        let body = br#"{"model":"glm-4.7","metadata":{"user_id":"user-123"},"messages":[{"role":"user","content":"hi"}]}"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::AnthropicMessages,
            "zhipu",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["metadata"]["user_id"], "user-123");

        // Too short (<6) is dropped so the upstream doesn't reject it.
        let body = br#"{"model":"glm-4.7","metadata":{"user_id":"abc","request_id":"r1"},"messages":[{"role":"user","content":"hi"}]}"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::AnthropicMessages,
            "zai",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(value["metadata"].get("user_id").is_none());
        // Other metadata keys are untouched.
        assert_eq!(value["metadata"]["request_id"], "r1");
    }

    #[test]
    fn provider_body_compat_doubao_chat_extracts_metadata_and_generates_request_id() {
        let body = br#"{
            "model":"doubao-seed-code",
            "reasoning_effort":"high",
            "metadata":{"user_id":"user-1"},
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "doubao",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("metadata").is_none());
        assert_eq!(value["user_id"], "user-1");
        assert_eq!(value["thinking"]["type"], "enabled");
        assert!(value.get("reasoning_effort").is_none());
        assert!(value["request_id"]
            .as_str()
            .is_some_and(|request_id| request_id.starts_with("req_")));

        let body = br#"{
            "model":"doubao-seed-code",
            "reasoning_effort":"none",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "doubao-seed",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["thinking"]["type"], "disabled");
        assert!(value.get("reasoning_effort").is_none());
    }

    #[test]
    fn provider_body_compat_xai_chat_strips_model_specific_unsupported_fields() {
        let body = br#"{
            "model":"grok-4",
            "reasoning_effort":"high",
            "presence_penalty":0.1,
            "frequency_penalty":0.2,
            "stop":["END"],
            "temperature":0.5,
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "grok",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("reasoning_effort").is_none());
        assert!(value.get("presence_penalty").is_none());
        assert!(value.get("frequency_penalty").is_none());
        assert!(value.get("stop").is_none());
        assert_eq!(value["temperature"], 0.5);
    }

    #[test]
    fn provider_body_compat_xai_chat_strips_grok_45_and_prefixed_model_ids() {
        for model in ["grok-4.5", "xai/grok-4.5", "XAI/Grok-4.5"] {
            let body = format!(
                r#"{{
                    "model":"{model}",
                    "reasoning_effort":"high",
                    "presence_penalty":0.1,
                    "frequency_penalty":0.2,
                    "stop":["END"],
                    "temperature":0.5,
                    "messages":[{{"role":"user","content":"hi"}}]
                }}"#
            );
            let body = apply_outbound_adapter_compat_for_provider_type(
                body.into_bytes(),
                None,
                AiProtocol::OpenAiChat,
                "xai",
            )
            .unwrap();
            let value = serde_json::from_slice::<Value>(&body).unwrap();
            assert!(
                value.get("reasoning_effort").is_none(),
                "model={model} should strip reasoning_effort"
            );
            assert!(
                value.get("presence_penalty").is_none(),
                "model={model} should strip presence_penalty"
            );
            assert!(
                value.get("frequency_penalty").is_none(),
                "model={model} should strip frequency_penalty"
            );
            assert!(
                value.get("stop").is_none(),
                "model={model} should strip stop"
            );
            assert_eq!(value["temperature"], 0.5);
        }
    }

    #[test]
    fn provider_body_compat_deepseek_chat_preserves_reasoning_with_tool_calls_and_strips_without() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "messages":[
                {"role":"user","content":"hi"},
                {
                    "role":"assistant",
                    "content":"plain",
                    "reasoning_content":"must strip without tools",
                    "reasoning":"must strip without tools"
                },
                {
                    "role":"assistant",
                    "content":null,
                    "reasoning_content":"keep this",
                    "reasoning":"also present",
                    "tool_calls":[
                        {
                            "id":"call_1",
                            "type":"function",
                            "function":{"name":"lookup","arguments":"{}"}
                        }
                    ]
                }
            ]
        }"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "deepseek",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(value["messages"][1].get("reasoning_content").is_none());
        assert!(value["messages"][1].get("reasoning").is_none());
        assert_eq!(value["messages"][2]["reasoning_content"], "keep this");
        assert!(value["messages"][2].get("reasoning").is_none());
    }

    #[test]
    fn provider_body_compat_deepseek_chat_skips_thinking_when_no_reasoning_effort() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "deepseek",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert!(
            value.get("thinking").is_none(),
            "no reasoning intent must not inject thinking.enabled"
        );
    }

    #[test]
    fn provider_body_compat_deepseek_chat_injects_thinking_when_reasoning_effort_present() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;
        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "deepseek",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        assert_eq!(value["thinking"]["type"], "enabled");
    }

    #[test]
    fn xai_stream_filter_drops_empty_delta_chunks() {
        let mut filter = XaiChatStreamFilterState::default();
        let chunks = filter.push_chunk(
            br#"data: {"id":"role_1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}

data: {"id":"empty_1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":null}]}

data: {"id":"content_1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":null}]}

data: {"id":"finish_1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

data: {"id":"usage_1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}

data: [DONE]

"#,
        );
        let output = String::from_utf8(
            chunks
                .iter()
                .flat_map(|chunk| chunk.iter().copied())
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let values = sse_json_values(chunks);

        assert!(!output.contains("empty_1"));
        assert!(output.contains("role_1"));
        assert!(output.contains("content_1"));
        assert!(output.contains("finish_1"));
        assert!(output.contains("usage_1"));
        assert!(output.contains("[DONE]"));
        assert_eq!(values.len(), 4);
    }

    #[test]
    fn provider_body_compat_longcat_chat_forces_message_content_arrays() {
        let body = br#"{
            "model":"longcat-flash",
            "messages":[
                {"role":"system","content":"rules"},
                {"role":"user","content":null},
                {"role":"assistant","content":{"type":"text","text":"ok"}},
                {"role":"user","content":42}
            ]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "longcat",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["messages"][0]["content"][0]["text"], "rules");
        assert_eq!(value["messages"][1]["content"][0]["text"], "");
        assert_eq!(value["messages"][2]["content"][0]["type"], "text");
        assert_eq!(value["messages"][2]["content"][0]["text"], "ok");
        assert_eq!(value["messages"][3]["content"][0]["text"], "42");
    }

    #[test]
    fn provider_body_compat_bailian_chat_merges_consecutive_tool_call_messages() {
        let body = br#"{
            "model":"qwen3-coder",
            "messages":[
                {"role":"user","content":"use tools"},
                {"role":"assistant","content":null,"tool_calls":[{"id":"call_a","type":"function","function":{"name":"a","arguments":"{}"}}]},
                {"role":"assistant","content":"","tool_calls":[{"id":"call_b","type":"function","function":{"name":"b","arguments":"{}"}}]},
                {"role":"assistant","content":"done","tool_calls":[{"id":"call_c","type":"function","function":{"name":"c","arguments":"{}"}}]}
            ]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "bailian",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["tool_calls"].as_array().unwrap().len(), 2);
        assert_eq!(messages[1]["tool_calls"][0]["id"], "call_a");
        assert_eq!(messages[1]["tool_calls"][1]["id"], "call_b");
        assert_eq!(messages[2]["content"], "done");
        assert_eq!(messages[2]["tool_calls"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn provider_body_compat_bailian_keeps_tool_call_messages_with_side_effect_fields() {
        let body = br#"{
            "model":"qwen3-coder",
            "messages":[
                {"role":"assistant","content":null,"message_index":1,"tool_calls":[{"id":"call_a","type":"function","function":{"name":"a","arguments":"{}"}}]},
                {"role":"assistant","content":null,"tool_calls":[{"id":"call_b","type":"function","function":{"name":"b","arguments":"{}"}}]}
            ]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            "aliyun",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let messages = value["messages"].as_array().unwrap();

        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["message_index"], 1);
        assert_eq!(messages[0]["tool_calls"][0]["id"], "call_a");
        assert_eq!(messages[1]["tool_calls"][0]["id"], "call_b");
    }

    #[test]
    fn bailian_stream_filter_buffers_text_after_tool_calls_until_finish() {
        let mut filter = BailianChatStreamFilterState::default();
        let out = filter.push_chunk(
            br#"data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"qwen3","choices":[{"index":0,"delta":{"role":"assistant"}}]}

data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"qwen3","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"README.md\"}"}}]}}]}

data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"qwen3","choices":[{"index":0,"delta":{"content":"text after tool"}}]}

data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"qwen3","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

"#,
        );
        let values = sse_json_values(out);

        assert_eq!(values.len(), 5);
        assert_eq!(
            values[1]["choices"][0]["delta"]["tool_calls"][0]["id"],
            "call_1"
        );
        assert!(values[2]["choices"][0]["delta"].get("content").is_none());
        assert_eq!(
            values[3]["choices"][0]["delta"]["content"],
            "text after tool"
        );
        assert_eq!(values[4]["choices"][0]["finish_reason"], "tool_calls");
    }

    #[test]
    fn bailian_stream_filter_drops_duplicate_empty_tool_arguments() {
        let mut filter = BailianChatStreamFilterState::default();
        let out = filter.push_chunk(
            br#"data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"qwen3","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"README.md\"}"}}]}}]}

data: {"id":"chatcmpl_1","object":"chat.completion.chunk","model":"qwen3","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{}"}}]}}]}

"#,
        );
        let values = sse_json_values(out);

        assert_eq!(
            values[0]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"README.md\"}"
        );
        assert_eq!(
            values[1]["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            ""
        );
    }

    fn sse_json_values(chunks: Vec<Vec<u8>>) -> Vec<Value> {
        chunks
            .into_iter()
            .filter_map(|chunk| {
                let text = String::from_utf8(chunk).ok()?;
                let data = sse_data_payload(&text)?;
                serde_json::from_str::<Value>(&data).ok()
            })
            .collect()
    }

    #[test]
    fn provider_body_compat_anthropic_reasoning_vendor_normalizes_tool_thinking_history() {
        let body = br#"{
            "model":"kimi-for-coding",
            "messages":[
                {
                    "role":"assistant",
                    "content":[
                        {"type":"tool_use","id":"call_a","name":"read","input":{}}
                    ]
                },
                {
                    "role":"assistant",
                    "content":[
                        {"type":"redacted_thinking","data":"opaque"},
                        {"type":"tool_use","id":"call_b","name":"write","input":{}}
                    ]
                },
                {
                    "role":"assistant",
                    "content":[
                        {"type":"thinking","thinking":"Need to inspect.","signature":"sig"},
                        {"type":"tool_use","id":"call_c","name":"grep","input":{}}
                    ]
                }
            ]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::AnthropicMessages,
            "moonshot",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["messages"][0]["content"][0]["type"], "thinking");
        assert_eq!(value["messages"][0]["content"][0]["thinking"], "tool call");
        assert_eq!(value["messages"][1]["content"][0]["type"], "thinking");
        assert_eq!(
            value["messages"][1]["content"][0]["thinking"],
            "[redacted thinking]"
        );
        assert_eq!(
            value["messages"][2]["content"][0]["thinking"],
            "Need to inspect."
        );
        assert!(value["messages"][2]["content"][0]
            .get("signature")
            .is_none());
    }

    #[test]
    fn provider_body_compat_deepseek_anthropic_disabled_thinking_strips_effort_fields() {
        let body = br#"{
            "model":"deepseek-v4-pro",
            "thinking":{"type":"disabled"},
            "output_config":{"effort":"max","temperature":0.2},
            "reasoning_effort":"high",
            "messages":[{"role":"user","content":"hi"}]
        }"#;

        let body = apply_outbound_adapter_compat_for_provider_type(
            body.to_vec(),
            None,
            AiProtocol::AnthropicMessages,
            "deepseek",
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["thinking"]["type"], "disabled");
        assert!(value.get("reasoning_effort").is_none());
        assert_eq!(value["output_config"]["temperature"], 0.2);
        assert!(value["output_config"].get("effort").is_none());
    }

    #[test]
    fn thinking_signature_rectifier_strips_top_level_messages_only() {
        let request = debug_request(
            br#"{
                "model":"claude-sonnet-4-6",
                "thinking":{"type":"enabled"},
                "metadata":{
                    "messages":[
                        {
                            "content":[
                                {"type":"thinking","thinking":"business data","signature":"keep-me"}
                            ]
                        }
                    ]
                },
                "messages":[
                    {
                        "role":"user",
                        "content":[
                            {
                                "type":"tool_result",
                                "content":{
                                    "messages":[
                                        {
                                            "content":[
                                                {"type":"thinking","thinking":"tool data","signature":"keep-tool"}
                                            ]
                                        }
                                    ]
                                },
                                "signature":"strip-direct"
                            }
                        ]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "claude-sonnet-4-6",
            "deepseek-chat",
            true,
            false,
            GatewayCliKey::Claude,
            AiProtocol::AnthropicMessages,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert!(value.get("thinking").is_none());
        assert_eq!(
            value
                .pointer("/metadata/messages/0/content/0/signature")
                .and_then(Value::as_str),
            Some("keep-me")
        );
        assert_eq!(
            value
                .pointer("/messages/0/content/0/content/messages/0/content/0/signature")
                .and_then(Value::as_str),
            Some("keep-tool")
        );
        assert!(value.pointer("/messages/0/content/0/signature").is_none());
    }

    #[test]
    fn thinking_signature_rectifier_rebuilds_converted_body_after_matching_error() {
        let request = debug_request(
            br#"{
                "model":"gpt-5",
                "thinking":{"type":"enabled","budget_tokens":1024},
                "output_config":{"effort":"high"},
                "messages":[
                    {
                        "role":"assistant",
                        "content":[
                            {"type":"thinking","thinking":"hidden","signature":"sig-a"},
                            {"type":"text","text":"visible","signature":"sig-b"}
                        ]
                    }
                ]
            }"#,
        );
        let route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let conversion_route = Some(ConversionRoute::new(
            AiProtocol::AnthropicMessages,
            AiProtocol::OpenAiResponses,
        ));
        let original_body = build_upstream_body(
            &request,
            "gpt-5",
            "gpt-5",
            false,
            false,
            GatewayCliKey::Claude,
            AiProtocol::OpenAiResponses,
            conversion_route,
            false,
        )
        .unwrap();
        let rectified_body = build_retry_upstream_body(
            &request,
            "gpt-5",
            "gpt-5",
            true,
            false,
            &route,
            Some(AiProtocol::AnthropicMessages),
            AiProtocol::OpenAiResponses,
            conversion_route,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
            &original_body,
        )
        .unwrap()
        .expect("thinking/signature cleanup should change converted body");
        let rectified_body = rectified_body.body;
        let original = serde_json::from_slice::<Value>(&original_body).unwrap();
        let rectified = serde_json::from_slice::<Value>(&rectified_body).unwrap();

        assert_eq!(original["reasoning"]["effort"], "high");
        assert_eq!(rectified["reasoning"]["effort"], "high");
        assert!(
            original.to_string().contains("hidden"),
            "normal conversion should preserve thinking text"
        );
        assert!(
            !rectified.to_string().contains("hidden"),
            "rectifier retry should remove thinking text"
        );
        assert!(
            !rectified.to_string().contains("sig-a"),
            "rectifier retry should remove thinking signatures"
        );
        assert!(rectified.to_string().contains("visible"));
    }

    #[test]
    fn thinking_signature_rectifier_matches_only_thinking_signature_errors() {
        assert!(should_rectify_thinking_signature(
            400,
            br#"{"error":{"message":"Invalid 'signature' in 'thinking' block"}}"#
        ));
        assert!(should_rectify_thinking_signature(
            400,
            br#"{"detail":"Expected `thinking` or `redacted_thinking`, but found `tool_use`"}"#
        ));
        assert!(should_rectify_thinking_signature(
            400,
            br#"{"base_resp":{"status_msg":"Thought signature is not valid"}}"#
        ));

        assert!(!should_rectify_thinking_signature(
            400,
            br#"{"error":{"message":"Invalid JSON schema: strict must be a boolean"}}"#
        ));
        assert!(!should_rectify_thinking_signature(
            500,
            br#"{"error":{"message":"Invalid 'signature' in 'thinking' block"}}"#
        ));
    }

    #[test]
    fn responses_encrypted_content_rectifier_matches_only_verification_errors() {
        assert!(should_rectify_responses_encrypted_content(
            400,
            br#"{"error":{"message":"The encrypted content gAAAA... could not be verified. Reason: Encrypted content could not be decrypted or parsed."}}"#
        ));
        assert!(should_rectify_responses_encrypted_content(
            400,
            r#"{"error":{"message":"无法验证请求中的加密内容","type":"invalid_request_error","code":"invalid_encrypted_content"}}"#.as_bytes()
        ));
        assert!(should_rectify_responses_encrypted_content(
            400,
            r#"{"message":"暗号化された内容を検証できません","code":"invalid_encrypted_content"}"#
                .as_bytes()
        ));
        assert!(should_rectify_responses_encrypted_content(
            422,
            br#"{"error":{"message":"invalid request field","param":"encrypted_content"}}"#
        ));
        assert!(should_rectify_responses_encrypted_content(
            422,
            br#"{"detail":"encrypted_content could not be decrypted"}"#
        ));

        assert!(!should_rectify_responses_encrypted_content(
            400,
            r#"{"error":{"message":"当前模型 gpt-5.6-sol 负载已经达到上限，请稍后重试","type":"new_api_error","code":"get_channel_failed"}}"#.as_bytes()
        ));
        assert!(!should_rectify_responses_encrypted_content(
            400,
            r#"{"error":{"message":"请求无效","type":"invalid_request_error"}}"#.as_bytes()
        ));
        assert!(!should_rectify_responses_encrypted_content(
            400,
            br#"{"error":{"message":"Invalid JSON schema: strict must be a boolean"}}"#
        ));
        assert!(!should_rectify_responses_encrypted_content(
            500,
            br#"{"error":{"message":"The encrypted content could not be verified"}}"#
        ));
    }

    #[test]
    fn responses_encrypted_content_rectifier_removes_only_encrypted_reasoning_items() {
        let body = br#"{
            "model":"gpt-5.6-sol",
            "store":false,
            "include":["reasoning.encrypted_content","file_search_call.results"],
            "reasoning":{"effort":"xhigh","summary":"detailed"},
            "input":[
                {"type":"message","role":"user","content":[{"type":"input_text","text":"inspect"}]},
                {"type":"reasoning","summary":[{"type":"summary_text","text":"private plan"}],"encrypted_content":"gAAAA-old"},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"visible"}]},
                {"type":"reasoning","summary":[{"type":"summary_text","text":"public summary only"}]},
                {"type":"reasoning","summary":[],"encrypted_content":"   "},
                {"type":"function_call","call_id":"call_1","name":"shell","arguments":"{}"},
                {"type":"function_call_output","call_id":"call_1","output":"ok"},
                {"type":"custom_tool_call","call_id":"custom_1","name":"apply_patch","input":"patch"},
                {"type":"custom_tool_call_output","call_id":"custom_1","output":"done"}
            ]
        }"#;

        let rectified = build_responses_encrypted_content_rectified_body(body, false)
            .unwrap()
            .expect("encrypted reasoning should be removed");
        let value = serde_json::from_slice::<Value>(&rectified).unwrap();
        let input = value["input"].as_array().unwrap();

        assert_eq!(input.len(), 8);
        assert_eq!(input[0]["type"], "message");
        assert_eq!(input[1]["type"], "message");
        assert_eq!(input[1]["content"][0]["text"], "visible");
        assert_eq!(input[2]["type"], "reasoning");
        assert_eq!(input[2]["summary"][0]["text"], "public summary only");
        assert_eq!(input[3]["type"], "reasoning");
        assert_eq!(input[3]["encrypted_content"], "   ");
        assert_eq!(input[4]["type"], "function_call");
        assert_eq!(input[5]["type"], "function_call_output");
        assert_eq!(input[6]["type"], "custom_tool_call");
        assert_eq!(input[7]["type"], "custom_tool_call_output");
        assert_eq!(value["store"], false);
        assert_eq!(
            value["include"],
            json!(["reasoning.encrypted_content", "file_search_call.results"])
        );
        assert_eq!(value["reasoning"]["effort"], "xhigh");
        assert_eq!(value["reasoning"]["summary"], "detailed");
        assert!(!value.to_string().contains("private plan"));
        assert!(!value.to_string().contains("gAAAA-old"));
    }

    #[test]
    fn responses_encrypted_content_negative_cache_filters_only_rejected_provider_ciphers() {
        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        let provider = provider_for_cli(GatewayCliKey::Codex);
        let rejected_body = serde_json::to_vec(&json!({
            "input": [{"type":"reasoning","encrypted_content":"cipher-old"}]
        }))
        .unwrap();
        context.side_stores.remember_rejected_responses_ciphers(
            provider_config_identity(&provider),
            &rejected_body,
            "encrypted_content could not be decrypted",
        );

        let mut next_body = serde_json::to_vec(&json!({
            "model":"gpt-5",
            "input":[
                {"type":"reasoning","encrypted_content":"cipher-old"},
                {"type":"reasoning","encrypted_content":"cipher-new"},
                {"type":"reasoning","summary":[{"type":"summary_text","text":"keep"}]},
                {"type":"message","role":"user","content":"hello"}
            ]
        }))
        .unwrap();
        assert_eq!(
            strip_known_invalid_responses_ciphers(&context, &provider, &mut next_body).unwrap(),
            1
        );
        let next_value = serde_json::from_slice::<Value>(&next_body).unwrap();
        assert_eq!(next_value["input"].as_array().unwrap().len(), 3);
        assert_eq!(next_value["input"][0]["encrypted_content"], "cipher-new");
        assert_eq!(next_value["input"][1]["type"], "reasoning");
        assert_eq!(next_value["input"][2]["type"], "message");

        let mut other_provider = provider.clone();
        other_provider.id = "provider-b".to_string();
        let mut other_body = rejected_body.clone();
        assert_eq!(
            strip_known_invalid_responses_ciphers(&context, &other_provider, &mut other_body)
                .unwrap(),
            0
        );

        let mut reconfigured_provider = provider.clone();
        reconfigured_provider.base_url = "https://other.example.com/v1".to_string();
        let mut reconfigured_body = rejected_body;
        assert_eq!(
            strip_known_invalid_responses_ciphers(
                &context,
                &reconfigured_provider,
                &mut reconfigured_body,
            )
            .unwrap(),
            0
        );
    }

    /// The log label is the only place a user can tell which side wrote the
    /// `compaction` item, so each way of serving a compaction turn has to map to
    /// exactly one value.
    #[test]
    fn every_compaction_mode_reports_which_side_wrote_the_item() {
        use RemoteCompactionCompat::{Fallback, Passthrough, ReplayCapsules, Summarize};

        assert_eq!(
            compaction_mode_label(Passthrough, true, false).as_deref(),
            Some(COMPACTION_MODE_NATIVE)
        );
        assert_eq!(
            compaction_mode_label(Fallback, false, false).as_deref(),
            Some(COMPACTION_MODE_FALLBACK)
        );
        // A converted target that was never offered the trigger.
        assert_eq!(
            compaction_mode_label(Summarize, false, false).as_deref(),
            Some(COMPACTION_MODE_SIMULATED)
        );
        // An ordinary turn, and a replay, carry no label at all.
        assert_eq!(
            compaction_mode_label(RemoteCompactionCompat::None, false, false),
            None
        );
        assert_eq!(compaction_mode_label(ReplayCapsules, false, false), None);
    }

    /// Codex's local checkpoint compaction is an ordinary `/responses` turn the
    /// Gateway must not rewrite, but the list still says what the turn was.
    ///
    /// The v2 shape always wins: a turn carrying both the trigger and the
    /// metadata is a real v2 turn, and collapsing it into "local" would hide
    /// which side wrote the item.
    #[test]
    fn a_local_compaction_turn_is_labelled_without_being_rewritten() {
        use RemoteCompactionCompat::{Passthrough, ReplayCapsules, Summarize};

        assert_eq!(
            compaction_mode_label(RemoteCompactionCompat::None, false, true).as_deref(),
            Some(COMPACTION_MODE_LOCAL)
        );
        assert_eq!(
            compaction_mode_label(Passthrough, true, true).as_deref(),
            Some(COMPACTION_MODE_NATIVE)
        );
        assert_eq!(
            compaction_mode_label(Summarize, false, true).as_deref(),
            Some(COMPACTION_MODE_SIMULATED)
        );
        // Replaying a capsule says what the *history* holds, not what the turn
        // is. Codex keeps `Compaction` items, so a local compaction whose
        // earlier summary this Gateway sealed still replays one — it is a local
        // compaction all the same, and the label has to survive.
        assert_eq!(
            compaction_mode_label(ReplayCapsules, false, true).as_deref(),
            Some(COMPACTION_MODE_LOCAL)
        );
        // Replaying without the metadata is an ordinary turn: nothing was
        // observed, so nothing is claimed.
        assert_eq!(compaction_mode_label(ReplayCapsules, false, false), None);
    }

    /// A configuration that refused a native turn is not offered one again in
    /// this process, so the wasted request is paid once instead of always. The
    /// memory is keyed by configuration, so a different provider — or the same
    /// provider moved to another base URL — keeps being probed.
    #[test]
    fn a_refused_native_compaction_is_remembered_per_provider_configuration() {
        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        let provider = provider_for_cli(GatewayCliKey::Codex);
        assert!(should_attempt_native_remote_compaction(&context, &provider));

        context
            .side_stores
            .remember_native_compaction_rejection(provider_config_identity(&provider));
        assert!(!should_attempt_native_remote_compaction(
            &context, &provider
        ));

        let mut other_provider = provider.clone();
        other_provider.id = "provider-b".to_string();
        assert!(should_attempt_native_remote_compaction(
            &context,
            &other_provider
        ));

        let mut reconfigured = provider.clone();
        reconfigured.base_url = "https://other.example.com/v1".to_string();
        assert!(should_attempt_native_remote_compaction(
            &context,
            &reconfigured
        ));
    }

    /// A rate limit or an upstream fault is not an answer about the trigger, so
    /// re-sending the same turn as a summary would only hide the real error
    /// behind a second failure.
    #[test]
    fn only_replies_about_the_turn_itself_are_read_and_decided_on() {
        for answerable in [200, 201, 204, 400, 422] {
            assert!(
                should_read_pass_through_compaction_reply(answerable),
                "{answerable} says something about the trigger"
            );
        }
        for untouched in [300, 301, 302, 307, 308, 401, 403, 404, 429, 500, 502] {
            assert!(
                !should_read_pass_through_compaction_reply(untouched),
                "{untouched} is not about the trigger"
            );
        }
    }

    #[test]
    fn chat_to_responses_conversion_does_not_forge_encrypted_content() {
        let encrypted_content = concat!("g", "AAAAABfixture-openai-responses");
        let request_body = serde_json::to_vec(&json!({
            "model": "gpt-5.6-sol",
            "messages": [
                {"role": "user", "content": "inspect"},
                {
                    "role": "assistant",
                    "reasoning_content": "private plan",
                    "reasoning_signature": encrypted_content,
                    "content": "visible"
                },
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {"name": "shell", "arguments": "{}"}
                    }]
                },
                {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
            ],
            "store": false,
            "include": ["reasoning.encrypted_content"],
            "reasoning": {"effort": "xhigh", "summary": "detailed"}
        }))
        .unwrap();
        let request = debug_request(&request_body);
        let conversion_route = Some(ConversionRoute::new(
            AiProtocol::OpenAiChat,
            AiProtocol::OpenAiResponses,
        ));
        let original_body = build_upstream_body(
            &request,
            "gpt-5.6-sol",
            "gpt-5.6-sol",
            false,
            false,
            GatewayCliKey::Codex,
            AiProtocol::OpenAiResponses,
            conversion_route,
            false,
        )
        .unwrap();
        let original = serde_json::from_slice::<Value>(&original_body).unwrap();

        let input = original["input"].as_array().unwrap();
        assert!(!original.to_string().contains(encrypted_content));
        assert!(!input
            .iter()
            .any(|item| item.get("encrypted_content").is_some()));
        assert!(original.to_string().contains("private plan"));
        assert!(original.to_string().contains("visible"));
        assert!(input.iter().any(|item| {
            item.get("type").and_then(Value::as_str) == Some("function_call")
                && item.get("call_id").and_then(Value::as_str) == Some("call_1")
        }));
        assert!(input.iter().any(|item| {
            item.get("type").and_then(Value::as_str) == Some("function_call_output")
                && item.get("call_id").and_then(Value::as_str) == Some("call_1")
        }));
        assert!(
            build_responses_encrypted_content_rectified_body(&original_body, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn responses_encrypted_content_rectifier_skips_unrelated_bodies() {
        assert!(build_responses_encrypted_content_rectified_body(
            br#"{"model":"gpt-5","input":[{"type":"message","role":"user","content":"hi"}]}"#,
            false
        )
        .unwrap()
        .is_none());
        assert!(
            build_responses_encrypted_content_rectified_body(b"not-json", false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn responses_encrypted_content_rectifier_uses_its_independent_runtime_switch() {
        let request = debug_request(
            br#"{"model":"gpt-5","input":[{"type":"reasoning","encrypted_content":"gAAAA-old"}],"stream":true}"#,
        );
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );

        let thinking_rectifier_enabled = false;
        let responses_encrypted_content_rectifier_enabled = true;
        assert!(!thinking_rectifier_enabled);
        assert!(should_attempt_responses_encrypted_content_rectifier(
            responses_encrypted_content_rectifier_enabled,
            AiProtocol::OpenAiResponses,
            &request,
            &route,
            &headers,
            400,
        ));
        let thinking_rectifier_enabled = true;
        let responses_encrypted_content_rectifier_enabled = false;
        assert!(thinking_rectifier_enabled);
        assert!(!should_attempt_responses_encrypted_content_rectifier(
            responses_encrypted_content_rectifier_enabled,
            AiProtocol::OpenAiResponses,
            &request,
            &route,
            &headers,
            400,
        ));
        assert!(!should_attempt_responses_encrypted_content_rectifier(
            true,
            AiProtocol::OpenAiChat,
            &request,
            &route,
            &headers,
            400,
        ));
        assert!(!should_attempt_responses_encrypted_content_rectifier(
            true,
            AiProtocol::OpenAiResponses,
            &request,
            &route,
            &headers,
            500,
        ));
        assert!(should_filter_known_invalid_responses_ciphers(
            true,
            AiProtocol::OpenAiResponses,
            CodexResponsesCompactCompat::none(),
        ));
        assert!(!should_filter_known_invalid_responses_ciphers(
            false,
            AiProtocol::OpenAiResponses,
            CodexResponsesCompactCompat::none(),
        ));
        assert!(!should_filter_known_invalid_responses_ciphers(
            true,
            AiProtocol::OpenAiChat,
            CodexResponsesCompactCompat::none(),
        ));

        let compact_route = gateway_route(GatewayCliKey::Codex, "/v1/responses/compact");
        let compact_provider = provider_for_cli(GatewayCliKey::Codex);
        let compact_compat = CodexResponsesCompactCompat::new(&compact_route, &compact_provider);
        assert!(!should_attempt_responses_encrypted_content_rectifier(
            true,
            AiProtocol::OpenAiResponses,
            &request,
            &compact_route,
            &headers,
            400,
        ));
        assert!(!should_filter_known_invalid_responses_ciphers(
            true,
            AiProtocol::OpenAiResponses,
            compact_compat,
        ));
    }

    #[test]
    fn unsupported_media_rectifier_matches_only_media_compat_errors() {
        assert!(should_rectify_unsupported_media(
            400,
            br#"{"error":{"message":"This model does not support image input"}}"#
        ));
        assert!(should_rectify_unsupported_media(
            415,
            br#"{"detail":"invalid content type for attachment"}"#
        ));
        assert!(should_rectify_unsupported_media(
            422,
            br#"{"message":"model is text-only"}"#
        ));
        // Volcano Coding Plan / GLM 5.2 (#5025): no image/media word, missing third-person s.
        assert!(should_rectify_unsupported_media(
            400,
            br#"{"error":{"message":"Model only support text input Request id: 021783"}}"#
        ));
        assert!(should_rectify_unsupported_media(
            400,
            br#"{"error":{"message":"Model only supports text input"}}"#
        ));

        assert!(!should_rectify_unsupported_media(
            500,
            br#"{"error":{"message":"This model does not support image input"}}"#
        ));
        assert!(!should_rectify_unsupported_media(
            400,
            br#"{"error":{"message":"Invalid JSON schema: strict must be a boolean"}}"#
        ));
        assert!(!should_rectify_unsupported_media(
            400,
            br#"{"error":{"message":"Request support text streaming only"}}"#
        ));
    }

    #[test]
    fn unsupported_media_rectifier_replaces_images_and_preserves_cache_control() {
        let rectified = build_unsupported_media_rectified_body(
            br#"{
                "messages":[
                    {
                        "role":"user",
                        "content":[
                            {
                                "type":"image",
                                "source":{"type":"base64","media_type":"image/png","data":"aaa"},
                                "cache_control":{"type":"ephemeral"}
                            },
                            {"type":"image_url","image_url":{"url":"https://example.com/a.png"}},
                            {"type":"input_image","image_url":"https://example.com/b.png"}
                        ]
                    }
                ],
                "contents":[
                    {
                        "parts":[
                            {"inlineData":{"mimeType":"image/png","data":"aaa"}},
                            {"fileData":{"mimeType":"application/pdf","fileUri":"file.pdf"}},
                            {"fileData":{"mimeType":"image/jpeg","fileUri":"file.jpg"}}
                        ]
                    }
                ]
            }"#,
        )
        .unwrap()
        .expect("image blocks should be replaced");
        let value = serde_json::from_slice::<Value>(&rectified).unwrap();

        assert_eq!(value["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            value["messages"][0]["content"][0]["text"],
            UNSUPPORTED_IMAGE_MARKER
        );
        assert_eq!(
            value["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        assert_eq!(value["messages"][0]["content"][1]["type"], "text");
        assert_eq!(value["messages"][0]["content"][2]["type"], "input_text");
        assert_eq!(
            value["contents"][0]["parts"][0]["text"],
            UNSUPPORTED_IMAGE_MARKER
        );
        assert!(value["contents"][0]["parts"][1].get("fileData").is_some());
        assert_eq!(
            value["contents"][0]["parts"][2]["text"],
            UNSUPPORTED_IMAGE_MARKER
        );
    }

    #[test]
    fn unsupported_media_rectifier_skips_body_without_images() {
        assert!(build_unsupported_media_rectified_body(
            br#"{"messages":[{"role":"user","content":"hi"}]}"#
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn predictive_media_policy_replaces_images_for_explicit_text_only_model() {
        let meta = ProviderGatewayMeta {
            text_only_models: vec!["deepseek-chat".to_string()],
            ..ProviderGatewayMeta::default()
        };
        let body = br#"{
            "model":"deepseek-chat",
            "messages":[{"role":"user","content":[
                {"type":"text","text":"describe"},
                {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
            ]}]
        }"#;

        let next = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .expect("media policy should serialize");
        let value = serde_json::from_slice::<Value>(&next).unwrap();

        assert_eq!(value["messages"][0]["content"][1]["type"], "text");
        assert_eq!(
            value["messages"][0]["content"][1]["text"],
            UNSUPPORTED_IMAGE_MARKER
        );
    }

    #[test]
    fn predictive_media_policy_preserves_images_for_image_capable_model() {
        let meta = ProviderGatewayMeta {
            text_only_models: vec!["deepseek-chat".to_string()],
            image_capable_models: vec!["deepseek-chat".to_string()],
            allow_text_only_model_heuristic: true,
            ..ProviderGatewayMeta::default()
        };
        let body = br#"{
            "model":"deepseek-chat",
            "messages":[{"role":"user","content":[
                {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
            ]}]
        }"#;

        let next = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .expect("media policy should serialize");
        let value = serde_json::from_slice::<Value>(&next).unwrap();

        assert_eq!(value["messages"][0]["content"][0]["type"], "image_url");
    }

    #[test]
    fn known_text_only_model_matches_glm_5_2_exact_tail_not_multimodal_variant() {
        assert!(known_text_only_model("glm-5.2"));
        assert!(known_text_only_model("GLM-5.2[1M]"));
        assert!(known_text_only_model("zai-org/GLM-5.2"));
        assert!(known_text_only_model("glm-5.1"));
        // Exact tail only: do not strip a future multimodal glm-5.2v.
        assert!(!known_text_only_model("glm-5.2v"));
        assert!(!known_text_only_model("vendor/glm-5.2v-preview"));
    }

    #[test]
    fn predictive_media_policy_replaces_images_for_glm_5_2_when_heuristic_enabled() {
        let meta = ProviderGatewayMeta {
            allow_text_only_model_heuristic: true,
            ..ProviderGatewayMeta::default()
        };
        let body = br#"{
            "model":"GLM-5.2[1M]",
            "messages":[{"role":"user","content":[
                {"type":"text","text":"describe"},
                {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
            ]}]
        }"#;

        let next = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .expect("glm-5.2 heuristic should serialize");
        let value = serde_json::from_slice::<Value>(&next).unwrap();
        assert_eq!(value["messages"][0]["content"][1]["type"], "text");
        assert_eq!(
            value["messages"][0]["content"][1]["text"],
            UNSUPPORTED_IMAGE_MARKER
        );

        let multimodal_body = br#"{
            "model":"glm-5.2v",
            "messages":[{"role":"user","content":[
                {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
            ]}]
        }"#;
        let preserved = apply_outbound_adapter_compat_for_provider(
            multimodal_body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&meta),
        )
        .expect("glm-5.2v must keep images");
        let preserved_value = serde_json::from_slice::<Value>(&preserved).unwrap();
        assert_eq!(
            preserved_value["messages"][0]["content"][0]["type"],
            "image_url"
        );
    }

    #[test]
    fn predictive_media_policy_uses_heuristic_only_when_enabled() {
        let disabled_meta = ProviderGatewayMeta {
            allow_text_only_model_heuristic: false,
            ..ProviderGatewayMeta::default()
        };
        let enabled_meta = ProviderGatewayMeta {
            allow_text_only_model_heuristic: true,
            ..ProviderGatewayMeta::default()
        };
        let body = br#"{
            "model":"qwen3-coder-plus",
            "messages":[{"role":"user","content":[
                {"type":"image_url","image_url":{"url":"https://example.com/a.png"}}
            ]}]
        }"#;

        let disabled = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&disabled_meta),
        )
        .expect("disabled heuristic should serialize");
        let disabled_value = serde_json::from_slice::<Value>(&disabled).unwrap();
        assert_eq!(
            disabled_value["messages"][0]["content"][0]["type"],
            "image_url"
        );

        let enabled = apply_outbound_adapter_compat_for_provider(
            body.to_vec(),
            None,
            AiProtocol::OpenAiChat,
            Some(&enabled_meta),
        )
        .expect("enabled heuristic should serialize");
        let enabled_value = serde_json::from_slice::<Value>(&enabled).unwrap();
        assert_eq!(enabled_value["messages"][0]["content"][0]["type"], "text");
        assert_eq!(
            enabled_value["messages"][0]["content"][0]["text"],
            UNSUPPORTED_IMAGE_MARKER
        );
    }

    #[test]
    fn upstream_body_preserves_thinking_blocks_when_model_unchanged() {
        let request = debug_request(
            br#"{
                "model":"claude-sonnet-4-6",
                "thinking":{"type":"enabled"},
                "messages":[
                    {
                        "role":"assistant",
                        "content":[
                            {"type":"thinking","thinking":"hidden","signature":"sig-a"},
                            {"type":"text","text":"visible","signature":"sig-b"}
                        ]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "claude-sonnet-4-6",
            "claude-sonnet-4-6",
            false,
            false,
            GatewayCliKey::Claude,
            AiProtocol::AnthropicMessages,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let content = value
            .pointer("/messages/0/content")
            .and_then(Value::as_array)
            .unwrap();

        assert!(value.get("thinking").is_some());
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[0].get("type").and_then(Value::as_str),
            Some("thinking")
        );
        assert!(content[0].get("signature").is_some());
        assert!(content[1].get("signature").is_some());
    }

    #[test]
    fn upstream_body_strips_one_m_marker_without_treating_it_as_model_remap() {
        let request = debug_request(
            br#"{
                "model":"claude-sonnet-4-6[1M]",
                "thinking":{"type":"enabled"},
                "messages":[
                    {
                        "role":"assistant",
                        "content":[
                            {"type":"thinking","thinking":"hidden","signature":"sig-a"},
                            {"type":"text","text":"visible","signature":"sig-b"}
                        ]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "claude-sonnet-4-6[1M]",
            "claude-sonnet-4-6[1M]",
            false,
            false,
            GatewayCliKey::Claude,
            AiProtocol::AnthropicMessages,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();
        let content = value
            .pointer("/messages/0/content")
            .and_then(Value::as_array)
            .unwrap();

        assert_eq!(
            value.get("model").and_then(Value::as_str),
            Some("claude-sonnet-4-6")
        );
        assert!(value.get("thinking").is_some());
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[0].get("type").and_then(Value::as_str),
            Some("thinking")
        );
        assert!(content[0].get("signature").is_some());
        assert!(content[1].get("signature").is_some());
    }

    #[test]
    fn codex_upstream_body_strips_one_m_marker_without_claude_thinking_rectifier() {
        let request = debug_request(
            br#"{
                "model":"gpt-5-codex[1M]",
                "thinking":{"type":"enabled"},
                "messages":[
                    {
                        "role":"assistant",
                        "content":[{"type":"thinking","thinking":"codex-owned"}]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gpt-5-codex[1M]",
            "gpt-5-codex",
            false,
            false,
            GatewayCliKey::Codex,
            AiProtocol::OpenAiResponses,
            None,
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(
            value.get("model").and_then(Value::as_str),
            Some("gpt-5-codex")
        );
        assert!(value.get("thinking").is_some());
        assert_eq!(
            value
                .pointer("/messages/0/content/0/type")
                .and_then(Value::as_str),
            Some("thinking")
        );
    }

    #[test]
    fn gemini_forwarded_path_strips_one_m_marker_from_model_segment() {
        let route = gateway_route(
            GatewayCliKey::Gemini,
            "/v1beta/models/gemini-2.5-pro[1M]:generateContent",
        );
        let provider = provider_for_cli(GatewayCliKey::Gemini);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, None, "gemini-2.5-pro", false),
            "/v1beta/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn gemini_forwarded_path_strips_encoded_one_m_marker_from_model_segment() {
        let route = gateway_route(
            GatewayCliKey::Gemini,
            "/v1beta/models/gemini-2.5-pro%5B1M%5D:streamGenerateContent",
        );
        let provider = provider_for_cli(GatewayCliKey::Gemini);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, None, "gemini-2.5-pro", false),
            "/v1beta/models/gemini-2.5-pro:streamGenerateContent"
        );
    }

    #[test]
    fn gemini_forwarded_path_applies_resolved_model_segment() {
        // Issue #321: the Gemini wire carries the model in the URL path, so a
        // resolved (exact-rewrite) model must replace the path segment.
        let route = gateway_route(
            GatewayCliKey::Gemini,
            "/v1beta/models/gemini-2.5-flash-lite:generateContent",
        );
        let provider = provider_for_cli(GatewayCliKey::Gemini);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, None, "gemini-2.5-flash", false),
            "/v1beta/models/gemini-2.5-flash:generateContent"
        );
    }

    #[test]
    fn gemini_forwarded_path_strips_one_m_marker_from_resolved_model() {
        let route = gateway_route(
            GatewayCliKey::Gemini,
            "/v1beta/models/gemini-2.5-pro:generateContent",
        );
        let provider = provider_for_cli(GatewayCliKey::Gemini);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, None, "gemini-2.5-pro[1M]", false),
            "/v1beta/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn gemini_forwarded_path_without_model_segment_unchanged() {
        let route = gateway_route(GatewayCliKey::Gemini, "/v1beta/models");
        let provider = provider_for_cli(GatewayCliKey::Gemini);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, None, "gemini-2.5-pro", false),
            "/v1beta/models"
        );
    }

    #[test]
    fn resolved_rewrite_model_reaches_upstream_body_and_gemini_path() {
        // End-to-end model rewrite path for issue #321: resolve step applies
        // the exact rule, then the forward path writes the resolved model into
        // body.model (JSON wire) or the URL models/<model> segment (Gemini).
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "gpt-5-luna".to_string(),
            to: "gpt-5-mini".to_string(),
        }];
        let request =
            debug_request(br#"{"model":"gpt-5-luna","messages":[{"role":"user","content":"hi"}]}"#);
        let resolved = resolve_upstream_model_id(&request, "gpt-5-luna", &provider, false, true);
        assert_eq!(resolved, "gpt-5-mini");

        let prepared = build_upstream_body_for_provider(
            &request,
            "gpt-5-luna",
            &resolved,
            false,
            false,
            GatewayCliKey::Codex,
            Some(AiProtocol::OpenAiResponses),
            AiProtocol::OpenAiResponses,
            None,
            None,
            None,
            None,
            false,
            CodexResponsesCompactCompat::none(),
            RemoteCompactionCompat::none(),
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&prepared.body).unwrap();
        assert_eq!(value["model"], "gpt-5-mini");

        let gemini_provider = provider_for_cli(GatewayCliKey::Gemini);
        let gemini_route = gateway_route(
            GatewayCliKey::Gemini,
            "/v1beta/models/gemini-2.5-flash-lite:generateContent",
        );
        assert_eq!(
            upstream_forwarded_path(
                &gemini_route,
                &gemini_provider,
                None,
                "gemini-2.5-flash",
                false,
            ),
            "/v1beta/models/gemini-2.5-flash:generateContent"
        );
    }

    #[test]
    fn conversion_route_rewrites_claude_to_gemini_native_generate_content_path() {
        let route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::GeminiNative,
            auth_strategy: ProviderAuthStrategy::GoogleApiKey,
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let source_protocol = source_protocol_from_route(&route).unwrap();
        let conversion = conversion_route(source_protocol, &provider);

        assert_eq!(
            upstream_forwarded_path(
                &route,
                &provider,
                conversion,
                "models/gemini-2.5-pro[1M]",
                false,
            )
            .as_ref(),
            "/v1beta/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn gemini_native_conversion_uses_provider_base_api_version() {
        let route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::GeminiNative,
            auth_strategy: ProviderAuthStrategy::GoogleApiKey,
            base_url: "https://generativelanguage.googleapis.com/v1".to_string(),
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let source_protocol = source_protocol_from_route(&route).unwrap();
        let conversion = conversion_route(source_protocol, &provider);

        assert_eq!(
            upstream_forwarded_path(&route, &provider, conversion, "gemini-2.5-pro", false)
                .as_ref(),
            "/v1/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn gemini_direct_route_rewrites_version_to_provider_base_url() {
        let route = gateway_route(
            GatewayCliKey::Gemini,
            "/v1beta/models/gemini-2.5-pro[1M]:generateContent",
        );
        let provider = UpstreamProvider {
            base_url: "https://generativelanguage.googleapis.com/v1".to_string(),
            ..provider_for_cli(GatewayCliKey::Gemini)
        };
        let forwarded_path =
            upstream_forwarded_path(&route, &provider, None, "gemini-2.5-pro", false);
        let url = build_provider_target_url(
            &provider,
            forwarded_path.as_ref(),
            route.query.as_deref(),
            None,
            false,
            "gemini-2.5-pro",
        )
        .unwrap();

        assert_eq!(
            forwarded_path.as_ref(),
            "/v1/models/gemini-2.5-pro:generateContent"
        );
        assert_eq!(
            url.as_str(),
            "https://generativelanguage.googleapis.com/v1/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn gemini_route_accepts_v1_requests() {
        let route = match_gateway_route("/gemini/v1/models/gemini-2.5-pro:generateContent")
            .expect("Gemini v1 route should be accepted");

        assert_eq!(route.cli_key, GatewayCliKey::Gemini);
        assert_eq!(
            route.forwarded_path,
            "/v1/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn conversion_route_rewrites_claude_to_gemini_native_streaming_path_and_query() {
        let mut route = gateway_route(GatewayCliKey::Claude, "/v1/messages");
        route.query = Some("beta=true&x-id=1".to_string());
        let provider = UpstreamProvider {
            target_protocol: AiProtocol::GeminiNative,
            auth_strategy: ProviderAuthStrategy::GoogleApiKey,
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            ..provider_for_cli(GatewayCliKey::Claude)
        };
        let source_protocol = source_protocol_from_route(&route).unwrap();
        let conversion = conversion_route(source_protocol, &provider);
        let forwarded_path =
            upstream_forwarded_path(&route, &provider, conversion, "gemini-2.5-flash", true);
        let url = build_provider_target_url(
            &provider,
            forwarded_path.as_ref(),
            route.query.as_deref(),
            conversion,
            true,
            "gemini-2.5-flash",
        )
        .unwrap();

        assert_eq!(
            forwarded_path.as_ref(),
            "/v1beta/models/gemini-2.5-flash:streamGenerateContent"
        );
        assert_eq!(
            url.as_str(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?x-id=1&alt=sse"
        );
    }

    #[test]
    fn gemini_stream_route_to_anthropic_sets_target_stream_flag_and_model() {
        let request = debug_request(br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#);
        let body = build_upstream_body(
            &request,
            "gemini-2.5-pro",
            "claude-sonnet-4-6",
            false,
            false,
            GatewayCliKey::Gemini,
            AiProtocol::AnthropicMessages,
            Some(ConversionRoute::new(
                AiProtocol::GeminiNative,
                AiProtocol::AnthropicMessages,
            )),
            true,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["model"], "claude-sonnet-4-6");
        assert_eq!(value["stream"], true);
        assert_eq!(value["messages"][0]["content"][0]["text"], "hi");
    }

    #[test]
    fn cache_injection_applies_after_codex_to_anthropic_conversion() {
        let request = debug_request(
            br#"{
                "model":"gpt-5-codex",
                "input":[
                    {
                        "role":"user",
                        "content":[{"type":"input_text","text":"hi"}]
                    }
                ]
            }"#,
        );

        let body = build_upstream_body(
            &request,
            "gpt-5-codex",
            "claude-sonnet-4-6",
            false,
            true,
            GatewayCliKey::Codex,
            AiProtocol::AnthropicMessages,
            Some(ConversionRoute::new(
                AiProtocol::OpenAiResponses,
                AiProtocol::AnthropicMessages,
            )),
            false,
        )
        .unwrap();
        let value = serde_json::from_slice::<Value>(&body).unwrap();

        assert_eq!(value["model"], "claude-sonnet-4-6");
        assert_eq!(value["messages"][0]["content"][0]["text"], "hi");
        assert_eq!(
            value["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn thinking_budget_rectifier_targets_anthropic_protocol_even_for_converted_routes() {
        let route = gateway_route(GatewayCliKey::Codex, "/v1/responses");
        let headers = HeaderMap::new();
        let request = debug_request(br#"{"model":"gpt-5-codex","input":"hi"}"#);

        assert!(should_attempt_thinking_budget_rectifier(
            true,
            AiProtocol::AnthropicMessages,
            &request,
            &route,
            &headers,
            400,
        ));
        assert!(!should_attempt_thinking_budget_rectifier(
            true,
            AiProtocol::OpenAiResponses,
            &request,
            &route,
            &headers,
            400,
        ));
        assert!(!should_attempt_thinking_budget_rectifier(
            false,
            AiProtocol::AnthropicMessages,
            &request,
            &route,
            &headers,
            400,
        ));
    }

    #[test]
    fn upstream_bad_request_is_retryable_model_failure() {
        assert_eq!(
            classify_status_failure(400),
            Some(GatewayFailureKind::UpstreamBadRequest)
        );
        assert!(should_retry_failure(GatewayFailureKind::UpstreamBadRequest));
        let weight = model_health::classify_failure(GatewayFailureKind::UpstreamBadRequest);
        assert_eq!(weight.scope, model_health::FailureScope::Model);
        assert_eq!(weight.score, 1);
        assert_eq!(weight.category, "upstream_bad_request");
    }

    #[test]
    fn payment_required_is_retryable_provider_auth_failure() {
        assert_eq!(classify_status_failure(402), Some(GatewayFailureKind::Auth));
        assert!(should_retry_failure(GatewayFailureKind::Auth));
        let weight = model_health::classify_failure(GatewayFailureKind::Auth);
        assert_eq!(weight.scope, model_health::FailureScope::Provider);
        assert_eq!(weight.score, 5);
        assert_eq!(weight.category, "auth");
    }

    #[test]
    fn gateway_parse_failure_is_not_retryable() {
        assert!(!should_retry_failure(GatewayFailureKind::GatewayParse));
    }

    #[test]
    fn merge_usage_snapshot_overwrites_cumulative_fields() {
        let mut usage = Some(json!({
            "input_tokens": 5,
            "output_tokens": 2,
            "total_tokens": 7
        }));

        merge_usage_snapshot(
            &mut usage,
            &json!({
                "input_tokens": 8,
                "output_tokens": 3,
                "total_tokens": 11,
                "cache_read_input_tokens": 4
            }),
        );

        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 8);
        assert_eq!(usage["output_tokens"], 3);
        assert_eq!(usage["total_tokens"], 11);
        assert_eq!(usage["cache_read_input_tokens"], 4);
    }

    #[test]
    fn anthropic_delta_usage_replaces_context_estimate() {
        let mut usage = Some(json!({
            "input_tokens": 26161,
            "cache_read_input_tokens": 18000,
            "output_tokens": 0
        }));
        let mut corrected = false;

        merge_anthropic_delta_usage(
            &mut usage,
            &json!({
                "input_tokens": 6737,
                "cache_read_input_tokens": 51968,
                "output_tokens": 200
            }),
            true,
            &mut corrected,
        );

        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 6737);
        assert_eq!(usage["cache_read_input_tokens"], 51968);
        assert_eq!(usage["output_tokens"], 200);
        assert!(corrected);
    }

    #[test]
    fn anthropic_delta_usage_rejects_stale_positive_input() {
        // A larger count is a stale snapshot: it must not revert the corrected
        // input, and its cache counters belong to the same outdated block.
        let mut usage = Some(json!({
            "input_tokens": 6737,
            "cache_read_input_tokens": 51968,
            "output_tokens": 50
        }));
        let mut corrected = true;
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({
                "input_tokens": 26161,
                "cache_read_input_tokens": 18000,
                "output_tokens": 200
            }),
            true,
            &mut corrected,
        );
        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 6737);
        assert_eq!(usage["cache_read_input_tokens"], 51968);
        assert_eq!(usage["output_tokens"], 200);
    }

    #[test]
    fn anthropic_delta_usage_zero_input_keeps_cache_counters() {
        // A fully cached turn reports no fresh input; that is a placeholder,
        // not a stale block, so its cache read is still the final measurement.
        let mut usage = Some(json!({"input_tokens": 0, "cache_read_input_tokens": 0}));
        let mut corrected = false;
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({
                "input_tokens": 0,
                "cache_read_input_tokens": 50000,
                "output_tokens": 20
            }),
            true,
            &mut corrected,
        );
        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 0);
        assert_eq!(usage["cache_read_input_tokens"], 50000);
        assert_eq!(usage["output_tokens"], 20);
        assert!(!corrected);
    }

    #[test]
    fn anthropic_delta_usage_ignores_illegal_input_values() {
        for delta in [
            json!({"input_tokens": -1, "cache_read_input_tokens": -1, "output_tokens": 5}),
            json!({"input_tokens": "6737", "cache_creation": 5, "output_tokens": 5}),
        ] {
            let mut usage = Some(json!({
                "input_tokens": 26161,
                "cache_read_input_tokens": 18000,
                "cache_creation": {"ephemeral_5m_input_tokens": 500}
            }));
            let mut corrected = false;
            merge_anthropic_delta_usage(&mut usage, &delta, true, &mut corrected);
            let usage = usage.expect("merged usage");
            assert_eq!(usage["input_tokens"], 26161, "{delta}");
            assert_eq!(usage["cache_read_input_tokens"], 18000, "{delta}");
            assert_eq!(
                usage["cache_creation"]["ephemeral_5m_input_tokens"], 500,
                "{delta}"
            );
            assert!(!corrected, "{delta}");
        }
    }

    #[test]
    fn anthropic_delta_usage_without_input_merges_output_counters() {
        // Official Anthropic shape: the delta carries output counters only.
        let mut usage = Some(json!({"input_tokens": 120, "cache_read_input_tokens": 40}));
        let mut corrected = false;
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({"output_tokens": 35}),
            true,
            &mut corrected,
        );
        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 120);
        assert_eq!(usage["cache_read_input_tokens"], 40);
        assert_eq!(usage["output_tokens"], 35);
    }

    #[test]
    fn anthropic_delta_usage_placeholder_start_keeps_increasing_snapshots() {
        // A zero start carries no measurement, so every delta is the new
        // cumulative total — including a larger one. Rejecting it would drop
        // the final 62,765-token snapshot.
        let mut usage = Some(json!({"input_tokens": 0, "output_tokens": 0}));
        let mut corrected = false;
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({"input_tokens": 111, "output_tokens": 3, "cache_read_input_tokens": 4}),
            false,
            &mut corrected,
        );
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({
                "input_tokens": 62765,
                "output_tokens": 200,
                "cache_read_input_tokens": 9,
                "cache_creation_input_tokens": 6
            }),
            false,
            &mut corrected,
        );
        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 62765);
        assert_eq!(usage["cache_read_input_tokens"], 9);
        assert_eq!(usage["cache_creation_input_tokens"], 6);
        assert_eq!(usage["output_tokens"], 200);
        assert!(!corrected);
    }

    #[test]
    fn anthropic_delta_usage_placeholder_input_keeps_positive_cache() {
        // A `0` input in the delta is a placeholder: it must not clear the
        // cache read the start already reported.
        let mut usage = Some(json!({"input_tokens": 120, "cache_read_input_tokens": 40}));
        let mut corrected = false;
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({"input_tokens": 0, "cache_read_input_tokens": 0, "output_tokens": 35}),
            true,
            &mut corrected,
        );
        let usage = usage.expect("merged usage");
        assert_eq!(usage["input_tokens"], 120);
        assert_eq!(usage["cache_read_input_tokens"], 40);
        assert_eq!(usage["output_tokens"], 35);
    }

    #[test]
    fn anthropic_delta_usage_ignores_equal_input_until_corrected() {
        // Without a prior correction an equal input is not a correction signal.
        let mut usage = Some(json!({
            "input_tokens": 26161,
            "cache_read_input_tokens": 18000
        }));
        let mut corrected = false;
        merge_anthropic_delta_usage(
            &mut usage,
            &json!({"input_tokens": 26161, "cache_read_input_tokens": 100}),
            true,
            &mut corrected,
        );
        let usage = usage.expect("merged usage");
        assert_eq!(usage["cache_read_input_tokens"], 18000);
        assert!(!corrected);
    }

    #[test]
    fn current_provider_retry_respects_per_provider_and_global_limits() {
        assert!(can_retry_current_provider(
            GatewayFailureKind::Connection,
            0,
            1,
            0,
            3
        ));
        assert!(!can_retry_current_provider(
            GatewayFailureKind::Connection,
            1,
            1,
            1,
            3
        ));
        assert!(!can_retry_current_provider(
            GatewayFailureKind::Connection,
            0,
            1,
            3,
            3
        ));
        assert!(!can_retry_current_provider(
            GatewayFailureKind::Timeout,
            0,
            1,
            0,
            3
        ));
    }

    #[test]
    fn retryable_status_codes_gate_status_driven_retry() {
        let defaults = crate::coding::proxy_gateway::retryable_status::retryable_status_code_set(
            crate::coding::proxy_gateway::retryable_status::DEFAULT_RETRYABLE_STATUS_CODES_COMPACT,
        )
        .expect("default set");
        assert!(should_retry_status_or_kind(
            Some(400),
            GatewayFailureKind::UpstreamBadRequest,
            &defaults
        ));
        assert!(should_retry_status_or_kind(
            Some(429),
            GatewayFailureKind::RateLimit,
            &defaults
        ));
        assert!(!should_retry_status_or_kind(
            Some(422),
            GatewayFailureKind::RequestSchema,
            &defaults
        ));

        let conservative =
            crate::coding::proxy_gateway::retryable_status::retryable_status_code_set(
                "429,500-599",
            )
            .expect("conservative set");
        assert!(!should_retry_status_or_kind(
            Some(400),
            GatewayFailureKind::UpstreamBadRequest,
            &conservative
        ));
        assert!(should_retry_status_or_kind(
            Some(503),
            GatewayFailureKind::Upstream5xx,
            &conservative
        ));
        // Non-status failures stay on historical kind rules.
        assert!(should_retry_status_or_kind(
            None,
            GatewayFailureKind::Connection,
            &conservative
        ));
        assert!(should_retry_status_or_kind(
            Some(200),
            GatewayFailureKind::EmptyResponse,
            &conservative
        ));
    }

    fn aux_provider() -> UpstreamProvider {
        let mut provider = provider_for_cli(GatewayCliKey::Codex);
        provider.model_mapping.default_model = Some("main-model".to_string());
        provider
    }

    #[test]
    fn auxiliary_explicit_and_main_routes_win_over_request_model() {
        use crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxiliaryModelRoute;

        let mut provider = aux_provider();
        provider.model_mapping.auxiliary_models.insert(
            "title".to_string(),
            CodexAuxiliaryModelRoute::Model {
                model: "cheap-model".to_string(),
            },
        );
        let resolved = resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Title, true)
            .unwrap()
            .expect("resolved route");
        assert_eq!(resolved.model, "cheap-model");
        assert_eq!(resolved.source, "explicit");

        provider
            .model_mapping
            .auxiliary_models
            .insert("summary".to_string(), CodexAuxiliaryModelRoute::Main);
        let resolved =
            resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Summary, true)
                .unwrap()
                .expect("resolved route");
        assert_eq!(resolved.model, "main-model");
        assert_eq!(resolved.source, "main");
    }

    #[test]
    fn auxiliary_main_without_default_model_is_an_error() {
        use crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxiliaryModelRoute;

        let mut provider = aux_provider();
        provider.model_mapping.default_model = None;
        provider
            .model_mapping
            .auxiliary_models
            .insert("title".to_string(), CodexAuxiliaryModelRoute::Main);

        let error = resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Title, true)
            .unwrap_err();
        assert_eq!(error, "aux_task_main_model_missing");
    }

    #[test]
    fn auxiliary_auto_keeps_declared_and_falls_back_only_for_undeclared_models() {
        let mut provider = aux_provider();
        provider.meta.declared_models = vec!["declared-model".to_string()];

        let kept = resolve_codex_aux_model("declared-model", &provider, &CodexAuxTask::Title, true)
            .unwrap()
            .expect("resolved route");
        assert_eq!(kept.model, "declared-model");
        assert_eq!(kept.source, "auto_kept");

        let fallback =
            resolve_codex_aux_model("unknown-model", &provider, &CodexAuxTask::Title, true)
                .unwrap()
                .expect("resolved route");
        assert_eq!(fallback.model, "main-model");
        assert_eq!(fallback.source, "auto_fallback");

        // A provider without a catalog cannot prove anything, so it keeps the
        // requested model instead of guessing.
        provider.meta.declared_models.clear();
        let kept = resolve_codex_aux_model("unknown-model", &provider, &CodexAuxTask::Title, true)
            .unwrap()
            .expect("resolved route");
        assert_eq!(kept.model, "unknown-model");
        assert_eq!(kept.source, "auto_kept");
    }

    #[test]
    fn aggregate_mode_judges_aux_auto_mode_on_the_resolved_upstream_model() {
        // Regression: `forward_to_upstream` must hand the aggregate-resolved
        // bare model (not the raw `<site>.<model>` slug) to the auxiliary
        // resolver. A slug never appears in `declared_models`, so judging the
        // slug made every automatic-mode auxiliary turn fall back to the site
        // default — silently turning auto into "follow main model".
        let mut provider = aux_provider();
        provider.meta.declared_models = vec!["gpt-6-luna".to_string()];

        // What forward_to_upstream now passes: the aggregate route already
        // stripped the slug into the bare upstream model.
        let resolved = resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Title, true)
            .unwrap()
            .expect("resolved route");
        assert_eq!(resolved.model, "gpt-6-luna");
        assert_eq!(resolved.source, "auto_kept");

        // The old behaviour, kept here to document what must NOT happen: the
        // raw slug is undeclared on every site, so it fell back to main-model.
        let legacy =
            resolve_codex_aux_model("siteA.gpt-6-luna", &provider, &CodexAuxTask::Title, true)
                .unwrap()
                .expect("resolved route");
        assert_eq!(legacy.source, "auto_fallback");
    }

    #[test]
    fn auxiliary_native_memory_models_are_not_rewritten() {
        let mut provider = aux_provider();
        provider.meta.declared_models = vec!["main-model".to_string()];
        provider.model_mapping.native_memory_models = vec!["gpt-6-luna".to_string()];

        let resolved =
            resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Memory, true)
                .unwrap()
                .expect("resolved route");
        assert_eq!(resolved.model, "gpt-6-luna");
        assert_eq!(resolved.source, "auto_kept");
    }

    #[test]
    fn auxiliary_routes_apply_provider_model_rewrites() {
        use crate::coding::proxy_gateway::runtime::compat::codex_aux_task::CodexAuxiliaryModelRoute;

        let mut provider = aux_provider();
        provider.model_mapping.rewrite_rules = vec![ModelRewriteRule {
            from: "cheap-model".to_string(),
            to: "upstream-cheap".to_string(),
        }];
        provider.model_mapping.auxiliary_models.insert(
            "title".to_string(),
            CodexAuxiliaryModelRoute::Model {
                model: "cheap-model".to_string(),
            },
        );
        let resolved = resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Title, true)
            .unwrap()
            .expect("resolved route");
        assert_eq!(resolved.model, "upstream-cheap");

        // Automatic mode keeps the requested model, but the provider's wire
        // rewrite still applies exactly as it does on an ordinary turn.
        let resolved =
            resolve_codex_aux_model("cheap-model", &provider, &CodexAuxTask::Summary, true)
                .unwrap()
                .expect("resolved route");
        assert_eq!(resolved.model, "upstream-cheap");
        assert_eq!(resolved.source, "auto_kept");
    }

    #[test]
    fn auxiliary_resolution_is_skipped_for_non_routable_tasks_and_connectivity_tests() {
        let provider = aux_provider();
        assert_eq!(
            resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::AutoReview, true)
                .unwrap(),
            None
        );
        assert_eq!(
            resolve_codex_aux_model("gpt-6-luna", &provider, &CodexAuxTask::Title, false).unwrap(),
            None
        );
    }

    #[test]
    fn filter_private_outbound_fields_preserves_tool_call_payload_underscores() {
        let mut body = json!({
            "_internal_gateway_hint": "drop-me",
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "toolu_1",
                            "name": "mongo_find",
                            "_private_block_meta": "drop-me",
                            "input": {
                                "_id": "507f1f77bcf86cd799439011",
                                "_meta": { "__typename": "Query", "_nested": 1 }
                            }
                        }
                    ]
                }
            ],
            "contents": [
                {
                    "role": "model",
                    "parts": [
                        {
                            "functionCall": {
                                "name": "graphql_query",
                                "_private_fc": "drop-me",
                                "args": {
                                    "__typename": "User",
                                    "_filter": { "_id": "abc" }
                                }
                            }
                        }
                    ]
                }
            ],
            "input": [
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "custom_fn",
                    "_private_item": "drop-me",
                    "arguments": {
                        "_id": "42",
                        "_meta": "keep"
                    }
                }
            ]
        });

        filter_private_outbound_fields(&mut body, false);

        assert!(body.get("_internal_gateway_hint").is_none());
        let tool_use = &body["messages"][0]["content"][0];
        assert!(tool_use.get("_private_block_meta").is_none());
        assert_eq!(tool_use["input"]["_id"], "507f1f77bcf86cd799439011");
        assert_eq!(tool_use["input"]["_meta"]["__typename"], "Query");
        assert_eq!(tool_use["input"]["_meta"]["_nested"], 1);

        let fc = &body["contents"][0]["parts"][0]["functionCall"];
        assert!(fc.get("_private_fc").is_none());
        assert_eq!(fc["args"]["__typename"], "User");
        assert_eq!(fc["args"]["_filter"]["_id"], "abc");

        let resp_fc = &body["input"][0];
        assert!(resp_fc.get("_private_item").is_none());
        assert_eq!(resp_fc["arguments"]["_id"], "42");
        assert_eq!(resp_fc["arguments"]["_meta"], "keep");
    }

    #[test]
    fn ensure_not_self_loopback_blocks_listener_and_allows_other_ports() {
        let listener: std::net::SocketAddr = "127.0.0.1:37123".parse().unwrap();
        let self_v4 =
            reqwest::Url::parse("http://127.0.0.1:37123/openai/v1/responses?key=secret").unwrap();
        let err = ensure_not_self_loopback(&self_v4, Some(listener)).unwrap_err();
        assert!(!err.contains("secret"), "error must not leak query key");

        let self_localhost = reqwest::Url::parse("http://localhost:37123/v1/messages").unwrap();
        assert!(ensure_not_self_loopback(&self_localhost, Some(listener)).is_err());

        let other_port = reqwest::Url::parse("http://127.0.0.1:38000/v1/messages").unwrap();
        assert!(ensure_not_self_loopback(&other_port, Some(listener)).is_ok());

        let external = reqwest::Url::parse("https://api.openai.com/v1/responses").unwrap();
        assert!(ensure_not_self_loopback(&external, Some(listener)).is_ok());
    }

    #[test]
    fn provider_dialects_respect_provider_type_and_do_not_guess_custom_providers() {
        // Moonshot Kimi K2.6/K2.7/K3 strips fixed sampling params when provider_type = moonshot.
        let mut kimi = json!({
            "model": "kimi-k2.7-code",
            "temperature": 0.7,
            "top_p": 0.9,
            "presence_penalty": 0.2,
            "frequency_penalty": 0.1,
            "messages": [{"role": "user", "content": "hi"}]
        });
        apply_openai_chat_provider_body_compat_before_generic(
            kimi.as_object_mut().unwrap(),
            Some(ProviderBodyCompat::Moonshot),
        );
        assert!(kimi.get("temperature").is_none());
        assert!(kimi.get("top_p").is_none());
        assert!(kimi.get("presence_penalty").is_none());
        assert!(kimi.get("frequency_penalty").is_none());

        // Custom provider (provider_kind = None) with same model keeps all sampling params intact!
        let mut custom_kimi = json!({
            "model": "kimi-k2.7-code",
            "temperature": 0.7,
            "messages": [{"role": "user", "content": "hi"}]
        });
        apply_openai_chat_provider_body_compat_before_generic(
            custom_kimi.as_object_mut().unwrap(),
            None,
        );
        assert_eq!(custom_kimi["temperature"], json!(0.7));

        // xAI grok-4* reasoning strips penalties/stop, but grok-4-fast-non-reasoning keeps them.
        let mut grok_reasoning = json!({
            "model": "grok-4.1-fast-reasoning",
            "presence_penalty": 0.5,
            "frequency_penalty": 0.5,
            "stop": ["END"]
        });
        apply_openai_chat_provider_body_compat_before_generic(
            grok_reasoning.as_object_mut().unwrap(),
            Some(ProviderBodyCompat::Xai),
        );
        assert!(grok_reasoning.get("presence_penalty").is_none());
        assert!(grok_reasoning.get("stop").is_none());

        let mut grok_non_reasoning = json!({
            "model": "grok-4-fast-non-reasoning",
            "presence_penalty": 0.5,
            "stop": ["END"]
        });
        apply_openai_chat_provider_body_compat_before_generic(
            grok_non_reasoning.as_object_mut().unwrap(),
            Some(ProviderBodyCompat::Xai),
        );
        assert_eq!(grok_non_reasoning["presence_penalty"], json!(0.5));
        assert_eq!(grok_non_reasoning["stop"], json!(["END"]));

        // Copilot Chat strips `stop`.
        let mut copilot = json!({"model": "gpt-4o", "stop": ["HALT"], "messages": []});
        apply_openai_chat_provider_body_compat_before_generic(
            copilot.as_object_mut().unwrap(),
            Some(ProviderBodyCompat::Copilot),
        );
        assert!(copilot.get("stop").is_none());

        // Ollama options forward seed / frequency_penalty / presence_penalty.
        let ollama = convert_openai_chat_request_to_ollama_chat(json!({
            "model": "qwen3",
            "stream": true,
            "seed": 7,
            "frequency_penalty": 0.3,
            "presence_penalty": 0.4,
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert_eq!(ollama["options"]["seed"], json!(7));
        assert_eq!(ollama["options"]["frequency_penalty"], json!(0.3));
        assert_eq!(ollama["options"]["presence_penalty"], json!(0.4));
    }

    #[test]
    fn non_official_codex_strips_chatgpt_identity_headers_and_opencode_go_injects_session() {
        let mut third_party = provider_for_cli(GatewayCliKey::Codex);
        third_party.target_protocol = AiProtocol::OpenAiResponses;
        third_party.meta.provider_type = Some("moonshot".to_string());

        let request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/codex/v1/responses".to_string(),
            headers: vec![
                ("chatgpt-account-id".to_string(), "acct_secret".to_string()),
                ("openai-organization".to_string(), "org_123".to_string()),
                ("openai-project".to_string(), "proj_123".to_string()),
                ("version".to_string(), "0.167.0".to_string()),
                ("x-oai-internal".to_string(), "1".to_string()),
                ("x-openai-client".to_string(), "codex".to_string()),
                ("x-responsesapi-debug".to_string(), "1".to_string()),
                ("session_id".to_string(), "sess_keep".to_string()),
                ("x-codex-turn-state".to_string(), "turn_keep".to_string()),
            ],
            body: Vec::new(),
        };

        let headers = build_upstream_headers(&request, &third_party, None).unwrap();
        assert!(!headers.map.contains_key("chatgpt-account-id"));
        assert!(!headers.map.contains_key("openai-organization"));
        assert!(!headers.map.contains_key("openai-project"));
        assert!(!headers.map.contains_key("version"));
        assert!(!headers.map.contains_key("x-oai-internal"));
        assert!(!headers.map.contains_key("x-openai-client"));
        assert!(!headers.map.contains_key("x-responsesapi-debug"));
        assert_eq!(
            headers.map.get("session_id").and_then(|v| v.to_str().ok()),
            Some("sess_keep")
        );
        assert_eq!(
            headers
                .map
                .get("x-codex-turn-state")
                .and_then(|v| v.to_str().ok()),
            Some("turn_keep")
        );

        // OpenCode Go injects stable x-opencode-session (ignoring cache_control) and fallback User-Agent.
        let mut opencode_go = provider_for_cli(GatewayCliKey::Claude);
        opencode_go.meta.provider_type = Some("opencode-go".to_string());
        let bare_req = DebugHttpRequest {
            id: 2,
            method: "POST".to_string(),
            path: "/claude/v1/messages".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let b1 = br#"{"system":"sys","messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]}"#;
        let b2 = br#"{"system":"sys","messages":[{"role":"user","content":[{"type":"text","text":"hi"}]}]}"#;
        let h1 = build_upstream_headers(&bare_req, &opencode_go, Some(b1)).unwrap();
        let h2 = build_upstream_headers(&bare_req, &opencode_go, Some(b2)).unwrap();
        assert_eq!(
            h1.map.get("x-opencode-session"),
            h2.map.get("x-opencode-session")
        );
        assert!(h1.map.contains_key("user-agent"));
    }

    #[test]
    fn glm_chinese_text_only_error_and_non_image_media_stripping() {
        let err = r#"{"error":{"message":"messages.content.type 参数非法，取值范围 ['text']"}}"#
            .as_bytes();
        assert!(should_rectify_unsupported_media(400, err));

        let body = br#"{"model":"glm-5.2","messages":[{"role":"user","content":[{"type":"text","text":"summarize"},{"type":"document","source":{"type":"base64","data":"AA=="}},{"type":"input_audio","input_audio":{"data":"BB=="}}]}]}"#;
        let rectified = build_unsupported_media_rectified_body(body)
            .unwrap()
            .expect("document and audio should be replaced");
        let parsed: Value = serde_json::from_slice(&rectified).unwrap();
        assert_eq!(parsed["messages"][0]["content"][1]["type"], "text");
        assert_eq!(
            parsed["messages"][0]["content"][1]["text"],
            "[Unsupported Media]"
        );
        assert_eq!(parsed["messages"][0]["content"][2]["type"], "text");
        assert_eq!(
            parsed["messages"][0]["content"][2]["text"],
            "[Unsupported Media]"
        );
    }

    #[test]
    fn opaque_state_rectifier_handles_azure_minimax_sse_and_preserves_call_id() {
        let azure =
            br#"{"error":{"message":"Item rs_123 belongs to a different Azure OpenAI resource"}}"#;
        let err = detect_responses_encrypted_content_error(400, azure).expect("azure error");
        assert!(err.strip_item_ids);

        let minimax_prefix = br#"{"error":{"message":"Expected an ID that begins with 'msg_'"}}"#;
        let err2 = detect_responses_encrypted_content_error(400, minimax_prefix).expect("prefix");
        assert!(err2.strip_item_ids);

        let func_output_err =
            br#"{"error":{"message":"Encrypted function output content could not be decrypted"}}"#;
        let err3 =
            detect_responses_encrypted_content_error(400, func_output_err).expect("func out");
        assert!(!err3.strip_item_ids);

        let sse_200 = b"event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"message\":\"Item belongs to a different Azure OpenAI resource\"}}}\n\n";
        let sse_err = detect_responses_opaque_state_error_in_sse(sse_200).expect("sse error");
        assert!(sse_err.strip_item_ids);

        let body = br#"{
            "model":"gpt-5",
            "previous_response_id":"resp_old",
            "input":[
                {"type":"reasoning","id":"rs_1","encrypted_content":"cipher"},
                {"type":"function_call","id":"fc_1","call_id":"call_keep","name":"run","arguments":"{}","encrypted_function_args":"enc_args"},
                {"type":"item_reference","id":"ir_keep"}
            ]
        }"#;
        let rectified = build_responses_encrypted_content_rectified_body(body, true)
            .unwrap()
            .expect("should rectify");
        let parsed: Value = serde_json::from_slice(&rectified).unwrap();
        assert!(parsed.get("previous_response_id").is_none());
        let input = parsed["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["type"], "function_call");
        assert!(input[0].get("id").is_none());
        assert_eq!(input[0]["call_id"], "call_keep");
        assert!(input[0].get("encrypted_function_args").is_none());
        assert_eq!(input[1]["type"], "item_reference");
        assert_eq!(input[1]["id"], "ir_keep");
    }

    #[test]
    fn auth_failures_401_402_403_skip_same_provider_retry() {
        assert!(!can_retry_current_provider(
            GatewayFailureKind::Auth,
            0,
            2,
            0,
            5
        ));
    }

    #[test]
    fn middleware_request_info_uses_magpie_protocol_names_and_agent() {
        for (path, protocol) in [
            ("/anthropic/v1/messages", "anthropic"),
            ("/openai/v1/responses", "responses"),
            ("/kimi/v1/chat/completions", "chat"),
            ("/gemini/v1beta/models/gemini-2.5:generateContent", "gemini"),
        ] {
            let request = DebugHttpRequest {
                id: 1,
                method: "POST".to_string(),
                path: path.to_string(),
                headers: Vec::new(),
                body: br#"{"model":"m"}"#.to_vec(),
            };
            let route = match_gateway_route(path).unwrap_or_else(|| panic!("{path}"));
            let info =
                middleware_request_info(&request, &route, source_protocol_from_route(&route));
            assert_eq!(info.protocol, protocol, "{path}");
            assert_eq!(info.agent, route.cli_key.as_str(), "{path}");
        }
    }

    #[test]
    fn plugin_request_capture_is_off_when_both_log_switches_are_off() {
        let disabled = ProxyGatewaySettings {
            store_headers: false,
            store_request_body: false,
            ..Default::default()
        };
        assert!(plugin_request_capture(&disabled).is_none());

        let enabled = ProxyGatewaySettings {
            store_headers: true,
            store_request_body: true,
            log_max_body_size_kb: 128,
            ..Default::default()
        };
        let capture = plugin_request_capture(&enabled).expect("capture enabled");
        assert!(capture.headers);
        assert!(capture.body);
        assert_eq!(capture.max_body_bytes, 128 * 1024);

        // Master request log off: capture stays disabled even if detail flags remain true.
        let log_off = ProxyGatewaySettings {
            request_log_enabled: false,
            store_headers: true,
            store_request_body: true,
            ..Default::default()
        };
        assert!(plugin_request_capture(&log_off).is_none());

        // The host-side cap is a hard ceiling regardless of the setting.
        let oversized = ProxyGatewaySettings {
            store_headers: true,
            store_request_body: true,
            log_max_body_size_kb: 4096,
            ..Default::default()
        };
        assert_eq!(
            plugin_request_capture(&oversized)
                .expect("capture enabled")
                .max_body_bytes,
            MAX_PLUGIN_CAPTURE_BODY_BYTES
        );
    }

    #[test]
    fn plugin_wire_request_is_only_recorded_when_it_differs() {
        let settings = ProxyGatewaySettings {
            store_headers: true,
            store_request_body: true,
            ..Default::default()
        };
        let gateway_headers = HeaderMap::new();
        let wire = gateway_bridge::CapturedPluginRequest {
            url: "https://api.example.com/v1/chat/completions?key=secret".to_string(),
            method: "POST".to_string(),
            headers: vec![("x-api-key".to_string(), "secret".to_string())],
            body: Some(br#"{"model":"plugin"}"#.to_vec()),
            body_bytes: 18,
            truncated: false,
        };

        let captured = captured_plugin_request(
            Some(&wire),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &settings,
        );
        assert!(captured.plugin_rewrote);
        assert_eq!(
            captured.upstream_url_override.as_deref(),
            Some("https://api.example.com/v1/chat/completions?key=xxx")
        );
        assert_eq!(
            captured.plugin_body.as_deref(),
            Some(br#"{"model":"plugin"}"#.as_slice())
        );
        assert_eq!(captured.plugin_body_bytes, 18);
        assert!(captured.request_headers.is_some());

        // Identical wire request: nothing to record.
        let same_wire = gateway_bridge::CapturedPluginRequest {
            url: "https://api.example.com/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: Some(br#"{"model":"gateway"}"#.to_vec()),
            ..wire.clone()
        };
        let captured = captured_plugin_request(
            Some(&same_wire),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &settings,
        );
        assert!(!captured.plugin_rewrote);
        assert!(captured.plugin_body.is_none());
        assert!(captured.upstream_url_override.is_none());

        // Body storage off: the host is not asked for a body and nothing is stored.
        let body_off = ProxyGatewaySettings {
            store_headers: true,
            store_request_body: false,
            ..Default::default()
        };
        let no_body_wire = gateway_bridge::CapturedPluginRequest {
            url: "https://api.example.com/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: None,
            body_bytes: 0,
            truncated: false,
            ..wire.clone()
        };
        let captured = captured_plugin_request(
            Some(&no_body_wire),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &body_off,
        );
        assert!(!captured.plugin_rewrote);
        assert!(captured.plugin_body.is_none());

        // Truncated capture whose prefix and total length match gateway_body must
        // not be mistaken for a plugin body rewrite.
        let truncated_same_wire = gateway_bridge::CapturedPluginRequest {
            url: "https://api.example.com/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: Some(br#"{"model":"#.to_vec()),
            body_bytes: br#"{"model":"gateway"}"#.len() as u64,
            truncated: true,
            ..wire.clone()
        };
        let captured = captured_plugin_request(
            Some(&truncated_same_wire),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &settings,
        );
        assert!(!captured.plugin_rewrote);
        assert!(captured.plugin_body.is_none());
        assert!(!captured.plugin_body_truncated);

        // A truncated capture that really differs from the gateway body is a
        // plugin body change and must carry the truncation marker.
        let truncated_changed_wire = gateway_bridge::CapturedPluginRequest {
            url: "https://api.example.com/v1/chat/completions".to_string(),
            headers: Vec::new(),
            body: Some(br#"{"model":"plugin"#.to_vec()),
            body_bytes: 18,
            truncated: true,
            ..wire.clone()
        };
        let captured = captured_plugin_request(
            Some(&truncated_changed_wire),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &settings,
        );
        assert!(captured.plugin_rewrote);
        assert!(captured.plugin_body_truncated);
    }

    #[test]
    fn plugin_auth_header_changes_are_not_reported_as_rewrites() {
        let settings = ProxyGatewaySettings {
            store_headers: true,
            ..Default::default()
        };
        let mut gateway_headers = HeaderMap::new();
        gateway_headers.insert("x-plugin-trace", HeaderValue::from_static("1"));
        let wire = gateway_bridge::CapturedPluginRequest {
            url: "https://api.example.com/v1/chat/completions".to_string(),
            method: "POST".to_string(),
            headers: vec![
                ("authorization".to_string(), "Bearer plugin-token".to_string()),
                ("x-api-key".to_string(), "plugin-key".to_string()),
                ("x-plugin-trace".to_string(), "1".to_string()),
            ],
            body: Some(br#"{"model":"gateway"}"#.to_vec()),
            body_bytes: 19,
            truncated: false,
        };

        // Only the credentials the host re-injects differ (the gateway stripped
        // them): URL, body and non-sensitive headers are identical.
        let captured = captured_plugin_request(
            Some(&wire),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &settings,
        );
        assert!(!captured.plugin_rewrote);
        // Raw headers are still recorded for the detail; redaction is applied
        // when the JSONL row is written.
        assert!(captured.request_headers.as_ref().is_some_and(|headers| {
            headers
                .iter()
                .any(|(name, value)| name == "authorization" && value == "Bearer plugin-token")
        }));

        // A non-sensitive header difference is still a plugin rewrite.
        let changed = gateway_bridge::CapturedPluginRequest {
            headers: vec![
                ("authorization".to_string(), "Bearer plugin-token".to_string()),
                ("x-plugin-trace".to_string(), "2".to_string()),
            ],
            ..wire.clone()
        };
        let captured = captured_plugin_request(
            Some(&changed),
            br#"{"model":"gateway"}"#,
            "https://api.example.com/v1/chat/completions",
            &gateway_headers,
            &settings,
        );
        assert!(captured.plugin_rewrote);
    }

    #[test]
    fn middleware_early_failure_keeps_the_rewritten_body() {
        let state = MiddlewareState::new();
        let mut rewritten = debug_request(br#"{"model":"rewritten"}"#);
        rewritten.body = br#"{"model":"rewritten","plugin":true}"#.to_vec();
        let response = json_response(
            503,
            "Service Unavailable",
            json!({"error": "no_provider"}),
            "anthropic",
            None,
            "no provider",
        );

        let finalized =
            finalize_middleware_response(response, Some(&rewritten), &state);
        assert_eq!(
            finalized.upstream_request_body.as_deref(),
            Some(rewritten.body.as_slice())
        );
        assert!(finalized.middleware_state.is_some());
    }

    #[test]
    fn middleware_rewrites_are_merged_once_per_stage() {
        let mut observations = crate::coding::proxy_gateway::runtime::observations::RequestObservations::default();
        let request = vec!["rewrite-body".to_string()];
        let provider = vec!["provider-body".to_string()];
        let response = vec!["event-body".to_string()];
        observations.merge_middleware_rewrites(&request, &provider, &response);
        // The second merge (after a streaming response completed) must not
        // duplicate the entries already recorded.
        observations.merge_middleware_rewrites(&request, &provider, &response);

        let kinds: Vec<&str> = observations
            .rewrites
            .iter()
            .map(|rewrite| rewrite.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            vec![
                crate::coding::proxy_gateway::runtime::observations::REWRITE_PLUGIN_MIDDLEWARE_REQUEST,
                crate::coding::proxy_gateway::runtime::observations::REWRITE_PLUGIN_MIDDLEWARE_PROVIDER,
                crate::coding::proxy_gateway::runtime::observations::REWRITE_PLUGIN_MIDDLEWARE_RESPONSE,
            ]
        );
        assert_eq!(
            observations.rewrites[0].detail.as_deref(),
            Some("rewrite-body")
        );
    }
}

/// Reject forwarding an upstream request back into this gateway's own listener
/// (cc-switch cd9c7210) to prevent infinite loopback recursion and OOM. The
/// error message deliberately omits the URL so query-string API keys never leak.
fn ensure_not_self_loopback(
    upstream_url: &reqwest::Url,
    listen_addr: Option<std::net::SocketAddr>,
) -> Result<(), String> {
    let Some(listen_addr) = listen_addr else {
        return Ok(());
    };
    super::super::self_loop::ensure_url_not_self_loopback(upstream_url, listen_addr)
}
