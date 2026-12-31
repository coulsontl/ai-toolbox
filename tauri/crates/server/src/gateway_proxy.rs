//! Single-port reverse proxy that forwards gateway traffic to the internal
//! loopback `proxy_gateway` listener.
//!
//! The proxy buffers only the request body (the gateway HTTP/1 parser expects
//! a Content-Length body) and streams responses with `Body::from_stream` so
//! SSE chunks pass through without buffering. WebSocket upgrades are relayed
//! bidirectionally on the upgraded TCP streams.

use std::net::IpAddr;
use std::time::Duration;

use ai_toolbox_lib::coding::proxy_gateway::{
    is_unauthenticated_probe_request, server_fail_closed_enabled, ProxyGatewayState,
};
use ai_toolbox_lib::db::security_audit::{
    record_security_audit_event, sanitize_user_agent, SecurityAuditEvent,
};
use ai_toolbox_lib::plugins::api_keys::{
    is_loopback_ip, ApiKeyAuthError, ApiKeyRuntime, IpBanEntry,
};
use ai_toolbox_lib::plugins::PluginManagerState;
use axum::body::Body;
use axum::response::Response;
use http::header::{CONTENT_LENGTH, HOST, RETRY_AFTER, USER_AGENT};
use http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;

use crate::http::{json_error, json_response};
use crate::state::{AppState, ClientRequestContext};

pub const INTERNAL_PEER_HEADER: &str = "x-ai-toolbox-internal-peer";
const GATEWAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const GATEWAY_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a request path belongs to the proxy gateway surface that must be
/// forwarded in single-port mode (and never handled by the SPA fallback).
pub fn is_gateway_path(path: &str) -> bool {
    let has_prefix = |prefix: &str| path == prefix || path.starts_with(&format!("{prefix}/"));
    path == "/v1"
        || path.starts_with("/v1/")
        || has_prefix("/plugin")
        || has_prefix("/anthropic")
        || has_prefix("/openai")
        || has_prefix("/grok")
        || has_prefix("/kimi")
        || has_prefix("/gemini")
        || has_prefix("/antigravity")
        || has_prefix("/claude-desktop")
        || has_prefix("/workbuddy")
        || has_prefix("/codebuddy")
        || has_prefix("/jina")
        || has_prefix("/typesafe")
        || has_prefix("/doubao")
        || has_prefix("/v1beta")
        || has_prefix("/mcp")
        || has_prefix("/agent")
        || has_prefix("/dashboard")
        || path == "/chat/completions"
        || path == "/responses"
        || path == "/messages"
        || path == "/api/hello"
}

fn gateway_auth_error(status: StatusCode, error_code: &str, message: &str) -> Response {
    json_response(
        status,
        serde_json::json!({
            "error": error_code,
            "message": message,
        }),
    )
}

fn gateway_ip_ban_response(entry: &IpBanEntry) -> Response {
    let mut response = json_response(
        StatusCode::TOO_MANY_REQUESTS,
        serde_json::json!({
            "error": "ip_temporarily_banned",
            "message": "Too many failed authentication attempts. Please try again later.",
            "source": entry.source,
            "scope": entry.scope,
            "retry_after_secs": entry.remaining_secs.unwrap_or(0),
        }),
    );
    if let Some(remaining_secs) = entry.remaining_secs {
        if let Ok(value) = http::HeaderValue::from_str(&remaining_secs.max(1).to_string()) {
            response.headers_mut().insert(RETRY_AFTER, value);
        }
    }
    response
}

fn record_gateway_proxy_ban_audit(
    state: &AppState,
    entry: &IpBanEntry,
    headers: &HeaderMap,
    api_keys: &ApiKeyRuntime,
) {
    let user_agent = headers
        .get(USER_AGENT)
        .and_then(|value| value.to_str().ok());
    let window_secs = api_keys.get_ip_ban_policy().window_secs;
    let ban_secs = entry
        .expires_at
        .map(|expires_at| expires_at.saturating_sub(entry.banned_at))
        .unwrap_or(0);
    record_security_audit_event(
        &state.db,
        SecurityAuditEvent {
            event_type: "security.ip_brute_force_banned".to_string(),
            actor: None,
            client_ip: Some(entry.ip.clone()),
            user_agent: sanitize_user_agent(user_agent),
            target: None,
            outcome: "blocked".to_string(),
            detail_json: Some(serde_json::json!({
                "failureCount": entry.failure_count,
                "banSecs": ban_secs,
                "windowSecs": window_secs,
            })),
        },
    );
}

/// Reject obviously unauthenticated non-local gateway requests before reading
/// up to 200 MB of request body. The in-process gateway repeats the full
/// checks; this is an early, cheap gate for server fail-closed mode.
pub(crate) fn preauthorize_gateway_proxy_request(
    state: &AppState,
    method: &str,
    request_target: &str,
    headers: &HeaderMap,
    client_ip: IpAddr,
) -> Option<Response> {
    let is_probe = is_unauthenticated_probe_request(method, request_target);
    // Active IP bans block non-probe gateway traffic before any body is read:
    // panel-managed manual/all-scope bans plus gateway brute-force/manual bans.
    if !is_probe {
        let plugin_manager = state.app.try_state::<PluginManagerState>();
        let ban_entry = state
            .security
            .check_gateway_ban(client_ip)
            .or_else(|| {
                plugin_manager
                    .as_ref()
                    .and_then(|manager| manager.api_keys().check_ip_banned(client_ip))
            });
        if let Some(entry) = ban_entry {
            return Some(gateway_ip_ban_response(&entry));
        }
    }
    // Unified global IP allowlist (gateway scope) applies before key auth and
    // honors `exempt_loopback` and `AI_TOOLBOX_IP_WHITELIST_DISABLE`.
    if !is_probe && !state.security.check_gateway_ip(client_ip) {
        state.security.record_denied_audit(
            &state.db,
            crate::security::DENIED_AUDIT_EVENT_IP_WHITELIST,
            client_ip,
            headers,
            Some(serde_json::json!({ "scope": "gateway" })),
        );
        return Some(gateway_auth_error(
            StatusCode::FORBIDDEN,
            "api_key_ip_forbidden",
            "This source address is not allowed to use the gateway.",
        ));
    }
    if !server_fail_closed_enabled() || is_loopback_ip(client_ip) || is_probe {
        return None;
    }
    let invalid_key_message = "A valid plugin API key is required for this endpoint.";
    let Some(manager) = state.app.try_state::<PluginManagerState>() else {
        return Some(gateway_auth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            invalid_key_message,
        ));
    };
    let api_keys = manager.api_keys();
    let header_pairs: Vec<(String, String)> = headers
        .iter()
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        })
        .collect();
    let query = request_target
        .split_once('?')
        .map(|(_, query)| query);
    let key = match api_keys.authenticate_configured_key(&header_pairs, query) {
        Ok(key) => key,
        Err(ApiKeyAuthError::Expired { .. }) => {
            // Expired keys never count toward brute-force bans.
            return Some(gateway_auth_error(
                StatusCode::UNAUTHORIZED,
                "api_key_expired",
                "This API key has expired.",
            ));
        }
        Err(ApiKeyAuthError::InvalidOrMissing) => {
            if let Some(entry) = api_keys.record_auth_failure(client_ip) {
                api_keys.persist_ip_bans_best_effort(&state.db);
                record_gateway_proxy_ban_audit(state, &entry, headers, api_keys);
            }
            return Some(gateway_auth_error(
                StatusCode::UNAUTHORIZED,
                "invalid_api_key",
                invalid_key_message,
            ));
        }
    };
    if !api_keys.allows_global_peer(Some(client_ip)) {
        return Some(gateway_auth_error(
            StatusCode::FORBIDDEN,
            "api_key_ip_forbidden",
            "This source address is not allowed to use the gateway.",
        ));
    }
    if !key.allowed_ips.is_empty() && !key.allows_ip(client_ip) {
        return Some(gateway_auth_error(
            StatusCode::FORBIDDEN,
            "api_key_ip_forbidden",
            "This API key is not allowed to connect from this IP address.",
        ));
    }
    None
}

fn request_is_websocket_upgrade(headers: &HeaderMap) -> bool {
    let has_upgrade_websocket = headers
        .get("upgrade")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("websocket"));
    let has_websocket_key = headers.contains_key("sec-websocket-key");
    has_upgrade_websocket || has_websocket_key
}

pub async fn proxy_request(state: AppState, mut req: Request<Body>) -> Response {
    let Some(internal_secret) = state.internal_peer_secret.clone() else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_proxy_unavailable",
            "Single-port gateway proxy is not configured on this server",
        );
    };
    let Some(gateway_state) = state.app.try_state::<ProxyGatewayState>() else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unavailable",
            "Proxy gateway state is not available",
        );
    };
    let Some(gateway_addr) = gateway_state.active_listen_addr() else {
        return json_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_not_running",
            "Proxy gateway is not running",
        );
    };
    let request_context = req
        .extensions()
        .get::<ClientRequestContext>()
        .copied()
        .unwrap_or(ClientRequestContext {
            peer: "127.0.0.1:0".parse().expect("valid loopback socket address"),
            client_ip: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            is_https: false,
        });
    let request_target = req
        .uri()
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());
    let request_method = req.method().as_str().to_string();
    if let Some(response) = preauthorize_gateway_proxy_request(
        &state,
        &request_method,
        &request_target,
        req.headers(),
        request_context.client_ip,
    ) {
        return response;
    }

    let is_upgrade = request_is_websocket_upgrade(req.headers());
    let downstream_upgrade = if is_upgrade {
        Some(hyper::upgrade::on(&mut req))
    } else {
        None
    };

    let (request_parts, request_body) = req.into_parts();
    let max_request_body_bytes = gateway_state.effective_max_request_body_bytes();
    let request_body_bytes = match axum::body::to_bytes(request_body, max_request_body_bytes).await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            return json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                format!("Gateway request body could not be read: {error}"),
            )
        }
    };

    let path_and_query = request_parts
        .uri
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| "/".to_string());

    let stream = match tokio::time::timeout(
        GATEWAY_CONNECT_TIMEOUT,
        tokio::net::TcpStream::connect(gateway_addr),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            log::warn!("[server-gateway-proxy] connect failed: {error}");
            return json_error(
                StatusCode::BAD_GATEWAY,
                "gateway_proxy_error",
                "Failed to connect to the internal gateway listener",
            );
        }
        Err(_) => {
            log::warn!("[server-gateway-proxy] connect timed out");
            return json_error(
                StatusCode::GATEWAY_TIMEOUT,
                "gateway_proxy_timeout",
                "Timed out connecting to the internal gateway listener",
            );
        }
    };
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, connection) = match tokio::time::timeout(
        GATEWAY_HANDSHAKE_TIMEOUT,
        hyper::client::conn::http1::handshake(io),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            log::warn!("[server-gateway-proxy] HTTP handshake failed: {error}");
            return json_error(
                StatusCode::BAD_GATEWAY,
                "gateway_proxy_error",
                "Failed to establish the internal gateway connection",
            );
        }
        Err(_) => {
            log::warn!("[server-gateway-proxy] HTTP handshake timed out");
            return json_error(
                StatusCode::GATEWAY_TIMEOUT,
                "gateway_proxy_timeout",
                "Timed out establishing the internal gateway connection",
            );
        }
    };
    tokio::spawn(async move {
        if let Err(error) = connection.with_upgrades().await {
            log::debug!("[server-gateway-proxy] gateway connection ended: {error}");
        }
    });

    let mut outgoing = Request::builder()
        .method(request_parts.method.clone())
        .uri(path_and_query.as_str());
    for (name, value) in request_parts.headers.iter() {
        let name_text = name.as_str();
        if name_text == HOST.as_str()
            || name_text == CONTENT_LENGTH.as_str()
            || name_text.eq_ignore_ascii_case("transfer-encoding")
            || name_text.eq_ignore_ascii_case(INTERNAL_PEER_HEADER)
        {
            continue;
        }
        outgoing = outgoing.header(name.clone(), value.clone());
    }
    let loopback_host = format!("127.0.0.1:{}", gateway_addr.port());
    outgoing = outgoing
        .header(HOST, loopback_host)
        .header(CONTENT_LENGTH, request_body_bytes.len().to_string())
        .header(
            INTERNAL_PEER_HEADER,
            format!("{internal_secret}:{}", request_context.client_ip),
        );
    let outgoing = match outgoing.body(http_body_util::Full::new(request_body_bytes)) {
        Ok(request) => request,
        Err(error) => {
            log::warn!("[server-gateway-proxy] failed to build outgoing request: {error}");
            return json_error(
                StatusCode::BAD_GATEWAY,
                "gateway_proxy_error",
                "Failed to build the internal gateway request",
            );
        }
    };

    let mut upstream_response = match sender.send_request(outgoing).await {
        Ok(response) => response,
        Err(error) => {
            log::warn!("[server-gateway-proxy] gateway request failed: {error}");
            return json_error(
                StatusCode::BAD_GATEWAY,
                "gateway_proxy_error",
                "The internal gateway did not answer the request",
            );
        }
    };

    if upstream_response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let Some(downstream_upgrade) = downstream_upgrade else {
            return json_error(
                StatusCode::BAD_GATEWAY,
                "gateway_proxy_error",
                "Gateway returned an upgrade response to a non-upgrade request",
            );
        };
        let upstream_upgrade = hyper::upgrade::on(&mut upstream_response);
        let response_builder = build_upgrade_response(upstream_response.status(), upstream_response.headers());
        let response = match response_builder {
            Ok(response) => response,
            Err(_) => {
                return json_error(
                    StatusCode::BAD_GATEWAY,
                    "gateway_proxy_error",
                    "Failed to relay the gateway upgrade response",
                )
            }
        };
        let mut shutdown_receiver = state.shutdown_receiver();
        tokio::spawn(async move {
            let (downstream, upstream) =
                match tokio::try_join!(downstream_upgrade, upstream_upgrade) {
                    Ok(pair) => pair,
                    Err(error) => {
                        log::debug!("[server-gateway-proxy] WebSocket upgrade failed: {error}");
                        return;
                    }
                };
            let mut downstream = TokioIo::new(downstream);
            let mut upstream = TokioIo::new(upstream);
            tokio::select! {
                result = tokio::io::copy_bidirectional(&mut downstream, &mut upstream) => {
                    if let Err(error) = result {
                        log::debug!("[server-gateway-proxy] WebSocket relay ended: {error}");
                    }
                }
                _ = async {
                    loop {
                        if *shutdown_receiver.borrow() {
                            break;
                        }
                        if shutdown_receiver.changed().await.is_err() {
                            break;
                        }
                    }
                } => {}
            }
        });
        return response;
    }

    let (response_parts, response_body) = upstream_response.into_parts();
    let mut response_builder = Response::builder().status(response_parts.status);
    for name in response_parts.headers.keys() {
        if should_skip_proxy_response_header(name.as_str()) {
            continue;
        }
        for value in response_parts.headers.get_all(name).iter() {
            response_builder = response_builder.header(name, value);
        }
    }
    let streamed_body = Body::from_stream(response_body.into_data_stream());
    response_builder
        .body(streamed_body)
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn should_skip_proxy_response_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn build_upgrade_response(status: StatusCode, headers: &HeaderMap) -> Result<Response, http::Error> {
    let mut builder = Response::builder().status(status);
    for name in headers.keys() {
        if name.as_str().eq_ignore_ascii_case("content-length")
            || name.as_str().eq_ignore_ascii_case("transfer-encoding")
        {
            continue;
        }
        for value in headers.get_all(name).iter() {
            builder = builder.header(name, value);
        }
    }
    builder.body(Body::empty())
}
