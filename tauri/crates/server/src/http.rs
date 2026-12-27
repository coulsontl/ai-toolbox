//! Axum router, request context middleware and panel/OAuth/plugin handlers.

use std::net::SocketAddr;

use ai_toolbox_lib::coding::proxy_gateway::ProxyGatewayState;
use ai_toolbox_lib::plugins::PluginManagerState;
use axum::body::Body;
use axum::extract::{
    ConnectInfo, DefaultBodyLimit, Extension, OriginalUri, Request, State,
};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use bytes::Bytes;
use http::header::{
    ALLOW, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER,
    SET_COOKIE,
};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use serde_json::{json, Value};

use crate::auth::{
    build_clear_cookie, build_session_cookie, extract_refresh_token, AuthenticatedSession,
    ChangePasswordOutcome, LoginOutcome, RefreshOutcome, SetupOutcome,
};
use crate::gateway_proxy;
use crate::rpc_http;
use crate::static_files;
use crate::state::{AppState, ClientRequestContext};

pub fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/_rpc/invoke/{command}", post(rpc_http::invoke_command))
        .route("/_rpc/events", get(rpc_http::events))
        .route("/_rpc/upload", post(rpc_http::upload))
        .route("/_rpc/download", get(rpc_http::download))
        .route("/_rpc/asset", get(rpc_http::asset))
        .route("/api/oauth/complete-url", post(oauth_complete_url))
        .route("/api/panel/change-password", post(change_password))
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
    match state.auth.setup_admin(username, password) {
        Ok(SetupOutcome::Issued(session)) => {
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
        Ok(SetupOutcome::AlreadyInitialized) => json_error(
            StatusCode::CONFLICT,
            "already_initialized",
            "Panel admin account already exists",
        ),
        Ok(SetupOutcome::InvalidInput(message)) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        Err(error) => log_internal_error("failed to initialize panel admin", &error),
    }
}

async fn panel_login(
    State(state): State<AppState>,
    Extension(request_context): Extension<ClientRequestContext>,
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
    match state
        .auth
        .login(request_context.client_ip, username, password)
    {
        Ok(LoginOutcome::Issued(session)) => {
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
        Ok(LoginOutcome::InvalidCredentials) => json_error(
            StatusCode::UNAUTHORIZED,
            "invalid_credentials",
            "Invalid username or password",
        ),
        Ok(LoginOutcome::Locked { retry_after_secs }) => json_error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "Too many failed login attempts. Try again later.",
            retry_after_secs,
        ),
        Ok(LoginOutcome::NotInitialized) => json_error(
            StatusCode::BAD_REQUEST,
            "not_initialized",
            "Panel admin account is not initialized",
        ),
        Ok(LoginOutcome::InvalidInput(message)) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        Err(error) => log_internal_error("panel login failed", &error),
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
    let response = match state.auth.logout(&headers) {
        Ok(()) => json_response(StatusCode::OK, json!({ "ok": true })),
        Err(error) => log_internal_error("panel logout failed", &error),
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
    match state.auth.change_password(
        request_context.client_ip,
        &session,
        current_password,
        new_password,
    ) {
        Ok(ChangePasswordOutcome::Changed) => {
            json_response(StatusCode::OK, json!({ "ok": true, "changed": true }))
        }
        Ok(ChangePasswordOutcome::InvalidCurrentPassword) => json_error(
            StatusCode::BAD_REQUEST,
            "invalid_current_password",
            "Current password is incorrect",
        ),
        Ok(ChangePasswordOutcome::Locked { retry_after_secs }) => json_error_with_retry(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_attempts",
            "Too many failed attempts. Try again later.",
            retry_after_secs,
        ),
        Ok(ChangePasswordOutcome::InvalidInput(message)) => {
            json_error(StatusCode::BAD_REQUEST, "invalid_input", message)
        }
        Ok(ChangePasswordOutcome::NotInitialized) => json_error(
            StatusCode::BAD_REQUEST,
            "not_initialized",
            "Panel admin account is not initialized",
        ),
        Err(error) => log_internal_error("change password failed", &error),
    }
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
    let headers = request.headers().clone();
    static_files::serve_static(&state, &method, &uri, &headers).await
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
