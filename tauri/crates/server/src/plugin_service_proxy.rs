//! Token-scoped reverse proxy for a plugin page's local service
//! (`magpie.page.service`) in headless / Docker mode.
//!
//! A plugin page is served by the single-port server at
//! `/_plugin/<token>/`. In a browser on another computer `127.0.0.1:<service
//! port>` is the browser's computer, not the server's (in Docker, not the
//! container's), so the page's bridge points the service at
//! `_magpie/service/` under the page's token and this module forwards those
//! requests to the service on the server's loopback. It mirrors Magpie's
//! `internal/gui/pageservice.go` (`servePageService`):
//!
//! - the page token — minted only by a signed-in `/api` caller — is the
//!   credential, exactly as it is for the page's own files;
//! - a request carrying `Origin` must carry exactly `Origin: null` (what a
//!   sandboxed page's requests send), so no other site's page can drive the
//!   local service;
//! - the service's own `Content-Security-Policy` keeps its `'self'`, named
//!   for this server's origin so WebKit inside the sandboxed frame can match
//!   its fetches, and a sandbox policy is added to everything the service
//!   sends;
//! - `Set-Cookie` is dropped and `Referrer-Policy: no-referrer` keeps the
//!   token (part of the address) out of `Referer` headers;
//! - redirects to the service's own loopback address are rewritten relative
//!   to its root under the token;
//! - the server's internal listeners (gateway, panel, control API) are
//!   refused by port so a plugin cannot reach them through the page token.

use std::time::Duration;

use ai_toolbox_lib::coding::proxy_gateway::ProxyGatewayState;
use ai_toolbox_lib::plugins::page_server::PAGE_SERVICE_PATH;
use ai_toolbox_lib::plugins::PluginManagerState;
use axum::body::Body;
use axum::response::Response;
use bytes::Bytes;
use http::header::{
    ACCEPT, CACHE_CONTROL, CONNECTION, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    COOKIE, HOST, LOCATION, ORIGIN, REFERRER_POLICY, SET_COOKIE, UPGRADE,
};
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;

use crate::state::{AppState, ClientRequestContext};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SERVICE_REQUEST_BODY_BYTES: usize = 20 * 1024 * 1024;

/// Added to everything the service sends: whatever it serves runs sandboxed,
/// in an origin of its own, as the page's frame does — even opened by itself
/// in a tab on this server's origin, where the plugin's scripts would have
/// the window's cookie and its `/api`.
const PAGE_SERVICE_POLICY: &str = "sandbox allow-scripts; frame-ancestors 'self'";

/// The policy of the 502 waiting page served while the service is not up.
const SERVICE_ERROR_POLICY: &str = "sandbox allow-scripts; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'self'";

/// The waiting page: a sandboxed document refreshes only with
/// `allow-scripts`, and retries itself every two seconds while the plugin's
/// host is still starting.
const SERVICE_ERROR_PAGE: &str = r#"<!doctype html><meta charset="utf-8"><meta name="color-scheme" content="light dark"><meta http-equiv="refresh" content="2"><style>body{font:13px/1.5 system-ui,sans-serif;display:grid;place-items:center;height:90vh;margin:0;color:GrayText}</style><p>The plugin's service isn't answering yet. Trying again…</p>"#;

/// Forward `request` (already matched to a page token's `_magpie/service`
/// path) to the loopback service on the token's port.
///
/// `raw_subpath` is the percent-encoded path after `_magpie/service/`
/// (`""` for the service root).
pub(crate) async fn proxy_service_request(
    state: AppState,
    mut request: Request<Body>,
    token: &str,
    raw_subpath: &str,
) -> Response {
    let Some(plugin_manager) = state.app.try_state::<PluginManagerState>() else {
        return service_not_found();
    };
    let Some(access) = plugin_manager.page_server().resolve_route_access(token) else {
        return service_not_found();
    };
    let Some(port) = access.service_port else {
        return service_not_found();
    };
    // A plugin's page token must never open the server's own listeners: the
    // gateway takes loopback requests without a key, and the panel and
    // control API are not meant for plugin pages.
    if is_internal_port(&state, port) {
        return service_not_found();
    }
    let request_context = request
        .extensions()
        .get::<ClientRequestContext>()
        .copied();
    let external_origin = crate::http::plugin_page_external_origin(
        &state,
        request.headers(),
        request_context.as_ref(),
    );
    if !origin_is_allowed(
        request.headers(),
        access.allow_same_origin,
        external_origin.as_deref(),
    ) {
        return text_response(
            StatusCode::FORBIDDEN,
            "this is a plugin page's service: only its page asks it",
        );
    }

    let request_headers = request.headers().clone();
    let method = request.method().clone();
    let query = request
        .uri()
        .query()
        .filter(|query| !query.is_empty())
        .map(str::to_string);
    let is_upgrade = request_is_websocket_upgrade(&request_headers);
    let downstream_upgrade = if is_upgrade {
        Some(hyper::upgrade::on(&mut request))
    } else {
        None
    };

    let (_request_parts, request_body) = request.into_parts();
    let request_body_bytes = if is_upgrade {
        Bytes::new()
    } else {
        match axum::body::to_bytes(request_body, MAX_SERVICE_REQUEST_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(_) => return text_response(StatusCode::PAYLOAD_TOO_LARGE, "Payload Too Large"),
        }
    };

    // Keep the service's own percent-encoding and query: the upstream sees
    // `/{raw_subpath}?{query}`.
    let mut upstream_path = format!("/{raw_subpath}");
    if let Some(query) = query.as_deref() {
        upstream_path.push('?');
        upstream_path.push_str(query);
    }
    // How deep the request is under the service's root, for a redirect the
    // service sends to one of its own paths (Magpie pageservice.go:145).
    let up = "../".repeat(raw_subpath.matches('/').count());

    let mut outgoing = Request::builder()
        .method(method.clone())
        .uri(upstream_path.as_str());
    let connection_tokens = connection_header_tokens(&request_headers);
    for (name, value) in request_headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        // Host is the service's own (its DNS-rebinding check wants it); the
        // window's cookie is taken off; Origin goes as it came (`null` from
        // the page's sandboxed frame).
        if lower == HOST.as_str() || lower == COOKIE.as_str() || lower == CONTENT_LENGTH.as_str()
        {
            continue;
        }
        if !is_upgrade
            && (is_hop_by_hop_header(&lower)
                || connection_tokens.iter().any(|token| token == &lower))
        {
            continue;
        }
        outgoing = outgoing.header(name.clone(), value.clone());
    }
    let loopback_host = format!("127.0.0.1:{port}");
    outgoing = outgoing.header(HOST, loopback_host.clone());
    if !is_upgrade {
        outgoing = outgoing.header(CONTENT_LENGTH, request_body_bytes.len().to_string());
    }
    let outgoing = match outgoing.body(http_body_util::Full::new(request_body_bytes)) {
        Ok(outgoing) => outgoing,
        Err(_) => return text_response(StatusCode::BAD_REQUEST, "Bad Request"),
    };

    // Dial the service on loopback directly — never through HTTP_PROXY /
    // HTTPS_PROXY, which would send a plugin's private traffic off the host.
    let stream = match tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            log::warn!("[server-plugin-service] connect to {loopback_host} failed: {error}");
            return service_unavailable_response(&method, raw_subpath, &request_headers);
        }
        Err(_) => {
            log::warn!("[server-plugin-service] connect to {loopback_host} timed out");
            return service_unavailable_response(&method, raw_subpath, &request_headers);
        }
    };
    let _ = stream.set_nodelay(true);
    let io = TokioIo::new(stream);
    let (mut sender, connection) = match tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        hyper::client::conn::http1::handshake(io),
    )
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            log::warn!("[server-plugin-service] HTTP handshake with {loopback_host} failed: {error}");
            return service_unavailable_response(&method, raw_subpath, &request_headers);
        }
        Err(_) => {
            log::warn!("[server-plugin-service] HTTP handshake with {loopback_host} timed out");
            return service_unavailable_response(&method, raw_subpath, &request_headers);
        }
    };
    tokio::spawn(async move {
        if let Err(error) = connection.with_upgrades().await {
            log::debug!("[server-plugin-service] upstream connection ended: {error}");
        }
    });

    let mut upstream_response = match sender.send_request(outgoing).await {
        Ok(response) => response,
        Err(error) => {
            log::warn!("[server-plugin-service] request to {loopback_host} failed: {error}");
            return service_unavailable_response(&method, raw_subpath, &request_headers);
        }
    };

    if upstream_response.status() == StatusCode::SWITCHING_PROTOCOLS {
        let Some(downstream_upgrade) = downstream_upgrade else {
            return service_unavailable_response(&method, raw_subpath, &request_headers);
        };
        let upstream_upgrade = hyper::upgrade::on(&mut upstream_response);
        let response = build_upgrade_response(upstream_response.status(), upstream_response.headers());
        let mut shutdown_receiver = state.shutdown_receiver();
        tokio::spawn(async move {
            let (downstream, upstream) =
                match tokio::try_join!(downstream_upgrade, upstream_upgrade) {
                    Ok(pair) => pair,
                    Err(error) => {
                        log::debug!("[server-plugin-service] WebSocket upgrade failed: {error}");
                        return;
                    }
                };
            let mut downstream = TokioIo::new(downstream);
            let mut upstream = TokioIo::new(upstream);
            tokio::select! {
                result = tokio::io::copy_bidirectional(&mut downstream, &mut upstream) => {
                    if let Err(error) = result {
                        log::debug!("[server-plugin-service] WebSocket relay ended: {error}");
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

    let self_sources = service_self_sources(
        &state,
        &request_headers,
        token,
        external_origin.as_deref(),
    );
    let (response_parts, response_body) = upstream_response.into_parts();
    // nginx in front holds an event stream back until it ends unless told not
    // to.
    let is_event_stream = response_parts
        .headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream"));
    let response_connection_tokens = connection_header_tokens(&response_parts.headers);

    let mut response = Response::new(Body::from_stream(response_body.into_data_stream()));
    *response.status_mut() = response_parts.status;
    let headers = response.headers_mut();
    for name in response_parts.headers.keys() {
        let lower = name.as_str().to_ascii_lowercase();
        if lower == SET_COOKIE.as_str()
            || is_hop_by_hop_header(&lower)
            || response_connection_tokens.iter().any(|token| token == &lower)
        {
            continue;
        }
        if lower == CONTENT_SECURITY_POLICY.as_str() {
            for value in response_parts.headers.get_all(name).iter() {
                let rewritten = match value.to_str() {
                    Ok(policy) => HeaderValue::from_str(&service_self(policy, &self_sources)).ok(),
                    Err(_) => Some(value.clone()),
                };
                if let Some(rewritten) = rewritten {
                    headers.append(name.clone(), rewritten);
                }
            }
            continue;
        }
        if lower == LOCATION.as_str() {
            for value in response_parts.headers.get_all(name).iter() {
                let rewritten = match value.to_str() {
                    Ok(location) => {
                        HeaderValue::from_str(&service_location(location, port, &up)).ok()
                    }
                    Err(_) => Some(value.clone()),
                };
                if let Some(rewritten) = rewritten {
                    headers.append(name.clone(), rewritten);
                }
            }
            continue;
        }
        for value in response_parts.headers.get_all(name).iter() {
            headers.append(name.clone(), value.clone());
        }
    }
    let service_policy = page_service_policy(
        access.allow_same_origin,
        access.panel_frame_ancestor.as_deref(),
    );
    headers.append(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&service_policy)
            .unwrap_or_else(|_| HeaderValue::from_static(PAGE_SERVICE_POLICY)),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if is_event_stream {
        headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    }
    response
}

fn page_service_policy(allow_same_origin: bool, panel_frame_ancestor: Option<&str>) -> String {
    if !allow_same_origin {
        return PAGE_SERVICE_POLICY.to_string();
    }
    let mut policy = String::from("sandbox allow-scripts allow-same-origin; frame-ancestors 'self'");
    if let Some(panel) = panel_frame_ancestor
        .map(str::trim)
        .filter(|panel| !panel.is_empty())
    {
        policy.push(' ');
        policy.push_str(panel.trim_end_matches('/'));
    }
    policy
}

fn origin_is_allowed(
    headers: &HeaderMap,
    allow_same_origin: bool,
    plugin_origin: Option<&str>,
) -> bool {
    let mut origins = headers.get_all(ORIGIN).iter();
    match origins.next() {
        None => true,
        Some(value) if value.as_bytes() == b"null" => origins.next().is_none(),
        Some(value) if allow_same_origin => {
            origins.next().is_none()
                && value
                    .to_str()
                    .ok()
                    .map(str::trim)
                    .zip(plugin_origin.map(|origin| origin.trim_end_matches('/')))
                    .is_some_and(|(origin, expected)| {
                        !expected.is_empty() && origin.eq_ignore_ascii_case(expected)
                    })
        }
        Some(_) => false,
    }
}

fn is_internal_port(state: &AppState, port: u16) -> bool {
    if port == state.config.gateway_port
        || port == state.config.effective_panel_port()
        || state.config.plugin_port == Some(port)
    {
        return true;
    }
    if state
        .app
        .try_state::<ProxyGatewayState>()
        .and_then(|gateway| gateway.active_listen_addr())
        .is_some_and(|address| address.port() == port)
    {
        return true;
    }
    ai_toolbox_lib::control_api::server::running_port() == Some(port)
}

fn request_is_websocket_upgrade(headers: &HeaderMap) -> bool {
    let has_upgrade_websocket = headers
        .get(UPGRADE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("websocket"));
    let has_websocket_key = headers.contains_key("sec-websocket-key");
    has_upgrade_websocket || has_websocket_key
}

fn connection_header_tokens(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// `policy`, a `Content-Security-Policy` the page's service sent, with every
/// `'self'` followed by `self_sources`: the service's root under this server,
/// named with its scheme. To the service, `'self'` is all of
/// `127.0.0.1:<port>`, which is that root here; but what it sends runs
/// sandboxed in an opaque origin, and WebKit doesn't match a fetch to `'self'`
/// there (Magpie pageservice.go:42-86). `connect-src` and `default-src` also
/// get the `ws://` / `wss://` forms, for a WebSocket, which `'self'` covers
/// and an `http(s)` source doesn't. `'self'` stays, so nothing a browser
/// allowed before is taken away, and each directive expands it once.
pub(crate) fn service_self(policy: &str, self_sources: &[String]) -> String {
    let mut directives: Vec<String> = policy.split(';').map(str::to_string).collect();
    for index in 0..directives.len() {
        let replacement = {
            let fields: Vec<&str> = directives[index].split_whitespace().collect();
            if fields.len() < 2 {
                None
            } else {
                let mut additions: Vec<String> = self_sources.to_vec();
                if fields[0].eq_ignore_ascii_case("connect-src")
                    || fields[0].eq_ignore_ascii_case("default-src")
                {
                    for source in self_sources {
                        if let Some(rest) = source.strip_prefix("http") {
                            additions.push(format!("ws{rest}"));
                        }
                    }
                }
                let mut output: Vec<&str> = Vec::with_capacity(fields.len() + additions.len());
                output.push(fields[0]);
                let mut named = false;
                for source in &fields[1..] {
                    output.push(source);
                    if source.eq_ignore_ascii_case("'self'") && !named {
                        output.extend(additions.iter().map(String::as_str));
                        named = true;
                    }
                }
                if named {
                    let joined = format!(" {}", output.join(" "));
                    Some(if index == 0 {
                        joined[1..].to_string()
                    } else {
                        joined
                    })
                } else {
                    None
                }
            }
        };
        if let Some(replacement) = replacement {
            directives[index] = replacement;
        }
    }
    directives.join(";")
}

/// `location`, a redirect the service on `port` sent, made to go through this
/// server: one to the service's own loopback address, or to a path of its
/// own, becomes that path under the service's root, reached from a request
/// `up` levels below it; one to anywhere else is left alone (Magpie
/// pageservice.go:208-235).
pub(crate) fn service_location(location: &str, port: u16, up: &str) -> String {
    if location.is_empty() {
        return String::new();
    }
    let parsed = if let Ok(url) = reqwest::Url::parse(location) {
        let own = url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1") | Some("localhost"))
            && url.port() == Some(port);
        if !own {
            return location.to_string();
        }
        url
    } else if location.starts_with('/') && !location.starts_with("//") {
        // An absolute path on the service's root; parse against a throwaway
        // base so percent-encoding matches URL semantics.
        let base = reqwest::Url::parse("http://service.invalid/")
            .expect("the static base URL must parse");
        match base.join(location) {
            Ok(url) => url,
            Err(_) => return location.to_string(),
        }
    } else {
        // Relative to the request already, or not a URL we rewrite.
        return location.to_string();
    };

    let path = parsed.path().strip_prefix('/').unwrap_or(parsed.path());
    let mut relative = format!("{up}{path}");
    if relative.is_empty() {
        relative.push_str("./");
    }
    if let Some(query) = parsed.query().filter(|query| !query.is_empty()) {
        relative.push('?');
        relative.push_str(query);
    }
    if let Some(fragment) = parsed.fragment().filter(|fragment| !fragment.is_empty()) {
        relative.push('#');
        relative.push_str(fragment);
    }
    relative
}

/// The scheme-named roots of the service under this server, for
/// [`service_self`]: `https://<host>/_plugin/<token>/_magpie/service/` and
/// `http://...` for the configured public URL and the request's valid `Host`.
/// Both schemes are named because a browser's page may come through a
/// reverse proxy that terminates TLS before this server, and nothing here
/// says which the browser used.
fn service_self_sources(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    plugin_origin: Option<&str>,
) -> Vec<String> {
    let path = format!("/_plugin/{token}/{PAGE_SERVICE_PATH}");
    let mut hosts: Vec<String> = Vec::new();
    if let Some(host) = plugin_origin.and_then(public_url_host) {
        push_valid_host(&mut hosts, host);
    }
    if let Some(public_url) = state
        .config
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(host) = public_url_host(public_url) {
            push_valid_host(&mut hosts, host);
        }
    }
    if let Some(host) = headers.get(HOST).and_then(|value| value.to_str().ok()) {
        push_valid_host(&mut hosts, host);
    }
    let mut sources = Vec::new();
    for host in hosts {
        for scheme in ["https", "http"] {
            let source = format!("{scheme}://{host}{path}");
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
    }
    sources
}

fn public_url_host(public_url: &str) -> Option<&str> {
    let (scheme, rest) = public_url.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return None;
    }
    let host = rest.split('/').next().unwrap_or_default().trim();
    (!host.is_empty()).then_some(host)
}

fn push_valid_host(hosts: &mut Vec<String>, host: &str) {
    let host = host.trim().to_ascii_lowercase();
    if host_is_valid(&host) && !hosts.contains(&host) {
        hosts.push(host);
    }
}

fn host_is_valid(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':' | '[' | ']'))
}

/// Build the 502 response: a self-refreshing waiting page for a browser
/// navigation (GET of the service root, or an HTML-accepting GET), a plain
/// text 502 otherwise. Both carry the sandbox policy, `no-referrer` and
/// `no-store`.
fn service_unavailable_response(
    method: &Method,
    raw_subpath: &str,
    request_headers: &HeaderMap,
) -> Response {
    let accepts_html = request_headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| value.to_ascii_lowercase().contains("text/html"));
    let wants_waiting_page = *method == Method::GET && (raw_subpath.is_empty() || accepts_html);
    let (content_type, body) = if wants_waiting_page {
        ("text/html; charset=utf-8", SERVICE_ERROR_PAGE)
    } else {
        (
            "text/plain; charset=utf-8",
            "the plugin's service isn't answering",
        )
    };
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::BAD_GATEWAY;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&body.len().to_string()).expect("content length is a valid header"),
    );
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SERVICE_ERROR_POLICY),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn text_response(status: StatusCode, body: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&body.len().to_string()).expect("content length is a valid header"),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn service_not_found() -> Response {
    text_response(StatusCode::NOT_FOUND, "Not Found")
}

fn build_upgrade_response(status: StatusCode, headers: &HeaderMap) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    for (name, value) in headers.iter() {
        let lower = name.as_str().to_ascii_lowercase();
        if lower == "content-length"
            || lower == "transfer-encoding"
            || lower == SET_COOKIE.as_str()
        {
            continue;
        }
        response.headers_mut().append(name.clone(), value.clone());
    }
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn self_sources() -> Vec<String> {
        vec![
            "https://toolbox.example.com/_plugin/tok/_magpie/service/".to_string(),
            "http://toolbox.example.com/_plugin/tok/_magpie/service/".to_string(),
        ]
    }

    #[test]
    fn service_self_expands_self_with_http_and_ws_sources() {
        let policy = "default-src 'self'; connect-src 'self'; img-src 'self' data:; script-src https://cdn.example";
        let out = service_self(policy, &self_sources());
        let https = "https://toolbox.example.com/_plugin/tok/_magpie/service/";
        let http = "http://toolbox.example.com/_plugin/tok/_magpie/service/";
        let wss = "wss://toolbox.example.com/_plugin/tok/_magpie/service/";
        let ws = "ws://toolbox.example.com/_plugin/tok/_magpie/service/";
        assert_eq!(
            out,
            format!(
                "default-src 'self' {https} {http} {wss} {ws}; connect-src 'self' {https} {http} {wss} {ws}; img-src 'self' {https} {http} data:; script-src https://cdn.example"
            )
        );
    }

    #[test]
    fn service_self_is_case_insensitive_and_expands_self_once_per_directive() {
        let policy = "Connect-Src 'SELF' 'self' https://cdn.example; IMG-SRC 'self' 'self'";
        let out = service_self(policy, &self_sources());
        let https = "https://toolbox.example.com/_plugin/tok/_magpie/service/";
        let http = "http://toolbox.example.com/_plugin/tok/_magpie/service/";
        let wss = "wss://toolbox.example.com/_plugin/tok/_magpie/service/";
        let ws = "ws://toolbox.example.com/_plugin/tok/_magpie/service/";
        assert_eq!(
            out,
            format!(
                "Connect-Src 'SELF' {https} {http} {wss} {ws} 'self' https://cdn.example; IMG-SRC 'self' {https} {http} 'self'"
            )
        );
    }

    #[test]
    fn service_self_leaves_directives_without_self_alone() {
        let policy = "upgrade-insecure-requests; script-src https://cdn.example; frame-src 'none'";
        assert_eq!(service_self(policy, &self_sources()), policy);
    }

    #[test]
    fn service_self_without_sources_keeps_the_policy_meaning() {
        assert_eq!(service_self("default-src 'self'", &[]), "default-src 'self'");
        assert_eq!(
            service_self("default-src 'none'; img-src 'self'", &[]),
            "default-src 'none'; img-src 'self'"
        );
        assert_eq!(service_self("", &self_sources()), "");
    }

    #[test]
    fn service_self_only_clones_http_sources_for_websockets() {
        let sources = vec![
            "https://toolbox.example.com/_plugin/tok/_magpie/service/".to_string(),
            "tauri://localhost/path/".to_string(),
        ];
        let out = service_self("connect-src 'self'", &sources);
        assert_eq!(
            out,
            "connect-src 'self' https://toolbox.example.com/_plugin/tok/_magpie/service/ \
             tauri://localhost/path/ wss://toolbox.example.com/_plugin/tok/_magpie/service/"
        );
    }

    #[test]
    fn service_location_rewrites_the_services_own_redirects() {
        assert_eq!(
            service_location("http://127.0.0.1:4000/", 4000, ""),
            "./"
        );
        assert_eq!(
            service_location("http://127.0.0.1:4000/", 4000, "../"),
            "../"
        );
        assert_eq!(
            service_location("http://127.0.0.1:4000/next?x=1#top", 4000, ""),
            "next?x=1#top"
        );
        assert_eq!(
            service_location("http://127.0.0.1:4000/next?x=1#top", 4000, "../"),
            "../next?x=1#top"
        );
        assert_eq!(
            service_location("http://localhost:4000/a/b", 4000, ""),
            "a/b"
        );
        assert_eq!(
            service_location("http://127.0.0.1:4000/a%20b", 4000, ""),
            "a%20b"
        );
        assert_eq!(
            service_location("http://127.0.0.1:4000", 4000, ""),
            "./"
        );
    }

    #[test]
    fn service_location_rewrites_absolute_paths() {
        assert_eq!(
            service_location("/dashboard?tab=2", 4000, ""),
            "dashboard?tab=2"
        );
        assert_eq!(
            service_location("/dashboard?tab=2", 4000, "../../"),
            "../../dashboard?tab=2"
        );
        assert_eq!(service_location("/", 4000, ""), "./");
        assert_eq!(service_location("/", 4000, "../"), "../");
    }

    #[test]
    fn service_location_leaves_other_locations_alone() {
        for location in [
            "https://example.com/login",
            "http://127.0.0.1:9999/other",
            "http://localhost:9999/other",
            "https://127.0.0.1:4000/secure",
            "//evil.example/path",
            "next",
            "../peer",
            "?q=1",
            "#frag",
            "",
            "mailto:user@example.com",
        ] {
            assert_eq!(
                service_location(location, 4000, "../"),
                location,
                "{location}"
            );
        }
    }

    #[test]
    fn origin_must_be_absent_or_exactly_null() {
        let mut headers = HeaderMap::new();
        assert!(origin_is_allowed(&headers, false, None));
        headers.insert(ORIGIN, HeaderValue::from_static("null"));
        assert!(origin_is_allowed(&headers, false, None));
        headers.insert(ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(!origin_is_allowed(&headers, false, None));
        let mut headers = HeaderMap::new();
        headers.append(ORIGIN, HeaderValue::from_static("null"));
        headers.append(ORIGIN, HeaderValue::from_static("null"));
        assert!(!origin_is_allowed(&headers, false, None));
    }

    #[test]
    fn same_origin_policy_accepts_null_or_exact_plugin_origin() {
        let mut headers = HeaderMap::new();
        assert!(origin_is_allowed(&headers, true, Some("https://plugin.example.com")));
        headers.insert(ORIGIN, HeaderValue::from_static("null"));
        assert!(origin_is_allowed(&headers, true, Some("https://plugin.example.com")));
        headers.insert(
            ORIGIN,
            HeaderValue::from_static("https://plugin.example.com"),
        );
        assert!(origin_is_allowed(&headers, true, Some("https://plugin.example.com")));
        headers.insert(
            ORIGIN,
            HeaderValue::from_static("https://panel.example.com"),
        );
        assert!(!origin_is_allowed(&headers, true, Some("https://plugin.example.com")));
        headers.insert(ORIGIN, HeaderValue::from_static("https://evil.example"));
        assert!(!origin_is_allowed(&headers, true, Some("https://plugin.example.com")));
        assert!(!origin_is_allowed(&headers, true, None));
        let mut duplicate = HeaderMap::new();
        duplicate.append(
            ORIGIN,
            HeaderValue::from_static("https://plugin.example.com"),
        );
        duplicate.append(
            ORIGIN,
            HeaderValue::from_static("https://plugin.example.com"),
        );
        assert!(!origin_is_allowed(
            &duplicate,
            true,
            Some("https://plugin.example.com")
        ));
    }

    #[test]
    fn page_service_policy_allows_same_origin_only_when_enabled() {
        assert_eq!(
            page_service_policy(false, Some("https://panel.example.com")),
            "sandbox allow-scripts; frame-ancestors 'self'"
        );
        assert_eq!(
            page_service_policy(true, Some("https://panel.example.com")),
            "sandbox allow-scripts allow-same-origin; frame-ancestors 'self' https://panel.example.com"
        );
        assert_eq!(
            page_service_policy(true, None),
            "sandbox allow-scripts allow-same-origin; frame-ancestors 'self'"
        );
    }

    #[test]
    fn self_sources_use_public_url_and_valid_hosts() {
        // Pure helpers: URL host extraction and host validation.
        assert_eq!(
            public_url_host("https://toolbox.example.com/"),
            Some("toolbox.example.com")
        );
        assert_eq!(
            public_url_host("http://panel.example.com:8443/sub"),
            Some("panel.example.com:8443")
        );
        assert_eq!(public_url_host("ftp://toolbox.example.com"), None);
        assert_eq!(public_url_host("toolbox.example.com"), None);
        assert!(host_is_valid("toolbox.example.com"));
        assert!(host_is_valid("[::1]:8443"));
        assert!(!host_is_valid("evil.example/path"));
        assert!(!host_is_valid("evil.example\""));
        assert!(!host_is_valid(""));
    }
}
