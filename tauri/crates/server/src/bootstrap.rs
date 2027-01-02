//! Server bootstrap: logging, startup wiring, listeners and graceful shutdown.
//!
//! The startup order mirrors the desktop `run()` sequence in `tauri/src/lib.rs`
//! so the headless binary shares persistence, plugin, gateway and scheduler
//! behavior with the desktop application.

use std::fs::{self, OpenOptions};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ai_toolbox_lib::app_paths;
use ai_toolbox_lib::coding;
use ai_toolbox_lib::control_api;
use ai_toolbox_lib::db::{self, SqliteDbState};
use ai_toolbox_lib::host::{
    AppHandle, HeadlessAppHandle, RuntimeCapabilities, RuntimeMode,
};
use ai_toolbox_lib::plugins::types::origin_from_url;
use ai_toolbox_lib::plugins::{self, PluginManagerState};
use ai_toolbox_lib::settings;
use ai_toolbox_lib::startup_recovery::StartupRecovery;
use simplelog::{
    ColorChoice, CombinedLogger, Config, LevelFilter, SharedLogger, TermLogger, TerminalMode,
    WriteLogger,
};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::auth::AuthState;
use crate::config::{ServerConfig, ENV_DATA_DIR};
use crate::http;
use crate::state::AppState;
use crate::trusted_proxies::TrustedProxies;

const SHUTDOWN_BUDGET: Duration = Duration::from_secs(55);
const HTTP_DRAIN_LIMIT: Duration = Duration::from_secs(15);

/// Normalize `AI_TOOLBOX_DATA_DIR` (including relative values) and initialize
/// the process-wide resolved data directory before any subsystem reads it.
pub fn init_data_dir_from_env() -> Result<std::path::PathBuf, String> {
    if let Ok(raw) = std::env::var(ENV_DATA_DIR) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let path = std::path::PathBuf::from(trimmed);
            let absolute = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .map_err(|error| format!("Failed to resolve current directory: {error}"))?
                    .join(path)
            };
            std::env::set_var(ENV_DATA_DIR, absolute);
        }
    }
    app_paths::init_resolved_data_dir();
    Ok(app_paths::resolved_data_dir())
}

/// Run the server until SIGINT/SIGTERM (or an internal server failure), then
/// perform the bounded graceful shutdown sequence.
pub async fn run(config: ServerConfig) -> Result<(), String> {
    fs::create_dir_all(&config.data_dir).map_err(|error| {
        format!(
            "Failed to create data directory {}: {error}",
            config.data_dir.display()
        )
    })?;
    let data_dir = config.data_dir.clone();

    init_logging(&data_dir);
    log::info!(
        "[server] AI Toolbox server v{} starting (data_dir={})",
        env!("CARGO_PKG_VERSION"),
        data_dir.display()
    );

    let uploads_dir = data_dir.join("tmp").join("uploads");
    fs::create_dir_all(&uploads_dir).map_err(|error| {
        format!(
            "Failed to create upload directory {}: {error}",
            uploads_dir.display()
        )
    })?;
    let exports_dir = data_dir.join("tmp").join("exports");
    fs::create_dir_all(&exports_dir).map_err(|error| {
        format!(
            "Failed to create export staging directory {}: {error}",
            exports_dir.display()
        )
    })?;

    let (trusted_proxies, invalid_proxy_entries) =
        TrustedProxies::parse(&config.trusted_proxies_raw);
    if !invalid_proxy_entries.is_empty() {
        log::warn!(
            "[server] Ignoring invalid AI_TOOLBOX_TRUSTED_PROXIES entries: {}",
            invalid_proxy_entries.join(", ")
        );
    }
    if !trusted_proxies.is_empty() {
        log::info!(
            "[server] Trusted reverse proxies configured: {} network(s)",
            trusted_proxies.len()
        );
    }

    // File-based model caches use the same data directory as desktop.
    coding::open_code::free_models::set_cache_dir(data_dir.clone());
    coding::open_code::free_models::init_default_provider_models();
    coding::preset_models::set_cache_dir(data_dir.clone());
    coding::proxy_gateway::provider_profiles::set_cache_dir(data_dir.clone());
    db::model_pricing_seed::set_cache_dir(data_dir.clone());

    let sqlite_db_path = data_dir.join(db::SQLITE_DATABASE_FILE);
    log::info!(
        "[server] Opening SQLite database {}",
        sqlite_db_path.display()
    );
    let db = SqliteDbState::open(sqlite_db_path)
        .map_err(|error| format!("Failed to initialize SQLite database: {error}"))?;

    let capabilities = RuntimeCapabilities {
        runtime_mode: RuntimeMode::Server,
        is_docker: config.is_docker,
        supports_tray: false,
        supports_auto_launch: false,
        supports_keep_awake: false,
        supports_mini_browser: false,
        supports_window_zoom: false,
        supports_wsl: false,
        supports_local_folder_reveal: false,
        supports_native_dialog: false,
        supports_desktop_updater: false,
        supports_local_cli_takeover: false,
        default_hide_local_cli_tabs: true,
        public_url: config.public_url.clone(),
        export_staging_dir: Some(exports_dir.to_string_lossy().to_string()),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
    };
    let app = HeadlessAppHandle::new(data_dir.clone(), capabilities);
    let _ = app.manage(StartupRecovery::new());
    let _ = app.manage(db.clone());

    let plugin_manager = plugins::PluginManager::new(db.clone(), data_dir.clone());
    let plugin_panel_origin = config.public_url.as_deref().and_then(origin_from_url);
    plugin_manager.page_server().set_headless_origin_config(
        config.plugin_port,
        config.plugin_origin.clone(),
        plugin_panel_origin,
    );
    let _ = app.manage(plugin_manager.clone());

    let panel_security = Arc::new(crate::security::PanelSecurityState::new(
        db.clone(),
        config.ip_whitelist_disabled_by_env,
        config.panel_entry_disabled_by_env,
        config.ip_ban_disabled_by_env,
    ));
    crate::security::sync_gateway_whitelist(&db, Some(&plugin_manager), &panel_security);

    let middleware_for_startup = plugin_manager.middleware().clone();
    tokio::spawn(async move {
        middleware_for_startup.reload().await;
    });

    let refresh_manager = plugin_manager.clone();
    let refresh_data_dir = data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let flag = refresh_data_dir
            .join(settings::backup::plugins::PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME);
        if !flag.exists() {
            return;
        }
        let _ = fs::remove_file(&flag);
        if let Err(error) = plugins::installer::refresh_installed_plugins(
            refresh_manager.db(),
            refresh_manager.paths(),
        ) {
            log::warn!(
                "[server] Failed to refresh installed plugins after restore: {error}"
            );
        }
        refresh_manager.host().refresh_gateway_hooks_flag();
    });

    let tools_manager_for_snapshot = plugin_manager.clone();
    tokio::task::spawn_blocking(move || {
        coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(
            &tools_manager_for_snapshot,
        );
    });

    let privacy_model_root = coding::proxy_gateway::paths::ProxyGatewayPaths::new(
        data_dir.clone(),
    )
    .privacy_models_dir();
    let _ = app.manage(coding::proxy_gateway::ProxyGatewayState::with_model_store(
        privacy_model_root,
        Some(db.clone()),
    ));

    let mut control_settings = match control_api::settings::load_control_api_settings(&db) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!(
                "[server] Failed to load Control API settings, using defaults: {error}"
            );
            control_api::settings::ControlApiSettings::default()
        }
    };
    control_settings.approval_mode = config.control_api_mode.approval_mode();
    let control_settings = match control_api::settings::save_control_api_settings(&db, &control_settings) {
        Ok(saved) => saved,
        Err(error) => {
            log::warn!("[server] Failed to persist Control API settings: {error}");
            control_settings
        }
    };
    let _ = app.manage(control_api::ControlApiState::new(
        app.clone(),
        db.clone(),
        control_settings,
    ));

    let _ = app.manage(coding::ssh::SshSessionState(Arc::new(
        tokio::sync::Mutex::new(coding::ssh::SshSession::new()),
    )));

    if let Some(control_state) = app.try_state::<control_api::ControlApiState>() {
        match control_api::start_if_enabled(&control_state).await {
            Ok(true) => log::info!("[server] Agent Control API started"),
            Ok(false) => log::info!("[server] Agent Control API disabled"),
            Err(error) => log::warn!("[server] Failed to start Agent Control API: {error}"),
        }
    }

    // Background schedulers shared with desktop.
    coding::auth_refresh::start(app.clone());
    coding::resource_refresh::start(app.clone());
    plugin_manager
        .tasks()
        .start(app.clone(), plugin_manager.clone());
    plugin_manager
        .checkin()
        .start(app.clone(), plugin_manager.clone());
    // Plugin host idle sleep: 30-second check that stops Bun only when the
    // opt-in setting allows and nothing depends on it.
    plugin_manager.host().start_idle_sleep_monitor();
    coding::skills::auto_update::start(app.clone());
    coding::skills::auto_discover::start(app.clone());
    coding::proxy_gateway::session_import::start(app.clone());

    let auth = Arc::new(AuthState::with_security(
        db.clone(),
        crate::auth::AuthTiming::default(),
        panel_security.clone(),
    ));
    if let Err(error) = auth.seed_admin_from_env(&config.admin_seed) {
        log::warn!("[server] Failed to seed panel admin from environment: {error}");
    }

    let panel_port = config.effective_panel_port();
    coding::oauth_relay::OAuthCallbackRegistry::reserve_port(panel_port);
    if !config.single_port() {
        coding::oauth_relay::OAuthCallbackRegistry::reserve_port(config.gateway_port);
    }

    let panel_listener = TcpListener::bind(SocketAddr::new(config.host, panel_port))
        .await
        .map_err(|error| {
            format!("Failed to bind panel listener on {}:{panel_port}: {error}", config.host)
        })?;
    let public_listen_addr = panel_listener
        .local_addr()
        .map_err(|error| format!("Failed to read panel listener address: {error}"))?;
    let plugin_listener = match config.plugin_port {
        Some(plugin_port) => Some(
            TcpListener::bind(SocketAddr::new(config.host, plugin_port))
                .await
                .map_err(|error| {
                    format!(
                        "Failed to bind plugin page listener on {}:{plugin_port}: {error}",
                        config.host
                    )
                })?,
        ),
        None => None,
    };

    let internal_peer_secret = if config.single_port() {
        let secret = generate_internal_peer_secret()?;
        coding::proxy_gateway::set_internal_peer_secret(secret.clone());
        Some(secret)
    } else {
        coding::proxy_gateway::set_internal_peer_secret(String::new());
        None
    };
    coding::proxy_gateway::set_server_fail_closed(!config.allow_no_key);

    let gateway_status = start_gateway(&app, &db, &config, &data_dir, public_listen_addr)?;
    let gateway_port = gateway_status
        .listen_port
        .ok_or_else(|| "Proxy gateway started without a listening port".to_string())?;
    coding::oauth_relay::OAuthCallbackRegistry::reserve_port(gateway_port);

    if config.single_port() {
        log::info!(
            "[server] Proxy gateway listening on 127.0.0.1:{gateway_port} (internal; public traffic is proxied through port {panel_port})"
        );
        log::info!("[server] Panel listening on {}:{panel_port}", config.host);
    } else {
        log::info!(
            "[server] Proxy gateway listening on {}:{}",
            config.host,
            gateway_port
        );
        log::info!("[server] Panel listening on {}:{panel_port}", config.host);
    }
    if let Some(plugin_port) = config.plugin_port {
        log::info!(
            "[server] Plugin page listener listening on {}:{plugin_port}",
            config.host
        );
    }

    match auth.is_initialized() {
        Ok(false) => log::warn!(
            "[server] Panel admin is not initialized yet. Open the web panel to create the first admin account, or provide AI_TOOLBOX_ADMIN_USER and AI_TOOLBOX_ADMIN_PASSWORD(_HASH) on first run."
        ),
        Ok(true) => {}
        Err(error) => log::warn!("[server] Failed to check panel admin state: {error}"),
    }
    if !config.allow_no_key {
        if !plugin_manager.api_keys().has_enabled_key() {
            log::warn!(
                "[server] Gateway Fail-Closed protection is active: no enabled plugin API key is configured, so non-local gateway requests will be rejected with HTTP 401. Create and enable an API key in the panel or set AI_TOOLBOX_ALLOW_NO_KEY=1 to disable Fail-Closed."
            );
        }
    }

    let ui_dir = config.ui_dir.clone();
    let (shutdown_tx, _) = watch::channel(false);
    let state = AppState {
        config: Arc::new(config),
        trusted_proxies: Arc::new(trusted_proxies),
        app: app.clone(),
        db: db.clone(),
        auth: auth.clone(),
        security: panel_security,
        ui_dir,
        uploads_dir,
        shutdown_tx,
        internal_peer_secret,
        started_at: Instant::now(),
    };
    let router = http::build_router(state.clone());

    let shutdown_receiver = state.shutdown_receiver();
    let serve = axum::serve(
        panel_listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(wait_for_shutdown_channel(shutdown_receiver));
    let mut serve_task = tokio::spawn(async move {
        if let Err(error) = serve.await {
            log::error!("[server] HTTP server error: {error}");
            return Err(error.to_string());
        }
        Ok::<(), String>(())
    });
    let mut plugin_serve_task = plugin_listener.map(|plugin_listener| {
        let plugin_router = http::build_plugin_router(state.clone());
        let shutdown_receiver = state.shutdown_receiver();
        let serve = axum::serve(
            plugin_listener,
            plugin_router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(wait_for_shutdown_channel(shutdown_receiver));
        tokio::spawn(async move {
            if let Err(error) = serve.await {
                log::error!("[server] Plugin page server error: {error}");
                return Err(error.to_string());
            }
            Ok::<(), String>(())
        })
    });

    log::info!("[server] Server is ready");
    let serve_failure = tokio::select! {
        _ = wait_for_shutdown_signal() => None,
        result = &mut serve_task => {
            match result {
                Ok(Ok(())) => {
                    log::warn!("[server] HTTP server stopped unexpectedly");
                    Some("HTTP server stopped unexpectedly".to_string())
                }
                Ok(Err(error)) => Some(format!("HTTP server error: {error}")),
                Err(error) => Some(format!("HTTP server task failed: {error}")),
            }
        }
        result = async {
            match plugin_serve_task.as_mut() {
                Some(task) => task.await,
                None => std::future::pending().await,
            }
        } => {
            match result {
                Ok(Ok(())) => {
                    log::warn!("[server] Plugin page server stopped unexpectedly");
                    Some("Plugin page server stopped unexpectedly".to_string())
                }
                Ok(Err(error)) => Some(format!("Plugin page server error: {error}")),
                Err(error) => Some(format!("Plugin page server task failed: {error}")),
            }
        }
    };
    let serve_already_stopped = serve_task.is_finished();
    let plugin_serve_already_stopped = plugin_serve_task
        .as_ref()
        .is_some_and(|task| task.is_finished());

    run_shutdown_sequence(
        state,
        &app,
        &db,
        &plugin_manager,
        &mut serve_task,
        &mut plugin_serve_task,
        serve_already_stopped,
        plugin_serve_already_stopped,
    )
    .await;

    match serve_failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub(crate) fn start_gateway(
    app: &AppHandle,
    db: &SqliteDbState,
    config: &ServerConfig,
    data_dir: &Path,
    public_listen_addr: SocketAddr,
) -> Result<coding::proxy_gateway::types::ProxyGatewayStatus, String> {
    let settings = coding::proxy_gateway::settings::load_settings_from_sqlite_state(db)
        .map_err(|error| format!("Failed to load proxy gateway settings: {error}"))?;
    let paths = coding::proxy_gateway::paths::ProxyGatewayPaths::new(data_dir);
    let gateway_state = app.state::<coding::proxy_gateway::ProxyGatewayState>();
    let mut manager = gateway_state
        .manager
        .lock()
        .map_err(|_| "Proxy gateway manager lock poisoned".to_string())?;
    if config.single_port() {
        manager.set_server_listen_override("127.0.0.1", 0)?;
        // Single-port traffic reaches the internal gateway through this public
        // reverse-proxy listener, so guard it against self-loopback too.
        manager.set_extra_loopback_addrs(vec![public_listen_addr]);
    } else {
        manager.set_server_listen_override(config.host.to_string(), config.gateway_port)?;
        manager.clear_extra_loopback_addrs();
    }
    manager
        .start_with_context_and_app(settings, db.clone(), paths, app.clone())
        .map_err(|error| format!("Failed to start proxy gateway: {error}"))
}

fn generate_internal_peer_secret() -> Result<String, String> {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Failed to generate internal gateway proxy secret".to_string())?;
    Ok(hex::encode(bytes))
}

fn init_logging(data_dir: &Path) {
    let log_dir = data_dir.join("logs");
    if let Err(error) = fs::create_dir_all(&log_dir) {
        eprintln!(
            "Failed to create log directory {}: {error}",
            log_dir.display()
        );
    }
    let level = LevelFilter::Info;
    let mut loggers: Vec<Box<dyn SharedLogger>> = vec![TermLogger::new(
        level,
        Config::default(),
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )];
    match OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("server.log"))
    {
        Ok(file) => loggers.push(WriteLogger::new(
            level,
            Config::default(),
            file,
        )),
        Err(error) => eprintln!(
            "Failed to open log file {}: {error}",
            log_dir.join("server.log").display()
        ),
    }
    if let Err(error) = CombinedLogger::init(loggers) {
        eprintln!("Failed to initialize server logging: {error}");
    }
}

async fn wait_for_shutdown_channel(mut receiver: watch::Receiver<bool>) {
    loop {
        let shutdown_requested = *receiver.borrow();
        if shutdown_requested {
            break;
        }
        if receiver.changed().await.is_err() {
            break;
        }
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        log::info!("[server] Received SIGINT; starting graceful shutdown");
                    }
                    _ = sigterm.recv() => {
                        log::info!("[server] Received SIGTERM; starting graceful shutdown");
                    }
                }
            }
            Err(error) => {
                log::warn!("[server] Failed to install SIGTERM handler: {error}");
                let _ = tokio::signal::ctrl_c().await;
                log::info!("[server] Received interrupt; starting graceful shutdown");
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        log::info!("[server] Received interrupt; starting graceful shutdown");
    }
}

fn remaining_budget(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

async fn run_shutdown_sequence(
    state: AppState,
    app: &AppHandle,
    db: &SqliteDbState,
    plugin_manager: &PluginManagerState,
    serve_task: &mut tokio::task::JoinHandle<Result<(), String>>,
    plugin_serve_task: &mut Option<tokio::task::JoinHandle<Result<(), String>>>,
    serve_already_stopped: bool,
    plugin_serve_already_stopped: bool,
) {
    let deadline = Instant::now() + SHUTDOWN_BUDGET;

    // 1. Stop accepting new HTTP connections and drain in-flight requests.
    let _ = state.shutdown_tx.send(true);
    if !serve_already_stopped {
        let drain_budget = remaining_budget(deadline).min(HTTP_DRAIN_LIMIT);
        match tokio::time::timeout(drain_budget, &mut *serve_task).await {
            Ok(_) => log::info!("[server] HTTP server drained"),
            Err(_) => {
                serve_task.abort();
                log::warn!("[server] HTTP drain timed out; aborted remaining connections");
            }
        }
    }
    if let Some(task) = plugin_serve_task.as_mut() {
        if !plugin_serve_already_stopped {
            let drain_budget = remaining_budget(deadline).min(HTTP_DRAIN_LIMIT);
            match tokio::time::timeout(drain_budget, &mut *task).await {
                Ok(_) => log::info!("[server] Plugin page server drained"),
                Err(_) => {
                    task.abort();
                    log::warn!(
                        "[server] Plugin page server drain timed out; aborted remaining connections"
                    );
                }
            }
        }
    }

    // 2. Stop the proxy gateway (closes WebSockets and flushes model-health.json).
    let app_for_gateway = app.clone();
    let gateway_stop = tokio::task::spawn_blocking(move || {
        if let Some(gateway_state) =
            app_for_gateway.try_state::<coding::proxy_gateway::ProxyGatewayState>()
        {
            if let Ok(mut manager) = gateway_state.manager.lock() {
                if let Err(error) = manager.stop() {
                    log::warn!("[server] Proxy gateway stop reported an error: {error}");
                }
                manager.clear_extra_loopback_addrs();
            }
        }
    });
    match tokio::time::timeout(remaining_budget(deadline), gateway_stop).await {
        Ok(Ok(())) => log::info!("[server] Proxy gateway stopped"),
        Ok(Err(error)) => log::warn!("[server] Proxy gateway stop task failed: {error}"),
        Err(_) => log::warn!("[server] Proxy gateway stop timed out"),
    }

    // 3. Stop plugin runtimes: scheduled tasks, reader workers and Bun host.
    let plugin_manager_for_stop = plugin_manager.clone();
    let mut plugin_stop = tokio::spawn(async move {
        plugin_manager_for_stop.stop_runtimes_for_restore().await;
    });
    match tokio::time::timeout(remaining_budget(deadline), &mut plugin_stop).await {
        Ok(Ok(())) => log::info!("[server] Plugin runtimes stopped"),
        Ok(Err(error)) => log::warn!("[server] Plugin runtime stop task failed: {error}"),
        Err(_) => {
            plugin_stop.abort();
            log::warn!("[server] Plugin runtime shutdown timed out");
        }
    }

    // 4. Remove the Control API discovery file and uploaded temp files.
    control_api::shutdown_on_exit(app);
    log::info!("[server] Control API discovery cleaned up");
    let uploads_dir = state.uploads_dir.clone();
    let cleanup_uploads = tokio::task::spawn_blocking(move || {
        if let Err(error) = fs::remove_dir_all(&uploads_dir) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    "[server] Failed to clean upload directory {}: {error}",
                    uploads_dir.display()
                );
            }
        }
    });
    match tokio::time::timeout(remaining_budget(deadline), cleanup_uploads).await {
        Ok(Ok(())) => log::info!("[server] Upload temp directory cleaned up"),
        Ok(Err(error)) => log::warn!("[server] Upload cleanup task failed: {error}"),
        Err(_) => log::warn!("[server] Upload cleanup timed out"),
    }

    // 5. Checkpoint the SQLite WAL so the database file is clean on exit.
    let db_for_checkpoint = db.clone();
    let checkpoint = tokio::task::spawn_blocking(move || {
        db_for_checkpoint.with_conn(|conn| db::health::checkpoint_truncate(conn))
    });
    match tokio::time::timeout(remaining_budget(deadline), checkpoint).await {
        Ok(Ok(Ok(()))) => log::info!("[server] SQLite WAL checkpoint complete"),
        Ok(Ok(Err(error))) => log::warn!("[server] SQLite WAL checkpoint failed: {error}"),
        Ok(Err(error)) => log::warn!("[server] SQLite checkpoint task failed: {error}"),
        Err(_) => log::warn!("[server] SQLite WAL checkpoint timed out"),
    }

    // 6. Final log line and flush buffered log output.
    log::info!("[server] Shutdown complete");
    log::logger().flush();
}
