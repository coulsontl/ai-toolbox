//! Axum router, request context middleware and panel/OAuth/plugin handlers.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};

use ai_toolbox_lib::coding::proxy_gateway::ProxyGatewayState;
use ai_toolbox_lib::db::security_audit::{
    record_security_audit_event, sanitize_user_agent, SecurityAuditEvent,
};
use ai_toolbox_lib::plugins::api_keys::{
    normalize_gateway_brute_force_config, GatewayBruteForceConfig, IpBanEntry, IP_BAN_SCOPE_ALL,
    IP_BAN_SOURCE_GATEWAY_API_KEY, IP_BAN_SOURCE_MANUAL, IP_BAN_SOURCE_PANEL_LOGIN,
};
use ai_toolbox_lib::plugins::PluginManagerState;
use axum::body::Body;
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, Extension, OriginalUri, Request, State,
};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post, put};
use axum::Router;
use bytes::Bytes;
use http::header::{
    ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, LOCATION, RETRY_AFTER,
    SET_COOKIE,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::{
    build_clear_cookie, build_session_cookie, extract_refresh_token, AuthenticatedSession,
    ChangePasswordOutcome, LoginOutcome, RefreshOutcome, SetupOutcome,
};
use crate::gateway_proxy;
use crate::rpc_http;
use crate::security::{
    self, PanelEntryUpdatePayload, PanelIpWhitelistUpdatePayload, PanelLoginBruteForceConfig,
    PanelManualBanError, PanelSecurityUpdateError, DENIED_AUDIT_EVENT_IP_WHITELIST,
    DENIED_AUDIT_EVENT_PANEL_ENTRY,
};
use crate::static_files;
use crate::state::{AppState, ClientRequestContext};
use crate::trusted_proxies::normalize_ip;

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/_rpc/invoke/{command}", post(rpc_http::invoke_command))
        .route("/_rpc/events", get(rpc_http::events))
        .route("/_rpc/upload", post(rpc_http::upload))
        .route("/_rpc/download", get(rpc_http::download))
        .route("/_rpc/asset", get(rpc_http::asset))
        .route("/api/oauth/complete-url", post(oauth_complete_url))
        .route("/api/panel/change-password", post(change_password))
        .route("/api/panel/security", get(get_panel_security))
        .route(
            "/api/panel/security/ip-whitelist",
            put(update_panel_security_ip_whitelist),
        )
        .route(
            "/api/panel/security/panel-entry",
            put(update_panel_security_panel_entry),
        )
        .route(
            "/api/panel/security/bans",
            get(get_panel_security_bans)
                .post(add_panel_security_manual_ban)
                .delete(remove_panel_security_bans),
        )
        .route(
            "/api/panel/security/bans/panel-policy",
            put(update_panel_security_panel_policy),
        )
        .route(
            "/api/panel/security/bans/gateway-policy",
            put(update_panel_security_gateway_policy),
        )
        .layer(DefaultBodyLimit::max(rpc_http::MAX_UPLOAD_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_panel_auth,
        ));

    let mut router = Router::new()
        .route("/health", get(health))
        .route("/api/panel/status", get(panel_status))
        .route("/api/panel/setup", post(panel_setup))
        .route("/api/panel/login", post(panel_login))
        .route("/api/panel/refresh", post(panel_refresh))
        .route("/api/panel/logout", post(panel_logout));
    // With a dedicated plugin listener the panel router must not serve plugin
    // pages: that listener owns `/_plugin/*` exclusively.
    if state.config.plugin_port.is_none() {
        router = router.route("/_plugin/{*rest}", axum::routing::any(plugin_page));
    }
    router
        .merge(protected)
        .fallback(fallback_handler)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            enforce_panel_security,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            attach_request_context,
        ))
        .with_state(state)
}

/// Router for the dedicated plugin-page listener. It serves only
/// `/_plugin/*` and answers everything else with 404; no panel routes,
/// gateway proxy or static files are mounted.
pub fn build_plugin_router(state: AppState) -> Router {
    Router::new()
        .route("/_plugin/{*rest}", axum::routing::any(plugin_page))
        .fallback(plugin_listener_fallback)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            attach_request_context,
        ))
        .with_state(state)
}

async fn plugin_listener_fallback() -> Response {
    json_error(StatusCode::NOT_FOUND, "not_found", "Not Found")
}

async fn attach_request_context(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0)
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
    let client_ip = state
        .trusted_proxies
        .resolve_client_ip(peer, request.headers());
    let is_https = state
        .trusted_proxies
        .request_is_https(request.uri().scheme_str(), peer, request.headers());
    request.extensions_mut().insert(ClientRequestContext {
        peer,
        client_ip,
        is_https,
    });
    next.run(request).await
}

/// Order: `/health` bypass → panel-scoped IP allowlist → dedicated panel
/// entry. Gateway paths and `/health` are never affected by the panel entry.
async fn enforce_panel_security(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(context) = request.extensions().get::<ClientRequestContext>().copied() else {
        return next.run(request).await;
    };
    let method = request.method().clone();
    let uri = request.uri().clone();
    let path = uri.path().to_string();
    if path == "/health" && matches!(method, Method::GET | Method::HEAD) {
        return next.run(request).await;
    }

    let active_entry = state.security.active_panel_entry();
    let active_entry_path = active_entry
        .as_ref()
        .map(|entry| entry.entry_path.as_str());
    if security::is_panel_surface_path(&path, active_entry_path) {
        if !state.security.allows_panel_ip(context.client_ip) {
            state.security.record_denied_audit(
                &state.db,
                DENIED_AUDIT_EVENT_IP_WHITELIST,
                context.client_ip,
                request.headers(),
                Some(json!({ "scope": "panel" })),
            );
            return security_error_json(
                StatusCode::FORBIDDEN,
                "ip_not_allowed",
                "Access denied by IP whitelist.",
            );
        }
        if let Some(ban) = state.security.check_panel_ban(context.client_ip) {
            let blocked = if ban.source == IP_BAN_SOURCE_PANEL_LOGIN {
                // Login and password-change handlers answer 429 + Retry-After
                // themselves; otherwise an authenticated admin session is
                // never locked out by an automatic login ban. A valid refresh
                // cookie may still reach `/api/panel/refresh` so an expired
                // access token can be renewed while the IP is auto-banned.
                if path == "/api/panel/login" || path == "/api/panel/change-password" {
                    false
                } else if path == "/api/panel/refresh"
                    && extract_refresh_token(request.headers())
                        .is_some_and(|token| state.auth.has_valid_refresh_token(&token))
                {
                    false
                } else {
                    state.auth.authenticate_headers(request.headers()).is_none()
                }
            } else {
                // Manual bans block every panel surface request.
                true
            };
            if blocked {
                return security_error_json(
                    StatusCode::FORBIDDEN,
                    "ip_banned",
                    "This IP address has been banned.",
                );
            }
        }
    }

    if let Some(entry) = active_entry {
        if matches!(method, Method::GET | Method::HEAD) && entry.matches_path(&path) {
            let cookie = security::build_panel_entry_cookie(&entry.token(), context.is_https);
            return panel_entry_redirect(&uri, cookie);
        }
        if security::is_panel_entry_guarded_path(&path) && !entry.cookie_matches(request.headers())
        {
            state.security.record_denied_audit(
                &state.db,
                DENIED_AUDIT_EVENT_PANEL_ENTRY,
                context.client_ip,
                request.headers(),
                Some(json!({ "reason": "missing_or_invalid_entry_cookie" })),
            );
            return security_error_json(StatusCode::NOT_FOUND, "not_found", "Not Found");
        }
    }

    next.run(request).await
}

/// Error envelope understood by `PanelSecurityError` (`{ error, message }`).
fn security_error_json(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    json_response(
        status,
        json!({
            "error": code,
            "message": message.into(),
        }),
    )
}

/// Redirect a valid entry-path visit to the panel root, issuing the entry
/// cookie and preserving the query string.
fn panel_entry_redirect(uri: &Uri, cookie: String) -> Response {
    let location = match uri.query() {
        Some(query) => format!("/web/?{query}"),
        None => "/web/".to_string(),
    };
    let mut builder = Response::builder()
        .status(StatusCode::FOUND)
        .header(LOCATION, location)
        .header(CACHE_CONTROL, "no-store")
        .header(CONTENT_LENGTH, "0");
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        builder = builder.header(SET_COOKIE, value);
    }
    builder.body(Body::empty()).unwrap_or_else(|_| Response::new(Body::empty()))
}

fn audit_actor(username: &str) -> Option<&str> {
    let trimmed = username.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[allow(clippy::too_many_arguments)]
fn record_panel_audit_event(
    state: &AppState,
    event_type: &str,
    actor: Option<&str>,
    client_ip: IpAddr,
    headers: &HeaderMap,
    outcome: &str,
    detail_json: Option<Value>,
) {
    record_panel_audit_event_with_target(
        state,
        event_type,
        actor,
        client_ip,
        headers,
        outcome,
        None,
        detail_json,
    );
}

#[allow(clippy::too_many_arguments)]
fn record_panel_audit_event_with_target(
    state: &AppState,
    event_type: &str,
    actor: Option<&str>,
    client_ip: IpAddr,
    headers: &HeaderMap,
    outcome: &str,
    target: Option<&str>,
    detail_json: Option<Value>,
) {
    let user_agent = headers
        .get(http::header::USER_AGENT)
        .and_then(|value| value.to_str().ok());
    record_security_audit_event(
        &state.db,
        SecurityAuditEvent {
            event_type: event_type.to_string(),
            actor: actor.map(str::to_string),
            client_ip: Some(normalize_ip(client_ip).to_string()),
            user_agent: sanitize_user_agent(user_agent),
            target: target.map(str::to_string),
            outcome: outcome.to_string(),
            detail_json,
        },
    );
}

async fn require_panel_auth(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let Some(session) = state.auth.authenticate_headers(request.headers()) else {
        return json_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "Authentication required",
        );
    };
    request.extensions_mut().insert(session);
    next.run(request).await
}

pub(crate) fn json_response(status: StatusCode, value: Value) -> Response {
    let body = serde_json::to_vec(&value).unwrap_or_else(|_| {
        b"{\"ok\":false,\"code\":\"serialization_failed\",\"error\":\"Failed to serialize response\"}"
            .to_vec()
    });
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, body.len().to_string())
        .header(CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub(crate) fn json_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
) -> Response {
    json_response(
        status,
        json!({
            "ok": false,
            "code": code,
            "error": message.into(),
        }),
    )
}

fn json_error_with_retry(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    retry_after_secs: u64,
) -> Response {
    let mut response = json_response(
        status,
        json!({
            "ok": false,
            "code": code,
            "error": message.into(),
            "retryAfterSecs": retry_after_secs,
            "retryAfterSeconds": retry_after_secs,
            "retry_after_seconds": retry_after_secs,
        }),
    );
    if let Ok(value) = HeaderValue::from_str(&retry_after_secs.to_string()) {
        response.headers_mut().insert(RETRY_AFTER, value);
    }
    response
}

fn parse_json_body(body: &Bytes) -> Result<Value, Response> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(body).map_err(|error| {
        json_error(
            StatusCode::BAD_REQUEST,
            "invalid_json",
            format!("Invalid JSON request body: {error}"),
        )
    })
}

fn attach_cookie(mut response: Response, cookie: String) -> Response {
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        response.headers_mut().append(SET_COOKIE, value);
    }
    response
}

fn log_internal_error(context: &str, error: &str) -> Response {
    log::error!("[server-http] {context}: {error}");
    json_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error",
        "Internal server error",
    )
}

async fn health(State(state): State<AppState>) -> Response {
    let gateway_running = state
        .app
        .try_state::<ProxyGatewayState>()
        .and_then(|gateway| {
            gateway
                .manager
                .lock()
                .ok()
                .map(|manager| manager.status().running)
        })
        .unwrap_or(false);
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "mode": "server",
            "gatewayRunning": gateway_running,
        }),
    )
}

async fn panel_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let status = match state.auth.panel_status(&headers) {
        Ok(status) => status,
        Err(error) => return log_internal_error("failed to read panel status", &error),
    };
    let capabilities = serde_json::to_value(state.app.capabilities()).unwrap_or(Value::Null);
    json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "runtimeMode": "server",
            "initialized": status.initialized,
            "authenticated": status.authenticated,
            "username": status.username,
            "capabilities": capabilities,
        }),
    )
}

async fn panel_setup(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload = match parse_json_body(&body) {
        Ok(payload) => payload,
        Err(response) => {
            record_panel_audit_event(
                &state,
                "panel.setup",
                None,
                request_context.client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "invalid_json" })),
            );
            return response;
        }
    };
    let username = payload
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("");
    let password = payload
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("");
    let actor = audit_actor(username);
    match state.auth.setup_admin(username, password) {
        Ok(SetupOutcome::Issued(session)) => {
            record_panel_audit_event(
                &state,
                "panel.setup",
                Some(&session.username),
                request_context.client_ip,
                &headers,
                "success",
                None,
            );
            let response = json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "username": session.username,
                    "token": session.access_token,
                }),
            );
            attach_cookie(
                response,
                build_session_cookie(
                    &session.access_token,
                    &session.refresh_token,
                    request_context.is_https,
                ),
            )
        }
        Ok(SetupOutcome::AlreadyInitialized) => {
            record_panel_audit_event(
                &state,
                "panel.setup",
                actor,
                request_context.client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "already_initialized" })),
            );
            json_error(
                StatusCode::CONFLICT,
                "already_initialized",
                "Panel admin account already exists",
            )
        }
        Ok(SetupOutcome::InvalidInput(message)) => {
            record_panel_audit_event(
                &state,
                "panel.setup",
                actor,
                request_context.client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "invalid_input" })),
            );
            json_error(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        Err(error) => {
            record_panel_audit_event(
                &state,
                "panel.setup",
                actor,
                request_context.client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "internal_error" })),
            );
            log_internal_error("failed to initialize panel admin", &error)
        }
    }
}

async fn panel_login(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload = match parse_json_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let username = payload
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or("");
    let password = payload
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("");
    let actor = audit_actor(username);
    let client_ip = request_context.client_ip;
    match state.auth.login(client_ip, username, password) {
        Ok(LoginOutcome::Issued(session)) => {
            record_panel_audit_event(
                &state,
                "panel.login",
                Some(&session.username),
                client_ip,
                &headers,
                "success",
                None,
            );
            let response = json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "username": session.username,
                    "token": session.access_token,
                }),
            );
            attach_cookie(
                response,
                build_session_cookie(
                    &session.access_token,
                    &session.refresh_token,
                    request_context.is_https,
                ),
            )
        }
        Ok(LoginOutcome::InvalidCredentials) => {
            record_panel_audit_event(
                &state,
                "panel.login",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "invalid_credentials" })),
            );
            if let Some(retry_after_secs) = state.auth.active_lockout_retry_after(client_ip) {
                record_panel_audit_event(
                    &state,
                    "panel.login_locked",
                    actor,
                    client_ip,
                    &headers,
                    "locked",
                    Some(json!({ "retryAfterSecs": retry_after_secs })),
                );
            }
            json_error(
                StatusCode::UNAUTHORIZED,
                "invalid_credentials",
                "Invalid username or password",
            )
        }
        Ok(LoginOutcome::Locked { retry_after_secs }) => {
            record_panel_audit_event(
                &state,
                "panel.login_locked",
                actor,
                client_ip,
                &headers,
                "locked",
                Some(json!({ "retryAfterSecs": retry_after_secs })),
            );
            json_error_with_retry(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_attempts",
                "Too many failed login attempts. Try again later.",
                retry_after_secs,
            )
        }
        Ok(LoginOutcome::NotInitialized) => {
            record_panel_audit_event(
                &state,
                "panel.login",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "not_initialized" })),
            );
            json_error(
                StatusCode::BAD_REQUEST,
                "not_initialized",
                "Panel admin account is not initialized",
            )
        }
        Ok(LoginOutcome::InvalidInput(message)) => {
            record_panel_audit_event(
                &state,
                "panel.login",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "invalid_input" })),
            );
            json_error(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        Err(error) => {
            record_panel_audit_event(
                &state,
                "panel.login",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "internal_error" })),
            );
            log_internal_error("panel login failed", &error)
        }
    }
}

async fn panel_refresh(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = parse_json_body(&body) {
        // Do not clear a valid session on a malformed body.
        return response;
    }
    let Some(refresh_token) = extract_refresh_token(&headers) else {
        let response = json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_refresh",
            "Session expired. Please sign in again.",
        );
        return attach_cookie(
            response,
            build_clear_cookie(request_context.is_https),
        );
    };
    match state.auth.refresh(&refresh_token) {
        Ok(RefreshOutcome::Issued(session)) => {
            let response = json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "username": session.username,
                    "token": session.access_token,
                }),
            );
            attach_cookie(
                response,
                build_session_cookie(
                    &session.access_token,
                    &session.refresh_token,
                    request_context.is_https,
                ),
            )
        }
        Ok(RefreshOutcome::Invalid) | Ok(RefreshOutcome::NotInitialized) => {
            let response = json_error(
                StatusCode::UNAUTHORIZED,
                "invalid_refresh",
                "Session expired. Please sign in again.",
            );
            attach_cookie(
                response,
                build_clear_cookie(request_context.is_https),
            )
        }
        Ok(RefreshOutcome::Replay) => {
            log::warn!("[server-auth] Panel refresh token replay detected; revoked session chain");
            let response = json_error(
                StatusCode::UNAUTHORIZED,
                "refresh_replayed",
                "Refresh token replay detected; session revoked.",
            );
            attach_cookie(
                response,
                build_clear_cookie(request_context.is_https),
            )
        }
        Err(error) => log_internal_error("panel refresh failed", &error),
    }
}

async fn panel_logout(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    headers: HeaderMap,
) -> Response {
    let actor = state
        .auth
        .authenticate_headers(&headers)
        .map(|session| session.username);
    let response = match state.auth.logout(&headers) {
        Ok(()) => {
            record_panel_audit_event(
                &state,
                "panel.logout",
                actor.as_deref(),
                request_context.client_ip,
                &headers,
                "success",
                None,
            );
            json_response(StatusCode::OK, json!({ "ok": true }))
        }
        Err(error) => {
            record_panel_audit_event(
                &state,
                "panel.logout",
                actor.as_deref(),
                request_context.client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "internal_error" })),
            );
            log_internal_error("panel logout failed", &error)
        }
    };
    attach_cookie(
        response,
        build_clear_cookie(request_context.is_https),
    )
}

async fn change_password(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload = match parse_json_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let current_password = payload
        .get("currentPassword")
        .or_else(|| payload.get("oldPassword"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let new_password = payload
        .get("newPassword")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_ip = request_context.client_ip;
    let actor = Some(session.username.as_str());
    match state.auth.change_password(
        client_ip,
        &session,
        current_password,
        new_password,
    ) {
        Ok(ChangePasswordOutcome::Changed) => {
            record_panel_audit_event(
                &state,
                "panel.change_password",
                actor,
                client_ip,
                &headers,
                "success",
                None,
            );
            json_response(StatusCode::OK, json!({ "ok": true, "changed": true }))
        }
        Ok(ChangePasswordOutcome::InvalidCurrentPassword) => {
            record_panel_audit_event(
                &state,
                "panel.change_password",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "invalid_current_password" })),
            );
            if let Some(retry_after_secs) = state.auth.active_lockout_retry_after(client_ip) {
                record_panel_audit_event(
                    &state,
                    "panel.change_password",
                    actor,
                    client_ip,
                    &headers,
                    "locked",
                    Some(json!({ "retryAfterSecs": retry_after_secs })),
                );
            }
            json_error(
                StatusCode::BAD_REQUEST,
                "invalid_current_password",
                "Current password is incorrect",
            )
        }
        Ok(ChangePasswordOutcome::Locked { retry_after_secs }) => {
            record_panel_audit_event(
                &state,
                "panel.change_password",
                actor,
                client_ip,
                &headers,
                "locked",
                Some(json!({ "retryAfterSecs": retry_after_secs })),
            );
            json_error_with_retry(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_attempts",
                "Too many failed attempts. Try again later.",
                retry_after_secs,
            )
        }
        Ok(ChangePasswordOutcome::InvalidInput(message)) => {
            record_panel_audit_event(
                &state,
                "panel.change_password",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "invalid_input" })),
            );
            json_error(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        Ok(ChangePasswordOutcome::NotInitialized) => {
            record_panel_audit_event(
                &state,
                "panel.change_password",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "not_initialized" })),
            );
            json_error(
                StatusCode::BAD_REQUEST,
                "not_initialized",
                "Panel admin account is not initialized",
            )
        }
        Err(error) => {
            record_panel_audit_event(
                &state,
                "panel.change_password",
                actor,
                client_ip,
                &headers,
                "failed",
                Some(json!({ "reason": "internal_error" })),
            );
            log_internal_error("change password failed", &error)
        }
    }
}

async fn get_panel_security(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
) -> Response {
    let config = state.security.config_response(
        request_context.client_ip,
        !state.trusted_proxies.is_empty(),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(config).unwrap_or(Value::Null),
    )
}

fn security_update_error_response(
    context: &str,
    error: PanelSecurityUpdateError,
) -> Response {
    match error {
        PanelSecurityUpdateError::InvalidInput(message) => {
            security_error_json(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        PanelSecurityUpdateError::WouldLockOutCurrentIp => security_error_json(
            StatusCode::BAD_REQUEST,
            "would_lock_out_current_ip",
            "The new IP whitelist would block the current client IP. Add the current IP or exempt loopback before enabling it.",
        ),
        PanelSecurityUpdateError::Internal(message) => {
            log::error!("[server-http] {context}: {message}");
            security_error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal server error",
            )
        }
    }
}

async fn update_panel_security_ip_whitelist(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: PanelIpWhitelistUpdatePayload = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid IP whitelist payload: {error}"),
            );
        }
    };
    if let Err(error) = state
        .security
        .update_ip_whitelist(payload, request_context.client_ip)
    {
        return security_update_error_response("IP whitelist update failed", error);
    }
    let plugin_manager = state.app.try_state::<PluginManagerState>();
    security::sync_gateway_whitelist(
        &state.db,
        plugin_manager.as_ref().map(|value| &**value),
        &state.security,
    );
    let config = state.security.config_response(
        request_context.client_ip,
        !state.trusted_proxies.is_empty(),
    );
    record_panel_audit_event(
        &state,
        "security.ip_whitelist_updated",
        Some(&session.username),
        request_context.client_ip,
        &headers,
        "success",
        Some(json!({
            "enabled": config.ip_whitelist.enabled,
            "exemptLoopback": config.ip_whitelist.exempt_loopback,
            "scope": config.ip_whitelist.scope,
            "ruleCount": config.ip_whitelist.rules.len(),
        })),
    );
    json_response(
        StatusCode::OK,
        serde_json::to_value(config).unwrap_or(Value::Null),
    )
}

async fn update_panel_security_panel_entry(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: PanelEntryUpdatePayload = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid panel entry payload: {error}"),
            );
        }
    };
    if let Err(error) = state.security.update_panel_entry(payload) {
        return security_update_error_response("Panel entry update failed", error);
    }
    let config = state.security.config_response(
        request_context.client_ip,
        !state.trusted_proxies.is_empty(),
    );
    record_panel_audit_event(
        &state,
        "security.panel_entry_updated",
        Some(&session.username),
        request_context.client_ip,
        &headers,
        "success",
        Some(json!({ "enabled": config.panel_entry.enabled })),
    );
    let response = json_response(
        StatusCode::OK,
        serde_json::to_value(&config).unwrap_or(Value::Null),
    );
    let cookie = state
        .security
        .current_panel_entry_cookie(request_context.is_https)
        .unwrap_or_else(|| security::build_clear_panel_entry_cookie(request_context.is_https));
    attach_cookie(response, cookie)
}

/// Unified panel IP ban configuration and active ban list response.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelIpBanConfigResponse {
    pub disabled_by_env: bool,
    pub current_ip: String,
    pub trusted_proxies_configured: bool,
    pub panel_login: PanelLoginBruteForceConfig,
    pub gateway_api: GatewayBruteForceConfig,
    pub items: Vec<IpBanEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PanelManualBanPayload {
    #[serde(default)]
    ip: String,
    #[serde(default)]
    duration_minutes: Option<u64>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PanelUnbanPayload {
    #[serde(default)]
    all: bool,
    #[serde(default)]
    ip: Option<String>,
    #[serde(default)]
    source: Option<String>,
}

fn current_gateway_brute_force_config(state: &AppState) -> GatewayBruteForceConfig {
    match state.app.try_state::<PluginManagerState>() {
        Some(manager) => manager.api_keys().get_ip_ban_policy(),
        None => GatewayBruteForceConfig::default(),
    }
}

/// Merge panel-managed bans (`panel_login` + `manual`) with gateway-managed
/// bans (`gateway_api_key` + gateway `manual`), deduplicating by `(ip, source)`
/// and sorting by `banned_at` descending.
fn merged_ip_ban_items(state: &AppState) -> Vec<IpBanEntry> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut items: Vec<IpBanEntry> = Vec::new();
    for entry in state.security.list_panel_bans() {
        if seen.insert((entry.ip.clone(), entry.source.clone())) {
            items.push(entry);
        }
    }
    if let Some(manager) = state.app.try_state::<PluginManagerState>() {
        for entry in manager.api_keys().list_ip_bans() {
            if seen.insert((entry.ip.clone(), entry.source.clone())) {
                items.push(entry);
            }
        }
    }
    items.sort_by(|left, right| {
        right
            .banned_at
            .cmp(&left.banned_at)
            .then_with(|| left.ip.cmp(&right.ip))
            .then_with(|| left.source.cmp(&right.source))
    });
    items
}

fn build_panel_ip_ban_response(
    state: &AppState,
    client_ip: IpAddr,
) -> PanelIpBanConfigResponse {
    PanelIpBanConfigResponse {
        disabled_by_env: state.security.ip_bans_disabled(),
        current_ip: normalize_ip(client_ip).to_string(),
        trusted_proxies_configured: !state.trusted_proxies.is_empty(),
        panel_login: state.security.panel_login_brute_force_config(),
        gateway_api: current_gateway_brute_force_config(state),
        items: merged_ip_ban_items(state),
    }
}

async fn get_panel_security_bans(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
) -> Response {
    let response = build_panel_ip_ban_response(&state, request_context.client_ip);
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or(Value::Null),
    )
}

async fn update_panel_security_panel_policy(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: PanelLoginBruteForceConfig = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid panel brute-force policy payload: {error}"),
            );
        }
    };
    let saved = match state
        .security
        .update_panel_login_brute_force_config(payload)
    {
        Ok(saved) => saved,
        Err(error) => {
            return security_update_error_response(
                "Panel brute-force policy update failed",
                error,
            );
        }
    };
    record_panel_audit_event_with_target(
        &state,
        "security.ip_ban_policy_updated",
        Some(&session.username),
        request_context.client_ip,
        &headers,
        "success",
        Some(IP_BAN_SOURCE_PANEL_LOGIN),
        Some(json!({
            "enabled": saved.enabled,
            "progressiveEnabled": saved.progressive_enabled,
            "exemptLoopback": saved.exempt_loopback,
            "failureThreshold": saved.failure_threshold,
            "baseBanMinutes": saved.base_ban_minutes,
            "banScope": saved.ban_scope,
        })),
    );
    let response = build_panel_ip_ban_response(&state, request_context.client_ip);
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or(Value::Null),
    )
}

async fn update_panel_security_gateway_policy(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: GatewayBruteForceConfig = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid gateway brute-force policy payload: {error}"),
            );
        }
    };
    let normalized = match normalize_gateway_brute_force_config(&payload) {
        Ok(config) => config,
        Err(message) => {
            return security_error_json(StatusCode::BAD_REQUEST, "invalid_input", message);
        }
    };
    let Some(manager) = state.app.try_state::<PluginManagerState>() else {
        return security_error_json(
            StatusCode::SERVICE_UNAVAILABLE,
            "plugin_manager_unavailable",
            "Plugin manager is not available",
        );
    };
    let api_keys = manager.api_keys();
    if let Err(error) = api_keys.set_ip_ban_policy(normalized) {
        return security_error_json(StatusCode::BAD_REQUEST, "invalid_input", error);
    }
    if let Err(error) = api_keys.persist_ip_bans(&state.db) {
        log::error!("[server-http] Gateway brute-force policy persist failed: {error}");
        return security_error_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal server error",
        );
    }
    let saved = api_keys.get_ip_ban_policy();
    record_panel_audit_event_with_target(
        &state,
        "security.ip_ban_policy_updated",
        Some(&session.username),
        request_context.client_ip,
        &headers,
        "success",
        Some(IP_BAN_SOURCE_GATEWAY_API_KEY),
        Some(json!({
            "enabled": saved.enabled,
            "threshold": saved.threshold,
            "windowSecs": saved.window_secs,
            "banMinutes": saved.ban_minutes,
            "exemptLoopback": saved.exempt_loopback,
        })),
    );
    let response = build_panel_ip_ban_response(&state, request_context.client_ip);
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or(Value::Null),
    )
}

async fn add_panel_security_manual_ban(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: PanelManualBanPayload = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid manual IP ban payload: {error}"),
            );
        }
    };
    let entry = match state.security.add_panel_manual_ban(
        request_context.client_ip,
        &payload.ip,
        payload.duration_minutes,
        payload.reason.as_deref(),
    ) {
        Ok(entry) => entry,
        Err(PanelManualBanError::InvalidIp(raw)) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid IP address: '{raw}'"),
            );
        }
        Err(PanelManualBanError::WouldLockOutCurrentIp) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "would_lock_out_current_ip",
                "The target IP matches the current administrator IP and would lock out this session.",
            );
        }
        Err(PanelManualBanError::LoopbackExempt) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Loopback addresses cannot be banned while loopback exemption is enabled.",
            );
        }
        Err(PanelManualBanError::Internal(message)) => {
            log::error!("[server-http] Manual IP ban failed: {message}");
            return security_error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal server error",
            );
        }
    };
    // Mirror the manual ban into the gateway brute-force guard so split-port
    // deployments (where the gateway listener only checks its own guard) block
    // the IP as well. `merged_ip_ban_items` deduplicates by `(ip, source)`, so
    // the admin list still shows a single entry.
    if let Some(manager) = state.app.try_state::<PluginManagerState>() {
        if let Ok(ip) = entry.ip.parse::<IpAddr>() {
            let api_keys = manager.api_keys();
            api_keys.add_manual_ip_ban(
                ip,
                payload.duration_minutes,
                entry.reason.clone(),
                IP_BAN_SCOPE_ALL,
            );
            if let Err(error) = api_keys.persist_ip_bans(&state.db) {
                log::warn!(
                    "[server-http] Failed to persist mirrored gateway manual IP ban: {error}"
                );
            }
        }
    }
    record_panel_audit_event_with_target(
        &state,
        "security.ip_manual_banned",
        Some(&session.username),
        request_context.client_ip,
        &headers,
        "success",
        Some(&entry.ip),
        Some(json!({
            "durationMinutes": payload.duration_minutes,
            "permanent": entry.permanent,
            "reason": entry.reason,
        })),
    );
    let response = build_panel_ip_ban_response(&state, request_context.client_ip);
    json_response(
        StatusCode::OK,
        serde_json::to_value(response).unwrap_or(Value::Null),
    )
}

async fn remove_panel_security_bans(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    Extension(session): Extension<AuthenticatedSession>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: PanelUnbanPayload = if body.is_empty() {
        PanelUnbanPayload::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(payload) => payload,
            Err(error) => {
                return security_error_json(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    format!("Invalid unban payload: {error}"),
                );
            }
        }
    };
    if payload.all {
        // Count distinct logical bans `(ip, source)` before clearing: a panel
        // manual ban is mirrored into the gateway guard, so summing both
        // sides' counters would double count it.
        let removed = merged_ip_ban_items(&state).len();
        state.security.clear_panel_bans();
        if let Some(manager) = state.app.try_state::<PluginManagerState>() {
            let api_keys = manager.api_keys();
            api_keys.clear_ip_bans();
            if let Err(error) = api_keys.persist_ip_bans(&state.db) {
                log::warn!(
                    "[server-http] Failed to persist cleared gateway IP bans: {error}"
                );
            }
        }
        record_panel_audit_event_with_target(
            &state,
            "security.ip_ban_removed",
            Some(&session.username),
            request_context.client_ip,
            &headers,
            "success",
            Some("all"),
            Some(json!({ "count": removed })),
        );
        let items = merged_ip_ban_items(&state);
        return json_response(
            StatusCode::OK,
            json!({ "removed": removed, "items": items }),
        );
    }
    let raw_ip = payload.ip.as_deref().map(str::trim).unwrap_or("");
    if raw_ip.is_empty() {
        return security_error_json(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "An IP address is required unless 'all' is true.",
        );
    }
    let normalized_ip = match raw_ip.parse::<IpAddr>() {
        Ok(parsed) => normalize_ip(parsed).to_string(),
        Err(_) => {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid IP address: '{raw_ip}'"),
            );
        }
    };
    let source = payload
        .source
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(source_value) = source {
        if source_value != IP_BAN_SOURCE_GATEWAY_API_KEY
            && source_value != IP_BAN_SOURCE_PANEL_LOGIN
            && source_value != IP_BAN_SOURCE_MANUAL
        {
            return security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Unsupported ban source: '{source_value}'"),
            );
        }
    }
    let count_ban_sources_for_ip = |ip: &str| -> usize {
        merged_ip_ban_items(&state)
            .into_iter()
            .filter(|entry| entry.ip == ip)
            .map(|entry| entry.source)
            .collect::<HashSet<_>>()
            .len()
    };
    let before_ban_sources = count_ban_sources_for_ip(&normalized_ip);
    if let Err(error) = state.security.remove_panel_bans(&normalized_ip, source) {
        return match error {
            PanelManualBanError::InvalidIp(raw) => security_error_json(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                format!("Invalid IP address: '{raw}'"),
            ),
            _ => security_error_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Internal server error",
            ),
        };
    }
    if source != Some(IP_BAN_SOURCE_PANEL_LOGIN) {
        // `panel_login` bans only live in panel security state. A source
        // filter (for example `manual`) removes only gateway bans with that
        // same source, so a mirrored manual ban cannot drop a
        // `gateway_api_key` automatic ban for the same IP.
        if let Some(manager) = state.app.try_state::<PluginManagerState>() {
            let api_keys = manager.api_keys();
            match api_keys.unban_ip_with_source(&normalized_ip, source) {
                Ok(true) => {
                    if let Err(error) = api_keys.persist_ip_bans(&state.db) {
                        log::warn!(
                            "[server-http] Failed to persist gateway IP unban: {error}"
                        );
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    log::warn!("[server-http] Gateway IP unban failed: {error}");
                }
            }
        }
    }
    let removed = before_ban_sources
        .saturating_sub(count_ban_sources_for_ip(&normalized_ip));
    record_panel_audit_event_with_target(
        &state,
        "security.ip_ban_removed",
        Some(&session.username),
        request_context.client_ip,
        &headers,
        "success",
        Some(&normalized_ip),
        Some(json!({ "removed": removed, "source": source })),
    );
    let items = merged_ip_ban_items(&state);
    json_response(
        StatusCode::OK,
        json!({ "removed": removed, "items": items }),
    )
}

async fn oauth_complete_url(
    State(_state): State<AppState>,
    Extension(_request_context): Extension<ClientRequestContext>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_body(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let callback_url = payload
        .get("callbackUrl")
        .or_else(|| payload.get("callback_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let Some(callback_url) = callback_url else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "callbackUrl is required",
        );
    };
    match ai_toolbox_lib::coding::oauth_relay::complete_oauth_callback_url(callback_url).await {
        Ok(_) => json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "message": "OAuth callback completed successfully.",
            }),
        ),
        Err(error) => {
            log::warn!("[server-oauth] Callback replay failed");
            json_error(StatusCode::BAD_REQUEST, "oauth_callback_failed", error)
        }
    }
}

async fn plugin_page(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
    request: Request<Body>,
) -> Response {
    let original_uri = request
        .extensions()
        .get::<OriginalUri>()
        .map(|OriginalUri(uri)| uri.clone())
        .unwrap_or_else(|| request.uri().clone());

    // The page's local service (`_magpie/service/...`) is reverse-proxied to
    // the plugin's loopback port; everything else is the page's static files.
    if let Some((token, raw_subpath)) = plugin_service_subpath(original_uri.path()) {
        return crate::plugin_service_proxy::proxy_service_request(
            state,
            request,
            token,
            raw_subpath,
        )
        .await;
    }

    let Some(plugin_manager) = state.app.try_state::<PluginManagerState>() else {
        return json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Plugin manager is not available",
        );
    };
    let raw_path = original_uri
        .path_and_query()
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| original_uri.path().to_string());
    let headers = request.headers().clone();
    let method = request.method().clone();
    let external_origin =
        plugin_page_external_origin(&state, &headers, Some(&request_context));
    let page_response = plugin_manager
        .page_server()
        .handle_http_request(method.as_str(), &raw_path, external_origin.as_deref())
        .await;
    let status =
        StatusCode::from_u16(page_response.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let content_length = page_response.body.len();
    let mut builder = Response::builder()
        .status(status)
        .header(CONTENT_TYPE, page_response.content_type)
        .header(CONTENT_LENGTH, content_length.to_string())
        .header("X-Content-Type-Options", "nosniff")
        // The URL holds the page's token: never send it as a Referer.
        .header("Referrer-Policy", "no-referrer")
        .header(CACHE_CONTROL, "no-store");
    if let Some(csp) = page_response.csp {
        builder = builder.header("Content-Security-Policy", csp);
    }
    if page_response.allow {
        builder = builder.header(ALLOW, "GET, HEAD");
    }
    let body = if method == Method::HEAD {
        Vec::new()
    } else {
        page_response.body
    };
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

/// Split a path that addresses a page's local service:
/// `/_plugin/<token>/_magpie/service` or
/// `/_plugin/<token>/_magpie/service/...` yields `(token, raw_subpath)` with
/// `raw_subpath` still percent-encoded and empty at the service root.
fn plugin_service_subpath(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/_plugin/")?;
    let (token, tail) = rest.split_once('/')?;
    if tail == "_magpie/service" {
        return Some((token, ""));
    }
    tail.strip_prefix("_magpie/service/")
        .map(|raw_subpath| (token, raw_subpath))
}

pub(crate) fn request_host_origin(
    headers: &HeaderMap,
    request_context: Option<&ClientRequestContext>,
) -> Option<String> {
    let host = headers
        .get(http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if !host
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':' | '[' | ']'))
    {
        return None;
    }
    let scheme = if request_context.is_some_and(|context| context.is_https) {
        "https"
    } else {
        "http"
    };
    Some(format!("{scheme}://{host}"))
}

pub(crate) fn plugin_page_external_origin(
    state: &AppState,
    headers: &HeaderMap,
    request_context: Option<&ClientRequestContext>,
) -> Option<String> {
    if let Some(plugin_origin) = state
        .config
        .plugin_origin
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(plugin_origin.trim_end_matches('/').to_string());
    }
    if state.config.plugin_port.is_some() {
        return request_host_origin(headers, request_context);
    }
    if let Some(public_url) = state
        .config
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(public_url.trim_end_matches('/').to_string());
    }
    request_host_origin(headers, request_context)
}

async fn fallback_handler(State(state): State<AppState>, request: Request) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let path = uri.path().to_string();
    if gateway_proxy::is_gateway_path(&path) {
        if state.single_port() {
            return gateway_proxy::proxy_request(state, request).await;
        }
        return json_error(StatusCode::NOT_FOUND, "not_found", "Not Found");
    }
    if is_reserved_panel_path(&path) {
        return json_error(StatusCode::NOT_FOUND, "not_found", "Not Found");
    }
    if path == "/" || path == "/web" {
        if method == Method::GET || method == Method::HEAD {
            return redirect_to_panel_root(&uri);
        }
        return json_error(StatusCode::NOT_FOUND, "not_found", "Not Found");
    }
    // The web panel is mounted under `/web/*`; strip the prefix before
    // serving static files or the SPA fallback.
    if let Some(stripped) = path.strip_prefix("/web") {
        if stripped.starts_with('/') {
            let headers = request.headers().clone();
            return static_files::serve_static_path(&state, &method, stripped, &headers).await;
        }
    }
    json_error(StatusCode::NOT_FOUND, "not_found", "Not Found")
}

/// Redirect `/` and `/web` to `/web/`, preserving any query string so
/// relative asset URLs resolve from the panel root.
fn redirect_to_panel_root(uri: &Uri) -> Response {
    let location = match uri.query() {
        Some(query) => format!("/web/?{query}"),
        None => "/web/".to_string(),
    };
    Response::builder()
        .status(StatusCode::FOUND)
        .header(LOCATION, location)
        .header(CONTENT_LENGTH, "0")
        .header(CACHE_CONTROL, "no-store")
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn is_reserved_panel_path(path: &str) -> bool {
    path == "/health"
        || path == "/api"
        || path.starts_with("/api/")
        || path == "/_rpc"
        || path.starts_with("/_rpc/")
        || path == "/_plugin"
        || path.starts_with("/_plugin/")
}
