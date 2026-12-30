//! Shared runtime state for HTTP handlers, middleware and graceful shutdown.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use ai_toolbox_lib::host::AppHandle;
use ai_toolbox_lib::SqliteDbState;
use tokio::sync::watch;

use crate::auth::AuthState;
use crate::config::ServerConfig;
use crate::security::PanelSecurityState;
use crate::trusted_proxies::TrustedProxies;

/// Per-request network facts resolved by the request-context middleware.
#[derive(Debug, Clone, Copy)]
pub struct ClientRequestContext {
    pub peer: SocketAddr,
    pub client_ip: IpAddr,
    pub is_https: bool,
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<ServerConfig>,
    pub trusted_proxies: Arc<TrustedProxies>,
    pub app: AppHandle,
    pub db: SqliteDbState,
    pub auth: Arc<AuthState>,
    pub security: Arc<PanelSecurityState>,
    pub ui_dir: PathBuf,
    pub uploads_dir: PathBuf,
    pub shutdown_tx: watch::Sender<bool>,
    /// Shared secret injected into the gateway's internal peer header in
    /// single-port mode. `None` in split-port mode.
    pub internal_peer_secret: Option<String>,
    pub started_at: Instant,
}

impl AppState {
    pub fn single_port(&self) -> bool {
        self.config.single_port()
    }

    pub fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }
}
