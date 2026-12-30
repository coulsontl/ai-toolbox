//! Codex Responses WebSocket transport for single/failover providers.
//! Aggregate mode uses HTTP/SSE because its model is only known after the
//! downstream WebSocket handshake.

use super::compat::codex_aux_response::build_aux_frames;
use super::compat::codex_aux_task::classify_codex_aux_parts;
use super::compat::codex_remote_compaction::{
    self as codex_remote_compaction, CompactionStreamSummary, CompactionSummaryError,
    RemoteCompactionCompat, COMPACTION_MODE_FALLBACK, COMPACTION_MODE_LOCAL,
    COMPACTION_MODE_NATIVE, COMPACTION_MODE_SIMULATED,
};
use super::compat::provider_kind::ProviderBodyCompat;
use super::http_io::{
    empty_response, header_value, write_response, DebugHttpRequest, DebugHttpResponse,
};
use super::live_requests::LiveRequestInit;
use super::observability::record_gateway_observability_with_transport;
use super::providers::{GatewayProviderSelection, UpstreamProvider};
use super::rectifier::*;
use super::routes::{match_gateway_route, GatewayRoute};
use super::{upstream, GatewayRuntimeContext, NEXT_REQUEST_ID};
use crate::coding::proxy_gateway::model_health::GatewayFailureKind;
use crate::coding::proxy_gateway::privacy::{PrivacyRequest, PrivacySkip};
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    GatewayCliKey, GatewayLiveRequestPhase, GatewayProviderAttempt, GatewayProxyMode,
    GatewayRequestKind, GatewayRequestTransport, GatewayStreamOutcome, GatewayUsageTool,
    GatewayWebSocketMetadata, ProviderHealthKey, ProviderModelHealthKey, ProxyGatewaySettings,
};
use crate::coding::proxy_gateway::usage_parser::{
    classify_sse_event_fields, from_response_body, served_service_tier, SseTerminalKind,
};
use crate::http_client;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use http::{HeaderMap, HeaderValue, Request, StatusCode};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{
    error::CapacityError,
    handshake::{client::generate_key, derive_accept_key, server},
    protocol::{frame::coding::CloseCode, CloseFrame, Role, WebSocketConfig},
    Error as WsError, Message,
};
use tokio_tungstenite::WebSocketStream;

#[cfg(test)]
const MAX_MESSAGE_BYTES: usize = super::http_io::MAX_REQUEST_BODY_BYTES;
const MAX_LOG_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
const MAX_PENDING_REQUESTS: usize = 64;
const MAX_PENDING_BYTES: usize = super::http_io::MAX_REQUEST_BODY_BYTES * 2 + 112 * 1024 * 1024;
const CONNECTION_IDLE_TIMEOUT: Duration = Duration::from_secs(50 * 60);
const CONNECTION_MAX_LIFETIME: Duration = Duration::from_secs(55 * 60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_WRITE_TIMEOUT: Duration = Duration::from_secs(120);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const WEBSOCKET_BETA: &str = "responses_websockets=2026-02-06";
const WEBSOCKET_DISABLED_REASON: &str =
    "Codex WebSocket support is disabled in gateway settings; use HTTP/SSE.";
const AGGREGATE_WEBSOCKET_REASON: &str =
    "Codex aggregate mode uses HTTP/SSE because the model is selected after the WebSocket handshake.";
/// Frames and bytes an opaque-state rectifier turn may hold back while it
/// waits for the first substantive upstream event. Exceeding either bound
/// commits the stream and forwards everything held together with the event
/// that crossed the limit.
const MAX_OPAQUE_RECTIFIER_HELD_FRAMES: usize = 64;
const MAX_OPAQUE_RECTIFIER_HELD_BYTES: usize = 256 * 1024;

fn socket_config_with_limit(max_message_bytes: usize) -> WebSocketConfig {
    WebSocketConfig::default()
        .write_buffer_size(0)
        .max_message_size(Some(max_message_bytes))
        .max_frame_size(Some(max_message_bytes))
}

fn pending_bytes_limit_for_message_limit(max_message_bytes: usize) -> usize {
    // One pending turn holds both the inbound frame and the prepared upstream
    // body (2x), so the queue budget must stay at least 2x the single-message
    // limit to avoid rejecting a single valid large non-incremental request.
    max_message_bytes
        .saturating_mul(2)
        .saturating_add(64 * 1024 * 1024)
        .max(MAX_PENDING_BYTES)
}

fn write_timeout_for_message(message: &Message) -> Duration {
    let payload_bytes = match message {
        Message::Text(text) => text.len(),
        Message::Binary(bytes) => bytes.len(),
        _ => 0,
    };
    let extra_secs = (payload_bytes / (1024 * 1024)) as u64;
    Duration::from_secs(WRITE_TIMEOUT.as_secs().saturating_add(extra_secs)).min(MAX_WRITE_TIMEOUT)
}

pub(super) fn is_upgrade_request(request: &DebugHttpRequest) -> bool {
    header_value(&request.headers, "upgrade")
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
        || header_value(&request.headers, "sec-websocket-key").is_some()
}

fn is_codex_responses_route(route: &GatewayRoute) -> bool {
    route.cli_key == GatewayCliKey::Codex
        && matches!(
            route.forwarded_path.as_str(),
            "/v1/responses" | "/responses"
        )
}

fn fallback_reason(provider: &UpstreamProvider) -> Option<&'static str> {
    if provider.plugin_provider.is_some() {
        // A plugin provider's transport is the Bun host's `fetch`; its base
        // URL is a placeholder (`https://plugin.local`), not a dialable host.
        return Some("Plugin providers use HTTP/SSE.");
    }
    if provider.target_protocol != AiProtocol::OpenAiResponses {
        return Some("The selected provider requires protocol conversion; use HTTP/SSE.");
    }
    if ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
        == Some(ProviderBodyCompat::Copilot)
    {
        return Some("This provider selects its protocol per request; use HTTP/SSE.");
    }
    if provider.supports_websockets == Some(false) {
        return Some("WebSocket transport is disabled for the selected provider; use HTTP/SSE.");
    }
    None
}

struct HandshakeFailure {
    status: u16,
    upstream_status: Option<u16>,
    message: String,
    headers: HeaderMap,
    body: Vec<u8>,
    attempts: Vec<GatewayProviderAttempt>,
}

impl HandshakeFailure {
    fn local(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            upstream_status: None,
            message: message.into(),
            headers: HeaderMap::new(),
            body: Vec::new(),
            attempts: Vec::new(),
        }
    }
}

fn header_has_token(headers: &HeaderMap, name: &str, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
}

fn validate_upstream_handshake(headers: &HeaderMap, key: &str) -> bool {
    header_has_token(headers, "connection", "upgrade")
        && header_has_token(headers, "upgrade", "websocket")
        && headers.get("sec-websocket-accept").and_then(|value| value.to_str().ok())
            == Some(derive_accept_key(key.as_bytes()).as_str())
        // No extensions/subprotocols were offered: accepting either would make
        // the uncompressed frame reader interpret a different wire protocol.
        && !headers.contains_key("sec-websocket-extensions")
        && !headers.contains_key("sec-websocket-protocol")
}

async fn connect_upstream(
    request: &DebugHttpRequest,
    provider: &UpstreamProvider,
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    max_message_bytes: usize,
) -> Result<(WebSocketStream<reqwest::Upgraded>, HeaderMap, String), HandshakeFailure> {
    if !context.settings_snapshot().codex_websocket_enabled {
        return Err(HandshakeFailure::local(426, WEBSOCKET_DISABLED_REASON));
    }
    let db = context
        .db
        .as_ref()
        .ok_or_else(|| HandshakeFailure::local(503, "Gateway database is unavailable"))?;
    let mut url = upstream::websocket_provider_url(provider, route)
        .map_err(|error| HandshakeFailure::local(502, error))?;
    let scheme = match url.scheme() {
        "ws" | "http" => "http",
        "wss" | "https" => "https",
        _ => {
            return Err(HandshakeFailure::local(
                502,
                "Unsupported WebSocket upstream URL",
            ))
        }
    };
    url.set_scheme(scheme)
        .map_err(|_| HandshakeFailure::local(502, "Invalid upstream URL scheme"))?;
    let mut display_url = url.clone();
    let _ = display_url.set_scheme(if scheme == "https" { "wss" } else { "ws" });
    let client = http_client::client_websocket_handshake(db)
        .await
        .map_err(|error| HandshakeFailure::local(502, error))?;
    let mut headers = upstream::build_upstream_headers(request, provider, None)
        .map_err(|error| HandshakeFailure::local(400, error))?
        .map;
    let keys: Vec<_> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("sec-websocket-"))
        .cloned()
        .collect();
    for name in keys {
        headers.remove(name);
    }
    for name in [
        "content-length",
        "content-type",
        "content-encoding",
        "transfer-encoding",
        "host",
        "accept",
    ] {
        headers.remove(name);
    }
    let key = generate_key();
    headers.insert("connection", HeaderValue::from_static("Upgrade"));
    headers.insert("upgrade", HeaderValue::from_static("websocket"));
    headers.insert("sec-websocket-version", HeaderValue::from_static("13"));
    headers.insert(
        "sec-websocket-key",
        HeaderValue::from_str(&key).expect("generated WebSocket key"),
    );
    if !headers.contains_key("openai-beta") {
        headers.insert("openai-beta", HeaderValue::from_static(WEBSOCKET_BETA));
    }
    let handshake_timeout = Duration::from_secs(
        context
            .settings_snapshot()
            .effective_app_config(GatewayCliKey::Codex)
            .streaming_first_byte_timeout_secs
            .max(1),
    );
    let mut response = timeout(
        handshake_timeout,
        client
            .get(url)
            .version(http::Version::HTTP_11)
            .headers(headers)
            .send(),
    )
    .await
    .map_err(|_| HandshakeFailure::local(504, "WebSocket upstream handshake timed out"))?
    .map_err(|error| {
        HandshakeFailure::local(
            502,
            format!(
                "WebSocket upstream handshake failed: {}",
                error.without_url()
            ),
        )
    })?;
    let status = response.status();
    let headers = response.headers().clone();
    if status != StatusCode::SWITCHING_PROTOCOLS {
        let mut body = Vec::new();
        let _ = timeout(Duration::from_secs(5), async {
            while body.len() < 16 * 1024 {
                let Some(chunk) = response.chunk().await? else {
                    break;
                };
                body.extend_from_slice(&chunk[..chunk.len().min(16 * 1024 - body.len())]);
            }
            Ok::<_, reqwest::Error>(())
        })
        .await;
        let unsupported = matches!(status.as_u16(), 200..=399 | 404 | 405 | 426 | 501);
        return Err(HandshakeFailure {
            status: if unsupported { 426 } else { status.as_u16() },
            upstream_status: Some(status.as_u16()),
            message: if unsupported {
                "Upstream does not support a Responses WebSocket upgrade; use HTTP/SSE.".to_string()
            } else {
                format!("Upstream rejected the WebSocket handshake ({status})")
            },
            headers,
            body,
            attempts: Vec::new(),
        });
    }
    if !validate_upstream_handshake(&headers, &key) {
        let mut failure = HandshakeFailure::local(502, "Invalid upstream WebSocket handshake");
        failure.upstream_status = Some(101);
        return Err(failure);
    }
    let upgraded = response.upgrade().await.map_err(|error| {
        HandshakeFailure::local(
            502,
            format!(
                "Could not upgrade upstream connection: {}",
                error.without_url()
            ),
        )
    })?;
    Ok((
        WebSocketStream::from_raw_socket(
            upgraded,
            Role::Client,
            Some(socket_config_with_limit(max_message_bytes)),
        )
        .await,
        headers,
        display_url.to_string(),
    ))
}

/// 判定本次握手是否属于“单渠道部署”，即是否可以跳过冷却/健康过滤。
///
/// 与 HTTP 通道 `runtime/upstream.rs` 的 `is_single_provider` 保持同一语义：
/// 只有候选数恰好为 1，且（不是聚合模式，或聚合模式打开了跨站故障转移）时，
/// 才把唯一候选无条件尝试。聚合模式 + 跨站开关关闭时候选被有意收窄到一个
/// 站点，此时冷却过滤必须继续生效，不能硬打冷却中的站点。
fn is_single_provider_deployment(
    candidate_count: usize,
    selection: Option<&GatewayProviderSelection>,
) -> bool {
    candidate_count == 1
        && selection
            .filter(|selection| selection.mode == GatewayProxyMode::Aggregate)
            .is_none_or(|selection| selection.cross_site_failover)
}

pub(super) async fn handle_upgrade_with_limit(
    stream: &mut TcpStream,
    mut request: DebugHttpRequest,
    context: &GatewayRuntimeContext,
    max_message_bytes: usize,
) -> io::Result<()> {
    let started_at = Utc::now();
    let started = Instant::now();
    let connection_id = uuid::Uuid::new_v4().to_string();
    let client_ip = stream
        .peer_addr()
        .ok()
        .map(|addr| crate::plugins::api_keys::unmap_ip(addr.ip()).to_string());
    let loopback_peer = stream
        .peer_addr()
        .ok()
        .is_some_and(|addr| crate::plugins::api_keys::is_loopback_ip(addr.ip()));
    let user_agent = super::http_io::request_user_agent(&request);
    let initial_frames = std::mem::take(&mut request.body);
    let mut handshake_request = Request::builder()
        .method(request.method.as_str())
        .uri(&request.path);
    for (name, value) in &request.headers {
        handshake_request = handshake_request.header(name, value);
    }
    let downstream_response = handshake_request
        .body(())
        .ok()
        .and_then(|request| server::create_response(&request).ok());
    let Some(mut downstream_response) = downstream_response else {
        return write_handshake_failure(
            stream,
            &request,
            context,
            &connection_id,
            started_at,
            started,
            None,
            HandshakeFailure::local(400, "Invalid WebSocket upgrade request"),
        )
        .await;
    };
    let Some(route) = match_gateway_route(&request.path).filter(is_codex_responses_route) else {
        return write_handshake_failure(
            stream,
            &request,
            context,
            &connection_id,
            started_at,
            started,
            None,
            HandshakeFailure::local(
                426,
                "WebSocket transport is supported only on the Codex Responses route",
            ),
        )
        .await;
    };
    if !context.settings_snapshot().codex_websocket_enabled {
        return write_handshake_failure(
            stream,
            &request,
            context,
            &connection_id,
            started_at,
            started,
            None,
            HandshakeFailure::local(426, WEBSOCKET_DISABLED_REASON),
        )
        .await;
    }
    let Some(db) = context.db.as_ref() else {
        return write_handshake_failure(
            stream,
            &request,
            context,
            &connection_id,
            started_at,
            started,
            None,
            HandshakeFailure::local(503, "Gateway database is unavailable"),
        )
        .await;
    };
    let candidates = match context
        .load_candidate_providers(db, GatewayCliKey::Codex)
        .await
    {
        Ok(candidates) => candidates,
        Err(error) => {
            return write_handshake_failure(
                stream,
                &request,
                context,
                &connection_id,
                started_at,
                started,
                None,
                HandshakeFailure::local(502, error),
            )
            .await
        }
    };
    if candidates
        .selection
        .as_ref()
        .is_some_and(|selection| selection.mode == GatewayProxyMode::Aggregate)
    {
        return write_handshake_failure(
            stream,
            &request,
            context,
            &connection_id,
            started_at,
            started,
            None,
            HandshakeFailure::local(426, AGGREGATE_WEBSOCKET_REASON),
        )
        .await;
    }
    let apply_mapping = !candidates
        .selection
        .as_ref()
        .is_some_and(|selection| selection.mode == GatewayProxyMode::Single);
    let settings = context.settings_snapshot();
    let app_config = settings.effective_app_config(GatewayCliKey::Codex);
    let is_single_provider =
        is_single_provider_deployment(candidates.providers.len(), candidates.selection.as_ref());
    upstream::refresh_health_registry(context);
    let mut last_failure = HandshakeFailure::local(503, "No available Codex provider");
    let mut last_provider = None;
    let mut shutdown = context.websocket_shutdown.subscribe();
    let mut attempts = Vec::new();
    let mut skipped_by_health = 0_u32;
    let retryable_status_codes =
        crate::coding::proxy_gateway::retryable_status::retryable_status_code_set(
            &settings.retryable_status_codes,
        )
        .unwrap_or_else(|_| {
            crate::coding::proxy_gateway::retryable_status::default_retryable_status_codes()
                .into_iter()
                .collect()
        });
    let candidate_count = candidates.providers.len();
    let mut rate_limit_budget_remaining =
        Duration::from_secs(settings.rate_limit_retry_budget_secs);
    // A non-final candidate that answered 429 must fail over immediately, not
    // sleep the generic retry interval before the next provider.
    let mut skip_retry_wait_before_next_attempt = false;
    'providers: for (candidate_index, provider) in candidates.providers.into_iter().enumerate() {
        let current_is_last_candidate =
            upstream::is_last_candidate(candidate_index, candidate_count);
        if attempts.len() as u64 > u64::from(app_config.max_retry_count) {
            break;
        }
        // response.create (and its model) arrives only after the handshake.
        let provider_available = context
            .health_registry
            .as_ref()
            .and_then(|registry| registry.lock().ok())
            .map(|registry| {
                registry.is_provider_available(
                    &ProviderHealthKey {
                        cli_key: GatewayCliKey::Codex,
                        provider_id: provider.id.clone(),
                    },
                    Utc::now(),
                )
            })
            .unwrap_or(true);
        if !is_single_provider && !provider_available {
            skipped_by_health = skipped_by_health.saturating_add(1);
            continue;
        }
        if let Some(reason) = fallback_reason(&provider) {
            let mut failure = HandshakeFailure::local(426, reason);
            failure.attempts = attempts;
            return write_handshake_failure(
                stream,
                &request,
                context,
                &connection_id,
                started_at,
                started,
                Some(&provider),
                failure,
            )
            .await;
        }
        let mut provider_attempt_count = 0;
        let mut rate_limit_retry_count = 0_u32;
        let mut next_attempt_retry_wait: Option<Duration> = None;
        loop {
            if attempts.len() as u64 > u64::from(app_config.max_retry_count) {
                break 'providers;
            }
            if *shutdown.borrow() {
                return Ok(());
            }
            let attempt_retry_wait = if attempts.is_empty() {
                None
            } else if skip_retry_wait_before_next_attempt {
                skip_retry_wait_before_next_attempt = false;
                None
            } else if let Some(wait) = next_attempt_retry_wait.take() {
                // A budgeted 429 wait replaces the fixed retry interval for
                // this attempt, and must stay interruptible by shutdown.
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {},
                    _ = shutdown.changed() => return Ok(()),
                }
                Some(wait)
            } else {
                let wait = Duration::from_secs(app_config.retry_interval_secs);
                tokio::select! {
                    _ = tokio::time::sleep(wait) => {},
                    _ = shutdown.changed() => return Ok(()),
                }
                (wait > Duration::ZERO).then_some(wait)
            };
            provider_attempt_count += 1;
            let attempt_started_at = Utc::now();
            let attempt_started = Instant::now();
            let connected = tokio::select! {
                result = connect_upstream(&request, &provider, context, &route, max_message_bytes) => result,
                _ = shutdown.changed() => return Ok(()),
            };
            attempts.push(GatewayProviderAttempt {
                provider_id: Some(provider.id.clone()),
                provider_name: Some(provider.name.clone()),
                upstream_model_id: None,
                upstream_model_name: None,
                status_code: Some(
                    connected
                        .as_ref()
                        .map(|_| 101)
                        .unwrap_or_else(|error| error.status),
                ),
                success: connected.is_ok(),
                error_category: connected.as_ref().err().map(|error| {
                    if error.status == 426 {
                        "websocket_fallback"
                    } else {
                        "websocket_handshake_failed"
                    }
                    .to_string()
                }),
                error_message: connected.as_ref().err().map(|error| error.message.clone()),
                attempt_count: provider_attempt_count,
                total_attempt_count: attempts.len() as u32 + 1,
                started_at: Some(attempt_started_at),
                duration_ms: Some(upstream::duration_millis(attempt_started.elapsed())),
                retry_wait_ms: attempt_retry_wait.map(upstream::duration_millis),
                sticky_hit: None,
            });
            match connected {
                Ok((upstream_socket, upstream_headers, upstream_url)) => {
                    // A settings save can finish while the upstream handshake is in flight.
                    // The client must still receive 426 before any downstream upgrade.
                    if !context.settings_snapshot().codex_websocket_enabled {
                        let mut failure = HandshakeFailure::local(426, WEBSOCKET_DISABLED_REASON);
                        failure.upstream_status = Some(101);
                        failure.attempts = attempts;
                        return write_handshake_failure(
                            stream,
                            &request,
                            context,
                            &connection_id,
                            started_at,
                            started,
                            Some(&provider),
                            failure,
                        )
                        .await;
                    }
                    for (name, value) in &upstream_headers {
                        if !matches!(
                            name.as_str(),
                            "connection" | "upgrade" | "content-length" | "transfer-encoding"
                        ) && !name.as_str().starts_with("sec-websocket-")
                        {
                            downstream_response
                                .headers_mut()
                                .append(name, value.clone());
                        }
                    }
                    let mut wire = Vec::new();
                    server::write_response(&mut wire, &downstream_response).map_err(io_error)?;
                    timeout(WRITE_TIMEOUT, async {
                        stream.write_all(&wire).await?;
                        stream.flush().await
                    })
                    .await
                    .map_err(|_| io_error("Client WebSocket handshake write timed out"))??;
                    let downstream = WebSocketStream::from_partially_read(
                        stream,
                        initial_frames,
                        Role::Server,
                        Some(socket_config_with_limit(max_message_bytes)),
                    )
                    .await;
                    let response_headers = downstream_response
                        .headers()
                        .iter()
                        .filter_map(|(name, value)| {
                            value
                                .to_str()
                                .ok()
                                .map(|value| (name.to_string(), value.to_string()))
                        })
                        .collect();
                    return relay(
                        downstream,
                        upstream_socket,
                        &request,
                        provider,
                        route,
                        context,
                        connection_id,
                        upstream_url,
                        response_headers,
                        apply_mapping,
                        attempts,
                        pending_bytes_limit_for_message_limit(max_message_bytes),
                        client_ip,
                        user_agent,
                        loopback_peer,
                    )
                    .await;
                }
                Err(failure) => {
                    let is_rate_limit = failure.status == 429;
                    let hard_quota =
                        is_rate_limit && upstream::is_hard_quota_rate_limit_body(&failure.body);
                    let retry_after = if is_rate_limit {
                        failure
                            .headers
                            .get("retry-after")
                            .and_then(|value| value.to_str().ok())
                            .and_then(|raw| upstream::parse_rate_limit_retry_after(Some(raw)))
                    } else {
                        None
                    };
                    let retryable =
                        failure.status != 426 && retryable_status_codes.contains(&failure.status);
                    let retry_current = !hard_quota
                        && upstream::can_retry_current_provider(
                            upstream::classify_status_failure(failure.status)
                                .unwrap_or(GatewayFailureKind::Connection),
                            provider_attempt_count - 1,
                            app_config.per_provider_retry_count,
                            attempts.len().saturating_sub(1) as u32,
                            app_config.max_retry_count,
                        );
                    let retry_count = attempts.len().saturating_sub(1) as u32;
                    let automatic_rate_limit_retry = is_rate_limit
                        && !hard_quota
                        && current_is_last_candidate
                        && rate_limit_budget_remaining > Duration::ZERO
                        && retry_count < app_config.max_retry_count;
                    last_failure = failure;
                    last_provider = Some(provider.clone());
                    if !retryable {
                        break 'providers;
                    }
                    if retry_current {
                        if is_rate_limit && rate_limit_budget_remaining > Duration::ZERO {
                            // Budget enabled: failover candidates move on
                            // immediately; only the final candidate may wait.
                            if !current_is_last_candidate {
                                skip_retry_wait_before_next_attempt = true;
                                break;
                            }
                            let Some(wait) = upstream::rate_limit_retry_wait(
                                retry_after,
                                rate_limit_retry_count.saturating_add(1),
                                app_config.retry_interval_secs,
                                rate_limit_budget_remaining,
                            ) else {
                                // An over-budget wait is not truncated; the
                                // final candidate returns its original 429.
                                break;
                            };
                            rate_limit_retry_count = rate_limit_retry_count.saturating_add(1);
                            rate_limit_budget_remaining =
                                rate_limit_budget_remaining.saturating_sub(wait);
                            next_attempt_retry_wait = Some(wait);
                            continue;
                        }
                        continue;
                    }
                    if automatic_rate_limit_retry {
                        let Some(wait) = upstream::rate_limit_retry_wait(
                            retry_after,
                            rate_limit_retry_count.saturating_add(1),
                            app_config.retry_interval_secs,
                            rate_limit_budget_remaining,
                        ) else {
                            break 'providers;
                        };
                        rate_limit_retry_count = rate_limit_retry_count.saturating_add(1);
                        rate_limit_budget_remaining =
                            rate_limit_budget_remaining.saturating_sub(wait);
                        next_attempt_retry_wait = Some(wait);
                        continue;
                    }
                    if is_rate_limit && !current_is_last_candidate {
                        // Move to the next candidate immediately.
                        skip_retry_wait_before_next_attempt = true;
                    }
                    break;
                }
            }
        }
    }
    // 所有候选都被健康过滤跳过且没有发起任何握手时，用与 HTTP 503
    // `cooling_down` 相同的语义说明原因，而不是笼统的“没有可用渠道”。
    if attempts.is_empty() && skipped_by_health > 0 {
        last_failure = HandshakeFailure::local(
            503,
            "All provider candidates are cooling down; no upstream handshake was attempted.",
        );
    }
    last_failure.attempts = attempts;
    write_handshake_failure(
        stream,
        &request,
        context,
        &connection_id,
        started_at,
        started,
        last_provider.as_ref(),
        last_failure,
    )
    .await
}

async fn write_handshake_failure(
    stream: &mut TcpStream,
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
    connection_id: &str,
    started_at: DateTime<Utc>,
    started: Instant,
    provider: Option<&UpstreamProvider>,
    failure: HandshakeFailure,
) -> io::Result<()> {
    let fallback = failure.status == 426;
    let mut response = empty_response(
        failure.status,
        StatusCode::from_u16(failure.status)
            .ok()
            .and_then(|status| status.canonical_reason())
            .unwrap_or("Gateway error"),
        "openai-compatible",
        &failure.message,
    );
    response.cli_key = match_gateway_route(&request.path)
        .filter(is_codex_responses_route)
        .map(|_| GatewayCliKey::Codex);
    response
        .headers
        .push(("Content-Type".to_string(), "application/json".to_string()));
    response.body = serde_json::to_vec(&json!({"error":{"type":"gateway_error","code":if fallback {"websocket_fallback"} else {"websocket_handshake_failed"},"message":failure.message}})).unwrap_or_default();
    response.response_body_bytes = response.body.len() as u64;
    response.error_category = Some(
        if fallback {
            "websocket_fallback"
        } else {
            "websocket_handshake_failed"
        }
        .to_string(),
    );
    response.upstream_status_code = failure.upstream_status;
    let peer_ip = stream.peer_addr().ok().map(|addr| addr.ip());
    response.client_ip = peer_ip
        .map(|ip| crate::plugins::api_keys::unmap_ip(ip).to_string());
    response.user_agent = super::http_io::request_user_agent(request);
    if peer_ip.is_some_and(crate::plugins::api_keys::is_loopback_ip) {
        response.auth_outcome = Some("loopback_open".to_string());
    }
    response.provider_attempts = failure.attempts.clone();
    response.attempt_count = failure.attempts.len() as u32;
    response.provider_attempt_count = failure
        .attempts
        .last()
        .map_or(0, |attempt| attempt.attempt_count);
    response.failover = failure
        .attempts
        .iter()
        .filter_map(|attempt| attempt.provider_id.as_ref())
        .any(|id| Some(id.as_str()) != provider.map(|provider| provider.id.as_str()));
    if !failure.body.is_empty() {
        response.upstream_response_body_bytes = failure.body.len() as u64;
        response.upstream_response_body = Some(failure.body);
    }
    if let Some(retry_after) = failure
        .headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
    {
        response
            .headers
            .push(("Retry-After".to_string(), retry_after.to_string()));
    }
    if let Some(provider) = provider {
        response.provider_id = Some(provider.id.clone());
        response.provider_name = Some(provider.name.clone());
    }
    let result = write_response(stream, &mut response, started, &context.settings_snapshot()).await;
    record_gateway_observability_with_transport(
        request,
        &response,
        context,
        started_at,
        Utc::now(),
        GatewayRequestTransport::Websocket,
        GatewayRequestKind::WebsocketHandshake,
        Some(GatewayWebSocketMetadata {
            connection_id: connection_id.to_string(),
            handshake_status: failure.status,
            upstream_handshake_status: failure.upstream_status,
            fallback_reason: fallback.then_some(failure.message),
            handshake_attempts: failure.attempts,
            ..Default::default()
        }),
    );
    result
}

/// Close/disconnect attribution attached to every turn still pending when the
/// relay loop exits. Normal terminal events never write these fields.
#[derive(Debug, Default)]
struct WebSocketCloseDiagnostics {
    initiator: Option<&'static str>,
    code: Option<u16>,
    reason: Option<String>,
}

impl WebSocketCloseDiagnostics {
    fn new(initiator: &'static str) -> Self {
        Self {
            initiator: Some(initiator),
            code: None,
            reason: None,
        }
    }

    fn from_close_frame(initiator: &'static str, frame: Option<&CloseFrame>) -> Self {
        let (code, reason) = extract_close_frame(frame);
        Self {
            initiator: Some(initiator),
            code,
            reason,
        }
    }
}

const MAX_DIAGNOSTIC_CHARS: usize = 240;

fn truncate_diagnostic(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

fn extract_close_frame(frame: Option<&CloseFrame>) -> (Option<u16>, Option<String>) {
    let Some(frame) = frame else {
        return (None, None);
    };
    let reason = frame.reason.trim();
    (
        Some(u16::from(frame.code)),
        (!reason.is_empty()).then(|| truncate_diagnostic(reason, MAX_DIAGNOSTIC_CHARS)),
    )
}

struct PendingTurn {
    request: DebugHttpRequest,
    response: DebugHttpResponse,
    metadata: GatewayWebSocketMetadata,
    kind: GatewayRequestKind,
    started_at: DateTime<Utc>,
    started: Instant,
    last_event: Instant,
    received_event: bool,
    last_event_type: Option<String>,
    failure_kind: Option<GatewayFailureKind>,
    restore_map: HashMap<String, super::compat::xai_responses::NamespacedName>,
    privacy_restorer: Option<crate::coding::proxy_gateway::privacy::stream::EventRestorer>,
    /// Set when this turn asked the upstream for a continuation summary, in
    /// which case the upstream's own stream is consumed and replaced by a
    /// synthesized `compaction` item.
    compaction: Option<CompactionTurn>,
    /// Set for an ordinary turn whose request carries opaque Responses state.
    /// While the upstream has produced only lifecycle frames the relay holds
    /// them back so a rejection can be rectified on the same socket without
    /// leaking the discarded attempt to Codex.
    opaque_rectifier: Option<OpaqueRectifierTurn>,
    /// Route-key auxiliary turns run as a one-shot HTTP request instead of
    /// sharing the pinned upstream WebSocket, so they must not be judged by the
    /// WebSocket first-byte/idle timers. The HTTP request has its own timeout.
    aux_http_in_flight: bool,
    /// Name of the built-in persona that rewrote this turn's prompt, carried
    /// until the response's request-side observations are final.
    persona_rewrite: Option<String>,
}

struct AuxHttpCompletion {
    request_id: u64,
    lane: String,
    outcome: upstream::WebSocketAuxHttpOutcome,
}

/// A compaction turn in flight, and how far the relay has got with it.
///
/// The upstream's frames are consumed rather than forwarded on this path, which
/// leaves three ways out. A pass-through turn whose upstream streamed its own
/// `compaction` item has it replayed verbatim — that is the whole point of
/// forwarding the trigger. One whose upstream answered an ordinary message is
/// refused once and then asked again as a plain summary, because an ordinary
/// assistant reply was never written under the summarization instruction. A
/// summarize turn seals the text into this Gateway's own item.
#[derive(Debug)]
struct CompactionTurn {
    /// Whether this attempt asks for text the Gateway seals itself, as opposed
    /// to asking the upstream for its own item.
    summarizing: bool,
    /// Whether that summarization came from a refused offer of the trigger,
    /// which is what the request log reports as a fallback rather than as a
    /// turn a converted target could never have served natively.
    retried: bool,
    summary: CompactionStreamSummary,
    /// Frames of the attempt in flight. Only kept while the upstream may answer
    /// natively: its own reply has to be replayed byte for byte, and a reply
    /// that is not one has to be discarded before the retry.
    attempt_frames: Vec<Vec<u8>>,
    /// Set between sending a retry and its first frame. The reply that follows
    /// is a different response, so the relay must adopt its id instead of
    /// treating it as a stray event from another turn.
    awaiting_new_response_id: bool,
}

impl CompactionTurn {
    fn pass_through() -> Self {
        Self {
            summarizing: false,
            retried: false,
            summary: CompactionStreamSummary::default(),
            attempt_frames: Vec::new(),
            awaiting_new_response_id: false,
        }
    }

    fn summarize() -> Self {
        Self {
            summarizing: true,
            ..Self::pass_through()
        }
    }

    /// Switches this turn from a refused pass-through attempt to a retry, and
    /// returns whether the attempt that just ended was the pass-through one.
    fn begin_summarizing_retry(&mut self) -> bool {
        if self.summarizing {
            return false;
        }
        self.summarizing = true;
        self.retried = true;
        self.summary = CompactionStreamSummary::default();
        self.attempt_frames.clear();
        self.awaiting_new_response_id = true;
        true
    }

    /// The request-log label this turn's item will be attributed to, once the
    /// sealing has actually produced one.
    fn served_mode_label(&self) -> &'static str {
        if self.retried {
            COMPACTION_MODE_FALLBACK
        } else {
            COMPACTION_MODE_SIMULATED
        }
    }
}

/// A turn's in-flight opaque-state rectification state.
///
/// The request is sent as-is first. Lifecycle frames are held until the
/// upstream shows substantive output; if it answers with an opaque-state
/// rejection instead, the turn is rebuilt without the rejected state and
/// re-sent once on the same socket.
#[derive(Debug)]
struct OpaqueRectifierTurn {
    /// Whether lifecycle frames of the current attempt are still held back.
    holding: bool,
    /// Lifecycle frames withheld from the client for the current attempt.
    held_frames: Vec<Vec<u8>>,
    /// Whether the single rectified retry of this turn has been sent.
    retried: bool,
    /// Set between sending the retry and its first response id. The response
    /// that follows is a different response, so the lane must adopt its id
    /// instead of rejecting it as a stray event.
    awaiting_new_response_id: bool,
    /// The pre-privacy `response.create` body sent on the current attempt.
    /// Rebuilt bodies decode our own capsules back to plaintext, so every
    /// retry must be masked again before it goes on the wire.
    sent_plain_body: Vec<u8>,
}

impl OpaqueRectifierTurn {
    fn new(sent_plain_body: Vec<u8>) -> Self {
        Self {
            holding: true,
            held_frames: Vec::new(),
            retried: false,
            awaiting_new_response_id: false,
            sent_plain_body,
        }
    }

    fn memory_bytes(&self) -> usize {
        self.sent_plain_body.len()
            + self.held_frames.iter().map(Vec::len).sum::<usize>()
    }

    fn release(&mut self) -> Vec<Vec<u8>> {
        self.holding = false;
        std::mem::take(&mut self.held_frames)
    }

    fn would_overflow(&self, frames: &[Vec<u8>]) -> bool {
        let incoming_bytes = frames.iter().map(Vec::len).sum::<usize>();
        self.held_frames.len() + frames.len() > MAX_OPAQUE_RECTIFIER_HELD_FRAMES
            || self
                .held_frames
                .iter()
                .map(Vec::len)
                .sum::<usize>()
                .saturating_add(incoming_bytes)
                > MAX_OPAQUE_RECTIFIER_HELD_BYTES
    }
}

enum OpaqueRectifierDecision {
    /// No holding rectifier governs this frame; forward it normally.
    Inactive,
    /// Lifecycle frame stored; send nothing to the client this cycle.
    Held,
    /// Forward these released held frames before the current frame.
    Release(Vec<Vec<u8>>),
    /// Send this rectified body upstream and discard the rejected attempt.
    Retry(Vec<u8>),
    /// Deliver this local terminal error frame and finish as request_schema.
    LocalError(String),
}

fn websocket_local_error_frame(stream_id: Option<&str>, code: &str, message: &str) -> String {
    let mut payload = json!({
        "type": "error",
        "status": 400,
        "error": {
            "type": "invalid_request_error",
            "code": code,
            "message": message,
        }
    });
    if let Some(stream_id) = stream_id {
        payload["stream_id"] = json!(stream_id);
    }
    payload.to_string()
}

fn detect_opaque_state_rejection(
    value: &Value,
) -> Option<ResponsesEncryptedContentError> {
    let error = value
        .pointer("/response/error")
        .filter(|error| !error.is_null())
        .or_else(|| value.get("error").filter(|error| !error.is_null()))
        .unwrap_or(value);
    let body = serde_json::to_vec(error).ok()?;
    detect_responses_opaque_state_error_body(&body)
}

impl PendingTurn {
    /// Applies the opaque-state rectifier to one upstream frame while the
    /// turn is holding lifecycle frames. Returns what the relay must do next.
    fn apply_opaque_rectifier_frame(
        &mut self,
        provider: &UpstreamProvider,
        context: &GatewayRuntimeContext,
        value: Option<&Value>,
        terminal: Option<SseTerminalKind>,
        model_locked: bool,
        current_frames: Vec<Vec<u8>>,
    ) -> OpaqueRectifierDecision {
        let Some(rectifier) = self.opaque_rectifier.as_ref() else {
            return OpaqueRectifierDecision::Inactive;
        };
        if !rectifier.holding {
            return OpaqueRectifierDecision::Inactive;
        }

        if terminal == Some(SseTerminalKind::Failed) && !model_locked {
            let rejection = value
                .and_then(detect_opaque_state_rejection)
                .filter(|rejection| {
                    opaque_state_retry_allows_request(
                        rejection,
                        Some(&rectifier.sent_plain_body),
                    )
                });
            let Some(mut rejection) = rejection else {
                let rectifier = self
                    .opaque_rectifier
                    .as_mut()
                    .expect("holding opaque rectifier");
                return OpaqueRectifierDecision::Release(rectifier.release());
            };
            if ProviderBodyCompat::from_provider_meta(
                Some(&provider.meta),
                AiProtocol::OpenAiResponses,
            ) != Some(ProviderBodyCompat::CodexOfficial)
            {
                rejection.replace_compaction = true;
            }
            if rejection.should_cache_cipher {
                context.side_stores.remember_rejected_responses_ciphers(
                    upstream::provider_config_identity(provider),
                    &rectifier.sent_plain_body,
                    rejection.message.as_deref().unwrap_or_default(),
                );
            }
            let already_retried = rectifier.retried;
            let is_agent_task =
                current_input_is_encrypted_agent_task(&rectifier.sent_plain_body);
            if already_retried {
                if is_agent_task {
                    // RECT-023: the turn's own sub-agent task is the only
                    // unreadable state left after the retry stripped the rest.
                    if let Some(rectifier) = self.opaque_rectifier.as_mut() {
                        rectifier.holding = false;
                        rectifier.held_frames.clear();
                    }
                    self.failure_kind = Some(GatewayFailureKind::RequestSchema);
                    self.response.error_category = Some("request_schema".to_string());
                    self.response.note = UNREADABLE_AGENT_TASK_MESSAGE.to_string();
                    return OpaqueRectifierDecision::LocalError(websocket_local_error_frame(
                        self.metadata.stream_id.as_deref(),
                        UNREADABLE_AGENT_TASK_CODE,
                        UNREADABLE_AGENT_TASK_MESSAGE,
                    ));
                }
                let rectifier = self
                    .opaque_rectifier
                    .as_mut()
                    .expect("holding opaque rectifier");
                return OpaqueRectifierDecision::Release(rectifier.release());
            }
            let built = build_responses_encrypted_content_rectified_body(
                &rectifier.sent_plain_body,
                &rejection,
            );
            match built {
                Ok(Some(rectified_plain)) => {
                    let privacy = self.response.privacy.clone();
                    let wire_body = match &privacy {
                        Some(privacy) => match privacy.prepare(&rectified_plain, &provider.id) {
                            Ok(body) => body,
                            Err(message) => {
                                privacy.fail();
                                if let Some(rectifier) = self.opaque_rectifier.as_mut() {
                                    rectifier.holding = false;
                                    rectifier.held_frames.clear();
                                }
                                self.failure_kind = Some(GatewayFailureKind::RequestSchema);
                                self.response.error_category =
                                    Some("request_schema".to_string());
                                self.response.note = message.clone();
                                return OpaqueRectifierDecision::LocalError(
                                    websocket_local_error_frame(
                                        self.metadata.stream_id.as_deref(),
                                        "privacy_request_blocked",
                                        &message,
                                    ),
                                );
                            }
                        },
                        None => rectified_plain.clone(),
                    };
                    if let Some(rectifier) = self.opaque_rectifier.as_mut() {
                        rectifier.retried = true;
                        rectifier.holding = true;
                        rectifier.held_frames.clear();
                        rectifier.awaiting_new_response_id = true;
                        rectifier.sent_plain_body = rectified_plain;
                    }
                    self.response.token_usage =
                        crate::coding::proxy_gateway::usage_parser::TokenUsage::default();
                    self.response.served_service_tier = None;
                    self.metadata.response_id = None;
                    if let Some(privacy) = &privacy {
                        privacy.reset_usage();
                    }
                    self.response.upstream_request_body = Some(wire_body.clone());
                    self.failure_kind = None;
                    self.response.error_category = None;
                    self.response.note.clear();
                    self.metadata.error_status = None;
                    self.last_event_type = None;
                    self.privacy_restorer = privacy
                        .clone()
                        .map(crate::coding::proxy_gateway::privacy::stream::EventRestorer::new);
                    OpaqueRectifierDecision::Retry(wire_body)
                }
                Ok(None) if is_agent_task => {
                    if let Some(rectifier) = self.opaque_rectifier.as_mut() {
                        rectifier.holding = false;
                        rectifier.held_frames.clear();
                    }
                    self.failure_kind = Some(GatewayFailureKind::RequestSchema);
                    self.response.error_category = Some("request_schema".to_string());
                    self.response.note = UNREADABLE_AGENT_TASK_MESSAGE.to_string();
                    OpaqueRectifierDecision::LocalError(websocket_local_error_frame(
                        self.metadata.stream_id.as_deref(),
                        UNREADABLE_AGENT_TASK_CODE,
                        UNREADABLE_AGENT_TASK_MESSAGE,
                    ))
                }
                _ => {
                    let rectifier = self
                        .opaque_rectifier
                        .as_mut()
                        .expect("holding opaque rectifier");
                    OpaqueRectifierDecision::Release(rectifier.release())
                }
            }
        } else if terminal.is_some()
            || value.is_none()
            || value.is_some_and(upstream::websocket_event_has_meaningful_content)
            || rectifier.would_overflow(&current_frames)
        {
            let rectifier = self
                .opaque_rectifier
                .as_mut()
                .expect("holding opaque rectifier");
            OpaqueRectifierDecision::Release(rectifier.release())
        } else {
            let rectifier = self
                .opaque_rectifier
                .as_mut()
                .expect("holding opaque rectifier");
            rectifier.held_frames.extend(current_frames);
            OpaqueRectifierDecision::Held
        }
    }

    fn record_upstream_event(
        &mut self,
        bytes: &[u8],
        value: Option<&Value>,
        settings: &ProxyGatewaySettings,
    ) {
        self.received_event = true;
        self.last_event = Instant::now();
        if let Some(event_type) = value
            .and_then(|value| value.get("type"))
            .and_then(Value::as_str)
            .filter(|event_type| !event_type.is_empty())
        {
            self.last_event_type = Some(event_type.to_string());
        }
        self.response.upstream_response_body_bytes = self
            .response
            .upstream_response_body_bytes
            .saturating_add(bytes.len() as u64);
        snapshot_push(
            self.response
                .upstream_response_body
                .get_or_insert_with(Vec::new),
            bytes,
            settings,
        );
    }

    fn record_delivered_event(&mut self, bytes: &[u8], settings: &ProxyGatewaySettings) {
        // WebSocket frames are Responses event JSON delivered directly. Count
        // TTFT from the first frame carrying model output, not from
        // `response.created` (same semantic rule as the HTTP SSE writer).
        if self.response.first_token_ms.is_none() {
            if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
                if super::first_output::value_starts_output(AiProtocol::OpenAiResponses, &value) {
                    let first_token_ms = self.started.elapsed().as_millis() as u64;
                    self.response.first_token_ms = Some(first_token_ms);
                    if let Some(live) = self.response.live_request.as_ref() {
                        live.note_first_token(first_token_ms);
                    }
                }
            }
        }
        self.response.response_body_bytes = self
            .response
            .response_body_bytes
            .saturating_add(bytes.len() as u64);
        snapshot_push(&mut self.response.body, bytes, settings);
    }

    fn record_upstream_error(&mut self, value: &Value) {
        self.metadata.error_status = value
            .get("status")
            .and_then(Value::as_u64)
            .and_then(|status| u16::try_from(status).ok());
        self.failure_kind = self
            .metadata
            .error_status
            .and_then(|status| upstream::classify_status_failure_for_value(status, value))
            .or_else(|| {
                match value
                    .pointer("/error/type")
                    .or_else(|| value.pointer("/response/error/type"))
                    .and_then(Value::as_str)
                {
                    Some("invalid_request_error") => Some(GatewayFailureKind::UpstreamBadRequest),
                    Some("authentication_error") => Some(GatewayFailureKind::Auth),
                    Some("rate_limit_error") => Some(GatewayFailureKind::RateLimit),
                    _ => None,
                }
            });
        self.response.error_category = Some("upstream_error".to_string());
        self.response.note = value
            .pointer("/error/message")
            .or_else(|| value.pointer("/response/error/message"))
            .and_then(Value::as_str)
            .unwrap_or("Upstream response failed")
            .to_string();
    }

    fn memory_bytes(&self) -> usize {
        self.request.body.len()
            + self
                .response
                .upstream_request_body
                .as_ref()
                .map_or(0, Vec::len)
            + self
                .opaque_rectifier
                .as_ref()
                .map_or(0, OpaqueRectifierTurn::memory_bytes)
    }

    fn apply_close_diagnostics(&mut self, diagnostics: &WebSocketCloseDiagnostics) {
        self.metadata.close_initiator = diagnostics.initiator.map(str::to_string);
        self.metadata.close_code = diagnostics.code;
        self.metadata.close_reason = diagnostics.reason.clone();
        self.metadata.last_event_type = self.last_event_type.clone();
        self.metadata.last_event_elapsed_ms =
            Some(upstream::duration_millis(self.last_event.elapsed()));
    }

    fn finish(
        mut self,
        context: &GatewayRuntimeContext,
        outcome: GatewayStreamOutcome,
        category: Option<&str>,
        message: &str,
        terminal: bool,
    ) {
        self.response.stream_outcome = outcome;
        if let Some(category) = category {
            self.response.error_category = Some(category.to_string());
        }
        if !message.is_empty() {
            self.response.note = message.to_string();
        }
        if self.response.note.is_empty() && !outcome.is_success() {
            self.response.note = format!("Upstream response ended with {}", outcome.as_str());
        }
        if self.response.token_usage.envelope_id.is_none() {
            self.response.token_usage.envelope_id = self.metadata.response_id.clone();
        }
        // Codex's local checkpoint compaction runs on this same frame type; the
        // relay carries it as an ordinary turn and only the log has to say so.
        // Never set for a v2 turn, whose resolver already labelled it.
        if self.response.compaction_mode.is_none()
            && upstream::request_is_local_compaction(&self.request)
        {
            self.response.compaction_mode = Some(COMPACTION_MODE_LOCAL.to_string());
        }
        if self.kind == GatewayRequestKind::Request
            && self.response.upstream_model_id.is_some()
            && !self
                .response
                .privacy
                .as_ref()
                .is_some_and(|privacy| privacy.detail().failed)
        {
            let key = ProviderModelHealthKey {
                cli_key: GatewayCliKey::Codex,
                provider_id: self.response.provider_id.clone().unwrap_or_default(),
                upstream_model_id: self.response.upstream_model_id.clone().unwrap_or_default(),
            };
            let changed = match outcome {
                GatewayStreamOutcome::Completed => upstream::record_health_success(context, &key),
                GatewayStreamOutcome::Failed
                    if !matches!(category, Some("request_schema" | "request_body_too_large")) =>
                {
                    upstream::record_health_failure(
                        context,
                        &key,
                        self.failure_kind.unwrap_or_else(|| match category {
                            Some(
                                "stream_idle_timeout"
                                | "stream_first_byte_timeout"
                                | "websocket_peer_timeout",
                            ) => GatewayFailureKind::Timeout,
                            Some("upstream_disconnected") => GatewayFailureKind::Connection,
                            // A model lock is about the connection, not the
                            // model: `finish_all` also reaches turns whose lane
                            // was never hit by the lock's stream id, and those
                            // must not be scored as the locked model's 5xx.
                            Some("websocket_model_locked") => {
                                GatewayFailureKind::UpstreamModelLocked
                            }
                            _ => GatewayFailureKind::Upstream5xx,
                        }),
                    )
                }
                GatewayStreamOutcome::Incomplete if !terminal => upstream::record_health_failure(
                    context,
                    &key,
                    GatewayFailureKind::EmptyResponse,
                ),
                _ => false,
            };
            if changed {
                context.save_health_registry_async();
            }
        }
        self.response.provider_attempts = vec![GatewayProviderAttempt {
            provider_id: self.response.provider_id.clone(),
            provider_name: self.response.provider_name.clone(),
            upstream_model_id: self.response.upstream_model_id.clone(),
            upstream_model_name: self.response.upstream_model_name.clone(),
            status_code: None,
            success: outcome.is_success(),
            error_category: self.response.error_category.clone(),
            error_message: (!outcome.is_success()).then(|| self.response.note.clone()),
            attempt_count: 1,
            total_attempt_count: 1,
            started_at: Some(self.started_at),
            duration_ms: Some(upstream::duration_millis(self.started.elapsed())),
            retry_wait_ms: None,
            sticky_hit: None,
        }];
        // `finish` consumes the turn, so a completed WebSocket turn notifies at
        // most once, matching the HTTP path. Skipped/blocked turns have no
        // privacy detail with masked values and therefore produce nothing.
        context.notify_privacy_masked(&self.response);
        record_gateway_observability_with_transport(
            &self.request,
            &self.response,
            context,
            self.started_at,
            Utc::now(),
            GatewayRequestTransport::Websocket,
            self.kind,
            Some(self.metadata),
        );
    }
}

fn new_websocket_response(
    provider: &UpstreamProvider,
    response_headers: &[(String, String)],
    upstream_url: &str,
    requested_model: Option<String>,
) -> DebugHttpResponse {
    let mut response = empty_response(0, "", "openai-compatible", "");
    response.cli_key = Some(GatewayCliKey::Codex);
    response.provider_id = Some(provider.id.clone());
    response.provider_name = Some(provider.name.clone());
    response.provider_type = provider.meta.provider_type.clone();
    response.cost_multiplier = Some(provider.meta.cost_multiplier.clone());
    response.pricing_model_source = Some(provider.meta.pricing_model_source.clone());
    response.fast_cost_multiplier = provider.meta.fast_cost_multiplier.clone();
    response.ultrafast_cost_multiplier = provider.meta.ultrafast_cost_multiplier.clone();
    response.requested_model = requested_model;
    response.target_protocol = Some(AiProtocol::OpenAiResponses);
    response.source_protocol = Some(AiProtocol::OpenAiResponses);
    response.upstream_url = Some(upstream_url.to_string());
    response.headers = response_headers.to_vec();
    response.is_streaming = true;
    response.attempt_count = 1;
    response.provider_attempt_count = 1;
    response
}

fn is_websocket_connection_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "x-openai-subagent" | "x-openai-memgen-request" | "openai-beta"
    )
}

fn is_websocket_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "upgrade"
            | "host"
            | "content-length"
            | "transfer-encoding"
            | "te"
            | "trailer"
            | "proxy-connection"
            | "keep-alive"
            | "accept"
            | "sec-websocket-key"
            | "sec-websocket-version"
            | "sec-websocket-extensions"
            | "sec-websocket-protocol"
            | "sec-websocket-accept"
    )
}

/// Applies the built-in prompt persona to one inbound `response.create` frame.
///
/// The frame is a bare Responses body, so the protocol is fixed. The rewrite
/// runs before `privacy.begin` sees the body; a disabled engine costs a single
/// atomic load and never parses or copies the frame.
fn apply_websocket_persona_rewrite(
    context: &GatewayRuntimeContext,
    route: &GatewayRoute,
    request: &mut DebugHttpRequest,
    value: &mut Value,
) -> Option<String> {
    let manager = context.plugin_manager.as_ref()?;
    if !manager.personas().is_enabled() {
        return None;
    }
    let target_key = route.persona_target_key(request);
    let is_subagent = upstream::gateway_hook_kind(request) == "subagent";
    let requested_model = value
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let result = manager.personas().apply_gateway_persona_rewrite(
        &target_key,
        is_subagent,
        AiProtocol::OpenAiResponses,
        &requested_model,
        &request.body,
    )?;
    request.body = result.body;
    // Auxiliary turns rebuild their HTTP body from `value`, so the parsed frame
    // must describe the same prompt that will be forwarded over the WebSocket.
    if let Ok(rewritten) = serde_json::from_slice::<Value>(&request.body) {
        *value = rewritten;
    }
    Some(result.persona_name)
}

/// Turn one downstream `response.create` into the one-shot HTTP body the
/// auxiliary channel sends upstream. WebSocket control fields are removed and
/// the request is forced non-streaming; the auxiliary pipeline shapes the JSON
/// before the relay turns it back into WebSocket frames.
fn build_websocket_aux_http_request(
    request: &DebugHttpRequest,
    value: &Value,
    aux_model: &str,
) -> Result<DebugHttpRequest, String> {
    let mut body = value.clone();
    let object = body
        .as_object_mut()
        .ok_or_else(|| "response.create must be a JSON object".to_string())?;
    for key in [
        "type",
        "stream_id",
        "event_id",
        "generate",
        "background",
        "stream_options",
    ] {
        object.remove(key);
    }
    object.insert("stream".to_string(), Value::Bool(false));
    object.insert("model".to_string(), Value::String(aux_model.to_string()));
    let body = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
    let mut headers: Vec<(String, String)> = request
        .headers
        .iter()
        .filter(|(name, _)| {
            // The handshake's subagent markers describe the whole pinned
            // connection, not this frame. Keeping them would let the HTTP
            // pipeline classify a body-declared title turn as an auto-review
            // and skip auxiliary shaping. `openai-beta` advertises the
            // WebSocket protocol version and has no meaning on an HTTP POST.
            !is_websocket_hop_header(name) && !is_websocket_connection_header(name)
        })
        .cloned()
        .collect();
    headers.push(("accept".to_string(), "application/json".to_string()));
    // WebSocket handshakes do not carry a content type. The synthesized
    // request is a JSON POST, so upstreams that validate it must see one.
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("content-type"));
    headers.push(("content-type".to_string(), "application/json".to_string()));
    Ok(DebugHttpRequest {
        id: request.id,
        method: "POST".to_string(),
        path: request.path.clone(),
        headers,
        body,
    })
}

async fn reject_websocket_turn<S: AsyncRead + AsyncWrite + Unpin>(
    downstream: &mut WebSocketStream<S>,
    context: &GatewayRuntimeContext,
    mut turn: PendingTurn,
    error: String,
) -> Result<(), ()> {
    turn.response.upstream_url = None;
    // No upstream request was sent, so a previously resolved auxiliary route
    // must not be reported as applied.
    if let Some(auxiliary) = turn.response.auxiliary.as_mut() {
        auxiliary.route_applied = false;
    }
    if turn.response.aux_task.is_some() {
        turn.response.aux_route_source = Some("none".to_string());
    }
    let mut payload = json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":"invalid_request","message":error}});
    if let Some(stream_id) = &turn.metadata.stream_id {
        payload["stream_id"] = json!(stream_id);
    }
    let bytes = serde_json::to_vec(&payload).map_err(|_| ())?;
    let sent = send_message(downstream, Message::Text(payload.to_string().into())).await;
    if sent.is_ok() {
        turn.record_delivered_event(&bytes, &context.settings_snapshot());
        turn.metadata.error_status = Some(400);
        turn.finish(
            context,
            GatewayStreamOutcome::Failed,
            Some("request_schema"),
            &error,
            true,
        );
        Ok(())
    } else {
        turn.apply_close_diagnostics(&WebSocketCloseDiagnostics::new("client"));
        turn.finish(
            context,
            GatewayStreamOutcome::Canceled,
            Some("client_disconnected"),
            "Could not deliver request validation error to client",
            false,
        );
        Err(())
    }
}

fn websocket_aux_created_frame(turn: &PendingTurn) -> String {
    json!({
        "type": "response.created",
        "response": {
            "id": turn.metadata.response_id,
            "object": "response",
            "created_at": Utc::now().timestamp(),
            "status": "in_progress",
            "model": turn.response.upstream_model_id,
            "output": [],
        },
    })
    .to_string()
}

fn websocket_aux_failure_frame(turn: &PendingTurn, code: &str, message: &str) -> String {
    json!({
        "type": "response.failed",
        "stream_id": turn.metadata.stream_id,
        "response": {
            "id": turn.metadata.response_id,
            "status": "failed",
            "error": {
                "code": code,
                "message": message,
            },
        },
    })
    .to_string()
}

/// A response failure needs the same opening event as the success lifecycle.
/// Real Codex otherwise treats the bare `response.failed` as a disconnected
/// stream and reconnects instead of finishing the turn.
fn websocket_aux_failure_frames(turn: &PendingTurn, code: &str, message: &str) -> Vec<String> {
    vec![
        websocket_aux_created_frame(turn),
        websocket_aux_failure_frame(turn, code, message),
    ]
}

struct PendingTurns {
    lanes: HashMap<String, VecDeque<PendingTurn>>,
    completed: VecDeque<String>,
    protected_completed: std::collections::HashSet<String>,
    max_pending_bytes: usize,
}

impl Default for PendingTurns {
    fn default() -> Self {
        Self::with_max_pending_bytes(MAX_PENDING_BYTES)
    }
}

impl PendingTurns {
    fn with_max_pending_bytes(max_pending_bytes: usize) -> Self {
        Self {
            lanes: HashMap::new(),
            completed: VecDeque::new(),
            protected_completed: std::collections::HashSet::new(),
            max_pending_bytes,
        }
    }
    fn push(&mut self, lane: String, turn: PendingTurn) {
        self.lanes.entry(lane).or_default().push_back(turn);
    }
    fn pop(&mut self, lane: &str) -> Option<PendingTurn> {
        let queue = self.lanes.get_mut(lane)?;
        let turn = queue.pop_front();
        // Queue wait contributes to duration, but not the next turn's first-event timeout.
        if let Some(next) = queue.front_mut() {
            next.last_event = Instant::now();
        }
        if queue.is_empty() {
            self.lanes.remove(lane);
        }
        if let Some(id) = turn
            .as_ref()
            .and_then(|turn| turn.metadata.response_id.clone())
        {
            if turn
                .as_ref()
                .is_some_and(|turn| turn.response.privacy.is_some())
            {
                self.protected_completed.insert(id.clone());
            }
            self.completed.push_back(id);
            if self.completed.len() > 256 {
                if let Some(expired) = self.completed.pop_front() {
                    self.protected_completed.remove(&expired);
                }
            }
        }
        turn
    }
    fn event_lane(&mut self, value: &Value) -> Option<String> {
        let response_id = value
            .pointer("/response/id")
            .or_else(|| value.get("response_id"))
            .and_then(Value::as_str);
        if response_id.is_some_and(|id| self.completed.iter().any(|completed| completed == id)) {
            return None;
        }
        let lane = value
            .get("stream_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                response_id.and_then(|id| {
                    self.lanes.iter().find_map(|(lane, queue)| {
                        (queue.front()?.metadata.response_id.as_deref() == Some(id))
                            .then(|| lane.clone())
                    })
                })
            })
            .unwrap_or_default();
        let turn = self.lanes.get_mut(&lane)?.front_mut()?;
        if let Some(response_id) = response_id {
            // A compaction retry is a second response on the same turn, so the
            // id that follows it is expected to differ from the one just
            // discarded. Adopt it instead of rejecting it as a stray event.
            let awaiting_new_response_id = turn
                .compaction
                .as_mut()
                .is_some_and(|compaction| std::mem::take(&mut compaction.awaiting_new_response_id))
                || turn
                    .opaque_rectifier
                    .as_mut()
                    .is_some_and(|rectifier| {
                        std::mem::take(&mut rectifier.awaiting_new_response_id)
                    });
            if !awaiting_new_response_id
                && turn
                    .metadata
                    .response_id
                    .as_deref()
                    .is_some_and(|current| current != response_id)
            {
                return None;
            }
            turn.metadata.response_id = Some(response_id.to_string());
        }
        Some(lane)
    }
    /// Lane of the single in-flight turn while its opaque-state rectifier is
    /// still holding lifecycle frames. Used to attribute an unscoped upstream
    /// `error` frame to that turn instead of tearing down the connection.
    fn single_pending_holding_opaque_lane(&self) -> Option<String> {
        let mut pending_count = 0_usize;
        let mut holding_lane = None;
        for (lane, queue) in &self.lanes {
            pending_count += queue.len();
            if pending_count > 1 {
                return None;
            }
            if queue.len() == 1
                && queue.front().is_some_and(|turn| {
                    turn.opaque_rectifier
                        .as_ref()
                        .is_some_and(|rectifier| rectifier.holding)
                })
            {
                holding_lane = Some(lane.clone());
            }
        }
        (pending_count == 1).then_some(holding_lane).flatten()
    }
    fn full(&self, additional_bytes: usize) -> bool {
        self.lanes.values().map(VecDeque::len).sum::<usize>() >= MAX_PENDING_REQUESTS
            || self
                .lanes
                .values()
                .flatten()
                .map(PendingTurn::memory_bytes)
                .sum::<usize>()
                .saturating_add(additional_bytes)
                > self.max_pending_bytes
    }
    fn finish_all(
        &mut self,
        context: &GatewayRuntimeContext,
        outcome: GatewayStreamOutcome,
        category: &str,
        message: &str,
        diagnostics: &WebSocketCloseDiagnostics,
    ) {
        for (_, turns) in self.lanes.drain() {
            for mut turn in turns {
                if turn.aux_http_in_flight {
                    // This turn's upstream is a separate HTTP request whose
                    // outcome was never observed. The WebSocket connection's
                    // exit reason must not mark the auxiliary model unhealthy.
                    turn.failure_kind = Some(GatewayFailureKind::ClientCancelled);
                }
                turn.apply_close_diagnostics(diagnostics);
                turn.finish(context, outcome, Some(category), message, false);
            }
        }
    }
}

/// Seals a finished upstream summary into the `compaction` response Codex reads.
///
/// Returns `None` when there is no usable summary — the upstream failed, was
/// truncated, returned nothing, or the capsule could not be sealed. Codex
/// installs the item as the whole conversation history, so none of those may be
/// papered over with placeholder text: the caller forwards the upstream's own
/// terminal instead, which Codex classifies and retries on its own terms.
fn build_websocket_compaction_response(
    compaction: &CompactionStreamSummary,
    model: &str,
    privacy: Option<&PrivacyRequest>,
) -> Option<Value> {
    let mut summary = compaction.finish().ok()?;
    // The capsule is opaque to later response restoration; placeholders in the
    // summary must be restored before sealing. Expanding it on the next turn
    // puts the readable text through normal request redaction again.
    if let Some(privacy) = privacy {
        summary = privacy.restore_text(&summary, false).ok()?.0;
    }
    let item = codex_remote_compaction::build_compaction_item(&summary, model)?;
    Some(
        codex_remote_compaction::build_websocket_compaction_response(
            &item,
            model,
            compaction.usage(),
        ),
    )
}

/// Builds the summarizing retry for a pass-through compaction attempt the
/// upstream did not answer natively, remembering only non-transient refusals.
///
/// The retry replaces the trigger with a plain summarization instruction, so the
/// upstream finally sees an ordinary turn. Returns `None` when the retry cannot
/// be prepared, in which case the caller falls back to the upstream's own frames
/// rather than inventing an answer.
fn compaction_retry_body(
    lane: &Option<String>,
    pending: &mut PendingTurns,
    provider: &UpstreamProvider,
    context: &GatewayRuntimeContext,
) -> Option<Vec<u8>> {
    let (body, remember_refusal) = lane
        .as_ref()
        .and_then(|lane| pending.lanes.get_mut(lane))
        .and_then(|queue| queue.front_mut())
        .and_then(|turn| {
            let model = turn.response.upstream_model_id.clone().unwrap_or_default();
            let prepared = upstream::prepare_websocket_compaction_retry(
                &turn.request,
                provider,
                context,
                &model,
            )
            .ok()?;
            let body = match turn.response.privacy.as_ref() {
                Some(privacy) => privacy.prepare(&prepared.body, &provider.id).ok()?,
                None => prepared.body,
            };
            let compaction = turn.compaction.as_mut()?;
            // Capture the native attempt's verdict before the retry resets it.
            // Empty/ordinary replies are refusals; failed/truncated turns are
            // transient and must not suppress the next native offer.
            let remember_refusal = !matches!(
                compaction.summary.finish(),
                Err(CompactionSummaryError::Failed | CompactionSummaryError::Truncated)
            );
            if !compaction.begin_summarizing_retry() {
                return None;
            }
            turn.last_event_type = None;
            // The retry is a different request: its markers replace the native
            // attempt's (which only offered the trigger and was refused). This
            // only runs once the retry is actually going ahead — replacing them
            // on a `None` return would leave the request detail describing a
            // request that was never sent.
            turn.response.observations = prepared.observations;
            // The log records what was finally asked, matching the HTTP route.
            // Both attempts' frames still accumulate in the response snapshot,
            // which is where the refusal stays visible.
            turn.response.upstream_request_body = Some(body.clone());
            Some((body, remember_refusal))
        })?;
    // Remember the refusal so the next compaction goes straight to the summary.
    // The memory is volatile and keyed by configuration, so a chain that starts
    // supporting v2 is offered the trigger again after a restart or a change.
    if remember_refusal {
        context
            .side_stores
            .remember_native_compaction_rejection(upstream::provider_config_identity(provider));
    }
    Some(body)
}

async fn send_message<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    message: Message,
) -> io::Result<()> {
    let write_timeout = write_timeout_for_message(&message);
    timeout(write_timeout, socket.send(message))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "WebSocket write timed out"))?
        .map_err(io_error)
}

async fn flush_socket<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> io::Result<()> {
    timeout(WRITE_TIMEOUT, socket.flush())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "WebSocket flush timed out"))?
        .map_err(io_error)
}

async fn close_socket<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) {
    let _ = timeout(CLOSE_TIMEOUT, async {
        // SinkExt also flushes the reply queued by an incoming Close. The
        // inherent close(None) sends a new message, which fails in that state.
        if SinkExt::close(socket).await.is_err() {
            return;
        }
        // Sending Close does not finish the handshake. Drain frames already in
        // flight until the peer acknowledges it, without forwarding new work.
        // Dropping TCP earlier can turn our Close into a connection reset.
        while let Some(Ok(_)) = socket.next().await {}
    })
    .await;
}

fn io_error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn snapshot_push(snapshot: &mut Vec<u8>, bytes: &[u8], settings: &ProxyGatewaySettings) {
    if !settings.store_response_body {
        snapshot.clear();
        return;
    }
    let limit =
        (settings.log_max_body_size_kb.saturating_mul(1024) as usize).min(MAX_LOG_SNAPSHOT_BYTES);
    snapshot.truncate(limit);
    if snapshot.len() < limit {
        if !snapshot.is_empty() {
            snapshot.push(b'\n');
        }
        snapshot.extend_from_slice(&bytes[..bytes.len().min(limit.saturating_sub(snapshot.len()))]);
    }
}

fn terminal_outcome(kind: SseTerminalKind) -> GatewayStreamOutcome {
    match kind {
        SseTerminalKind::Success => GatewayStreamOutcome::Completed,
        SseTerminalKind::Failed => GatewayStreamOutcome::Failed,
        SseTerminalKind::Incomplete => GatewayStreamOutcome::Incomplete,
        SseTerminalKind::Canceled => GatewayStreamOutcome::Canceled,
    }
}

/// The retryable code Codex maps to a retry and reconnects on. Reusing the code
/// its own connection-limit recovery uses keeps a model switch to a reconnect
/// instead of a collapsed turn.
const MODEL_LOCK_RETRY_CODE: &str = "websocket_connection_limit_reached";

/// The message a New API-family relay writes for a Responses WebSocket that is
/// locked to another model. It is the only marker: the `code` is the generic
/// `invalid_request` shared with several unrelated rejections, and a real
/// connection-limit error says something else.
const MODEL_LOCK_MESSAGE: &str = "responses websocket connection is locked to model";

fn is_upstream_model_lock_error(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("error")
        && value
            .pointer("/error/message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.contains(MODEL_LOCK_MESSAGE))
}

/// Rewrite the lock rejection so Codex classifies it as retryable, keeping the
/// upstream message (it names the model the connection is stuck on).
fn rewrite_upstream_model_lock_error(text: &str, value: &Value) -> Vec<u8> {
    let mut rewritten = value.clone();
    if let Some(error) = rewritten.get_mut("error").and_then(Value::as_object_mut) {
        error.insert("code".into(), Value::String(MODEL_LOCK_RETRY_CODE.into()));
    }
    serde_json::to_vec(&rewritten).unwrap_or_else(|_| text.as_bytes().to_vec())
}

async fn relay<S: AsyncRead + AsyncWrite + Unpin, U: AsyncRead + AsyncWrite + Unpin>(
    mut downstream: WebSocketStream<S>,
    mut upstream_socket: WebSocketStream<U>,
    handshake: &DebugHttpRequest,
    provider: UpstreamProvider,
    route: GatewayRoute,
    context: &GatewayRuntimeContext,
    connection_id: String,
    upstream_url: String,
    response_headers: Vec<(String, String)>,
    apply_mapping: bool,
    handshake_attempts: Vec<GatewayProviderAttempt>,
    max_pending_bytes: usize,
    client_ip: Option<String>,
    user_agent: Option<String>,
    loopback_peer: bool,
) -> io::Result<()> {
    // The pinned provider decides for the whole connection whether privacy is
    // enforced. `privacy.begin` still runs for a skip provider so `block` rules
    // keep rejecting before anything is sent.
    let provider_skips_privacy = provider.meta.skip_privacy;
    let privacy_enforced = context.privacy.enabled() && !provider_skips_privacy;
    let mut pending = PendingTurns::with_max_pending_bytes(max_pending_bytes);
    let (aux_completion_tx, mut aux_completion_rx) = mpsc::unbounded_channel::<AuxHttpCompletion>();
    let mut shutdown = context.websocket_shutdown.subscribe();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
    heartbeat.tick().await;
    let mut deadline_check = tokio::time::interval(Duration::from_secs(1));
    let connected_at = Instant::now();
    let mut last_data = connected_at;
    let mut last_upstream_frame = connected_at;
    let mut last_downstream_frame = connected_at;
    let mut exit_note_override: Option<String> = None;
    let (outcome, category, note, close_diagnostics) = loop {
        // Keep in-flight generations and their usage intact. Once the connection
        // is idle, close it so the next handshake observes the HTTP fallback gate.
        if pending.lanes.is_empty() && !context.settings_snapshot().codex_websocket_enabled {
            break (
                GatewayStreamOutcome::Canceled,
                "websocket_disabled",
                WEBSOCKET_DISABLED_REASON.to_string(),
                WebSocketCloseDiagnostics::new("gateway"),
            );
        }
        if *shutdown.borrow() {
            break (
                GatewayStreamOutcome::Canceled,
                "gateway_stopped",
                "Gateway stopped or restarted".to_string(),
                WebSocketCloseDiagnostics::new("gateway"),
            );
        }
        tokio::select! {
            _ = shutdown.changed() => break (
                GatewayStreamOutcome::Canceled,
                "gateway_stopped",
                "Gateway stopped or restarted".to_string(),
                WebSocketCloseDiagnostics::new("gateway"),
            ),
            _ = deadline_check.tick() => {
                let settings = context.settings_snapshot();
                let app = settings.effective_app_config(GatewayCliKey::Codex);
                let timed_out = pending
                    .lanes
                    .values()
                    .filter_map(|queue| queue.front())
                    .filter(|turn| !turn.aux_http_in_flight)
                    .find_map(|turn| {
                        let seconds = if turn.received_event {
                            app.streaming_idle_timeout_secs
                        } else {
                            app.streaming_first_byte_timeout_secs
                        }
                        .max(1);
                        (turn.last_event.elapsed() >= Duration::from_secs(seconds))
                            .then_some((turn.received_event, seconds))
                    });
                if let Some((received_event, seconds)) = timed_out {
                    let (category, note) = if received_event {
                        (
                            "stream_idle_timeout",
                            format!(
                                "Responses WebSocket request timed out waiting for next event after {seconds}s"
                            ),
                        )
                    } else {
                        (
                            "stream_first_byte_timeout",
                            format!(
                                "Responses WebSocket request timed out waiting for first event after {seconds}s"
                            ),
                        )
                    };
                    break (
                        GatewayStreamOutcome::Failed,
                        category,
                        note,
                        WebSocketCloseDiagnostics::new("gateway"),
                    );
                }
                if last_upstream_frame.elapsed() >= Duration::from_secs(90) {
                    break (
                        GatewayStreamOutcome::Failed,
                        "websocket_peer_timeout",
                        "Upstream WebSocket stopped responding (no frame for 90s)".to_string(),
                        WebSocketCloseDiagnostics::new("gateway"),
                    );
                }
                if last_downstream_frame.elapsed() >= Duration::from_secs(90) {
                    break (
                        GatewayStreamOutcome::Canceled,
                        "client_disconnected",
                        "Client WebSocket stopped responding".to_string(),
                        WebSocketCloseDiagnostics::new("client"),
                    );
                }
                if last_data.elapsed() >= CONNECTION_IDLE_TIMEOUT
                    || connected_at.elapsed() >= CONNECTION_MAX_LIFETIME
                {
                    break (
                        GatewayStreamOutcome::Canceled,
                        "websocket_connection_expired",
                        "WebSocket connection expired; reconnect to continue".to_string(),
                        WebSocketCloseDiagnostics::new("gateway"),
                    );
                }
            }
            _ = heartbeat.tick() => {
                if send_message(&mut downstream, Message::Ping(Vec::new().into()))
                    .await
                    .is_err()
                {
                    break (
                        GatewayStreamOutcome::Canceled,
                        "client_disconnected",
                        "Client disconnected".to_string(),
                        WebSocketCloseDiagnostics::new("client"),
                    );
                }
                if send_message(&mut upstream_socket, Message::Ping(Vec::new().into()))
                    .await
                    .is_err()
                {
                    break (
                        GatewayStreamOutcome::Failed,
                        "upstream_disconnected",
                        "Upstream disconnected".to_string(),
                        WebSocketCloseDiagnostics::new("upstream"),
                    );
                }
            }
            Some(completion) = aux_completion_rx.recv() => {
                last_data = Instant::now();
                let matches_front = pending
                    .lanes
                    .get(&completion.lane)
                    .and_then(|queue| queue.front())
                    .is_some_and(|turn| turn.request.id == completion.request_id);
                if !matches_front {
                    continue;
                }
                let mut turn = pending
                    .pop(&completion.lane)
                    .expect("the front turn was just checked");
                let upstream::WebSocketAuxHttpOutcome {
                    success,
                    status_code,
                    headers,
                    body,
                    token_usage,
                    upstream_request_body,
                    upstream_response_body,
                    upstream_response_body_bytes,
                    upstream_url,
                    served_service_tier,
                    observations,
                    auxiliary_shaped,
                    error_category,
                    error_message,
                    failure_kind,
                } = completion.outcome;

                let upstream_for_frames = upstream_response_body.clone();
                turn.response.token_usage = token_usage;
                turn.response.upstream_request_body = upstream_request_body;
                turn.response.upstream_response_body = upstream_response_body;
                turn.response.upstream_response_body_bytes = upstream_response_body_bytes;
                if !success && status_code != 0 {
                    // The relay turns a real upstream HTTP failure into a
                    // synthesized `response.failed`; keep the original status
                    // visible in the detail.
                    turn.response.upstream_status_code = Some(status_code);
                }
                if let Some(upstream_url) = upstream_url {
                    turn.response.upstream_url = Some(upstream_url);
                }
                if !headers.is_empty() {
                    turn.response.headers = headers;
                }
                turn.response.served_service_tier = served_service_tier;
                let mut observations = observations;
                observations.merge_persona_rewrite(turn.persona_rewrite.as_deref());
                turn.response.observations = observations;
                if let Some(auxiliary) = turn.response.auxiliary.as_mut() {
                    auxiliary.shaped = auxiliary_shaped;
                }

                let mut final_outcome = GatewayStreamOutcome::Completed;
                let mut failure_code = error_category;
                let mut failure_message = error_message;
                let frames = if success {
                    match build_aux_frames(
                        &body,
                        upstream_for_frames.as_deref().unwrap_or_default(),
                    ) {
                        Ok(frames) => {
                            if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                                turn.metadata.response_id = value
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .or(turn.metadata.response_id);
                            }
                            frames
                        }
                        Err(error) => {
                            final_outcome = GatewayStreamOutcome::Failed;
                            turn.failure_kind = Some(GatewayFailureKind::EmptyResponse);
                            failure_code = Some(error.code().to_string());
                            failure_message = Some(error.message().to_string());
                            websocket_aux_failure_frames(
                                &turn,
                                error.code(),
                                error.message(),
                            )
                        }
                    }
                } else {
                    final_outcome = GatewayStreamOutcome::Failed;
                    turn.failure_kind = failure_kind;
                    let code = failure_code
                        .as_deref()
                        .unwrap_or("aux_task_upstream_error");
                    let message = failure_message
                        .as_deref()
                        .unwrap_or("Auxiliary request failed");
                    websocket_aux_failure_frames(&turn, code, message)
                };

                if final_outcome.is_success() {
                    turn.response.error_category = None;
                    turn.response.note.clear();
                } else {
                    turn.response.error_category = failure_code.clone();
                    turn.response.note = failure_message.clone().unwrap_or_default();
                }

                let settings = context.settings_snapshot();
                let mut sent = Ok(());
                for frame in frames {
                    sent = send_message(
                        &mut downstream,
                        Message::Text(frame.clone().into()),
                    )
                    .await;
                    if sent.is_err() {
                        break;
                    }
                    last_downstream_frame = Instant::now();
                    turn.record_delivered_event(frame.as_bytes(), &settings);
                }
                if sent.is_err() {
                    turn.apply_close_diagnostics(&WebSocketCloseDiagnostics::new("client"));
                    turn.finish(
                        context,
                        GatewayStreamOutcome::Canceled,
                        Some("client_disconnected"),
                        "Could not deliver WebSocket response to client",
                        false,
                    );
                    break (
                        GatewayStreamOutcome::Canceled,
                        "client_disconnected",
                        "Could not deliver WebSocket response to client".to_string(),
                        WebSocketCloseDiagnostics::new("client"),
                    );
                }
                if final_outcome.is_success() {
                    turn.finish(context, final_outcome, None, "", true);
                } else {
                    turn.finish(
                        context,
                        final_outcome,
                        failure_code.as_deref(),
                        failure_message.as_deref().unwrap_or("Auxiliary request failed"),
                        true,
                    );
                }
            }
            message = downstream.next() => {
                // The setting may change while an idle connection awaits a frame.
                if pending.lanes.is_empty() && !context.settings_snapshot().codex_websocket_enabled {
                    break (
                        GatewayStreamOutcome::Canceled,
                        "websocket_disabled",
                        WEBSOCKET_DISABLED_REASON.to_string(),
                        WebSocketCloseDiagnostics::new("gateway"),
                    );
                }
                last_downstream_frame = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        last_data = Instant::now();
                        let value = serde_json::from_str::<Value>(&text).ok();
                        let event_type = value
                            .as_ref()
                            .and_then(|value| value.get("type"))
                            .and_then(Value::as_str);
                        // A route-key auxiliary turn has no upstream WebSocket
                        // request to cancel: end it locally and drop the late
                        // HTTP result instead of forwarding a cancel the pinned
                        // socket never issued.
                        if event_type == Some("response.cancel") {
                            let cancel_lane = value
                                .as_ref()
                                .and_then(|value| value.get("stream_id"))
                                .and_then(Value::as_str);
                            if let Some(lane) = cancel_lane {
                                let is_aux_http = pending
                                    .lanes
                                    .get(lane)
                                    .and_then(|queue| queue.front())
                                    .is_some_and(|turn| turn.aux_http_in_flight);
                                if is_aux_http {
                                    if let Some(turn) = pending.pop(lane) {
                                        turn.finish(
                                            context,
                                            GatewayStreamOutcome::Canceled,
                                            Some("client_cancelled"),
                                            "Client cancelled the auxiliary request",
                                            true,
                                        );
                                    }
                                    continue;
                                }
                            }
                        }
                        if event_type != Some("response.create") {
                            if privacy_enforced && !value.as_ref().is_some_and(|value| {
                                event_type == Some("response.cancel") && value.as_object().is_some_and(|object| object.keys().all(|key| matches!(key.as_str(), "type" | "response_id" | "stream_id" | "event_id")))
                            }) {
                                let payload = json!({"type":"error","status":400,"error":{"type":"invalid_request_error","code":"privacy_unsupported_event","message":"Privacy protection supports response.create and response.cancel events"}});
                                if send_message(&mut downstream, Message::Text(payload.to_string().into())).await.is_err() {
                                    break (
                                        GatewayStreamOutcome::Canceled,
                                        "client_disconnected",
                                        "Client disconnected".to_string(),
                                        WebSocketCloseDiagnostics::new("client"),
                                    );
                                }
                                continue;
                            }
                            // Preserve forward-compatible control events; they are not new model requests.
                            if send_message(&mut upstream_socket, Message::Text(text))
                                .await
                                .is_err()
                            {
                                break (
                                    GatewayStreamOutcome::Failed,
                                    "upstream_disconnected",
                                    "Could not send WebSocket control event".to_string(),
                                    WebSocketCloseDiagnostics::new("upstream"),
                                );
                            }
                            continue;
                        }
                        let value = value.expect("response.create was parsed");
                        let started_at = Utc::now();
                        let started = Instant::now();
                        let warmup = value.get("generate").and_then(Value::as_bool) == Some(false);
                        if !warmup {
                            context.record_request_arrival(GatewayCliKey::Codex);
                        }
                        let mut request = DebugHttpRequest {
                            id: NEXT_REQUEST_ID.fetch_add(1, Ordering::SeqCst),
                            method: "WS".to_string(),
                            path: handshake.path.clone(),
                            headers: handshake.headers.clone(),
                            body: text.as_bytes().to_vec(),
                        };
                        let mut value = value;
                        let persona_rewrite = apply_websocket_persona_rewrite(
                            context,
                            &route,
                            &mut request,
                            &mut value,
                        );
                        let connection_scope = format!("{}:{}", connection_id, value.get("stream_id").and_then(Value::as_str).unwrap_or_default());
                        let privacy_active = context.privacy.enabled();
                        let privacy = context
                            .privacy
                            .begin("codex", &request.headers, &request.body, Some(&connection_scope))
                            .map(|privacy| if provider_skips_privacy { None } else { privacy });
                        // Resolved once and carried by the turn: the relay
                        // decides how the reply is served from this value, and
                        // the request half must not disagree with it.
                        let remote_compaction = RemoteCompactionCompat::resolve_websocket(
                            Some(&provider),
                            context
                                .settings_snapshot()
                                .codex_compaction_native_passthrough_enabled
                                && upstream::should_attempt_native_remote_compaction(
                                    context,
                                    &provider,
                                ),
                            &value,
                        );
                        let requested_model = value
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        let aux_task = (!warmup)
                            .then(|| classify_codex_aux_parts(&[], &request.body))
                            .flatten();
                        let aux_routable = aux_task.as_ref().is_some_and(|task| {
                            task.route_key().is_some()
                                && requested_model
                                    .as_deref()
                                    .is_some_and(|model| !model.trim().is_empty())
                        });
                        let aux_http_turn =
                            aux_routable && !remote_compaction.is_compaction_turn();
                        let stream_id = value
                            .get("stream_id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        // Auxiliary HTTP requests run concurrently, so their
                        // completions can arrive out of order. Real Codex omits
                        // `stream_id`; sharing the empty lane would make the
                        // first completion for a later request look stale and
                        // drop it, leaving that turn pending forever. Give each
                        // lane-less auxiliary turn its own internal queue.
                        let lane = match (&stream_id, aux_http_turn) {
                            (Some(stream_id), _) => stream_id.clone(),
                            (None, true) => format!("aux-http-{}", request.id),
                            (None, false) => String::new(),
                        };
                        let metadata = GatewayWebSocketMetadata {
                            connection_id: connection_id.clone(),
                            stream_id,
                            previous_response_id: value
                                .get("previous_response_id")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            event_type: Some("response.create".to_string()),
                            handshake_status: 101,
                            upstream_handshake_status: Some(101),
                            handshake_attempts: handshake_attempts.clone(),
                            ..Default::default()
                        };
                        let mut response = new_websocket_response(
                            &provider,
                            &response_headers,
                            &upstream_url,
                            requested_model.clone(),
                        );
                        response.client_ip = client_ip.clone();
                        response.user_agent = user_agent.clone();
                        if loopback_peer {
                            response.auth_outcome = Some("loopback_open".to_string());
                        }
                        // Every business `response.create` turn gets its own
                        // live row (warmup/handshake traffic does not). The id
                        // feeds observability's usage-id fallback, so the live
                        // and persisted rows share one `trace_id`.
                        if !warmup {
                            response.live_request =
                                Some(context.live_requests.begin(LiveRequestInit {
                                    trace_id: format!(
                                        "gw-{}",
                                        crate::coding::db_id::db_new_id()
                                    ),
                                    cli_key: Some(GatewayUsageTool::Codex),
                                    app_type: GatewayCliKey::Codex.as_str().to_string(),
                                    route_name: response.route_name.clone(),
                                    method: "WS".to_string(),
                                    path: crate::coding::proxy_gateway::request_log::redact_request_path(
                                        &request.path,
                                    ),
                                    requested_model: requested_model.clone(),
                                    reasoning_effort: None,
                                    service_tier: None,
                                    request_kind: GatewayRequestKind::Request,
                                    transport: GatewayRequestTransport::Websocket,
                                    phase: GatewayLiveRequestPhase::Waiting,
                                    is_streaming: true,
                                    client_ip: client_ip.clone(),
                                    user_agent: user_agent.clone(),
                                }));
                            if let Some(live) = response.live_request.as_ref() {
                                live.note_auth_outcome(
                                    response.auth_outcome.as_deref(),
                                    response.api_key_name.as_deref(),
                                );
                            }
                        }
                        // A block rejection never reached the provider, so it
                        // must not be reported as an intentional skip.
                        if provider_skips_privacy && privacy_active && privacy.is_ok() {
                            response.privacy_skip =
                                Some(PrivacySkip::Provider(provider.id.clone()));
                        }
                        response.privacy = privacy
                            .as_ref()
                            .ok()
                            .and_then(|privacy| privacy.clone());
                        if let Some(privacy) = &response.privacy {
                            privacy.set_usage_provider(response.provider_type.clone());
                        }

                        // Route-key auxiliary turns leave through the HTTP
                        // auxiliary channel. Sharing the pinned WebSocket would
                        // switch its model, which New API-family relays reject
                        // and which would force every title/prediction call to
                        // reconnect the whole connection.
                        if aux_http_turn {
                            let task = aux_task
                                .as_ref()
                                .expect("aux_http_turn requires a task");
                            let resolution = upstream::resolve_codex_aux_model(
                                requested_model.as_deref().unwrap_or(""),
                                &provider,
                                task,
                                true,
                            );
                            let (aux_resolution, aux_error) = match resolution {
                                Ok(resolution) => (resolution, None),
                                Err(error) => (None, Some(error)),
                            };
                            response.aux_task = Some(task.kind());
                            response.aux_route_source = Some(
                                aux_resolution
                                    .as_ref()
                                    .map(|resolution| resolution.source)
                                    .unwrap_or("none")
                                    .to_string(),
                            );
                            response.auxiliary = Some(match &aux_error {
                                Some(error) => upstream::aux_error_metadata(
                                    task,
                                    &provider,
                                    error.clone(),
                                ),
                                None => upstream::aux_metadata(task, &provider, false),
                            });
                            let setup_error = match &privacy {
                                Err(error) => Some(error.clone()),
                                Ok(_) => aux_error.clone(),
                            };
                            let mut turn = PendingTurn {
                                request,
                                response,
                                metadata,
                                kind: GatewayRequestKind::Request,
                                started_at,
                                started,
                                last_event: started,
                                received_event: false,
                                last_event_type: None,
                                failure_kind: None,
                                restore_map: HashMap::new(),
                                privacy_restorer: None,
                                compaction: None,
                                opaque_rectifier: None,
                                aux_http_in_flight: true,
                                persona_rewrite,
                            };
                            // Failures have no upstream response body to take an
                            // id from. Give the turn one now so the synthetic
                            // `response.created` / `response.failed` pair is
                            // attributable by real Codex.
                            turn.metadata.response_id =
                                Some(format!("resp_aux_ws_{}", turn.request.id));
                            if let Some(error) = setup_error {
                                if reject_websocket_turn(
                                    &mut downstream,
                                    context,
                                    turn,
                                    error,
                                )
                                .await
                                .is_err()
                                {
                                    break (
                                        GatewayStreamOutcome::Canceled,
                                        "client_disconnected",
                                        "Client disconnected".to_string(),
                                        WebSocketCloseDiagnostics::new("client"),
                                    );
                                }
                                continue;
                            }
                            let aux_model = aux_resolution
                                .as_ref()
                                .expect("resolution is present when setup succeeded")
                                .model
                                .clone();
                            turn.response.upstream_model_id = Some(aux_model.clone());
                            if let Some(live) = turn.response.live_request.as_ref() {
                                live.note_attempt_start(&provider.id, &provider.name, &aux_model, None, 1);
                            }
                            let http_request = match build_websocket_aux_http_request(
                                &turn.request,
                                &value,
                                &aux_model,
                            ) {
                                Ok(request) => request,
                                Err(error) => {
                                    if reject_websocket_turn(
                                        &mut downstream,
                                        context,
                                        turn,
                                        error,
                                    )
                                    .await
                                    .is_err()
                                    {
                                        break (
                                            GatewayStreamOutcome::Canceled,
                                            "client_disconnected",
                                            "Client disconnected".to_string(),
                                            WebSocketCloseDiagnostics::new("client"),
                                        );
                                    }
                                    continue;
                                }
                            };
                            if pending.full(
                                turn.request
                                    .body
                                    .len()
                                    .saturating_add(http_request.body.len()),
                            ) {
                                if reject_websocket_turn(
                                    &mut downstream,
                                    context,
                                    turn,
                                    "Too many pending WebSocket requests".to_string(),
                                )
                                .await
                                .is_err()
                                {
                                    break (
                                        GatewayStreamOutcome::Canceled,
                                        "client_disconnected",
                                        "Client disconnected".to_string(),
                                        WebSocketCloseDiagnostics::new("client"),
                                    );
                                }
                                continue;
                            }
                            let request_id = http_request.id;
                            let task_context = (*context).clone();
                            let task_provider = provider.clone();
                            let task_route = route.clone();
                            let task_requested_model =
                                requested_model.clone().unwrap_or_default();
                            let task_privacy = privacy.ok().flatten();
                            let completion_tx = aux_completion_tx.clone();
                            pending.push(lane.clone(), turn);
                            tokio::spawn(async move {
                                let outcome = upstream::run_websocket_aux_http(
                                    &task_context,
                                    &task_provider,
                                    &task_route,
                                    &http_request,
                                    &task_requested_model,
                                    &aux_model,
                                    task_privacy.as_ref(),
                                )
                                .await;
                                let _ = completion_tx.send(AuxHttpCompletion {
                                    request_id,
                                    lane,
                                    outcome,
                                });
                            });
                            continue;
                        }

                        let compaction = if remote_compaction.is_passthrough() {
                            Some(CompactionTurn::pass_through())
                        } else if remote_compaction.is_summarize() {
                            Some(CompactionTurn::summarize())
                        } else {
                            None
                        };
                        // Only an ordinary turn whose prepared request replays
                        // opaque state needs lifecycle-frame buffering.
                        let keep_plain_body = !warmup
                            && compaction.is_none()
                            && context
                                .settings_snapshot()
                                .responses_encrypted_content_rectifier_enabled;
                        let privacy_restorer = response
                            .privacy
                            .clone()
                            .map(crate::coding::proxy_gateway::privacy::stream::EventRestorer::new);
                        let prepared = privacy.as_ref().map_err(Clone::clone).and_then(|privacy| {
                            upstream::prepare_websocket_request(&request, &provider, context, apply_mapping, remote_compaction)
                                .and_then(|prepared| {
                                    let plain_body = prepared.body;
                                    let (body, sent_plain_body) = match privacy {
                                        Some(privacy) => {
                                            let body = privacy
                                                .prepare(&plain_body, &provider.id)
                                                .inspect_err(|_| privacy.fail())?;
                                            (body, keep_plain_body.then_some(plain_body))
                                        }
                                        None => {
                                            let sent_plain_body =
                                                keep_plain_body.then(|| plain_body.clone());
                                            (plain_body, sent_plain_body)
                                        }
                                    };
                                    Ok((
                                        body,
                                        sent_plain_body,
                                        prepared.upstream_model,
                                        prepared.xai_namespace_restore_map,
                                        prepared.observations,
                                    ))
                                })
                        });
                        let mut turn = PendingTurn {
                            request,
                            response,
                            metadata,
                            kind: if warmup {
                                GatewayRequestKind::WebsocketWarmup
                            } else {
                                GatewayRequestKind::Request
                            },
                            started_at,
                            started,
                            last_event: started,
                            received_event: false,
                            last_event_type: None,
                            failure_kind: None,
                            restore_map: HashMap::new(),
                            privacy_restorer,
                            compaction,
                            opaque_rectifier: None,
                            aux_http_in_flight: false,
                            persona_rewrite,
                        };
                        let prepared = prepared.and_then(
                            |(body, sent_plain_body, model, map, observations)| {
                                let additional_bytes = turn
                                    .request
                                    .body
                                    .len()
                                    .saturating_add(body.len())
                                    .saturating_add(
                                        sent_plain_body.as_ref().map_or(0, Vec::len),
                                    );
                                if pending.full(additional_bytes) {
                                    return Err("Too many pending WebSocket requests".to_string());
                                }
                                Ok((body, sent_plain_body, model, map, observations))
                            },
                        );
                        match prepared {
                            Ok((body, sent_plain_body, model, map, observations)) => {
                                if let Some(plain_body) = sent_plain_body {
                                    if body_carries_opaque_state(&plain_body) {
                                        turn.opaque_rectifier =
                                            Some(OpaqueRectifierTurn::new(plain_body));
                                    }
                                }
                                if let Some(live) = turn.response.live_request.as_ref() {
                                    live.note_attempt_start(&provider.id, &provider.name, &model, None, 1);
                                }
                                turn.response.upstream_model_id = Some(model);
                                turn.response.upstream_request_body = Some(body.clone());
                                turn.restore_map = map;
                                // Request-side markers (what was declared and
                                // what survived the rewrite) travel with the turn
                                // so its JSONL detail can report them.
                                let mut observations = observations;
                                observations.merge_persona_rewrite(turn.persona_rewrite.as_deref());
                                turn.response.observations = observations;
                                if send_message(
                                    &mut upstream_socket,
                                    Message::Text(String::from_utf8(body).map_err(io_error)?.into()),
                                )
                                .await
                                .is_err()
                                {
                                    let close_diagnostics =
                                        WebSocketCloseDiagnostics::new("upstream");
                                    turn.apply_close_diagnostics(&close_diagnostics);
                                    turn.finish(
                                        context,
                                        GatewayStreamOutcome::Failed,
                                        Some("upstream_disconnected"),
                                        "Could not send response.create",
                                        false,
                                    );
                                    break (
                                        GatewayStreamOutcome::Failed,
                                        "upstream_disconnected",
                                        "Upstream disconnected".to_string(),
                                        close_diagnostics,
                                    );
                                }
                                pending.push(lane, turn);
                            }
                            Err(error) => {
                                if reject_websocket_turn(&mut downstream, context, turn, error)
                                    .await
                                    .is_err()
                                {
                                    break (
                                        GatewayStreamOutcome::Canceled,
                                        "client_disconnected",
                                        "Client disconnected".to_string(),
                                        WebSocketCloseDiagnostics::new("client"),
                                    );
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        if flush_socket(&mut downstream).await.is_err() {
                            break (
                                GatewayStreamOutcome::Canceled,
                                "client_disconnected",
                                "Client disconnected".to_string(),
                                WebSocketCloseDiagnostics::new("client"),
                            );
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        let close_diagnostics =
                            WebSocketCloseDiagnostics::from_close_frame("client", frame.as_ref());
                        let _ = send_message(&mut upstream_socket, Message::Close(frame)).await;
                        let note = match (
                            close_diagnostics.code,
                            close_diagnostics.reason.as_deref(),
                        ) {
                            (Some(code), Some(reason)) => format!(
                                "Client closed the WebSocket (code={code}, reason=\"{reason}\")"
                            ),
                            (Some(code), None) => {
                                format!("Client closed the WebSocket (code={code})")
                            }
                            (None, _) => "Client closed the WebSocket".to_string(),
                        };
                        break (
                            GatewayStreamOutcome::Canceled,
                            "client_disconnected",
                            note,
                            close_diagnostics,
                        );
                    }
                    Some(Ok(other)) => {
                        if privacy_enforced {
                            break (
                                GatewayStreamOutcome::Canceled,
                                "privacy_unsupported_event",
                                "Binary data is unsupported while privacy protection is enabled"
                                    .to_string(),
                                WebSocketCloseDiagnostics::new("gateway"),
                            );
                        }
                        if send_message(&mut upstream_socket, other).await.is_err() {
                            break (
                                GatewayStreamOutcome::Failed,
                                "upstream_disconnected",
                                "Upstream disconnected".to_string(),
                                WebSocketCloseDiagnostics::new("upstream"),
                            );
                        }
                    }
                    Some(Err(WsError::Capacity(CapacityError::MessageTooLong {
                        size,
                        max_size: max,
                    }))) => {
                        let limit_mib = max / (1024 * 1024);
                        let limit_display = if max % (1024 * 1024) == 0 && limit_mib > 0 {
                            format!("{limit_mib} MiB ({max} bytes)")
                        } else {
                            format!("{max} bytes")
                        };
                        let detail_message = format!(
                            "Gateway WebSocket message exceeds the maximum allowed size ({size} bytes exceeds {limit_display})"
                        );
                        log::warn!(
                            "[proxy-gateway] websocket_message_too_large connection_id={} size={} max={}",
                            connection_id,
                            size,
                            max
                        );
                        let error_payload = json!({
                            "type": "error",
                            "status": 413,
                            "error": {
                                "type": "invalid_request_error",
                                "code": "request_body_too_large",
                                "message": detail_message,
                                "size_bytes": size,
                                "max_bytes": max,
                            }
                        });
                        let _ = send_message(
                            &mut downstream,
                            Message::Text(error_payload.to_string().into()),
                        )
                        .await;
                        let _ = send_message(
                            &mut downstream,
                            Message::Close(Some(CloseFrame {
                                code: CloseCode::Size,
                                reason: "Message exceeds maximum allowed size".into(),
                            })),
                        )
                        .await;
                        if pending.lanes.is_empty() {
                            let now = Utc::now();
                            let oversized_request = DebugHttpRequest {
                                id: NEXT_REQUEST_ID.fetch_add(1, Ordering::SeqCst),
                                method: "WS".to_string(),
                                path: handshake.path.clone(),
                                headers: handshake.headers.clone(),
                                body: Vec::new(),
                            };
                            let mut oversized_response = new_websocket_response(
                                &provider,
                                &response_headers,
                                &upstream_url,
                                None,
                            );
                            oversized_response.client_ip = client_ip.clone();
                            oversized_response.user_agent = user_agent.clone();
                            if loopback_peer {
                                oversized_response.auth_outcome =
                                    Some("loopback_open".to_string());
                            }
                            oversized_response.stream_outcome = GatewayStreamOutcome::Failed;
                            oversized_response.error_category =
                                Some("request_body_too_large".to_string());
                            oversized_response.note = detail_message.clone();
                            record_gateway_observability_with_transport(
                                &oversized_request,
                                &oversized_response,
                                context,
                                now,
                                now,
                                GatewayRequestTransport::Websocket,
                                GatewayRequestKind::Request,
                                Some(GatewayWebSocketMetadata {
                                    connection_id: connection_id.clone(),
                                    handshake_status: 101,
                                    upstream_handshake_status: Some(101),
                                    handshake_attempts: handshake_attempts.clone(),
                                    error_status: Some(413),
                                    close_initiator: Some("gateway".to_string()),
                                    ..Default::default()
                                }),
                            );
                        }
                        exit_note_override = Some(detail_message);
                        break (
                            GatewayStreamOutcome::Failed,
                            "request_body_too_large",
                            "Gateway WebSocket message exceeds the maximum allowed size"
                                .to_string(),
                            WebSocketCloseDiagnostics::new("gateway"),
                        );
                    }
                    Some(Err(error)) => {
                        log::debug!(
                            "[proxy-gateway] websocket_downstream_read_error connection_id={} error={}",
                            connection_id,
                            error
                        );
                        break (
                            GatewayStreamOutcome::Canceled,
                            "client_disconnected",
                            "Client disconnected before the response finished".to_string(),
                            WebSocketCloseDiagnostics::new("client"),
                        )
                    }
                    None => {
                        break (
                            GatewayStreamOutcome::Canceled,
                            "client_disconnected",
                            "Client disconnected before the response finished".to_string(),
                            WebSocketCloseDiagnostics::new("client"),
                        )
                    }
                }
            }
            message = upstream_socket.next() => {
                last_upstream_frame = Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => {
                        last_data = Instant::now();
                        let value = serde_json::from_str::<Value>(&text).ok();
                        let mut lane = value.as_ref().and_then(|value| pending.event_lane(value));
                        // The relay pins a Responses WebSocket to the model of its
                        // first successful turn and rejects a later model switch
                        // with a 400. Codex reuses one socket for a whole session,
                        // so the rejection must become a retry plus a fresh
                        // connection rather than a dead turn; see the rewrite below.
                        let model_locked = value
                            .as_ref()
                            .is_some_and(is_upstream_model_lock_error);
                        // Late duplicate terminals must not consume or leak into another protected turn.
                        if value.as_ref().and_then(|value| value.pointer("/response/id").or_else(|| value.get("response_id"))).and_then(Value::as_str)
                            .is_some_and(|id| pending.completed.iter().any(|completed| completed == id)
                                && (privacy_enforced || pending.protected_completed.contains(id))) {
                            continue;
                        }
                        // Determine scope before popping a default-lane terminal.
                        let mut connection_error = lane.is_none()
                            && value.as_ref().is_some_and(|value| {
                                value.get("type").and_then(Value::as_str) == Some("error")
                                    && value.get("stream_id").is_none()
                                    && value.get("response_id").is_none()
                            });
                        // An unscoped error frame while one opaque-state turn is
                        // holding lifecycle frames is that turn's rejection, not a
                        // connection failure: attribute it to the turn so the
                        // rectifier can retry or return RECT-023 without tearing
                        // down the socket.
                        if connection_error {
                            if let (Some(value), Some(only_lane)) = (
                                value.as_ref(),
                                pending.single_pending_holding_opaque_lane(),
                            ) {
                                let is_rejection =
                                    detect_opaque_state_rejection(value).is_some_and(
                                        |rejection| {
                                            pending
                                                .lanes
                                                .get(&only_lane)
                                                .and_then(|queue| queue.front())
                                                .and_then(|turn| turn.opaque_rectifier.as_ref())
                                                .is_some_and(|rectifier| {
                                                    opaque_state_retry_allows_request(
                                                        &rejection,
                                                        Some(&rectifier.sent_plain_body),
                                                    )
                                                })
                                        },
                                    );
                                if is_rejection {
                                    lane = Some(only_lane);
                                    connection_error = false;
                                }
                            }
                        }
                        let mut terminal = classify_sse_event_fields(None, &text);
                        let settings = context.settings_snapshot();
                        let mut outgoing = match &value {
                            Some(value) if model_locked => {
                                rewrite_upstream_model_lock_error(&text, value)
                            }
                            _ => text.as_bytes().to_vec(),
                        };
                        let mut restored_messages = None;
                        let mut opaque_decision = OpaqueRectifierDecision::Inactive;
                        if let Some(turn) = lane
                            .as_ref()
                            .and_then(|lane| pending.lanes.get_mut(lane))
                            .and_then(|queue| queue.front_mut())
                        {
                            turn.record_upstream_event(text.as_bytes(), value.as_ref(), &settings);
                            // Native-tool markers are read from the upstream's own
                            // frames, before any namespace restore or privacy
                            // rewrite, so the detail says what the upstream ran.
                            if let Some(value) = &value {
                                turn.response
                                    .observations
                                    .observe_used(AiProtocol::OpenAiResponses, value);
                            }
                            turn.response.token_usage.merge_non_anthropic_snapshot(
                                from_response_body(GatewayCliKey::Codex, text.as_bytes()),
                            );
                            // Last-wins: the terminal snapshot is the upstream's
                            // final word on the served tier.
                            if let Some(tier) = served_service_tier(text.as_bytes()) {
                                turn.response.served_service_tier = Some(tier.to_string());
                            }
                            if terminal != Some(SseTerminalKind::Failed) {
                                outgoing =
                                    upstream::restore_xai_namespace_json_body(&outgoing, &turn.restore_map);
                            }
                            if terminal == Some(SseTerminalKind::Failed) {
                                if let Some(value) = &value {
                                    turn.record_upstream_error(value);
                                    if model_locked {
                                        // The refusal is about the connection, not
                                        // the model: keep it off the health score and
                                        // name it for what it is in the log.
                                        turn.failure_kind =
                                            Some(GatewayFailureKind::UpstreamModelLocked);
                                        turn.response.error_category =
                                            Some("websocket_model_locked".to_string());
                                    }
                                }
                            }
                            let mut privacy_restore_failed = false;
                            if let Some(restorer) = &mut turn.privacy_restorer {
                                restored_messages = Some(match restorer.push_json(&outgoing) {
                                    Ok(messages) => messages,
                                    Err(error) => {
                                        privacy_restore_failed = true;
                                        turn.failure_kind = Some(GatewayFailureKind::RequestSchema);
                                        turn.response.error_category = Some("privacy_restore_failed".into());
                                        turn.response.note = error.clone();
                                        vec![json!({"type":"response.failed","stream_id":turn.metadata.stream_id,"response":{"id":turn.metadata.response_id,"status":"failed","error":{"code":"privacy_restore_failed","message":error}}}).to_string().into_bytes()]
                                    }
                                });
                            }
                            if turn
                                .opaque_rectifier
                                .as_ref()
                                .is_some_and(|rectifier| rectifier.holding)
                            {
                                if privacy_restore_failed {
                                    let rectifier = turn
                                        .opaque_rectifier
                                        .as_mut()
                                        .expect("holding opaque rectifier");
                                    opaque_decision =
                                        OpaqueRectifierDecision::Release(rectifier.release());
                                } else {
                                    let current_frames = match &restored_messages {
                                        Some(restored) => restored.clone(),
                                        None => vec![outgoing.clone()],
                                    };
                                    opaque_decision = turn.apply_opaque_rectifier_frame(
                                        &provider,
                                        context,
                                        value.as_ref(),
                                        terminal,
                                        model_locked,
                                        current_frames,
                                    );
                                    if matches!(
                                        opaque_decision,
                                        OpaqueRectifierDecision::Retry(_)
                                            | OpaqueRectifierDecision::LocalError(_)
                                    ) {
                                        restored_messages = None;
                                    }
                                }
                            }
                            if let Some(compaction) = &mut turn.compaction {
                                if let Some(value) = &value {
                                    compaction.summary.push(value);
                                }
                                if !compaction.summarizing {
                                    // A pass-through attempt's frames are held
                                    // back: a native reply has to be replayed
                                    // byte for byte, and anything else has to be
                                    // discarded before the summarizing retry.
                                    // Exactly what would have been forwarded is
                                    // what gets kept, so a privacy-restored turn
                                    // replays what the client would have seen.
                                    match &restored_messages {
                                        Some(restored) => {
                                            compaction.attempt_frames.extend(restored.iter().cloned())
                                        }
                                        None => compaction.attempt_frames.push(outgoing.clone()),
                                    }
                                }
                            }
                        }
                        let mut held_frames_to_release = Vec::new();
                        match opaque_decision {
                            OpaqueRectifierDecision::Inactive => {}
                            OpaqueRectifierDecision::Held => continue,
                            OpaqueRectifierDecision::Retry(body) => {
                                if send_message(
                                    &mut upstream_socket,
                                    Message::Text(
                                        String::from_utf8(body).map_err(io_error)?.into(),
                                    ),
                                )
                                .await
                                .is_err()
                                {
                                    break (
                                        GatewayStreamOutcome::Failed,
                                        "upstream_disconnected",
                                        "Could not send the opaque-state retry".to_string(),
                                        WebSocketCloseDiagnostics::new("upstream"),
                                    );
                                }
                                continue;
                            }
                            OpaqueRectifierDecision::LocalError(frame) => {
                                let frame_bytes = frame.as_bytes().to_vec();
                                if send_message(
                                    &mut downstream,
                                    Message::Text(frame.into()),
                                )
                                .await
                                .is_err()
                                {
                                    if let Some(lane) = &lane {
                                        if let Some(mut turn) = pending.pop(lane) {
                                            turn.apply_close_diagnostics(
                                                &WebSocketCloseDiagnostics::new("client"),
                                            );
                                            turn.finish(
                                                context,
                                                GatewayStreamOutcome::Canceled,
                                                Some("client_disconnected"),
                                                "Could not deliver WebSocket response to client",
                                                false,
                                            );
                                        }
                                    }
                                    break (
                                        GatewayStreamOutcome::Canceled,
                                        "client_disconnected",
                                        "Could not deliver WebSocket response to client"
                                            .to_string(),
                                        WebSocketCloseDiagnostics::new("client"),
                                    );
                                }
                                last_downstream_frame = Instant::now();
                                if let Some(lane) = &lane {
                                    if let Some(mut turn) = pending.pop(lane) {
                                        turn.record_delivered_event(&frame_bytes, &settings);
                                        turn.metadata.error_status = Some(400);
                                        turn.finish(
                                            context,
                                            GatewayStreamOutcome::Failed,
                                            Some("request_schema"),
                                            "",
                                            true,
                                        );
                                    }
                                }
                                continue;
                            }
                            OpaqueRectifierDecision::Release(held) => {
                                held_frames_to_release = held;
                            }
                        }
                        if connection_error {
                            for turn in pending.lanes.values_mut().flatten() {
                                turn.record_upstream_event(text.as_bytes(), value.as_ref(), &settings);
                                if let Some(value) = &value {
                                    turn.record_upstream_error(value);
                                }
                            }
                        }
                        let privacy_unscoped = lane.is_none() && (privacy_enforced
                            || pending.lanes.values().flatten().any(|turn| turn.privacy_restorer.is_some()));
                        if privacy_unscoped {
                            outgoing = json!({"type":"error","status":502,"error":{"code":"privacy_unscoped_event","message":"Could not associate an upstream event with its privacy mapping"}}).to_string().into_bytes();
                            for turn in pending.lanes.values_mut().flatten() {
                                if let Some(privacy) = &turn.response.privacy { privacy.fail(); }
                            }
                        }
                        // A compaction turn's upstream frames are consumed rather
                        // than forwarded. Two reasons: Codex needs exactly one
                        // `compaction` item, which cannot be built until the
                        // summary is complete; and streaming the raw deltas would
                        // put the summary on the wire in the clear, defeating the
                        // envelope this path exists to produce.
                        //
                        // A pass-through attempt is decided here, once its
                        // terminal has arrived: an upstream that streamed its own
                        // `compaction` item has it replayed verbatim, and one that
                        // answered an ordinary message is refused and asked again
                        // as a plain summary on the same socket.
                        //
                        // Two cases fall back to the upstream's own frames:
                        // a summary that is not finished yet (nothing to emit),
                        // and one that failed, was truncated, or came back empty.
                        // The latter must not be papered over — Codex installs the
                        // item as the whole conversation history, and it classifies
                        // `response.failed` by error code to retry the retryable
                        // ones.
                        enum CompactionOutcome {
                            Consumed,
                            Synthesized(Vec<String>),
                            ReplayNative(Vec<Vec<u8>>),
                            Retry(Vec<u8>),
                            Forwarded,
                        }
                        let compaction_outcome = match lane
                            .as_ref()
                            .and_then(|lane| pending.lanes.get(lane))
                            .and_then(|queue| queue.front())
                            .and_then(|turn| turn.compaction.as_ref())
                        {
                            None => CompactionOutcome::Forwarded,
                            Some(compaction) if !compaction.summary.is_terminal() => {
                                CompactionOutcome::Consumed
                            }
                            Some(compaction)
                                if !compaction.summarizing
                                    && compaction.summary.has_native_item() =>
                            {
                                lane.as_ref()
                                    .and_then(|lane| pending.lanes.get_mut(lane))
                                    .and_then(|queue| queue.front_mut())
                                    .and_then(|turn| {
                                        let compaction = turn.compaction.take()?;
                                        turn.response.compaction_mode =
                                            Some(COMPACTION_MODE_NATIVE.to_string());
                                        Some(CompactionOutcome::ReplayNative(
                                            compaction.attempt_frames,
                                        ))
                                    })
                                    .unwrap_or(CompactionOutcome::Forwarded)
                            }
                            Some(compaction) if !compaction.summarizing => {
                                compaction_retry_body(&lane, &mut pending, &provider, context)
                                    .map(CompactionOutcome::Retry)
                                    .unwrap_or(CompactionOutcome::Forwarded)
                            }
                            Some(_) => lane
                                .as_ref()
                                .and_then(|lane| pending.lanes.get_mut(lane))
                                .and_then(|queue| queue.front_mut())
                                .and_then(|turn| {
                                    let compaction = turn.compaction.take()?;
                                    let model = turn
                                        .response
                                        .upstream_model_id
                                        .clone()
                                        .unwrap_or_default();
                                    let response = build_websocket_compaction_response(
                                        &compaction.summary,
                                        &model,
                                        turn.response.privacy.as_ref(),
                                    )?;
                                    // Only a sealed item has a side to attribute;
                                    // a turn that could not produce one stays
                                    // unlabelled.
                                    turn.response.compaction_mode =
                                        Some(compaction.served_mode_label().to_string());
                                    Some(response)
                                })
                                .map(|response| {
                                    CompactionOutcome::Synthesized(
                                        codex_remote_compaction::build_compaction_frames(&response),
                                    )
                                })
                                .unwrap_or(CompactionOutcome::Forwarded),
                        };
                        match &compaction_outcome {
                            CompactionOutcome::Synthesized(_) => {
                                // The upstream's own terminal is replaced, so the turn
                                // is closed by the synthesized `response.completed`.
                                terminal = Some(SseTerminalKind::Success);
                            }
                            CompactionOutcome::Retry(body) => {
                                // The attempt that just ended is discarded and this
                                // summarizing request takes its place, so the turn
                                // stays open for the reply it produces.
                                terminal = None;
                                if send_message(
                                    &mut upstream_socket,
                                    Message::Text(
                                        String::from_utf8(body.clone())
                                            .map_err(io_error)?
                                            .into(),
                                    ),
                                )
                                .await
                                .is_err()
                                {
                                    break (
                                        GatewayStreamOutcome::Failed,
                                        "upstream_disconnected",
                                        "Could not send the compaction retry".to_string(),
                                        WebSocketCloseDiagnostics::new("upstream"),
                                    );
                                }
                            }
                            // A native reply carries the upstream's own terminal,
                            // which is being forwarded as part of its frames.
                            CompactionOutcome::Consumed
                            | CompactionOutcome::ReplayNative(_)
                            | CompactionOutcome::Forwarded => {}
                        }
                        let mut sent = Ok(());
                        let mut delivered_terminal = None;
                        let privacy_transformed = restored_messages.is_some();
                        let passthrough = restored_messages.is_none().then(|| outgoing.clone());
                        let forwarded = match compaction_outcome {
                            CompactionOutcome::Synthesized(frames) => frames
                                .into_iter()
                                .map(|frame| frame.into_bytes())
                                .collect::<Vec<_>>(),
                            // The upstream's own reply, replayed exactly as it
                            // streamed, which is what forwarding the trigger is
                            // for.
                            CompactionOutcome::ReplayNative(frames) => frames,
                            CompactionOutcome::Consumed | CompactionOutcome::Retry(_) => Vec::new(),
                            CompactionOutcome::Forwarded => {
                                restored_messages.into_iter().flatten().chain(passthrough).collect()
                            }
                        };
                        for message in held_frames_to_release {
                            sent = send_message(&mut downstream, Message::Text(String::from_utf8(message.clone()).map_err(io_error)?.into())).await;
                            if sent.is_err() { break; }
                            delivered_terminal = classify_sse_event_fields(None, std::str::from_utf8(&message).unwrap_or_default()).or(delivered_terminal);
                            if let Some(lane) = &lane {
                                if let Some(turn) = pending
                                    .lanes
                                    .get_mut(lane)
                                    .and_then(|queue| queue.front_mut())
                                {
                                    turn.record_delivered_event(&message, &settings);
                                }
                            }
                        }
                        if sent.is_ok() {
                            for message in forwarded {
                                sent = send_message(&mut downstream, Message::Text(String::from_utf8(message.clone()).map_err(io_error)?.into())).await;
                                if sent.is_err() { break; }
                                delivered_terminal = if privacy_transformed {
                                    classify_sse_event_fields(None, std::str::from_utf8(&message).unwrap_or_default()).or(delivered_terminal)
                                } else { terminal };
                                if let Some(lane) = &lane {
                                    if let Some(turn) = pending
                                        .lanes
                                        .get_mut(lane)
                                        .and_then(|queue| queue.front_mut())
                                    {
                                        turn.record_delivered_event(&message, &settings);
                                    }
                                }
                            }
                        }
                        if sent.is_ok() {
                            if let (Some(lane), Some(terminal)) = (lane, delivered_terminal) {
                                if let Some(turn) = pending.pop(&lane) { turn.finish(context, terminal_outcome(terminal), None, "", true); }
                            }
                        }
                        if sent.is_err() {
                            break (
                                GatewayStreamOutcome::Canceled,
                                "client_disconnected",
                                "Could not deliver WebSocket response to client".to_string(),
                                WebSocketCloseDiagnostics::new("client"),
                            );
                        }
                        if model_locked {
                            // Codex reuses one socket for a whole session, so the
                            // retry it just queued would land on the same locked
                            // connection. Close it and let the retry dial again.
                            break (
                                GatewayStreamOutcome::Failed,
                                "websocket_model_locked",
                                "Upstream WebSocket is locked to another model; reconnecting"
                                    .to_string(),
                                WebSocketCloseDiagnostics::new("gateway"),
                            );
                        }
                        if privacy_unscoped {
                            break (
                                GatewayStreamOutcome::Failed,
                                "privacy_unscoped_event",
                                "Could not associate an upstream event with its privacy mapping"
                                    .to_string(),
                                WebSocketCloseDiagnostics::new("gateway"),
                            );
                        }
                        if connection_error {
                            // An unscoped error while named lanes are pending is a connection error.
                            for turn in pending.lanes.values_mut().flatten() {
                                turn.record_delivered_event(&outgoing, &settings);
                            }
                            break (
                                GatewayStreamOutcome::Failed,
                                "upstream_error",
                                String::new(),
                                WebSocketCloseDiagnostics::new("upstream"),
                            );
                        }
                    }
                    Some(Ok(Message::Ping(_))) => {
                        if flush_socket(&mut upstream_socket).await.is_err() {
                            break (
                                GatewayStreamOutcome::Failed,
                                "upstream_disconnected",
                                "Upstream disconnected".to_string(),
                                WebSocketCloseDiagnostics::new("upstream"),
                            );
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(frame))) => {
                        let close_diagnostics =
                            WebSocketCloseDiagnostics::from_close_frame("upstream", frame.as_ref());
                        let _ = send_message(&mut downstream, Message::Close(frame)).await;
                        let note = match (
                            close_diagnostics.code,
                            close_diagnostics.reason.as_deref(),
                        ) {
                            (Some(code), Some(reason)) => format!(
                                "Upstream closed WebSocket (code={code}, reason=\"{reason}\") before the response terminal event"
                            ),
                            (Some(code), None) => format!(
                                "Upstream closed WebSocket (code={code}) before the response terminal event"
                            ),
                            (None, _) => "Upstream closed WebSocket (no close frame) before the response terminal event".to_string(),
                        };
                        break (
                            GatewayStreamOutcome::Incomplete,
                            "stream_incomplete",
                            note,
                            close_diagnostics,
                        );
                    }
                    Some(Ok(other)) => {
                        if privacy_enforced || pending.lanes.values().flatten().any(|turn| turn.privacy_restorer.is_some()) {
                            for turn in pending.lanes.values_mut().flatten() {
                                if let Some(privacy) = &turn.response.privacy { privacy.fail(); }
                            }
                            break (
                                GatewayStreamOutcome::Failed,
                                "privacy_unsupported_event",
                                "Cannot restore binary upstream data".to_string(),
                                WebSocketCloseDiagnostics::new("gateway"),
                            );
                        }
                        if send_message(&mut downstream, other).await.is_err() {
                            break (
                                GatewayStreamOutcome::Canceled,
                                "client_disconnected",
                                "Client disconnected".to_string(),
                                WebSocketCloseDiagnostics::new("client"),
                            );
                        }
                    }
                    Some(Err(WsError::Capacity(CapacityError::MessageTooLong {
                        size,
                        max_size: max,
                    }))) => {
                        let detail_message = format!(
                            "Upstream WebSocket message exceeds the maximum allowed size ({size} bytes exceeds {max} bytes)"
                        );
                        log::warn!(
                            "[proxy-gateway] upstream_websocket_message_too_large connection_id={} size={} max={}",
                            connection_id,
                            size,
                            max
                        );
                        exit_note_override = Some(detail_message);
                        break (
                            GatewayStreamOutcome::Failed,
                            "upstream_message_too_large",
                            "Upstream WebSocket message exceeds the maximum allowed size"
                                .to_string(),
                            WebSocketCloseDiagnostics::new("gateway"),
                        );
                    }
                    Some(Err(error)) => {
                        log::debug!(
                            "[proxy-gateway] websocket_upstream_read_error connection_id={} error={}",
                            connection_id,
                            error
                        );
                        break (
                            GatewayStreamOutcome::Incomplete,
                            "stream_incomplete",
                            format!(
                                "Upstream disconnected before the response terminal event: {}",
                                truncate_diagnostic(&error.to_string(), MAX_DIAGNOSTIC_CHARS)
                            ),
                            WebSocketCloseDiagnostics::new("upstream"),
                        )
                    }
                    None => {
                        break (
                            GatewayStreamOutcome::Incomplete,
                            "stream_incomplete",
                            "Upstream disconnected before the response terminal event (EOF without close frame)"
                                .to_string(),
                            WebSocketCloseDiagnostics::new("upstream"),
                        )
                    }
                }
            }
        }
    };
    let final_note = exit_note_override.as_deref().unwrap_or(note.as_str());
    pending.finish_all(context, outcome, category, final_note, &close_diagnostics);
    tokio::join!(
        close_socket(&mut downstream),
        close_socket(&mut upstream_socket)
    );
    Ok(())
}

#[cfg(test)]
mod tests;
