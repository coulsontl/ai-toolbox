use super::content_encoding::{
    decompress_body, get_content_encoding_from_pairs, is_decompressed_body_too_large,
    is_supported_content_encoding,
};
use super::routes::match_gateway_route;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    CodexAuxTaskKind, GatewayAuxiliaryMetadata, GatewayCliKey, GatewayProviderAttempt,
    GatewayStreamOutcome, ProxyGatewaySettings,
};
use crate::coding::proxy_gateway::usage_parser::{SseTerminalKind, SseUsageCollector, TokenUsage};
use futures_util::{Stream, StreamExt};
use serde_json::{json, Value};
use std::io::Write;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time;

pub(super) const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1024;
pub(super) const MAX_REQUEST_BODY_BYTES: usize = 200 * 1024 * 1024;

pub(super) type DebugBodyStream =
    Pin<Box<dyn Stream<Item = Result<Vec<u8>, String>> + Send + 'static>>;

/// Distinguish a client disconnect (the client is gone, so writing more would
/// be wasted) from other write errors. Once the terminal event has already been
/// delivered, a subsequent disconnect still counts as a successful stream.
fn is_client_disconnect_error(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::WriteZero
    )
}

/// Errors that mean the upstream body's own framing/decode layer gave up
/// mid-stream even though the bytes already yielded (and forwarded to the
/// client) are valid. These are demoted to a clean stream EOF (issue #318):
/// the terminal-event detector, not the decoder's failure, decides Completed
/// vs Incomplete from what was actually delivered.
///
/// Text sources, lowercase-matched because both upstream paths wrap the raw
/// library error with "Failed to read upstream response body: ":
/// - reqwest 0.12 maps every hyper body-frame error to `Kind::Decode`, whose
///   display is "error decoding response body"; its `bytes_stream()` yields
///   that text for any mid-body failure on the reqwest path (system/custom
///   proxy modes);
/// - the header-preserving path formats the raw `hyper::Error` display, so the
///   same class of failure surfaces as hyper's own strings: "error reading a
///   body from connection" (`Kind::Body`, includes strict chunked-decoder
///   rejections) and "connection closed before message completed"
///   (`Kind::IncompleteMessage`, upstream dropped the connection before the
///   chunked terminator).
/// Other errors (idle timeout, closed hyper channel) keep their hard-failure
/// handling so real transport problems stay visible.
fn is_demotable_stream_body_error(error: &str) -> bool {
    let lowered = error.to_ascii_lowercase();
    lowered.contains("error decoding response body")
        || lowered.contains("error reading a body from connection")
        || lowered.contains("connection closed before message completed")
}

/// Classify how a streaming response ended for the client, mirroring axonhub's
/// `writeSSEStreamEnd` three-way priority:
/// - `Failed` terminal delivered (`error` / `response.failed` /
///   `response.completed`+`status=failed`) -> `Failed`: the stream ended
///   properly but carried a protocol failure;
/// - success terminal delivered -> `Completed` (success even if the client
///   disconnects immediately afterwards);
/// - `Incomplete` / `Canceled` terminal delivered -> the matching outcome, so
///   the gateway's own cross-protocol `response.completed`+`status=incomplete`
///   is not collapsed into `Completed`;
/// - explicit stream error (idle timeout / upstream stream error) -> `Failed`;
/// - client disconnected before the terminal event -> `Canceled`;
/// - stream ended at EOF without a terminal event and without an error ->
///   `Incomplete` (a failed stream the client read as a truncated success).
fn classify_stream_outcome(
    write_result: &std::io::Result<()>,
    terminal_kind_delivered: Option<SseTerminalKind>,
    idle_timeout: bool,
    upstream_stream_error: bool,
) -> GatewayStreamOutcome {
    match terminal_kind_delivered {
        Some(SseTerminalKind::Failed) => GatewayStreamOutcome::Failed,
        Some(SseTerminalKind::Success) => GatewayStreamOutcome::Completed,
        Some(SseTerminalKind::Incomplete) => GatewayStreamOutcome::Incomplete,
        Some(SseTerminalKind::Canceled) => GatewayStreamOutcome::Canceled,
        None => {
            let client_disconnected = write_result
                .as_ref()
                .err()
                .is_some_and(is_client_disconnect_error);
            if idle_timeout || upstream_stream_error {
                GatewayStreamOutcome::Failed
            } else if client_disconnected {
                GatewayStreamOutcome::Canceled
            } else {
                GatewayStreamOutcome::Incomplete
            }
        }
    }
}

/// Render a protocol-dialect SSE error event so the client receives a clear
/// failure instead of a silently truncated chunked stream. The shape follows
/// the client's own protocol: Anthropic `event: error`, Responses
/// `response.failed`, Gemini's `{code,message,status}` envelope, and a generic
/// chat-compat error object for OpenAI Chat / unknown routes. Only meaningful
/// for SSE responses.
fn render_stream_error_event(
    source_protocol: Option<AiProtocol>,
    code: &str,
    message: &str,
) -> Vec<u8> {
    let body = match source_protocol {
        Some(AiProtocol::AnthropicMessages) => {
            let payload = serde_json::json!({
                "type": "error",
                "error": {
                    "type": "api_error",
                    "message": message,
                },
            });
            format!(
                "event: error\ndata: {}\n\n",
                serde_json::to_string(&payload).unwrap_or_default()
            )
        }
        Some(AiProtocol::OpenAiResponses) => {
            let payload = serde_json::json!({
                "type": "response.failed",
                "response": {
                    "id": "resp_gateway_stream_error",
                    "object": "response",
                    "status": "failed",
                    "error": {
                        "code": code,
                        "message": message,
                    },
                },
            });
            format!(
                "event: response.failed\ndata: {}\n\n",
                serde_json::to_string(&payload).unwrap_or_default()
            )
        }
        Some(AiProtocol::GeminiNative) => {
            // Gemini's native error envelope is `{"error":{"code":<numeric>,
            // "message":..,"status":..}}` (see `transformer::gemini::convert`).
            // Map the internal category string to an HTTP-like numeric code so
            // `gemini_stream_error` produces a valid Gemini status; otherwise it
            // falls back to 500 / INTERNAL.
            let gemini_code = match code {
                "stream_idle_timeout" => "408",
                _ => "500",
            };
            let payload = crate::coding::proxy_gateway::transformer::gemini_stream_error(
                gemini_code,
                message,
            );
            format!(
                "data: {}\n\n",
                serde_json::to_string(&payload).unwrap_or_default()
            )
        }
        // OpenAI Chat and unknown routes: a generic chat-compatible error object.
        _ => {
            let payload = serde_json::json!({
                "error": {
                    "message": message,
                    "type": "server_error",
                    "code": code,
                },
            });
            format!(
                "data: {}\n\n",
                serde_json::to_string(&payload).unwrap_or_default()
            )
        }
    };
    body.into_bytes()
}

/// Whether the response is being delivered as an SSE stream, so an error event
/// rendered in the client's protocol dialect is meaningful.
fn response_is_sse(headers: &[(String, String)]) -> bool {
    header_value(headers, "content-type")
        .map(|value| value.to_ascii_lowercase().contains("text/event-stream"))
        .unwrap_or(false)
}

/// Lowercase media type of a `Content-Type` value, without parameters.
pub(super) fn normalized_media_type(content_type: &str) -> String {
    content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

/// Whether these response headers describe a binary media type whose stream
/// must bypass SSE/text parsing and body snapshots.
pub(super) fn response_is_binary(headers: &[(String, String)]) -> bool {
    header_value(headers, "content-type").is_some_and(|value| {
        let media = normalized_media_type(value);
        media.starts_with("audio/")
            || media.starts_with("image/")
            || media.starts_with("video/")
            || media == "application/octet-stream"
    })
}

/// Classify how a non-SSE streaming body ended. There is no protocol terminal
/// event to observe, so a clean transport EOF is a completed stream.
fn classify_non_sse_stream_outcome(
    write_result: &std::io::Result<()>,
    idle_timeout: bool,
    upstream_stream_error: bool,
) -> GatewayStreamOutcome {
    if idle_timeout || upstream_stream_error {
        return GatewayStreamOutcome::Failed;
    }
    match write_result {
        Ok(()) => GatewayStreamOutcome::Completed,
        Err(error) if is_client_disconnect_error(error) => GatewayStreamOutcome::Canceled,
        Err(_) => GatewayStreamOutcome::Failed,
    }
}

#[derive(Clone)]
pub(super) struct SharedBodySnapshot {
    inner: Arc<Mutex<BodySnapshot>>,
}

struct BodySnapshot {
    body: Vec<u8>,
    total_bytes: u64,
    max_bytes: usize,
}

impl SharedBodySnapshot {
    pub(super) fn new(max_bytes: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BodySnapshot {
                body: Vec::new(),
                total_bytes: 0,
                max_bytes,
            })),
        }
    }

    pub(super) fn push(&self, chunk: &[u8]) {
        let Ok(mut snapshot) = self.inner.lock() else {
            return;
        };
        snapshot.total_bytes = snapshot.total_bytes.saturating_add(chunk.len() as u64);
        if snapshot.max_bytes == 0 || snapshot.body.len() >= snapshot.max_bytes {
            return;
        }
        let remaining = snapshot.max_bytes.saturating_sub(snapshot.body.len());
        snapshot
            .body
            .extend_from_slice(&chunk[..chunk.len().min(remaining)]);
    }

    pub(super) fn read(&self) -> (Vec<u8>, u64) {
        let Ok(snapshot) = self.inner.lock() else {
            return (Vec::new(), 0);
        };
        (snapshot.body.clone(), snapshot.total_bytes)
    }
}

#[derive(Debug, Clone)]
pub(super) struct DebugHttpRequest {
    pub(super) id: u64,
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

pub(super) struct DebugHttpResponse {
    pub(super) privacy: Option<crate::coding::proxy_gateway::privacy::PrivacyRequest>,
    /// Set when privacy was intentionally skipped for the final attempt. When
    /// present, `privacy` stays `None`, the response is not restored, and
    /// observability must not treat the missing mapping as a failure.
    pub(super) privacy_skip: Option<crate::coding::proxy_gateway::privacy::PrivacySkip>,
    pub(super) status_code: u16,
    pub(super) status_text: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
    pub(super) body_stream: Option<DebugBodyStream>,
    /// Minimum idle budget for this response's body stream when a wrapper may
    /// legitimately pause it longer than the CLI's configured
    /// `streaming_idle_timeout_secs` (e.g. Claude safeguards holding terminal
    /// frames while the classifier runs). `None` keeps the configured value.
    pub(super) stream_idle_timeout_override_secs: Option<u64>,
    pub(super) response_body_bytes: u64,
    pub(super) token_usage: TokenUsage,
    pub(super) first_token_ms: Option<u64>,
    pub(super) is_streaming: bool,
    pub(super) cli_key: Option<GatewayCliKey>,
    pub(super) route_name: String,
    pub(super) provider_id: Option<String>,
    pub(super) provider_name: Option<String>,
    pub(super) provider_type: Option<String>,
    pub(super) cost_multiplier: Option<String>,
    pub(super) pricing_model_source: Option<String>,
    /// Provider-level extra multipliers for the Fast / Ultrafast service tiers,
    /// captured from the effective provider at request time. Observability picks
    /// one based on the tier actually billed.
    pub(super) fast_cost_multiplier: Option<String>,
    pub(super) ultrafast_cost_multiplier: Option<String>,
    pub(super) requested_model: Option<String>,
    pub(super) upstream_model_id: Option<String>,
    pub(super) upstream_model_name: Option<String>,
    /// Codex auxiliary-task classification, when the request was one.
    pub(super) aux_task: Option<CodexAuxTaskKind>,
    /// `explicit` / `main` / `auto_kept` / `auto_fallback` / `none`.
    pub(super) aux_route_source: Option<String>,
    /// Detail-only auxiliary metadata (raw kind, target protocol, shaping).
    pub(super) auxiliary: Option<GatewayAuxiliaryMetadata>,
    /// Canonical service tier (`fast` / `ultrafast`) the upstream confirmed in
    /// its own response envelope. `None` when the upstream never confirmed a
    /// premium tier, so billing falls back to the requested tier.
    pub(super) served_service_tier: Option<String>,
    /// Which side wrote the `compaction` item on a Codex remote compaction v2
    /// turn: `native` when the upstream answered with its own item, `fallback`
    /// when the trigger was offered and refused before the Gateway summarized,
    /// `simulated` when the target protocol could never have served it natively.
    /// `None` on every other turn, and on a compaction turn that failed before
    /// either side wrote anything.
    pub(super) compaction_mode: Option<String>,
    pub(super) upstream_request_body: Option<Vec<u8>>,
    /// Headers actually sent to the upstream (gateway-built or captured from a
    /// plugin provider's host). Raw here; observability redacts before writing.
    pub(super) upstream_request_headers: Option<Vec<(String, String)>>,
    /// Body a plugin provider really sent when it differs from
    /// `upstream_request_body`. Detail-only; `None` when identical.
    pub(super) plugin_request_body: Option<Vec<u8>>,
    /// Original (pre-truncation) length reported by the plugin host.
    pub(super) plugin_request_body_bytes: u64,
    /// The host's capture cap cut `plugin_request_body`, so it is a prefix of
    /// the body the plugin really sent even when it fits the log size limit.
    pub(super) plugin_request_body_truncated: bool,
    /// Identifier of the plugin account that actually served the request (the
    /// host-side account key, never a credential). `None` for non-plugin
    /// providers and for plugin attempts that failed before one was chosen.
    pub(super) plugin_account: Option<String>,
    /// Kept so a streaming `onEvent` middleware's rewrites can be merged after
    /// the stream has been consumed, right before the detail row is written.
    pub(super) middleware_state: Option<crate::plugins::middleware_rt::MiddlewareState>,
    /// Protocol of the final upstream attempt, independent of the client protocol.
    pub(super) target_protocol: Option<AiProtocol>,
    pub(super) upstream_response_body: Option<Vec<u8>>,
    pub(super) upstream_response_body_bytes: u64,
    pub(super) upstream_response_body_stream_snapshot: Option<SharedBodySnapshot>,
    /// Original HTTP status code the upstream returned for this response, before
    /// the gateway rewrites a failure into its own 502 envelope. Populated when the
    /// gateway substitutes a synthetic status (e.g. a 200 SSE stream that carried an
    /// error envelope becomes 502) so request detail can still surface the real code.
    pub(super) upstream_status_code: Option<u16>,
    pub(super) upstream_url: Option<String>,
    pub(super) error_category: Option<String>,
    pub(super) attempt_count: u32,
    pub(super) provider_attempt_count: u32,
    pub(super) provider_attempts: Vec<GatewayProviderAttempt>,
    pub(super) failover: bool,
    pub(super) note: String,
    /// Client-facing protocol of the request that produced this response. Used to
    /// render a protocol-dialect error event when the stream ends abnormally.
    pub(super) source_protocol: Option<AiProtocol>,
    /// How the streaming response actually ended for the client. Set by
    /// `write_streaming_body` from the terminal-event verdict; `NotStreaming`
    /// for non-streaming responses. Drives `success` in observability instead of
    /// the (already-sent) HTTP status code.
    pub(super) stream_outcome: GatewayStreamOutcome,
    /// Whether a protocol terminal event actually reached the client. A
    /// protocol-legal `response.incomplete` (e.g. `max_tokens`) and a bare EOF
    /// truncation both classify as `Incomplete`; only the latter is an upstream
    /// failure, so health correction keys off this flag.
    pub(super) stream_terminal_delivered: bool,
    /// Native-tool and rewrite markers for the detail dialog. Persisted only in
    /// the JSONL detail, never in the SQLite summary.
    pub(super) observations: super::observations::RequestObservations,
    /// In-flight tracking handle for this request, when one was registered at
    /// the gateway entrance. Observability finishes it after the row is
    /// written; dropping it earlier removes the live row.
    pub(super) live_request: Option<Arc<super::live_requests::LiveRequestGuard>>,
    /// Generated plugin API key that authenticated the request, if any. Only
    /// `/plugin/...` inference routes ever set it.
    pub(super) api_key_id: Option<String>,
    /// Concurrency permit held for this request until completion. Streaming
    /// responses move it into the body stream wrapper instead.
    pub(super) rate_limit_lease: Option<super::channel_rate_limit::ChannelRateLimitLease>,
    /// Token recorder for TPM write-back once response usage is known.
    pub(super) rate_limit_recorder: Option<super::channel_rate_limit::RateLimitTokenRecorder>,
    /// Concurrency permit held for the API key that authenticated this request.
    /// Independent of the downstream channel lease; streaming responses move it
    /// into an outer body stream wrapper instead. Boxed so the response struct
    /// stays compact enough for deep debug-mode poll stacks.
    pub(super) api_key_rate_limit_lease:
        Option<Box<super::channel_rate_limit::ChannelRateLimitLease>>,
    /// Token recorder for API key TPM write-back once response usage is known.
    pub(super) api_key_rate_limit_recorder:
        Option<Box<super::channel_rate_limit::RateLimitTokenRecorder>>,
    /// Present when this is a locally generated channel rate-limit 429.
    pub(super) rate_limit_rejection: Option<crate::plugins::channel_rate_limit::RateLimitRejection>,
    /// Security-audit outcome for this request (`api_key`, `loopback_open`,
    /// `rejected_*`, …). Filled by the auth layer and the request wrapper.
    pub(super) auth_outcome: Option<String>,
    /// Name snapshot of the plugin API key that authenticated this request.
    pub(super) api_key_name: Option<String>,
    /// Normalized client IP (`IPv4-mapped IPv6` unmapped), filled by the
    /// transport/route wrapper before observability persistence.
    pub(super) client_ip: Option<String>,
    /// Sanitized `User-Agent` request header, filled by the route wrapper.
    pub(super) user_agent: Option<String>,
}

impl DebugHttpResponse {
    pub(super) fn upstream_response_body_snapshot(&self) -> Option<(Vec<u8>, u64)> {
        if let Some(body) = &self.upstream_response_body {
            return Some((body.clone(), self.upstream_response_body_bytes));
        }
        self.upstream_response_body_stream_snapshot
            .as_ref()
            .map(SharedBodySnapshot::read)
    }
}

#[derive(Debug)]
pub(super) enum ReadHttpRequestError {
    BodyTooLarge {
        /// Parsed request metadata with an empty body so observability and 413
        /// rendering have the route/method/path without retaining the oversized payload.
        request: DebugHttpRequest,
        declared_bytes: Option<u64>,
        received_bytes: usize,
        limit_bytes: usize,
    },
    Io(std::io::Error),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InboundBodyDecodeError {
    TooLarge {
        encoding: String,
        compressed_bytes: usize,
        limit_bytes: usize,
    },
    Invalid(String),
}

pub(super) async fn read_http_request_with_limit(
    stream: &mut TcpStream,
    request_id: u64,
    max_body_bytes: usize,
) -> Result<DebugHttpRequest, ReadHttpRequestError> {
    let mut raw = Vec::new();
    let mut header_end = None;
    let mut buffer = [0_u8; 8192];

    while header_end.is_none() {
        let read = time::timeout(Duration::from_secs(2), stream.read(&mut buffer))
            .await
            .map_err(|_| {
                ReadHttpRequestError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out reading gateway request headers",
                ))
            })?
            .map_err(ReadHttpRequestError::Io)?;
        if read == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..read]);
        if raw.len() > MAX_REQUEST_HEADER_BYTES {
            return Err(ReadHttpRequestError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Gateway request headers exceed the maximum allowed size",
            )));
        }
        header_end = find_header_end(&raw);
    }

    let header_end = header_end.unwrap_or(raw.len());
    let mut header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
    while header_text.ends_with('\n') || header_text.ends_with('\r') {
        header_text.pop();
    }

    let mut lines = header_text.lines();
    let first_line = lines.next().unwrap_or_default().trim().to_string();
    let mut first_parts = first_line.split_whitespace();
    let method = first_parts.next().unwrap_or_default().to_string();
    let path = first_parts.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        .filter(|(name, _)| {
            // The internal-safeguards marker may only be set by in-process
            // classifier requests. External clients must never be able to
            // spoof it and bypass guards or privacy handling.
            !name.eq_ignore_ascii_case(super::compat::claude_safeguards::INTERNAL_SAFEGUARD_HEADER)
        })
        .collect();

    let body_start = header_end.min(raw.len());
    let declared_bytes =
        header_value(&headers, "content-length").and_then(|value| value.trim().parse::<u64>().ok());
    if let Some(declared) = declared_bytes {
        if declared > max_body_bytes as u64 {
            return Err(ReadHttpRequestError::BodyTooLarge {
                request: DebugHttpRequest {
                    id: request_id,
                    method,
                    path,
                    headers,
                    body: Vec::new(),
                },
                declared_bytes: Some(declared),
                received_bytes: raw.len().saturating_sub(body_start),
                limit_bytes: max_body_bytes,
            });
        }
    }

    let content_length = declared_bytes.unwrap_or(0) as usize;
    let mut body = raw[body_start..].to_vec();
    if body.len() > max_body_bytes {
        let received_bytes = body.len();
        return Err(ReadHttpRequestError::BodyTooLarge {
            request: DebugHttpRequest {
                id: request_id,
                method,
                path,
                headers,
                body: Vec::new(),
            },
            declared_bytes,
            received_bytes,
            limit_bytes: max_body_bytes,
        });
    }
    while body.len() < content_length {
        let read = time::timeout(Duration::from_secs(30), stream.read(&mut buffer))
            .await
            .map_err(|_| {
                ReadHttpRequestError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out reading gateway request body",
                ))
            })?
            .map_err(ReadHttpRequestError::Io)?;
        if read == 0 {
            break;
        }
        if body.len().saturating_add(read) > max_body_bytes {
            let received_bytes = body.len().saturating_add(read);
            return Err(ReadHttpRequestError::BodyTooLarge {
                request: DebugHttpRequest {
                    id: request_id,
                    method,
                    path,
                    headers,
                    body: Vec::new(),
                },
                declared_bytes,
                received_bytes,
                limit_bytes: max_body_bytes,
            });
        }
        body.extend_from_slice(&buffer[..read]);
    }

    Ok(DebugHttpRequest {
        id: request_id,
        method,
        path,
        headers,
        body,
    })
}

#[cfg(test)]
pub(super) async fn read_http_request(
    stream: &mut TcpStream,
    request_id: u64,
) -> std::io::Result<DebugHttpRequest> {
    read_http_request_with_limit(stream, request_id, MAX_REQUEST_BODY_BYTES)
        .await
        .map_err(|error| match error {
            ReadHttpRequestError::BodyTooLarge { limit_bytes, .. } => std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "Gateway request body exceeds the maximum allowed size ({limit_bytes} bytes)"
                ),
            ),
            ReadHttpRequestError::Io(io_error) => io_error,
        })
}

pub(super) fn request_body_too_large_response(
    path: &str,
    declared_bytes: Option<u64>,
    limit_bytes: usize,
    reason_prefix: &str,
) -> DebugHttpResponse {
    let limit_mib = limit_bytes / (1024 * 1024);
    let limit_display = if limit_bytes % (1024 * 1024) == 0 && limit_mib > 0 {
        format!("{limit_mib} MiB ({limit_bytes} bytes)")
    } else {
        format!("{limit_bytes} bytes")
    };
    let message = match declared_bytes {
        Some(declared) => format!(
            "{reason_prefix} ({declared} bytes exceeds the maximum allowed size of {limit_display})"
        ),
        None => format!("{reason_prefix} (exceeds the maximum allowed size of {limit_display})"),
    };
    let mut error_object = json!({
        "type": "invalid_request_error",
        "code": "request_body_too_large",
        "message": message,
        "max_bytes": limit_bytes,
    });
    if let Some(declared) = declared_bytes {
        error_object["declared_bytes"] = json!(declared);
    }
    let route = match_gateway_route(path);
    let route_name = route
        .as_ref()
        .map(|matched| matched.route_name)
        .unwrap_or("request_size_limit");
    let mut response = json_response(
        413,
        "Content Too Large",
        json!({ "error": error_object }),
        route_name,
        None,
        &message,
    );
    response.cli_key = route.map(|matched| matched.cli_key);
    response.error_category = Some("request_body_too_large".to_string());
    response
}

/// Decode inbound compressed request bodies before JSON routing/conversion.
///
/// Codex Desktop official-login clients commonly send `Content-Encoding: zstd`.
/// After a successful decode, entity headers that no longer match the body are
/// stripped so later forwarding rebuilds length/encoding from the plain JSON.
#[cfg(test)]
pub(super) fn decode_inbound_request_body(
    request: &mut DebugHttpRequest,
) -> Result<(), InboundBodyDecodeError> {
    decode_inbound_request_body_with_limit(request, MAX_REQUEST_BODY_BYTES)
}

pub(super) fn decode_inbound_request_body_with_limit(
    request: &mut DebugHttpRequest,
    max_body_bytes: usize,
) -> Result<(), InboundBodyDecodeError> {
    let Some(encoding) = get_content_encoding_from_pairs(&request.headers) else {
        return Ok(());
    };

    if !is_supported_content_encoding(&encoding) {
        return Err(InboundBodyDecodeError::Invalid(format!(
            "Unsupported request content-encoding: {encoding}"
        )));
    }

    let compressed_bytes = request.body.len();
    let decompressed = match decompress_body(&encoding, &request.body, max_body_bytes) {
        Ok(Some(decompressed)) => decompressed,
        Ok(None) => {
            return Err(InboundBodyDecodeError::Invalid(format!(
                "Unsupported request content-encoding: {encoding}"
            )));
        }
        Err(error) if is_decompressed_body_too_large(&error) => {
            return Err(InboundBodyDecodeError::TooLarge {
                encoding,
                compressed_bytes,
                limit_bytes: max_body_bytes,
            });
        }
        Err(error) => {
            return Err(InboundBodyDecodeError::Invalid(format!(
                "Failed to decompress request body ({encoding}): {error}"
            )));
        }
    };

    request.body = decompressed;
    request.headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-encoding")
            && !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("transfer-encoding")
    });
    Ok(())
}

pub(super) fn json_response(
    status_code: u16,
    status_text: &str,
    value: Value,
    route_name: &str,
    upstream_url: Option<String>,
    note: &str,
) -> DebugHttpResponse {
    let body = serde_json::to_vec(&value)
        .unwrap_or_else(|_| br#"{"error":"response_serialize_failed"}"#.to_vec());
    DebugHttpResponse {
        privacy: None,
        privacy_skip: None,
        status_code,
        status_text: status_text.to_string(),
        headers: vec![("Content-Type".to_string(), "application/json".to_string())],
        response_body_bytes: body.len() as u64,
        body,
        body_stream: None,
        stream_idle_timeout_override_secs: None,
        token_usage: TokenUsage::default(),
        first_token_ms: None,
        is_streaming: false,
        cli_key: None,
        route_name: route_name.to_string(),
        provider_id: None,
        provider_name: None,
        provider_type: None,
        cost_multiplier: None,
        pricing_model_source: None,
        requested_model: None,
        upstream_model_id: None,
        upstream_model_name: None,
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
        plugin_account: None,
        middleware_state: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
        upstream_response_body_stream_snapshot: None,
        upstream_status_code: None,
        upstream_url,
        error_category: None,
        attempt_count: 0,
        provider_attempt_count: 0,
        provider_attempts: Vec::new(),
        failover: false,
        note: note.to_string(),
        source_protocol: None,
        target_protocol: None,
        stream_outcome: GatewayStreamOutcome::NotStreaming,
        stream_terminal_delivered: false,
        observations: Default::default(),
        live_request: None,
        api_key_id: None,
        rate_limit_lease: None,
        rate_limit_recorder: None,
        api_key_rate_limit_lease: None,
        api_key_rate_limit_recorder: None,
        rate_limit_rejection: None,
        auth_outcome: None,
        api_key_name: None,
        client_ip: None,
        user_agent: None,
    }
}

pub(super) fn empty_response(
    status_code: u16,
    status_text: &str,
    route_name: &str,
    note: &str,
) -> DebugHttpResponse {
    DebugHttpResponse {
        privacy: None,
        privacy_skip: None,
        status_code,
        status_text: status_text.to_string(),
        headers: Vec::new(),
        response_body_bytes: 0,
        body: Vec::new(),
        body_stream: None,
        stream_idle_timeout_override_secs: None,
        token_usage: TokenUsage::default(),
        first_token_ms: None,
        is_streaming: false,
        cli_key: None,
        route_name: route_name.to_string(),
        provider_id: None,
        provider_name: None,
        provider_type: None,
        cost_multiplier: None,
        pricing_model_source: None,
        requested_model: None,
        upstream_model_id: None,
        upstream_model_name: None,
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
        plugin_account: None,
        middleware_state: None,
        upstream_response_body: None,
        upstream_response_body_bytes: 0,
        upstream_response_body_stream_snapshot: None,
        upstream_status_code: None,
        upstream_url: None,
        error_category: None,
        attempt_count: 0,
        provider_attempt_count: 0,
        provider_attempts: Vec::new(),
        failover: false,
        note: note.to_string(),
        source_protocol: None,
        target_protocol: None,
        stream_outcome: GatewayStreamOutcome::NotStreaming,
        stream_terminal_delivered: false,
        observations: Default::default(),
        live_request: None,
        api_key_id: None,
        rate_limit_lease: None,
        rate_limit_recorder: None,
        api_key_rate_limit_lease: None,
        api_key_rate_limit_recorder: None,
        rate_limit_rejection: None,
        auth_outcome: None,
        api_key_name: None,
        client_ip: None,
        user_agent: None,
    }
}

/// Claude Code binds replayed signed thinking blocks to the model it asked
/// for, so a successful Anthropic response echoes the requested model even
/// when a relay or provider echoed a different one (cc-switch 50473613).
fn rewrite_client_visible_anthropic_model(response: &mut DebugHttpResponse) {
    if response.body_stream.is_some() {
        return;
    }
    let Some(client_model) = super::compat::anthropic_response_model::should_rewrite_response_model(
        response.cli_key,
        response.source_protocol,
        response.status_code,
        response.requested_model.as_deref(),
    ) else {
        return;
    };
    if !super::compat::anthropic_response_model::rewrite_anthropic_response_body(
        &mut response.body,
        &client_model,
    ) {
        return;
    }
    response.response_body_bytes = response.body.len() as u64;
    // The body changed: a stale length or entity validator would describe the
    // upstream bytes, not what the client receives.
    response.headers.retain(|(name, _)| {
        !matches!(
            name.to_ascii_lowercase().as_str(),
            "content-length" | "etag" | "content-md5"
        )
    });
}

pub(super) async fn write_response(
    stream: &mut TcpStream,
    response: &mut DebugHttpResponse,
    started_instant: Instant,
    settings: &ProxyGatewaySettings,
) -> std::io::Result<()> {
    rewrite_client_visible_anthropic_model(response);
    let mut header = Vec::new();
    write!(
        &mut header,
        "HTTP/1.1 {} {}\r\n",
        response.status_code, response.status_text
    )?;
    let mut has_content_length = false;
    let mut has_connection = false;
    let streaming = response.body_stream.is_some();
    for (name, value) in &response.headers {
        if streaming
            && (name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("transfer-encoding"))
        {
            continue;
        }
        if name.eq_ignore_ascii_case("content-length") {
            has_content_length = true;
        }
        if name.eq_ignore_ascii_case("connection") {
            has_connection = true;
        }
        write!(&mut header, "{}: {}\r\n", name, value)?;
    }
    if streaming {
        write!(&mut header, "Transfer-Encoding: chunked\r\n")?;
    } else if !has_content_length {
        write!(&mut header, "Content-Length: {}\r\n", response.body.len())?;
    }
    if !has_connection {
        write!(&mut header, "Connection: close\r\n")?;
    }
    write!(&mut header, "\r\n")?;
    stream.write_all(&header).await?;
    if streaming {
        write_streaming_body(stream, response, started_instant, settings).await?;
    } else {
        // A non-streaming reply from an upstream is already fully received here;
        // mark it as the "output arrived" stage for the live list. Local errors
        // never reached an upstream and keep their previous phase.
        if response.upstream_url.is_some() {
            if let Some(live) = response.live_request.as_ref() {
                live.set_phase(
                    crate::coding::proxy_gateway::types::GatewayLiveRequestPhase::Streaming,
                );
            }
        }
        stream.write_all(&response.body).await?;
    }
    stream.flush().await
}

/// Wait for the downstream client socket to close (EOF) or reset while we
/// are idle waiting for the next upstream streaming chunk.
///
/// Returns `Some(error)` when the client disconnected, or `None` if the
/// client unexpectedly sent buffered bytes (caller stops watching to avoid
/// busy-spinning on unread data).
async fn wait_for_client_disconnect(stream: &TcpStream) -> Option<std::io::Error> {
    let mut buf = [0_u8; 1];
    match stream.peek(&mut buf).await {
        Ok(0) => Some(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "client closed streaming connection",
        )),
        Ok(_) => None,
        Err(error) => Some(error),
    }
}

async fn write_streaming_body(
    stream: &mut TcpStream,
    response: &mut DebugHttpResponse,
    started_instant: Instant,
    settings: &ProxyGatewaySettings,
) -> std::io::Result<()> {
    let mut body_stream = match response.body_stream.take() {
        Some(body_stream) => body_stream,
        None => return Ok(()),
    };
    // The collector drives both token usage (needs cli_key at merge time) and
    // terminal-event tracking (independent of cli_key). Create it unconditionally
    // so a stream without a cli identity still gets a correct verdict and
    // client-facing error event instead of being misclassified as incomplete.
    // A cross-protocol route means these bytes were written by our own
    // conversion layer: its `message_start` usage is a client-facing request
    // estimate and the final `message_delta` holds the real totals, so the
    // estimate must not be recorded and the upstream "start may be a context
    // estimate" rule must not run on it.
    let gateway_generated = matches!(
        (response.source_protocol, response.target_protocol),
        (Some(source), Some(target)) if source != target
    );
    let mut usage_collector = SseUsageCollector::with_provider_type_and_origin(
        response.provider_type.as_deref(),
        gateway_generated,
    );
    // Hosted-tool markers are scanned on the bytes actually forwarded, so the
    // detail dialog can say whether the upstream really ran a native tool. This
    // is independent of body storage, which is off by default.
    //
    // The scan is a byte search, so it has to use the dialect those bytes are
    // in: the stream reaching this writer has already been converted to the
    // *client's* protocol when a conversion route applied. Scanning it with the
    // upstream dialect found nothing on every cross-protocol turn, which made
    // the flag flip with `stream` alone (the non-streaming path reads the
    // pre-conversion body in `target_protocol`).
    let mut used_tool_scanner = super::observations::UsedToolScanner::new(
        response
            .source_protocol
            .or(response.target_protocol)
            .unwrap_or(AiProtocol::OpenAiResponses),
    );
    response.response_body_bytes = 0;
    response.body.clear();
    let configured_idle_timeout_secs = response
        .cli_key
        .map(|cli_key| {
            settings
                .effective_app_config(cli_key)
                .streaming_idle_timeout_secs
        })
        .unwrap_or(settings.streaming_idle_timeout_secs)
        .max(1);
    // A wrapped stream can legitimately pause longer than the CLI's idle budget
    // (the Claude safeguards wrapper waits for the classifier at EOF).
    let idle_timeout_secs =
        configured_idle_timeout_secs.max(response.stream_idle_timeout_override_secs.unwrap_or(0));
    let idle_timeout = Duration::from_secs(idle_timeout_secs);
    let is_sse = response_is_sse(&response.headers);
    let is_binary_response = response_is_binary(&response.headers);
    // Streaming bodies are forwarded verbatim, not decompressed. A compressed
    // SSE body cannot be parsed as UTF-8 by the model rewrite or the first-
    // output probe, so leave it untouched and fall back to first-chunk timing.
    let content_encoded = get_content_encoding_from_pairs(&response.headers).is_some();
    if is_sse && !content_encoded {
        if let Some(client_model) =
            super::compat::anthropic_response_model::should_rewrite_response_model(
                response.cli_key,
                response.source_protocol,
                response.status_code,
                response.requested_model.as_deref(),
            )
        {
            body_stream =
                super::compat::anthropic_response_model::wrap_anthropic_response_model_rewrite_sse_stream(
                    body_stream,
                    client_model,
                );
        }
    }
    // Count latency from the first event that actually carries model output;
    // lifecycle frames (`message_start`, `response.created`, role-only deltas)
    // arrive earlier and would understate TTFT. Chunks are read from the
    // wrapped stream so this sees the client-facing protocol. Binary streams
    // have no protocol events, so they skip the probe and use first chunk time.
    let mut first_output_probe = (!is_binary_response).then(|| {
        super::first_output::FirstOutputProbe::new(
            is_sse && !content_encoded,
            response.source_protocol.or(response.target_protocol),
        )
    });

    let mut write_result: std::io::Result<()> = Ok(());
    let mut client_write_failed = false;
    let mut terminal_kind_delivered: Option<SseTerminalKind> = None;
    let mut idle_timeout_hit = false;
    let mut upstream_stream_error = false;
    // Set when the upstream body's framing/decode layer gave up mid-stream (see
    // `is_demotable_stream_body_error`) even though the bytes already forwarded
    // to the client are valid. Suppresses the synthetic error-event injection
    // below so the already-forwarded bytes are not corrupted by a trailing error
    // envelope the client cannot parse.
    let mut demoted_body_decode_error = false;
    // True only when the upstream body stream ended in a clean EOF (`None`),
    // not on a timeout, transport error or client write failure.
    let mut natural_upstream_eof = false;
    // While idle waiting for the next upstream chunk, watch the downstream
    // client socket so a client abort releases the concurrency leases (API key
    // + channel `LeaseBoundStream`) and the upstream connection promptly
    // instead of waiting for the next chunk or the idle timeout.
    let mut watch_client_disconnect = true;
    loop {
        let next_chunk = if watch_client_disconnect {
            tokio::select! {
                biased;
                next_chunk = time::timeout(idle_timeout, body_stream.next()) => next_chunk,
                disconnect = wait_for_client_disconnect(stream) => {
                    match disconnect {
                        Some(error) => {
                            client_write_failed = true;
                            write_result = Err(error);
                            break;
                        }
                        None => {
                            watch_client_disconnect = false;
                            continue;
                        }
                    }
                }
            }
        } else {
            time::timeout(idle_timeout, body_stream.next()).await
        };
        let next_chunk = match next_chunk {
            Ok(next_chunk) => next_chunk,
            Err(_) => {
                response.error_category = Some("stream_idle_timeout".to_string());
                response.note = format!(
                    "upstream streaming response was idle for {} seconds",
                    idle_timeout.as_secs()
                );
                idle_timeout_hit = true;
                write_result = Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    response.note.clone(),
                ));
                break;
            }
        };
        let Some(chunk_result) = next_chunk else {
            natural_upstream_eof = true;
            break;
        };
        let chunk = match chunk_result {
            Ok(chunk) => chunk,
            Err(error) => {
                // reqwest 0.12 surfaces every hyper body-frame error as "error
                // decoding response body", and the header-preserving path surfaces
                // the raw hyper display; both mean the body framing layer rejected
                // the stream mid-flight while the bytes already forwarded stay
                // valid. Treating that as a hard failure injects a synthetic error
                // event after the real data, breaking the client's SSE decoder
                // (issue #318, where relay chunked framing was non-standard yet the
                // payload had already been yielded). Demote it to a clean stream
                // EOF instead: the terminal detector decides Completed vs
                // Incomplete from what was actually delivered.
                if is_demotable_stream_body_error(&error) {
                    log::warn!("demoting upstream body decode error to clean stream EOF: {error}");
                    demoted_body_decode_error = true;
                    // Keep the raw reason in the summary note so these rows stay
                    // distinguishable from a plain empty stream in request logs.
                    response.note =
                        format!("upstream body decode error demoted to clean stream EOF: {error}");
                    break;
                }
                upstream_stream_error = true;
                response.error_category = Some(
                    if error.starts_with("privacy_") {
                        "privacy_restore_failed"
                    } else {
                        "stream_error"
                    }
                    .to_string(),
                );
                response.note = format!("upstream streaming response error: {error}");
                write_result = Err(std::io::Error::new(std::io::ErrorKind::Other, error));
                break;
            }
        };
        if chunk.is_empty() {
            continue;
        }
        if response.first_token_ms.is_none() {
            let is_first_output = match first_output_probe.as_mut() {
                Some(probe) => probe.observe(&chunk),
                None => true,
            };
            if is_first_output {
                let first_token_ms = started_instant
                    .elapsed()
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64;
                response.first_token_ms = Some(first_token_ms);
                if let Some(live) = response.live_request.as_ref() {
                    live.note_first_token(first_token_ms);
                }
            }
        }
        response.response_body_bytes = response
            .response_body_bytes
            .saturating_add(chunk.len() as u64);
        // A compressed body cannot be scanned as text: parsing it as lossy
        // UTF-8 could invent markers the payload never contained. Binary bodies
        // are never scanned as text or snapshotted either.
        let parse_stream_text = !content_encoded && !is_binary_response;
        if !content_encoded && !is_binary_response {
            used_tool_scanner.push_chunk(&chunk);
        }
        if !is_binary_response {
            append_body_snapshot(response, &chunk, settings);
        }
        let chunk_header = format!("{:X}\r\n", chunk.len());
        let chunk_write_result: std::io::Result<()> = async {
            stream.write_all(chunk_header.as_bytes()).await?;
            stream.write_all(&chunk).await?;
            stream.write_all(b"\r\n").await?;
            stream.flush().await
        }
        .await;
        if chunk_write_result.is_err() && parse_stream_text {
            usage_collector.drain_terminal();
            terminal_kind_delivered = usage_collector.terminal_kind();
        }
        if parse_stream_text {
            match response.cli_key {
                Some(cli_key) => usage_collector.push_chunk(cli_key, &chunk),
                None => usage_collector.observe_chunk(&chunk),
            }
        }
        if let Err(error) = chunk_write_result {
            client_write_failed = true;
            write_result = Err(error);
            break;
        }
        if parse_stream_text {
            terminal_kind_delivered = usage_collector.terminal_kind();
        }
    }
    // Drop the body stream immediately after the loop so both concurrency
    // leases and the upstream HTTP connection are released before any
    // post-stream bookkeeping runs.
    drop(body_stream);

    if !client_write_failed && !is_binary_response {
        // Always inspect the residual block: even when a terminal event was
        // already delivered, the unterminated final event can carry Gemini
        // usageMetadata, an error envelope, or finishReason (cc-switch
        // 6da6f679f / 7d5eaa6df).
        usage_collector.drain_terminal();
        terminal_kind_delivered = usage_collector.terminal_kind();
    }

    // Read collector classification state before `finish` consumes it.
    let gemini_thoughts_only = usage_collector.gemini_thoughts_only();
    let gemini_sse_error_seen = usage_collector.gemini_sse_error_seen();
    let gemini_sse_error_code = usage_collector.gemini_sse_error_code();
    let dropped_oversized_event = usage_collector.dropped_oversized_event();
    if let Some(cli_key) = response.cli_key {
        if is_binary_response || content_encoded {
            // Binary and compressed streams bypass text parsing; keep any
            // pre-set usage instead of overwriting it with an empty result.
        } else {
            // The collector is consumed by `finish`, so read the confirmed tier first.
            // Keep a pre-read tier (a buffered reply re-rendered as SSE, e.g. a
            // remote-compaction summary, whose upstream body was already parsed
            // for the tier) when the stream itself carried no tier events.
            let streamed_tier = usage_collector.service_tier().map(ToString::to_string);
            if streamed_tier.is_some() || response.served_service_tier.is_none() {
                response.served_service_tier = streamed_tier;
            }
            response.token_usage = usage_collector.finish(cli_key);
        }
    }
    super::channel_rate_limit::record_response_rate_limit_tokens(response);
    let gemini_protocol_stream = response.source_protocol == Some(AiProtocol::GeminiNative)
        && is_sse
        && !content_encoded
        && !is_binary_response;
    let has_billable_usage = {
        let mut usage = response.token_usage.clone();
        if let Some(privacy) = response.privacy.as_ref() {
            usage.merge_max(privacy.usage());
        }
        usage.total_tokens().is_some()
    };
    // Gemini CLI session import deduplicates against successful rows by token
    // counts, so a Gemini CLI stream that already reported billable usage must
    // stay a success even when a post-200 SSE error or thought-only early EOF
    // was observed (cc-switch 6da6f679f / 7d5eaa6df). Antigravity rows keep
    // their own source and fail normally.
    let gemini_billed_stream = gemini_protocol_stream
        && response.cli_key == Some(GatewayCliKey::Gemini)
        && has_billable_usage;
    let gemini_sse_error_guarded_success =
        gemini_protocol_stream && gemini_sse_error_seen && gemini_billed_stream;
    let gemini_sse_error_failure =
        gemini_protocol_stream && gemini_sse_error_seen && !gemini_billed_stream;
    let gemini_thought_only_early_end = gemini_protocol_stream
        && natural_upstream_eof
        && !dropped_oversized_event
        && gemini_thoughts_only
        && terminal_kind_delivered.is_none()
        && write_result.is_ok()
        && !idle_timeout_hit
        && !upstream_stream_error;
    let gemini_thought_only_guarded_success = gemini_thought_only_early_end && gemini_billed_stream;
    let gemini_thought_only_failure = gemini_thought_only_early_end && !gemini_billed_stream;
    // The client bytes were already forwarded verbatim; do not append a
    // synthetic error event for the Gemini early-EOF cases.
    let suppress_synthetic_stream_error = gemini_sse_error_failure || gemini_thought_only_early_end;

    // A `Failed` terminal event (upstream `error` / `response.failed` /
    // `response.completed`+`status=failed` / non-null error envelope) ends the
    // stream properly but is a failure; without this the summary row would
    // carry a failed outcome with no category or message.
    if matches!(terminal_kind_delivered, Some(SseTerminalKind::Failed))
        && response.error_category.is_none()
        && !gemini_sse_error_guarded_success
    {
        response.error_category = Some("upstream_stream_error".to_string());
        response.note = "upstream stream delivered a non-success terminal event".to_string();
    }
    // Gemini protocol stream error envelope received after HTTP 200
    // (cc-switch 6da6f679f): log the SSE error code as the row status and
    // keep the standard reason shape `HTTP 200 / SSE {code}`.
    if gemini_sse_error_failure {
        if let Some(code) = gemini_sse_error_code {
            response.status_code = code;
            response.status_text = super::upstream::status_text_for(code).to_string();
            response.note = format!("HTTP 200 / SSE {code}");
        } else {
            response.status_code = 502;
            response.status_text = super::upstream::status_text_for(502).to_string();
            response.note = "HTTP 200 / SSE error".to_string();
        }
        response.upstream_status_code = response.upstream_status_code.or(Some(200));
        response.error_category = Some("upstream_stream_error".to_string());
    }
    // Upstream closed naturally after sending only thought parts, with no
    // answer, tool call, finishReason, blockReason or error (cc-switch
    // 7d5eaa6df): log a 502 failure with a clear reason.
    if gemini_thought_only_failure {
        response.status_code = 502;
        response.status_text = super::upstream::status_text_for(502).to_string();
        response.upstream_status_code = response.upstream_status_code.or(Some(200));
        response.error_category = Some("stream_incomplete".to_string());
        response.note = "HTTP 200 / SSE ended without finishReason".to_string();
    }

    // A real client disconnect before the terminal event -> Canceled. Record the
    // disconnect reason explicitly so it is not lost behind the benign forwarding
    // note ("streaming forwarded to provider id=... name=..."); otherwise the
    // request log would show success=false with a note that reads like a success.
    // A disconnect *after* the terminal event is left untouched: the stream
    // already succeeded, and `runtime::handle_connection` must not attach a
    // failure category to it.
    let client_disconnected_pre_terminal = write_result
        .as_ref()
        .err()
        .is_some_and(is_client_disconnect_error)
        && terminal_kind_delivered.is_none();
    if client_disconnected_pre_terminal {
        if response.error_category.is_none() {
            response.error_category = Some("client_disconnected".to_string());
        }
        if response.note.trim().is_empty() {
            let err = write_result.as_ref().err().unwrap();
            response.note = format!("client disconnected before stream terminal event: {err}");
        }
    }

    // A compressed body cannot be parsed as SSE without a streaming decoder,
    // so no terminal event can be observed. A clean transport EOF is the only
    // evidence available and is not the "truncated without terminal" case the
    // classifier reports; record the verbatim passthrough as completed.
    let compressed_passthrough_completed =
        content_encoded && write_result.is_ok() && !idle_timeout_hit && !upstream_stream_error;
    let outcome = if !is_sse {
        classify_non_sse_stream_outcome(&write_result, idle_timeout_hit, upstream_stream_error)
    } else if compressed_passthrough_completed {
        GatewayStreamOutcome::Completed
    } else if gemini_sse_error_guarded_success || gemini_thought_only_guarded_success {
        GatewayStreamOutcome::Completed
    } else if gemini_sse_error_failure || gemini_thought_only_failure {
        GatewayStreamOutcome::Failed
    } else {
        classify_stream_outcome(
            &write_result,
            terminal_kind_delivered,
            idle_timeout_hit,
            upstream_stream_error,
        )
    };

    // When the stream did not end normally and the client is still reachable,
    // render a protocol-dialect error event so the client sees an explicit
    // failure instead of a silently truncated chunked stream. Skip when a
    // terminal event was already delivered (the client saw the upstream's own
    // terminal envelope), when the client has disconnected (nobody left to
    // receive it), and for compressed bodies (appending plaintext would corrupt
    // the stream the client is still decoding; the log already records it).
    let client_disconnected = write_result
        .as_ref()
        .err()
        .is_some_and(is_client_disconnect_error);
    if terminal_kind_delivered.is_none()
        && !client_disconnected
        && is_sse
        && !content_encoded
        && !demoted_body_decode_error
        && !suppress_synthetic_stream_error
    {
        let (code, message) = match outcome {
            GatewayStreamOutcome::Failed => (
                response.error_category.as_deref().unwrap_or("stream_error"),
                response.note.clone(),
            ),
            _ => {
                response.error_category = Some("stream_incomplete".to_string());
                response.note = "stream ended without a terminal event".to_string();
                ("stream_incomplete", response.note.clone())
            }
        };
        let error_event = render_stream_error_event(response.source_protocol, code, &message);
        let error_header = format!("{:X}\r\n", error_event.len());
        // Best-effort: a failure here just means the client is gone, which the
        // final terminator write below will also detect.
        let _ = stream.write_all(error_header.as_bytes()).await;
        let _ = stream.write_all(&error_event).await;
        let _ = stream.write_all(b"\r\n").await;
        let _ = stream.flush().await;
    }

    // Close the chunked stream so the client reads a clean EOF instead of a
    // bare truncation. Skip when the client has already disconnected.
    if !client_disconnected && write_result.is_ok() {
        write_result = stream.write_all(b"0\r\n\r\n").await;
    } else if !client_disconnected {
        // An upstream-side error (idle timeout / stream error) still leaves the
        // client connected; send the terminator after the error event above.
        let _ = stream.write_all(b"0\r\n\r\n").await;
    }

    response.stream_outcome = outcome;
    response.stream_terminal_delivered = terminal_kind_delivered.is_some();
    response
        .observations
        .observe_used_markers(used_tool_scanner.kinds());
    write_result
}

fn append_body_snapshot(
    response: &mut DebugHttpResponse,
    chunk: &[u8],
    settings: &ProxyGatewaySettings,
) {
    if !settings.store_response_body {
        return;
    }
    let max_bytes = settings.log_max_body_size_kb.saturating_mul(1024) as usize;
    if max_bytes == 0 || response.body.len() >= max_bytes {
        return;
    }
    let remaining = max_bytes.saturating_sub(response.body.len());
    response
        .body
        .extend_from_slice(&chunk[..chunk.len().min(remaining)]);
}

pub(super) fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
        .or_else(|| {
            raw.windows(2)
                .position(|window| window == b"\n\n")
                .map(|index| index + 2)
        })
}

pub(super) fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(header_name, _)| header_name.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Sanitized `User-Agent` header from a gateway request.
pub(super) fn request_user_agent(request: &DebugHttpRequest) -> Option<String> {
    crate::db::security_audit::sanitize_user_agent(header_value(&request.headers, "user-agent"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_inbound_request_body_decompresses_zstd_and_strips_entity_headers() {
        let payload = br#"{"model":"gpt-5","input":[{"role":"user","content":"hi"}]}"#;
        let compressed = zstd::stream::encode_all(std::io::Cursor::new(&payload[..]), 0).unwrap();
        let mut request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: vec![
                ("content-type".to_string(), "application/json".to_string()),
                ("content-encoding".to_string(), "zstd".to_string()),
                ("content-length".to_string(), compressed.len().to_string()),
            ],
            body: compressed,
        };

        decode_inbound_request_body(&mut request).unwrap();

        assert_eq!(request.body, payload);
        assert!(header_value(&request.headers, "content-encoding").is_none());
        assert!(header_value(&request.headers, "content-length").is_none());
        assert_eq!(
            header_value(&request.headers, "content-type"),
            Some("application/json")
        );
    }

    #[test]
    fn decode_inbound_request_body_rejects_unsupported_encoding() {
        let mut request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: vec![("content-encoding".to_string(), "snappy".to_string())],
            body: b"\x00\x01\x02".to_vec(),
        };

        let error = decode_inbound_request_body(&mut request).unwrap_err();
        assert_eq!(
            error,
            InboundBodyDecodeError::Invalid(
                "Unsupported request content-encoding: snappy".to_string()
            )
        );
        assert_eq!(request.body, b"\x00\x01\x02");
    }

    #[test]
    fn decode_inbound_request_body_rejects_corrupt_zstd() {
        let mut request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: vec![("content-encoding".to_string(), "zstd".to_string())],
            body: b"not-valid-zstd".to_vec(),
        };

        let error = decode_inbound_request_body(&mut request).unwrap_err();
        match error {
            InboundBodyDecodeError::Invalid(message) => {
                assert!(message.contains("Failed to decompress request body (zstd)"));
            }
            other => panic!("expected Invalid error, got {other:?}"),
        }
    }

    #[test]
    fn decode_inbound_request_body_with_limit_returns_too_large_on_zstd_overflow() {
        let payload = vec![b'A'; 4096];
        let compressed = zstd::stream::encode_all(std::io::Cursor::new(&payload[..]), 0).unwrap();
        assert!(compressed.len() < 1024);
        let mut request = DebugHttpRequest {
            id: 1,
            method: "POST".to_string(),
            path: "/openai/v1/responses".to_string(),
            headers: vec![
                ("content-encoding".to_string(), "zstd".to_string()),
                ("content-length".to_string(), compressed.len().to_string()),
            ],
            body: compressed.clone(),
        };

        let error = decode_inbound_request_body_with_limit(&mut request, 1024).unwrap_err();
        assert_eq!(
            error,
            InboundBodyDecodeError::TooLarge {
                encoding: "zstd".to_string(),
                compressed_bytes: compressed.len(),
                limit_bytes: 1024,
            }
        );
    }

    #[tokio::test]
    async fn read_http_request_with_limit_returns_body_too_large_for_declared_content_length() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client_task = tokio::spawn(async move {
            let mut client = TcpStream::connect(addr).await.unwrap();
            let raw = "POST /openai/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-key\r\nContent-Length: 1025\r\n\r\n";
            client.write_all(raw.as_bytes()).await.unwrap();
            client.flush().await.unwrap();
        });
        let (mut server, _) = listener.accept().await.unwrap();
        let error = read_http_request_with_limit(&mut server, 7, 1024)
            .await
            .unwrap_err();
        client_task.await.unwrap();

        match error {
            ReadHttpRequestError::BodyTooLarge {
                request,
                declared_bytes,
                limit_bytes,
                ..
            } => {
                assert_eq!(request.id, 7);
                assert_eq!(request.method, "POST");
                assert_eq!(request.path, "/openai/v1/responses");
                assert!(request.body.is_empty());
                assert_eq!(declared_bytes, Some(1025));
                assert_eq!(limit_bytes, 1024);
            }
            other => panic!("expected BodyTooLarge, got {other:?}"),
        }
    }

    #[test]
    fn request_body_too_large_response_sets_413_route_and_limits() {
        let response = request_body_too_large_response(
            "/openai/v1/responses",
            Some(201 * 1024 * 1024),
            200 * 1024 * 1024,
            "Gateway request body exceeds the maximum allowed size",
        );
        assert_eq!(response.status_code, 413);
        assert_eq!(response.status_text, "Content Too Large");
        assert_eq!(response.cli_key, Some(GatewayCliKey::Codex));
        assert_eq!(response.route_name, "openai-compatible");
        assert_eq!(
            response.error_category.as_deref(),
            Some("request_body_too_large")
        );
        let payload: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(payload["error"]["code"], "request_body_too_large");
        assert_eq!(payload["error"]["max_bytes"], 200 * 1024 * 1024);
        assert_eq!(payload["error"]["declared_bytes"], 201 * 1024 * 1024);
        assert!(payload["error"]["message"]
            .as_str()
            .unwrap()
            .contains("200 MiB"));
    }

    fn io_error(kind: std::io::ErrorKind, message: &str) -> std::io::Error {
        std::io::Error::new(kind, message.to_string())
    }

    #[test]
    fn classify_stream_outcome_completed_wins_over_later_disconnect() {
        // Terminal event already delivered -> Completed even if the client then
        // resets the connection (common: client closes right after message_stop).
        let outcome = classify_stream_outcome(
            &Err(io_error(std::io::ErrorKind::BrokenPipe, "broken pipe")),
            Some(SseTerminalKind::Success),
            false,
            false,
        );
        assert_eq!(outcome, GatewayStreamOutcome::Completed);
    }

    #[test]
    fn classify_stream_outcome_error_terminal_event_is_failed() {
        // An `error` / `response.failed` event ends the stream properly but the
        // request is a failure, not a success — even though delivery succeeded.
        let outcome = classify_stream_outcome(&Ok(()), Some(SseTerminalKind::Failed), false, false);
        assert_eq!(outcome, GatewayStreamOutcome::Failed);
    }

    #[test]
    fn classify_stream_outcome_incomplete_terminal_is_incomplete() {
        // `response.completed` + `status=incomplete` (the gateway's own
        // cross-protocol signal) is a terminal-but-incomplete outcome, not a
        // success and not a hard failure.
        let outcome =
            classify_stream_outcome(&Ok(()), Some(SseTerminalKind::Incomplete), false, false);
        assert_eq!(outcome, GatewayStreamOutcome::Incomplete);
    }

    #[test]
    fn classify_stream_outcome_canceled_terminal_is_canceled() {
        // `response.cancelled` delivered to the client is a canceled outcome.
        let outcome =
            classify_stream_outcome(&Ok(()), Some(SseTerminalKind::Canceled), false, false);
        assert_eq!(outcome, GatewayStreamOutcome::Canceled);
    }

    #[test]
    fn classify_stream_outcome_idle_timeout_is_failed() {
        let outcome = classify_stream_outcome(
            &Err(io_error(std::io::ErrorKind::TimedOut, "idle")),
            None,
            true,
            false,
        );
        assert_eq!(outcome, GatewayStreamOutcome::Failed);
    }

    #[test]
    fn classify_stream_outcome_disconnect_before_terminal_is_canceled() {
        let outcome = classify_stream_outcome(
            &Err(io_error(std::io::ErrorKind::ConnectionReset, "reset")),
            None,
            false,
            false,
        );
        assert_eq!(outcome, GatewayStreamOutcome::Canceled);
    }

    #[test]
    fn classify_stream_outcome_eof_without_terminal_is_incomplete() {
        let outcome = classify_stream_outcome(&Ok(()), None, false, false);
        assert_eq!(outcome, GatewayStreamOutcome::Incomplete);
    }

    #[test]
    fn classify_non_sse_stream_outcome_uses_transport_verdict() {
        assert_eq!(
            classify_non_sse_stream_outcome(&Ok(()), false, false),
            GatewayStreamOutcome::Completed
        );
        assert_eq!(
            classify_non_sse_stream_outcome(&Ok(()), true, false),
            GatewayStreamOutcome::Failed
        );
        assert_eq!(
            classify_non_sse_stream_outcome(&Ok(()), false, true),
            GatewayStreamOutcome::Failed
        );
        assert_eq!(
            classify_non_sse_stream_outcome(
                &Err(io_error(std::io::ErrorKind::BrokenPipe, "broken pipe")),
                false,
                false
            ),
            GatewayStreamOutcome::Canceled
        );
        assert_eq!(
            classify_non_sse_stream_outcome(
                &Err(io_error(std::io::ErrorKind::Other, "write failed")),
                false,
                false
            ),
            GatewayStreamOutcome::Failed
        );
    }

    #[test]
    fn response_is_binary_matches_binary_media_types_only() {
        for (content_type, expected) in [
            ("audio/mpeg", true),
            ("audio/pcm; rate=24000", true),
            ("image/png", true),
            ("video/mp4", true),
            ("application/octet-stream", true),
            ("application/json", false),
            ("text/plain; charset=utf-8", false),
            ("text/event-stream", false),
        ] {
            let headers = vec![("Content-Type".to_string(), content_type.to_string())];
            assert_eq!(response_is_binary(&headers), expected, "{content_type}");
        }
        assert!(!response_is_binary(&[]));
    }

    #[tokio::test]
    async fn binary_non_sse_stream_completes_without_text_capture() {
        let chunks = vec![
            Ok(vec![0x00_u8, 0xFF, 0xFE, b'A']),
            Ok(vec![0x89, 0x50, 0x00, b'Z']),
        ];
        let expected_total = 8_u64;
        let (mut client, reader) = connect_write_pair().await;
        let mut response = test_streaming_response(chunks);
        response.headers = vec![("Content-Type".to_string(), "audio/mpeg".to_string())];
        response.cli_key = Some(GatewayCliKey::OpenCode);
        let settings = ProxyGatewaySettings {
            store_response_body: true,
            log_max_body_size_kb: 64,
            ..ProxyGatewaySettings::default()
        };
        let result =
            write_streaming_body(&mut client, &mut response, Instant::now(), &settings).await;
        drop(client);
        let received = reader.await.unwrap();

        assert!(result.is_ok());
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert_eq!(response.response_body_bytes, expected_total);
        assert!(response.first_token_ms.is_some());
        assert!(
            response.body.is_empty(),
            "binary stream must not snapshot text"
        );
        assert_eq!(response.token_usage.total_tokens(), None);
        let mut expected_wire = Vec::new();
        for chunk in [
            vec![0x00_u8, 0xFF, 0xFE, b'A'],
            vec![0x89, 0x50, 0x00, b'Z'],
        ] {
            expected_wire.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
            expected_wire.extend_from_slice(&chunk);
            expected_wire.extend_from_slice(b"\r\n");
        }
        expected_wire.extend_from_slice(b"0\r\n\r\n");
        assert_eq!(received, expected_wire);
    }

    #[tokio::test]
    async fn non_sse_text_stream_eof_completes_without_synthetic_error() {
        let chunks = vec![
            Ok(br#"{"object":"list","#.to_vec()),
            Ok(br#""data":[]}"#.to_vec()),
        ];
        let (mut client, reader) = connect_write_pair().await;
        let mut response = test_streaming_response(chunks);
        response.headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        let result = write_streaming_body(
            &mut client,
            &mut response,
            Instant::now(),
            &ProxyGatewaySettings::default(),
        )
        .await;
        drop(client);
        let received = reader.await.unwrap();

        assert!(result.is_ok());
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert!(response.first_token_ms.is_some());
        assert_eq!(
            response.response_body_bytes,
            br#"{"object":"list","data":[]}"#.len() as u64
        );
        assert!(received.ends_with(b"0\r\n\r\n"));
        assert!(!received
            .windows(17)
            .any(|window| window == b"stream_incomplete"));
    }

    #[test]
    fn classify_stream_outcome_non_disconnect_write_error_is_incomplete() {
        // A write error that is not a client disconnect (e.g. local disk/socket
        // issue) without a terminal event is still an incomplete stream.
        let outcome = classify_stream_outcome(
            &Err(io_error(std::io::ErrorKind::Other, "weird")),
            None,
            false,
            false,
        );
        assert_eq!(outcome, GatewayStreamOutcome::Incomplete);
    }

    #[test]
    fn render_stream_error_event_matches_client_protocol_dialect() {
        let anthropic = render_stream_error_event(Some(AiProtocol::AnthropicMessages), "x", "boom");
        let text = String::from_utf8_lossy(&anthropic);
        assert!(text.starts_with("event: error\n"));
        assert!(text.contains("\"type\":\"api_error\""));

        let responses = render_stream_error_event(Some(AiProtocol::OpenAiResponses), "x", "boom");
        let text = String::from_utf8_lossy(&responses);
        assert!(text.starts_with("event: response.failed\n"));
        assert!(text.contains("\"status\":\"failed\""));

        let generic = render_stream_error_event(None, "x", "boom");
        let text = String::from_utf8_lossy(&generic);
        assert!(text.starts_with("data: "));
        assert!(text.contains("\"error\""));

        let chat = render_stream_error_event(Some(AiProtocol::OpenAiChat), "x", "boom");
        assert_eq!(chat, generic);

        let gemini = render_stream_error_event(
            Some(AiProtocol::GeminiNative),
            "stream_idle_timeout",
            "boom",
        );
        let text = String::from_utf8_lossy(&gemini);
        assert!(text.starts_with("data: "));
        // Gemini error envelope: numeric code + message + status, not the
        // generic `type`/string-code chat shape.
        assert!(text.contains("\"code\":408"));
        assert!(text.contains("\"message\":\"boom\""));
        assert!(text.contains("\"status\""));
        assert!(!text.contains("\"type\":\"server_error\""));
    }

    #[test]
    fn response_is_sse_requires_event_stream_content_type() {
        assert!(response_is_sse(&[(
            "Content-Type".to_string(),
            "text/event-stream".to_string(),
        )]));
        assert!(response_is_sse(&[(
            "content-type".to_string(),
            "text/event-stream; charset=utf-8".to_string(),
        )]));
        assert!(!response_is_sse(&[(
            "Content-Type".to_string(),
            "application/json".to_string(),
        )]));
        assert!(!response_is_sse(&[]));
    }

    #[test]
    fn claude_json_model_rewrite_updates_body_bytes_and_drops_stale_entity_headers() {
        let mut response = json_response(
            200,
            "OK",
            json!({"model": "upstream-model", "message": {"model": "upstream-model"}}),
            "test",
            None,
            "",
        );
        response.cli_key = Some(GatewayCliKey::Claude);
        response.source_protocol = Some(AiProtocol::AnthropicMessages);
        response.requested_model = Some("claude-sonnet-5-5".to_string());
        // A relay may echo a different model even when the forwarded id
        // matches the request; the gate must not skip the rewrite.
        response.upstream_model_id = Some("claude-sonnet-5-5".to_string());
        response.headers.extend([
            ("Content-Length".to_string(), "999".to_string()),
            ("ETag".to_string(), "\"upstream\"".to_string()),
            ("Content-MD5".to_string(), "abc".to_string()),
        ]);

        rewrite_client_visible_anthropic_model(&mut response);

        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["model"], "claude-sonnet-5-5");
        assert_eq!(body["message"]["model"], "claude-sonnet-5-5");
        assert_eq!(response.response_body_bytes, response.body.len() as u64);
        assert!(!response.headers.iter().any(|(name, _)| {
            let name = name.to_ascii_lowercase();
            name == "content-length" || name == "etag" || name == "content-md5"
        }));
    }

    #[test]
    fn demotable_stream_body_error_covers_both_upstream_http_paths() {
        // reqwest 0.12 wraps every hyper body-frame error as Kind::Decode.
        assert!(is_demotable_stream_body_error(
            "Failed to read upstream response body: error decoding response body"
        ));
        // Header-preserving path surfaces the raw hyper display.
        assert!(is_demotable_stream_body_error(
            "Failed to read upstream response body: error reading a body from connection"
        ));
        assert!(is_demotable_stream_body_error(
            "Failed to read upstream response body: connection closed before message completed"
        ));
        // Matching is case-insensitive and prefix-tolerant.
        assert!(is_demotable_stream_body_error(
            "Failed to read upstream response body: Error Decoding Response Body"
        ));
        // Non-decode transport errors keep hard-failure handling.
        assert!(!is_demotable_stream_body_error(
            "Timed out waiting for upstream stream chunk after 60 seconds"
        ));
        assert!(!is_demotable_stream_body_error(
            "Failed to read upstream response body: channel closed"
        ));
        assert!(!is_demotable_stream_body_error("upstream exploded"));
    }

    fn test_streaming_response(chunks: Vec<Result<Vec<u8>, String>>) -> DebugHttpResponse {
        DebugHttpResponse {
            privacy: None,
            privacy_skip: None,
            status_code: 200,
            status_text: "OK".to_string(),
            headers: vec![("Content-Type".to_string(), "text/event-stream".to_string())],
            body: Vec::new(),
            body_stream: Some(Box::pin(futures_util::stream::iter(chunks))),
            stream_idle_timeout_override_secs: None,
            response_body_bytes: 0,
            token_usage: TokenUsage::default(),
            first_token_ms: None,
            is_streaming: true,
            cli_key: Some(GatewayCliKey::Codex),
            route_name: "openai-compatible".to_string(),
            provider_id: Some("provider-1".to_string()),
            provider_name: Some("Provider One".to_string()),
            provider_type: None,
            cost_multiplier: None,
            pricing_model_source: None,
            requested_model: None,
            upstream_model_id: None,
            upstream_model_name: None,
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
            plugin_account: None,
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
            source_protocol: Some(AiProtocol::OpenAiResponses),
            target_protocol: Some(AiProtocol::OpenAiResponses),
            stream_outcome: GatewayStreamOutcome::NotStreaming,
            stream_terminal_delivered: false,
            observations: Default::default(),
            live_request: None,
            api_key_id: None,
            rate_limit_lease: None,
            rate_limit_recorder: None,
            api_key_rate_limit_lease: None,
            api_key_rate_limit_recorder: None,
            rate_limit_rejection: None,
            auth_outcome: None,
            api_key_name: None,
            client_ip: None,
            user_agent: None,
            note: "streaming forwarded to provider id=provider-1 name=Provider One".to_string(),
        }
    }

    /// Loopback client/server pair: `write_streaming_body` writes to the client
    /// half while the spawned task collects everything the server half receives,
    /// so tests can assert the exact bytes that reached the client.
    async fn connect_write_pair() -> (TcpStream, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        let reader = tokio::spawn(async move {
            let mut server = server;
            let mut collected = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                match server.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => collected.extend_from_slice(&buffer[..read]),
                }
            }
            collected
        });
        (client, reader)
    }

    async fn run_stream_test(
        chunks: Vec<Result<Vec<u8>, String>>,
    ) -> (DebugHttpResponse, std::io::Result<()>, String) {
        run_stream_test_with_settings(chunks, ProxyGatewaySettings::default()).await
    }

    async fn run_stream_test_with_settings(
        chunks: Vec<Result<Vec<u8>, String>>,
        settings: ProxyGatewaySettings,
    ) -> (DebugHttpResponse, std::io::Result<()>, String) {
        let (mut client, reader) = connect_write_pair().await;
        let mut response = test_streaming_response(chunks);
        let result =
            write_streaming_body(&mut client, &mut response, Instant::now(), &settings).await;
        drop(client);
        let received = String::from_utf8_lossy(&reader.await.unwrap()).to_string();
        (response, result, received)
    }

    /// The scanner must read the forwarded bytes in *their* dialect. On a
    /// cross-protocol turn those bytes are already the client's protocol
    /// (`source_protocol`), not the upstream's (`target_protocol`); scanning
    /// with the latter found no marker and left `used` empty.
    #[tokio::test]
    async fn streamed_tool_markers_are_scanned_in_the_forwarded_dialect() {
        let body = "event: content_block_delta data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"web_search_tool_result\"}} event: message_stop data: {\"type\":\"message_stop\"}";
        let (mut client, reader) = connect_write_pair().await;
        let mut response = test_streaming_response(vec![Ok(body.as_bytes().to_vec())]);
        // Upstream spoke Responses; the forwarded stream is Anthropic.
        response.target_protocol = Some(AiProtocol::OpenAiResponses);
        response.source_protocol = Some(AiProtocol::AnthropicMessages);

        let result = write_streaming_body(
            &mut client,
            &mut response,
            Instant::now(),
            &ProxyGatewaySettings::default(),
        )
        .await;
        drop(client);
        let _ = reader.await.unwrap();

        assert!(result.is_ok());
        assert!(
            response
                .observations
                .native_tools
                .iter()
                .any(|tool| tool.used
                    && tool.kind
                        == crate::coding::proxy_gateway::runtime::observations::TOOL_WEB_SEARCH),
            "the Anthropic marker in the forwarded stream should have been seen"
        );
    }

    #[tokio::test]
    async fn large_flattened_terminal_reaches_client_independently_of_body_logging() {
        let padding = "x".repeat(540 * 1024);
        let body = format!(
            "event: response.reasoning_summary_part.done data: {{\"type\":\"response.reasoning_summary_part.done\",\"status\":\"incomplete\"}} event: response.completed data: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_large\",\"status\":\"completed\",\"note\":\"{padding}\",\"usage\":{{\"input_tokens\":120,\"output_tokens\":40}}}}}}"
        );
        for store_body in [false, true] {
            for chunk_size in [1024, 65536, 300000] {
                let chunks: Vec<_> = body
                    .as_bytes()
                    .chunks(chunk_size)
                    .map(|chunk| Ok(chunk.to_vec()))
                    .collect();
                let mut expected_wire = String::new();
                for chunk in body.as_bytes().chunks(chunk_size) {
                    expected_wire.push_str(&format!(
                        "{:X}\r\n{}\r\n",
                        chunk.len(),
                        std::str::from_utf8(chunk).unwrap()
                    ));
                }
                expected_wire.push_str("0\r\n\r\n");
                let settings = ProxyGatewaySettings {
                    store_response_body: store_body,
                    log_max_body_size_kb: 1,
                    ..ProxyGatewaySettings::default()
                };
                let (response, result, received) =
                    run_stream_test_with_settings(chunks, settings).await;
                assert!(result.is_ok());
                assert_eq!(
                    response.stream_outcome,
                    GatewayStreamOutcome::Completed,
                    "store_body={store_body}, chunk_size={chunk_size}"
                );
                assert_eq!(response.token_usage.input_tokens, Some(120));
                assert_eq!(response.token_usage.output_tokens, Some(40));
                assert_eq!(received, expected_wire);
                assert!(response.body.len() <= 1024);
            }
        }
    }

    /// A compressed body cannot be parsed as SSE, so a clean EOF is all the
    /// writer can observe. It must forward the exact bytes (no appended
    /// plaintext error event, which would break the client's decoder) and
    /// record the verbatim passthrough as completed.
    #[tokio::test]
    async fn compressed_stream_is_forwarded_byte_identically_and_completes() {
        use std::io::Write as _;

        let plaintext = b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n";
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(plaintext).unwrap();
        let compressed = encoder.finish().unwrap();

        let (mut client, reader) = connect_write_pair().await;
        let mut response = test_streaming_response(vec![Ok(compressed.clone())]);
        response
            .headers
            .push(("Content-Encoding".to_string(), "gzip".to_string()));
        let result = write_streaming_body(
            &mut client,
            &mut response,
            Instant::now(),
            &ProxyGatewaySettings::default(),
        )
        .await;
        drop(client);
        let received = reader.await.unwrap();

        let mut expected_wire = format!("{:X}\r\n", compressed.len()).into_bytes();
        expected_wire.extend_from_slice(&compressed);
        expected_wire.extend_from_slice(b"\r\n0\r\n\r\n");
        assert!(result.is_ok());
        assert_eq!(received, expected_wire);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        // Compressed bytes cannot be parsed for usage or semantic TTFT.
        assert_eq!(response.token_usage.total_tokens(), None);
        assert!(response.first_token_ms.is_some());
        assert_eq!(response.error_category, None);
    }

    /// A protocol-legal `response.incomplete` terminal reached the client: the
    /// outcome is Incomplete, but the terminal-delivered flag tells the health
    /// amendment this was not an upstream failure.
    #[tokio::test]
    async fn delivered_incomplete_terminal_is_incomplete_and_marked_delivered() {
        let (response, result, received) = run_stream_test(vec![Ok(
            b"event: response.incomplete\ndata: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_inc\",\"status\":\"incomplete\"}}\n\n"
                .to_vec(),
        )])
        .await;
        assert!(result.is_ok());
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Incomplete);
        assert!(response.stream_terminal_delivered);
        assert!(received.contains("response.incomplete"));
    }

    /// An EOF truncation without a terminal event also classifies as Incomplete,
    /// but no terminal was delivered, so it must stay countable as a failure.
    #[tokio::test]
    async fn eof_truncated_stream_is_incomplete_without_terminal_delivery() {
        let (response, result, received) = run_stream_test(vec![Ok(
            b"data: {\"type\":\"response.created\"}\n\n".to_vec(),
        )])
        .await;
        assert!(result.is_ok());
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Incomplete);
        assert!(!response.stream_terminal_delivered);
        assert!(!received.contains("response.completed"));
    }

    #[tokio::test]
    async fn terminal_in_failed_write_is_not_counted_as_delivered() {
        for delimiter in ["", "\n\n"] {
            let (mut client, reader) = connect_write_pair().await;
            client.shutdown().await.unwrap();
            let terminal = format!(
                "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"completed\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":50}}}}}}{delimiter}"
            );
            let mut response = test_streaming_response(vec![Ok(terminal.into_bytes())]);
            let result = write_streaming_body(
                &mut client,
                &mut response,
                Instant::now(),
                &ProxyGatewaySettings::default(),
            )
            .await;
            drop(client);
            assert!(result.is_err());
            assert_ne!(response.stream_outcome, GatewayStreamOutcome::Completed);
            assert_eq!(response.token_usage.total_tokens(), Some(150));
            assert!(reader.await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn charged_200_stream_keeps_real_non_success_terminal_outcomes() {
        for (status, expected) in [
            ("failed", GatewayStreamOutcome::Failed),
            ("incomplete", GatewayStreamOutcome::Incomplete),
            ("canceled", GatewayStreamOutcome::Canceled),
        ] {
            let terminal = format!(
                "event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"status\":\"{status}\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":50}}}}}}\n\n"
            );
            let (response, result, received) =
                run_stream_test(vec![Ok(terminal.into_bytes())]).await;
            assert!(result.is_ok());
            assert_eq!(response.status_code, 200);
            assert_eq!(response.stream_outcome, expected);
            assert_eq!(response.token_usage.total_tokens(), Some(150));
            assert!(received.contains(status));
        }
    }

    #[tokio::test]
    async fn late_transport_error_does_not_erase_delivered_terminal_tail() {
        let (response, result, received) = run_stream_test(vec![
            Ok(b"event: response.completed data: {\"type\":\"response.completed\"}".to_vec()),
            Err("upstream transport failed after completion".to_string()),
        ])
        .await;
        assert!(result.is_err());
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert!(received.contains("response.completed"));
        assert!(!received.contains("response.failed"));
    }

    #[tokio::test]
    async fn stream_body_decode_error_demotes_to_incomplete_without_synthetic_event() {
        let (response, result, received) = run_stream_test(vec![
            Ok(b"data: {\"type\":\"response.created\"}\n\n".to_vec()),
            Ok(b"data: {\"type\":\"response.in_progress\"}\n\n".to_vec()),
            // reqwest-path text: every mid-body failure surfaces as this string.
            Err("Failed to read upstream response body: error decoding response body".to_string()),
        ])
        .await;

        assert!(result.is_ok());
        // No terminal event was delivered -> still Incomplete (marked red), but
        // the client stream was not corrupted with a synthetic error envelope.
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Incomplete);
        assert_eq!(response.error_category, None);
        assert!(response.note.contains("upstream body decode error demoted"));
        assert!(received.contains("response.created"));
        assert!(!received.contains("response.failed"));
        assert!(!received.contains("stream_incomplete"));
        assert!(received.ends_with("0\r\n\r\n"));
    }

    #[tokio::test]
    async fn stream_body_decode_error_after_terminal_tail_completes() {
        let (response, result, received) = run_stream_test(vec![
            Ok(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n".to_vec()),
            // Header-preserving-path text: raw hyper display for Kind::Body.
            // The terminal event has no trailing blank line, so only
            // `drain_terminal` can recover it after the demoted EOF.
            Ok(b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\"}}".to_vec()),
            Err("Failed to read upstream response body: error reading a body from connection".to_string()),
        ])
        .await;

        assert!(result.is_ok());
        // The terminal event was actually delivered -> the request is green even
        // though the body decoder gave up on the framing afterwards.
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert!(response.note.contains("upstream body decode error demoted"));
        assert!(received.contains("response.completed"));
        assert!(!received.contains("response.failed"));
        assert!(received.ends_with("0\r\n\r\n"));
    }

    #[tokio::test]
    async fn stream_non_decode_error_keeps_hard_failure_and_synthetic_event() {
        let (response, result, received) = run_stream_test(vec![
            Ok(b"data: {\"type\":\"response.created\"}\n\n".to_vec()),
            Err("Failed to read upstream response body: some other transport failure".to_string()),
        ])
        .await;

        assert!(result.is_err());
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
        assert_eq!(response.error_category.as_deref(), Some("stream_error"));
        assert!(response.note.contains("some other transport failure"));
        // Existing behavior for non-decode errors: a protocol-dialect error event
        // is still injected so the client sees an explicit failure.
        assert!(received.contains("event: response.failed"));
        assert!(received.ends_with("0\r\n\r\n"));
    }

    const GEMINI_THOUGHT_EVENT: &str = r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"checking","thought":true}]}}]}"#;
    const GEMINI_ANSWER_EVENT: &str =
        r#"data: {"candidates":[{"content":{"role":"model","parts":[{"text":"hi"}]}}]}"#;
    const GEMINI_USAGE_EVENT: &str = r#"data: {"candidates":[],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":2,"totalTokenCount":12}}"#;
    const GEMINI_ERROR_EVENT: &str =
        r#"data: {"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"Mock exhausted"}}"#;
    const GEMINI_THOUGHT_ONLY_EARLY_REASON: &str = "HTTP 200 / SSE ended without finishReason";

    async fn run_gemini_stream_test(
        cli_key: GatewayCliKey,
        chunks: Vec<Vec<u8>>,
    ) -> (DebugHttpResponse, std::io::Result<()>, Vec<u8>) {
        let (mut client, reader) = connect_write_pair().await;
        let mut response = test_streaming_response(chunks.iter().cloned().map(Ok).collect());
        response.cli_key = Some(cli_key);
        response.source_protocol = Some(AiProtocol::GeminiNative);
        response.target_protocol = Some(AiProtocol::GeminiNative);
        let result = write_streaming_body(
            &mut client,
            &mut response,
            Instant::now(),
            &ProxyGatewaySettings::default(),
        )
        .await;
        drop(client);
        let received = reader.await.unwrap();
        (response, result, received)
    }

    fn expected_chunked_wire(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut wire = Vec::new();
        for chunk in chunks {
            wire.extend_from_slice(format!("{:X}\r\n", chunk.len()).as_bytes());
            wire.extend_from_slice(chunk);
            wire.extend_from_slice(b"\r\n");
        }
        wire.extend_from_slice(b"0\r\n\r\n");
        wire
    }

    #[tokio::test]
    async fn gemini_sse_error_after_http_200_is_logged_as_failed_with_error_info() {
        // Antigravity: SSE error envelope sets the row status to the error code.
        let chunks =
            vec![format!("{GEMINI_THOUGHT_EVENT}\n\n{GEMINI_ERROR_EVENT}\n\n").into_bytes()];
        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Antigravity, chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 429);
        assert_eq!(response.status_text, "Too Many Requests");
        assert_eq!(response.upstream_status_code, Some(200));
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
        assert_eq!(
            response.error_category.as_deref(),
            Some("upstream_stream_error")
        );
        assert_eq!(response.note, "HTTP 200 / SSE 429");
        assert_eq!(received, expected_chunked_wire(&chunks));

        // Gemini CLI without usage also fails with the same error info.
        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Gemini, chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 429);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
        assert_eq!(response.note, "HTTP 200 / SSE 429");
        assert_eq!(received, expected_chunked_wire(&chunks));

        // Gemini CLI with billable usage stays a success so session-import
        // token dedup keeps matching a completed row.
        let billed_chunks = vec![format!(
            "{GEMINI_THOUGHT_EVENT}\n\n{GEMINI_USAGE_EVENT}\n\n{GEMINI_ERROR_EVENT}\n\n"
        )
        .into_bytes()];
        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Gemini, billed_chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 200);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert_eq!(response.error_category, None);
        assert_eq!(
            response.note,
            "streaming forwarded to provider id=provider-1 name=Provider One"
        );
        assert_eq!(response.token_usage.input_tokens, Some(10));
        assert_eq!(response.token_usage.output_tokens, Some(2));
        assert_eq!(received, expected_chunked_wire(&billed_chunks));

        // Antigravity has its own usage source; a post-200 error still fails,
        // and the usage already reported is kept.
        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Antigravity, billed_chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 429);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
        assert_eq!(response.note, "HTTP 200 / SSE 429");
        assert_eq!(response.token_usage.input_tokens, Some(10));
        assert_eq!(response.token_usage.output_tokens, Some(2));
        assert_eq!(received, expected_chunked_wire(&billed_chunks));
    }

    #[tokio::test]
    async fn gemini_unterminated_last_sse_event_is_read_for_usage_error_and_finish() {
        for end in ["\n", ""] {
            // Unterminated usageMetadata in the last event is still recorded.
            let usage_body = format!("{GEMINI_ANSWER_EVENT}\n\n{GEMINI_USAGE_EVENT}{end}");
            let chunks = vec![usage_body.into_bytes()];
            let (response, result, _) =
                run_gemini_stream_test(GatewayCliKey::Antigravity, chunks).await;
            assert!(result.is_ok());
            assert_eq!(response.status_code, 200);
            assert_eq!(response.token_usage.input_tokens, Some(10));
            assert_eq!(response.token_usage.output_tokens, Some(2));
            assert_ne!(response.note, GEMINI_THOUGHT_ONLY_EARLY_REASON);

            // Unterminated error envelope is still classified and logged.
            let error_body = format!("{GEMINI_THOUGHT_EVENT}\n\n{GEMINI_ERROR_EVENT}{end}");
            let chunks = vec![error_body.into_bytes()];
            let (response, result, received) =
                run_gemini_stream_test(GatewayCliKey::Antigravity, chunks.clone()).await;
            assert!(result.is_ok());
            assert_eq!(response.status_code, 429);
            assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
            assert_eq!(response.note, "HTTP 200 / SSE 429");
            assert_eq!(received, expected_chunked_wire(&chunks));

            // Unterminated finishReason means the stream did not stop after
            // thoughts alone.
            let stop_event = r#"data: {"candidates":[{"finishReason":"STOP"}]}"#;
            let stop_body = format!("{GEMINI_THOUGHT_EVENT}\n\n{stop_event}{end}");
            let chunks = vec![stop_body.into_bytes()];
            let (response, result, received) =
                run_gemini_stream_test(GatewayCliKey::Antigravity, chunks.clone()).await;
            assert!(result.is_ok());
            assert_eq!(response.status_code, 200);
            assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
            assert_eq!(response.error_category, None);
            assert_eq!(received, expected_chunked_wire(&chunks));
        }
    }

    #[tokio::test]
    async fn gemini_thought_only_early_close_logs_502_with_unchanged_client_bytes() {
        for cli_key in [GatewayCliKey::Antigravity, GatewayCliKey::Gemini] {
            let chunks = vec![format!("{GEMINI_THOUGHT_EVENT}\n\n").into_bytes()];
            let (response, result, received) =
                run_gemini_stream_test(cli_key, chunks.clone()).await;
            assert!(result.is_ok());
            assert_eq!(response.status_code, 502);
            assert_eq!(response.status_text, "Bad Gateway");
            assert_eq!(response.upstream_status_code, Some(200));
            assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
            assert_eq!(
                response.error_category.as_deref(),
                Some("stream_incomplete")
            );
            assert_eq!(response.note, GEMINI_THOUGHT_ONLY_EARLY_REASON);
            assert_eq!(response.token_usage.total_tokens(), None);
            // Client bytes are the upstream bytes verbatim; no synthetic error.
            assert_eq!(received, expected_chunked_wire(&chunks));
        }

        // Null/empty/placeholder trailing fields do not make it a conclusion.
        let placeholder = r#"data: {"error":null,"promptFeedback":{"blockReason":null},"candidates":[{"finishReason":""}]}"#;
        let chunks = vec![format!("{GEMINI_THOUGHT_EVENT}\n\n{placeholder}").into_bytes()];
        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Antigravity, chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 502);
        assert_eq!(response.note, GEMINI_THOUGHT_ONLY_EARLY_REASON);
        assert_eq!(received, expected_chunked_wire(&chunks));

        // Gemini CLI with usage keeps 200/completed for session dedup, while
        // Antigravity still records the 502 failure (usage retained).
        let billed_chunks =
            vec![format!("{GEMINI_THOUGHT_EVENT}\n\n{GEMINI_USAGE_EVENT}\n\n").into_bytes()];
        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Gemini, billed_chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 200);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert_eq!(response.error_category, None);
        assert_eq!(
            response.note,
            "streaming forwarded to provider id=provider-1 name=Provider One"
        );
        assert_eq!(response.token_usage.input_tokens, Some(10));
        assert_eq!(response.token_usage.output_tokens, Some(2));
        assert_eq!(received, expected_chunked_wire(&billed_chunks));

        let (response, result, received) =
            run_gemini_stream_test(GatewayCliKey::Antigravity, billed_chunks.clone()).await;
        assert!(result.is_ok());
        assert_eq!(response.status_code, 502);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Failed);
        assert_eq!(response.note, GEMINI_THOUGHT_ONLY_EARLY_REASON);
        assert_eq!(response.token_usage.input_tokens, Some(10));
        assert_eq!(response.token_usage.output_tokens, Some(2));
        assert_eq!(received, expected_chunked_wire(&billed_chunks));
    }

    #[tokio::test]
    async fn gemini_other_streams_without_finish_reason_are_not_thought_only_failures() {
        for last in [
            GEMINI_ANSWER_EVENT,
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"f","args":{}}}]}}]}"#,
            r#"data: {"candidates":[{"content":{"parts":[{"thought":true,"functionCall":{"name":"f","args":{}}}]}}]}"#,
            r#"data: {"candidates":[{},{"index":1,"finishReason":"STOP"}]}"#,
            r#"data: {"promptFeedback":{"blockReason":"SAFETY"}}"#,
        ] {
            let chunks = vec![format!("{GEMINI_THOUGHT_EVENT}\n\n{last}\n\n").into_bytes()];
            let (response, result, _) =
                run_gemini_stream_test(GatewayCliKey::Antigravity, chunks).await;
            assert!(result.is_ok(), "{last}");
            assert_eq!(response.status_code, 200, "{last}");
            assert_ne!(
                response.note, GEMINI_THOUGHT_ONLY_EARLY_REASON,
                "{last} must not be logged as a thought-only early close"
            );
        }
    }

    #[tokio::test]
    async fn gemini_thought_only_client_disconnect_is_not_marked_502() {
        let thought = format!("{GEMINI_THOUGHT_EVENT}\n\n").into_bytes();
        let (mut client, reader) = connect_write_pair().await;
        client.shutdown().await.unwrap();
        let mut response = test_streaming_response(vec![Ok(thought)]);
        response.cli_key = Some(GatewayCliKey::Antigravity);
        response.source_protocol = Some(AiProtocol::GeminiNative);
        response.target_protocol = Some(AiProtocol::GeminiNative);
        let result = write_streaming_body(
            &mut client,
            &mut response,
            Instant::now(),
            &ProxyGatewaySettings::default(),
        )
        .await;
        drop(client);
        assert!(result.is_err());
        assert_eq!(response.status_code, 200);
        assert_ne!(response.note, GEMINI_THOUGHT_ONLY_EARLY_REASON);
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Canceled);
        assert_eq!(
            response.error_category.as_deref(),
            Some("client_disconnected")
        );
        assert!(reader.await.unwrap().is_empty());
    }

    struct DropFlagStream {
        inner: DebugBodyStream,
        dropped: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Stream for DropFlagStream {
        type Item = Result<Vec<u8>, String>;

        fn poll_next(
            mut self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.inner.as_mut().poll_next(cx)
        }
    }

    impl Drop for DropFlagStream {
        fn drop(&mut self) {
            self.dropped
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    struct PollCountStream {
        inner: DebugBodyStream,
        polls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Stream for PollCountStream {
        type Item = Result<Vec<u8>, String>;

        fn poll_next(
            mut self: Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            self.polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner.as_mut().poll_next(cx)
        }
    }

    /// A client that aborts while the upstream is silent (e.g. slow model
    /// thinking) must release the body stream — and with it both
    /// `LeaseBoundStream` concurrency leases and the upstream connection —
    /// immediately instead of waiting for the next chunk or the idle timeout.
    #[tokio::test]
    async fn streaming_client_disconnect_while_idle_releases_body_stream_immediately() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut remote_client = TcpStream::connect(addr).await.unwrap();
        let (mut gateway_stream, _) = listener.accept().await.unwrap();

        let first_chunk =
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n".to_vec();
        let body_dropped = Arc::new(AtomicBool::new(false));
        let upstream: DebugBodyStream = Box::pin(
            futures_util::stream::iter(vec![Ok::<Vec<u8>, String>(first_chunk)])
                .chain(futures_util::stream::pending::<Result<Vec<u8>, String>>()),
        );
        let mut response = test_streaming_response(Vec::new());
        response.body_stream = Some(Box::pin(DropFlagStream {
            inner: upstream,
            dropped: body_dropped.clone(),
        }));

        let client_task = tokio::spawn(async move {
            let mut received = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !received.windows(5).any(|window| window == b"delta") {
                let read = remote_client.read(&mut buffer).await.unwrap();
                assert!(read > 0, "client closed before the first chunk arrived");
                received.extend_from_slice(&buffer[..read]);
            }
            // Abort the connection while the upstream stays silent.
            drop(remote_client);
        });

        let started = Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            write_streaming_body(
                &mut gateway_stream,
                &mut response,
                Instant::now(),
                &ProxyGatewaySettings::default(),
            ),
        )
        .await
        .expect("write_streaming_body must return promptly after client disconnect");
        let elapsed = started.elapsed();
        client_task.await.unwrap();

        assert!(result.is_err(), "client disconnect must fail the write");
        assert!(
            elapsed < Duration::from_secs(1),
            "disconnect took {elapsed:?}, expected prompt return"
        );
        assert!(
            body_dropped.load(Ordering::SeqCst),
            "body stream must be dropped on disconnect"
        );
        assert!(is_client_disconnect_error(result.as_ref().unwrap_err()));
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Canceled);
        assert_eq!(
            response.error_category.as_deref(),
            Some("client_disconnected")
        );
    }

    /// Buffered bytes from the client (`peek` returns `Ok(n > 0)`) must not be
    /// mistaken for a disconnect: the stream keeps forwarding to completion and
    /// disconnect watching turns off instead of busy-spinning on unread data.
    #[tokio::test]
    async fn client_buffered_bytes_disable_disconnect_watching_without_false_disconnect() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut remote_client = TcpStream::connect(addr).await.unwrap();
        let (mut gateway_stream, _) = listener.accept().await.unwrap();
        remote_client
            .write_all(b"extra-client-bytes")
            .await
            .unwrap();
        remote_client.flush().await.unwrap();

        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, String>>();
        let inner: DebugBodyStream = Box::pin(futures_util::stream::unfold(
            receiver,
            |mut receiver| async move { receiver.recv().await.map(|item| (item, receiver)) },
        ));
        let polls = Arc::new(AtomicUsize::new(0));
        let mut response = test_streaming_response(Vec::new());
        response.body_stream = Some(Box::pin(PollCountStream {
            inner,
            polls: polls.clone(),
        }));

        sender
            .send(Ok(
                b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n".to_vec(),
            ))
            .unwrap();
        let settings = ProxyGatewaySettings::default();
        let write_future = write_streaming_body(
            &mut gateway_stream,
            &mut response,
            Instant::now(),
            &settings,
        );
        let client_future = async {
            let mut buffer = [0_u8; 1024];
            let mut received = Vec::new();
            loop {
                let read = remote_client.read(&mut buffer).await.unwrap();
                assert!(read > 0, "gateway closed before the first chunk arrived");
                received.extend_from_slice(&buffer[..read]);
                if received.windows(5).any(|window| window == b"delta") {
                    break;
                }
            }
            // Let the stream sit idle while the client's extra bytes remain
            // buffered in the gateway's receive queue.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let polls_while_idle = polls.load(Ordering::SeqCst);
            assert!(
                polls_while_idle <= 6,
                "disconnect watching must turn off instead of busy-spinning: {polls_while_idle} polls"
            );
            sender
                .send(Ok(
                    b"event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
                        .to_vec(),
                ))
                .unwrap();
            drop(sender);
            let mut tail = Vec::new();
            loop {
                let read = remote_client.read(&mut buffer).await.unwrap();
                assert!(read > 0, "gateway closed before the terminal chunk arrived");
                tail.extend_from_slice(&buffer[..read]);
                if tail.ends_with(b"0\r\n\r\n") {
                    break;
                }
            }
            (polls_while_idle, tail)
        };

        let (result, (polls_while_idle, tail)) =
            tokio::time::timeout(Duration::from_secs(2), async {
                tokio::join!(write_future, client_future)
            })
            .await
            .expect("stream must complete after buffered client bytes");
        drop(gateway_stream);

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(response.stream_outcome, GatewayStreamOutcome::Completed);
        assert!(
            String::from_utf8_lossy(&tail).contains("response.completed"),
            "the terminal event must reach the client"
        );
        assert!(
            polls_while_idle <= 6,
            "disconnect watching must turn off: {polls_while_idle} polls"
        );
    }
}
