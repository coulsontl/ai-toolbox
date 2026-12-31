mod cache_injector;
mod channel_rate_limit;
#[cfg(test)]
mod channel_rate_limit_tests;
mod compat;
mod connectivity_test;
mod content_encoding;
mod decisions_bridge;
mod first_output;
mod gemini_image;
mod header_preserving_client;
mod http_io;
mod live_requests;
mod middleware;
mod multipart;
mod non_chat;
#[cfg(test)]
mod non_chat_tests;
mod observability;
mod observations;
mod pipeline;
mod privacy_notify;
mod providers;
mod rectifier;
mod request_compression;
pub(crate) use providers::codex_base_url_from_config;
#[cfg(test)]
pub(crate) use providers::provider_from_record_for_test;
mod routes;
mod side_stores;
mod thinking_budget;
mod upstream;
mod video_tasks;
mod websocket;

#[cfg(test)]
pub(crate) use self::connectivity_test::test_gateway_provider_model_connectivity;
pub(crate) use self::connectivity_test::test_gateway_provider_model_connectivity_with_plugins;
#[cfg(test)]
pub(crate) use self::providers::ProviderAuthStrategy;
#[cfg(test)]
pub(crate) use self::providers::UpstreamModelMapping;
pub(crate) use self::providers::{
    clear_gateway_provider_selection_cache, load_candidate_providers,
    load_candidate_providers_with_settings_and_selection, provider_priority_entries,
    GatewayProviderSelection, UpstreamProvider,
};

use self::http_io::DebugHttpRequest;
use self::http_io::{
    decode_inbound_request_body_with_limit, json_response, read_http_request_with_limit,
    request_body_too_large_response, write_response, InboundBodyDecodeError, ReadHttpRequestError,
};
#[cfg(test)]
use self::http_io::{find_header_end, header_value};
use self::live_requests::{LiveRequestGuard, LiveRequestInit};
#[cfg(test)]
use self::providers::json_object_string;
#[cfg(test)]
use self::routes::build_target_url;
use self::routes::{
    match_gateway_route, match_magpie_compat_route, match_root_model_router_route, AgentRouteKind,
    MagpieCompatRouteKind, PluginRouteKind,
};
#[cfg(test)]
use self::upstream::build_upstream_headers;
#[cfg(test)]
use self::upstream::route_request;
use self::upstream::{
    authorize_server_fail_closed_request, route_request_with_options, GatewayRequestOptions,
};
use super::listen::{bind_gateway_listener, bind_gateway_listener_for_server};
use super::model_health::ModelHealthRegistry;
use super::paths::ProxyGatewayPaths;
#[cfg(test)]
use super::types::GatewayConnectivityTestRequest;
#[cfg(test)]
use super::types::ProviderGatewayMeta;
use super::types::{
    GatewayCliKey, GatewayLiveRequestPhase, GatewayRequestKind, GatewayRequestTransport,
    GatewayStreamOutcome, GatewayUsageTool, ProxyGatewayHealthCheckResult, ProxyGatewaySettings,
    ProxyGatewayStatus,
};
use crate::db::SqliteDbState;
use chrono::Utc;
#[cfg(test)]
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, HOST};
use serde_json::json;
#[cfg(test)]
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use crate::host::async_runtime::JoinHandle as TauriJoinHandle;
use crate::host::{AppHandle, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream as TokioTcpStream};

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
const MAX_CONCURRENT_CONNECTIONS: u32 = 128;
const PROVIDER_CACHE_TTL: Duration = Duration::from_secs(30);
const RESTART_BIND_RETRY_ATTEMPTS: u32 = 10;
const RESTART_BIND_RETRY_DELAY: Duration = Duration::from_millis(100);
const BUSY_RESPONSE_BODY: &[u8] = br#"{"error":"gateway_busy","message":"too many connections"}"#;
const INTERNAL_PEER_HEADER: &str = "x-ai-toolbox-internal-peer";

/// Secret shared with the in-process reverse proxy. A loopback TCP peer may
/// present `x-ai-toolbox-internal-peer: <secret>:<client ip>` to supply the
/// real remote address; requests without a valid secret keep the socket peer.
static INTERNAL_PEER_SECRET: RwLock<Option<String>> = RwLock::new(None);
/// Server deployments reject unauthenticated non-local gateway requests even
/// when API key enforcement is switched off.
static SERVER_FAIL_CLOSED: AtomicBool = AtomicBool::new(false);

/// Configure the shared secret that trusts the internal peer-IP header.
/// Passing an empty or whitespace-only string disables the override.
pub fn set_internal_peer_secret(secret: String) {
    let trimmed = secret.trim();
    let stored = (!trimmed.is_empty()).then(|| trimmed.to_string());
    if let Ok(mut guard) = INTERNAL_PEER_SECRET.write() {
        *guard = stored;
    }
}

/// Enable or disable the headless/server fail-closed authentication guard.
/// Desktop builds leave this off, preserving their existing behaviour.
pub fn set_server_fail_closed(enabled: bool) {
    SERVER_FAIL_CLOSED.store(enabled, Ordering::SeqCst);
}

pub(crate) fn server_fail_closed() -> bool {
    SERVER_FAIL_CLOSED.load(Ordering::SeqCst)
}

pub(crate) fn is_unauthenticated_probe_request_for(method: &str, request_target: &str) -> bool {
    upstream::is_unauthenticated_probe_for(method, request_target)
}

/// Fixed-length constant-time byte comparison for shared secrets.
fn constant_time_bytes_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

fn parse_internal_peer_header(value: &str) -> Option<IpAddr> {
    let expected = INTERNAL_PEER_SECRET.read().ok()?.clone()?;
    let prefix_len = expected.len();
    let bytes = value.as_bytes();
    if bytes.get(prefix_len) != Some(&b':') {
        return None;
    }
    if !constant_time_bytes_equal(&bytes[..prefix_len], expected.as_bytes()) {
        return None;
    }
    let ip_text = value.get(prefix_len + 1..)?.trim();
    let ip = ip_text.parse::<IpAddr>().ok()?;
    Some(crate::plugins::api_keys::unmap_ip(ip))
}

/// Remove every internal-peer header and, when the TCP peer is loopback and the
/// secret matches, return the client address it carries. The header is always
/// stripped so it can never reach a plugin or an upstream provider.
fn take_internal_peer_override(
    headers: &mut Vec<(String, String)>,
    tcp_peer_is_loopback: bool,
) -> Option<IpAddr> {
    let mut values = Vec::new();
    headers.retain(|(name, value)| {
        if name.eq_ignore_ascii_case(INTERNAL_PEER_HEADER) {
            values.push(value.clone());
            false
        } else {
            true
        }
    });
    if !tcp_peer_is_loopback || values.len() != 1 {
        return None;
    }
    parse_internal_peer_header(&values[0])
}

fn bind_gateway_listener_with_retry(
    settings: &ProxyGatewaySettings,
) -> Result<super::listen::BoundGatewayListener, String> {
    let mut last_error = None;
    for attempt in 0..RESTART_BIND_RETRY_ATTEMPTS {
        match bind_gateway_listener(settings) {
            Ok(bound) => return Ok(bound),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < RESTART_BIND_RETRY_ATTEMPTS {
                    std::thread::sleep(RESTART_BIND_RETRY_DELAY);
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| "Failed to bind gateway listener".to_string()))
}

fn bind_gateway_listener_with_retry_override(
    override_settings: &ServerListenOverride,
) -> Result<super::listen::BoundGatewayListener, String> {
    let mut last_error = None;
    for attempt in 0..RESTART_BIND_RETRY_ATTEMPTS {
        match bind_gateway_listener_for_server(
            &override_settings.listen_host,
            override_settings.listen_port,
        ) {
            Ok(bound) => return Ok(bound),
            Err(error) => {
                last_error = Some(error);
                if attempt + 1 < RESTART_BIND_RETRY_ATTEMPTS {
                    std::thread::sleep(RESTART_BIND_RETRY_DELAY);
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| "Failed to bind gateway listener".to_string()))
}

/// Server-mode listen override applied by the headless server binary.
///
/// When present, gateway starts and hot restarts bind exactly this host and
/// port instead of the persisted gateway settings. `listen_port == 0` selects
/// an ephemeral loopback port for single-port deployments. The override is
/// never persisted to SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerListenOverride {
    pub listen_host: String,
    pub listen_port: u16,
}

#[derive(Default)]
pub struct ProxyGatewayState {
    pub manager: Mutex<ProxyGatewayManager>,
    pub provider_switch_lock: tokio::sync::Mutex<()>,
    /// Management handle for the optional local privacy model. The gateway
    /// runtime opens the same directory through its own lazy store; keeping the
    /// command store here lets download/status work while the gateway is
    /// stopped. `None` in tests and plugin-only contexts.
    pub(crate) privacy_models: Option<Arc<super::privacy::models::PrivacyModelStore>>,
}

impl ProxyGatewayState {
    pub fn with_model_store(root: PathBuf, db: Option<SqliteDbState>) -> Self {
        let store = Arc::new(super::privacy::models::PrivacyModelStore::with_db(root, db));
        Self {
            manager: Mutex::new(ProxyGatewayManager {
                privacy_model_store: Some(store.clone()),
                ..ProxyGatewayManager::default()
            }),
            provider_switch_lock: tokio::sync::Mutex::new(()),
            privacy_models: Some(store),
        }
    }

    pub(crate) fn privacy_models(
        &self,
    ) -> Result<Arc<super::privacy::models::PrivacyModelStore>, String> {
        self.privacy_models
            .clone()
            .ok_or_else(|| "privacy_model_store_unavailable".to_string())
    }

    pub fn clear_provider_cache(&self) -> Result<(), String> {
        let manager = self
            .manager
            .lock()
            .map_err(|_| "Proxy gateway manager lock poisoned".to_string())?;
        manager.clear_provider_cache()
    }

    /// The socket address of the running gateway listener, or `None` while
    /// the gateway is stopped. Used by the single-port server to reverse proxy
    /// gateway traffic to the locally bound listener.
    pub fn active_listen_addr(&self) -> Option<SocketAddr> {
        let manager = self.manager.lock().ok()?;
        manager.runtime.as_ref().map(|runtime| runtime.addr)
    }

    /// Every local listener address the running gateway rejects as a
    /// self-loopback target: its own listener plus any extra listener
    /// registered for single-port public traffic.
    pub fn self_loopback_listen_addrs(&self) -> Vec<SocketAddr> {
        let Ok(manager) = self.manager.lock() else {
            return Vec::new();
        };
        manager
            .runtime
            .as_ref()
            .map(|runtime| runtime.context.self_loopback_listen_addrs())
            .unwrap_or_default()
    }

    /// Effective maximum HTTP request body size in bytes.
    ///
    /// An active `AI_TOOLBOX_MAX_REQUEST_BODY_MB` environment override wins;
    /// otherwise the running (or last saved) settings value is used, falling
    /// back to the 200 MiB default.
    pub fn effective_max_request_body_bytes(&self) -> usize {
        let settings = match self.manager.lock() {
            Ok(manager) => match manager.runtime.as_ref() {
                Some(runtime) => runtime.context.settings_snapshot(),
                None => manager.last_settings.clone(),
            },
            Err(_) => ProxyGatewaySettings::default(),
        };
        super::types::effective_max_request_body_bytes(&settings)
    }

    /// Read-only check whether `provider_id` / `upstream_model` is cooling
    /// down in the running gateway health registry for any CLI key.
    ///
    /// Returns `false` while the gateway is stopped or when no entry is
    /// cooling. Used by model-router sticky-session management without
    /// mutating or persisting health state.
    pub fn is_provider_model_cooling(&self, provider_id: &str, upstream_model: &str) -> bool {
        let Ok(manager) = self.manager.lock() else {
            return false;
        };
        manager.is_provider_model_cooling(provider_id, upstream_model)
    }
}

pub struct ProxyGatewayManager {
    runtime: Option<ProxyGatewayRuntime>,
    last_settings: ProxyGatewaySettings,
    last_error: Option<String>,
    /// The same lazy store exposed by `ProxyGatewayState`; attaching it keeps
    /// one worker and one cross-request cache for management commands and live
    /// requests.
    privacy_model_store: Option<Arc<super::privacy::models::PrivacyModelStore>>,
    /// Headless server bind override. `None` keeps desktop behavior driven by
    /// persisted settings.
    server_listen_override: Option<ServerListenOverride>,
    /// Extra local listeners guarded against self-loopback forwards, such as
    /// the single-port server's public reverse-proxy listener. Held on the
    /// manager so hot restarts keep the protection.
    extra_loopback_addrs: Vec<SocketAddr>,
}

impl Default for ProxyGatewayManager {
    fn default() -> Self {
        Self {
            runtime: None,
            last_settings: ProxyGatewaySettings::default(),
            last_error: None,
            privacy_model_store: None,
            server_listen_override: None,
            extra_loopback_addrs: Vec::new(),
        }
    }
}

/// Never bind the wildcard host while plugin API key authentication is off.
///
/// The settings command already rejects that combination, but a hand-edited
/// database or a stale in-memory snapshot must not expose every gateway route
/// to the LAN. Falling back to loopback keeps the gateway usable locally.
fn apply_remote_listen_fallback(settings: &mut ProxyGatewaySettings, db: Option<&SqliteDbState>) {
    if settings.listen_host.trim() != "0.0.0.0" {
        return;
    }
    let auth_enabled = db
        .and_then(|db| crate::plugins::store::get_plugin_settings(db).ok())
        .is_some_and(|stored| stored.api_key_auth_enabled);
    if auth_enabled {
        return;
    }
    log::warn!(
        "[proxy-gateway] refusing to listen on 0.0.0.0 while plugin API key authentication is disabled; falling back to 127.0.0.1"
    );
    settings.listen_host = "127.0.0.1".to_string();
}

/// Listen host persisted by the gateway settings or network-access commands.
///
/// A hot restart must bind the host that was just saved, not the address the
/// running listener still reports. An unreadable or invalid record returns
/// `None` so the caller can fall back to the running host.
fn load_persisted_listen_host(db: &SqliteDbState) -> Option<String> {
    super::settings::load_settings_from_sqlite_state(db)
        .ok()
        .and_then(|settings| super::listen::validate_listen_host(&settings.listen_host).ok())
}

/// Tell a running Bun host that the gateway listener moved.
///
/// Only a page-service plugin reads `MAGPIE_ADDR`; the Bun host decides
/// whether a restart is needed and leaves every other process alone. The
/// restart is asynchronous so starting the gateway never waits for Bun.
fn refresh_plugin_host_gateway_addr(manager: Option<crate::plugins::PluginManagerState>) {
    let Some(manager) = manager else {
        return;
    };
    crate::host::async_runtime::spawn(async move {
        if let Err(error) = manager.host().restart_if_gateway_addr_changed().await {
            log::warn!(
                "[proxy-gateway] failed to refresh the plugin host gateway address: {error}"
            );
        }
    });
}

impl ProxyGatewayManager {
    /// Pin every subsequent gateway start/restart to a server-owned listener.
    ///
    /// Port `0` binds an ephemeral port (single-port mode). The override never
    /// touches the persisted gateway settings record.
    pub fn set_server_listen_override(
        &mut self,
        listen_host: impl Into<String>,
        listen_port: u16,
    ) -> Result<(), String> {
        let raw_host = listen_host.into();
        let trimmed = raw_host.trim();
        if trimmed.is_empty() {
            return Err("Server gateway listen host cannot be empty".to_string());
        }
        let normalized_host = if trimmed.eq_ignore_ascii_case("localhost") {
            "127.0.0.1".to_string()
        } else {
            trimmed
                .parse::<IpAddr>()
                .map_err(|_| format!("Invalid server gateway listen host: {trimmed}"))?
                .to_string()
        };
        self.server_listen_override = Some(ServerListenOverride {
            listen_host: normalized_host,
            listen_port,
        });
        Ok(())
    }

    /// Clear a previously installed server listen override (used by tests).
    pub fn clear_server_listen_override(&mut self) {
        self.server_listen_override = None;
    }

    /// Register extra local listener addresses that must be rejected as
    /// self-loopback upstream targets in addition to the gateway's own
    /// listener (for example the single-port public reverse proxy).
    pub fn set_extra_loopback_addrs(&mut self, addrs: Vec<SocketAddr>) {
        self.extra_loopback_addrs = addrs;
        if let Some(runtime) = self.runtime.as_ref() {
            runtime
                .context
                .set_extra_loopback_addrs(self.extra_loopback_addrs.clone());
        }
    }

    /// Remove every extra loopback listener address (server shutdown cleanup).
    pub fn clear_extra_loopback_addrs(&mut self) {
        self.extra_loopback_addrs.clear();
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.context.set_extra_loopback_addrs(Vec::new());
        }
    }

    /// Reserve the live gateway port so loopback OAuth callback replay cannot
    /// contact the gateway itself from the web-approval endpoint.
    fn reserve_server_gateway_port(&self, port: u16) {
        if self.server_listen_override.is_some() {
            crate::coding::oauth_relay::OAuthCallbackRegistry::reserve_port(port);
        }
    }

    pub(crate) fn set_privacy_model_store(
        &mut self,
        store: Arc<super::privacy::models::PrivacyModelStore>,
    ) {
        self.privacy_model_store = Some(store);
    }

    fn attach_privacy_model_store(
        &self,
        mut context: GatewayRuntimeContext,
    ) -> GatewayRuntimeContext {
        if let Some(store) = self.privacy_model_store.clone() {
            context = context.with_privacy_model_store(store);
        }
        context
    }
    pub fn start(&mut self, settings: ProxyGatewaySettings) -> Result<ProxyGatewayStatus, String> {
        self.start_internal(
            settings.clone(),
            GatewayRuntimeContext::new(settings, None, None),
        )
    }

    pub fn start_with_db(
        &mut self,
        settings: ProxyGatewaySettings,
        db: SqliteDbState,
    ) -> Result<ProxyGatewayStatus, String> {
        self.start_internal(
            settings.clone(),
            GatewayRuntimeContext::new(settings, Some(db), None),
        )
    }

    pub fn start_with_context(
        &mut self,
        settings: ProxyGatewaySettings,
        db: SqliteDbState,
        paths: ProxyGatewayPaths,
    ) -> Result<ProxyGatewayStatus, String> {
        self.start_internal(
            settings.clone(),
            GatewayRuntimeContext::new(settings, Some(db), Some(paths)),
        )
    }

    pub fn start_with_context_and_app(
        &mut self,
        settings: ProxyGatewaySettings,
        db: SqliteDbState,
        paths: ProxyGatewayPaths,
        app_handle: AppHandle,
    ) -> Result<ProxyGatewayStatus, String> {
        self.start_internal(
            settings.clone(),
            GatewayRuntimeContext::new(settings, Some(db), Some(paths)).with_app_handle(app_handle),
        )
    }

    /// Hot-restart the running gateway runtime.
    ///
    /// Unlike stop, this does not enforce CLI takeover preflight and does not
    /// change CLI manifests. It rebinds the port the runtime is currently using
    /// (so CLI origins do not drift) while honoring the listen host persisted in
    /// the database, and resets blocking runtime state such as model health
    /// cooldowns, provider cache, and side stores.
    pub fn restart_with_context(
        &mut self,
        db: SqliteDbState,
        paths: ProxyGatewayPaths,
    ) -> Result<ProxyGatewayStatus, String> {
        self.restart_internal(db, paths, None)
    }

    pub fn restart_with_context_and_app(
        &mut self,
        db: SqliteDbState,
        paths: ProxyGatewayPaths,
        app_handle: AppHandle,
    ) -> Result<ProxyGatewayStatus, String> {
        self.restart_internal(db, paths, Some(app_handle))
    }

    fn restart_internal(
        &mut self,
        db: SqliteDbState,
        paths: ProxyGatewayPaths,
        app_handle: Option<AppHandle>,
    ) -> Result<ProxyGatewayStatus, String> {
        if self.runtime.is_none() {
            return Err("Gateway is not running".to_string());
        }

        let live_settings = self
            .runtime
            .as_ref()
            .map(|runtime| runtime.live_settings())
            .unwrap_or_else(|| self.last_settings.clone());
        let server_override = self.server_listen_override.clone();
        let (listen_host, listen_port) = match server_override.as_ref() {
            Some(override_settings) => (
                override_settings.listen_host.clone(),
                override_settings.listen_port,
            ),
            None => {
                let running_listen_host = self
                    .runtime
                    .as_ref()
                    .map(|runtime| runtime.listen_host.clone())
                    .unwrap_or_else(|| live_settings.listen_host.clone());
                // The running listener still reports the old address; bind the host the
                // settings/network-access commands just persisted so switching between
                // 127.0.0.1 and 0.0.0.0 takes effect on hot restart.
                let persisted_host = load_persisted_listen_host(&db).unwrap_or(running_listen_host);
                let running_port = self
                    .runtime
                    .as_ref()
                    .map(|runtime| runtime.listen_port)
                    .unwrap_or(live_settings.listen_port);
                (persisted_host, running_port)
            }
        };

        // Keep the user's original port_auto_select in live settings. Only the
        // restart bind path forces the current port so CLI origins do not drift.
        let mut restart_settings = ProxyGatewaySettings {
            listen_host,
            listen_port,
            ..live_settings
        };
        if server_override.is_none() {
            // The running listener may still be wildcard while authentication was
            // just disabled; never rebind it open.
            apply_remote_listen_fallback(&mut restart_settings, Some(&db));
        }
        let bind_settings = ProxyGatewaySettings {
            listen_host: restart_settings.listen_host.clone(),
            listen_port,
            port_auto_select: false,
            ..restart_settings.clone()
        };

        if let Some(mut runtime) = self.runtime.take() {
            runtime.stop();
        }
        // A plugin page service must not keep calling the old port while the
        // listener is being rebound.
        crate::plugins::set_gateway_addr(None);

        let bound = match server_override.as_ref() {
            Some(override_settings) => bind_gateway_listener_with_retry_override(override_settings),
            None => bind_gateway_listener_with_retry(&bind_settings),
        };
        let bound = match bound {
            Ok(bound) => bound,
            Err(error) => {
                return Err(self.fail_restart_after_stop(restart_settings, error));
            }
        };
        if server_override.is_some() {
            restart_settings.listen_host = bound.listen_host.clone();
            restart_settings.listen_port = bound.listen_port;
        }

        let mut context = GatewayRuntimeContext::new_reset_health(
            restart_settings.clone(),
            Some(db),
            Some(paths),
        );
        context.set_extra_loopback_addrs(self.extra_loopback_addrs.clone());
        if let Some(app_handle) = app_handle {
            context = context.with_app_handle(app_handle);
        }
        context = self.attach_privacy_model_store(context);
        let plugin_manager = context.plugin_manager.clone();

        match ProxyGatewayRuntime::spawn(bound, context) {
            Ok(runtime) => {
                crate::plugins::set_gateway_addr(Some(runtime.addr));
                self.reserve_server_gateway_port(runtime.addr.port());
                self.last_settings = ProxyGatewaySettings {
                    listen_host: runtime.listen_host.clone(),
                    listen_port: runtime.listen_port,
                    ..restart_settings
                };
                self.last_error = None;
                self.runtime = Some(runtime);
                refresh_plugin_host_gateway_addr(plugin_manager);
                Ok(self.status())
            }
            Err(error) => Err(self.fail_restart_after_stop(restart_settings, error)),
        }
    }

    fn fail_restart_after_stop(
        &mut self,
        restart_settings: ProxyGatewaySettings,
        error: impl Into<String>,
    ) -> String {
        let detail = error.into();
        let message = format!(
            "Gateway restart failed and the gateway is now stopped: {detail}. Start the gateway again, or restore CLI direct mode if takeover is still enabled."
        );
        self.last_settings = restart_settings;
        self.last_error = Some(message.clone());
        message
    }

    fn start_internal(
        &mut self,
        settings: ProxyGatewaySettings,
        context: GatewayRuntimeContext,
    ) -> Result<ProxyGatewayStatus, String> {
        if self.runtime.is_some() {
            return Ok(self.status());
        }

        let mut settings = settings;
        let server_override = self.server_listen_override.clone();
        match server_override.as_ref() {
            Some(override_settings) => {
                settings.listen_host = override_settings.listen_host.clone();
                settings.listen_port = override_settings.listen_port;
            }
            None => apply_remote_listen_fallback(&mut settings, context.db.as_ref()),
        }

        let bound = match server_override.as_ref() {
            Some(override_settings) => bind_gateway_listener_for_server(
                &override_settings.listen_host,
                override_settings.listen_port,
            ),
            None => bind_gateway_listener(&settings),
        };
        let bound = match bound {
            Ok(bound) => bound,
            Err(error) => {
                self.last_error = Some(error.clone());
                return Err(error);
            }
        };

        if server_override.is_some() {
            settings.listen_host = bound.listen_host.clone();
            settings.listen_port = bound.listen_port;
        }
        // The context was built from the original settings; publish the values
        // actually used to bind so the host guard and health registry agree.
        context.adopt_bind_settings(settings.clone());
        context.set_extra_loopback_addrs(self.extra_loopback_addrs.clone());

        let context = self.attach_privacy_model_store(context);
        let plugin_manager = context.plugin_manager.clone();
        let runtime = ProxyGatewayRuntime::spawn(bound, context)?;
        crate::plugins::set_gateway_addr(Some(runtime.addr));
        self.reserve_server_gateway_port(runtime.addr.port());
        self.last_settings = ProxyGatewaySettings {
            listen_host: runtime.listen_host.clone(),
            listen_port: runtime.listen_port,
            ..settings
        };
        self.last_error = None;
        self.runtime = Some(runtime);
        // The plugin host may have started while the gateway was stopped and
        // recorded the predicted address; give it the real one now.
        refresh_plugin_host_gateway_addr(plugin_manager);
        Ok(self.status())
    }

    pub fn stop(&mut self) -> Result<ProxyGatewayStatus, String> {
        if let Some(mut runtime) = self.runtime.take() {
            runtime.stop();
        }
        crate::plugins::set_gateway_addr(None);
        Ok(self.status())
    }

    pub fn update_runtime_settings(
        &mut self,
        settings: ProxyGatewaySettings,
    ) -> Result<(), String> {
        self.last_settings = settings.clone();
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.update_settings(settings)?;
        }
        Ok(())
    }

    pub(crate) fn update_privacy_policy(&self, policy: Arc<super::privacy::CompiledPolicy>) {
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.context.privacy.publish(policy);
        }
    }

    /// Live plugin detector manager, or `None` while the gateway is stopped.
    /// The manager itself is owned by the runtime's privacy context.
    // The manager type stays crate-private; the method is public so sibling
    // commands can reach it through the public manager handle.
    #[allow(private_interfaces)]
    pub fn privacy_plugin_models(
        &self,
    ) -> Option<Arc<super::privacy::plugin_models::PluginModelManager>> {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.privacy_plugin_models())
    }

    pub fn clear_provider_cache(&self) -> Result<(), String> {
        if let Some(runtime) = self.runtime.as_ref() {
            runtime.clear_provider_cache()?;
        }
        Ok(())
    }

    pub fn status(&self) -> ProxyGatewayStatus {
        match &self.runtime {
            Some(runtime) => {
                let requests_per_minute_by_cli = runtime.context.request_counts_by_cli();
                ProxyGatewayStatus {
                    running: true,
                    base_url: Some(runtime.base_url.clone()),
                    listen_host: runtime.listen_host.clone(),
                    listen_port: Some(runtime.listen_port),
                    active_connections: runtime.active_connections.load(Ordering::SeqCst),
                    requests_per_minute: requests_per_minute_by_cli.values().sum(),
                    requests_per_minute_by_cli,
                    last_error: None,
                    max_request_body_mb_env_override: super::types::max_request_body_mb_env_override(),
                }
            }
            None => ProxyGatewayStatus::stopped(&self.last_settings, self.last_error.clone()),
        }
    }

    pub fn health_check_address(&self) -> Result<SocketAddr, ProxyGatewayHealthCheckResult> {
        self.runtime
            .as_ref()
            .map(|runtime| runtime.addr)
            .ok_or_else(|| ProxyGatewayHealthCheckResult {
                ok: false,
                status_code: None,
                error: Some("Gateway is not running".to_string()),
            })
    }

    pub fn health_check(&self) -> ProxyGatewayHealthCheckResult {
        match self.health_check_address() {
            Ok(addr) => health_check_socket(addr),
            Err(result) => result,
        }
    }

    /// Snapshot of the gateway's in-flight requests. Empty while stopped.
    pub fn live_requests(&self) -> Vec<super::types::GatewayLiveRequestItem> {
        self.runtime
            .as_ref()
            .map(|runtime| runtime.context.live_requests.snapshot())
            .unwrap_or_default()
    }

    pub fn model_health_items(&self) -> Option<Vec<super::types::GatewayModelHealthItem>> {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.context.health_items())
    }

    pub fn reset_model_health(&self) -> Result<bool, String> {
        match self.runtime.as_ref() {
            Some(runtime) => runtime.context.reset_health(),
            None => Ok(false),
        }
    }

    /// Whether `provider_id` / `upstream_model` is cooling down for any CLI
    /// key in the live health registry. `false` while stopped.
    pub fn is_provider_model_cooling(&self, provider_id: &str, upstream_model: &str) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|runtime| {
                runtime
                    .context
                    .is_provider_model_cooling(provider_id, upstream_model)
            })
    }
}

pub struct ProxyGatewayRuntime {
    addr: SocketAddr,
    listen_host: String,
    listen_port: u16,
    base_url: String,
    running: Arc<AtomicBool>,
    settings: Arc<RwLock<ProxyGatewaySettings>>,
    active_connections: Arc<AtomicU32>,
    context: GatewayRuntimeContext,
    task: Option<GatewayTaskHandle>,
    _owned_runtime: Option<tokio::runtime::Runtime>,
}

enum GatewayTaskHandle {
    Tauri(TauriJoinHandle<()>),
    Tokio(tokio::task::JoinHandle<()>),
}

impl GatewayTaskHandle {
    fn abort(self) {
        match self {
            Self::Tauri(task) => task.abort(),
            Self::Tokio(task) => task.abort(),
        }
    }
}

impl ProxyGatewayRuntime {
    fn live_settings(&self) -> ProxyGatewaySettings {
        self.settings
            .read()
            .map(|settings| settings.clone())
            .unwrap_or_else(|_| ProxyGatewaySettings {
                listen_host: self.listen_host.clone(),
                listen_port: self.listen_port,
                ..ProxyGatewaySettings::default()
            })
    }

    fn spawn(
        bound: super::listen::BoundGatewayListener,
        context: GatewayRuntimeContext,
    ) -> Result<Self, String> {
        let addr = bound
            .listener
            .local_addr()
            .map_err(|error| format!("Failed to read gateway listener address: {error}"))?;
        context.set_listen_addr(addr);
        let running = Arc::new(AtomicBool::new(true));
        let server_running = running.clone();
        let settings = context.settings.clone();
        let active_connections = context.active_connections.clone();
        let runtime_context = context.clone();

        let (task, owned_runtime) = if tokio::runtime::Handle::try_current().is_ok() {
            let listener = TcpListener::from_std(bound.listener)
                .map_err(|error| format!("Failed to create async gateway listener: {error}"))?;
            (
                GatewayTaskHandle::Tauri(crate::host::async_runtime::spawn(run_health_server(
                    listener,
                    server_running,
                    context,
                ))),
                None,
            )
        } else {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("proxy-gateway-runtime")
                .build()
                .map_err(|error| format!("Failed to create proxy gateway runtime: {error}"))?;
            let listener = {
                let _guard = runtime.enter();
                TcpListener::from_std(bound.listener)
                    .map_err(|error| format!("Failed to create async gateway listener: {error}"))?
            };
            let task = runtime.spawn(run_health_server(listener, server_running, context));
            (GatewayTaskHandle::Tokio(task), Some(runtime))
        };

        Ok(Self {
            addr,
            listen_host: bound.listen_host,
            listen_port: bound.listen_port,
            base_url: bound.base_url,
            running,
            settings,
            active_connections,
            context: runtime_context,
            task: Some(task),
            _owned_runtime: owned_runtime,
        })
    }

    fn update_settings(&self, settings: ProxyGatewaySettings) -> Result<(), String> {
        let mut live_settings = self
            .settings
            .write()
            .map_err(|_| "Proxy gateway settings lock poisoned".to_string())?;
        *live_settings = settings;
        self.context.update_health_settings(live_settings.clone());
        self.context.clear_provider_cache()?;
        Ok(())
    }

    fn clear_provider_cache(&self) -> Result<(), String> {
        clear_gateway_provider_selection_cache();
        self.context.clear_provider_cache()
    }

    pub(crate) fn privacy_plugin_models(
        &self,
    ) -> Option<Arc<super::privacy::plugin_models::PluginModelManager>> {
        self.context.privacy.plugin_models()
    }

    fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        self.context.websocket_shutdown.send_replace(true);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(100));
        if let Some(task) = self.task.take() {
            task.abort();
        }
        // A stopped gateway has no in-flight requests; clear the live list so a
        // stopped UI never keeps showing rows that can no longer finish.
        self.context.live_requests.clear();
        self.context.save_health_registry_now();
        if let Some(manager) = self.context.plugin_manager.as_ref() {
            if let Err(error) = manager.rate_limiter().flush_if_dirty() {
                log::warn!("failed to flush channel rate limit state while stopping gateway: {error}");
            }
            if let Err(error) = manager.api_keys().flush_if_dirty() {
                log::warn!("failed to flush API key rate limit state while stopping gateway: {error}");
            }
        }
    }
}

impl Drop for ProxyGatewayRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone)]
struct GatewayRuntimeContext {
    db: Option<SqliteDbState>,
    paths: Option<ProxyGatewayPaths>,
    settings: Arc<RwLock<ProxyGatewaySettings>>,
    active_connections: Arc<AtomicU32>,
    request_rate: Arc<Mutex<observability::RequestRateWindow>>,
    health_registry: Option<Arc<Mutex<ModelHealthRegistry>>>,
    health_path: Option<PathBuf>,
    app_handle: Option<AppHandle>,
    provider_cache: Arc<Mutex<HashMap<GatewayCliKey, ProviderCacheEntry>>>,
    side_stores: side_stores::GatewaySideStores,
    /// In-flight requests shown by the gateway live list. Never persisted.
    live_requests: Arc<live_requests::LiveRequestRegistry>,
    privacy: super::privacy::PrivacyRuntime,
    websocket_shutdown: tokio::sync::watch::Sender<bool>,
    listen_addr: Arc<RwLock<Option<SocketAddr>>>,
    /// Extra local listener addresses (the single-port public reverse proxy)
    /// that must also be rejected when forwarding upstream, so a plugin or
    /// custom channel cannot loop back through the public port.
    extra_loopback_addrs: Arc<RwLock<Vec<SocketAddr>>>,
    /// The route each Magpie root session took, bounded and never persisted.
    /// A page plugin asks `/v1/magpie/route` right after its request finishes.
    magpie_sessions: Arc<Mutex<MagpieSessionCache>>,
    /// Present when the app has the plugin system registered. Proxy gateway
    /// requests then reach plugin providers and run gateway middleware.
    plugin_manager: Option<crate::plugins::PluginManagerState>,
}

/// The route one Magpie root request took, as `/v1/magpie/route` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MagpieSessionRoute {
    pub(super) provider: String,
    pub(super) model: String,
    pub(super) account: Option<String>,
}

/// `session -> route` memory for Magpie page plugins.
///
/// The gateway never persists it: a session is opaque, the map is bounded, and
/// the oldest entry is evicted once the cap is reached.
#[derive(Default)]
struct MagpieSessionCache {
    routes: HashMap<String, MagpieSessionRoute>,
    order: VecDeque<String>,
}

const MAGPIE_SESSION_CACHE_CAPACITY: usize = 256;

impl MagpieSessionCache {
    fn record(&mut self, session: &str, route: MagpieSessionRoute) {
        if self.routes.insert(session.to_string(), route).is_none() {
            self.order.push_back(session.to_string());
        }
        while self.order.len() > MAGPIE_SESSION_CACHE_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.routes.remove(&evicted);
            }
        }
    }

    fn get(&self, session: &str) -> Option<MagpieSessionRoute> {
        self.routes.get(session).cloned()
    }
}

#[derive(Clone)]
struct ProviderCacheEntry {
    loaded_at: Instant,
    selection: Option<providers::GatewayProviderSelection>,
    providers: Vec<providers::UpstreamProvider>,
}

#[derive(Clone)]
struct ProviderCandidates {
    selection: Option<providers::GatewayProviderSelection>,
    providers: Vec<providers::UpstreamProvider>,
}

impl GatewayRuntimeContext {
    fn new(
        settings: ProxyGatewaySettings,
        db: Option<SqliteDbState>,
        paths: Option<ProxyGatewayPaths>,
    ) -> Self {
        Self::new_with_health_mode(settings, db, paths, false)
    }

    fn new_reset_health(
        settings: ProxyGatewaySettings,
        db: Option<SqliteDbState>,
        paths: Option<ProxyGatewayPaths>,
    ) -> Self {
        Self::new_with_health_mode(settings, db, paths, true)
    }

    fn new_with_health_mode(
        settings: ProxyGatewaySettings,
        db: Option<SqliteDbState>,
        paths: Option<ProxyGatewayPaths>,
        reset_health: bool,
    ) -> Self {
        let health_path = paths.as_ref().map(|paths| paths.model_health_path());
        let health_registry = health_path.as_ref().map(|path| {
            let registry = if reset_health {
                let registry = ModelHealthRegistry::new(settings.clone());
                if let Err(error) = registry.save(path) {
                    log::warn!(
                        "Failed to reset proxy gateway model health during restart: {error}"
                    );
                }
                registry
            } else {
                ModelHealthRegistry::load(path, settings.clone()).unwrap_or_else(|error| {
                    log::warn!("Failed to load proxy gateway model health at startup: {error}");
                    ModelHealthRegistry::new(settings.clone())
                })
            };
            Arc::new(Mutex::new(registry))
        });
        Self {
            privacy: super::privacy::PrivacyRuntime::new(db.as_ref(), paths.as_ref()),
            db,
            paths,
            settings: Arc::new(RwLock::new(settings)),
            active_connections: Arc::new(AtomicU32::new(0)),
            request_rate: Arc::new(Mutex::new(observability::RequestRateWindow::default())),
            health_registry,
            health_path,
            app_handle: None,
            provider_cache: Arc::new(Mutex::new(HashMap::new())),
            side_stores: side_stores::GatewaySideStores::default(),
            live_requests: Arc::new(live_requests::LiveRequestRegistry::new()),
            websocket_shutdown: tokio::sync::watch::channel(false).0,
            listen_addr: Arc::new(RwLock::new(None)),
            extra_loopback_addrs: Arc::new(RwLock::new(Vec::new())),
            magpie_sessions: Arc::new(Mutex::new(MagpieSessionCache::default())),
            plugin_manager: None,
        }
    }

    /// Remember the route one Magpie root session took.
    fn record_magpie_session_route(&self, session: &str, route: MagpieSessionRoute) {
        let session = session.trim();
        if session.is_empty() {
            return;
        }
        if let Ok(mut cache) = self.magpie_sessions.lock() {
            cache.record(session, route);
        }
    }

    /// The route a previously seen Magpie session took, if it is still in the
    /// bounded cache.
    fn magpie_session_route(&self, session: &str) -> Option<MagpieSessionRoute> {
        self.magpie_sessions
            .lock()
            .ok()
            .and_then(|cache| cache.get(session.trim()))
    }

    fn set_listen_addr(&self, addr: SocketAddr) {
        if let Ok(mut guard) = self.listen_addr.write() {
            *guard = Some(addr);
        }
    }

    pub(super) fn listen_addr(&self) -> Option<SocketAddr> {
        self.listen_addr.read().ok().and_then(|guard| *guard)
    }

    fn set_extra_loopback_addrs(&self, addrs: Vec<SocketAddr>) {
        if let Ok(mut guard) = self.extra_loopback_addrs.write() {
            *guard = addrs;
        }
    }

    pub(super) fn extra_loopback_addrs(&self) -> Vec<SocketAddr> {
        self.extra_loopback_addrs
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// The gateway listener first, followed by every registered extra local
    /// listener (deduplicated), for self-loopback rejection.
    pub(super) fn self_loopback_listen_addrs(&self) -> Vec<SocketAddr> {
        let mut addrs = Vec::new();
        if let Some(addr) = self.listen_addr() {
            addrs.push(addr);
        }
        for addr in self.extra_loopback_addrs() {
            if !addrs.contains(&addr) {
                addrs.push(addr);
            }
        }
        addrs
    }

    /// Rebuild the privacy runtime around the management store handle. Called
    /// before the listener starts, so in-flight requests never observe a swap.
    fn with_privacy_model_store(
        mut self,
        store: Arc<super::privacy::models::PrivacyModelStore>,
    ) -> Self {
        self.privacy = super::privacy::PrivacyRuntime::new_with_model_store(
            self.db.as_ref(),
            self.paths.as_ref(),
            Some(store),
        );
        self
    }

    fn with_app_handle(mut self, app_handle: AppHandle) -> Self {
        // The plugin manager is registered as managed state before the gateway
        // can start, so every app-driven construction picks it up here without
        // changing the existing start/restart signatures (tests keep building
        // contexts without an app handle).
        if self.plugin_manager.is_none() {
            self.plugin_manager = app_handle
                .try_state::<crate::plugins::PluginManagerState>()
                .map(|manager| manager.inner().clone());
        }
        self.live_requests.set_app_handle(app_handle.clone());
        self.app_handle = Some(app_handle);
        self
    }

    pub(super) fn with_plugin_manager(
        mut self,
        manager: crate::plugins::PluginManagerState,
    ) -> Self {
        self.plugin_manager = Some(manager);
        self
    }

    fn middleware(&self) -> Option<&Arc<crate::plugins::middleware_rt::MiddlewareRuntime>> {
        self.plugin_manager
            .as_ref()
            .map(|manager| manager.middleware())
    }

    /// Show at most one desktop notification for a finished request, and only
    /// when the policy snapshot attached to it asked for one. Tests build a
    /// context without an app handle, and in-app connectivity tests carry a
    /// provider override, so neither can pop a system notification.
    fn notify_privacy_masked(&self, response: &self::http_io::DebugHttpResponse) {
        let Some(app) = self.app_handle.as_ref() else {
            return;
        };
        let Some(privacy) = response.privacy.as_ref() else {
            return;
        };
        if !privacy.notify_masked() {
            return;
        }
        self::privacy_notify::notify_privacy_masked(app, &privacy.detail());
    }

    fn record_request_arrival(&self, cli_key: GatewayCliKey) {
        if let Ok(mut window) = self.request_rate.lock() {
            window.record(Instant::now(), cli_key);
        }
    }

    fn request_counts_by_cli(&self) -> HashMap<GatewayCliKey, u64> {
        self.request_rate
            .lock()
            .map(|mut window| window.counts_by_cli(Instant::now()))
            .unwrap_or_default()
    }

    #[cfg(test)]
    fn requests_per_minute(&self) -> u64 {
        self.request_counts_by_cli().values().sum()
    }

    fn settings_snapshot(&self) -> ProxyGatewaySettings {
        self.settings
            .read()
            .map(|settings| settings.clone())
            .unwrap_or_else(|_| {
                let mut settings = ProxyGatewaySettings::default();
                settings.request_log_enabled = false;
                settings.metrics_enabled = false;
                settings.store_request_body = false;
                settings.store_headers = false;
                settings.store_response_body = false;
                settings
            })
    }

    fn health_items(&self) -> Option<Vec<super::types::GatewayModelHealthItem>> {
        let registry = self.health_registry.as_ref()?;
        let mut registry = registry.lock().ok()?;
        registry.refresh_due_cooldowns(Utc::now());
        Some(registry.health_items())
    }

    fn reset_health(&self) -> Result<bool, String> {
        let Some(registry) = self.health_registry.as_ref() else {
            return Ok(false);
        };
        let mut registry = registry
            .lock()
            .map_err(|_| "Proxy gateway model health registry lock poisoned".to_string())?;
        registry.reset();
        if let Some(path) = self.health_path.as_ref() {
            // Persistence is part of the reset: a success response that leaves
            // the old cooldowns on disk would resurrect them after a restart.
            registry.save(path)?;
        }
        Ok(true)
    }

    /// Whether `provider_id` / `upstream_model` is cooling down under any CLI
    /// key. Model-router health keys embed the route's `cli_key`, so checking
    /// every CLI family keeps this lookup independent of which pipeline a
    /// `/plugin/model-router` route borrowed.
    fn is_provider_model_cooling(&self, provider_id: &str, upstream_model: &str) -> bool {
        const ALL_CLI_KEYS: [GatewayCliKey; 10] = [
            GatewayCliKey::Claude,
            GatewayCliKey::ClaudeDesktop,
            GatewayCliKey::Codex,
            GatewayCliKey::Grok,
            GatewayCliKey::Kimi,
            GatewayCliKey::Gemini,
            GatewayCliKey::Antigravity,
            GatewayCliKey::OpenCode,
            GatewayCliKey::Workbuddy,
            GatewayCliKey::Codebuddy,
        ];
        let Some(registry) = self.health_registry.as_ref() else {
            return false;
        };
        let Ok(registry) = registry.lock() else {
            return false;
        };
        let now = Utc::now();
        let provider_id = provider_id.trim();
        let upstream_model = upstream_model.trim();
        if provider_id.is_empty() || upstream_model.is_empty() {
            return false;
        }
        ALL_CLI_KEYS.into_iter().any(|cli_key| {
            !registry.is_model_available(
                &super::types::ProviderModelHealthKey {
                    cli_key,
                    provider_id: provider_id.to_string(),
                    upstream_model_id: upstream_model.to_string(),
                },
                now,
            )
        })
    }

    /// Publish the settings the listener was actually bound with.
    ///
    /// `start_internal` may downgrade a wildcard host when API key
    /// authentication is off; the runtime snapshot must match the real bind so
    /// the host guard and health registry behave consistently.
    fn adopt_bind_settings(&self, settings: ProxyGatewaySettings) {
        if let Ok(mut guard) = self.settings.write() {
            *guard = settings.clone();
        }
        self.update_health_settings(settings);
    }

    fn update_health_settings(&self, settings: ProxyGatewaySettings) {
        if let Some(registry) = self.health_registry.as_ref() {
            if let Ok(mut registry) = registry.lock() {
                registry.update_settings(settings);
            }
        }
    }

    fn clear_provider_cache(&self) -> Result<(), String> {
        let mut cache = self
            .provider_cache
            .lock()
            .map_err(|_| "Proxy gateway provider cache lock poisoned".to_string())?;
        cache.clear();
        Ok(())
    }

    async fn load_candidate_providers(
        &self,
        db: &SqliteDbState,
        cli_key: GatewayCliKey,
    ) -> Result<ProviderCandidates, String> {
        let now = Instant::now();
        let settings = self.settings_snapshot();
        let selection =
            providers::load_gateway_provider_selection_async(self.paths.as_ref(), cli_key).await?;
        if let Ok(cache) = self.provider_cache.lock() {
            if let Some(entry) = cache.get(&cli_key) {
                if now.duration_since(entry.loaded_at) <= PROVIDER_CACHE_TTL
                    && entry.selection == selection
                {
                    return Ok(ProviderCandidates {
                        selection: entry.selection.clone(),
                        providers: entry.providers.clone(),
                    });
                }
            }
        }

        let providers = providers::load_candidate_providers_with_settings_and_selection(
            db,
            cli_key,
            Some(&settings),
            selection.as_ref(),
            self.listen_addr(),
        )
        .await?;
        if let Ok(mut cache) = self.provider_cache.lock() {
            cache.insert(
                cli_key,
                ProviderCacheEntry {
                    loaded_at: now,
                    selection: selection.clone(),
                    providers: providers.clone(),
                },
            );
        }
        Ok(ProviderCandidates {
            selection,
            providers,
        })
    }

    /// Plugin CLI candidates. The package declares the (possibly shared)
    /// takeover and provider scopes; the manifest remains the fallback when
    /// the package cannot be discovered. Provider selection itself lives in
    /// the resolved provider scope's `cli_provider` rows.
    async fn load_agent_candidate_providers(
        &self,
        db: &SqliteDbState,
        agent_id: &str,
        cli_key: GatewayCliKey,
    ) -> Result<ProviderCandidates, String> {
        let settings = self.settings_snapshot();
        let mut takeover_scope = agent_id.to_string();
        let mut provider_scope = format!("agent:{agent_id}");
        let mut supports_failover = false;
        if let Some(manager) = self.plugin_manager.as_ref() {
            if let Ok(discovery) = crate::plugins::agent_rt::discovery_for_manager(manager) {
                if let Some(agent) = discovery.agents.iter().find(|agent| agent.id == agent_id) {
                    takeover_scope = agent.takeover_scope().to_string();
                    provider_scope = agent.provider_scope();
                    supports_failover = agent.ui.supports_failover;
                }
            }
        }
        if let Some(metadata) = self.paths.as_ref().and_then(|paths| {
            super::cli_proxy::agent::manifest_runtime_metadata(paths, &takeover_scope)
        }) {
            if let Some(scope) = metadata.provider_scope {
                provider_scope = scope;
            }
            supports_failover = metadata.supports_failover;
        }
        let providers = providers::load_agent_candidate_providers(
            db,
            &provider_scope,
            cli_key,
            Some(&settings),
            supports_failover,
            self.listen_addr(),
        )
        .await?;
        Ok(ProviderCandidates {
            selection: None,
            providers,
        })
    }

    fn save_health_registry_async(&self) {
        let (Some(registry), Some(path)) =
            (self.health_registry.as_ref(), self.health_path.clone())
        else {
            return;
        };
        let Ok(snapshot) = registry.lock().map(|registry| registry.clone()) else {
            log::warn!("Failed to snapshot proxy gateway model health: lock poisoned");
            return;
        };
        crate::host::async_runtime::spawn_blocking(move || {
            if let Err(error) = snapshot.save(&path) {
                log::warn!("Failed to flush proxy gateway model health: {error}");
            }
        });
    }

    fn save_health_registry_now(&self) {
        let (Some(registry), Some(path)) =
            (self.health_registry.as_ref(), self.health_path.as_ref())
        else {
            return;
        };
        let Ok(registry) = registry.lock() else {
            log::warn!("Failed to save proxy gateway model health: lock poisoned");
            return;
        };
        if let Err(error) = registry.save(path) {
            log::warn!("Failed to save proxy gateway model health: {error}");
        }
    }
}

struct ActiveConnectionGuard {
    counter: Arc<AtomicU32>,
}

impl ActiveConnectionGuard {
    fn try_new(counter: Arc<AtomicU32>, max_connections: u32) -> Option<Self> {
        let mut current = counter.load(Ordering::SeqCst);
        loop {
            if current >= max_connections {
                return None;
            }
            match counter.compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(Self { counter }),
                Err(next_current) => current = next_current,
            }
        }
    }
}

impl Drop for ActiveConnectionGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn run_health_server(
    listener: TcpListener,
    running: Arc<AtomicBool>,
    context: GatewayRuntimeContext,
) {
    while running.load(Ordering::SeqCst) {
        match listener.accept().await {
            Ok((stream, peer_addr)) => {
                let request_context = context.clone();
                tokio::spawn(async move {
                    let mut stream = stream;
                    if let Err(error) = handle_connection(&mut stream, &request_context).await {
                        log::warn!(
                            "[proxy-gateway] request_error peer={} error={}",
                            peer_addr,
                            error
                        );
                    }
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

async fn handle_connection(
    stream: &mut TokioTcpStream,
    context: &GatewayRuntimeContext,
) -> std::io::Result<()> {
    let max_body_bytes =
        super::types::effective_max_request_body_bytes(&context.settings_snapshot());
    handle_connection_with_body_limit(stream, context, max_body_bytes).await
}

/// Read the peer address of one gateway connection.
///
/// IPv4-mapped IPv6 (`::ffff:192.0.2.10`) is unwrapped so every later check
/// sees the IPv4 form the user configured.
fn peer_ip_addr(stream: &TokioTcpStream) -> Option<IpAddr> {
    stream
        .peer_addr()
        .ok()
        .map(|addr| crate::plugins::api_keys::unmap_ip(addr.ip()))
}

async fn handle_connection_with_body_limit(
    stream: &mut TokioTcpStream,
    context: &GatewayRuntimeContext,
    max_body_bytes: usize,
) -> std::io::Result<()> {
    let Some(_active_connection) = ActiveConnectionGuard::try_new(
        context.active_connections.clone(),
        MAX_CONCURRENT_CONNECTIONS,
    ) else {
        // Concurrent connection cap reached: respond 503 and close. This path
        // never enters request observability, so log it here so a saturated
        // gateway does not fail silently.
        let peer = stream
            .peer_addr()
            .map(|addr| addr.to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        log::warn!(
            "[proxy-gateway] connection rejected peer={} active={} max={}",
            peer,
            context.active_connections.load(Ordering::SeqCst),
            MAX_CONCURRENT_CONNECTIONS
        );
        write_busy_response(stream).await?;
        return Ok(());
    };
    let request_id = NEXT_REQUEST_ID.fetch_add(1, Ordering::SeqCst);
    let started_at = Utc::now();
    let started_instant = Instant::now();
    let settings = context.settings_snapshot();
    let mut request = match read_http_request_with_limit(stream, request_id, max_body_bytes).await {
        Ok(request) => request,
        Err(ReadHttpRequestError::BodyTooLarge {
            request,
            declared_bytes,
            received_bytes,
            limit_bytes,
        }) => {
            let peer = stream
                .peer_addr()
                .map(|addr| addr.to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            log::warn!(
                "[proxy-gateway] request_body_too_large peer={} method={} path={} declared_bytes={:?} received_bytes={} limit_bytes={}",
                peer,
                request.method,
                super::request_log::redact_request_path(&request.path),
                declared_bytes,
                received_bytes,
                limit_bytes,
            );
            let mut response = request_body_too_large_response(
                &request.path,
                declared_bytes,
                limit_bytes,
                "Gateway request body exceeds the maximum allowed size",
            );
            response.client_ip = peer_ip_addr(stream).map(|ip| ip.to_string());
            response.user_agent = self::http_io::request_user_agent(&request);
            let write_result =
                write_response(stream, &mut response, started_instant, &settings).await;
            let _ = stream.shutdown().await;
            // Give the peer a brief window to read the 413 before dropping the
            // socket while unread request-body bytes may still be in flight.
            let _ = tokio::time::timeout(Duration::from_millis(50), async {
                let mut discard = [0_u8; 4096];
                let mut drained = 0_usize;
                while drained < 64 * 1024 {
                    match stream.read(&mut discard).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => drained += n,
                    }
                }
            })
            .await;
            let ended_at = Utc::now();
            observability::record_gateway_observability(
                &request, &response, context, started_at, ended_at,
            );
            return write_result;
        }
        Err(ReadHttpRequestError::Io(error)) => {
            // Header/body read failure (2s header / 30s body timeout, header oversize,
            // peer reset). No parsed request exists, so this can never enter
            // request observability; log a distinct reason here so these dead
            // connections are not only the generic accept-loop warn.
            let peer = stream
                .peer_addr()
                .map(|addr| addr.to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            log::warn!(
                "[proxy-gateway] request_read_failed peer={} error={}",
                peer,
                error
            );
            return Err(error);
        }
    };

    let tcp_peer_ip = peer_ip_addr(stream);
    let tcp_peer_is_loopback =
        tcp_peer_ip.is_some_and(crate::plugins::api_keys::is_loopback_ip);
    // Consume the internal reverse-proxy header before any routing, logging or
    // forwarding code sees it. Only a loopback TCP peer with the shared secret
    // can override the effective client address.
    let effective_peer_ip =
        take_internal_peer_override(&mut request.headers, tcp_peer_is_loopback)
            .or(tcp_peer_ip);
    let effective_peer_is_loopback =
        effective_peer_ip.is_some_and(crate::plugins::api_keys::is_loopback_ip);

    if let Some(rejection) =
        check_local_browser_guard(&request, context.listen_addr(), &settings.listen_host)
    {
        let peer = stream
            .peer_addr()
            .map(|addr| addr.to_string())
            .unwrap_or_else(|_| "unknown".to_string());
        log::warn!(
            "[proxy-gateway] browser_guard_rejected peer={} method={} path={} reason={}",
            peer,
            request.method,
            super::request_log::redact_request_path(&request.path),
            rejection.note
        );
        let mut response = rejection;
        return write_response(stream, &mut response, started_instant, &settings).await;
    }

    if websocket::is_upgrade_request(&request) {
        // WebSocket upgrades only exist on provider routes. In server
        // fail-closed mode a valid API key and IP allowlist admit a non-local
        // upgrade; desktop builds keep rejecting non-local upgrades.
        if !effective_peer_is_loopback {
            if server_fail_closed() {
                let gateway_options = GatewayRequestOptions {
                    is_loopback_peer: false,
                    peer_ip: effective_peer_ip,
                    ..GatewayRequestOptions::default()
                };
                if let Err(mut response) = authorize_server_fail_closed_request(
                    &request,
                    context,
                    &gateway_options,
                ) {
                    response.client_ip =
                        effective_peer_ip.map(|ip| crate::plugins::api_keys::unmap_ip(ip).to_string());
                    response.user_agent = self::http_io::request_user_agent(&request);
                    return write_response(stream, &mut response, started_instant, &settings).await;
                }
            } else {
                let mut response = json_response(
                    403,
                    "Forbidden",
                    json!({
                        "error": "remote_route_forbidden",
                        "message": "Only authenticated /plugin/* routes are accessible from non-local addresses.",
                    }),
                    "remote_access",
                    None,
                    "rejected a non-local WebSocket upgrade",
                );
                response.error_category = Some("remote_route_forbidden".to_string());
                response.auth_outcome = Some("rejected_remote_auth".to_string());
                response.client_ip =
                    effective_peer_ip.map(|ip| crate::plugins::api_keys::unmap_ip(ip).to_string());
                response.user_agent = self::http_io::request_user_agent(&request);
                return write_response(stream, &mut response, started_instant, &settings).await;
            }
        }
        return websocket::handle_upgrade_with_limit(stream, request, context, max_body_bytes)
            .await;
    }

    // Register the in-flight row before routing so the UI can show the request
    // immediately. The guard's trace id becomes the final usage id fallback, so
    // the live row and the persisted row share one identity.
    let mut live_request: Option<Arc<LiveRequestGuard>> = None;
    // Codex Desktop official-login clients may send zstd-compressed JSON bodies.
    // Decode before routing/JSON parsing so passthrough and conversion both see plain JSON.
    let mut response = match decode_inbound_request_body_with_limit(&mut request, max_body_bytes) {
        Ok(()) => {
            live_request = begin_live_request(&request, context, &settings, effective_peer_ip);
            // The plugin tools MCP endpoint executes local tools, so routing
            // needs to know whether this connection really came from this
            // machine (after any verified internal-proxy override).
            let gateway_options = GatewayRequestOptions {
                is_loopback_peer: effective_peer_is_loopback,
                peer_ip: effective_peer_ip,
                live_request: live_request.clone(),
                ..GatewayRequestOptions::default()
            };
            route_request_with_options(&request, context, &gateway_options).await
        }
        Err(InboundBodyDecodeError::TooLarge {
            encoding,
            compressed_bytes,
            limit_bytes,
        }) => {
            let peer = stream
                .peer_addr()
                .map(|addr| addr.to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            log::warn!(
                "[proxy-gateway] request_decompressed_body_too_large peer={} method={} path={} encoding={} compressed_bytes={} limit_bytes={}",
                peer,
                request.method,
                super::request_log::redact_request_path(&request.path),
                encoding,
                compressed_bytes,
                limit_bytes,
            );
            // Drop the raw compressed bytes so oversize rejections never store payload bodies.
            request.body.clear();
            request_body_too_large_response(
                &request.path,
                None,
                limit_bytes,
                &format!("Decompressed gateway request body ({encoding}) exceeds the maximum allowed size"),
            )
        }
        Err(InboundBodyDecodeError::Invalid(message)) => {
            let mut response = json_response(
                400,
                "Bad Request",
                json!({
                    "error": "invalid_request",
                    "message": message,
                }),
                "request_decode",
                None,
                &message,
            );
            response.error_category = Some("invalid_request".to_string());
            if context.privacy.enabled() {
                response.error_category = Some("privacy_request_blocked".to_string());
                response.note =
                    "Privacy protection rejected an undecodable request body".to_string();
            }
            response
        }
    };
    if response.client_ip.is_none() {
        response.client_ip =
            effective_peer_ip.map(|ip| crate::plugins::api_keys::unmap_ip(ip).to_string());
    }
    if response.user_agent.is_none() {
        response.user_agent = self::http_io::request_user_agent(&request);
    }
    if response.live_request.is_none() {
        response.live_request = live_request;
    }
    let write_result = write_response(stream, &mut response, started_instant, &settings).await;
    let ended_at = Utc::now();
    if let Err(error) = &write_result {
        // A stream that already delivered its terminal event succeeded; a later
        // write failure (the trailing `0\r\n\r\n` / final flush) must not attach
        // a failure category or overwrite the note — the request is a success.
        let stream_already_succeeded = response.stream_outcome == GatewayStreamOutcome::Completed;
        if response.error_category.is_none() && !stream_already_succeeded {
            response.error_category = Some("client_write_failed".to_string());
        }
        // `write_streaming_body` classifies stream failures itself (idle timeout,
        // upstream stream error, no-terminal-event, pre-terminal disconnect);
        // only fall back to the raw write error when it did not produce a richer
        // reason, and never for an already-succeeded stream.
        if !stream_already_succeeded
            && (response.stream_outcome == GatewayStreamOutcome::NotStreaming
                || response.note.trim().is_empty())
        {
            response.note = format!("failed to write gateway response to client: {error}");
        }
    }
    amend_health_after_stream(context, &response);
    observability::record_gateway_observability(&request, &response, context, started_at, ended_at);
    write_result
}

/// Register an in-flight row for a business request.
///
/// Skipped exactly where observability is skipped (health checks, CLI/plugin
/// route probes, the tools MCP endpoint) plus the local `/api/hello` warm-up,
/// so the live list only ever shows requests that will also be persisted.
/// Disabling both request logging and metrics turns persistence off, so the
/// live row is skipped as well.
fn begin_live_request(
    request: &DebugHttpRequest,
    context: &GatewayRuntimeContext,
    settings: &ProxyGatewaySettings,
    peer_ip: Option<IpAddr>,
) -> Option<Arc<LiveRequestGuard>> {
    if !settings.request_log_enabled && !settings.metrics_enabled {
        return None;
    }
    let (request_path, _) = self::routes::split_request_target(&request.path);
    let root_compat_enabled = context
        .plugin_manager
        .as_ref()
        .is_some_and(|manager| manager.model_router().root_compat_enabled());
    if request_path == crate::plugins::tools_mcp::MCP_PATH
        || request_path == crate::plugins::tools_mcp::MCP_ALIAS_PATH
        || (root_compat_enabled && request_path == "/mcp")
    {
        return None;
    }
    if self::observability::should_skip_observability(&request.method, &request_path) {
        return None;
    }
    if matches!(request.method.as_str(), "GET" | "HEAD") && request_path == "/api/hello" {
        return None;
    }

    let (cli_key, route_name, app_type, forwarded_path) =
        if let Some(agent_route) = self::routes::match_agent_route(&request.path) {
            match agent_route.kind {
                AgentRouteKind::Probe | AgentRouteKind::Models | AgentRouteKind::Telemetry => {
                    return None;
                }
                AgentRouteKind::Inference { .. } => (
                    GatewayUsageTool::Agent,
                    "agent".to_string(),
                    format!("agent:{}", agent_route.agent_id),
                    agent_route.forwarded_path.clone(),
                ),
            }
        } else if let Some(plugin_route) = self::routes::match_plugin_route(&request.path) {
            match plugin_route.kind {
                PluginRouteKind::Probe | PluginRouteKind::Models { .. } => return None,
                PluginRouteKind::Inference { .. } | PluginRouteKind::NonChat { .. } => {
                    let app_type = self::observability::app_type_for_request(
                        request,
                        context.paths.as_ref(),
                        context.plugin_manager.as_ref(),
                    )
                    .unwrap_or_else(|| GatewayUsageTool::Plugin.as_str().to_string());
                    let cli_key = super::usage_stats::cli_key_from_app_type(&app_type)
                        .unwrap_or(GatewayUsageTool::Plugin);
                    (
                        cli_key,
                        "plugin".to_string(),
                        app_type,
                        plugin_route.forwarded_path.clone(),
                    )
                }
            }
        } else if root_compat_enabled
            && !self::upstream::request_uses_trusted_gateway_host_token(request)
            && match_root_model_router_route(&request.path).is_some()
        {
            let plugin_route = match_root_model_router_route(&request.path)
                .expect("root model router route checked above");
            match plugin_route.kind {
                PluginRouteKind::Probe | PluginRouteKind::Models { .. } => return None,
                PluginRouteKind::Inference { .. } | PluginRouteKind::NonChat { .. } => {
                    let app_type = self::observability::app_type_for_request(
                        request,
                        context.paths.as_ref(),
                        context.plugin_manager.as_ref(),
                    )
                    .unwrap_or_else(|| GatewayUsageTool::Plugin.as_str().to_string());
                    let cli_key = super::usage_stats::cli_key_from_app_type(&app_type)
                        .unwrap_or(GatewayUsageTool::Plugin);
                    (
                        cli_key,
                        "plugin".to_string(),
                        app_type,
                        plugin_route.forwarded_path.clone(),
                    )
                }
            }
        } else if let Some(magpie_route) = match_magpie_compat_route(&request.path) {
            match magpie_route.kind {
                MagpieCompatRouteKind::Models
                | MagpieCompatRouteKind::Quotas
                | MagpieCompatRouteKind::Route
                | MagpieCompatRouteKind::Notify => return None,
                MagpieCompatRouteKind::Inference { .. } | MagpieCompatRouteKind::NonChat { .. } => {
                    let app_type = self::observability::app_type_for_request(
                        request,
                        context.paths.as_ref(),
                        context.plugin_manager.as_ref(),
                    )
                    .unwrap_or_else(|| GatewayUsageTool::Plugin.as_str().to_string());
                    let cli_key = super::usage_stats::cli_key_from_app_type(&app_type)
                        .unwrap_or(GatewayUsageTool::Plugin);
                    (
                        cli_key,
                        "magpie".to_string(),
                        app_type,
                        magpie_route.forwarded_path.clone(),
                    )
                }
            }
        } else if let Some(route) = match_gateway_route(&request.path) {
            (
                route.cli_key.into(),
                route.route_name.to_string(),
                route.cli_key.as_str().to_string(),
                route.forwarded_path.clone(),
            )
        } else {
            return None;
        };

    // One body parse feeds every hint; the previous helpers each deserialized
    // the entire payload.
    let hints = self::live_requests::LiveRequestBodyHints::extract(
        &request.body,
        &forwarded_path,
        &request.path,
    );
    let init = LiveRequestInit {
        // Same id shape the usage log uses as its fallback key; generated once
        // so the in-flight row and the persisted row cannot diverge.
        trace_id: format!("gw-{}", crate::coding::db_id::db_new_id()),
        cli_key: Some(cli_key),
        app_type,
        route_name,
        method: request.method.clone(),
        path: super::request_log::redact_request_path(&request.path),
        requested_model: hints.requested_model,
        reasoning_effort: hints.reasoning_effort,
        service_tier: hints.service_tier,
        request_kind: GatewayRequestKind::Request,
        transport: GatewayRequestTransport::Http,
        phase: GatewayLiveRequestPhase::Connecting,
        is_streaming: hints.is_streaming,
        client_ip: peer_ip.map(|ip| crate::plugins::api_keys::unmap_ip(ip).to_string()),
        user_agent: self::http_io::request_user_agent(request),
    };
    Some(context.live_requests.begin(init))
}

/// Reconcile provider health with the *actual* stream outcome. The first-chunk
/// probe (`upstream.rs`) records `record_health_success` as soon as the probe
/// passes — before `write_streaming_body` consumes the stream — so a mid-stream
/// idle timeout / upstream stream error / no-terminal-event / pre-terminal
/// disconnect is not reflected in health. Here, after the response is fully
/// written, correct the health record for non-success streaming outcomes.
/// `Completed` and `NotStreaming` are left alone (already settled);
/// `Canceled` (client disconnect) is health-neutral by design
/// (`GatewayFailureKind::ClientCancelled` scores 0).
fn amend_health_after_stream(
    context: &GatewayRuntimeContext,
    response: &self::http_io::DebugHttpResponse,
) {
    if !response.is_streaming
        || response
            .privacy
            .as_ref()
            .is_some_and(|privacy| privacy.detail().failed)
    {
        return;
    }
    let (Some(cli_key), Some(provider_id), Some(upstream_model_id)) = (
        response.cli_key,
        response.provider_id.as_deref(),
        response.upstream_model_id.as_deref(),
    ) else {
        return;
    };
    let health_key = super::types::ProviderModelHealthKey {
        cli_key,
        provider_id: provider_id.to_string(),
        upstream_model_id: upstream_model_id.to_string(),
    };
    let changed = match response.stream_outcome {
        GatewayStreamOutcome::Completed | GatewayStreamOutcome::NotStreaming => false,
        // A protocol-legal `response.incomplete` (`max_tokens` / content
        // filter) delivered by the upstream is not an upstream failure. Only an
        // EOF truncation with no terminal event is (F-1).
        GatewayStreamOutcome::Incomplete if !response.stream_terminal_delivered => {
            self::upstream::record_health_failure(
                context,
                &health_key,
                crate::coding::proxy_gateway::model_health::GatewayFailureKind::EmptyResponse,
            )
        }
        GatewayStreamOutcome::Incomplete => false,
        GatewayStreamOutcome::Failed => {
            let kind = match response.error_category.as_deref() {
                Some("stream_idle_timeout") => {
                    crate::coding::proxy_gateway::model_health::GatewayFailureKind::Timeout
                }
                _ => crate::coding::proxy_gateway::model_health::GatewayFailureKind::Upstream5xx,
            };
            self::upstream::record_health_failure(context, &health_key, kind)
        }
        GatewayStreamOutcome::Canceled => false,
    };
    if changed {
        context.save_health_registry_async();
    }
}

async fn write_busy_response(stream: &mut TokioTcpStream) -> std::io::Result<()> {
    stream.write_all(busy_response_headers().as_bytes()).await?;
    stream.write_all(BUSY_RESPONSE_BODY).await?;
    stream.flush().await
}

fn busy_response_headers() -> String {
    format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        BUSY_RESPONSE_BODY.len()
    )
}

fn health_check_socket(addr: SocketAddr) -> ProxyGatewayHealthCheckResult {
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2));
    let Ok(mut stream) = stream else {
        return ProxyGatewayHealthCheckResult {
            ok: false,
            status_code: None,
            error: Some("Failed to connect to gateway health endpoint".to_string()),
        };
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let request = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if let Err(error) = stream.write_all(request) {
        return ProxyGatewayHealthCheckResult {
            ok: false,
            status_code: None,
            error: Some(format!("Failed to write health request: {error}")),
        };
    }

    let mut response = String::new();
    if let Err(error) = stream.read_to_string(&mut response) {
        return ProxyGatewayHealthCheckResult {
            ok: false,
            status_code: None,
            error: Some(format!("Failed to read health response: {error}")),
        };
    }

    let status_code = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok());

    ProxyGatewayHealthCheckResult {
        ok: status_code == Some(200),
        status_code,
        error: None,
    }
}

pub(crate) async fn health_check_socket_async(addr: SocketAddr) -> ProxyGatewayHealthCheckResult {
    let stream = tokio::time::timeout(Duration::from_secs(2), TokioTcpStream::connect(addr)).await;
    let Ok(Ok(mut stream)) = stream else {
        return ProxyGatewayHealthCheckResult {
            ok: false,
            status_code: None,
            error: Some("Failed to connect to gateway health endpoint".to_string()),
        };
    };

    let request = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if let Err(error) = stream.write_all(request).await {
        return ProxyGatewayHealthCheckResult {
            ok: false,
            status_code: None,
            error: Some(format!("Failed to write health request: {error}")),
        };
    }

    let mut response = String::new();
    if let Err(error) =
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_string(&mut response))
            .await
            .unwrap_or_else(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out reading health response",
                ))
            })
    {
        return ProxyGatewayHealthCheckResult {
            ok: false,
            status_code: None,
            error: Some(format!("Failed to read health response: {error}")),
        };
    }

    let status_code = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok());

    ProxyGatewayHealthCheckResult {
        ok: status_code == Some(200),
        status_code,
        error: None,
    }
}

#[cfg(test)]
mod model_router_tests;

#[cfg(test)]
mod tests {
    use super::upstream::{
        apply_response_middleware, plugin_models_response, sse_middleware_stream,
    };
    use super::*;
    use crate::coding::proxy_gateway::cli_proxy::manifest::CliProxyManifest;
    use crate::coding::proxy_gateway::model_health::GatewayFailureKind;
    use crate::coding::proxy_gateway::request_log;
    use crate::coding::proxy_gateway::settings::{load_settings_from_sqlite_state, save_settings};
    use crate::coding::proxy_gateway::types::{
        GatewayProxyMode, ProviderModelHealthKey, ProxyGatewayRequestLogListInput,
    };
    use crate::db::helpers::{db_create, db_put};
    use crate::db::schema::{Cli, DbTable};
    use crate::db::SqliteDbState;
    use futures_util::StreamExt;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    fn next_available_port() -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve port");
        listener.local_addr().unwrap().port()
    }

    fn debug_request(method: &str, path: &str, body: &[u8]) -> DebugHttpRequest {
        DebugHttpRequest {
            id: 42,
            method: method.to_string(),
            path: path.to_string(),
            headers: vec![
                ("Host".to_string(), "127.0.0.1".to_string()),
                ("Authorization".to_string(), "Bearer gateway".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
                ("Content-Length".to_string(), body.len().to_string()),
            ],
            body: body.to_vec(),
        }
    }

    fn start_test_upstream() -> (String, mpsc::Receiver<String>) {
        start_test_upstream_with_response(200, "OK", br#"{"ok":true}"#)
    }

    fn start_test_upstream_with_response(
        status_code: u16,
        status_text: &'static str,
        body: &'static [u8],
    ) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind upstream");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept upstream");
            let raw = read_test_http_request(&mut stream);
            tx.send(raw).expect("send captured request");
            write!(
                stream,
                "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nX-Upstream-Test: yes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                status_code,
                status_text,
                body.len()
            )
            .expect("write upstream headers");
            stream.write_all(body).expect("write upstream body");
        });
        (base_url, rx)
    }

    fn start_test_streaming_upstream() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind upstream");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept upstream");
            let raw = read_test_http_request(&mut stream);
            tx.send(raw).expect("send captured request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Upstream-Test: yes\r\nConnection: close\r\n\r\n"
            )
            .expect("write upstream headers");
            stream
                .write_all(
                    br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":100,"cache_read_input_tokens":20}}}

"#,
                )
                .expect("write first chunk");
            stream.flush().expect("flush first chunk");
            thread::sleep(Duration::from_millis(50));
            stream
                .write_all(
                    br#"event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":30,"cache_creation_input_tokens":5}}

"#,
                )
                .expect("write second chunk");
            stream.flush().expect("flush second chunk");
            thread::sleep(Duration::from_millis(50));
            stream
                .write_all(
                    br#"event: content_block_delta
data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}

"#,
                )
                .expect("write third chunk");
        });
        (base_url, rx)
    }

    fn start_test_streaming_upstream_with_body(
        body: &'static [u8],
    ) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind upstream");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept upstream");
            let raw = read_test_http_request(&mut stream);
            tx.send(raw).expect("send captured request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Upstream-Test: converted-stream\r\nConnection: close\r\n\r\n"
            )
            .expect("write upstream headers");
            stream.write_all(body).expect("write upstream body");
            stream.flush().expect("flush upstream body");
        });
        (base_url, rx)
    }

    fn start_test_streaming_upstream_without_body() -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind upstream");
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept upstream");
            let raw = read_test_http_request(&mut stream);
            tx.send(raw).expect("send captured request");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Upstream-Test: empty\r\nConnection: close\r\n\r\n"
            )
            .expect("write upstream headers");
            stream.flush().expect("flush headers");
        });
        (base_url, rx)
    }

    fn read_test_http_request(stream: &mut TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let mut raw = Vec::new();
        let mut header_end = None;
        let mut buffer = [0_u8; 1024];
        while header_end.is_none() {
            let read = stream.read(&mut buffer).expect("read headers");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..read]);
            header_end = find_header_end(&raw);
        }
        let header_end = header_end.unwrap_or(raw.len());
        let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
        let headers: Vec<(String, String)> = header_text
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
            .collect();
        let content_length = header_value(&headers, "content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body_len = raw.len().saturating_sub(header_end);
        while body_len < content_length {
            let read = stream.read(&mut buffer).expect("read body");
            if read == 0 {
                break;
            }
            raw.extend_from_slice(&buffer[..read]);
            body_len += read;
        }
        String::from_utf8_lossy(&raw).to_string()
    }

    async fn create_test_db() -> (tempfile::TempDir, SqliteDbState) {
        let dir = tempfile::tempdir().expect("temp db");
        let db = SqliteDbState::in_memory_for_test().expect("open test db");
        db.with_conn(|conn| {
            db_put(
                conn,
                DbTable::Settings,
                "app",
                &json!({"proxy_mode": "direct"}),
            )
        })
        .expect("save app settings");
        (dir, db)
    }

    fn insert_claude_provider(db: &SqliteDbState, data: Value) -> String {
        let record = db
            .with_conn(|conn| db_create(conn, DbTable::CliProvider(Cli::Claude), &data))
            .expect("insert provider");
        record
            .get("id")
            .and_then(Value::as_str)
            .expect("provider id")
            .to_string()
    }

    fn assert_logged_effort(
        request: &DebugHttpRequest,
        response: &http_io::DebugHttpResponse,
        context: &GatewayRuntimeContext,
        expected: &str,
    ) {
        let now = Utc::now();
        observability::record_gateway_observability(request, response, context, now, now);
        let logs = super::super::usage_stats::request_logs(
            context.db.as_ref().unwrap(),
            &super::super::types::GatewayRequestLogFilters::default(),
            0,
            10,
            true,
        )
        .unwrap();
        assert_eq!(logs.total, 1);
        assert_eq!(logs.data[0].reasoning_effort.as_deref(), Some(expected));
    }

    fn write_gateway_manifest(
        paths: &ProxyGatewayPaths,
        cli_key: GatewayCliKey,
        mode: GatewayProxyMode,
        primary_provider_id: &str,
    ) {
        let manifest = CliProxyManifest::new(
            cli_key,
            "http://127.0.0.1:37123".to_string(),
            "2026-05-31T00:00:00Z".to_string(),
            mode,
            primary_provider_id.to_string(),
        );
        let manifest_path = paths.manifest_path(cli_key);
        std::fs::create_dir_all(manifest_path.parent().expect("manifest parent"))
            .expect("create manifest parent");
        let content = serde_json::to_string_pretty(&manifest).expect("serialize manifest");
        std::fs::write(manifest_path, format!("{content}\n")).expect("write manifest");
    }

    #[test]
    fn status_is_stopped_by_default() {
        let manager = ProxyGatewayManager::default();
        let status = manager.status();
        assert!(!status.running);
        assert_eq!(status.base_url, None);
        assert_eq!(status.requests_per_minute, 0);
    }

    #[test]
    fn privacy_plugin_manager_lives_only_while_the_gateway_runs() {
        let port = next_available_port();
        let (_db_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let mut manager = ProxyGatewayManager::default();

        assert!(manager.privacy_plugin_models().is_none());

        manager
            .start_with_context(
                ProxyGatewaySettings {
                    listen_port: port,
                    ..ProxyGatewaySettings::default()
                },
                db,
                paths,
            )
            .expect("start gateway");
        assert!(manager.privacy_plugin_models().is_some());

        manager.stop().expect("stop gateway");
        assert!(manager.privacy_plugin_models().is_none());
    }

    #[test]
    fn health_check_reports_not_running() {
        let manager = ProxyGatewayManager::default();
        let health = manager.health_check();
        assert!(!health.ok);
        assert_eq!(health.status_code, None);
    }

    #[test]
    fn start_exposes_health_endpoint_and_stop_releases_port() {
        let port = next_available_port();
        let mut manager = ProxyGatewayManager::default();
        let status = manager
            .start(ProxyGatewaySettings {
                listen_port: port,
                ..ProxyGatewaySettings::default()
            })
            .expect("start gateway");

        assert!(status.running);
        assert_eq!(status.listen_port, Some(port));
        assert_eq!(manager.health_check().status_code, Some(200));

        manager.stop().expect("stop gateway");
        assert!(!manager.status().running);

        let rebound = TcpListener::bind(("127.0.0.1", port));
        assert!(rebound.is_ok());
    }

    #[test]
    fn restart_keeps_same_port_and_resets_runtime_health() {
        let port = next_available_port();
        let (_db_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let health_path = paths.model_health_path();
        let mut manager = ProxyGatewayManager::default();

        manager
            .start_with_context(
                ProxyGatewaySettings {
                    listen_port: port,
                    port_auto_select: true,
                    ..ProxyGatewaySettings::default()
                },
                db.clone(),
                paths.clone(),
            )
            .expect("start gateway");

        send_gateway_message_request(port);
        assert_eq!(manager.status().requests_per_minute, 1);
        assert_eq!(
            manager
                .status()
                .requests_per_minute_by_cli
                .get(&GatewayCliKey::Claude),
            Some(&1)
        );

        // Seed a cooling health snapshot that ordinary start would reload.
        let mut seeded = ModelHealthRegistry::new(ProxyGatewaySettings::default());
        let cooling_key = ProviderModelHealthKey {
            cli_key: GatewayCliKey::Claude,
            provider_id: "provider-1".to_string(),
            upstream_model_id: "model-a".to_string(),
        };
        seeded.record_failure(&cooling_key, GatewayFailureKind::Connection, Utc::now());
        seeded.record_failure(&cooling_key, GatewayFailureKind::Connection, Utc::now());
        seeded.save(&health_path).expect("seed health");
        assert!(
            !ModelHealthRegistry::load(&health_path, ProxyGatewaySettings::default())
                .expect("load seeded health")
                .is_model_available(&cooling_key, Utc::now())
        );

        let restarted = manager
            .restart_with_context(db, paths.clone())
            .expect("restart gateway");

        assert!(restarted.running);
        assert_eq!(restarted.requests_per_minute, 0);
        assert!(restarted.requests_per_minute_by_cli.is_empty());
        assert_eq!(restarted.listen_port, Some(port));
        assert_eq!(manager.health_check().status_code, Some(200));
        assert!(
            ModelHealthRegistry::load(&health_path, ProxyGatewaySettings::default())
                .expect("load health after restart")
                .is_model_available(&cooling_key, Utc::now())
        );
        // Restart bind forces the current port, but live settings keep user auto-select.
        assert!(manager.last_settings.port_auto_select);

        manager.stop().expect("stop gateway");
    }

    #[test]
    fn restart_rebinds_between_loopback_and_wildcard_when_settings_change() {
        let port = next_available_port();
        let (_db_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let mut manager = ProxyGatewayManager::default();

        manager
            .start_with_context(
                ProxyGatewaySettings {
                    listen_host: "127.0.0.1".to_string(),
                    listen_port: port,
                    ..ProxyGatewaySettings::default()
                },
                db.clone(),
                paths.clone(),
            )
            .expect("start gateway on loopback");
        assert_eq!(manager.status().listen_host, "127.0.0.1");
        assert!(manager
            .health_check_address()
            .expect("loopback listener address")
            .ip()
            .is_loopback());

        // The network-access command enables auth first, then persists the
        // wildcard host; the running gateway is still bound to loopback.
        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable api key auth");
        let mut persisted = load_settings_from_sqlite_state(&db).expect("load settings");
        persisted.listen_host = "0.0.0.0".to_string();
        persisted.listen_port = port;
        save_settings(&db, persisted).expect("save wildcard settings");

        let wildcard_status = manager
            .restart_with_context(db.clone(), paths.clone())
            .expect("restart on wildcard");
        assert_eq!(wildcard_status.listen_port, Some(port));
        assert_eq!(wildcard_status.listen_host, "0.0.0.0");
        assert_eq!(
            wildcard_status.base_url.as_deref(),
            Some(format!("http://127.0.0.1:{port}").as_str()),
            "local clients must keep the loopback base URL"
        );
        assert_eq!(manager.last_settings.listen_host, "0.0.0.0");
        let wildcard_addr = manager
            .health_check_address()
            .expect("wildcard listener address");
        assert_eq!(wildcard_addr.port(), port);
        assert!(wildcard_addr.ip().is_unspecified());

        // Keeping auth on, switching back to loopback must be honored too.
        let mut persisted = load_settings_from_sqlite_state(&db).expect("reload settings");
        persisted.listen_host = "127.0.0.1".to_string();
        persisted.listen_port = port;
        save_settings(&db, persisted).expect("save loopback settings");

        let loopback_status = manager
            .restart_with_context(db, paths)
            .expect("restart on loopback");
        assert_eq!(loopback_status.listen_port, Some(port));
        assert_eq!(loopback_status.listen_host, "127.0.0.1");
        assert_eq!(
            loopback_status.base_url.as_deref(),
            Some(format!("http://127.0.0.1:{port}").as_str())
        );
        assert_eq!(manager.last_settings.listen_host, "127.0.0.1");
        let loopback_addr = manager
            .health_check_address()
            .expect("loopback listener address");
        assert_eq!(loopback_addr.port(), port);
        assert!(loopback_addr.ip().is_loopback());

        manager.stop().expect("stop gateway");
    }

    #[test]
    fn apply_remote_listen_fallback_enforces_loopback_when_auth_disabled() {
        let (_db_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let wildcard_settings = || ProxyGatewaySettings {
            listen_host: "0.0.0.0".to_string(),
            ..ProxyGatewaySettings::default()
        };

        // Auth is off by default: a persisted wildcard host must not bind open.
        let mut disabled = wildcard_settings();
        apply_remote_listen_fallback(&mut disabled, Some(&db));
        assert_eq!(disabled.listen_host, "127.0.0.1");

        // With authentication on the wildcard host is preserved.
        crate::plugins::store::set_api_key_auth_enabled(&db, true).expect("enable api key auth");
        let mut enabled = wildcard_settings();
        apply_remote_listen_fallback(&mut enabled, Some(&db));
        assert_eq!(enabled.listen_host, "0.0.0.0");

        // Without a database we cannot prove auth is on, so stay on loopback.
        let mut without_db = wildcard_settings();
        apply_remote_listen_fallback(&mut without_db, None);
        assert_eq!(without_db.listen_host, "127.0.0.1");
    }

    #[test]
    fn restart_when_not_running_returns_error() {
        let mut manager = ProxyGatewayManager::default();
        let (_db_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());

        let error = manager
            .restart_with_context(db, paths)
            .expect_err("restart while stopped");
        assert!(error.contains("not running"));
        assert!(!manager.status().running);
    }

    #[test]
    fn fail_restart_after_stop_sets_stopped_status_and_message() {
        let mut manager = ProxyGatewayManager::default();
        let settings = ProxyGatewaySettings {
            listen_host: "127.0.0.1".to_string(),
            listen_port: 18765,
            port_auto_select: true,
            ..ProxyGatewaySettings::default()
        };

        let message = manager.fail_restart_after_stop(settings.clone(), "port already in use");

        assert!(message.contains("now stopped"));
        assert!(message.contains("port already in use"));
        assert!(message.contains("Start the gateway again"));
        assert!(!manager.status().running);
        assert_eq!(
            manager.status().last_error.as_deref(),
            Some(message.as_str())
        );
        assert_eq!(manager.last_settings.listen_port, settings.listen_port);
        assert!(manager.last_settings.port_auto_select);
    }

    #[test]
    fn start_returns_current_status_when_already_running() {
        let port = next_available_port();
        let mut manager = ProxyGatewayManager::default();
        let first = manager
            .start(ProxyGatewaySettings {
                listen_port: port,
                ..ProxyGatewaySettings::default()
            })
            .expect("start gateway");
        let second = manager
            .start(ProxyGatewaySettings {
                listen_port: next_available_port(),
                ..ProxyGatewaySettings::default()
            })
            .expect("second start");

        assert_eq!(first.base_url, second.base_url);
        manager.stop().expect("stop gateway");
    }

    #[test]
    fn clear_provider_cache_removes_runtime_entries() {
        let mut manager = ProxyGatewayManager::default();
        manager
            .start(ProxyGatewaySettings {
                listen_port: next_available_port(),
                ..ProxyGatewaySettings::default()
            })
            .expect("start gateway");

        let runtime = manager.runtime.as_ref().expect("runtime");
        {
            let mut cache = runtime
                .context
                .provider_cache
                .lock()
                .expect("provider cache lock");
            cache.insert(
                GatewayCliKey::Claude,
                ProviderCacheEntry {
                    loaded_at: Instant::now(),
                    selection: None,
                    providers: Vec::new(),
                },
            );
            assert!(!cache.is_empty());
        }

        manager
            .clear_provider_cache()
            .expect("clear provider cache");

        let cache = manager
            .runtime
            .as_ref()
            .expect("runtime")
            .context
            .provider_cache
            .lock()
            .expect("provider cache lock");
        assert!(cache.is_empty());
        drop(cache);
        manager.stop().expect("stop gateway");
    }

    #[test]
    fn busy_response_headers_use_body_length() {
        let headers = busy_response_headers();

        assert!(headers.contains(&format!("Content-Length: {}", BUSY_RESPONSE_BODY.len())));
        assert!(headers.ends_with("\r\n\r\n"));
    }

    fn assert_gateway_rejects_declared_oversized_body(
        settings: ProxyGatewaySettings,
        declared_bytes: u64,
        expected_max_bytes: usize,
    ) {
        let port = next_available_port();
        let mut manager = ProxyGatewayManager::default();
        manager
            .start(ProxyGatewaySettings {
                listen_port: port,
                request_log_enabled: false,
                metrics_enabled: false,
                ..settings
            })
            .expect("start gateway");

        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
        let request = format!(
            "POST /anthropic/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {declared_bytes}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).expect("write request");

        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");

        assert!(
            response.starts_with("HTTP/1.1 413 Content Too Large"),
            "{response}"
        );
        assert!(response.contains("request_body_too_large"), "{response}");
        assert!(
            response.contains(&format!("\"max_bytes\":{expected_max_bytes}")),
            "expected {expected_max_bytes} bytes limit: {response}"
        );
        manager.stop().expect("stop gateway");
    }

    #[test]
    fn configured_max_request_body_mb_rejects_oversized_body_with_413() {
        let _env_lock = crate::coding::proxy_gateway::types::REQUEST_BODY_LIMIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Declare more than the maximum configurable limit (512 MiB) so the
        // rejection is deterministic and never waits for body bytes.
        assert_gateway_rejects_declared_oversized_body(
            ProxyGatewaySettings {
                max_request_body_mb: 1,
                ..ProxyGatewaySettings::default()
            },
            513_u64 * 1024 * 1024,
            1024 * 1024,
        );
    }

    #[test]
    fn env_max_request_body_mb_override_wins_over_settings_with_413() {
        use crate::coding::proxy_gateway::types::{
            REQUEST_BODY_LIMIT_ENV_TEST_LOCK, MAX_REQUEST_BODY_MB_ENV,
        };
        let _env_lock = REQUEST_BODY_LIMIT_ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        struct EnvGuard;
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                std::env::remove_var(MAX_REQUEST_BODY_MB_ENV);
            }
        }
        let _guard = EnvGuard;
        // Settings say 1 MiB, but the environment override raises the limit to
        // the 512 MiB cap; the 413 response must report the override value.
        std::env::set_var(MAX_REQUEST_BODY_MB_ENV, "512");
        assert_gateway_rejects_declared_oversized_body(
            ProxyGatewaySettings {
                max_request_body_mb: 1,
                ..ProxyGatewaySettings::default()
            },
            513_u64 * 1024 * 1024,
            512 * 1024 * 1024,
        );
    }

    #[test]
    fn provider_route_reports_missing_db_when_started_without_db() {
        let port = next_available_port();
        let mut manager = ProxyGatewayManager::default();
        manager
            .start(ProxyGatewaySettings {
                listen_port: port,
                ..ProxyGatewaySettings::default()
            })
            .expect("start gateway");

        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
        let body = r#"{"model":"debug-model","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = format!(
            "POST /anthropic/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(request.as_bytes()).expect("write request");

        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");

        assert!(response.starts_with("HTTP/1.1 503 Service Unavailable"));
        assert!(response.contains("gateway_provider_state_missing"));
        manager.stop().expect("stop gateway");
    }

    #[test]
    fn running_gateway_applies_request_log_setting_updates() {
        let port = next_available_port();
        let (_db_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let mut manager = ProxyGatewayManager::default();

        manager
            .start_with_context(
                ProxyGatewaySettings {
                    listen_port: port,
                    request_log_enabled: true,
                    ..ProxyGatewaySettings::default()
                },
                db,
                paths.clone(),
            )
            .expect("start gateway");

        send_gateway_message_request(port);
        let summaries = request_log::list_request_logs(
            &paths,
            ProxyGatewayRequestLogListInput { limit: Some(10) },
        )
        .expect("list logs after first request");
        assert_eq!(summaries.len(), 1);

        manager
            .update_runtime_settings(ProxyGatewaySettings {
                listen_port: port,
                request_log_enabled: false,
                ..ProxyGatewaySettings::default()
            })
            .expect("update live settings");

        send_gateway_message_request(port);
        let summaries = request_log::list_request_logs(
            &paths,
            ProxyGatewayRequestLogListInput { limit: Some(10) },
        )
        .expect("list logs after disabled request");
        assert_eq!(summaries.len(), 1);

        manager.stop().expect("stop gateway");
    }

    fn send_gateway_message_request(port: u16) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
        let body = r#"{"model":"debug-model","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = format!(
            "POST /anthropic/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(request.as_bytes()).expect("write request");

        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");
        response
    }

    #[test]
    fn gateway_routes_strip_cli_prefixes() {
        let claude = match_gateway_route("/anthropic/v1/messages?beta=1").unwrap();
        assert_eq!(claude.cli_key, GatewayCliKey::Claude);
        assert_eq!(claude.forwarded_path, "/v1/messages");
        assert_eq!(claude.query.as_deref(), Some("beta=1"));

        let codex = match_gateway_route("/openai/v1/responses").unwrap();
        assert_eq!(codex.cli_key, GatewayCliKey::Codex);
        assert_eq!(codex.forwarded_path, "/v1/responses");

        let gemini = match_gateway_route("/gemini/v1beta/models/gemini:generateContent").unwrap();
        assert_eq!(gemini.cli_key, GatewayCliKey::Gemini);
        assert_eq!(
            gemini.forwarded_path,
            "/v1beta/models/gemini:generateContent"
        );

        assert!(match_gateway_route("/openai/v2/responses").is_none());
        assert!(match_gateway_route("/anthropic-extra/v1/messages").is_none());
    }

    #[test]
    fn build_target_url_deduplicates_version_paths() {
        assert_eq!(
            build_target_url("https://api.example.com/v1", "/v1/messages", Some("a=1"))
                .unwrap()
                .to_string(),
            "https://api.example.com/v1/messages?a=1"
        );
        assert_eq!(
            build_target_url(
                "https://generativelanguage.googleapis.com/v1beta",
                "/v1beta/models/gemini:generateContent",
                None,
            )
            .unwrap()
            .to_string(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini:generateContent"
        );
    }

    #[test]
    fn provider_config_extractors_read_existing_shapes() {
        let claude_settings = json!({
            "env": {
                "ANTHROPIC_AUTH_TOKEN": "claude-key",
                "ANTHROPIC_BASE_URL": "https://claude.example.com/v1"
            }
        });
        let env = claude_settings.get("env").and_then(Value::as_object);
        assert_eq!(
            json_object_string(env, "ANTHROPIC_AUTH_TOKEN").as_deref(),
            Some("claude-key")
        );

        let codex_toml = r#"
model_provider = "custom"

[model_providers.custom]
base_url = "https://openai.example.com/v1"
"#;
        assert_eq!(
            codex_base_url_from_config(codex_toml).as_deref(),
            Some("https://openai.example.com/v1")
        );

        let gemini_settings = json!({
            "env": {
                "GEMINI_API_KEY": "gemini-key",
                "GOOGLE_GEMINI_BASE_URL": "https://gemini.example.com/v1beta"
            }
        });
        let env = gemini_settings.get("env").and_then(Value::as_object);
        assert_eq!(
            json_object_string(env, "GOOGLE_GEMINI_BASE_URL").as_deref(),
            Some("https://gemini.example.com/v1beta")
        );
    }

    #[test]
    fn upstream_headers_strip_gateway_auth_and_inject_provider_auth() {
        let body = br#"{"model":"debug"}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);
        let provider = UpstreamProvider {
            supports_websockets: None,
            cli_key: GatewayCliKey::Claude,
            id: "p1".to_string(),
            name: "Provider".to_string(),
            base_url: "https://api.anthropic.com".to_string(),
            api_key: "real-key".to_string(),
            target_protocol:
                crate::coding::proxy_gateway::transformer::AiProtocol::AnthropicMessages,
            auth_strategy: ProviderAuthStrategy::AnthropicApiKey,
            is_full_url: false,
            custom_path: None,
            sort_index: None,
            meta: ProviderGatewayMeta::default(),
            model_mapping: UpstreamModelMapping::default(),

            plugin_provider: None,
        };
        let headers = build_upstream_headers(&request, &provider, None).unwrap();

        assert!(!headers.contains_key(AUTHORIZATION));
        assert!(!headers.contains_key(HOST));
        assert!(!headers.contains_key(CONTENT_LENGTH));
        assert_eq!(
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok()),
            Some("real-key")
        );
        assert_eq!(
            headers
                .get("anthropic-version")
                .and_then(|value| value.to_str().ok()),
            Some("2023-06-01")
        );
    }

    #[test]
    fn request_rate_counts_external_arrivals_but_not_local_probes_or_imported_usage() {
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db.clone()),
            None,
        );
        db.with_conn(|conn| conn.execute(
            "INSERT INTO proxy_request_logs (request_id, provider_id, app_type, model, created_at, data_source)
             VALUES ('imported-session', 'provider-a', 'codex', 'gpt-5', ?1, 'session')",
            [Utc::now().timestamp()],
        ).map_err(|error| error.to_string())).unwrap();
        assert_eq!(context.requests_per_minute(), 0);
        for (method, path) in [
            ("GET", "/health"),
            ("HEAD", "/anthropic"),
            ("GET", "/openai/v1"),
            ("HEAD", "/grok/v1"),
            ("GET", "/kimi/v1"),
            ("HEAD", "/gemini/v1beta"),
            ("GET", "/claude-desktop/api/hello"),
            ("HEAD", "/anthropic/api/hello"),
            ("GET", "/not-a-gateway-route"),
        ] {
            crate::host::async_runtime::block_on(route_request(
                &debug_request(method, path, b""),
                &context,
            ));
        }
        assert_eq!(context.requests_per_minute(), 0);
        let request = debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"claude-sonnet-4-6","messages":[]}"#,
        );
        // Both fail before a provider can be selected, but they are real arrivals.
        crate::host::async_runtime::block_on(route_request(&request, &context));
        crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(context.requests_per_minute(), 2);
        crate::host::async_runtime::block_on(route_request(
            &debug_request("GET", "/openai/v1/models", b""),
            &context,
        ));
        assert_eq!(context.requests_per_minute(), 3);
        assert_eq!(
            context.request_counts_by_cli(),
            HashMap::from([(GatewayCliKey::Claude, 2), (GatewayCliKey::Codex, 1),])
        );
    }

    #[test]
    fn request_rate_includes_requests_waiting_for_an_upstream_response() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (arrived_tx, arrived_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_test_http_request(&mut stream);
            arrived_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").unwrap();
        });
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        insert_claude_provider(
            &db,
            json!({
                "name": "Waiting Upstream", "category": "custom",
                "settings_config": json!({"env": {"ANTHROPIC_BASE_URL": base_url, "ANTHROPIC_AUTH_TOKEN": "test-key"}}).to_string(),
                "extra_settings_config": "{}", "is_applied": true, "is_disabled": false,
            }),
        );
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db),
            None,
        );
        let request_context = context.clone();
        let task = crate::host::async_runtime::spawn(async move {
            route_request(
                &debug_request(
                    "POST",
                    "/anthropic/v1/messages",
                    br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"hi"}]}"#,
                ),
                &request_context,
            )
            .await
        });
        arrived_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("request reached upstream");
        assert_eq!(context.requests_per_minute(), 1);
        release_tx.send(()).unwrap();
        let response = crate::host::async_runtime::block_on(task).unwrap();
        assert_eq!(response.status_code, 200);
        assert_eq!(context.requests_per_minute(), 1);
        upstream_thread.join().unwrap();
    }

    #[test]
    fn route_request_forwards_to_applied_claude_provider() {
        let (base_url, captured_rx) = start_test_upstream();
        let body =
            br#"{"model":"claude-sonnet-4-6","reasoning_effort":"low","output_config":{"effort":"high"},"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages?debug=1", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "sonnetModel": "provider-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Local Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            );
        });

        let log_dir = tempfile::tempdir().unwrap();
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings::default(),
            Some(db),
            Some(ProxyGatewayPaths::new(log_dir.path())),
        );
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert_eq!(response.body, br#"{"ok":true}"#);
        assert!(response
            .headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-upstream-test") && value == "yes"));

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        let captured_lower = captured.to_ascii_lowercase();
        assert!(captured.starts_with("POST /v1/messages?debug=1 HTTP/1.1"));
        assert!(captured_lower.contains("authorization: bearer provider-key"));
        assert!(!captured_lower.contains("authorization: bearer gateway"));
        assert!(captured.contains(r#""model":"provider-sonnet""#));
        assert!(captured.contains(r#""content":"say hi""#));
        assert_logged_effort(&request, &response, &context, "high");
    }

    #[test]
    fn copilot_failed_requests_keep_effective_protocol_and_effort() {
        for failure in ["empty", "stream", "connection"] {
            let (base_url, captured_rx) = match failure {
                "empty" => start_test_upstream_with_response(
                    200,
                    "OK",
                    br#"{"id":"resp_empty","object":"response","model":"gpt-5.4","status":"completed","output":[]}"#,
                ),
                "stream" => start_test_streaming_upstream_with_body(
                    b"event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_failed\",\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"failed upstream\"}}}\n\n",
                ),
                _ => {
                    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
                    let base_url = format!("http://{}", listener.local_addr().unwrap());
                    let (tx, rx) = mpsc::channel();
                    thread::spawn(move || {
                        let (mut stream, _) = listener.accept().unwrap();
                        tx.send(read_test_http_request(&mut stream)).unwrap();
                        // Close after reading the request, without returning HTTP headers.
                    });
                    (base_url, rx)
                }
            };
            let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
            insert_claude_provider(
                &db,
                json!({
                    "name": "Copilot dynamic target", "category": "custom",
                    "settings_config": json!({"env": {
                        "ANTHROPIC_BASE_URL": base_url, "ANTHROPIC_AUTH_TOKEN": "test-copilot-token"
                    }}).to_string(),
                    "extra_settings_config": "{}", "is_applied": true, "is_disabled": false,
                    "meta": {"providerType": "github_copilot", "apiFormat": "openai_chat"}
                }),
            );
            let log_dir = tempfile::tempdir().unwrap();
            let context = GatewayRuntimeContext::new(
                ProxyGatewaySettings {
                    max_retry_count: 0,
                    ..ProxyGatewaySettings::default()
                },
                Some(db),
                Some(ProxyGatewayPaths::new(log_dir.path())),
            );
            let body = serde_json::to_vec(&json!({
                "model": "gpt-5.4", "max_tokens": 128, "stream": failure == "stream",
                "output_config": {"effort": "high"},
                "messages": [{"role": "user", "content": "say hi"}]
            }))
            .unwrap();
            let request = debug_request("POST", "/anthropic/v1/messages", &body);
            let response = crate::host::async_runtime::block_on(route_request(&request, &context));
            let captured = captured_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(
                captured.starts_with("POST /responses HTTP/1.1"),
                "{failure}: {captured}"
            );
            assert_eq!(response.status_code, 502, "{failure}");
            assert_eq!(
                response.target_protocol,
                Some(super::super::transformer::AiProtocol::OpenAiResponses),
                "{failure}"
            );
            assert_logged_effort(&request, &response, &context, "high");
        }
    }

    #[test]
    fn route_request_preserves_upstream_response_body_for_converted_response() {
        let upstream_body = br#"{"id":"resp_test","object":"response","created_at":1764561600,"model":"gpt-5","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"converted hello","annotations":[]}],"status":"completed"}],"status":"completed","usage":{"input_tokens":8,"input_tokens_details":{"cached_tokens":0},"output_tokens":2,"output_tokens_details":{"reasoning_tokens":0},"total_tokens":10}}"#;
        let (base_url, captured_rx) = start_test_upstream_with_response(200, "OK", upstream_body);
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":128,"output_config":{"effort":"high"},"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "OPENAI_API_KEY": "provider-key"
                },
                "sonnetModel": "gpt-5"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Responses Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                    "meta": {
                        "apiFormat": "openai_responses"
                    }
                }),
            );
        });

        let log_dir = tempfile::tempdir().unwrap();
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings::default(),
            Some(db),
            Some(ProxyGatewayPaths::new(log_dir.path())),
        );
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        let response_value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(
            response_value.get("type").and_then(Value::as_str),
            Some("message")
        );
        assert_eq!(
            response_value
                .pointer("/content/0/text")
                .and_then(Value::as_str),
            Some("converted hello")
        );

        let (upstream_response_body, upstream_response_body_bytes) = response
            .upstream_response_body_snapshot()
            .expect("upstream response body snapshot");
        assert_eq!(upstream_response_body, upstream_body);
        assert_eq!(upstream_response_body_bytes, upstream_body.len() as u64);

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        let captured_lower = captured.to_ascii_lowercase();
        assert!(captured.starts_with("POST /v1/responses HTTP/1.1"));
        assert!(captured_lower.contains("authorization: bearer provider-key"));
        assert!(captured.contains(r#""model":"gpt-5""#));
        let upstream_request: Value =
            serde_json::from_slice(response.upstream_request_body.as_deref().unwrap()).unwrap();
        assert_eq!(
            upstream_request.pointer("/reasoning/effort"),
            Some(&json!("high"))
        );
        assert_logged_effort(&request, &response, &context, "high");
    }

    #[test]
    fn route_request_answers_claude_root_probe_locally() {
        let request = debug_request("HEAD", "/anthropic", b"");

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 204);
        assert_eq!(response.body, Vec::<u8>::new());
        assert_eq!(response.cli_key, Some(GatewayCliKey::Claude));
        assert_eq!(response.provider_id, None);
        assert_eq!(response.requested_model, None);
        assert_eq!(response.attempt_count, 0);
    }

    #[test]
    fn route_request_answers_desktop_hello_probe_locally() {
        // Claude Desktop 3P pings `HEAD /api/hello` on the gateway base URL.
        // Must answer 200 locally without any provider configured — never
        // forward to an upstream that would 404.
        let request = debug_request("HEAD", "/claude-desktop/api/hello", b"");

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(response.cli_key, Some(GatewayCliKey::ClaudeDesktop));
        assert_eq!(response.provider_id, None);
        assert_eq!(response.attempt_count, 0);
    }

    #[test]
    fn route_request_answers_claude_code_hello_probe_locally() {
        // Claude Code also warms the gateway with `GET /api/hello`.
        let request = debug_request("GET", "/anthropic/api/hello", b"");

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(response.cli_key, Some(GatewayCliKey::Claude));
        assert_eq!(response.provider_id, None);
        assert_eq!(response.attempt_count, 0);
    }

    #[test]
    fn route_request_preserves_streaming_response_body_stream() {
        let (base_url, captured_rx) = start_test_streaming_upstream();
        let body = br#"{"model":"claude-sonnet-4-6","stream":true,"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "sonnetModel": "provider-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Streaming Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None);
        let mut response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert!(response.is_streaming);
        assert!(response.body.is_empty());

        let mut body_stream = response.body_stream.take().expect("stream body");
        let first_chunk = crate::host::async_runtime::block_on(body_stream.next())
            .expect("first stream chunk")
            .expect("first stream chunk ok");
        let second_chunk = crate::host::async_runtime::block_on(body_stream.next())
            .expect("second stream chunk")
            .expect("second stream chunk ok");
        assert!(String::from_utf8_lossy(&first_chunk).contains("message_start"));
        assert!(String::from_utf8_lossy(&second_chunk).contains("message_delta"));

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.contains(r#""stream":true"#));
    }

    #[test]
    fn route_request_preserves_upstream_response_body_for_converted_stream() {
        let upstream_body = br#"event: response.created
data: {"type":"response.created","response":{"id":"resp_stream","model":"gpt-4o"}}

event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"stream hello","item_id":"msg_1","output_index":0,"content_index":0}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_stream","status":"completed","usage":{"input_tokens":8,"output_tokens":2,"total_tokens":10}}}

"#;
        let (base_url, captured_rx) = start_test_streaming_upstream_with_body(upstream_body);
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":128,"stream":true,"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "OPENAI_API_KEY": "provider-key"
                },
                "sonnetModel": "gpt-4o"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Responses Streaming Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                    "meta": {
                        "apiFormat": "openai_responses"
                    }
                }),
            );
        });

        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                store_response_body: true,
                ..ProxyGatewaySettings::default()
            },
            Some(db),
            None,
        );
        let mut response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert!(response.is_streaming);
        assert!(response.body.is_empty());

        let mut body_stream = response.body_stream.take().expect("stream body");
        let mut converted_body = Vec::new();
        while let Some(chunk) = crate::host::async_runtime::block_on(body_stream.next()) {
            converted_body.extend(chunk.expect("stream chunk ok"));
        }
        let converted_body = String::from_utf8_lossy(&converted_body);
        assert!(converted_body.contains("event: message_start"));
        assert!(converted_body.contains("content_block_delta"));
        assert!(converted_body.contains("stream hello"));
        assert!(!converted_body.contains("response.output_text.delta"));

        let (upstream_response_body, upstream_response_body_bytes) = response
            .upstream_response_body_snapshot()
            .expect("upstream response body snapshot");
        assert_eq!(upstream_response_body, upstream_body);
        assert_eq!(upstream_response_body_bytes, upstream_body.len() as u64);

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        let captured_lower = captured.to_ascii_lowercase();
        assert!(captured.starts_with("POST /v1/responses HTTP/1.1"));
        assert!(captured_lower.contains("authorization: bearer provider-key"));
        assert!(captured.contains(r#""stream":true"#));
    }

    #[test]
    fn route_request_returns_bad_gateway_when_streaming_first_chunk_is_missing() {
        let (base_url, captured_rx) = start_test_streaming_upstream_without_body();
        let body = br#"{"model":"claude-sonnet-4-6","stream":true,"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "sonnetModel": "provider-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Empty Streaming Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                streaming_first_byte_timeout_secs: 1,
                ..ProxyGatewaySettings::default()
            },
            Some(db),
            None,
        );
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 502);
        assert!(!response.is_streaming);
        assert_eq!(
            response.provider_name.as_deref(),
            Some("Empty Streaming Upstream")
        );
        assert_eq!(response.error_category.as_deref(), Some("timeout"));
        assert!(
            String::from_utf8_lossy(&response.body).contains("upstream_stream_first_chunk_failed")
        );

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.contains(r#""stream":true"#));
    }

    #[test]
    fn route_request_fails_over_when_streaming_first_chunk_is_missing() {
        let (first_base_url, first_rx) = start_test_streaming_upstream_without_body();
        let (second_base_url, second_rx) = start_test_streaming_upstream();
        let body = br#"{"model":"claude-sonnet-4-6","stream":true,"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let first_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": first_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "first-key"
                },
                "sonnetModel": "first-sonnet"
            })
            .to_string();
            let second_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": second_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "second-key"
                },
                "sonnetModel": "second-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Empty Streaming Upstream",
                    "category": "custom",
                    "settings_config": first_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 0,
                }),
            );
            insert_claude_provider(
                &db,
                json!({
                    "name": "Working Streaming Upstream",
                    "category": "custom",
                    "settings_config": second_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 1,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                streaming_first_byte_timeout_secs: 1,
                ..ProxyGatewaySettings::default()
            },
            Some(db),
            None,
        );
        let mut response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(
            response.provider_name.as_deref(),
            Some("Working Streaming Upstream")
        );
        assert!(response.failover);
        assert!(response.is_streaming);
        let mut body_stream = response.body_stream.take().expect("stream body");
        let first_chunk = crate::host::async_runtime::block_on(body_stream.next())
            .expect("first stream chunk")
            .expect("first stream chunk ok");
        assert!(String::from_utf8_lossy(&first_chunk).contains("message_start"));

        let first_captured = first_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured first upstream request");
        assert!(first_captured.contains(r#""model":"first-sonnet""#));
        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second upstream request");
        assert!(second_captured.contains(r#""model":"second-sonnet""#));
    }

    #[test]
    fn route_request_fails_over_when_non_streaming_response_is_empty() {
        let (first_base_url, first_rx) = start_test_upstream_with_response(200, "OK", b"");
        let second_body = br#"{"id":"msg_ok","type":"message","role":"assistant","content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;
        let (second_base_url, second_rx) =
            start_test_upstream_with_response(200, "OK", second_body);
        let body = br#"{"model":"claude-sonnet-4-6","max_tokens":128,"messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let first_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": first_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "first-key"
                },
                "sonnetModel": "first-sonnet"
            })
            .to_string();
            let second_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": second_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "second-key"
                },
                "sonnetModel": "second-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Empty Non-streaming Upstream",
                    "category": "custom",
                    "settings_config": first_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 0,
                }),
            );
            insert_claude_provider(
                &db,
                json!({
                    "name": "Working Non-streaming Upstream",
                    "category": "custom",
                    "settings_config": second_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 1,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(
            response.provider_name.as_deref(),
            Some("Working Non-streaming Upstream")
        );
        assert!(response.failover);
        assert!(!response.is_streaming);
        assert!(String::from_utf8_lossy(&response.body).contains("hello"));
        assert_eq!(response.provider_attempts.len(), 2);
        assert_eq!(
            response.provider_attempts[0].error_category.as_deref(),
            Some("empty_response")
        );

        let first_captured = first_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured first upstream request");
        assert!(first_captured.contains(r#""model":"first-sonnet""#));
        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second upstream request");
        assert!(second_captured.contains(r#""model":"second-sonnet""#));
    }

    #[test]
    fn started_gateway_forwards_provider_route_with_database_context() {
        let (base_url, captured_rx) = start_test_upstream();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "sonnetModel": "provider-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Runtime Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            );
        });

        let port = next_available_port();
        let mut manager = ProxyGatewayManager::default();
        manager
            .start_with_db(
                ProxyGatewaySettings {
                    listen_port: port,
                    ..ProxyGatewaySettings::default()
                },
                db,
            )
            .expect("start gateway");

        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
        let body =
            r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = format!(
            "POST /anthropic/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(request.as_bytes()).expect("write request");

        let mut response = String::new();
        stream.read_to_string(&mut response).expect("read response");

        assert!(response.starts_with("HTTP/1.1 200 OK"));
        assert!(response.contains(r#"{"ok":true}"#));
        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.starts_with("POST /v1/messages HTTP/1.1"));
        assert!(captured.contains(r#""model":"provider-sonnet""#));

        manager.stop().expect("stop gateway");
    }

    #[test]
    fn route_request_single_manifest_preserves_original_claude_model() {
        let (base_url, captured_rx) = start_test_upstream();
        let body =
            br#"{"model":"claude-opus-4-6[1M]","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let provider_id = crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "opusModel": "provider-opus[1m]"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Single Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            )
        });
        write_gateway_manifest(
            &paths,
            GatewayCliKey::Claude,
            GatewayProxyMode::Single,
            &provider_id,
        );

        let context =
            GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), Some(paths));
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert_eq!(
            response.upstream_model_id.as_deref(),
            Some("claude-opus-4-6")
        );

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.contains(r#""model":"claude-opus-4-6""#));
        assert!(!captured.contains("provider-opus"));
    }

    #[test]
    fn route_request_failover_manifest_with_single_provider_keeps_claude_family_mapping() {
        let (base_url, captured_rx) = start_test_upstream();
        let body =
            br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let provider_id = crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "sonnetModel": "provider-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "P0 Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            )
        });
        write_gateway_manifest(
            &paths,
            GatewayCliKey::Claude,
            GatewayProxyMode::Failover,
            &provider_id,
        );

        let context =
            GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), Some(paths));
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert_eq!(
            response.upstream_model_id.as_deref(),
            Some("provider-sonnet")
        );

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.contains(r#""model":"provider-sonnet""#));
    }

    #[test]
    fn route_request_fails_over_to_next_provider_after_retryable_failure() {
        let (first_base_url, first_rx) =
            start_test_upstream_with_response(429, "Too Many Requests", br#"{"error":"limited"}"#);
        let (second_base_url, second_rx) = start_test_upstream();
        let body =
            br#"{"model":"claude-opus-4-7","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let first_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": first_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "first-key"
                },
                "opusModel": "first-opus"
            })
            .to_string();
            let second_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": second_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "second-key"
                },
                "opusModel": "second-opus"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "First Upstream",
                    "category": "custom",
                    "settings_config": first_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 0,
                }),
            );
            insert_claude_provider(
                &db,
                json!({
                    "name": "Second Upstream",
                    "category": "custom",
                    "settings_config": second_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 1,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("Second Upstream"));
        assert_eq!(response.requested_model.as_deref(), Some("claude-opus-4-7"));
        assert_eq!(response.upstream_model_id.as_deref(), Some("second-opus"));
        assert!(response.failover);
        assert_eq!(response.attempt_count, 2);
        assert_eq!(response.provider_attempt_count, 1);
        assert_eq!(context.requests_per_minute(), 1);

        let first_captured = first_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured first upstream request");
        assert!(first_captured.contains(r#""model":"first-opus""#));

        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second upstream request");
        assert!(second_captured.contains(r#""model":"second-opus""#));
    }

    #[test]
    fn route_request_fails_over_to_next_provider_after_payment_required() {
        let (first_base_url, first_rx) = start_test_upstream_with_response(
            402,
            "Payment Required",
            br#"{"error":"insufficient_quota"}"#,
        );
        let (second_base_url, second_rx) = start_test_upstream();
        let body =
            br#"{"model":"claude-opus-4-7","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let first_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": first_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "first-key"
                },
                "opusModel": "first-opus"
            })
            .to_string();
            let second_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": second_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "second-key"
                },
                "opusModel": "second-opus"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "First Upstream",
                    "category": "custom",
                    "settings_config": first_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 0,
                }),
            );
            insert_claude_provider(
                &db,
                json!({
                    "name": "Second Upstream",
                    "category": "custom",
                    "settings_config": second_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 1,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("Second Upstream"));
        assert_eq!(response.requested_model.as_deref(), Some("claude-opus-4-7"));
        assert_eq!(response.upstream_model_id.as_deref(), Some("second-opus"));
        assert!(response.failover);
        assert_eq!(response.attempt_count, 2);
        assert_eq!(response.provider_attempt_count, 1);

        let first_captured = first_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured first upstream request");
        assert!(first_captured.contains(r#""model":"first-opus""#));

        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second upstream request");
        assert!(second_captured.contains(r#""model":"second-opus""#));
    }

    /// One Codex candidate for the model-catalog filter tests: a native
    /// Responses upstream whose `modelCatalog` lists `declared`.
    ///
    /// `config_model` is the provider's own top-level `model`. It matters more
    /// than it looks: `declared_models` counts that model as declared, and in
    /// failover mode the gateway rewrites the request to it, so a provider that
    /// sets one always declares exactly what it receives. Pass `None` for a
    /// passthrough channel — the only kind the catalog filter can skip.
    fn insert_codex_catalog_provider(
        db: &SqliteDbState,
        name: &str,
        base_url: &str,
        sort_index: i64,
        config_model: Option<&str>,
        declared: &[&str],
    ) {
        let models: Vec<Value> = declared
            .iter()
            .map(|model| json!({ "model": model, "displayName": model }))
            .collect();
        let model_line = config_model
            .map(|model| format!("model = \"{model}\"\n"))
            .unwrap_or_default();
        let settings_config = json!({
            "auth": { "OPENAI_API_KEY": "key" },
            "config": format!(
                "model_provider = \"custom\"\n{model_line}\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{base_url}\"\nwire_api = \"responses\"\n",
            ),
            "modelCatalog": { "models": models },
        })
        .to_string();
        db.with_conn(|conn| {
            db_create(
                conn,
                DbTable::CliProvider(Cli::Codex),
                &json!({
                    "name": name,
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": sort_index,
                    "meta": { "apiFormat": "openai_responses" },
                }),
            )
        })
        .expect("insert codex provider");
    }

    /// A provider whose default model is written the way the provider editor
    /// still writes it: `[chat].model`, with no root-level `model`.
    ///
    /// `declared_models` counts only the root-level `model`, but the failover
    /// rewrite prefers `[chat].model`, so this shape used to be skipped by the
    /// very request it was about to serve.
    fn insert_codex_chat_model_provider(
        db: &SqliteDbState,
        name: &str,
        base_url: &str,
        sort_index: i64,
        chat_model: &str,
    ) {
        let settings_config = json!({
            "auth": { "OPENAI_API_KEY": "key" },
            "config": format!(
                "model_provider = \"custom\"\n[chat]\nmodel = \"{chat_model}\"\n\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{base_url}\"\nwire_api = \"responses\"\n",
            ),
            "modelCatalog": { "models": [] },
        })
        .to_string();
        db.with_conn(|conn| {
            db_create(
                conn,
                DbTable::CliProvider(Cli::Codex),
                &json!({
                    "name": name,
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": sort_index,
                    "meta": { "apiFormat": "openai_responses" },
                }),
            )
        })
        .expect("insert codex chat-model provider");
    }

    fn responses_body(model: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "id": "resp_test",
            "object": "response",
            "created_at": 1764561600,
            "model": model,
            "output": [{
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "ok", "annotations": [] }],
                "status": "completed",
            }],
            "status": "completed",
            "usage": {
                "input_tokens": 8,
                "input_tokens_details": { "cached_tokens": 0 },
                "output_tokens": 2,
                "output_tokens_details": { "reasoning_tokens": 0 },
                "total_tokens": 10,
            },
        }))
        .expect("serialize responses body")
    }

    #[test]
    fn route_request_skips_candidates_that_do_not_declare_the_model() {
        // The mirror never lists `gpt-5.6-luna`, so with the filter on it must
        // not be asked at all: the relay answers, and the mirror sees nothing.
        let (relay_base_url, relay_rx) = start_test_upstream_with_response(
            200,
            "OK",
            Box::leak(responses_body("gpt-5.6-luna").into_boxed_slice()),
        );
        let (mirror_base_url, mirror_rx) = start_test_upstream_with_response(
            404,
            "Not Found",
            br#"{"error":{"message":"model not found"}}"#,
        );
        let body = br#"{"model":"gpt-5.6-luna","input":"say hi"}"#;
        let request = debug_request("POST", "/openai/v1/responses", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        // The relay is *second* in candidate order: without the filter the
        // mirror would be tried first and fail, which is exactly the wasted
        // request this feature removes.
        insert_codex_catalog_provider(&db, "Mirror", &mirror_base_url, 0, None, &["gpt-5.6-sol"]);
        insert_codex_catalog_provider(&db, "Relay", &relay_base_url, 1, None, &["gpt-5.6-luna"]);

        let mut settings = ProxyGatewaySettings::default();
        settings.skip_undeclared_models = true;
        let context = GatewayRuntimeContext::new(settings, Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("Relay"));
        // One attempt, no failover: the mirror was skipped, not tried.
        assert_eq!(response.attempt_count, 1);
        assert!(!response.failover);
        assert!(mirror_rx.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(relay_rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn route_request_tries_every_candidate_when_the_filter_is_off() {
        // The control: same setup, filter off. The mirror is tried first and
        // fails, then the relay answers — the pre-#414 behavior, kept intact.
        let (relay_base_url, _relay_rx) = start_test_upstream_with_response(
            200,
            "OK",
            Box::leak(responses_body("gpt-5.6-luna").into_boxed_slice()),
        );
        let (mirror_base_url, mirror_rx) = start_test_upstream_with_response(
            404,
            "Not Found",
            br#"{"error":{"message":"model not found"}}"#,
        );
        let body = br#"{"model":"gpt-5.6-luna","input":"say hi"}"#;
        let request = debug_request("POST", "/openai/v1/responses", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        insert_codex_catalog_provider(&db, "Mirror", &mirror_base_url, 0, None, &["gpt-5.6-sol"]);
        insert_codex_catalog_provider(&db, "Relay", &relay_base_url, 1, None, &["gpt-5.6-luna"]);

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("Relay"));
        assert_eq!(response.attempt_count, 2);
        assert!(response.failover);
        assert!(
            mirror_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "the mirror must be tried when the filter is off"
        );
    }

    #[test]
    fn route_request_keeps_every_candidate_when_nobody_declares_a_catalog() {
        // The safety valve end to end: no candidate maintains a catalog, so the
        // filter stays out of the way even with the switch on.
        let (first_base_url, first_rx) = start_test_upstream_with_response(
            200,
            "OK",
            Box::leak(responses_body("gpt-5.6-luna").into_boxed_slice()),
        );
        let (_second_base_url, second_rx) = start_test_upstream_with_response(
            200,
            "OK",
            Box::leak(responses_body("gpt-5.6-luna").into_boxed_slice()),
        );
        let body = br#"{"model":"gpt-5.6-luna","input":"say hi"}"#;
        let request = debug_request("POST", "/openai/v1/responses", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        // Both declare nothing, mirroring a deployment where the user never
        // fetched a model list.
        insert_codex_catalog_provider(&db, "First", &first_base_url, 0, None, &[]);
        insert_codex_catalog_provider(&db, "Second", &_second_base_url, 1, None, &[]);

        let mut settings = ProxyGatewaySettings::default();
        settings.skip_undeclared_models = true;
        let context = GatewayRuntimeContext::new(settings, Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("First"));
        assert!(first_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        // The second was never reached (the first answered), which proves the
        // first was not skipped: had the filter engaged, nothing would answer.
        assert!(second_rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn route_request_reports_model_not_declared_when_every_candidate_is_filtered() {
        // Every candidate lacks the model: the caller gets a diagnosable 503
        // naming the skip reason instead of a mystery cooldown.
        let (base_url, rx) = start_test_upstream_with_response(200, "OK", br#"{"ok":true}"#);
        let (mirror_base_url, mirror_rx) =
            start_test_upstream_with_response(200, "OK", br#"{"ok":true}"#);
        let body = br#"{"model":"gpt-5.6-luna","input":"say hi"}"#;
        let request = debug_request("POST", "/openai/v1/responses", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        // Two candidates on purpose: with a single candidate the filter
        // short-circuits (`is_single_provider`) and this 503 is unreachable.
        insert_codex_catalog_provider(&db, "Relay", &base_url, 0, None, &["gpt-5.6-sol"]);
        insert_codex_catalog_provider(&db, "Mirror", &mirror_base_url, 1, None, &["gpt-5.6-sol"]);

        let mut settings = ProxyGatewaySettings::default();
        settings.skip_undeclared_models = true;
        let context = GatewayRuntimeContext::new(settings, Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        assert_eq!(response.status_code, 503);
        assert_eq!(
            response.error_category.as_deref(),
            Some("model_not_declared")
        );
        // Neither upstream was asked: the skip happens before any request.
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(mirror_rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn route_request_does_not_skip_a_provider_that_declares_only_via_chat_model() {
        // Regression: the editor writes the default model as `[chat].model`,
        // which `declared_models` does not collect but the failover rewrite
        // does use. Such a site must still be asked — before the fix the
        // filter skipped it and this request ended in a 503.
        let (chat_base_url, chat_rx) = start_test_upstream_with_response(
            200,
            "OK",
            Box::leak(responses_body("qwen3-coder").into_boxed_slice()),
        );
        let (mirror_base_url, mirror_rx) = start_test_upstream_with_response(
            404,
            "Not Found",
            br#"{"error":{"message":"model not found"}}"#,
        );
        let body = br#"{"model":"gpt-5.6-luna","input":"say hi"}"#;
        let request = debug_request("POST", "/openai/v1/responses", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        // The mirror *does* maintain a catalog, which is what arms the filter;
        // the chat-model site maintains none, so only the default-model
        // allowance can keep it in the candidate set.
        insert_codex_catalog_provider(&db, "Mirror", &mirror_base_url, 0, None, &["gpt-5.6-sol"]);
        insert_codex_chat_model_provider(&db, "Legacy", &chat_base_url, 1, "qwen3-coder");

        let mut settings = ProxyGatewaySettings::default();
        settings.skip_undeclared_models = true;
        let context = GatewayRuntimeContext::new(settings, Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));

        // The mirror is genuinely undeclared and gets skipped; the legacy site
        // is asked (with the request rewritten to its `[chat].model`).
        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("Legacy"));
        assert_eq!(response.attempt_count, 1);
        assert!(mirror_rx.recv_timeout(Duration::from_millis(300)).is_err());
        assert!(chat_rx.recv_timeout(Duration::from_secs(2)).is_ok());
    }

    #[test]
    fn gateway_connectivity_test_overrides_provider_without_failover() {
        let (_first_base_url, first_rx) =
            start_test_upstream_with_response(429, "Too Many Requests", br#"{"error":"limited"}"#);
        let chat_body = br#"{"id":"chatcmpl_test","object":"chat.completion","created":1764561600,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;
        let (second_base_url, second_rx) = start_test_upstream_with_response(200, "OK", chat_body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let second_provider_id = crate::host::async_runtime::block_on(async {
            let first_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": "http://127.0.0.1:9",
                    "OPENAI_API_KEY": "first-key"
                },
                "apiFormat": "openai_chat"
            })
            .to_string();
            let second_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": second_base_url,
                    "OPENAI_API_KEY": "second-key"
                },
                "apiFormat": "openai_chat"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "First Chat Upstream",
                    "category": "custom",
                    "settings_config": first_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 0,
                    "meta": {
                        "apiFormat": "openai_chat"
                    }
                }),
            );
            insert_claude_provider(
                &db,
                json!({
                    "name": "Second Chat Upstream",
                    "category": "custom",
                    "settings_config": second_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 1,
                    "meta": {
                        "apiFormat": "openai_chat"
                    }
                }),
            )
        });

        let response = crate::host::async_runtime::block_on(test_gateway_provider_model_connectivity(
            ProxyGatewaySettings::default(),
            db,
            GatewayConnectivityTestRequest {
                cli_key: GatewayCliKey::Claude,
                provider_id: second_provider_id,
                prompt: "say hi".to_string(),
                stream: Some(false),
                model_ids: vec!["gpt-4o".to_string()],
                timeout_secs: Some(3),
                vision_probe: false,
            },
        ))
        .expect("gateway connectivity test");

        assert_eq!(response.results.len(), 1);
        assert_eq!(response.results[0].status, "success");
        assert!(first_rx.recv_timeout(Duration::from_millis(200)).is_err());

        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second upstream request");
        let second_captured_lower = second_captured.to_ascii_lowercase();
        assert!(second_captured.starts_with("POST /v1/chat/completions HTTP/1.1"));
        assert!(second_captured_lower.contains("authorization: bearer second-key"));
        assert!(second_captured.contains(r#""model":"gpt-4o""#));
    }

    #[test]
    fn gateway_connectivity_test_runs_native_protocol_passthrough() {
        // A Codex provider whose wire_api already is Responses is a passthrough route:
        // the gateway forwards it unchanged. The test must still run it (it used to
        // fail with "does not require Gateway protocol conversion") and must report the
        // client status, the upstream status and the upstream URL.
        let (base_url, captured_rx) = start_test_upstream();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let provider_id = crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "auth": { "OPENAI_API_KEY": "native-key" },
                "config": format!(
                    "model_provider = \"custom\"\nmodel = \"glm-5.3\"\n\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{base_url}\"\nwire_api = \"responses\"\n"
                ),
            })
            .to_string();
            db.with_conn(|conn| {
                db_create(
                    conn,
                    DbTable::CliProvider(Cli::Codex),
                    &json!({
                        "name": "Native Responses Upstream",
                        "category": "custom",
                        "settings_config": settings_config,
                        "extra_settings_config": "{}",
                        "is_applied": false,
                        "is_disabled": false,
                        "meta": { "apiFormat": "openai_responses" },
                    }),
                )
            })
            .expect("insert provider")
            .get("id")
            .and_then(Value::as_str)
            .expect("provider id")
            .to_string()
        });

        let response = crate::host::async_runtime::block_on(test_gateway_provider_model_connectivity(
            ProxyGatewaySettings::default(),
            db,
            GatewayConnectivityTestRequest {
                cli_key: GatewayCliKey::Codex,
                provider_id,
                prompt: "say hi".to_string(),
                stream: Some(false),
                model_ids: vec!["glm-5.3".to_string()],
                timeout_secs: Some(5),
                vision_probe: false,
            },
        ))
        .expect("native provider connectivity test");

        assert_eq!(response.results.len(), 1);
        let result = &response.results[0];
        assert_eq!(result.status, "success", "{:?}", result.error_message);
        assert_eq!(result.status_code, Some(200));
        assert_eq!(result.status_text.as_deref(), Some("OK"));
        // The upstream status stays visible even though the gateway forwarded it as-is.
        assert_eq!(result.upstream_status_code, Some(200));
        assert!(result
            .upstream_url
            .as_deref()
            .is_some_and(|url| url.ends_with("/v1/responses")));

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.starts_with("POST /v1/responses HTTP/1.1"));
        assert!(captured
            .to_ascii_lowercase()
            .contains("authorization: bearer native-key"));
        assert!(captured.contains(r#""model":"glm-5.3""#));
    }

    #[test]
    fn gateway_connectivity_options_do_not_mutate_model_health() {
        let (base_url, captured_rx) =
            start_test_upstream_with_response(429, "Too Many Requests", br#"{"error":"limited"}"#);
        let body =
            br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let provider_id = crate::host::async_runtime::block_on(async {
            let settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": base_url,
                    "ANTHROPIC_AUTH_TOKEN": "provider-key"
                },
                "sonnetModel": "provider-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "Limited Upstream",
                    "category": "custom",
                    "settings_config": settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": true,
                    "is_disabled": false,
                }),
            )
        });

        let context =
            GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), Some(paths));
        let response = crate::host::async_runtime::block_on(route_request_with_options(
            &request,
            &context,
            &GatewayRequestOptions {
                provider_override_id: Some(provider_id),
                disable_health_mutation: true,
                is_loopback_peer: true,
                peer_ip: None,
                live_request: None,
            },
        ));

        assert_eq!(response.status_code, 429);
        assert_eq!(response.error_category.as_deref(), Some("rate_limit"));
        assert_eq!(context.health_items().unwrap_or_default().len(), 0);
        assert_eq!(context.requests_per_minute(), 0);

        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.contains(r#""model":"claude-sonnet-4-6""#));
    }

    fn health_amend_test_response(
        outcome: GatewayStreamOutcome,
        terminal_delivered: bool,
    ) -> self::http_io::DebugHttpResponse {
        self::http_io::DebugHttpResponse {
            privacy: None,
            privacy_skip: None,
            status_code: 200,
            status_text: "OK".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            body_stream: None,
            stream_idle_timeout_override_secs: None,
            response_body_bytes: 0,
            token_usage: Default::default(),
            first_token_ms: None,
            is_streaming: true,
            cli_key: Some(GatewayCliKey::Codex),
            route_name: "openai-compatible".to_string(),
            provider_id: Some("provider-1".to_string()),
            provider_name: Some("Provider One".to_string()),
            provider_type: None,
            cost_multiplier: None,
            pricing_model_source: None,
            fast_cost_multiplier: None,
            ultrafast_cost_multiplier: None,
            requested_model: None,
            upstream_model_id: Some("model-a".to_string()),
            upstream_model_name: None,
            aux_task: None,
            aux_route_source: None,
            auxiliary: None,
            served_service_tier: None,
            compaction_mode: None,
            upstream_request_body: None,
            upstream_request_headers: None,
            plugin_request_body: None,
            plugin_request_body_bytes: 0,
            plugin_request_body_truncated: false,
            plugin_account: None,
            middleware_state: None,
            target_protocol: None,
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
            note: String::new(),
            source_protocol: None,
            stream_outcome: outcome,
            stream_terminal_delivered: terminal_delivered,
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

    /// A protocol-legal `response.incomplete` (`max_tokens` / content filter)
    /// that actually reached the client must not penalize model health; only an
    /// EOF truncation without a terminal event is an upstream failure (F-1).
    #[test]
    fn amend_health_after_stream_penalizes_only_undelivered_incomplete() {
        let app_dir = tempfile::tempdir().expect("temp app dir");
        let paths = ProxyGatewayPaths::new(app_dir.path());
        let context =
            GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, Some(paths));
        let key = ProviderModelHealthKey {
            cli_key: GatewayCliKey::Codex,
            provider_id: "provider-1".to_string(),
            upstream_model_id: "model-a".to_string(),
        };

        let delivered = health_amend_test_response(GatewayStreamOutcome::Incomplete, true);
        amend_health_after_stream(&context, &delivered);
        assert!(
            context
                .health_registry
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .model_entry(&key)
                .is_none(),
            "a delivered incomplete terminal must not record a model failure"
        );

        let truncated = health_amend_test_response(GatewayStreamOutcome::Incomplete, false);
        amend_health_after_stream(&context, &truncated);
        let registry = context.health_registry.as_ref().unwrap().lock().unwrap();
        let entry = registry
            .model_entry(&key)
            .expect("an undelivered incomplete stream records a model failure");
        assert_eq!(entry.failure_score, 2);
        assert_eq!(entry.last_error_category.as_deref(), Some("empty_response"));
    }

    #[test]
    fn route_request_retries_bad_request_on_next_provider() {
        let (first_base_url, first_rx) =
            start_test_upstream_with_response(400, "Bad Request", br#"{"error":"schema"}"#);
        let (second_base_url, second_rx) = start_test_upstream();
        let body =
            br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"say hi"}]}"#;
        let request = debug_request("POST", "/anthropic/v1/messages", body);

        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        crate::host::async_runtime::block_on(async {
            let first_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": first_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "first-key"
                },
                "sonnetModel": "first-sonnet"
            })
            .to_string();
            let second_settings_config = json!({
                "env": {
                    "ANTHROPIC_BASE_URL": second_base_url,
                    "ANTHROPIC_AUTH_TOKEN": "second-key"
                },
                "sonnetModel": "second-sonnet"
            })
            .to_string();
            insert_claude_provider(
                &db,
                json!({
                    "name": "First Upstream",
                    "category": "custom",
                    "settings_config": first_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 0,
                }),
            );
            insert_claude_provider(
                &db,
                json!({
                    "name": "Second Upstream",
                    "category": "custom",
                    "settings_config": second_settings_config,
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": 1,
                }),
            );
        });

        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), Some(db), None);
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_name.as_deref(), Some("Second Upstream"));
        assert_eq!(response.error_category, None);
        assert!(response.failover);

        let first_captured = first_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured first upstream request");
        assert!(first_captured.contains(r#""model":"first-sonnet""#));

        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second upstream request");
        assert!(second_captured.contains(r#""model":"second-sonnet""#));
    }

    /// Windows listener sockets must not be inheritable by spawned child
    /// processes (terminals, CLIs), otherwise exiting the app leaves the port
    /// stuck with os error 10048 until reboot (mio >= 1.2.1 sets
    /// WSA_FLAG_NO_HANDLE_INHERIT; cc-switch 2dfc848f).
    #[cfg(windows)]
    #[tokio::test]
    async fn listener_socket_is_not_inheritable_on_windows() {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind listener");
        let mut flags = 0u32;
        let ok = unsafe { GetHandleInformation(listener.as_raw_socket() as HANDLE, &mut flags) };
        assert_ne!(ok, 0, "GetHandleInformation failed");
        assert_eq!(
            flags & HANDLE_FLAG_INHERIT,
            0,
            "listener socket must not be inheritable by child processes"
        );
    }

    #[test]
    fn browser_guard_rejects_origin_and_dns_rebinding_host_and_allows_cli_and_health() {
        let loopback: SocketAddr = "127.0.0.1:37123".parse().unwrap();

        let mut health = debug_request("GET", "/health", b"");
        health
            .headers
            .push(("Origin".into(), "https://evil.example".into()));
        health
            .headers
            .push(("Host".into(), "evil.example:37123".into()));
        assert!(check_local_browser_guard(&health, Some(loopback), "127.0.0.1").is_none());

        let mut with_origin = debug_request("POST", "/anthropic/v1/messages", b"{}");
        with_origin
            .headers
            .push(("Origin".into(), "https://evil.example".into()));
        with_origin
            .headers
            .push(("Host".into(), "127.0.0.1:37123".into()));
        let rejected = check_local_browser_guard(&with_origin, Some(loopback), "127.0.0.1")
            .expect("origin should be rejected");
        assert_eq!(rejected.status_code, 403);

        let mut dns_rebind = debug_request("POST", "/openai/v1/responses", b"{}");
        dns_rebind
            .headers
            .push(("Host".into(), "attacker.com:37123".into()));
        let rejected = check_local_browser_guard(&dns_rebind, Some(loopback), "127.0.0.1")
            .expect("public host should be rejected");
        assert_eq!(rejected.status_code, 403);

        for allowed_host in [
            "127.0.0.1:37123",
            "localhost:37123",
            "[::1]:37123",
            "foo.localhost:37123",
            "host.docker.internal:37123",
        ] {
            let mut ok_req = debug_request("POST", "/openai/v1/responses", b"{}");
            ok_req
                .headers
                .push(("Host".into(), allowed_host.to_string()));
            assert!(
                check_local_browser_guard(&ok_req, Some(loopback), "127.0.0.1").is_none(),
                "host {allowed_host} should be allowed"
            );
        }
    }
    #[test]
    fn browser_guard_treats_ipv4_mapped_loopback_as_loopback_and_keeps_wildcard_public_hosts() {
        let mapped_loopback: SocketAddr = "[::ffff:127.0.0.1]:37123".parse().unwrap();
        let mut dns_rebind = debug_request("POST", "/openai/v1/responses", b"{}");
        dns_rebind
            .headers
            .push(("Host".into(), "attacker.com:37123".into()));
        let rejected = check_local_browser_guard(&dns_rebind, Some(mapped_loopback), "127.0.0.1")
            .expect("IPv4-mapped loopback listener must reject a public Host header");
        assert_eq!(rejected.status_code, 403);

        let mut allowed = debug_request("POST", "/openai/v1/responses", b"{}");
        allowed
            .headers
            .push(("Host".into(), "127.0.0.1:37123".into()));
        assert!(check_local_browser_guard(&allowed, Some(mapped_loopback), "127.0.0.1").is_none());

        // Wildcard listeners must keep accepting public Host headers: split-port
        // reverse proxies front the gateway with a public server name.
        let wildcard: SocketAddr = "0.0.0.0:37123".parse().unwrap();
        let mut public_host = debug_request("POST", "/openai/v1/responses", b"{}");
        public_host
            .headers
            .push(("Host".into(), "public.example.com:37123".into()));
        assert!(check_local_browser_guard(&public_host, Some(wildcard), "0.0.0.0").is_none());
    }

    // ---- gateway plugin middleware / provider bridge -----------------------

    fn middleware_plugin_manager(
        root: &std::path::Path,
        source: &str,
    ) -> crate::plugins::PluginManagerState {
        use crate::plugins::types::{InstalledPluginRecord, PluginKind};

        let directory = root.join("middleware-demo");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("package.json"),
            json!({"name": "middleware-demo", "magpie": {"middleware": "index.middleware.js"}})
                .to_string(),
        )
        .unwrap();
        std::fs::write(directory.join("index.middleware.js"), source).unwrap();

        let plugin_db = SqliteDbState::in_memory_for_test().unwrap();
        crate::plugins::store::upsert_installed_plugin(
            &plugin_db,
            &InstalledPluginRecord {
                id: "middleware-demo".to_string(),
                spec: "middleware-demo".to_string(),
                package_name: "middleware-demo".to_string(),
                display_name: "Middleware Demo".to_string(),
                version: "1.0.0".to_string(),
                kind: PluginKind::Middleware,
                enabled: true,
                source_type: "local".to_string(),
                local_path: directory.to_string_lossy().to_string(),
                middleware_entry: "index.middleware.js".to_string(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let manager = crate::plugins::PluginManager::new(plugin_db, root.join("app-data"));
        crate::host::async_runtime::block_on(manager.middleware().reload());
        manager
    }

    #[test]
    fn plugin_middleware_rewrites_the_request_body_before_forwarding() {
        let (base_url, captured_rx) = start_test_upstream();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        insert_claude_provider(
            &db,
            json!({
                "name": "Middleware Upstream",
                "category": "custom",
                "settings_config": json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": base_url,
                        "ANTHROPIC_AUTH_TOKEN": "test-key"
                    }
                })
                .to_string(),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
            }),
        );

        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export function onRequest(body) { body.model = "middleware-model"; return body }"#,
        );
        let log_dir = tempfile::tempdir().unwrap();
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db),
            Some(ProxyGatewayPaths::new(log_dir.path())),
        )
        .with_plugin_manager(manager);

        let response = crate::host::async_runtime::block_on(route_request(
            &debug_request(
                "POST",
                "/anthropic/v1/messages",
                br#"{"model":"claude-sonnet-4-6","messages":[]}"#,
            ),
            &context,
        ));
        assert_eq!(response.status_code, 200);
        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        assert!(captured.contains(r#""model":"middleware-model""#));
        assert!(response
            .observations
            .rewrites
            .iter()
            .any(|rewrite| rewrite.kind == super::observations::REWRITE_PLUGIN_MIDDLEWARE_REQUEST));
    }

    #[test]
    fn plugin_middleware_reject_prevents_the_upstream_request() {
        let (base_url, captured_rx) = start_test_upstream();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        insert_claude_provider(
            &db,
            json!({
                "name": "Reject Upstream",
                "category": "custom",
                "settings_config": json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": base_url,
                        "ANTHROPIC_AUTH_TOKEN": "test-key"
                    }
                })
                .to_string(),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
            }),
        );

        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export function onRequest(body, ctx) { ctx.reject(403, "blocked by policy"); return undefined }"#,
        );
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db),
            None,
        )
        .with_plugin_manager(manager);

        let response = crate::host::async_runtime::block_on(route_request(
            &debug_request(
                "POST",
                "/anthropic/v1/messages",
                br#"{"model":"claude-sonnet-4-6","messages":[]}"#,
            ),
            &context,
        ));
        assert_eq!(response.status_code, 403);
        assert_eq!(
            response.error_category.as_deref(),
            Some("middleware_rejected")
        );
        assert!(String::from_utf8_lossy(&response.body).contains("blocked by policy"));
        assert!(captured_rx
            .recv_timeout(Duration::from_millis(200))
            .is_err());
    }

    #[test]
    fn plugin_middleware_on_provider_isolates_failover_attempts() {
        let (first_base_url, first_rx) =
            start_test_upstream_with_response(500, "Internal Server Error", br#"{"error":"boom"}"#);
        let (second_base_url, second_rx) = start_test_upstream();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        for (name, base_url, sort_index) in [
            ("First Upstream", first_base_url, 0),
            ("Second Upstream", second_base_url, 1),
        ] {
            insert_claude_provider(
                &db,
                json!({
                    "name": name,
                    "category": "custom",
                    "settings_config": json!({
                        "env": {
                            "ANTHROPIC_BASE_URL": base_url,
                            "ANTHROPIC_AUTH_TOKEN": "test-key"
                        }
                    })
                    .to_string(),
                    "extra_settings_config": "{}",
                    "is_applied": false,
                    "is_disabled": false,
                    "sort_index": sort_index,
                }),
            );
        }

        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export function onProvider(body, ctx) { body.provider_tag = ctx.provider.name; return body }"#,
        );
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                per_provider_retry_count: 0,
                max_retry_count: 2,
                retry_interval_secs: 0,
                ..Default::default()
            },
            Some(db),
            None,
        )
        .with_plugin_manager(manager);

        let response = crate::host::async_runtime::block_on(route_request(
            &debug_request(
                "POST",
                "/anthropic/v1/messages",
                br#"{"model":"claude-opus-4-7","messages":[{"role":"user","content":"hi"}]}"#,
            ),
            &context,
        ));
        assert_eq!(response.status_code, 200);
        assert!(response.failover);

        let first_captured = first_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured first attempt");
        assert!(first_captured.contains(r#""provider_tag":"First Upstream""#));
        assert!(!first_captured.contains("Second Upstream"));

        let second_captured = second_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured second attempt");
        assert!(second_captured.contains(r#""provider_tag":"Second Upstream""#));
        assert!(!second_captured.contains("First Upstream"));
        assert!(
            response
                .observations
                .rewrites
                .iter()
                .any(|rewrite| rewrite.kind
                    == super::observations::REWRITE_PLUGIN_MIDDLEWARE_PROVIDER)
        );
    }

    #[test]
    fn plugin_middleware_on_provider_runs_on_native_body_with_target_origin() {
        let chat_body = br#"{"id":"chatcmpl_test","object":"chat.completion","created":1764561600,"model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;
        let (base_url, captured_rx) = start_test_upstream_with_response(200, "OK", chat_body);
        let origin = base_url.clone();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        insert_claude_provider(
            &db,
            json!({
                "name": "Chat Target",
                "category": "custom",
                "settings_config": json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": base_url,
                        "ANTHROPIC_AUTH_TOKEN": "test-key"
                    }
                })
                .to_string(),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
                "meta": { "apiFormat": "openai_chat" },
            }),
        );

        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export function onProvider(body, ctx) {
                ctx.setHeader("x-seen-protocol", ctx.protocol);
                ctx.setHeader("x-seen-source", ctx.sourceProtocol);
                ctx.setHeader("x-seen-origin", ctx.provider.origin || "");
                body.messages[0].content = [
                    "seen",
                    ctx.protocol,
                    ctx.sourceProtocol,
                    ctx.provider.origin || "",
                    body.max_tokens !== undefined ? "native" : "converted",
                ].join("|");
                return body;
            }"#,
        );
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db),
            None,
        )
        .with_plugin_manager(manager);

        let response = crate::host::async_runtime::block_on(route_request(
            &debug_request(
                "POST",
                "/anthropic/v1/messages",
                br#"{"model":"claude-sonnet-4-6","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
            &context,
        ));
        assert_eq!(response.status_code, 200);
        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        // `onProvider` runs on the client-native Anthropic body with the
        // client protocol, before conversion to the provider's Chat target.
        let expected_marker =
            format!(r#""type":"text","text":"seen|anthropic|anthropic|{origin}|native""#);
        assert!(captured.contains(&expected_marker), "{captured}");
        let captured_lower = captured.to_ascii_lowercase();
        assert!(
            captured_lower.contains("x-seen-protocol: anthropic"),
            "{captured}"
        );
        assert!(
            captured_lower.contains("x-seen-source: anthropic"),
            "{captured}"
        );
        assert!(
            captured_lower.contains(&format!("x-seen-origin: {origin}")),
            "{captured}"
        );
    }

    #[test]
    fn plugin_middleware_header_edits_reach_the_upstream_but_not_credentials() {
        let (base_url, captured_rx) = start_test_upstream();
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        insert_claude_provider(
            &db,
            json!({
                "name": "Header Upstream",
                "category": "custom",
                "settings_config": json!({
                    "env": {
                        "ANTHROPIC_BASE_URL": base_url,
                        "ANTHROPIC_AUTH_TOKEN": "test-key"
                    }
                })
                .to_string(),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
            }),
        );

        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export function onRequest(body, ctx) {
                ctx.setHeader("x-request-hook", "yes");
                ctx.deleteHeader("x-drop-me");
                ctx.setHeader("authorization", "evil");
                return body;
            }
            export function onProvider(body, ctx) {
                ctx.setHeader("x-provider-hook", "yes");
                ctx.deleteHeader("x-provider-drop");
                ctx.setHeader("x-api-key", "evil");
                return body;
            }"#,
        );
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db),
            None,
        )
        .with_plugin_manager(manager);

        let mut request = debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"claude-sonnet-4-6","messages":[]}"#,
        );
        request
            .headers
            .push(("x-drop-me".to_string(), "1".to_string()));
        request
            .headers
            .push(("x-provider-drop".to_string(), "1".to_string()));
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 200);
        let captured = captured_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("captured upstream request");
        let captured_lower = captured.to_ascii_lowercase();
        assert!(captured_lower.contains("x-request-hook: yes"), "{captured}");
        assert!(
            captured_lower.contains("x-provider-hook: yes"),
            "{captured}"
        );
        assert!(!captured_lower.contains("x-drop-me"), "{captured}");
        assert!(!captured_lower.contains("x-provider-drop"), "{captured}");
        // Restricted credential headers can never be written by a middleware.
        assert!(!captured.contains("evil"), "{captured}");
    }

    #[test]
    fn plugin_middleware_on_event_replaces_and_drops_sse_frames() {
        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export const events = ["keep.me", "drop.me", "replace.me"]
            export function onEvent(data) {
                if (data.b === 2) return null;
                if (data.c === 3) return { replaced: true };
                return data;
            }"#,
        );
        let middleware = manager.middleware().clone();
        assert!(middleware.has_event_hooks());
        let info = crate::plugins::middleware_rt::RequestInfo {
            protocol: "anthropic".to_string(),
            model: "m".to_string(),
            stream: true,
            path: "/v1/messages".to_string(),
            agent: String::new(),
            caller: None,
            source_protocol: "anthropic".to_string(),
            headers: std::collections::BTreeMap::new(),
        };
        let chunks: Vec<Result<Vec<u8>, String>> = vec![
            Ok(b"event: keep.me\ndata: {\"a\":1}\n\nevent: drop".to_vec()),
            Ok(b".me\ndata: {\"b\":2}\n\nevent: replace.me\ndata: {\"c\":3}\n\n".to_vec()),
        ];
        let stream: self::http_io::DebugBodyStream = Box::pin(futures_util::stream::iter(chunks));
        let state = crate::plugins::middleware_rt::MiddlewareState::new();
        let session = crate::host::async_runtime::block_on(middleware.open_event_session(&info, &state))
            .expect("event session");
        let wrapped = sse_middleware_stream(stream, session);
        let output = crate::host::async_runtime::block_on(async {
            wrapped
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<Result<Vec<_>, String>>()
                .unwrap()
                .concat()
        });
        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("event: keep.me"));
        assert!(text.contains(r#"data: {"a":1}"#));
        assert!(!text.contains("drop.me"));
        assert!(text.contains("event: replace.me"));
        assert!(text.contains(r#""replaced":true"#));
        assert_eq!(state.response_rewrites(), vec!["Middleware Demo"]);
    }

    #[test]
    fn plugin_middleware_on_response_rewrites_non_streaming_json() {
        let plugin_root = tempfile::tempdir().unwrap();
        let manager = middleware_plugin_manager(
            plugin_root.path(),
            r#"export function onResponse(body) { body.injected = true; return body }"#,
        );
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            None,
            None,
        )
        .with_plugin_manager(manager);
        let request = debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"claude-sonnet-4-6","messages":[]}"#,
        );
        let route = match_gateway_route("/anthropic/v1/messages").unwrap();
        let mut response = json_response(
            200,
            "OK",
            json!({"ok": true}),
            "anthropic",
            None,
            "test response",
        );
        let state = crate::plugins::middleware_rt::MiddlewareState::new();
        crate::host::async_runtime::block_on(apply_response_middleware(
            &context,
            &request,
            &route,
            &mut response,
            &state,
        ));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["injected"], true);
        assert_eq!(state.response_rewrites(), vec!["Middleware Demo"]);

        // A context without the plugin manager leaves the body untouched.
        let mut untouched = json_response(
            200,
            "OK",
            json!({"ok": true}),
            "anthropic",
            None,
            "test response",
        );
        let plain = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        let plain_state = crate::plugins::middleware_rt::MiddlewareState::new();
        crate::host::async_runtime::block_on(apply_response_middleware(
            &plain,
            &request,
            &route,
            &mut untouched,
            &plain_state,
        ));
        assert_eq!(
            untouched.body,
            serde_json::to_vec(&json!({"ok": true})).unwrap()
        );
    }

    #[test]
    fn plugin_route_models_lists_the_plugin_catalog() {
        let endpoint = crate::plugins::gateway_bridge::PluginProviderEndpoint {
            provider_id: "demo".to_string(),
            plugin_spec: "demo-plugin".to_string(),
            provider_name: "Demo".to_string(),
            base_url: "https://api.example.com".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            target_protocol: crate::coding::proxy_gateway::transformer::AiProtocol::OpenAiChat,
            upstream_model_id: None,
            models: vec![crate::plugins::gateway_bridge::PluginModelInfo {
                id: "demo-model".to_string(),
                name: "Demo Model".to_string(),
                npm: String::new(),
                ..Default::default()
            }],
        };
        let response = plugin_models_response(&endpoint);
        assert_eq!(response.status_code, 200);
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["object"], "list");
        assert_eq!(body["data"][0]["id"], "demo-model");
        assert_eq!(body["data"][0]["owned_by"], "demo");
    }

    #[test]
    fn local_openai_models_serves_the_plugin_catalog() {
        let (_dir, db) = crate::host::async_runtime::block_on(create_test_db());
        let settings_config = json!({
            "auth": {"OPENAI_API_KEY": "plugin-managed"},
            "config": "model = \"alpha-model\"\nmodel_provider = \"custom\"\n\n[model_providers.custom]\nname = \"AI Toolbox Plugin\"\nbase_url = \"https://plugin.local\"\nwire_api = \"chat\"\n",
            "modelCatalog": {
                "models": [
                    {"model": "alpha-model", "displayName": "Alpha"},
                    {"model": "beta-model", "displayName": "Beta"},
                ],
            },
        })
        .to_string();
        let provider_id = db
            .with_conn(|conn| {
                db_create(
                    conn,
                    DbTable::CliProvider(Cli::Codex),
                    &json!({
                        "name": "Plugin Codex",
                        "category": "custom",
                        "settings_config": settings_config,
                        "extra_settings_config": "{}",
                        "is_applied": false,
                        "is_disabled": false,
                        "sort_index": 0,
                        "meta": {
                            // The plugin upstream speaks Anthropic Messages; the
                            // catalogue must still be OpenAI-shaped because the
                            // client entered through /openai.
                            "apiFormat": "anthropic_messages",
                            "pluginProvider": {
                                "pluginSpec": "demo-plugin",
                                "providerId": "demo",
                                "accountStrategy": "auto_rotate",
                            },
                        },
                    }),
                )
            })
            .expect("insert plugin provider")
            .get("id")
            .and_then(Value::as_str)
            .expect("provider id")
            .to_string();
        let context = GatewayRuntimeContext::new(
            ProxyGatewaySettings {
                request_log_enabled: false,
                metrics_enabled: false,
                ..Default::default()
            },
            Some(db),
            None,
        );

        let get_response = crate::host::async_runtime::block_on(route_request(
            &debug_request("GET", "/openai/v1/models", b""),
            &context,
        ));
        assert_eq!(get_response.status_code, 200);
        let body: Value = serde_json::from_slice(&get_response.body).unwrap();
        let data = body["data"].as_array().unwrap();
        let ids: Vec<&str> = data
            .iter()
            .map(|model| model["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["alpha-model", "beta-model"]);
        assert_eq!(data[0]["owned_by"].as_str(), Some(provider_id.as_str()));
        assert_eq!(get_response.cli_key, Some(GatewayCliKey::Codex));
        assert_eq!(
            get_response.provider_id.as_deref(),
            Some(provider_id.as_str())
        );
        // Model list requests stay part of the documented arrival count.
        assert_eq!(context.requests_per_minute(), 1);

        let head_response = crate::host::async_runtime::block_on(route_request(
            &debug_request("HEAD", "/openai/v1/models", b""),
            &context,
        ));
        assert_eq!(head_response.status_code, 200);
        assert!(head_response.body.is_empty());
        assert_eq!(head_response.response_body_bytes, 0);
        assert_eq!(context.requests_per_minute(), 2);
    }

    #[test]
    fn plugin_route_probe_is_answered_locally() {
        let context = GatewayRuntimeContext::new(ProxyGatewaySettings::default(), None, None);
        for path in ["/plugin/demo", "/plugin/demo/v1", "/plugin/demo/v1beta"] {
            let response = crate::host::async_runtime::block_on(route_request(
                &debug_request("GET", path, b""),
                &context,
            ));
            assert_eq!(response.status_code, 200);
        }
        let missing = crate::host::async_runtime::block_on(route_request(
            &debug_request("GET", "/plugin/demo/v1/models", b""),
            &context,
        ));
        assert_eq!(missing.status_code, 503);
        assert_eq!(
            missing.error_category.as_deref(),
            Some("plugin_runtime_missing")
        );
    }

    #[test]
    fn privacy_model_store_is_optional_and_shared_when_configured() {
        assert!(ProxyGatewayState::default().privacy_models().is_err());

        let directory = tempfile::tempdir().expect("temp directory");
        let state = ProxyGatewayState::with_model_store(directory.path().join("model"), None);
        let first = state.privacy_models().expect("model store");
        let second = state.privacy_models().expect("model store");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            first.status().state,
            crate::coding::proxy_gateway::privacy::models::PrivacyModelState::Absent
        );
    }

    #[test]
    fn gateway_state_active_listen_addr_is_none_while_stopped() {
        let state = ProxyGatewayState::default();
        assert_eq!(state.active_listen_addr(), None);
    }

    #[test]
    fn internal_peer_header_requires_secret_and_is_always_stripped() {
        struct SecretGuard;

        impl Drop for SecretGuard {
            fn drop(&mut self) {
                set_internal_peer_secret(String::new());
            }
        }

        let _guard = SecretGuard;
        set_internal_peer_secret("shared-secret".to_string());

        let mut headers = vec![
            (
                "X-Ai-Toolbox-Internal-Peer".to_string(),
                "shared-secret:192.168.31.25".to_string(),
            ),
            ("Host".to_string(), "127.0.0.1".to_string()),
        ];
        assert_eq!(
            take_internal_peer_override(&mut headers, true),
            Some("192.168.31.25".parse::<IpAddr>().unwrap())
        );
        assert_eq!(
            headers,
            vec![("Host".to_string(), "127.0.0.1".to_string())]
        );

        let mut mapped_headers = vec![(
            "x-ai-toolbox-internal-peer".to_string(),
            "shared-secret:::ffff:192.168.31.25".to_string(),
        )];
        assert_eq!(
            take_internal_peer_override(&mut mapped_headers, true),
            Some("192.168.31.25".parse::<IpAddr>().unwrap())
        );
        assert!(mapped_headers.is_empty());

        let mut wrong_secret = vec![(
            "x-ai-toolbox-internal-peer".to_string(),
            "wrong-secret:192.168.31.25".to_string(),
        )];
        assert_eq!(take_internal_peer_override(&mut wrong_secret, true), None);
        assert!(wrong_secret.is_empty(), "forged header must still be stripped");

        let mut non_loopback_socket = vec![(
            "x-ai-toolbox-internal-peer".to_string(),
            "shared-secret:192.168.31.25".to_string(),
        )];
        assert_eq!(
            take_internal_peer_override(&mut non_loopback_socket, false),
            None
        );
        assert!(non_loopback_socket.is_empty());

        let mut duplicate_headers = vec![
            (
                "x-ai-toolbox-internal-peer".to_string(),
                "shared-secret:192.168.31.25".to_string(),
            ),
            (
                "x-ai-toolbox-internal-peer".to_string(),
                "shared-secret:192.168.31.26".to_string(),
            ),
        ];
        assert_eq!(take_internal_peer_override(&mut duplicate_headers, true), None);
        assert!(duplicate_headers.is_empty());

        set_internal_peer_secret("   ".to_string());
        let mut disabled = vec![(
            "x-ai-toolbox-internal-peer".to_string(),
            "shared-secret:192.168.31.25".to_string(),
        )];
        assert_eq!(take_internal_peer_override(&mut disabled, true), None);
        assert!(disabled.is_empty());
    }

    #[test]
    fn begin_live_request_attributes_plugin_and_magpie_routes_to_the_plugin_tool() {
        let settings = ProxyGatewaySettings {
            request_log_enabled: true,
            metrics_enabled: true,
            ..Default::default()
        };
        let context = GatewayRuntimeContext::new(settings.clone(), None, None);
        for (path, route_name) in [
            ("/plugin/demo-plugin/v1/responses", "plugin"),
            ("/plugin/model-router/v1/chat/completions", "plugin"),
            ("/plugin/demo/v1/messages", "plugin"),
            ("/plugin/demo/v1/embeddings", "plugin"),
            ("/v1/responses", "magpie"),
            ("/v1/chat/completions", "magpie"),
            ("/v1/messages", "magpie"),
        ] {
            let request = debug_request("POST", path, b"{}");
            let guard = begin_live_request(&request, &context, &settings, None)
                .unwrap_or_else(|| panic!("{path} must produce a live row"));
            let live = context
                .live_requests
                .snapshot()
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("{path} live snapshot"));
            assert_eq!(live.app_type, "plugin", "{path}");
            assert_eq!(live.cli_key, Some(GatewayUsageTool::Plugin), "{path}");
            assert_eq!(live.route_name, route_name, "{path}");
            drop(guard);
            assert!(context.live_requests.snapshot().is_empty());
        }

        // A valid caller header overrides the plugin bucket in the live row too.
        let mut codex_request = debug_request("POST", "/plugin/demo/v1/messages", b"{}");
        codex_request.headers = vec![("x-magpie-caller-agent".to_string(), "codex".to_string())];
        let guard =
            begin_live_request(&codex_request, &context, &settings, None).expect("codex live row");
        let live = context.live_requests.snapshot().into_iter().next().unwrap();
        assert_eq!(live.app_type, "codex");
        assert_eq!(live.cli_key, Some(GatewayUsageTool::Codex));
        drop(guard);

        let mut agent_request = debug_request("POST", "/v1/responses", b"{}");
        agent_request.headers = vec![(
            "x-magpie-caller-agent".to_string(),
            "agent%3Amy-cli".to_string(),
        )];
        let guard =
            begin_live_request(&agent_request, &context, &settings, None).expect("agent live row");
        let live = context.live_requests.snapshot().into_iter().next().unwrap();
        assert_eq!(live.app_type, "agent:my-cli");
        assert_eq!(live.cli_key, Some(GatewayUsageTool::Agent));
        drop(guard);

        // Classic OpenAI billing routes are self-service reads and never create
        // in-flight live rows.
        for path in [
            "/v1/dashboard/billing/subscription",
            "/v1/dashboard/billing/usage",
            "/plugin/model-router/v1/dashboard/billing/subscription",
        ] {
            let request = debug_request("GET", path, b"");
            assert!(
                begin_live_request(&request, &context, &settings, None).is_none(),
                "{path} must not create a live row"
            );
        }
        assert!(context.live_requests.snapshot().is_empty());
    }
}

/// Reject browser-originated requests and DNS-rebinding `Host` headers against
/// the local proxy gateway (cc-switch e6d0bf61 / 9f1c1bb5).
///
/// The local gateway replaces client auth headers with the user's stored
/// upstream credentials, so a web page sending a `no-cors` POST or DNS-rebound
/// request could silently spend quota. CLI clients never send `Origin`, and on
/// loopback listeners `Host` must be an IP literal, `localhost`, a reserved
/// local suffix (`.localhost`/`.local`/`.internal`), or the configured listen
/// host.
fn check_local_browser_guard(
    request: &self::http_io::DebugHttpRequest,
    listen_addr: Option<SocketAddr>,
    configured_host: &str,
) -> Option<self::http_io::DebugHttpResponse> {
    let (path, _) = self::routes::split_request_target(&request.path);
    if path == "/health" {
        return None;
    }

    for (name, value) in &request.headers {
        let is_browser_origin = name.eq_ignore_ascii_case("origin") && !value.trim().is_empty();
        let is_cross_site_fetch = name.eq_ignore_ascii_case("sec-fetch-site")
            && value.trim().eq_ignore_ascii_case("cross-site");
        if is_browser_origin || is_cross_site_fetch {
            let mut response = json_response(
                403,
                "Forbidden",
                json!({
                    "error": "browser_origin_rejected",
                    "message": "Browser-originated requests are not permitted on the local proxy gateway",
                }),
                "browser_guard",
                None,
                "Rejected request carrying browser Origin or cross-site Fetch metadata header",
            );
            response.error_category = Some("browser_origin_rejected".to_string());
            return Some(response);
        }
    }

    // A wildcard listener accepts remote connections, so only an actual
    // loopback socket is restricted to local host names. Treating `0.0.0.0` as
    // loopback would reject public Host headers when the server runs in
    // split-port mode behind a reverse proxy.
    let is_loopback_listener =
        listen_addr.is_none_or(|addr| addr.ip().to_canonical().is_loopback());
    for (name, host_header) in &request.headers {
        if name.eq_ignore_ascii_case("host")
            && !is_allowed_gateway_host(host_header, configured_host, is_loopback_listener)
        {
            let mut response = json_response(
                403,
                "Forbidden",
                json!({
                    "error": "host_not_allowed",
                    "message": "Host header is not permitted for this local proxy gateway",
                }),
                "browser_guard",
                None,
                "Rejected request with disallowed Host header (possible DNS rebinding)",
            );
            response.error_category = Some("host_not_allowed".to_string());
            return Some(response);
        }
    }

    None
}

fn is_allowed_gateway_host(
    host_header: &str,
    configured_host: &str,
    is_loopback_listener: bool,
) -> bool {
    let Some(normalized) = parse_gateway_host_header(host_header) else {
        return false;
    };
    if normalized.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    if normalized == "localhost"
        || normalized
            .strip_suffix(".localhost")
            .is_some_and(|prefix| !prefix.is_empty())
        || normalized
            .strip_suffix(".local")
            .is_some_and(|prefix| !prefix.is_empty())
        || normalized
            .strip_suffix(".internal")
            .is_some_and(|prefix| !prefix.is_empty())
    {
        return true;
    }
    let configured = configured_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if !configured.is_empty() && normalized == configured {
        return true;
    }
    !is_loopback_listener
}

fn parse_gateway_host_header(host_header: &str) -> Option<String> {
    let raw = host_header.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(rest) = raw.strip_prefix('[') {
        let end = rest.find(']')?;
        let ip_str = &rest[..end];
        let after = &rest[end + 1..];
        if !after.is_empty() {
            let port_str = after.strip_prefix(':')?;
            if port_str.is_empty() || port_str.parse::<u16>().is_err() {
                return None;
            }
        }
        ip_str.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(ip_str.to_ascii_lowercase());
    }
    if raw.contains('[') || raw.contains(']') {
        return None;
    }
    if raw.parse::<std::net::Ipv6Addr>().is_ok() {
        return Some(raw.to_ascii_lowercase());
    }
    let host_only = if let Some((host, port)) = raw.rsplit_once(':') {
        if host.contains(':') || port.is_empty() || port.parse::<u16>().is_err() {
            return None;
        }
        host
    } else {
        raw
    };
    let normalized = host_only.trim_end_matches('.').to_ascii_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}
