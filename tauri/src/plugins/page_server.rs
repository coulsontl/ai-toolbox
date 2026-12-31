//! On-demand, token-scoped static HTTP server for plugin pages.
//!
//! Nothing here runs until the first page is opened: [`PluginPageServer`]
//! binds `127.0.0.1:0` lazily, then serves only the folder of a page's entry
//! file, under a 32-character token minted for one `(plugin_id, page_id)`.
//! Disabling or uninstalling a plugin revokes its tokens; opening the page
//! again mints a new one.
//!
//! The server is intentionally tiny: one request per connection, GET/HEAD
//! only, no keep-alive, no directory listings, and a canonicalized path check
//! on every file so `..`, backslashes and symlinks cannot leave the page's
//! own folder.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::db::SqliteDbState;

use super::store;
use super::types::{
    normalize_http_origin, normalize_page_csp_source, PluginPageCspManifest,
    MAX_PAGE_CSP_SOURCES_PER_DIRECTIVE,
};

const HEADLESS_ISOLATION_REASON: &str =
    "Configure AI_TOOLBOX_PLUGIN_PORT or an isolated AI_TOOLBOX_PLUGIN_ORIGIN to enable allow-same-origin in headless mode";

tokio::task_local! {
    static REQUEST_ORIGIN: Option<String>;
}

/// Run one async operation with the browser-visible origin of the incoming
/// request available to page-session builders.
pub async fn with_request_origin<F>(origin: Option<String>, future: F) -> F::Output
where
    F: std::future::Future,
{
    REQUEST_ORIGIN.scope(origin, future).await
}

/// The origin of the request currently executing, when available.
pub fn current_request_origin() -> Option<String> {
    REQUEST_ORIGIN
        .try_with(|origin| origin.clone())
        .ok()
        .flatten()
        .map(|origin| origin.trim().trim_end_matches('/').to_string())
        .filter(|origin| !origin.is_empty())
}

/// Where a page loads the bridge from, relative to its own address.
pub const PAGE_BRIDGE_PATH: &str = "_magpie/bridge.js";
/// The bridge embedded into the binary and served beside every page.
pub const PAGE_BRIDGE_JS: &str = include_str!("page_bridge.js");
/// Where a page's local service (`magpie.page.service`) lives under the
/// page's token, relative to the page root:
/// `/_plugin/<token>/_magpie/service/...`. Mirrors Magpie's
/// `pageservice.go` `pageServicePath`: headless builds point the page's
/// bridge here so the single-port server reverse-proxies the loopback
/// service, since a browser's `127.0.0.1` is not the Docker container.
pub const PAGE_SERVICE_PATH: &str = "_magpie/service/";

const PAGE_PREFIX: &str = "/_plugin/";
const TOKEN_LENGTH: usize = 32;
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(15);

struct PageRoute {
    plugin_id: String,
    page_id: String,
    /// Canonical directory the entry file lives in; every request resolves
    /// inside it.
    root: PathBuf,
    /// Entry file name relative to `root`.
    entry_file: String,
    service_port: Option<u16>,
    external_csp: Option<PluginPageCspManifest>,
    allow_same_origin: bool,
    panel_frame_ancestor: Option<String>,
}

/// Runtime origin configuration for headless builds. Desktop builds keep the
/// default (`headless: false`) and always serve isolated loopback pages.
#[derive(Clone, Debug, Default)]
pub struct PluginOriginConfig {
    pub headless: bool,
    pub plugin_origin: Option<String>,
    pub plugin_port: Option<u16>,
    pub panel_origin: Option<String>,
}

/// Policy fields the headless service proxy needs for one live page token.
#[derive(Clone, Debug)]
pub struct PageRouteAccess {
    pub service_port: Option<u16>,
    pub allow_same_origin: bool,
    pub panel_frame_ancestor: Option<String>,
}

#[derive(Default)]
struct PageServerState {
    address: Option<SocketAddr>,
    routes: HashMap<String, Arc<PageRoute>>,
}

/// One process-wide page server shared by every plugin.
pub struct PluginPageServer {
    state: Mutex<PageServerState>,
    origin_config: Mutex<PluginOriginConfig>,
    secret: [u8; 32],
    random: SystemRandom,
}

impl Default for PluginPageServer {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginPageServer {
    pub fn new() -> Self {
        let random = SystemRandom::new();
        let mut secret = [0u8; 32];
        random
            .fill(&mut secret)
            .expect("the system random source must provide the page server secret");
        Self {
            state: Mutex::new(PageServerState::default()),
            origin_config: Mutex::new(PluginOriginConfig::default()),
            secret,
            random,
        }
    }

    /// Replace the runtime origin configuration (used by the headless server).
    pub fn set_origin_config(&self, config: PluginOriginConfig) {
        *self.origin_config.lock().unwrap() = config;
    }

    /// Configure the headless origin settings.
    pub fn set_headless_origin_config(
        &self,
        plugin_port: Option<u16>,
        plugin_origin: Option<String>,
        panel_origin: Option<String>,
    ) {
        self.set_origin_config(PluginOriginConfig {
            headless: true,
            plugin_port,
            plugin_origin: plugin_origin
                .map(|origin| origin.trim().trim_end_matches('/').to_string())
                .filter(|origin| !origin.is_empty()),
            panel_origin: panel_origin
                .map(|origin| origin.trim().trim_end_matches('/').to_string())
                .filter(|origin| !origin.is_empty()),
        });
    }

    pub fn origin_config(&self) -> PluginOriginConfig {
        self.origin_config.lock().unwrap().clone()
    }

    /// Whether this server has been configured for headless operation.
    pub fn is_headless_configured(&self) -> bool {
        self.origin_config.lock().unwrap().headless
    }

    /// Whether plugin pages are served from an origin isolated from the host
    /// panel, plus the reason when they are not.
    pub fn is_isolated_origin(&self) -> (bool, Option<String>) {
        let config = self.origin_config();
        if !config.headless {
            return (true, None);
        }
        if config.plugin_port.is_some() {
            return (true, None);
        }
        let plugin_origin = config
            .plugin_origin
            .as_deref()
            .map(str::trim)
            .filter(|origin| !origin.is_empty())
            .map(|origin| {
                normalize_http_origin(origin)
                    .unwrap_or_else(|| origin.trim_end_matches('/').to_string())
            });
        if let Some(plugin_origin) = plugin_origin {
            let panel_origin = config
                .panel_origin
                .clone()
                .or_else(current_request_origin)
                .map(|origin| {
                    normalize_http_origin(&origin)
                        .unwrap_or_else(|| origin.trim_end_matches('/').to_string())
                });
            let same_as_panel = panel_origin
                .as_deref()
                .is_some_and(|panel| panel.eq_ignore_ascii_case(&plugin_origin));
            if !same_as_panel {
                return (true, None);
            }
        }
        (false, Some(HEADLESS_ISOLATION_REASON.to_string()))
    }

    /// Resolve the browser-visible origin plugin pages are served from.
    ///
    /// In headless mode an explicit `plugin_origin` wins; otherwise a
    /// configured `plugin_port` is combined with the request/panel host.
    pub fn resolve_plugin_origin(&self, request_origin: Option<&str>) -> Option<String> {
        let config = self.origin_config();
        if !config.headless {
            return None;
        }
        if let Some(origin) = config
            .plugin_origin
            .as_deref()
            .map(str::trim)
            .filter(|origin| !origin.is_empty())
        {
            return Some(
                normalize_http_origin(origin)
                    .unwrap_or_else(|| origin.trim_end_matches('/').to_string()),
            );
        }
        let port = config.plugin_port?;
        let base = request_origin
            .map(str::trim)
            .filter(|origin| !origin.is_empty())
            .map(str::to_string)
            .or(config.panel_origin)?;
        let parsed = url::Url::parse(&base).ok()?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let host = match parsed.host()? {
            url::Host::Ipv6(ip) => format!("[{}]", ip),
            url::Host::Ipv4(ip) => ip.to_string(),
            url::Host::Domain(domain) => domain.to_ascii_lowercase(),
        };
        let default_port = if parsed.scheme() == "http" { 80 } else { 443 };
        if port == default_port {
            Some(format!("{}://{}", parsed.scheme(), host))
        } else {
            Some(format!("{}://{}:{}", parsed.scheme(), host, port))
        }
    }

    /// Resolve the host panel origin that may frame a headless plugin page.
    pub fn resolve_panel_origin(&self, request_origin: Option<&str>) -> Option<String> {
        let config = self.origin_config();
        let candidate = config
            .panel_origin
            .or_else(|| request_origin.map(str::to_string))?;
        let candidate = candidate.trim();
        if candidate.is_empty() {
            return None;
        }
        Some(
            normalize_http_origin(candidate)
                .unwrap_or_else(|| candidate.trim_end_matches('/').to_string()),
        )
    }

    /// Bind the loopback listener on first use and start the accept loop.
    pub async fn ensure_started(self: &Arc<Self>) -> Result<SocketAddr, String> {
        if let Some(address) = self.state.lock().unwrap().address {
            return Ok(address);
        }

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| format!("Failed to start the plugin page server: {error}"))?;
        let address = listener
            .local_addr()
            .map_err(|error| format!("Failed to read the plugin page server address: {error}"))?;
        {
            let mut state = self.state.lock().unwrap();
            if let Some(existing) = state.address {
                // Another caller won the race; drop this listener.
                return Ok(existing);
            }
            state.address = Some(address);
        }

        let server = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _peer)) => {
                        let server = Arc::clone(&server);
                        tokio::spawn(async move {
                            server.serve_connection(stream).await;
                        });
                    }
                    Err(error) => {
                        log::warn!("plugin page server accept failed: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        });

        Ok(address)
    }

    /// Mint a token for one page. The entry file must exist, be HTML, and its
    /// parent folder becomes the only directory the token can read.
    pub fn register_page(
        &self,
        plugin_id: &str,
        page_id: &str,
        entry_file: &Path,
        service_port: Option<u16>,
    ) -> Result<String, String> {
        self.register_page_with_policy(plugin_id, page_id, entry_file, service_port, None, false, None)
    }

    /// Mint a token for one page with its effective CSP and sandbox policy.
    pub fn register_page_with_policy(
        &self,
        plugin_id: &str,
        page_id: &str,
        entry_file: &Path,
        service_port: Option<u16>,
        external_csp: Option<PluginPageCspManifest>,
        allow_same_origin: bool,
        panel_frame_ancestor: Option<String>,
    ) -> Result<String, String> {
        let entry = std::fs::canonicalize(entry_file).map_err(|error| {
            format!(
                "Failed to resolve plugin page '{}': {error}",
                entry_file.display()
            )
        })?;
        let metadata = std::fs::metadata(&entry).map_err(|error| {
            format!("Failed to read plugin page '{}': {error}", entry.display())
        })?;
        if !metadata.is_file() {
            return Err(format!("'{}' is not a file", entry.display()));
        }
        if !is_html(&entry) {
            return Err(format!(
                "'{}' is not an .html or .htm page",
                entry.display()
            ));
        }
        let root = entry
            .parent()
            .ok_or_else(|| format!("'{}' has no parent folder", entry.display()))?
            .to_path_buf();
        let entry_file = entry
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .ok_or_else(|| format!("'{}' has no file name", entry.display()))?;

        let token = self.new_token(plugin_id, page_id)?;
        let route = Arc::new(PageRoute {
            plugin_id: plugin_id.to_string(),
            page_id: page_id.to_string(),
            root,
            entry_file,
            service_port,
            external_csp: external_csp.filter(|csp| !csp.is_empty()),
            allow_same_origin,
            panel_frame_ancestor: panel_frame_ancestor
                .map(|origin| origin.trim().to_string())
                .filter(|origin| !origin.is_empty()),
        });
        {
            let mut state = self.state.lock().unwrap();
            // One live token per page: opening it again replaces the old one
            // instead of growing the token table forever.
            state.routes.retain(|_, existing| {
                !(existing.plugin_id == plugin_id && existing.page_id == page_id)
            });
            state.routes.insert(token.clone(), route);
        }
        Ok(token)
    }

    /// Drop every token of a plugin. Its pages cannot be read until the
    /// frontend opens them again.
    pub fn revoke_plugin(&self, plugin_id: &str) {
        self.state
            .lock()
            .unwrap()
            .routes
            .retain(|_, route| route.plugin_id != plugin_id);
    }

    /// Drop the token of one page, leaving the plugin's other pages alone.
    pub fn revoke_plugin_page(&self, plugin_id: &str, page_id: &str) {
        self.state
            .lock()
            .unwrap()
            .routes
            .retain(|_, route| !(route.plugin_id == plugin_id && route.page_id == page_id));
    }

    /// Keep only tokens whose plugin is still installed and enabled and whose
    /// page still exists in its manifest with the same entry file and service
    /// port.
    ///
    /// Reloading an updated plugin re-reads the manifest. A page that now
    /// points at a different file, or whose service moved to another port,
    /// must not keep serving the old root/CSP: the token is revoked and the
    /// next `open_page` mints a fresh one.
    pub fn sync_enabled_plugins(&self, db: &SqliteDbState) -> Result<(), String> {
        let mut expected: HashMap<
            (String, String),
            (
                String,
                Option<u16>,
                Option<PluginPageCspManifest>,
                bool,
            ),
        > = HashMap::new();
        let (isolated_origin, _) = self.is_isolated_origin();
        for record in store::list_installed_plugins(db)? {
            if !record.enabled {
                continue;
            }
            let effective_external_csp =
                if record.page_policy.allow_external_csp && !record.page_csp.is_empty() {
                    Some(record.page_csp.clone())
                } else {
                    None
                };
            let effective_allow_same_origin =
                record.page_policy.allow_same_origin && isolated_origin;
            for page in &record.pages {
                let entry_file = std::path::Path::new(&page.entry_file)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| page.entry_file.clone());
                let service_port = if record.has_provider_entry {
                    crate::plugins::page_bridge::resolve_effective_service_port(
                        db,
                        &record.id,
                        page,
                        &record.options,
                    )
                } else {
                    None
                };
                expected.insert(
                    (record.id.clone(), page.id.clone()),
                    (
                        entry_file,
                        service_port,
                        effective_external_csp.clone(),
                        effective_allow_same_origin,
                    ),
                );
            }
            // Panels share the plugin's token table under a `panel:` scope.
            // They never carry a service port: a panel is only HTML.
            for panel in &record.panels {
                let entry_file = std::path::Path::new(&panel.entry_file)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| panel.entry_file.clone());
                expected.insert(
                    (record.id.clone(), format!("panel:{}", panel.id)),
                    (
                        entry_file,
                        None,
                        effective_external_csp.clone(),
                        effective_allow_same_origin,
                    ),
                );
            }
            // Custom tabs share the same token table under a `tab:` scope.
            // They are static HTML too, so they never carry a service port.
            for tab in &record.tabs {
                let entry_file = std::path::Path::new(&tab.entry_file)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| tab.entry_file.clone());
                expected.insert(
                    (record.id.clone(), format!("tab:{}", tab.id)),
                    (
                        entry_file,
                        None,
                        effective_external_csp.clone(),
                        effective_allow_same_origin,
                    ),
                );
            }
            // Gateway dashboard widgets use the shared token table too, under a
            // `gateway-widget:` scope, and never carry a service port.
            for widget in &record.gateway_widgets {
                let entry_file = std::path::Path::new(&widget.entry_file)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| widget.entry_file.clone());
                expected.insert(
                    (record.id.clone(), format!("gateway-widget:{}", widget.id)),
                    (
                        entry_file,
                        None,
                        effective_external_csp.clone(),
                        effective_allow_same_origin,
                    ),
                );
            }
        }
        let mut state = self.state.lock().unwrap();
        state.routes.retain(|_, route| {
            match expected.get(&(route.plugin_id.clone(), route.page_id.clone())) {
                Some((entry_file, service_port, external_csp, allow_same_origin)) => {
                    route.entry_file == *entry_file
                        && route.service_port == *service_port
                        && route.external_csp == *external_csp
                        && route.allow_same_origin == *allow_same_origin
                }
                None => false,
            }
        });
        Ok(())
    }

    fn new_token(&self, plugin_id: &str, page_id: &str) -> Result<String, String> {
        let mut nonce = [0u8; 32];
        self.random
            .fill(&mut nonce)
            .map_err(|_| "Failed to read the system random source".to_string())?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, &self.secret);
        let mut context = hmac::Context::with_key(&key);
        context.update(plugin_id.as_bytes());
        context.update(b"\0");
        context.update(page_id.as_bytes());
        context.update(b"\0");
        context.update(&nonce);
        let tag = context.sign();
        Ok(hex::encode(&tag.as_ref()[..16]))
    }

    fn route(&self, token: &str) -> Option<Arc<PageRoute>> {
        self.state.lock().unwrap().routes.get(token).cloned()
    }

    /// The declared service port of a page's token, when the token is 32
    /// hex characters and currently registered. The headless service proxy
    /// uses this to reach the loopback service a page's `magpie.service`
    /// points at; unknown or revoked tokens have no port.
    pub fn resolve_service_port(&self, token: &str) -> Option<u16> {
        self.resolve_route_access(token)
            .and_then(|access| access.service_port)
    }

    /// Resolve the effective policy of a live page token for the service proxy.
    pub fn resolve_route_access(&self, token: &str) -> Option<PageRouteAccess> {
        if token.len() != TOKEN_LENGTH || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        self.route(token).map(|route| PageRouteAccess {
            service_port: route.service_port,
            allow_same_origin: route.allow_same_origin,
            panel_frame_ancestor: route.panel_frame_ancestor.clone(),
        })
    }

    /// The exact origin a page is served from. WKWebView treats a sandboxed
    /// page as an opaque origin, where `'self'` matches nothing; the CSP has
    /// to name this prefix explicitly or the page's own scripts are blocked.
    fn origin_prefix(&self, token: &str) -> Option<String> {
        self.state
            .lock()
            .unwrap()
            .address
            .map(|address| format!("http://{address}/_plugin/{token}/"))
    }

    async fn serve_connection(&self, mut stream: TcpStream) {
        let Some(request) = tokio::time::timeout(CONNECTION_TIMEOUT, read_request(&mut stream))
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        let response = self.handle_request(&request).await;
        let bytes = response.to_bytes(request.method == "HEAD");
        let _ = tokio::time::timeout(CONNECTION_TIMEOUT, stream.write_all(&bytes)).await;
        let _ = stream.shutdown().await;
    }

    async fn handle_request(&self, request: &HttpRequest) -> PageServerHttpResponse {
        self.handle_http_request(&request.method, &request.target, None)
            .await
    }

    /// Socket-independent HTTP handler for plugin pages.
    ///
    /// Shared by the desktop loopback listener and the headless single-port
    /// server: performs token validation, path canonicalization, MIME lookup,
    /// CSP construction and the embedded `page_bridge.js` response.
    ///
    /// `external_origin` is the browser-visible origin (`https://host` or
    /// `http://host`) for headless builds, where the page is embedded in a
    /// sandboxed iframe rather than served by the desktop loopback listener.
    /// Desktop callers pass `None` and use the loopback listener address.
    pub async fn handle_http_request(
        &self,
        method: &str,
        raw_path: &str,
        external_origin: Option<&str>,
    ) -> PageServerHttpResponse {
        if method != "GET" && method != "HEAD" {
            return PageServerHttpResponse::text(405, "Method Not Allowed").with_allow_get();
        }

        let raw_path = raw_path.split(['?', '#']).next().unwrap_or_default();
        let Some(rest) = raw_path.strip_prefix(PAGE_PREFIX) else {
            return PageServerHttpResponse::text(404, "Not Found");
        };
        let Some((token, relative)) = rest.split_once('/') else {
            return PageServerHttpResponse::text(404, "Not Found");
        };
        if token.len() != TOKEN_LENGTH || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return PageServerHttpResponse::text(404, "Not Found");
        }
        let Some(route) = self.route(token) else {
            return PageServerHttpResponse::text(404, "Not Found");
        };
        let Some(relative) = percent_decode(relative) else {
            return PageServerHttpResponse::text(400, "Bad Request");
        };
        // The service's paths belong to the reverse proxy, never to the
        // page's files: a request that reaches the static handler is a 404
        // (Magpie pluginpage.go:386-394).
        if relative == "_magpie/service" || relative.starts_with(PAGE_SERVICE_PATH) {
            return PageServerHttpResponse::text(404, "Not Found");
        }
        if relative.contains('\0') || relative.contains('\\') {
            return PageServerHttpResponse::text(403, "Forbidden");
        }
        let segments: Vec<&str> = if relative.is_empty() {
            Vec::new()
        } else {
            relative.split('/').collect()
        };
        if segments.iter().any(|segment| *segment == "..") {
            return PageServerHttpResponse::text(403, "Forbidden");
        }
        if segments
            .iter()
            .any(|segment| segment.is_empty() || *segment == ".")
        {
            return PageServerHttpResponse::text(404, "Not Found");
        }

        if segments == ["_magpie", "bridge.js"] {
            return PageServerHttpResponse::file(
                200,
                "OK",
                "application/javascript; charset=utf-8",
                PAGE_BRIDGE_JS.as_bytes().to_vec(),
                None,
            );
        }

        let candidate = if segments.is_empty() {
            route.root.join(&route.entry_file)
        } else {
            let mut path = route.root.clone();
            for segment in &segments {
                path.push(segment);
            }
            path
        };
        let canonical = match tokio::fs::canonicalize(&candidate).await {
            Ok(path) => path,
            Err(_) => return PageServerHttpResponse::text(404, "Not Found"),
        };
        if !canonical.starts_with(&route.root) {
            return PageServerHttpResponse::text(403, "Forbidden");
        }
        match tokio::fs::metadata(&canonical).await {
            Ok(metadata) if metadata.is_file() => {}
            _ => return PageServerHttpResponse::text(404, "Not Found"),
        }
        let bytes = match tokio::fs::read(&canonical).await {
            Ok(bytes) => bytes,
            Err(_) => return PageServerHttpResponse::text(404, "Not Found"),
        };
        let csp = if is_html(&canonical) {
            let external_origin = external_origin
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let origin = external_origin
                .map(|value| format!("{}/_plugin/{token}/", value.trim_end_matches('/')))
                .or_else(|| self.origin_prefix(token))
                .unwrap_or_default();
            Some(html_csp_with_policy(
                route.service_port,
                &origin,
                external_origin.is_some(),
                route.allow_same_origin,
                route.external_csp.as_ref(),
                route.panel_frame_ancestor.as_deref(),
            ))
        } else if is_svg(&canonical) {
            Some(SVG_CSP.to_string())
        } else {
            None
        };
        PageServerHttpResponse::file(200, "OK", content_type_for(&canonical), bytes, csp)
    }
}

struct HttpRequest {
    method: String,
    target: String,
}

pub struct PageServerHttpResponse {
    pub status: u16,
    pub reason: &'static str,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    pub csp: Option<String>,
    pub allow: bool,
}

impl PageServerHttpResponse {
    fn text(status: u16, reason: &'static str) -> Self {
        Self {
            status,
            reason,
            content_type: "text/plain; charset=utf-8",
            body: reason.as_bytes().to_vec(),
            csp: None,
            allow: false,
        }
    }

    fn file(
        status: u16,
        reason: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
        csp: Option<String>,
    ) -> Self {
        Self {
            status,
            reason,
            content_type,
            body,
            csp,
            allow: false,
        }
    }

    fn with_allow_get(mut self) -> Self {
        self.allow = true;
        self
    }

    fn to_bytes(&self, head_only: bool) -> Vec<u8> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n",
            self.status,
            self.reason,
            self.content_type,
            self.body.len()
        );
        if let Some(csp) = &self.csp {
            head.push_str(&format!("Content-Security-Policy: {csp}\r\n"));
        }
        if self.allow {
            head.push_str("Allow: GET, HEAD\r\n");
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        if !head_only {
            bytes.extend_from_slice(&self.body);
        }
        bytes
    }
}

async fn read_request(stream: &mut TcpStream) -> Option<HttpRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 2048];
    loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buffer.len() > MAX_REQUEST_BYTES {
            return None;
        }
    }

    let head = String::from_utf8_lossy(&buffer);
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    Some(HttpRequest { method, target })
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let high = hex_value(*bytes.get(index + 1)?)?;
                let low = hex_value(*bytes.get(index + 2)?)?;
                decoded.push(high << 4 | low);
                index += 3;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn is_html(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("html") | Some("htm")
    )
}

fn is_svg(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
}

/// SVG can carry script; never let one reach the network or the host.
const SVG_CSP: &str =
    "sandbox; default-src 'none'; img-src 'self' data:; style-src 'unsafe-inline'; connect-src 'none'";

/// Who may frame a plugin page: its own origin, the Tauri desktop window
/// origins, and the Vite dev server when the page itself is served from
/// loopback. A headless external deployment names only `'self'`.
fn html_csp_frame_ancestors(origin: &str) -> String {
    let mut sources = vec![
        "'self'".to_string(),
        "http://tauri.localhost".to_string(),
        "https://tauri.localhost".to_string(),
        "tauri://localhost".to_string(),
    ];
    let origin = origin.trim();
    if origin.is_empty()
        || origin.starts_with("http://127.0.0.1")
        || origin.starts_with("http://localhost")
        || origin.starts_with("http://[::1]")
    {
        sources.push("http://127.0.0.1:5173".to_string());
        sources.push("http://localhost:5173".to_string());
    }
    sources.join(" ")
}

/// The page policy: scripts, styles, fonts, pictures and media of its own
/// files, no network at all unless the page declares a local service, and no
/// framing, form posts, plugins or workers beyond the host window.
///
/// `origin` is the exact `http://<address>/_plugin/<token>/` prefix (desktop)
/// or `https?://<host>/_plugin/<token>/` (headless). It is listed beside
/// `'self'` because a WKWebView sandbox gives the page an opaque origin, and
/// then `'self'` matches none of its own resources.
///
/// A page with a local service may connect to it: in desktop mode the service
/// is on this computer's loopback, so `http://127.0.0.1:<port>` is named; in
/// headless mode (`external == true`) `127.0.0.1` is the browser's computer,
/// not the server, so the page reaches its service through this server's own
/// token-scoped reverse proxy (`{origin}_magpie/service/`), with the matching
/// `ws://` / `wss://` source for WebSocket fetches.
#[cfg(test)]
fn html_csp(service_port: Option<u16>, origin: &str, external: bool) -> String {
    html_csp_with_policy(service_port, origin, external, false, None, None)
}

fn sanitize_csp_sources(sources: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for raw in sources {
        if normalized.len() >= MAX_PAGE_CSP_SOURCES_PER_DIRECTIVE {
            break;
        }
        if let Some(source) = normalize_page_csp_source(raw) {
            if !normalized.contains(&source) {
                normalized.push(source);
            }
        }
    }
    normalized
}

fn html_csp_with_policy(
    service_port: Option<u16>,
    origin: &str,
    external: bool,
    allow_same_origin: bool,
    external_csp: Option<&PluginPageCspManifest>,
    panel_frame_ancestor: Option<&str>,
) -> String {
    let trimmed_origin = origin.trim();
    let connect_base = match service_port {
        Some(port) if !external => {
            format!("connect-src http://127.0.0.1:{port} ws://127.0.0.1:{port}")
        }
        Some(_) if trimmed_origin.is_empty() => "connect-src 'none'".to_string(),
        Some(_) => {
            let service_root = format!("{trimmed_origin}{PAGE_SERVICE_PATH}");
            match websocket_origin_prefix(trimmed_origin) {
                Some(websocket_origin) => format!(
                    "connect-src {service_root} {websocket_origin}{PAGE_SERVICE_PATH}"
                ),
                None => format!("connect-src {service_root}"),
            }
        }
        None => "connect-src 'none'".to_string(),
    };
    let script_extra = external_csp
        .map(|csp| sanitize_csp_sources(&csp.script_src))
        .unwrap_or_default();
    let connect_extra = external_csp
        .map(|csp| sanitize_csp_sources(&csp.connect_src))
        .unwrap_or_default();
    let img_extra = external_csp
        .map(|csp| sanitize_csp_sources(&csp.img_src))
        .unwrap_or_default();
    let frame_extra = external_csp
        .map(|csp| sanitize_csp_sources(&csp.frame_src))
        .unwrap_or_default();
    let frame_ancestors = match panel_frame_ancestor
        .map(str::trim)
        .filter(|ancestor| !ancestor.is_empty())
    {
        Some(ancestor) => {
            let ancestor = normalize_http_origin(ancestor)
                .unwrap_or_else(|| ancestor.trim_end_matches('/').to_string());
            format!("'self' {ancestor}")
        }
        None => html_csp_frame_ancestors(origin),
    };
    let origin = if trimmed_origin.is_empty() {
        String::new()
    } else {
        format!(" {trimmed_origin}")
    };
    let sandbox = if allow_same_origin {
        "sandbox allow-scripts allow-same-origin"
    } else {
        "sandbox allow-scripts"
    };
    let script_src = if script_extra.is_empty() {
        format!("script-src 'self' 'unsafe-inline'{origin}")
    } else {
        format!(
            "script-src 'self' 'unsafe-inline'{origin} {}",
            script_extra.join(" ")
        )
    };
    let img_src = if img_extra.is_empty() {
        format!("img-src 'self' data: blob:{origin}")
    } else {
        format!(
            "img-src 'self' data: blob:{origin} {}",
            img_extra.join(" ")
        )
    };
    let connect_src = if connect_extra.is_empty() {
        connect_base
    } else if connect_base == "connect-src 'none'" {
        format!("connect-src {}", connect_extra.join(" "))
    } else {
        format!("{connect_base} {}", connect_extra.join(" "))
    };
    let frame_src = if frame_extra.is_empty() {
        "frame-src 'none'".to_string()
    } else {
        format!("frame-src {}", frame_extra.join(" "))
    };
    format!(
        "{sandbox}; default-src 'self'{origin}; {script_src}; style-src 'self' 'unsafe-inline'{origin}; {img_src}; font-src 'self' data:{origin}; media-src 'self'{origin}; {connect_src}; {frame_src}; worker-src 'none'; object-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors {frame_ancestors}"
    )
}

/// The WebSocket scheme matching a page's `http(s)://` origin prefix.
fn websocket_origin_prefix(origin: &str) -> Option<String> {
    if let Some(rest) = origin.strip_prefix("https://") {
        Some(format!("wss://{rest}"))
    } else if let Some(rest) = origin.strip_prefix("http://") {
        Some(format!("ws://{rest}"))
    } else {
        None
    }
}

fn content_type_for(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::{
        InstalledPluginRecord, PluginPageManifest, PluginPanelManifest, PluginTabManifest,
    };
    use serde_json::json;

    struct RawResponse {
        status: u16,
        headers: String,
        body: String,
    }

    async fn request(address: SocketAddr, method: &str, path: &str) -> RawResponse {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request =
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
        let status = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        RawResponse {
            status,
            headers: headers.to_string(),
            body: body.to_string(),
        }
    }

    fn page_fixture() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let page_dir = root.path().join("page");
        std::fs::create_dir_all(&page_dir).unwrap();
        std::fs::write(
            page_dir.join("index.html"),
            "<!doctype html><h1>page</h1><script src=\"app.js\"></script>",
        )
        .unwrap();
        std::fs::write(page_dir.join("app.js"), "console.log('page')").unwrap();
        std::fs::write(page_dir.join("icon.svg"), "<svg></svg>").unwrap();
        std::fs::write(
            page_dir.join("index.html.extra"),
            "<!doctype html><h1>extra</h1>",
        )
        .unwrap();
        std::fs::write(root.path().join("outside.txt"), "outside").unwrap();
        (root, page_dir.join("index.html"))
    }

    #[tokio::test]
    async fn serves_html_assets_and_the_bridge_with_security_headers() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let html = request(address, "GET", &format!("/_plugin/{token}/index.html")).await;
        assert_eq!(html.status, 200);
        assert!(html
            .headers
            .contains("Content-Type: text/html; charset=utf-8"));
        assert!(html
            .headers
            .contains("Content-Security-Policy: sandbox allow-scripts;"));
        assert!(html.headers.contains("connect-src 'none'"));
        // WKWebView gives the sandbox an opaque origin; the page's own
        // address has to be named beside 'self'.
        assert!(
            html.headers
                .contains(&format!("http://{address}/_plugin/{token}/")),
            "{}",
            html.headers
        );
        assert!(html.headers.contains("X-Content-Type-Options: nosniff"));
        assert!(html.headers.contains("Referrer-Policy: no-referrer"));
        assert!(html.headers.contains("Cache-Control: no-store"));
        assert!(html.body.contains("<h1>page</h1>"));

        let bridge = request(
            address,
            "GET",
            &format!("/_plugin/{token}/{PAGE_BRIDGE_PATH}"),
        )
        .await;
        assert_eq!(bridge.status, 200);
        assert!(bridge
            .headers
            .contains("Content-Type: application/javascript; charset=utf-8"));
        assert!(bridge.body.contains("window.magpie = api"));
        assert!(bridge.body.contains("window.aiToolboxPlugin = api"));

        let asset = request(address, "GET", &format!("/_plugin/{token}/app.js")).await;
        assert_eq!(asset.status, 200);
        assert!(asset
            .headers
            .contains("Content-Type: application/javascript; charset=utf-8"));
        assert_eq!(asset.body, "console.log('page')");

        let root_page = request(address, "GET", &format!("/_plugin/{token}/")).await;
        assert_eq!(root_page.status, 200);
        assert!(root_page.body.contains("<h1>page</h1>"));

        let head = request(address, "HEAD", &format!("/_plugin/{token}/index.html")).await;
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert!(head.headers.contains("Content-Length: 58"));
    }

    #[test]
    fn html_csp_completes_magpie_directives_without_loosening_connect_or_sandbox() {
        let origin = "http://127.0.0.1:3456/_plugin/abc/";
        let plain = html_csp(None, origin, false);
        let directives: Vec<&str> = plain.split("; ").collect();
        assert_eq!(directives[0], "sandbox allow-scripts");
        assert!(plain.contains("connect-src 'none'"));
        assert!(plain.contains(&format!("media-src 'self' {origin}")));
        for expected in [
            "frame-src 'none'",
            "worker-src 'none'",
            "object-src 'none'",
            "form-action 'none'",
            "base-uri 'none'",
        ] {
            assert!(
                directives.contains(&expected),
                "missing {expected} in {plain}"
            );
        }
        let frame_ancestors = directives
            .iter()
            .find(|directive| directive.starts_with("frame-ancestors "))
            .unwrap_or_else(|| panic!("missing frame-ancestors in {plain}"));
        assert!(frame_ancestors.contains("'self'"), "{frame_ancestors}");
        assert!(
            frame_ancestors.contains("http://tauri.localhost")
                && frame_ancestors.contains("https://tauri.localhost")
                && frame_ancestors.contains("tauri://localhost"),
            "{frame_ancestors}"
        );
        assert!(
            frame_ancestors.contains("http://127.0.0.1:5173")
                && frame_ancestors.contains("http://localhost:5173"),
            "{frame_ancestors}"
        );
        assert!(!plain.contains("connect-src http:"), "{plain}");
        assert!(!plain.contains("connect-src https:"), "{plain}");
        assert!(!plain.contains("connect-src *"), "{plain}");
        // Only the one sandbox directive, and no numeric service port on a
        // plain page.
        assert_eq!(plain.matches("sandbox").count(), 1, "{plain}");
        assert!(!plain.contains("connect-src http://127.0.0.1:3477"), "{plain}");

        let service = html_csp(Some(3477), origin, false);
        assert!(service.contains(
            "connect-src http://127.0.0.1:3477 ws://127.0.0.1:3477; frame-src 'none'"
        ));
        assert!(service.contains(&format!("media-src 'self' {origin}")));
        for expected in [
            "frame-src 'none'",
            "worker-src 'none'",
            "object-src 'none'",
            "form-action 'none'",
            "base-uri 'none'",
        ] {
            assert!(
                service.split("; ").any(|directive| directive == expected),
                "missing {expected} in {service}"
            );
        }
        let connect = service
            .split("; ")
            .find(|directive| directive.starts_with("connect-src "))
            .unwrap();
        assert_eq!(connect, "connect-src http://127.0.0.1:3477 ws://127.0.0.1:3477");
        assert!(!connect.contains("https:"), "{connect}");
        assert!(!connect.contains("*"), "{connect}");

        // A headless deployment behind an external origin stays free of the
        // loopback dev-server sources; `'self'` covers its own framing.
        let external = html_csp(None, "https://toolbox.example.com/_plugin/token/", false);
        assert!(!external.contains("127.0.0.1"), "{external}");
        assert!(!external.contains("localhost:5173"), "{external}");
        assert!(
            external.contains("frame-ancestors 'self' http://tauri.localhost"),
            "{external}"
        );
        assert!(
            external.contains("media-src 'self' https://toolbox.example.com/_plugin/token/"),
            "{external}"
        );

        // In headless mode a service-capable page reaches its service through
        // this server's own origin (the token-scoped reverse proxy), never
        // through loopback: in a container 127.0.0.1 is the browser's machine.
        let headless_service = html_csp(
            Some(3477),
            "https://toolbox.example.com/_plugin/token/",
            true,
        );
        let connect = headless_service
            .split("; ")
            .find(|directive| directive.starts_with("connect-src "))
            .unwrap();
        assert_eq!(
            connect,
            "connect-src https://toolbox.example.com/_plugin/token/_magpie/service/ wss://toolbox.example.com/_plugin/token/_magpie/service/"
        );
        assert!(!headless_service.contains("127.0.0.1:3477"), "{headless_service}");

        let headless_http = html_csp(Some(3477), "http://panel.example.com:8443/_plugin/token/", true);
        let connect = headless_http
            .split("; ")
            .find(|directive| directive.starts_with("connect-src "))
            .unwrap();
        assert_eq!(
            connect,
            "connect-src http://panel.example.com:8443/_plugin/token/_magpie/service/ ws://panel.example.com:8443/_plugin/token/_magpie/service/"
        );

        // Headless with no usable origin cannot name the proxy root: nothing
        // is allowed rather than falling back to loopback.
        let headless_no_origin = html_csp(Some(3477), "", true);
        assert!(headless_no_origin.contains("connect-src 'none'"), "{headless_no_origin}");
        assert!(!headless_no_origin.contains("127.0.0.1:3477"), "{headless_no_origin}");
    }

    #[tokio::test]
    async fn headless_external_origin_replaces_loopback_origin_in_html_csp() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        let response = server
            .handle_http_request(
                "GET",
                &format!("/_plugin/{token}/index.html"),
                Some("https://toolbox.example.com/"),
            )
            .await;
        assert_eq!(response.status, 200);
        let csp = response.csp.expect("HTML page must carry a CSP");
        assert!(
            csp.contains(&format!(
                "https://toolbox.example.com/_plugin/{token}/"
            )),
            "{csp}"
        );
        assert!(!csp.contains("127.0.0.1"), "{csp}");
    }

    #[tokio::test]
    async fn headless_service_page_policy_points_at_the_token_proxy() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, Some(3477))
            .unwrap();
        let response = server
            .handle_http_request(
                "GET",
                &format!("/_plugin/{token}/index.html"),
                Some("https://toolbox.example.com/"),
            )
            .await;
        assert_eq!(response.status, 200);
        let csp = response.csp.expect("HTML page must carry a CSP");
        let service_root = format!("https://toolbox.example.com/_plugin/{token}/_magpie/service/");
        let websocket_root = format!("wss://toolbox.example.com/_plugin/{token}/_magpie/service/");
        assert!(
            csp.contains(&format!("connect-src {service_root} {websocket_root}")),
            "{csp}"
        );
        assert!(!csp.contains("127.0.0.1:3477"), "{csp}");
    }

    #[tokio::test]
    async fn service_paths_are_never_served_as_page_files() {
        let (_root, entry) = page_fixture();
        // Even a file that happens to live under `_magpie/service/` in the
        // page folder must never be served.
        let nested = entry.parent().unwrap().join("_magpie/service");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("leak.txt"), "must not be served").unwrap();

        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, Some(3477))
            .unwrap();
        for path in [
            format!("/_plugin/{token}/_magpie/service"),
            format!("/_plugin/{token}/_magpie/service/"),
            format!("/_plugin/{token}/_magpie/service/leak.txt"),
        ] {
            let response = server
                .handle_http_request("GET", &path, Some("https://toolbox.example.com/"))
                .await;
            assert_eq!(response.status, 404, "{path}");
        }
    }

    #[test]
    fn resolve_service_port_requires_a_registered_hex_token() {
        let (_root, entry) = page_fixture();
        let server = PluginPageServer::new();
        let token = server
            .register_page("plugin-a", "default", &entry, Some(3477))
            .unwrap();
        assert_eq!(server.resolve_service_port(&token), Some(3477));
        assert_eq!(
            server.resolve_service_port("00000000000000000000000000000000"),
            None
        );
        assert_eq!(server.resolve_service_port("abcd"), None);
        assert_eq!(server.resolve_service_port(&"z".repeat(32)), None);

        let no_service = server
            .register_page("plugin-a", "other", &entry, None)
            .unwrap();
        assert_eq!(server.resolve_service_port(&no_service), None);
    }

    #[tokio::test]
    async fn rejects_path_traversal_and_unknown_tokens() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        for path in [
            format!("/_plugin/{token}/../outside.txt"),
            format!("/_plugin/{token}/%2e%2e/outside.txt"),
            format!("/_plugin/{token}/%2E%2E%2Foutside.txt"),
            format!("/_plugin/{token}/..%5coutside.txt"),
        ] {
            let response = request(address, "GET", &path).await;
            assert!(
                response.status == 403 || response.status == 404,
                "{path} returned {}",
                response.status
            );
        }

        let unknown = request(
            address,
            "GET",
            "/_plugin/00000000000000000000000000000000/index.html",
        )
        .await;
        assert_eq!(unknown.status, 404);

        let missing = request(address, "GET", &format!("/_plugin/{token}/missing.js")).await;
        assert_eq!(missing.status, 404);

        let post = request(address, "POST", &format!("/_plugin/{token}/index.html")).await;
        assert_eq!(post.status, 405);
        assert!(post.headers.contains("Allow: GET, HEAD"));
    }

    #[tokio::test]
    async fn allows_only_the_declared_service_in_the_page_policy() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, Some(3477))
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let html = request(address, "GET", &format!("/_plugin/{token}/index.html")).await;
        assert_eq!(html.status, 200);
        assert!(html
            .headers
            .contains("connect-src http://127.0.0.1:3477 ws://127.0.0.1:3477"));

        let asset = request(address, "GET", &format!("/_plugin/{token}/icon.svg")).await;
        assert_eq!(asset.status, 200);
        assert!(asset.headers.contains("Content-Type: image/svg+xml"));
        // SVG can carry script: it gets a locked-down policy of its own.
        assert!(asset.headers.contains("Content-Security-Policy: sandbox;"));
        assert!(asset.headers.contains("connect-src 'none'"));
    }

    #[tokio::test]
    async fn reopening_a_page_replaces_its_token_and_revoking_one_page_keeps_the_other() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let first = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        let other = server
            .register_page("plugin-a", "other", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        // A second open of the same page mints a new token and drops the old.
        let second = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        assert_ne!(second, first);
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{first}/index.html"))
                .await
                .status,
            404
        );
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            200
        );
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{other}/index.html"))
                .await
                .status,
            200
        );

        server.revoke_plugin_page("plugin-a", "default");
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            404
        );
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{other}/index.html"))
                .await
                .status,
            200
        );
    }

    #[tokio::test]
    async fn revoking_a_plugin_makes_its_tokens_404() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            200
        );
        server.revoke_plugin("plugin-a");
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            404
        );

        // Reopening mints a new token.
        let second = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        assert_ne!(second, token);
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            200
        );
    }

    #[tokio::test]
    async fn sync_revokes_disabled_plugins_and_unknown_pages() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let record = InstalledPluginRecord {
            id: "plugin-a".to_string(),
            package_name: "plugin-a".to_string(),
            enabled: true,
            pages: vec![PluginPageManifest {
                id: "default".to_string(),
                entry_file: "index.html".to_string(),
                ..PluginPageManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            200
        );

        store::set_plugin_enabled(&db, "plugin-a", false).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            404
        );
    }

    #[tokio::test]
    async fn sync_revokes_a_page_whose_entry_file_or_service_port_changed() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "default", &entry, Some(4000))
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let mut record = InstalledPluginRecord {
            id: "plugin-a".to_string(),
            package_name: "plugin-a".to_string(),
            enabled: true,
            has_provider_entry: true,
            options: json!({"port": 4000}),
            pages: vec![PluginPageManifest {
                id: "default".to_string(),
                entry_file: "index.html".to_string(),
                service_port: Some(3477),
                service_option: Some("port".to_string()),
                ..PluginPageManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            200
        );

        // The option moved the service: the old CSP/CONNECT allowance is stale.
        record.options = json!({"port": 4001});
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            404
        );

        // The entry file changed: the old folder must not keep serving it.
        let second = server
            .register_page("plugin-a", "default", &entry, Some(4001))
            .unwrap();
        record.pages[0].entry_file = "renamed.html".to_string();
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            404
        );
    }

    #[tokio::test]
    async fn panel_tokens_survive_a_sync_and_are_revoked_with_the_plugin() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "panel:settings-1", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let record = InstalledPluginRecord {
            id: "plugin-a".to_string(),
            package_name: "plugin-a".to_string(),
            enabled: true,
            panels: vec![PluginPanelManifest {
                id: "settings-1".to_string(),
                slot: "settings".to_string(),
                entry_file: "index.html".to_string(),
                ..PluginPanelManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            200
        );

        // The panel declaration changed: the old token's root is stale.
        let mut updated = record.clone();
        updated.panels[0].entry_file = "renamed.html".to_string();
        store::upsert_installed_plugin(&db, &updated).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            404
        );

        // Disabling the plugin revokes every panel token with its pages.
        let second = server
            .register_page("plugin-a", "panel:settings-1", &entry, None)
            .unwrap();
        store::set_plugin_enabled(&db, "plugin-a", false).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            404
        );
    }

    #[tokio::test]
    async fn tab_tokens_survive_a_sync_and_are_revoked_with_the_plugin() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "tab:board", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let record = InstalledPluginRecord {
            id: "plugin-a".to_string(),
            package_name: "plugin-a".to_string(),
            enabled: true,
            tabs: vec![PluginTabManifest {
                id: "board".to_string(),
                entry_file: "index.html".to_string(),
                ..PluginTabManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            200
        );

        // Changing the tab's entry file revokes the old token; the next open
        // must mint a fresh one.
        let mut updated = record.clone();
        updated.tabs[0].entry_file = "renamed.html".to_string();
        store::upsert_installed_plugin(&db, &updated).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            404
        );

        // Disabling the plugin revokes every tab token too.
        let second = server
            .register_page("plugin-a", "tab:board", &entry, None)
            .unwrap();
        store::set_plugin_enabled(&db, "plugin-a", false).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            404
        );
    }

    #[tokio::test]
    async fn gateway_widget_tokens_survive_a_sync_and_are_revoked_with_the_plugin() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let token = server
            .register_page("plugin-a", "gateway-widget:usage-card", &entry, None)
            .unwrap();
        let address = server.ensure_started().await.unwrap();

        let record = InstalledPluginRecord {
            id: "plugin-a".to_string(),
            package_name: "plugin-a".to_string(),
            enabled: true,
            gateway_widgets: vec![crate::plugins::types::PluginGatewayWidgetManifest {
                id: "usage-card".to_string(),
                entry_file: "index.html".to_string(),
                ..crate::plugins::types::PluginGatewayWidgetManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            200
        );

        let mut updated = record.clone();
        updated.gateway_widgets[0].entry_file = "renamed.html".to_string();
        store::upsert_installed_plugin(&db, &updated).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{token}/index.html"))
                .await
                .status,
            404
        );

        let second = server
            .register_page("plugin-a", "gateway-widget:usage-card", &entry, None)
            .unwrap();
        store::set_plugin_enabled(&db, "plugin-a", false).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert_eq!(
            request(address, "GET", &format!("/_plugin/{second}/index.html"))
                .await
                .status,
            404
        );
    }

    #[test]
    fn percent_decoding_rejects_bad_input() {
        assert_eq!(percent_decode("a%20b"), Some("a b".to_string()));
        assert_eq!(percent_decode("%E4%B8%AD"), Some("中".to_string()));
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("100%"), None);
        assert_eq!(percent_decode("%FF"), None);
    }

    #[test]
    fn mime_types_cover_the_static_formats_pages_use() {
        for (name, expected) in [
            ("index.html", "text/html; charset=utf-8"),
            ("app.js", "application/javascript; charset=utf-8"),
            ("app.mjs", "application/javascript; charset=utf-8"),
            ("app.css", "text/css; charset=utf-8"),
            ("icon.svg", "image/svg+xml"),
            ("icon.png", "image/png"),
            ("photo.JPG", "image/jpeg"),
            ("photo.webp", "image/webp"),
            ("anim.gif", "image/gif"),
            ("favicon.ico", "image/x-icon"),
            ("data.json", "application/json"),
            ("font.woff", "font/woff"),
            ("font.woff2", "font/woff2"),
            ("font.ttf", "font/ttf"),
            ("module.wasm", "application/wasm"),
            ("README", "application/octet-stream"),
        ] {
            assert_eq!(content_type_for(Path::new(name)), expected, "{name}");
        }
    }

    #[test]
    fn html_csp_applies_external_sources_and_same_origin_policy() {
        let origin = "https://plugins.example.com/_plugin/tok/";
        let csp = PluginPageCspManifest {
            script_src: vec![
                "https://cdn.example.com".to_string(),
                "javascript:alert(1)".to_string(),
            ],
            connect_src: vec!["https://api.example.com".to_string()],
            img_src: vec!["https://img.example.com".to_string()],
            frame_src: vec!["https://frame.example.com".to_string()],
        };
        let policy = html_csp_with_policy(
            None,
            origin,
            true,
            true,
            Some(&csp),
            Some("https://panel.example.com"),
        );
        assert!(
            policy.starts_with("sandbox allow-scripts allow-same-origin;"),
            "{policy}"
        );
        assert!(
            policy.contains(&format!(
                "script-src 'self' 'unsafe-inline' {origin} https://cdn.example.com"
            )),
            "{policy}"
        );
        assert!(!policy.contains("javascript:"), "{policy}");
        assert!(policy.contains("connect-src https://api.example.com"), "{policy}");
        assert!(
            policy.contains(&format!(
                "img-src 'self' data: blob: {origin} https://img.example.com"
            )),
            "{policy}"
        );
        assert!(
            policy.contains("frame-src https://frame.example.com"),
            "{policy}"
        );
        assert!(
            policy.contains("frame-ancestors 'self' https://panel.example.com"),
            "{policy}"
        );
        assert!(!policy.contains("tauri.localhost"), "{policy}");

        // Without external sources the locked-down defaults stay in place.
        let plain = html_csp_with_policy(
            Some(3477),
            origin,
            true,
            false,
            Some(&PluginPageCspManifest::default()),
            None,
        );
        assert!(plain.starts_with("sandbox allow-scripts;"), "{plain}");
        assert!(
            plain.contains(
                "connect-src https://plugins.example.com/_plugin/tok/_magpie/service/ wss://plugins.example.com/_plugin/tok/_magpie/service/; frame-src 'none'"
            ),
            "{plain}"
        );
    }

    #[test]
    fn origin_config_resolves_headless_isolation_and_plugin_origins() {
        let server = PluginPageServer::new();
        assert_eq!(server.is_isolated_origin(), (true, None));

        server.set_headless_origin_config(
            None,
            None,
            Some("https://panel.example.com".to_string()),
        );
        let (isolated, reason) = server.is_isolated_origin();
        assert!(!isolated);
        assert_eq!(
            reason.as_deref(),
            Some(
                "Configure AI_TOOLBOX_PLUGIN_PORT or an isolated AI_TOOLBOX_PLUGIN_ORIGIN to enable allow-same-origin in headless mode"
            )
        );
        assert_eq!(server.resolve_plugin_origin(None), None);

        server.set_headless_origin_config(
            None,
            Some("https://panel.example.com".to_string()),
            Some("https://panel.example.com".to_string()),
        );
        assert!(!server.is_isolated_origin().0);
        assert_eq!(
            server.resolve_plugin_origin(None).as_deref(),
            Some("https://panel.example.com")
        );

        server.set_headless_origin_config(
            None,
            Some("https://plugins.example.com".to_string()),
            Some("https://panel.example.com".to_string()),
        );
        assert!(server.is_isolated_origin().0);
        assert_eq!(
            server.resolve_plugin_origin(None).as_deref(),
            Some("https://plugins.example.com")
        );

        server.set_headless_origin_config(
            Some(4100),
            None,
            Some("http://panel.local:8080".to_string()),
        );
        assert!(server.is_isolated_origin().0);
        assert_eq!(
            server.resolve_plugin_origin(None).as_deref(),
            Some("http://panel.local:4100")
        );
        assert_eq!(
            server
                .resolve_plugin_origin(Some("https://panel.example.com:8443"))
                .as_deref(),
            Some("https://panel.example.com:4100")
        );
    }

    #[tokio::test]
    async fn registered_page_policy_drives_the_served_html_csp() {
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let csp = PluginPageCspManifest {
            script_src: vec!["https://cdn.example.com".to_string()],
            connect_src: vec!["https://api.example.com".to_string()],
            img_src: Vec::new(),
            frame_src: vec!["https://frame.example.com".to_string()],
        };
        let token = server
            .register_page_with_policy(
                "plugin-a",
                "default",
                &entry,
                None,
                Some(csp),
                true,
                Some("https://panel.example.com".to_string()),
            )
            .unwrap();
        let response = server
            .handle_http_request(
                "GET",
                &format!("/_plugin/{token}/index.html"),
                Some("https://plugins.example.com"),
            )
            .await;
        assert_eq!(response.status, 200);
        let policy = response.csp.expect("HTML page CSP");
        assert!(
            policy.starts_with("sandbox allow-scripts allow-same-origin;"),
            "{policy}"
        );
        assert!(policy.contains("https://cdn.example.com"), "{policy}");
        assert!(policy.contains("connect-src https://api.example.com"), "{policy}");
        assert!(policy.contains("frame-src https://frame.example.com"), "{policy}");
        assert!(
            policy.contains("frame-ancestors 'self' https://panel.example.com"),
            "{policy}"
        );

        let access = server.resolve_route_access(&token).expect("route access");
        assert!(access.allow_same_origin);
        assert_eq!(
            access.panel_frame_ancestor.as_deref(),
            Some("https://panel.example.com")
        );
    }

    #[tokio::test]
    async fn sync_revokes_a_page_when_its_policy_or_external_csp_changes() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_root, entry) = page_fixture();
        let server = Arc::new(PluginPageServer::new());
        let mut record = InstalledPluginRecord {
            id: "plugin-a".to_string(),
            package_name: "plugin-a".to_string(),
            enabled: true,
            pages: vec![PluginPageManifest {
                id: "default".to_string(),
                entry_file: "index.html".to_string(),
                ..PluginPageManifest::default()
            }],
            page_csp: PluginPageCspManifest {
                script_src: vec!["https://cdn.example.com".to_string()],
                ..PluginPageCspManifest::default()
            },
            page_policy: crate::plugins::types::PluginPagePolicy {
                allow_external_csp: true,
                ..Default::default()
            },
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(&db, &record).unwrap();
        let token = server
            .register_page_with_policy(
                "plugin-a",
                "default",
                &entry,
                None,
                Some(record.page_csp.clone()),
                false,
                None,
            )
            .unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert!(server.resolve_route_access(&token).is_some());

        record.page_policy.allow_external_csp = false;
        store::upsert_installed_plugin(&db, &record).unwrap();
        server.sync_enabled_plugins(&db).unwrap();
        assert!(
            server.resolve_route_access(&token).is_none(),
            "policy change must revoke the old token"
        );
    }
}
