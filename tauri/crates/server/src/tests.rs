//! Unit and Router integration tests for the headless server crate.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ai_toolbox_lib::coding::oauth_relay::OAuthCallbackRegistry;
use ai_toolbox_lib::coding::proxy_gateway::{
    paths::ProxyGatewayPaths, set_internal_peer_secret, set_server_fail_closed,
    settings as gateway_settings, ProxyGatewayState,
};
use ai_toolbox_lib::db::helpers::db_get;
use ai_toolbox_lib::db::schema::DbTable;
use ai_toolbox_lib::db::SqliteDbState;
use ai_toolbox_lib::host::{
    AppHandle, HeadlessAppHandle, RuntimeCapabilities, RuntimeMode,
};
use ai_toolbox_lib::plugins::types::{origin_from_url, PluginPageCspManifest};
use ai_toolbox_lib::plugins::{PluginManager, PluginManagerState};
use ai_toolbox_lib::startup_recovery::StartupRecovery;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::Router;
use bytes::Bytes;
use http::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, ETAG,
    HOST, IF_NONE_MATCH, LOCATION, ORIGIN, REFERRER_POLICY, SET_COOKIE,
};
use http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tower::ServiceExt;

use crate::auth::{
    AuthState, AuthTiming, ChangePasswordOutcome, LoginOutcome, RefreshOutcome, SetupOutcome,
};
use crate::config::{
    AdminSeed, ControlApiMode, ServerConfig, ENV_DATA_DIR, ENV_PLUGIN_ORIGIN, ENV_PLUGIN_PORT,
};
use crate::gateway_proxy::is_gateway_path;
use crate::state::AppState;
use crate::trusted_proxies::TrustedProxies;

const TEST_INTERNAL_PEER_SECRET: &str = "test-internal-peer-secret";

static GLOBAL_STATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct GlobalGatewayStateGuard;

impl Drop for GlobalGatewayStateGuard {
    fn drop(&mut self) {
        set_server_fail_closed(false);
        set_internal_peer_secret(String::new());
    }
}

struct OAuthRegistryGuard<'a>(#[allow(dead_code)] tokio::sync::MutexGuard<'a, ()>);

impl Drop for OAuthRegistryGuard<'_> {
    fn drop(&mut self) {
        OAuthCallbackRegistry::clear();
        OAuthCallbackRegistry::set_reserved_ports(Vec::<u16>::new());
    }
}

#[derive(Default)]
struct TestServerOptions {
    trusted_proxies_raw: String,
    panel_port: Option<u16>,
    gateway_port: Option<u16>,
    plugin_port: Option<u16>,
    plugin_origin: Option<String>,
    public_url: Option<String>,
    is_docker: bool,
    allow_no_key: bool,
    missing_ui: bool,
    auth_timing: Option<AuthTiming>,
    admin_seed: Option<AdminSeed>,
    ip_whitelist_disabled_by_env: bool,
    panel_entry_disabled_by_env: bool,
    ip_ban_disabled_by_env: bool,
}

struct TestServer {
    tempdir: tempfile::TempDir,
    data_dir: PathBuf,
    ui_dir: PathBuf,
    state: AppState,
    app: AppHandle,
    db: SqliteDbState,
    plugin_manager: PluginManagerState,
    router: Router,
    plugin_router: Option<Router>,
}

impl TestServer {
    async fn start(options: TestServerOptions) -> Self {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let data_dir = tempdir.path().join("data");
        let uploads_dir = data_dir.join("tmp").join("uploads");
        std::fs::create_dir_all(&uploads_dir).expect("create uploads dir");
        let exports_dir = data_dir.join("tmp").join("exports");
        std::fs::create_dir_all(&exports_dir).expect("create exports dir");
        let ui_dir = tempdir.path().join("ui");
        if !options.missing_ui {
            std::fs::create_dir_all(&ui_dir).expect("create ui dir");
            std::fs::write(ui_dir.join("index.html"), "<html>test index</html>")
                .expect("write index");
        }
        let db = SqliteDbState::open(data_dir.join("ai-toolbox.db")).expect("open test db");
        let capabilities = RuntimeCapabilities {
            runtime_mode: RuntimeMode::Server,
            is_docker: options.is_docker,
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
            public_url: options.public_url.clone(),
            export_staging_dir: Some(exports_dir.to_string_lossy().to_string()),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
        };
        let app: AppHandle = HeadlessAppHandle::new(data_dir.clone(), capabilities);
        let _ = app.manage(StartupRecovery::new());
        let _ = app.manage(db.clone());
        let plugin_manager = PluginManager::new(db.clone(), data_dir.clone());
        let _ = app.manage(plugin_manager.clone());
        let privacy_root = ProxyGatewayPaths::new(data_dir.clone()).privacy_models_dir();
        let _ = app.manage(ProxyGatewayState::with_model_store(
            privacy_root,
            Some(db.clone()),
        ));
        let config = ServerConfig {
            data_dir: data_dir.clone(),
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            gateway_port: options.gateway_port.unwrap_or(37123),
            panel_port: options.panel_port,
            plugin_port: options.plugin_port,
            plugin_origin: options.plugin_origin.clone(),
            ui_dir: ui_dir.clone(),
            public_url: options.public_url.clone(),
            is_docker: options.is_docker,
            admin_seed: options.admin_seed.clone().unwrap_or_default(),
            allow_no_key: options.allow_no_key,
            trusted_proxies_raw: options.trusted_proxies_raw.clone(),
            control_api_mode: ControlApiMode::ReadOnly,
            ip_whitelist_disabled_by_env: options.ip_whitelist_disabled_by_env,
            panel_entry_disabled_by_env: options.panel_entry_disabled_by_env,
            ip_ban_disabled_by_env: options.ip_ban_disabled_by_env,
        };
        let (trusted_proxies, _) = TrustedProxies::parse(&config.trusted_proxies_raw);
        let security = Arc::new(crate::security::PanelSecurityState::new(
            db.clone(),
            config.ip_whitelist_disabled_by_env,
            config.panel_entry_disabled_by_env,
            config.ip_ban_disabled_by_env,
        ));
        let auth_timing = options.auth_timing.unwrap_or_default();
        let auth = Arc::new(AuthState::with_security(
            db.clone(),
            auth_timing,
            security.clone(),
        ));
        if let Some(seed) = options.admin_seed.as_ref() {
            auth.seed_admin_from_env(seed).expect("seed admin");
        }
        crate::security::sync_gateway_whitelist(&db, Some(&plugin_manager), &security);
        let internal_peer_secret = if config.single_port() {
            Some(TEST_INTERNAL_PEER_SECRET.to_string())
        } else {
            None
        };
        let (shutdown_tx, _) = watch::channel(false);
        let state = AppState {
            config: Arc::new(config),
            trusted_proxies: Arc::new(trusted_proxies),
            app: app.clone(),
            db: db.clone(),
            auth,
            security,
            ui_dir: ui_dir.clone(),
            uploads_dir,
            shutdown_tx,
            internal_peer_secret,
            started_at: std::time::Instant::now(),
        };
        let router = crate::http::build_router(state.clone());
        let plugin_router = if state.config.plugin_port.is_some() {
            Some(crate::http::build_plugin_router(state.clone()))
        } else {
            None
        };
        plugin_manager.page_server().set_headless_origin_config(
            state.config.plugin_port,
            state.config.plugin_origin.clone(),
            state.config.public_url.as_deref().and_then(origin_from_url),
        );
        Self {
            tempdir,
            data_dir,
            ui_dir,
            state,
            app,
            db,
            plugin_manager,
            router,
            plugin_router,
        }
    }

    fn stop_gateway(&self) {
        if let Some(gateway_state) = self.app.try_state::<ProxyGatewayState>() {
            if let Ok(mut manager) = gateway_state.manager.lock() {
                let _ = manager.stop();
            }
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop_gateway();
    }
}

#[derive(Debug, Clone)]
struct PanelSession {
    cookie: String,
    set_cookie: String,
    access_token: String,
    refresh_token: String,
}

fn parse_panel_session(headers: &HeaderMap) -> PanelSession {
    let raw = headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("ai-toolbox-panel="))
        .expect("panel session Set-Cookie header")
        .to_string();
    let cookie = raw
        .split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_string();
    let value = cookie
        .strip_prefix("ai-toolbox-panel=")
        .expect("panel cookie name");
    let (access, refresh) = value.split_once('.').expect("dual token cookie");
    let access_token = access.to_string();
    let refresh_token = refresh.to_string();
    PanelSession {
        cookie,
        set_cookie: raw,
        access_token,
        refresh_token,
    }
}

fn clear_cookie_header(headers: &HeaderMap) -> String {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with("ai-toolbox-panel="))
        .expect("clear cookie Set-Cookie header")
        .to_string()
}

fn request_builder(method: Method, uri: &str) -> http::request::Builder {
    Request::builder().method(method).uri(uri)
}

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Bytes) {
    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("router should respond");
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("response body");
    (status, headers, body)
}

fn body_json(body: &Bytes) -> Value {
    serde_json::from_slice(body).expect("JSON response body")
}

fn json_request(
    method: Method,
    uri: &str,
    payload: Option<&Value>,
    cookie: Option<&str>,
) -> Request<Body> {
    let body = payload
        .map(|value| serde_json::to_vec(value).expect("serialize JSON"))
        .unwrap_or_default();
    let mut builder = request_builder(method, uri).header(CONTENT_LENGTH, body.len().to_string());
    if payload.is_some() {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    builder.body(Body::from(body)).expect("request")
}

fn raw_json_request(uri: &str, raw_body: &str, cookie: Option<&str>) -> Request<Body> {
    let mut builder = request_builder(Method::POST, uri)
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, raw_body.len().to_string());
    if let Some(cookie) = cookie {
        builder = builder.header(COOKIE, cookie);
    }
    builder
        .body(Body::from(raw_body.to_string()))
        .expect("request")
}

fn with_peer(mut request: Request<Body>, peer: &str) -> Request<Body> {
    let address: SocketAddr = peer.parse().expect("socket address");
    request.extensions_mut().insert(ConnectInfo(address));
    request
}

fn gateway_messages_request(auth_header: Option<&str>, body: &str) -> Request<Body> {
    let mut builder = request_builder(Method::POST, "/anthropic/v1/messages")
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, body.len().to_string());
    if let Some(value) = auth_header {
        builder = builder.header("Authorization", value);
    }
    builder
        .body(Body::from(body.to_string()))
        .expect("gateway request")
}

async fn setup_panel(server: &TestServer) -> PanelSession {
    let request = json_request(
        Method::POST,
        "/api/panel/setup",
        Some(&json!({"username": "admin", "password": "Passw0rd!"})),
        None,
    );
    let (status, headers, body) = send(&server.router, request).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "setup failed: {}",
        String::from_utf8_lossy(&body)
    );
    let payload = body_json(&body);
    assert_eq!(payload["ok"], json!(true));
    assert_eq!(payload["username"], "admin");
    let session = parse_panel_session(&headers);
    assert_eq!(payload["token"], json!(session.access_token));
    session
}

// ---------------------------------------------------------------------------
// Config and trusted proxy unit tests
// ---------------------------------------------------------------------------

#[test]
fn config_parses_defaults_and_env_overrides() {
    let resolved = PathBuf::from("/var/lib/ai-toolbox");
    let defaults = ServerConfig::from_lookup(|_| None, resolved.clone()).expect("defaults");
    assert_eq!(defaults.data_dir, resolved);
    assert_eq!(defaults.host, IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    assert_eq!(defaults.gateway_port, 37123);
    assert_eq!(defaults.panel_port, None);
    assert!(defaults.single_port());
    assert_eq!(defaults.effective_panel_port(), 37123);
    assert_eq!(defaults.ui_dir.file_name(), Some(std::ffi::OsStr::new("ui")));
    assert_eq!(defaults.public_url, None);
    assert_eq!(defaults.allow_no_key, false);
    assert_eq!(defaults.ip_whitelist_disabled_by_env, false);
    assert_eq!(defaults.panel_entry_disabled_by_env, false);
    assert_eq!(defaults.ip_ban_disabled_by_env, false);
    assert_eq!(defaults.control_api_mode, ControlApiMode::ReadOnly);
    assert_eq!(
        defaults.control_api_mode.approval_mode(),
        ai_toolbox_lib::control_api::settings::ControlApiApprovalMode::ReadOnly
    );
    assert_eq!(
        defaults.is_docker,
        Path::new("/.dockerenv").exists()
    );
    assert!(defaults.admin_seed.username.is_none());

    let values = HashMap::from([
        (ENV_DATA_DIR, "custom-data"),
        ("AI_TOOLBOX_HOST", "localhost"),
        ("AI_TOOLBOX_GATEWAY_PORT", "40000"),
        ("AI_TOOLBOX_PANEL_PORT", "40001"),
        (ENV_PLUGIN_PORT, "40002"),
        (ENV_PLUGIN_ORIGIN, "https://plugin.example.com"),
        ("AI_TOOLBOX_UI_DIR", "custom-ui"),
        ("AI_TOOLBOX_PUBLIC_URL", " https://toolbox.example.com "),
        ("AI_TOOLBOX_IS_DOCKER", "1"),
        ("AI_TOOLBOX_ADMIN_USER", "admin"),
        ("AI_TOOLBOX_ADMIN_PASSWORD", "secret"),
        ("AI_TOOLBOX_ADMIN_PASSWORD_HASH", "$2b$hash"),
        ("AI_TOOLBOX_ALLOW_NO_KEY", "true"),
        ("AI_TOOLBOX_TRUSTED_PROXIES", "10.0.0.1, 192.168.0.0/16"),
        ("AI_TOOLBOX_CONTROL_API_MODE", "web_approve"),
        ("AI_TOOLBOX_IP_WHITELIST_DISABLE", "1"),
        ("AI_TOOLBOX_PANEL_ENTRY_DISABLE", "on"),
        ("AI_TOOLBOX_IP_BAN_DISABLE", "yes"),
    ]);
    let custom = ServerConfig::from_lookup(
        |key| values.get(key).map(|value| (*value).to_string()),
        resolved,
    )
    .expect("custom config");
    assert!(custom.data_dir.is_absolute());
    assert!(custom.data_dir.ends_with("custom-data"));
    assert_eq!(custom.host, IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_eq!(custom.gateway_port, 40000);
    assert_eq!(custom.panel_port, Some(40001));
    assert_eq!(custom.plugin_port, Some(40002));
    assert_eq!(
        custom.plugin_origin.as_deref(),
        Some("https://plugin.example.com")
    );
    assert!(!custom.single_port());
    assert_eq!(custom.effective_panel_port(), 40001);
    assert!(custom.ui_dir.is_absolute());
    assert!(custom.ui_dir.ends_with("custom-ui"));
    assert_eq!(
        custom.public_url.as_deref(),
        Some("https://toolbox.example.com")
    );
    assert!(custom.is_docker);
    assert_eq!(custom.admin_seed.username.as_deref(), Some("admin"));
    assert_eq!(custom.admin_seed.password.as_deref(), Some("secret"));
    assert_eq!(custom.admin_seed.password_hash.as_deref(), Some("$2b$hash"));
    assert!(custom.allow_no_key);
    assert_eq!(custom.trusted_proxies_raw, "10.0.0.1, 192.168.0.0/16");
    assert_eq!(custom.control_api_mode, ControlApiMode::WebApprove);
    assert!(custom.ip_whitelist_disabled_by_env);
    assert!(custom.panel_entry_disabled_by_env);
    assert!(custom.ip_ban_disabled_by_env);
    assert_eq!(
        custom.control_api_mode.approval_mode(),
        ai_toolbox_lib::control_api::settings::ControlApiApprovalMode::AlwaysAsk
    );
    assert_eq!(
        ControlApiMode::AutoApprove.approval_mode(),
        ai_toolbox_lib::control_api::settings::ControlApiApprovalMode::AutoApprove
    );

    let disabled_docker = HashMap::from([("AI_TOOLBOX_IS_DOCKER", "0")]);
    let config = ServerConfig::from_lookup(
        |key| disabled_docker.get(key).map(|value| (*value).to_string()),
        PathBuf::from("/tmp/data"),
    )
    .expect("docker off");
    assert!(!config.is_docker);
}

#[test]
fn config_rejects_invalid_values() {
    let resolved = PathBuf::from("/tmp/data");

    let conflict = HashMap::from([("AI_TOOLBOX_PANEL_PORT", "37123")]);
    let error = ServerConfig::from_lookup(
        |key| conflict.get(key).map(|value| (*value).to_string()),
        resolved.clone(),
    )
    .expect_err("panel/gateway port conflict");
    assert!(error.contains("must differ"), "{error}");

    for (values, expected) in [
        (
            HashMap::from([(ENV_PLUGIN_PORT, "37123")]),
            ENV_PLUGIN_PORT,
        ),
        (
            HashMap::from([
                ("AI_TOOLBOX_PANEL_PORT", "40001"),
                (ENV_PLUGIN_PORT, "40001"),
            ]),
            ENV_PLUGIN_PORT,
        ),
        (
            HashMap::from([(ENV_PLUGIN_ORIGIN, "https://plugin.example.com/path")]),
            ENV_PLUGIN_ORIGIN,
        ),
        (
            HashMap::from([(ENV_PLUGIN_ORIGIN, "https://plugin.example.com?x=1")]),
            ENV_PLUGIN_ORIGIN,
        ),
        (
            HashMap::from([(ENV_PLUGIN_ORIGIN, "https://user@plugin.example.com")]),
            ENV_PLUGIN_ORIGIN,
        ),
        (
            HashMap::from([
                ("AI_TOOLBOX_PUBLIC_URL", "https://panel.example.com/"),
                (ENV_PLUGIN_ORIGIN, "https://panel.example.com"),
            ]),
            ENV_PLUGIN_ORIGIN,
        ),
    ] {
        let error = ServerConfig::from_lookup(
            |name| values.get(name).map(|entry| (*entry).to_string()),
            resolved.clone(),
        )
        .expect_err("plugin config conflict");
        assert!(error.contains(expected), "{values:?}: {error}");
    }

    for (key, value, expected) in [
        ("AI_TOOLBOX_HOST", "not-an-ip", "AI_TOOLBOX_HOST"),
        ("AI_TOOLBOX_GATEWAY_PORT", "0", "AI_TOOLBOX_GATEWAY_PORT"),
        ("AI_TOOLBOX_GATEWAY_PORT", "nope", "AI_TOOLBOX_GATEWAY_PORT"),
        ("AI_TOOLBOX_PANEL_PORT", "70000", "AI_TOOLBOX_PANEL_PORT"),
        ("AI_TOOLBOX_CONTROL_API_MODE", "yolo", "AI_TOOLBOX_CONTROL_API_MODE"),
    ] {
        let values = HashMap::from([(key, value)]);
        let error = ServerConfig::from_lookup(
            |name| values.get(name).map(|entry| (*entry).to_string()),
            resolved.clone(),
        )
        .expect_err("invalid config value");
        assert!(error.contains(expected), "{key}={value}: {error}");
    }
}

#[test]
fn trusted_proxies_parse_cidrs_and_resolve_client_ip_and_https() {
    let (empty, invalid) = TrustedProxies::parse("  ");
    assert!(empty.is_empty());
    assert!(invalid.is_empty());

    let (proxies, invalid) = TrustedProxies::parse(
        "10.0.0.1, 192.168.10.0/24, ::1, 2001:db8::/32, garbage, 10.0.0.0/33",
    );
    assert_eq!(invalid, vec!["garbage".to_string(), "10.0.0.0/33".to_string()]);
    assert_eq!(proxies.len(), 4);
    assert!(proxies.contains("10.0.0.1".parse().unwrap()));
    assert!(proxies.contains("192.168.10.42".parse().unwrap()));
    assert!(!proxies.contains("192.168.11.1".parse().unwrap()));
    assert!(proxies.contains("2001:db8::1234".parse().unwrap()));
    assert!(proxies.contains("::ffff:10.0.0.1".parse().unwrap()));
    assert!(proxies.contains("::1".parse().unwrap()));

    let trusted_peer: SocketAddr = "10.0.0.1:5000".parse().unwrap();
    let untrusted_peer: SocketAddr = "10.0.0.99:5000".parse().unwrap();

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("198.51.100.7, 10.0.0.1"),
    );
    assert_eq!(
        proxies.resolve_client_ip(trusted_peer, &headers),
        "198.51.100.7".parse::<IpAddr>().unwrap()
    );

    let mut untrusted_hop = HeaderMap::new();
    untrusted_hop.insert(
        "x-forwarded-for",
        HeaderValue::from_static("198.51.100.7, 10.0.0.2"),
    );
    assert_eq!(
        proxies.resolve_client_ip(trusted_peer, &untrusted_hop),
        "10.0.0.2".parse::<IpAddr>().unwrap()
    );
    assert_eq!(
        proxies.resolve_client_ip(untrusted_peer, &headers),
        "10.0.0.99".parse::<IpAddr>().unwrap()
    );

    let mut malformed = HeaderMap::new();
    malformed.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
    assert_eq!(proxies.resolve_client_ip(trusted_peer, &malformed), trusted_peer.ip());

    let mut proto_https = HeaderMap::new();
    proto_https.insert("x-forwarded-proto", HeaderValue::from_static("http, https"));
    assert!(proxies.request_is_https(None, trusted_peer, &proto_https));
    assert!(!proxies.request_is_https(None, untrusted_peer, &proto_https));
    assert!(proxies.request_is_https(
        Some("https"),
        untrusted_peer,
        &HeaderMap::new()
    ));

    let mut proto_http = HeaderMap::new();
    proto_http.insert("x-forwarded-proto", HeaderValue::from_static("https, http"));
    assert!(!proxies.request_is_https(None, trusted_peer, &proto_http));
}

// ---------------------------------------------------------------------------
// Auth unit tests
// ---------------------------------------------------------------------------

#[test]
fn auth_seeds_env_only_once_and_stores_bcrypt_hash() {
    let tempdir = tempfile::tempdir().unwrap();
    let db = SqliteDbState::open(tempdir.path().join("auth.db")).unwrap();
    let auth = AuthState::new(db.clone());
    assert!(!auth.is_initialized().unwrap());

    let seed = AdminSeed {
        username: Some("admin".to_string()),
        password: Some("supersecret".to_string()),
        password_hash: None,
    };
    assert!(auth.seed_admin_from_env(&seed).unwrap());
    assert!(auth.is_initialized().unwrap());

    let record = db
        .with_conn(|conn| db_get(conn, DbTable::Settings, "panel_admin"))
        .unwrap()
        .expect("admin record");
    assert_eq!(record["username"], "admin");
    let hash = record["passwordHash"].as_str().expect("passwordHash");
    assert!(hash.starts_with("$2"), "bcrypt hash expected: {hash}");
    assert!(bcrypt::verify("supersecret", hash).unwrap());
    assert!(!record.to_string().contains("supersecret"));

    let replacement = AdminSeed {
        username: Some("other".to_string()),
        password: Some("otherpassword".to_string()),
        password_hash: None,
    };
    assert!(!auth.seed_admin_from_env(&replacement).unwrap());
    let stored = db
        .with_conn(|conn| db_get(conn, DbTable::Settings, "panel_admin"))
        .unwrap()
        .expect("admin record");
    assert_eq!(stored["username"], "admin");

    match auth
        .login(IpAddr::V4(Ipv4Addr::LOCALHOST), "admin", "supersecret")
        .unwrap()
    {
        LoginOutcome::Issued(session) => assert_eq!(session.username, "admin"),
        other => panic!("unexpected login outcome: {other:?}"),
    }

    let db2 = SqliteDbState::in_memory_for_test().unwrap();
    let auth2 = AuthState::new(db2);
    let hash = bcrypt::hash("fromhash", 4).unwrap();
    let hash_seed = AdminSeed {
        username: Some("admin".to_string()),
        password: Some("ignored".to_string()),
        password_hash: Some(format!("admin:{hash}")),
    };
    assert!(auth2.seed_admin_from_env(&hash_seed).unwrap());
    match auth2
        .login(IpAddr::V4(Ipv4Addr::LOCALHOST), "admin", "fromhash")
        .unwrap()
    {
        LoginOutcome::Issued(_) => {}
        other => panic!("hash seed login failed: {other:?}"),
    }
    match auth2
        .login(IpAddr::V4(Ipv4Addr::LOCALHOST), "admin", "ignored")
        .unwrap()
    {
        LoginOutcome::InvalidCredentials => {}
        other => panic!("plaintext should be ignored when hash is present: {other:?}"),
    }
}

#[test]
fn auth_seed_rejects_short_password_and_invalid_hash() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let auth = AuthState::new(db);
    let short_password = AdminSeed {
        username: Some("admin".to_string()),
        password: Some("short".to_string()),
        password_hash: None,
    };
    assert!(!auth.seed_admin_from_env(&short_password).unwrap());
    assert!(!auth.is_initialized().unwrap());

    for invalid_hash in [
        "not-a-bcrypt-hash",
        "$2b$10$too-short",
        "$3a$10$01234567890123456789012345678901234567890123456789012",
    ] {
        let seed = AdminSeed {
            username: Some("admin".to_string()),
            password: Some("longenough".to_string()),
            password_hash: Some(invalid_hash.to_string()),
        };
        assert!(
            !auth.seed_admin_from_env(&seed).unwrap(),
            "invalid hash must be skipped: {invalid_hash}"
        );
        assert!(!auth.is_initialized().unwrap());
    }

    let hash = bcrypt::hash("fromhash", 4).unwrap();
    let valid_hash_seed = AdminSeed {
        username: Some("admin".to_string()),
        password: None,
        password_hash: Some(hash),
    };
    assert!(auth.seed_admin_from_env(&valid_hash_seed).unwrap());
    assert!(auth.is_initialized().unwrap());
    match auth
        .login(IpAddr::V4(Ipv4Addr::LOCALHOST), "admin", "fromhash")
        .unwrap()
    {
        LoginOutcome::Issued(_) => {}
        other => panic!("valid hash seed login failed: {other:?}"),
    }
}

#[test]
fn auth_change_password_locks_out_same_ip_and_prunes_lockouts() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let auth = AuthState::new(db);
    match auth.setup_admin("admin", "longpassword").unwrap() {
        SetupOutcome::Issued(_) => {}
        other => panic!("setup failed: {other:?}"),
    }
    let login = match auth
        .login(IpAddr::V4(Ipv4Addr::LOCALHOST), "admin", "longpassword")
        .unwrap()
    {
        LoginOutcome::Issued(session) => session,
        other => panic!("login failed: {other:?}"),
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-panel-token",
        HeaderValue::from_str(&login.access_token).unwrap(),
    );
    let session = auth.authenticate_headers(&headers).expect("authenticated");
    let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));
    let now = 1_000_000u64;
    for _ in 0..5 {
        match auth
            .change_password_at(ip, &session, "wrong-current", "newpassword", now)
            .unwrap()
        {
            ChangePasswordOutcome::InvalidCurrentPassword => {}
            other => panic!("wrong current password must fail: {other:?}"),
        }
    }
    match auth
        .change_password_at(ip, &session, "wrong-current", "newpassword", now + 1)
        .unwrap()
    {
        ChangePasswordOutcome::Locked { retry_after_secs } => {
            assert_eq!(retry_after_secs, 299);
        }
        other => panic!("change password must lock out after failures: {other:?}"),
    }
    match auth
        .login_at(ip, "admin", "longpassword", now + 1)
        .unwrap()
    {
        LoginOutcome::Locked { retry_after_secs } => assert_eq!(retry_after_secs, 299),
        other => panic!("login must share the same-IP lockout: {other:?}"),
    }

    // A successful password change resets the failure counter for that IP.
    let db2 = SqliteDbState::in_memory_for_test().unwrap();
    let auth2 = AuthState::new(db2);
    match auth2.setup_admin("admin", "longpassword").unwrap() {
        SetupOutcome::Issued(_) => {}
        other => panic!("setup failed: {other:?}"),
    }
    let login2 = match auth2
        .login(IpAddr::V4(Ipv4Addr::LOCALHOST), "admin", "longpassword")
        .unwrap()
    {
        LoginOutcome::Issued(session) => session,
        other => panic!("login failed: {other:?}"),
    };
    let mut headers2 = HeaderMap::new();
    headers2.insert(
        "x-panel-token",
        HeaderValue::from_str(&login2.access_token).unwrap(),
    );
    let session2 = auth2
        .authenticate_headers(&headers2)
        .expect("authenticated");
    match auth2
        .change_password_at(ip, &session2, "wrong-current", "newpassword", now)
        .unwrap()
    {
        ChangePasswordOutcome::InvalidCurrentPassword => {}
        other => panic!("wrong current password must fail: {other:?}"),
    }
    match auth2
        .change_password_at(ip, &session2, "longpassword", "newpassword", now + 1)
        .unwrap()
    {
        ChangePasswordOutcome::Changed => {}
        other => panic!("correct password change failed: {other:?}"),
    }
    match auth2.login_at(ip, "admin", "newpassword", now + 2).unwrap() {
        LoginOutcome::Issued(_) => {}
        other => panic!("successful change must clear the lockout: {other:?}"),
    }

    // The in-memory lockout table stays bounded and expires old entries.
    let db3 = SqliteDbState::in_memory_for_test().unwrap();
    let auth3 = AuthState::new(db3);
    for index in 0..1200u32 {
        let candidate = IpAddr::V4(Ipv4Addr::new(
            10,
            (index / 65536) as u8,
            ((index / 256) % 256) as u8,
            (index % 256) as u8,
        ));
        auth3.record_login_failure_for_test(candidate, now);
    }
    assert!(
        auth3.lockout_entry_count() <= 1024,
        "lockout map must stay bounded"
    );
    let fresh = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    auth3.record_login_failure_for_test(fresh, now + 301);
    assert_eq!(
        auth3.lockout_entry_count(),
        1,
        "expired failures should be pruned before inserting new ones"
    );
}

#[test]
fn auth_setup_validates_input_and_rejects_duplicate() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let auth = AuthState::new(db);
    match auth.setup_admin("", "longpassword").unwrap() {
        SetupOutcome::InvalidInput(_) => {}
        other => panic!("empty username must be invalid: {other:?}"),
    }
    match auth.setup_admin("admin", "short").unwrap() {
        SetupOutcome::InvalidInput(_) => {}
        other => panic!("short password must be invalid: {other:?}"),
    }
    match auth.setup_admin("admin", "longpassword").unwrap() {
        SetupOutcome::Issued(session) => assert_eq!(session.username, "admin"),
        other => panic!("valid setup failed: {other:?}"),
    }
    match auth.setup_admin("admin", "anotherpassword").unwrap() {
        SetupOutcome::AlreadyInitialized => {}
        other => panic!("duplicate setup must fail: {other:?}"),
    }
    match auth.change_password(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        &auth.authenticate_headers(&{
            let mut headers = HeaderMap::new();
            let session = match auth.login(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                "admin",
                "longpassword",
            )
            .unwrap()
            {
                LoginOutcome::Issued(session) => session,
                other => panic!("login failed: {other:?}"),
            };
            headers.insert(
                "x-panel-token",
                HeaderValue::from_str(&session.access_token).unwrap(),
            );
            headers
        })
        .expect("authenticated"),
        "wrong-current",
        "newpassword",
    )
    .unwrap()
    {
        ChangePasswordOutcome::InvalidCurrentPassword => {}
        other => panic!("wrong current password must fail: {other:?}"),
    }
}

#[test]
fn auth_refresh_rotation_grace_and_replay_revocation() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let timing = AuthTiming {
        rotation_grace_secs: 60,
        ..Default::default()
    };
    let auth = AuthState::with_timing(db, timing);
    let initial = match auth.setup_admin("admin", "Passw0rd!").unwrap() {
        SetupOutcome::Issued(session) => session,
        other => panic!("setup failed: {other:?}"),
    };
    let now = crate::auth::now_unix_secs();
    let rotated = match auth.refresh_at(&initial.refresh_token, now).unwrap() {
        RefreshOutcome::Issued(session) => session,
        other => panic!("first rotation failed: {other:?}"),
    };
    assert_ne!(rotated.refresh_token, initial.refresh_token);
    assert_ne!(rotated.access_token, initial.access_token);

    // Concurrent tab reuse inside the 60s grace window is allowed.
    let concurrent = match auth.refresh_at(&initial.refresh_token, now + 5).unwrap() {
        RefreshOutcome::Issued(session) => session,
        other => panic!("grace reuse failed: {other:?}"),
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        "x-panel-token",
        HeaderValue::from_str(&rotated.access_token).unwrap(),
    );
    assert!(auth.authenticate_headers(&headers).is_some());

    // Replaying the rotated token after the grace window revokes the chain.
    let replay = auth.refresh_at(&initial.refresh_token, now + 61).unwrap();
    assert!(matches!(replay, RefreshOutcome::Replay), "got {replay:?}");
    assert!(auth.authenticate_headers(&headers).is_none());
    headers.insert(
        "x-panel-token",
        HeaderValue::from_str(&concurrent.access_token).unwrap(),
    );
    assert!(auth.authenticate_headers(&headers).is_none());
    assert!(matches!(
        auth.refresh_at(&rotated.refresh_token, now + 62).unwrap(),
        RefreshOutcome::Invalid
    ));
    assert!(matches!(
        auth.refresh_at(&concurrent.refresh_token, now + 62).unwrap(),
        RefreshOutcome::Invalid
    ));
}

#[test]
fn auth_logout_with_access_token_revokes_refresh_chain() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let auth = AuthState::new(db);
    let session = match auth.setup_admin("admin", "Passw0rd!").unwrap() {
        SetupOutcome::Issued(session) => session,
        other => panic!("setup failed: {other:?}"),
    };
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-panel-token",
        HeaderValue::from_str(&session.access_token).unwrap(),
    );
    auth.logout(&headers).unwrap();
    assert!(auth.authenticate_headers(&headers).is_none());
    assert!(matches!(
        auth.refresh(&session.refresh_token).unwrap(),
        RefreshOutcome::Invalid
    ));
}

#[test]
fn auth_lockout_locks_for_duration_and_resets_after_expiry() {
    let db = SqliteDbState::in_memory_for_test().unwrap();
    let timing = AuthTiming {
        lockout_duration_secs: 2,
        ..Default::default()
    };
    let auth = AuthState::with_timing(db, timing);
    auth.setup_admin("admin", "Passw0rd!").unwrap();
    let ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 5));
    let now = crate::auth::now_unix_secs();
    for _ in 0..5 {
        match auth.login_at(ip, "admin", "wrong", now).unwrap() {
            LoginOutcome::InvalidCredentials => {}
            other => panic!("unexpected failure outcome: {other:?}"),
        }
    }
    match auth.login_at(ip, "admin", "Passw0rd!", now + 1).unwrap() {
        LoginOutcome::Locked { retry_after_secs } => assert_eq!(retry_after_secs, 1),
        other => panic!("expected lockout, got {other:?}"),
    }
    match auth.login_at(ip, "admin", "Passw0rd!", now + 3).unwrap() {
        LoginOutcome::Issued(_) => {}
        other => panic!("expected unlock after expiry, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Router integration tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn router_panel_lifecycle_rpc_and_cookies() {
    let server = TestServer::start(TestServerOptions {
        public_url: Some("https://toolbox.example.com".to_string()),
        is_docker: true,
        ..Default::default()
    })
    .await;

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let health = body_json(&body);
    assert_eq!(health["ok"], json!(true));
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health["mode"], "server");
    assert_eq!(health["gatewayRunning"], json!(false));

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let status_payload = body_json(&body);
    assert_eq!(status_payload["ok"], json!(true));
    assert_eq!(status_payload["runtimeMode"], "server");
    assert_eq!(status_payload["initialized"], json!(false));
    assert_eq!(status_payload["authenticated"], json!(false));
    let capabilities = &status_payload["capabilities"];
    assert_eq!(capabilities["runtimeMode"], "server");
    assert_eq!(capabilities["isDocker"], json!(true));
    assert_eq!(capabilities["publicUrl"], "https://toolbox.example.com");
    assert_eq!(capabilities["supportsTray"], json!(false));
    assert_eq!(capabilities["defaultHideLocalCliTabs"], json!(true));
    assert_eq!(capabilities["appVersion"], env!("CARGO_PKG_VERSION"));

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/setup",
            Some(&json!({"username": "admin", "password": "short"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "invalid_input");

    let session = setup_panel(&server).await;
    assert!(session.set_cookie.contains("HttpOnly"));
    assert!(session.set_cookie.contains("SameSite=Lax"));
    assert!(session.set_cookie.contains("Path=/"));
    assert!(session.set_cookie.contains("Max-Age=2592000"));
    assert!(!session.set_cookie.contains("Secure"));
    assert_ne!(session.access_token, session.refresh_token);
    assert!(!session.access_token.is_empty());
    assert!(!session.refresh_token.is_empty());

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/setup",
            Some(&json!({"username": "admin", "password": "Passw0rd!"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body_json(&body)["code"], "already_initialized");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "wrong-password"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "invalid_credentials");

    // Direct https absolute-form request marks the cookie Secure.
    let (status, headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "https://toolbox.example.com/api/panel/login",
            Some(&json!({"username": "admin", "password": "Passw0rd!"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let https_session = parse_panel_session(&headers);
    assert!(https_session.set_cookie.contains("; Secure"));

    // An untrusted direct peer cannot force Secure via X-Forwarded-Proto.
    let mut untrusted_login = json_request(
        Method::POST,
        "/api/panel/login",
        Some(&json!({"username": "admin", "password": "Passw0rd!"})),
        None,
    );
    untrusted_login
        .headers_mut()
        .insert("x-forwarded-proto", HeaderValue::from_static("https"));
    let (status, headers, _body) = send(
        &server.router,
        with_peer(untrusted_login, "10.0.0.9:5000"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!parse_panel_session(&headers).set_cookie.contains("; Secure"));

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/status")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let status_payload = body_json(&body);
    assert_eq!(status_payload["initialized"], json!(true));
    assert_eq!(status_payload["authenticated"], json!(true));
    assert_eq!(status_payload["username"], "admin");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/status")
            .header("x-panel-token", &session.access_token)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["authenticated"], json!(true));

    // Protected endpoints reject unauthenticated requests.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/get_runtime_capabilities",
            Some(&json!({})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "unauthorized");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/get_runtime_capabilities",
            Some(&json!({})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rpc = body_json(&body);
    assert_eq!(rpc["ok"], json!(true));
    assert_eq!(rpc["data"]["runtimeMode"], "server");
    assert_eq!(rpc["data"]["isDocker"], json!(true));
    assert_eq!(rpc["data"]["publicUrl"], "https://toolbox.example.com");
    assert_eq!(rpc["data"]["supportsTray"], json!(false));
    assert_eq!(rpc["data"]["defaultHideLocalCliTabs"], json!(true));

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/get_runtime_capabilities",
            Some(&json!({})),
            None,
        )
        .into_request_with_header("x-panel-token", &session.access_token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["ok"], json!(true));

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/definitely_not_a_command",
            Some(&json!({})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rpc = body_json(&body);
    assert_eq!(rpc["ok"], json!(false));
    assert_eq!(rpc["code"], "unknown_command");
    assert!(rpc["error"].as_str().is_some_and(|text| !text.is_empty()));

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/open_folder",
            Some(&json!({"path": "/tmp"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rpc = body_json(&body);
    assert_eq!(rpc["ok"], json!(false));
    assert_eq!(rpc["code"], "unsupported_in_headless");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/change-password",
            Some(&json!({"currentPassword": "wrong", "newPassword": "NewPassw0rd!"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "invalid_current_password");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/change-password",
            Some(&json!({"currentPassword": "Passw0rd!", "newPassword": "short"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "invalid_input");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/change-password",
            Some(&json!({"currentPassword": "Passw0rd!", "newPassword": "NewPassw0rd!"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["changed"], json!(true));

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "Passw0rd!"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "NewPassw0rd!"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let latest = parse_panel_session(&headers);
    assert_ne!(latest.refresh_token, session.refresh_token);

    let (status, headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/logout",
            Some(&json!({})),
            Some(&latest.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["ok"], json!(true));
    let clear_cookie = clear_cookie_header(&headers);
    assert!(clear_cookie.contains("Max-Age=0"));
    assert!(clear_cookie.contains("HttpOnly"));

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/get_runtime_capabilities",
            Some(&json!({})),
            Some(&latest.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/refresh",
            Some(&json!({})),
            Some(&latest.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "invalid_refresh");
    assert!(clear_cookie_header(&headers).contains("Max-Age=0"));
}

trait RequestExt {
    fn into_request_with_header(self, name: &str, value: &str) -> Request<Body>;
}

impl RequestExt for Request<Body> {
    fn into_request_with_header(self, name: &str, value: &str) -> Request<Body> {
        let (mut parts, body) = self.into_parts();
        let header_name = http::header::HeaderName::from_bytes(name.as_bytes()).unwrap();
        parts.headers.insert(
            header_name,
            HeaderValue::from_str(value).expect("header value"),
        );
        Request::from_parts(parts, body)
    }
}

#[tokio::test]
async fn router_login_lockout_uses_real_client_ip_via_trusted_proxy() {
    let server = TestServer::start(TestServerOptions {
        trusted_proxies_raw: "10.0.0.1/32".to_string(),
        ..Default::default()
    })
    .await;
    setup_panel(&server).await;

    for _ in 0..5 {
        let mut request = json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "wrong-password"})),
            None,
        );
        request
            .headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.50"));
        let (status, _headers, body) =
            send(&server.router, with_peer(request, "10.0.0.1:4000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(&body)["code"], "invalid_credentials");
    }

    let mut locked_request = json_request(
        Method::POST,
        "/api/panel/login",
        Some(&json!({"username": "admin", "password": "Passw0rd!"})),
        None,
    );
    locked_request
        .headers_mut()
        .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.50"));
    let (status, headers, body) =
        send(&server.router, with_peer(locked_request, "10.0.0.1:4000")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let payload = body_json(&body);
    assert_eq!(payload["ok"], json!(false));
    assert_eq!(payload["code"], "too_many_attempts");
    assert!(payload["error"].as_str().is_some_and(|text| !text.is_empty()));
    let retry_after = payload["retryAfterSecs"].as_u64().expect("retryAfterSecs");
    assert!((1..=300).contains(&retry_after), "{retry_after}");
    assert_eq!(payload["retryAfterSeconds"].as_u64(), Some(retry_after));
    assert_eq!(
        headers
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok()),
        Some(retry_after)
    );

    // A different forwarded client IP through the same trusted proxy is not locked.
    let mut other_client = json_request(
        Method::POST,
        "/api/panel/login",
        Some(&json!({"username": "admin", "password": "Passw0rd!"})),
        None,
    );
    other_client
        .headers_mut()
        .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.51"));
    other_client
        .headers_mut()
        .insert("x-forwarded-proto", HeaderValue::from_static("https"));
    let (status, headers, _body) =
        send(&server.router, with_peer(other_client, "10.0.0.1:4000")).await;
    assert_eq!(status, StatusCode::OK);
    let session = parse_panel_session(&headers);
    assert!(session.set_cookie.contains("; Secure"));
}

#[tokio::test]
async fn router_lockout_ignores_forwarded_headers_from_untrusted_peer() {
    let server = TestServer::start(TestServerOptions::default()).await;
    setup_panel(&server).await;

    for attempt in 0..5 {
        let forwarded = format!("203.0.113.{}", 60 + attempt);
        let mut request = json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "wrong-password"})),
            None,
        );
        request
            .headers_mut()
            .insert("x-forwarded-for", HeaderValue::from_str(&forwarded).unwrap());
        let (status, _headers, _body) =
            send(&server.router, with_peer(request, "10.0.0.2:5000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    let mut locked_request = json_request(
        Method::POST,
        "/api/panel/login",
        Some(&json!({"username": "admin", "password": "Passw0rd!"})),
        None,
    );
    locked_request
        .headers_mut()
        .insert("x-forwarded-for", HeaderValue::from_static("203.0.113.99"));
    let (status, _headers, body) =
        send(&server.router, with_peer(locked_request, "10.0.0.2:5000")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body_json(&body)["code"], "too_many_attempts");
}

#[tokio::test]
async fn router_refresh_rotation_and_replay_revokes_chain() {
    let server = TestServer::start(TestServerOptions {
        auth_timing: Some(AuthTiming {
            rotation_grace_secs: 0,
            ..Default::default()
        }),
        ..Default::default()
    })
    .await;
    let session = setup_panel(&server).await;

    // Malformed JSON does not clear a valid session.
    let (status, headers, body) = send(
        &server.router,
        raw_json_request("/api/panel/refresh", "{broken", Some(&session.cookie)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "invalid_json");
    assert!(headers.get(SET_COOKIE).is_none());

    // Missing and invalid refresh tokens return 401 and clear the cookie.
    let (status, headers, body) = send(
        &server.router,
        json_request(Method::POST, "/api/panel/refresh", Some(&json!({})), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "invalid_refresh");
    assert!(clear_cookie_header(&headers).contains("Max-Age=0"));

    let (status, headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/refresh",
            Some(&json!({})),
            Some("ai-toolbox-panel=bogus.bogus-refresh"),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "invalid_refresh");
    assert!(clear_cookie_header(&headers).contains("Max-Age=0"));

    // Rotate the refresh token via the dual-segment cookie.
    let (status, headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/refresh",
            Some(&json!({})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rotated_payload = body_json(&body);
    assert_eq!(rotated_payload["ok"], json!(true));
    let rotated = parse_panel_session(&headers);
    assert_ne!(rotated.access_token, session.access_token);
    assert_ne!(rotated.refresh_token, session.refresh_token);
    assert_eq!(rotated_payload["token"], json!(rotated.access_token));
    assert!(rotated.set_cookie.contains("Max-Age=2592000"));

    // Header-only refresh also works (x-panel-refresh).
    let mut header_refresh = json_request(
        Method::POST,
        "/api/panel/refresh",
        Some(&json!({})),
        None,
    );
    header_refresh.headers_mut().insert(
        "x-panel-refresh",
        HeaderValue::from_str(&rotated.refresh_token).unwrap(),
    );
    let (status, headers, _body) = send(&server.router, header_refresh).await;
    assert_eq!(status, StatusCode::OK);
    let rotated_again = parse_panel_session(&headers);

    // Replaying the original refresh token outside grace revokes the chain.
    let (status, headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/refresh",
            Some(&json!({})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "refresh_replayed");
    assert!(clear_cookie_header(&headers).contains("Max-Age=0"));

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/refresh",
            Some(&json!({})),
            Some(&rotated_again.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["code"], "invalid_refresh");

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/_rpc/invoke/get_runtime_capabilities",
            Some(&json!({})),
            Some(&rotated_again.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn router_sse_events_push_and_shutdown() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/_rpc/events")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let request = request_builder(Method::GET, "/_rpc/events")
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap();
    let response = server
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("SSE response");
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-cache, no-transform")
    );
    assert_eq!(
        headers
            .get("x-accel-buffering")
            .and_then(|value| value.to_str().ok()),
        Some("no")
    );
    assert_eq!(
        headers
            .get(http::header::CONNECTION)
            .and_then(|value| value.to_str().ok()),
        Some("keep-alive")
    );

    let mut body = response.into_body();
    let mut collected = String::new();
    read_body_until(&mut body, &mut collected, ": connected").await;

    server
        .state
        .app
        .emit("panel-test-event", json!({"hello": "world"}))
        .expect("emit event");
    read_body_until(
        &mut body,
        &mut collected,
        "event: panel-test-event\ndata: {\"hello\":\"world\"}\n\n",
    )
    .await;

    server.state.shutdown_tx.send(true).expect("signal shutdown");
    let ended = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match body.frame().await {
                None => break true,
                Some(Ok(_)) => continue,
                Some(Err(_)) => break true,
            }
        }
    })
    .await
    .expect("SSE stream should close on shutdown");
    assert!(ended);
}

async fn read_body_until(body: &mut Body, collected: &mut String, needle: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !collected.contains(needle) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for {needle:?}; collected: {collected:?}"
        );
        let frame = tokio::time::timeout(remaining, body.frame())
            .await
            .unwrap_or_else(|_| panic!("timeout waiting for {needle:?}; collected: {collected:?}"))
            .expect("body ended before needle")
            .expect("body frame error");
        if let Ok(data) = frame.into_data() {
            collected.push_str(&String::from_utf8_lossy(&data));
        }
    }
}

#[tokio::test]
async fn router_upload_download_asset_and_path_traversal_blocked() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    // Unauthenticated upload/download are rejected.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/_rpc/download?path=x")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let boundary = "----ai-toolbox-test-boundary";
    let payload = "hello upload";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"../../nested/pwn.txt\"\r\nContent-Type: text/plain\r\n\r\n{payload}\r\n--{boundary}--\r\n"
    );
    let request = request_builder(Method::POST, "/_rpc/upload")
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header(COOKIE, &session.cookie)
        .header(CONTENT_LENGTH, multipart.len().to_string())
        .body(Body::from(multipart))
        .unwrap();
    let (status, _headers, body) = send(&server.router, request).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "upload failed: {}",
        String::from_utf8_lossy(&body)
    );
    let upload = body_json(&body);
    assert_eq!(upload["ok"], json!(true));
    assert_eq!(upload["name"], "pwn.txt");
    assert_eq!(upload["size"], json!(payload.len()));
    let uploaded_path = upload["path"].as_str().expect("upload path").to_string();
    assert!(Path::new(&uploaded_path).starts_with(server.data_dir.join("tmp").join("uploads")));
    assert_eq!(std::fs::read_to_string(&uploaded_path).unwrap(), payload);

    // Upload without a `file` field is rejected.
    let missing_file = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"other\"\r\n\r\nvalue\r\n--{boundary}--\r\n"
    );
    let request = request_builder(Method::POST, "/_rpc/upload")
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header(COOKIE, &session.cookie)
        .body(Body::from(missing_file))
        .unwrap();
    let (status, _headers, body) = send(&server.router, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "missing_file");

    let encoded_upload = encode_query_value(&uploaded_path);
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, &format!("/_rpc/download?path={encoded_upload}"))
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), payload.as_bytes());
    let disposition = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .expect("download Content-Disposition");
    assert!(disposition.starts_with("attachment; filename=\""), "{disposition}");
    assert!(disposition.contains("-pwn.txt\""), "{disposition}");
    assert!(disposition.contains("filename*=UTF-8''"), "{disposition}");
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/octet-stream")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, &format!("/_rpc/asset?path={encoded_upload}"))
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), payload.as_bytes());
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert!(headers.get(CONTENT_DISPOSITION).is_none());

    let png_path = server.data_dir.join("image").join("pic.png");
    std::fs::create_dir_all(png_path.parent().unwrap()).unwrap();
    std::fs::write(&png_path, [0x89_u8, b'P', b'N', b'G']).unwrap();
    let (status, headers, body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_rpc/asset?path={}", encode_query_value(&png_path.to_string_lossy())),
        )
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), &[0x89_u8, b'P', b'N', b'G']);
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("image/png")
    );

    // Path traversal and outside-absolute paths are rejected.
    let outside_file = server.tempdir.path().join("secret.txt");
    std::fs::write(&outside_file, "top secret").unwrap();
    for path in [
        "../secret.txt".to_string(),
        "sub/../../secret.txt".to_string(),
        outside_file.to_string_lossy().to_string(),
    ] {
        let encoded = encode_query_value(&path);
        let (status, _headers, body) = send(
            &server.router,
            request_builder(Method::GET, &format!("/_rpc/download?path={encoded}"))
                .header(COOKIE, &session.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "path={path}");
        assert_eq!(body_json(&body)["code"], "forbidden");
    }

    let directory_path = server.data_dir.join("image");
    let (status, _headers, body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_rpc/download?path={}", encode_query_value(&directory_path.to_string_lossy())),
        )
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["code"], "not_found");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/_rpc/download?path=missing-file.bin")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["code"], "not_found");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/_rpc/download")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "missing_path");
}

fn encode_query_value(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

#[tokio::test]
async fn router_download_and_asset_enforce_whitelist_and_sandbox_csp() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    let keys_dir = server.data_dir.join("plugins").join("keys");
    std::fs::create_dir_all(&keys_dir).unwrap();
    let master_key = keys_dir.join("master.key");
    std::fs::write(&master_key, [7u8; 32]).unwrap();
    let database_file = server.data_dir.join("ai-toolbox.db");
    assert!(database_file.is_file());

    for secret_path in [&master_key, &database_file] {
        for endpoint in ["download", "asset"] {
            let encoded = encode_query_value(&secret_path.to_string_lossy());
            let (status, _headers, body) = send(
                &server.router,
                request_builder(Method::GET, &format!("/_rpc/{endpoint}?path={encoded}"))
                    .header(COOKIE, &session.cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{endpoint} must reject {}",
                secret_path.display()
            );
            assert_eq!(body_json(&body)["code"], "forbidden");
        }
    }
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/_rpc/download?path=plugins/keys/master.key")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["code"], "forbidden");

    let export_file = server.data_dir.join("tmp").join("exports").join("foo.json");
    std::fs::write(&export_file, br#"{"ok":true}"#).unwrap();
    let encoded_export = encode_query_value(&export_file.to_string_lossy());
    let (status, headers, body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_rpc/download?path={encoded_export}"),
        )
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), br#"{"ok":true}"#);
    assert!(headers.get("content-security-policy").is_none());

    for (name, content) in [
        ("page.html", "<script>alert(1)</script>"),
        ("icon.svg", "<svg></svg>"),
    ] {
        let asset_path = server.data_dir.join("tmp").join("exports").join(name);
        std::fs::write(&asset_path, content).unwrap();
        let encoded = encode_query_value(&asset_path.to_string_lossy());
        let (status, headers, _body) = send(
            &server.router,
            request_builder(Method::GET, &format!("/_rpc/asset?path={encoded}"))
                .header(COOKIE, &session.cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!(
            headers
                .get("content-security-policy")
                .and_then(|value| value.to_str().ok()),
            Some("sandbox"),
            "{name}"
        );
    }

    let home_dir = server.data_dir.join("home");
    std::fs::create_dir_all(&home_dir).unwrap();
    let skill_group_file = home_dir.join("skill-group-demo.json");
    std::fs::write(&skill_group_file, "{}").unwrap();
    let encoded_skill_group = encode_query_value(&skill_group_file.to_string_lossy());
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_rpc/asset?path={encoded_skill_group}"),
        )
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "skill-group export file should be allowed");

    let other_home_file = home_dir.join("other.json");
    std::fs::write(&other_home_file, "{}").unwrap();
    let encoded_other = encode_query_value(&other_home_file.to_string_lossy());
    let (status, _headers, body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_rpc/asset?path={encoded_other}"),
        )
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["code"], "forbidden");
}

#[tokio::test]
async fn router_oauth_complete_url_replays_pending_flow_and_rejects_reserved_port() {
    let _guard = OAuthRegistryGuard(GLOBAL_STATE_LOCK.lock().await);
    OAuthCallbackRegistry::clear();
    OAuthCallbackRegistry::set_reserved_ports(Vec::<u16>::new());

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let callback_server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buffer = [0u8; 4096];
        let read = stream.read(&mut buffer).await.unwrap();
        let request = String::from_utf8_lossy(&buffer[..read]).to_string();
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nsigned-in",
            )
            .await
            .unwrap();
        request
    });
    OAuthCallbackRegistry::register("state-http", "codex", port, "/auth/callback");

    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;
    let callback_url = format!("http://127.0.0.1:{port}/auth/callback?code=abc&state=state-http");

    // Unauthenticated completion is rejected.
    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/oauth/complete-url",
            Some(&json!({"callbackUrl": callback_url})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/oauth/complete-url",
            Some(&json!({"callbackUrl": callback_url})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "oauth callback failed: {}",
        String::from_utf8_lossy(&body)
    );
    let payload = body_json(&body);
    assert_eq!(payload["ok"], json!(true));
    assert!(payload["message"].as_str().is_some_and(|text| !text.is_empty()));
    let received = tokio::time::timeout(Duration::from_secs(3), callback_server)
        .await
        .expect("callback server timed out")
        .unwrap();
    assert!(
        received.starts_with("GET /auth/callback?code=abc&state=state-http HTTP/1.1"),
        "{received}"
    );

    // Reserved gateway/panel ports are refused.
    OAuthCallbackRegistry::reserve_port(port);
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/oauth/complete-url",
            Some(&json!({"callbackUrl": callback_url})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "oauth_callback_failed");

    // Non-loopback hosts are refused.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/oauth/complete-url",
            Some(&json!({"callbackUrl": "http://evil.example:1455/auth/callback?code=a"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "oauth_callback_failed");
}

#[tokio::test]
async fn router_plugin_pages_require_auth_and_preserve_headers() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let path = "/_plugin/0123456789abcdef0123456789abcdef/index.html";

    // Plugin pages are not behind the panel cookie: their sandboxed iframe
    // has an opaque origin and sends none. The 128-bit page token in the path
    // is the credential, and an unknown token is a 404 with the page
    // security headers preserved (HEAD included).
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, path).body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.as_ref(), b"Not Found");
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()),
        Some("9")
    );

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::HEAD, path)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.is_empty());
    assert_eq!(
        headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()),
        Some("9")
    );
    assert_eq!(
        headers
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );

    // A registered page token serves the page without any panel cookie and
    // carries Referrer-Policy: no-referrer so the token never leaks as a
    // Referer.
    let page_dir = server.tempdir.path().join("plugin-page");
    std::fs::create_dir_all(&page_dir).unwrap();
    let entry = page_dir.join("index.html");
    std::fs::write(&entry, "<h1>plugin page</h1>").unwrap();
    let token = server
        .plugin_manager
        .page_server()
        .register_page("plugin-a", "default", &entry, None)
        .unwrap();
    let valid_path = format!("/_plugin/{token}/index.html");
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, &valid_path)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&body).contains("plugin page"));
    assert_eq!(
        headers
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
}

#[tokio::test]
async fn router_plugin_page_csp_uses_explicit_external_origin() {
    let server = TestServer::start(TestServerOptions {
        public_url: Some("https://toolbox.example.com/".to_string()),
        ..Default::default()
    })
    .await;
    let session = setup_panel(&server).await;
    let page_dir = server.tempdir.path().join("plugin-page");
    std::fs::create_dir_all(&page_dir).unwrap();
    let entry = page_dir.join("index.html");
    std::fs::write(&entry, "<h1>plugin page</h1>").unwrap();
    let token = server
        .plugin_manager
        .page_server()
        .register_page("plugin-a", "default", &entry, Some(4555))
        .unwrap();
    let path = format!("/_plugin/{token}/index.html");
    let (status, headers, _body) = send(
        &server.router,
        request_builder(Method::GET, &path)
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("page CSP header");
    assert!(
        csp.contains(&format!("https://toolbox.example.com/_plugin/{token}/")),
        "{csp}"
    );
    assert!(!csp.contains("127.0.0.1/_plugin/"), "{csp}");

    // Without AI_TOOLBOX_PUBLIC_URL the request Host and trusted proxy
    // proto determine the explicit origin.
    let server2 = TestServer::start(TestServerOptions {
        trusted_proxies_raw: "127.0.0.1".to_string(),
        ..Default::default()
    })
    .await;
    let session2 = setup_panel(&server2).await;
    let token2 = server2
        .plugin_manager
        .page_server()
        .register_page("plugin-a", "default", &entry, None)
        .unwrap();
    let path2 = format!("/_plugin/{token2}/index.html");
    let (status, headers, _body) = send(
        &server2.router,
        request_builder(Method::GET, &path2)
            .header(COOKIE, &session2.cookie)
            .header(http::header::HOST, "panel.example.com:8443")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("page CSP header");
    assert!(
        csp.contains(&format!("http://panel.example.com:8443/_plugin/{token2}/")),
        "{csp}"
    );

    let (status, headers, _body) = send(
        &server2.router,
        request_builder(Method::GET, &path2)
            .header(COOKIE, &session2.cookie)
            .header(http::header::HOST, "toolbox.example.com")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("page CSP header");
    assert!(
        csp.contains(&format!("https://toolbox.example.com/_plugin/{token2}/")),
        "{csp}"
    );
}

#[tokio::test]
async fn static_files_spa_cache_headers_and_security() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let assets_dir = server.ui_dir.join("assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    std::fs::write(server.ui_dir.join("index.html"), "<html>index</html>").unwrap();
    std::fs::write(assets_dir.join("app.js"), "console.log('app');").unwrap();
    std::fs::write(assets_dir.join("style.css"), "body{}").unwrap();

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), b"<html>index</html>");
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store, no-cache, must-revalidate")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/assets/app.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), b"console.log('app');");
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("public, max-age=31536000, immutable")
    );
    let etag = headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .expect("asset ETag")
        .to_string();

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/assets/app.js")
            .header(IF_NONE_MATCH, &etag)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    assert_eq!(
        headers
            .get(ETAG)
            .and_then(|value| value.to_str().ok()),
        Some(etag.as_str())
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("public, max-age=31536000, immutable")
    );

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::HEAD, "/web/assets/app.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());
    assert_eq!(
        headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok()),
        Some("19")
    );

    // Unknown paths under /web fall back to index.html for SPA routing.
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/settings/gateway")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), b"<html>index</html>");
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store, no-cache, must-revalidate")
    );

    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/assets/missing.js")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/%2e%2e/Cargo.toml")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/unknown-endpoint")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["code"], "not_found");

    let missing_ui = TestServer::start(TestServerOptions {
        missing_ui: true,
        ..Default::default()
    })
    .await;
    let (status, _headers, _body) = send(
        &missing_ui.router,
        request_builder(Method::GET, "/web/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _headers, body) = send(
        &missing_ui.router,
        request_builder(Method::GET, "/api/panel/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["initialized"], json!(false));
}

#[test]
fn gateway_path_classifier_matches_expected_prefixes() {
    for path in [
        "/v1",
        "/v1/models",
        "/plugin",
        "/plugin/demo/v1/models",
        "/anthropic",
        "/anthropic/v1/messages",
        "/openai",
        "/openai/v1/models",
        "/grok/v1/responses",
        "/kimi/v1/chat/completions",
        "/gemini/v1beta/models",
        "/claude-desktop/api/hello",
        "/api/hello",
        "/antigravity/v1/models",
        "/workbuddy/v1",
        "/codebuddy/v1",
        "/jina/v1/embeddings",
        "/jina/v1/rerank",
        "/typesafe/v1/systemone",
        "/doubao/v3/contents/generations/tasks",
        "/doubao/v3/contents/generations/tasks/task_123",
        "/v1beta/models",
        "/v1beta/models/text-embedding-004:embedContent",
        "/mcp",
        "/mcp/plugins",
        "/mcp/magpie/tools",
        "/agent/demo/v1/messages",
        "/chat/completions",
        "/responses",
        "/messages",
        "/dashboard/billing/subscription",
        "/dashboard/billing/usage",
    ] {
        assert!(is_gateway_path(path), "{path} should be a gateway path");
    }
    assert!(is_gateway_path("/mcp/plugins"));
    assert!(is_gateway_path("/mcp/magpie/tools"));

    for path in [
        "/",
        "/index.html",
        "/assets/app.js",
        "/health",
        "/api/panel/status",
        "/_rpc/invoke/get_runtime_capabilities",
        "/_plugin/token/index.html",
        "/web",
        "/web/mcp",
        "/web/assets/app.js",
        "/mcpfoo",
        "/pluginx",
        "/anthropicfoo",
        "/jinax",
        "/typesafefoo",
        "/doubaofoo",
        "/v1betax",
        "/v2/messages",
        "/dashboardfoo",
    ] {
        assert!(!is_gateway_path(path), "{path} should not be a gateway path");
    }
}

#[tokio::test]
async fn split_port_router_does_not_proxy_gateway_paths() {
    let server = TestServer::start(TestServerOptions {
        panel_port: Some(37124),
        ..Default::default()
    })
    .await;
    assert!(!server.state.config.single_port());
    assert_eq!(server.state.config.effective_panel_port(), 37124);
    assert!(server.state.internal_peer_secret.is_none());

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/anthropic/api/hello")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["code"], "not_found");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/mcp")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["code"], "not_found");

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get(LOCATION).and_then(|value| value.to_str().ok()),
        Some("/web/")
    );
    assert!(body.is_empty());

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), b"<html>test index</html>");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/mcp")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), b"<html>test index</html>");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/unknown")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["code"], "not_found");
}

#[tokio::test]
async fn panel_root_redirects_web_prefix_and_unknown_root_404() {
    let server = TestServer::start(TestServerOptions::default()).await;

    for (method, uri, expected_location) in [
        (Method::GET, "/", "/web/"),
        (Method::HEAD, "/", "/web/"),
        (Method::GET, "/?foo=1", "/web/?foo=1"),
        (Method::GET, "/web", "/web/"),
        (Method::HEAD, "/web", "/web/"),
        (Method::GET, "/web?foo=1&bar=2", "/web/?foo=1&bar=2"),
    ] {
        let (status, headers, body) = send(
            &server.router,
            request_builder(method.clone(), uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::FOUND,
            "{method} {uri} should redirect to the web panel root"
        );
        assert_eq!(
            headers.get(LOCATION).and_then(|value| value.to_str().ok()),
            Some(expected_location),
            "{method} {uri} Location"
        );
        assert!(body.is_empty(), "{method} {uri} redirect body should be empty");
    }

    // Non-GET/HEAD requests to the panel root are never redirected.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::POST, "/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Unknown root paths are 404 instead of falling back to SPA HTML.
    for uri in ["/unknown-page", "/webfoo"] {
        let (status, _headers, body) = send(
            &server.router,
            request_builder(Method::GET, uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}");
        assert_eq!(body_json(&body)["code"], "not_found");
    }

    // Panel routes stay mounted at the root and /web/* serves the SPA.
    for (uri, expected_status, expected_body) in [
        ("/health", StatusCode::OK, None),
        ("/api/panel/status", StatusCode::OK, None),
        ("/web/", StatusCode::OK, Some(b"<html>test index</html>".as_slice())),
        ("/web/mcp", StatusCode::OK, Some(b"<html>test index</html>".as_slice())),
    ] {
        let (status, _headers, body) = send(
            &server.router,
            request_builder(Method::GET, uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, expected_status, "GET {uri}");
        if let Some(expected_body) = expected_body {
            assert_eq!(body.as_ref(), expected_body, "GET {uri} body");
        }
    }
}

#[tokio::test]
async fn single_port_router_serves_spa_for_web_mcp_path() {
    let server = TestServer::start(TestServerOptions::default()).await;
    assert!(server.state.config.single_port());

    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/mcp")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "GET /web/mcp must serve the SPA: {}",
        String::from_utf8_lossy(&body)
    );
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    assert!(
        content_type.contains("text/html"),
        "GET /web/mcp expected text/html SPA response, got content-type {content_type:?}"
    );
    assert_eq!(body.as_ref(), b"<html>test index</html>");

    // Exact `/mcp` is now a gateway path: with the gateway stopped it reports
    // the proxy state instead of serving SPA HTML.
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/mcp")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_json(&body)["code"], "gateway_not_running");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_port_start_registers_public_listener_for_self_loopback_guard() {
    let _lock = GLOBAL_STATE_LOCK.lock().await;
    let _guard = GlobalGatewayStateGuard;
    let server = TestServer::start(TestServerOptions::default()).await;
    assert!(server.state.config.single_port());
    set_internal_peer_secret(TEST_INTERNAL_PEER_SECRET.to_string());

    // Simulate the bootstrap panel listener that accepts public traffic and
    // reverse-proxies gateway paths to the internal loopback listener.
    let public_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let public_addr = public_listener.local_addr().unwrap();
    let status = crate::bootstrap::start_gateway(
        &server.app,
        &server.db,
        server.state.config.as_ref(),
        &server.data_dir,
        public_addr,
    )
    .expect("start single-port gateway");
    let internal_addr: SocketAddr = format!(
        "127.0.0.1:{}",
        status.listen_port.expect("gateway listening port")
    )
    .parse()
    .unwrap();
    assert_ne!(internal_addr.port(), public_addr.port());

    let gateway_state = server.app.state::<ProxyGatewayState>();
    let guarded = gateway_state.self_loopback_listen_addrs();
    assert!(
        guarded.contains(&public_addr),
        "public proxy listener {public_addr} must be registered for self-loopback checks: {guarded:?}"
    );
    assert!(
        guarded.contains(&internal_addr),
        "internal gateway listener {internal_addr} must stay guarded: {guarded:?}"
    );
    if let Ok(mut manager) = gateway_state.manager.lock() {
        manager.clear_extra_loopback_addrs();
    }
    drop(public_listener);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_port_gateway_proxy_routing_and_fail_closed_401() {
    let _lock = GLOBAL_STATE_LOCK.lock().await;
    let _guard = GlobalGatewayStateGuard;
    let server = TestServer::start(TestServerOptions::default()).await;
    assert!(server.state.config.single_port());
    assert_eq!(
        server.state.internal_peer_secret.as_deref(),
        Some(TEST_INTERNAL_PEER_SECRET)
    );

    // Gateway is not running yet: the single-port fallback proxies to the
    // gateway surface and reports its state instead of serving SPA HTML.
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/anthropic/api/hello")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let payload = body_json(&body);
    assert_eq!(payload["ok"], json!(false));
    assert_eq!(payload["code"], "gateway_not_running");

    set_internal_peer_secret(TEST_INTERNAL_PEER_SECRET.to_string());
    set_server_fail_closed(false);

    let mut persisted = gateway_settings::load_settings_from_sqlite_state(&server.db).unwrap();
    persisted.listen_host = "127.0.0.1".to_string();
    persisted.listen_port = 45678;
    gateway_settings::save_settings_to_sqlite_state(&server.db, persisted.clone()).unwrap();

    let start_status = {
        let gateway_state = server.app.state::<ProxyGatewayState>();
        let mut manager = gateway_state.manager.lock().unwrap();
        manager.set_server_listen_override("127.0.0.1", 0).unwrap();
        manager
            .start_with_context_and_app(
                persisted.clone(),
                server.db.clone(),
                ProxyGatewayPaths::new(server.data_dir.clone()),
                server.app.clone(),
            )
            .expect("start gateway with server override")
    };
    let gateway_port = start_status.listen_port.expect("gateway port");
    assert!(start_status.running);
    assert!(gateway_port > 0);
    assert_ne!(gateway_port, 45678);
    assert_eq!(start_status.listen_host, "127.0.0.1");

    // The server listen override must never modify persisted gateway settings.
    let stored = gateway_settings::load_settings_from_sqlite_state(&server.db).unwrap();
    assert_eq!(stored.listen_host, "127.0.0.1");
    assert_eq!(stored.listen_port, 45678);

    // Local probe request is proxied through the internal gateway listener.
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/anthropic/api/hello")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "proxied hello failed: {}",
        String::from_utf8_lossy(&body)
    );

    // Fail-Closed: a remote client is identified by the signed internal peer
    // header injected by the proxy. A forged client header is stripped.
    set_server_fail_closed(true);
    let forged_header = format!("{TEST_INTERNAL_PEER_SECRET}:127.0.0.1");
    let body = r#"{"model":"m","messages":[]}"#;
    let request = request_builder(Method::POST, "/anthropic/v1/messages")
        .header(CONTENT_TYPE, "application/json")
        .header("x-ai-toolbox-internal-peer", forged_header)
        .header(CONTENT_LENGTH, body.len().to_string())
        .body(Body::from(body))
        .unwrap();
    let (status, _headers, body) = send(
        &server.router,
        with_peer(request, "203.0.113.10:5000"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "fail-closed body: {}",
        String::from_utf8_lossy(&body)
    );
    let payload = body_json(&body);
    assert_eq!(payload["error"], "invalid_api_key");

    // Exact `/mcp` is proxied to the gateway and goes through the same
    // fail-closed pre-authorization as `/mcp/plugins`.
    let mcp_body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
    let mcp_request = request_builder(Method::POST, "/mcp")
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, mcp_body.len().to_string())
        .body(Body::from(mcp_body))
        .unwrap();
    let (status, _headers, body) = send(
        &server.router,
        with_peer(mcp_request, "203.0.113.10:5000"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "POST /mcp fail-closed body: {}",
        String::from_utf8_lossy(&body)
    );
    let payload = body_json(&body);
    assert_eq!(payload["error"], "invalid_api_key");

    // Pre-auth runs before the 200 MB body buffer: an endless body stream is
    // rejected immediately instead of hanging while axum reads it.
    let pending_body =
        futures_util::stream::pending::<Result<Bytes, std::io::Error>>();
    let endless_request = request_builder(Method::POST, "/anthropic/v1/messages")
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, "209715200")
        .body(Body::from_stream(pending_body))
        .unwrap();
    let (status, _headers, rejected_body) = tokio::time::timeout(
        Duration::from_secs(2),
        send(
            &server.router,
            with_peer(endless_request, "203.0.113.10:5000"),
        ),
    )
    .await
    .expect("fail-closed pre-auth must answer before reading the request body");
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&rejected_body)["error"], "invalid_api_key");

    // A configured enabled key restores access even while the desktop
    // api_key_auth_enabled switch is off.
    let (_record, secret) = ai_toolbox_lib::plugins::api_keys::store::create_api_key(
        &server.db,
        ai_toolbox_lib::plugins::api_keys::types::CreatePluginApiKeyInput {
            name: "server test key".to_string(),
            remark: None,
            allowed_channel_ids: None,
            allowed_ips: None,
            enabled: Some(true),
            ..Default::default()
        },
    )
    .expect("create plugin API key");
    server
        .plugin_manager
        .api_keys()
        .refresh(&server.db)
        .expect("refresh plugin API keys");
    let keyed_body = r#"{"model":"m","messages":[]}"#;
    let keyed_request = request_builder(Method::POST, "/anthropic/v1/messages")
        .header(CONTENT_TYPE, "application/json")
        .header("Authorization", format!("Bearer {secret}"))
        .header(CONTENT_LENGTH, keyed_body.len().to_string())
        .body(Body::from(keyed_body))
        .unwrap();
    let (status, _headers, response_body) = send(
        &server.router,
        with_peer(keyed_request, "203.0.113.10:5000"),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::UNAUTHORIZED,
        "configured key must pass fail-closed pre-auth: {}",
        String::from_utf8_lossy(&response_body)
    );
    assert_ne!(
        status,
        StatusCode::FORBIDDEN,
        "configured key must pass fail-closed pre-auth: {}",
        String::from_utf8_lossy(&response_body)
    );

    // Loopback effective peers still bypass Fail-Closed.
    set_server_fail_closed(false);
    let mut loopback_request = request_builder(Method::GET, "/anthropic/api/hello")
        .body(Body::empty())
        .unwrap();
    loopback_request
        .extensions_mut()
        .insert(ConnectInfo::<SocketAddr>(
            "127.0.0.1:5000".parse().expect("loopback peer"),
        ));
    let (status, _headers, body) = send(&server.router, loopback_request).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    server.stop_gateway();
    let running = server
        .app
        .state::<ProxyGatewayState>()
        .manager
        .lock()
        .unwrap()
        .status()
        .running;
    assert!(!running);
}

#[tokio::test]
async fn plugin_manager_state_is_available_for_handlers() {
    let server = TestServer::start(TestServerOptions::default()).await;
    assert!(server
        .plugin_manager
        .db()
        .with_conn(|conn| db_get(conn, DbTable::Settings, "panel_admin"))
        .is_ok());
    assert!(std::path::Path::new(&server.data_dir).exists());
}

// ---------------------------------------------------------------------------
// Plugin local service reverse proxy (`/_plugin/<token>/_magpie/service/...`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct RecordedUpstreamRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedUpstreamRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

type MockHttpReply = (u16, Vec<(String, String)>, Vec<u8>);

async fn read_upstream_request(stream: &mut TcpStream) -> RecordedUpstreamRequest {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.expect("read upstream headers");
        assert!(read > 0, "upstream connection closed before headers ended");
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end - 4]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split_whitespace();
    let method = request_line.next().unwrap_or_default().to_string();
    let target = request_line.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim().to_string();
            let value = value.trim().to_string();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value.parse().unwrap_or(0);
            }
            headers.push((name, value));
        }
    }
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk).await.expect("read upstream body");
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    RecordedUpstreamRequest {
        method,
        target,
        headers,
        body,
    }
}

async fn write_mock_http_response(stream: &mut TcpStream, reply: MockHttpReply) {
    let (status, headers, body) = reply;
    let reason = match status {
        200 => "OK",
        302 => "Found",
        _ => "Response",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") || name.eq_ignore_ascii_case("connection") {
            continue;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&body).await;
    let _ = stream.shutdown().await;
}

/// A minimal loopback HTTP server that records each request and answers via
/// `reply`; every connection is one request, like the plugin service's own
/// tiny loopback servers.
async fn spawn_mock_http<F>(
    reply: F,
) -> (u16, Arc<tokio::sync::Mutex<Vec<RecordedUpstreamRequest>>>)
where
    F: Fn(&RecordedUpstreamRequest) -> MockHttpReply + Send + Sync + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let recorded = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let recorded_for_task = recorded.clone();
    let reply = Arc::new(reply);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let recorded = recorded_for_task.clone();
            let reply = reply.clone();
            tokio::spawn(async move {
                let request = read_upstream_request(&mut stream).await;
                let response = reply(&request);
                recorded.lock().await.push(request);
                write_mock_http_response(&mut stream, response).await;
            });
        }
    });
    (port, recorded)
}

fn proxy_page_entry(server: &TestServer) -> PathBuf {
    let page_dir = server.tempdir.path().join("proxy-page");
    std::fs::create_dir_all(&page_dir).unwrap();
    let entry = page_dir.join("index.html");
    std::fs::write(&entry, "<!doctype html><h1>proxy page</h1>").unwrap();
    entry
}

fn register_proxy_page(server: &TestServer, service_port: Option<u16>) -> String {
    let entry = proxy_page_entry(server);
    server
        .plugin_manager
        .page_server()
        .register_page("plugin-a", "default", &entry, service_port)
        .unwrap()
}

#[tokio::test]
async fn router_plugin_service_proxies_get_and_rewrites_headers_and_csp() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let (port, recorded) = spawn_mock_http(|_| {
        (
            200,
            vec![
                (
                    "Content-Type".to_string(),
                    "text/html; charset=utf-8".to_string(),
                ),
                (
                    "Content-Security-Policy".to_string(),
                    "default-src 'self'; connect-src 'self'; img-src 'self' data:".to_string(),
                ),
                (
                    "Set-Cookie".to_string(),
                    "upstream_session=secret; Path=/".to_string(),
                ),
                ("X-Upstream".to_string(), "yes".to_string()),
            ],
            b"<h1>service ui</h1>".to_vec(),
        )
    })
    .await;
    let token = register_proxy_page(&server, Some(port));
    let path = format!("/_plugin/{token}/_magpie/service/ui?tab=2");
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, &path)
            .header(HOST, "toolbox.example.com")
            .header(COOKIE, "ai-toolbox-panel=panel-session")
            .header("x-custom", "kept")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body.as_ref(), b"<h1>service ui</h1>");

    // Response headers: no upstream cookie, security headers set, upstream
    // CSP expanded and the sandbox policy appended as a second CSP header.
    assert!(
        headers.get_all(SET_COOKIE).iter().next().is_none(),
        "Set-Cookie from the service must be dropped"
    );
    assert_eq!(
        headers
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers
            .get("x-upstream")
            .and_then(|value| value.to_str().ok()),
        Some("yes")
    );
    let csp_values: Vec<&str> = headers
        .get_all("content-security-policy")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(csp_values.len(), 2, "{csp_values:?}");
    let https = format!("https://toolbox.example.com/_plugin/{token}/_magpie/service/");
    let http = format!("http://toolbox.example.com/_plugin/{token}/_magpie/service/");
    let wss = format!("wss://toolbox.example.com/_plugin/{token}/_magpie/service/");
    let ws = format!("ws://toolbox.example.com/_plugin/{token}/_magpie/service/");
    assert!(
        csp_values[0].contains(&format!(
            "default-src 'self' {https} {http} {wss} {ws};"
        )),
        "{}",
        csp_values[0]
    );
    assert!(
        csp_values[0].contains(&format!(
            "connect-src 'self' {https} {http} {wss} {ws};"
        )),
        "{}",
        csp_values[0]
    );
    assert!(
        csp_values[0].contains(&format!("img-src 'self' {https} {http} data:")),
        "{}",
        csp_values[0]
    );
    assert_eq!(
        csp_values[1], "sandbox allow-scripts; frame-ancestors 'self'",
        "{}",
        csp_values[1]
    );

    // What the upstream service saw: Host rewritten to its loopback address,
    // the panel cookie removed, custom headers and the raw path/query kept.
    {
        let recorded = recorded.lock().await;
        assert_eq!(recorded.len(), 1);
        let upstream = &recorded[0];
        assert_eq!(upstream.method, "GET");
        assert_eq!(upstream.target, "/ui?tab=2");
        assert_eq!(
            upstream.header("host"),
            Some(format!("127.0.0.1:{port}").as_str())
        );
        assert_eq!(upstream.header("cookie"), None);
        assert_eq!(upstream.header("x-custom"), Some("kept"));
        assert_eq!(upstream.header("origin"), None);
        assert_eq!(upstream.header_values("content-length"), vec!["0"]);
    }

    // The service root itself forwards to `/` and keeps the query string.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_plugin/{token}/_magpie/service?x=1"),
        )
        .header(HOST, "toolbox.example.com")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let recorded = recorded.lock().await;
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].target, "/?x=1");
}

#[tokio::test]
async fn router_plugin_service_proxies_post_with_null_origin_and_custom_headers() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let (port, recorded) = spawn_mock_http(|_| {
        (
            200,
            vec![(
                "Content-Type".to_string(),
                "application/json".to_string(),
            )],
            br#"{"ok":true}"#.to_vec(),
        )
    })
    .await;
    let token = register_proxy_page(&server, Some(port));
    let path = format!("/_plugin/{token}/_magpie/service/api/preview");
    let payload = br#"{"prompt":"hi"}"#;
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::POST, &path)
            .header(ORIGIN, "null")
            .header(CONTENT_TYPE, "application/json")
            .header(CONTENT_LENGTH, payload.len().to_string())
            .header("x-gptfree-session", "session-123")
            .body(Body::from(payload.to_vec()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body.as_ref(), br#"{"ok":true}"#);
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("application/json")
    );

    let recorded = recorded.lock().await;
    assert_eq!(recorded.len(), 1);
    let upstream = &recorded[0];
    assert_eq!(upstream.method, "POST");
    assert_eq!(upstream.target, "/api/preview");
    assert_eq!(upstream.header("origin"), Some("null"));
    assert_eq!(upstream.header("x-gptfree-session"), Some("session-123"));
    assert_eq!(upstream.header("content-type"), Some("application/json"));
    assert_eq!(
        upstream.header("host"),
        Some(format!("127.0.0.1:{port}").as_str())
    );
    assert_eq!(upstream.body, payload.to_vec());
}

#[tokio::test]
async fn router_plugin_service_rejects_foreign_origin() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let (port, recorded) =
        spawn_mock_http(|_| (200, Vec::new(), b"should not be reached".to_vec())).await;
    let token = register_proxy_page(&server, Some(port));
    let path = format!("/_plugin/{token}/_magpie/service/api/preview");

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, &path)
            .header(ORIGIN, "https://evil.example")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        body.as_ref(),
        b"this is a plugin page's service: only its page asks it"
    );

    // Two Origin headers are not "exactly one Origin: null" either.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, &path)
            .header(ORIGIN, "null")
            .header(ORIGIN, "null")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(recorded.lock().await.is_empty());
}

#[tokio::test]
async fn router_plugin_service_rejects_unknown_tokens_and_internal_ports() {
    let server = TestServer::start(TestServerOptions::default()).await;

    // Unknown and malformed tokens are 404 and never touch an upstream.
    for token in [
        "00000000000000000000000000000000",
        "not-a-token",
        "0123456789abcdef0123456789abcdef",
    ] {
        let path = format!("/_plugin/{token}/_magpie/service/ui");
        let (status, _headers, body) = send(
            &server.router,
            request_builder(Method::GET, &path)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{token}");
        assert_eq!(body.as_ref(), b"Not Found");
    }

    // A registered page without a service port has nothing to proxy to.
    let no_service = register_proxy_page(&server, None);
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_plugin/{no_service}/_magpie/service"),
        )
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The gateway / panel port is refused even when a page declares it as
    // its service port (single-port: gateway_port == effective_panel_port).
    let internal = register_proxy_page(&server, Some(37123));
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_plugin/{internal}/_magpie/service"),
        )
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Split ports: both the gateway port and the panel port are refused.
    let split = TestServer::start(TestServerOptions {
        gateway_port: Some(37123),
        panel_port: Some(37124),
        ..Default::default()
    })
    .await;
    for port in [37123u16, 37124u16] {
        let token = register_proxy_page(&split, Some(port));
        let (status, _headers, _body) = send(
            &split.router,
            request_builder(Method::GET, &format!("/_plugin/{token}/_magpie/service"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "port {port}");
    }
}

#[tokio::test]
async fn router_plugin_service_rewrites_location_headers() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let (port, _recorded) = spawn_mock_http(|request| {
        let host = request.header("host").unwrap_or_default().to_string();
        let host_port = host.rsplit(':').next().unwrap_or_default().to_string();
        let location = match request.target.as_str() {
            "/own" => format!("http://{host}/next?x=1#top"),
            "/local" => format!("http://localhost:{host_port}/local"),
            "/a/abs" => "/dashboard?tab=2".to_string(),
            "/external" => "https://example.com/login".to_string(),
            "/relative" => "next".to_string(),
            "/foreign-port" => "http://127.0.0.1:9/other".to_string(),
            _ => "/".to_string(),
        };
        (
            302,
            vec![
                ("Location".to_string(), location),
                (
                    "Content-Type".to_string(),
                    "text/plain; charset=utf-8".to_string(),
                ),
            ],
            Vec::new(),
        )
    })
    .await;
    let token = register_proxy_page(&server, Some(port));

    for (subpath, expected) in [
        ("own", "next?x=1#top".to_string()),
        ("a/abs", "../dashboard?tab=2".to_string()),
        ("external", "https://example.com/login".to_string()),
        ("relative", "next".to_string()),
        ("local", "local".to_string()),
        ("foreign-port", "http://127.0.0.1:9/other".to_string()),
    ] {
        let path = format!("/_plugin/{token}/_magpie/service/{subpath}");
        let (status, headers, _body) = send(
            &server.router,
            request_builder(Method::GET, &path)
                .header(HOST, "toolbox.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FOUND, "{subpath}");
        assert_eq!(
            headers
                .get(LOCATION)
                .and_then(|value| value.to_str().ok()),
            Some(expected.as_str()),
            "{subpath}"
        );
    }
}

#[tokio::test]
async fn router_plugin_service_streams_sse_without_buffering() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _request = read_upstream_request(&mut stream).await;
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let first = "data: first\n\n";
        stream
            .write_all(format!("{:x}\r\n{first}\r\n", first.len()).as_bytes())
            .await
            .unwrap();
        stream.flush().await.unwrap();
        let _ = release_rx.await;
        let second = "data: second\n\n";
        stream
            .write_all(format!("{:x}\r\n{second}\r\n", second.len()).as_bytes())
            .await
            .unwrap();
        stream.write_all(b"0\r\n\r\n").await.unwrap();
        let _ = stream.shutdown().await;
    });
    let token = register_proxy_page(&server, Some(port));
    let response = server
        .router
        .clone()
        .oneshot(
            request_builder(
                Method::GET,
                &format!("/_plugin/{token}/_magpie/service/stream"),
            )
            .header(HOST, "toolbox.example.com")
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("x-accel-buffering")
            .and_then(|value| value.to_str().ok()),
        Some("no")
    );
    assert_eq!(
        response
            .headers()
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );

    // The first SSE chunk arrives while the upstream stream is still open:
    // the proxy streams instead of buffering the whole response.
    use futures_util::StreamExt;
    let mut body_stream = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(3), body_stream.next())
        .await
        .expect("first SSE chunk must arrive before the upstream stream closes")
        .expect("first SSE frame")
        .expect("first SSE bytes");
    assert!(
        String::from_utf8_lossy(&first).contains("data: first"),
        "{:?}",
        String::from_utf8_lossy(&first)
    );

    release_tx.send(()).unwrap();
    let mut rest = Vec::new();
    while let Some(frame) = tokio::time::timeout(Duration::from_secs(3), body_stream.next())
        .await
        .expect("remaining SSE chunks")
    {
        if let Ok(bytes) = frame {
            rest.extend_from_slice(&bytes);
        }
    }
    assert!(
        String::from_utf8_lossy(&rest).contains("data: second"),
        "{:?}",
        String::from_utf8_lossy(&rest)
    );
}

#[tokio::test]
async fn router_plugin_service_returns_502_when_upstream_is_down() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let dead_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let token = register_proxy_page(&server, Some(dead_port));

    // GET of the service root: the self-refreshing waiting page.
    let (status, headers, body) = send(
        &server.router,
        request_builder(Method::GET, &format!("/_plugin/{token}/_magpie/service"))
            .header(HOST, "toolbox.example.com")
            .header(ACCEPT, "text/html,application/xhtml+xml")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        headers
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers
            .get("content-security-policy")
            .and_then(|value| value.to_str().ok()),
        Some(
            "sandbox allow-scripts; default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'self'"
        )
    );
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("http-equiv=\"refresh\""), "{text}");
    assert!(text.contains("content=\"2\""), "{text}");

    // A browser navigation to a subpath (Accept: text/html) also gets the
    // waiting page.
    let (status, headers, body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_plugin/{token}/_magpie/service/ui"),
        )
        .header(ACCEPT, "text/html")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    assert!(String::from_utf8_lossy(&body).contains("http-equiv=\"refresh\""));

    // An API POST with Origin: null gets a plain 502, not the HTML page.
    let payload = b"{}";
    let (status, headers, body) = send(
        &server.router,
        request_builder(
            Method::POST,
            &format!("/_plugin/{token}/_magpie/service/api/preview"),
        )
        .header(ORIGIN, "null")
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, payload.len().to_string())
        .body(Body::from(payload.to_vec()))
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(body.as_ref(), b"the plugin's service isn't answering");
    assert_eq!(
        headers
            .get(REFERRER_POLICY)
            .and_then(|value| value.to_str().ok()),
        Some("no-referrer")
    );

    // A GET that does not accept HTML is plain text too.
    let (status, headers, body) = send(
        &server.router,
        request_builder(
            Method::GET,
            &format!("/_plugin/{token}/_magpie/service/api/data"),
        )
        .header(ACCEPT, "application/json")
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(body.as_ref(), b"the plugin's service isn't answering");
}

#[tokio::test]
async fn router_plugin_page_csp_for_headless_service_allows_the_token_proxy() {
    let server = TestServer::start(TestServerOptions {
        public_url: Some("https://toolbox.example.com/".to_string()),
        ..Default::default()
    })
    .await;
    let token = register_proxy_page(&server, Some(4555));
    let (status, headers, _body) = send(
        &server.router,
        request_builder(Method::GET, &format!("/_plugin/{token}/index.html"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("page CSP header");
    let service_root = format!("https://toolbox.example.com/_plugin/{token}/_magpie/service/");
    let websocket_root = format!("wss://toolbox.example.com/_plugin/{token}/_magpie/service/");
    assert!(
        csp.contains(&format!("connect-src {service_root} {websocket_root}")),
        "{csp}"
    );
    assert!(!csp.contains("127.0.0.1:4555"), "{csp}");
}

#[tokio::test]
async fn router_plugin_port_listener_serves_only_plugin_pages() {
    let server = TestServer::start(TestServerOptions {
        plugin_port: Some(40002),
        public_url: Some("https://panel.example.com".to_string()),
        ..Default::default()
    })
    .await;
    let plugin_router = server
        .plugin_router
        .as_ref()
        .expect("dedicated plugin listener router");
    let entry = proxy_page_entry(&server);
    let token = server
        .plugin_manager
        .page_server()
        .register_page_with_policy(
            "plugin-a",
            "default",
            &entry,
            None,
            Some(PluginPageCspManifest {
                script_src: vec!["https://cdn.example.com".to_string()],
                connect_src: vec!["https://api.example.com".to_string()],
                img_src: Vec::new(),
                frame_src: vec!["https://frame.example.com".to_string()],
            }),
            true,
            Some("https://panel.example.com".to_string()),
        )
        .unwrap();
    let page_path = format!("/_plugin/{token}/index.html");

    // The panel listener no longer serves plugin pages when a plugin listener exists.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, &page_path)
            .header(HOST, "panel.example.com")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The plugin listener serves the page with its policy-driven CSP, deriving
    // the plugin origin from the request Host because no explicit origin is set.
    let (status, headers, body) = send(
        plugin_router,
        request_builder(Method::GET, &page_path)
            .header(HOST, "plugin.example.com:40002")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let csp = headers
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("page CSP header");
    assert!(
        csp.starts_with("sandbox allow-scripts allow-same-origin;"),
        "{csp}"
    );
    assert!(
        csp.contains(&format!(
            "http://plugin.example.com:40002/_plugin/{token}/"
        )),
        "{csp}"
    );
    assert!(csp.contains("https://cdn.example.com"), "{csp}");
    assert!(csp.contains("connect-src https://api.example.com"), "{csp}");
    assert!(
        csp.contains("frame-src https://frame.example.com"),
        "{csp}"
    );
    assert!(
        csp.contains("frame-ancestors 'self' https://panel.example.com"),
        "{csp}"
    );

    // Nothing else is mounted on the dedicated listener.
    for path in [
        "/health",
        "/api/panel/status",
        "/_rpc/invoke/plugins_list_installed",
        "/",
    ] {
        let (status, _headers, body) = send(
            plugin_router,
            request_builder(Method::GET, path)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(body_json(&body)["code"], "not_found", "{path}");
    }
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // The plugin listener port is internal and cannot be targeted by a page's service proxy.
    let internal = server
        .plugin_manager
        .page_server()
        .register_page("plugin-a", "default", &entry, Some(40002))
        .unwrap();
    let (status, _headers, _body) = send(
        plugin_router,
        request_builder(
            Method::GET,
            &format!("/_plugin/{internal}/_magpie/service"),
        )
        .body(Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn router_plugin_origin_config_drives_page_and_service_same_origin_policy() {
    let server = TestServer::start(TestServerOptions {
        plugin_port: Some(40003),
        plugin_origin: Some("https://plugins.example.com".to_string()),
        public_url: Some("https://panel.example.com".to_string()),
        ..Default::default()
    })
    .await;
    let plugin_router = server
        .plugin_router
        .as_ref()
        .expect("dedicated plugin listener router");
    let (port, _recorded) = spawn_mock_http(|_| {
        (
            200,
            vec![
                (
                    "Content-Type".to_string(),
                    "text/html; charset=utf-8".to_string(),
                ),
                (
                    "Content-Security-Policy".to_string(),
                    "default-src 'self'".to_string(),
                ),
            ],
            b"<h1>service</h1>".to_vec(),
        )
    })
    .await;
    let entry = proxy_page_entry(&server);
    let token = server
        .plugin_manager
        .page_server()
        .register_page_with_policy(
            "plugin-a",
            "default",
            &entry,
            Some(port),
            Some(PluginPageCspManifest {
                script_src: vec!["https://cdn.example.com".to_string()],
                ..PluginPageCspManifest::default()
            }),
            true,
            Some("https://panel.example.com".to_string()),
        )
        .unwrap();

    // Page CSP uses the configured isolated origin and lets the panel frame it.
    let (status, headers, _body) = send(
        plugin_router,
        request_builder(Method::GET, &format!("/_plugin/{token}/index.html"))
            .header(HOST, "plugins.example.com:40003")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csp = headers
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .expect("page CSP header");
    assert!(
        csp.starts_with("sandbox allow-scripts allow-same-origin;"),
        "{csp}"
    );
    assert!(
        csp.contains(&format!(
            "https://plugins.example.com/_plugin/{token}/"
        )),
        "{csp}"
    );
    assert!(csp.contains("https://cdn.example.com"), "{csp}");
    assert!(
        csp.contains("frame-ancestors 'self' https://panel.example.com"),
        "{csp}"
    );

    let service_path = format!("/_plugin/{token}/_magpie/service/ui");
    // The page's own origin is accepted and the service keeps allow-same-origin
    // with the panel allowed as frame ancestor.
    let (status, headers, body) = send(
        plugin_router,
        request_builder(Method::GET, &service_path)
            .header(HOST, "plugins.example.com:40003")
            .header(ORIGIN, "https://plugins.example.com")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let csp_values: Vec<&str> = headers
        .get_all("content-security-policy")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(csp_values.len(), 2, "{csp_values:?}");
    assert!(
        csp_values[0].contains(&format!(
            "https://plugins.example.com/_plugin/{token}/_magpie/service/"
        )),
        "{}",
        csp_values[0]
    );
    assert_eq!(
        csp_values[1],
        "sandbox allow-scripts allow-same-origin; frame-ancestors 'self' https://panel.example.com"
    );

    // The opaque sandbox Origin and an absent Origin remain accepted.
    for origin in [None, Some("null")] {
        let mut builder = request_builder(Method::GET, &service_path)
            .header(HOST, "plugins.example.com:40003");
        if let Some(origin) = origin {
            builder = builder.header(ORIGIN, origin);
        }
        let (status, _headers, _body) = send(
            plugin_router,
            builder.body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{origin:?}");
    }

    // The panel origin and look-alike origins are rejected.
    for origin in [
        "https://panel.example.com",
        "https://plugins.example.com.evil.com",
        "http://plugins.example.com",
    ] {
        let (status, _headers, body) = send(
            plugin_router,
            request_builder(Method::GET, &service_path)
                .header(HOST, "plugins.example.com:40003")
                .header(ORIGIN, origin)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}");
        assert_eq!(
            body.as_ref(),
            b"this is a plugin page's service: only its page asks it"
        );
    }
}

// ---------------------------------------------------------------------------
// Panel security: global IP allowlist, dedicated panel entry and audit events
// ---------------------------------------------------------------------------

fn set_cookie_with_prefix(headers: &HeaderMap, prefix: &str) -> Option<String> {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(prefix))
        .map(str::to_string)
}

fn cookie_pair(raw_set_cookie: &str) -> String {
    raw_set_cookie
        .split(';')
        .next()
        .expect("cookie pair")
        .trim()
        .to_string()
}

#[tokio::test]
async fn panel_security_config_requires_admin_login_and_returns_defaults() {
    let server = TestServer::start(TestServerOptions::default()).await;

    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/security")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = setup_panel(&server).await;

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/security")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["currentIp"], "127.0.0.1");
    assert_eq!(payload["trustedProxiesConfigured"], json!(false));
    assert_eq!(payload["ipWhitelist"]["enabled"], json!(false));
    assert_eq!(payload["ipWhitelist"]["exemptLoopback"], json!(true));
    assert_eq!(payload["ipWhitelist"]["scope"], "all");
    assert_eq!(payload["ipWhitelist"]["rules"], json!([]));
    assert_eq!(payload["ipWhitelist"]["disabledByEnv"], json!(false));
    assert_eq!(payload["panelEntry"]["enabled"], json!(false));
    assert_eq!(payload["panelEntry"]["entryPath"], "");
    assert_eq!(payload["panelEntry"]["disabledByEnv"], json!(false));
    assert!(!String::from_utf8_lossy(&body).contains("secret"));

    // Trusted proxy requests resolve currentIp from X-Forwarded-For.
    let proxied = TestServer::start(TestServerOptions {
        trusted_proxies_raw: "10.0.0.1/32".to_string(),
        ..Default::default()
    })
    .await;
    let proxied_session = setup_panel(&proxied).await;
    let request = request_builder(Method::GET, "/api/panel/security")
        .header(COOKIE, &proxied_session.cookie)
        .header("x-forwarded-for", "203.0.113.7")
        .body(Body::empty())
        .unwrap();
    let (status, _headers, body) =
        send(&proxied.router, with_peer(request, "10.0.0.1:5000")).await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["currentIp"], "203.0.113.7");
    assert_eq!(payload["trustedProxiesConfigured"], json!(true));
}

#[tokio::test]
async fn panel_security_ip_whitelist_validation_enforcement_and_gateway_sync() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    // Enabled without rules is rejected.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": true,
                "scope": "all",
                "rules": []
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let payload = body_json(&body);
    assert_eq!(payload["error"], "invalid_input");
    assert!(payload["message"].as_str().is_some_and(|message| !message.is_empty()));

    // Malformed CIDR entries are rejected.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": true,
                "scope": "all",
                "rules": [{"cidr": "not-an-ip", "remark": "bad"}]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["error"], "invalid_input");

    // Enabling rules that exclude the current IP (loopback exemption off) is
    // refused with `would_lock_out_current_ip`.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": false,
                "scope": "all",
                "rules": [{"cidr": "10.0.0.0/8", "remark": "lan"}]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let payload = body_json(&body);
    assert_eq!(payload["error"], "would_lock_out_current_ip");
    assert!(payload["message"].as_str().is_some_and(|message| !message.is_empty()));

    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/security")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["ipWhitelist"]["enabled"], json!(false));

    // Saving rules that include the current IP succeeds; normalization
    // deduplicates, masks host bits and trims remarks.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": false,
                "scope": "all",
                "rules": [
                    {"cidr": " 127.0.0.1 ", "remark": "  me  "},
                    {"cidr": "127.0.0.1", "remark": "duplicate"},
                    {"cidr": "10.0.0.1/8", "remark": "lan"}
                ]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "save failed: {}",
        String::from_utf8_lossy(&body)
    );
    let payload = body_json(&body);
    assert_eq!(payload["ipWhitelist"]["enabled"], json!(true));
    assert_eq!(payload["ipWhitelist"]["exemptLoopback"], json!(false));
    assert_eq!(payload["ipWhitelist"]["scope"], "all");
    assert_eq!(
        payload["ipWhitelist"]["rules"],
        json!([
            {"cidr": "127.0.0.1", "remark": "me"},
            {"cidr": "10.0.0.0/8", "remark": "lan"}
        ])
    );

    // Gateway scope is mirrored into the single-source gateway allowlist and
    // the API key runtime is refreshed.
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&server.db).expect("plugin settings");
    assert_eq!(
        settings.api_key_allowed_ips,
        vec!["127.0.0.1".to_string(), "10.0.0.0/8".to_string()]
    );
    assert!(server
        .state
        .security
        .check_gateway_ip("10.0.0.5".parse().unwrap()));
    assert!(!server
        .state
        .security
        .check_gateway_ip("203.0.113.10".parse().unwrap()));
    assert!(server
        .plugin_manager
        .api_keys()
        .allows_global_ip("10.0.0.5".parse().unwrap()));
    assert!(!server
        .plugin_manager
        .api_keys()
        .allows_global_ip("203.0.113.10".parse().unwrap()));

    // Disallowed remote clients get 403 on panel web and panel API routes.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/web/")
                .body(Body::empty())
                .unwrap(),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let payload = body_json(&body);
    assert_eq!(payload["error"], "ip_not_allowed");
    assert_eq!(payload["message"], "Access denied by IP whitelist.");

    let request = request_builder(Method::GET, "/api/panel/status")
        .header(COOKIE, &session.cookie)
        .body(Body::empty())
        .unwrap();
    let (status, _headers, body) =
        send(&server.router, with_peer(request, "203.0.113.10:5000")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_not_allowed");

    // `/health` is always reachable, and allowed addresses keep access.
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/health")
                .body(Body::empty())
                .unwrap(),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/web/")
                .body(Body::empty())
                .unwrap(),
            "10.0.0.5:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Denials from the same IP are throttled to one audit row per 60s.
    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    let denied: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "security.ip_whitelist_denied")
        .collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].outcome, "denied");
    assert_eq!(denied[0].client_ip.as_deref(), Some("203.0.113.10"));

    // The gateway proxy precheck enforces the same whitelist (403
    // `api_key_ip_forbidden`) and the denial stays throttled.
    let response = crate::gateway_proxy::preauthorize_gateway_proxy_request(
        &server.state,
        "POST",
        "/v1/chat/completions",
        &HeaderMap::new(),
        "203.0.113.10".parse().unwrap(),
    )
    .expect("gateway whitelist must reject a disallowed IP");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    let payload = body_json(&body);
    assert_eq!(payload["error"], "api_key_ip_forbidden");
    let allowed = crate::gateway_proxy::preauthorize_gateway_proxy_request(
        &server.state,
        "POST",
        "/v1/chat/completions",
        &HeaderMap::new(),
        "10.0.0.5".parse().unwrap(),
    );
    assert!(allowed
        .as_ref()
        .map_or(true, |response| response.status() != StatusCode::FORBIDDEN));
    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "security.ip_whitelist_denied")
            .count(),
        1
    );

    // Scope `panel` clears the gateway allowlist but still guards the panel.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": true,
                "scope": "panel",
                "rules": [{"cidr": "192.168.1.0/24"}]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["ipWhitelist"]["scope"], "panel");
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&server.db).expect("plugin settings");
    assert!(settings.api_key_allowed_ips.is_empty());
    assert!(server
        .plugin_manager
        .api_keys()
        .allows_global_ip("203.0.113.10".parse().unwrap()));
    assert!(server
        .state
        .security
        .check_gateway_ip("203.0.113.10".parse().unwrap()));
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/web/")
                .body(Body::empty())
                .unwrap(),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Disabling the whitelist clears gateway rules again.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": false,
                "exemptLoopback": true,
                "scope": "all",
                "rules": [{"cidr": "10.0.0.0/8"}]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["ipWhitelist"]["enabled"], json!(false));
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&server.db).expect("plugin settings");
    assert!(settings.api_key_allowed_ips.is_empty());
}

#[tokio::test]
async fn panel_security_emergency_env_disables_ip_whitelist_and_preserves_legacy_sync() {
    let server = TestServer::start(TestServerOptions {
        ip_whitelist_disabled_by_env: true,
        ..Default::default()
    })
    .await;
    let session = setup_panel(&server).await;

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": false,
                "scope": "all",
                "rules": [{"cidr": "127.0.0.1"}]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["ipWhitelist"]["enabled"], json!(true));
    assert_eq!(payload["ipWhitelist"]["disabledByEnv"], json!(true));

    // Emergency switch: remote clients pass and the gateway allowlist stays empty.
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/web/")
                .body(Body::empty())
                .unwrap(),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/health")
                .body(Body::empty())
                .unwrap(),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&server.db).expect("plugin settings");
    assert!(settings.api_key_allowed_ips.is_empty());
    assert!(server
        .state
        .security
        .check_gateway_ip("203.0.113.10".parse().unwrap()));
    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    assert!(events
        .iter()
        .all(|event| event.event_type != "security.ip_whitelist_denied"));

    // Legacy gateway rules (API key page only, no `panel_security` record) are
    // preserved on startup sync and shown as a gateway-scoped allowlist.
    let legacy_server = TestServer::start(TestServerOptions::default()).await;
    ai_toolbox_lib::plugins::store::set_api_key_network_access(
        &legacy_server.db,
        false,
        vec!["10.0.0.0/8".to_string()],
    )
    .expect("seed legacy allowlist");
    legacy_server
        .plugin_manager
        .api_keys()
        .refresh(&legacy_server.db)
        .expect("refresh api keys");
    let security = Arc::new(crate::security::PanelSecurityState::new(
        legacy_server.db.clone(),
        false,
        false,
        false,
    ));
    crate::security::sync_gateway_whitelist(
        &legacy_server.db,
        Some(&legacy_server.plugin_manager),
        &security,
    );
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&legacy_server.db).expect("settings");
    assert_eq!(settings.api_key_allowed_ips, vec!["10.0.0.0/8".to_string()]);
    let config = security.config_response("127.0.0.1".parse().unwrap(), false);
    assert!(config.ip_whitelist.enabled);
    assert_eq!(
        config.ip_whitelist.scope,
        crate::security::PanelIpWhitelistScope::Gateway
    );
    assert_eq!(config.ip_whitelist.rules.len(), 1);
    assert_eq!(config.ip_whitelist.rules[0].cidr, "10.0.0.0/8");

    // Emergency env flag clears even legacy gateway rules at startup sync.
    let emergency = Arc::new(crate::security::PanelSecurityState::new(
        legacy_server.db.clone(),
        true,
        false,
        false,
    ));
    crate::security::sync_gateway_whitelist(
        &legacy_server.db,
        Some(&legacy_server.plugin_manager),
        &emergency,
    );
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&legacy_server.db).expect("settings");
    assert!(settings.api_key_allowed_ips.is_empty());
    assert!(legacy_server
        .plugin_manager
        .api_keys()
        .allows_global_ip("203.0.113.10".parse().unwrap()));

    // Explicitly saving the panel security form takes ownership of the sync.
    ai_toolbox_lib::plugins::store::set_api_key_network_access(
        &legacy_server.db,
        false,
        vec!["10.0.0.0/8".to_string()],
    )
    .expect("seed legacy allowlist");
    legacy_server
        .plugin_manager
        .api_keys()
        .refresh(&legacy_server.db)
        .expect("refresh api keys");
    security
        .update_ip_whitelist(
            crate::security::PanelIpWhitelistUpdatePayload {
                enabled: false,
                exempt_loopback: true,
                scope: crate::security::PanelIpWhitelistScope::All,
                rules: Vec::new(),
            },
            "127.0.0.1".parse().unwrap(),
        )
        .expect("save whitelist");
    crate::security::sync_gateway_whitelist(
        &legacy_server.db,
        Some(&legacy_server.plugin_manager),
        &security,
    );
    let settings =
        ai_toolbox_lib::plugins::store::get_plugin_settings(&legacy_server.db).expect("settings");
    assert!(settings.api_key_allowed_ips.is_empty());
    assert!(legacy_server
        .plugin_manager
        .api_keys()
        .allows_global_ip("203.0.113.10".parse().unwrap()));
}

#[tokio::test]
async fn panel_security_panel_entry_validation_cookie_flow_and_bypasses() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    for (payload, needle) in [
        (json!({"enabled": true, "entryPath": ""}), "required"),
        (json!({"enabled": true, "entryPath": "web"}), "reserved"),
        (json!({"enabled": true, "entryPath": "mcp"}), "reserved"),
        (json!({"enabled": true, "entryPath": "v1"}), "reserved"),
        (json!({"enabled": true, "entryPath": "ab"}), "6-64"),
        (json!({"enabled": false, "entryPath": "bad path"}), "6-64"),
    ] {
        let (status, _headers, body) = send(
            &server.router,
            json_request(
                Method::PUT,
                "/api/panel/security/panel-entry",
                Some(&payload),
                Some(&session.cookie),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{payload}");
        let error = body_json(&body);
        assert_eq!(error["error"], "invalid_input", "{payload}");
        let message = error["message"].as_str().unwrap_or("").to_lowercase();
        assert!(message.contains(needle), "{payload}: {error}");
    }

    // Enabling issues the entry cookie immediately so the admin is not locked out.
    let (status, headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/panel-entry",
            Some(&json!({"enabled": true, "entryPath": "/Entry-Path_01/"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["panelEntry"]["enabled"], json!(true));
    assert_eq!(payload["panelEntry"]["entryPath"], "Entry-Path_01");
    assert_eq!(payload["panelEntry"]["disabledByEnv"], json!(false));
    let set_cookie = set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=")
        .expect("panel entry Set-Cookie");
    assert!(set_cookie.contains("Path=/"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(!set_cookie.contains("Secure"));
    let entry_cookie = cookie_pair(&set_cookie);
    assert_eq!(
        entry_cookie.len(),
        "ai-toolbox-panel-entry=".len() + 64
    );

    // Without the entry cookie the panel surface answers 404.
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body_json(&body),
        json!({"error": "not_found", "message": "Not Found"})
    );
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/status")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["error"], "not_found");
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/mcp")
            .header(COOKIE, &session.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Entry match is case-sensitive; a wrong case never issues a cookie.
    let (status, headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/entry-path_01")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=").is_none());

    // Denials are audited once per IP/event within the 60s throttle window.
    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    let denied: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "security.panel_entry_denied")
        .collect();
    assert_eq!(denied.len(), 1);
    assert_eq!(denied[0].outcome, "denied");
    assert_eq!(denied[0].client_ip.as_deref(), Some("127.0.0.1"));

    // Visiting the entry path issues the cookie and redirects to `/web/`.
    let (status, headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/Entry-Path_01?foo=1&bar=2")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get(LOCATION).and_then(|value| value.to_str().ok()),
        Some("/web/?foo=1&bar=2")
    );
    assert_eq!(
        headers
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    let issued_set_cookie = set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=")
        .expect("entry Set-Cookie on entry visit");
    assert_eq!(cookie_pair(&issued_set_cookie), entry_cookie);
    let (status, headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/Entry-Path_01/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(
        headers.get(LOCATION).and_then(|value| value.to_str().ok()),
        Some("/web/")
    );

    // With the entry cookie, panel routes work again.
    let combined_cookie = format!("{}; {entry_cookie}", session.cookie);
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .header(COOKIE, &combined_cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_ref(), b"<html>test index</html>");
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/status")
            .header(COOKIE, &combined_cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Gateway paths and `/health` never require the entry cookie.
    for path in ["/v1/models", "/mcp"] {
        let (status, _headers, body) = send(
            &server.router,
            request_builder(Method::GET, path)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(body_json(&body)["code"], "gateway_not_running", "{path}");
    }
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/health")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Changing the entry path invalidates the old cookie immediately.
    let (status, headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/panel-entry",
            Some(&json!({"enabled": true, "entryPath": "Entry-Path_02"})),
            Some(&combined_cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_set_cookie = set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=")
        .expect("new entry Set-Cookie");
    let new_entry_cookie = cookie_pair(&new_set_cookie);
    assert_ne!(new_entry_cookie, entry_cookie);
    let stale_cookie = format!("{}; {entry_cookie}", session.cookie);
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .header(COOKIE, &stale_cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/Entry-Path_02")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    let issued_new_cookie = set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=")
        .expect("new entry Set-Cookie on entry visit");
    assert_eq!(cookie_pair(&issued_new_cookie), new_entry_cookie);
    let refreshed_cookie = format!("{}; {new_entry_cookie}", session.cookie);
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .header(COOKIE, &refreshed_cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Disabling clears the cookie and reopens the panel.
    let (status, headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/panel-entry",
            Some(&json!({"enabled": false, "entryPath": "Entry-Path_02"})),
            Some(&refreshed_cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let clear_cookie = set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=")
        .expect("clear entry Set-Cookie");
    assert!(clear_cookie.contains("Max-Age=0"));
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/Entry-Path_02")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    let updates: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "security.panel_entry_updated")
        .collect();
    assert_eq!(updates.len(), 3);
    assert!(updates
        .iter()
        .all(|event| event.outcome == "success" && event.actor.as_deref() == Some("admin")));
}

#[tokio::test]
async fn panel_security_emergency_env_disables_panel_entry_gate() {
    let server = TestServer::start(TestServerOptions {
        panel_entry_disabled_by_env: true,
        ..Default::default()
    })
    .await;
    let session = setup_panel(&server).await;

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/panel-entry",
            Some(&json!({"enabled": true, "entryPath": "SecretPath1"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["panelEntry"]["enabled"], json!(true));
    assert_eq!(payload["panelEntry"]["disabledByEnv"], json!(true));

    // Panel stays reachable without any entry cookie while the env flag is set.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/web/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::FOUND);
    let (status, _headers, body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["ok"], json!(true));
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/SecretPath1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn panel_auth_handlers_write_security_audit_events_without_password_values() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "Passw0rd!"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/login",
            Some(&json!({"username": "admin", "password": "wrong-login-secret"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/change-password",
            Some(&json!({"currentPassword": "wrong-current-secret", "newPassword": "NewPassw0rd!"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/change-password",
            Some(&json!({"currentPassword": "Passw0rd!", "newPassword": "NewPassw0rd!"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/logout",
            Some(&json!({})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/setup",
            Some(&json!({"username": "other", "password": "AnotherPass1!"})),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    let of_type = |event_type: &str| -> Vec<_> {
        events
            .iter()
            .filter(|event| event.event_type == event_type)
            .collect()
    };

    let setup_events = of_type("panel.setup");
    assert_eq!(
        setup_events
            .iter()
            .filter(|event| event.outcome == "success")
            .count(),
        1
    );
    assert_eq!(
        setup_events
            .iter()
            .filter(|event| event.outcome == "failed")
            .count(),
        1
    );
    let login_events = of_type("panel.login");
    assert_eq!(
        login_events
            .iter()
            .filter(|event| event.outcome == "success")
            .count(),
        1
    );
    assert_eq!(
        login_events
            .iter()
            .filter(|event| event.outcome == "failed")
            .count(),
        1
    );
    let change_events = of_type("panel.change_password");
    assert_eq!(
        change_events
            .iter()
            .filter(|event| event.outcome == "success")
            .count(),
        1
    );
    assert_eq!(
        change_events
            .iter()
            .filter(|event| event.outcome == "failed")
            .count(),
        1
    );
    let logout_events = of_type("panel.logout");
    assert_eq!(logout_events.len(), 1);
    assert_eq!(logout_events[0].outcome, "success");
    assert_eq!(logout_events[0].actor.as_deref(), Some("admin"));

    let serialized = serde_json::to_string(&events).expect("serialize audit events");
    for secret in [
        "Passw0rd!",
        "NewPassw0rd!",
        "wrong-login-secret",
        "wrong-current-secret",
        "AnotherPass1!",
    ] {
        assert!(
            !serialized.contains(secret),
            "audit log must not contain password value {secret}"
        );
    }

    // Lockout: the 5th failed login triggers a `panel.login_locked` event and
    // the 6th attempt hits the lock; change_password also reports locked.
    let locked_server = TestServer::start(TestServerOptions::default()).await;
    let locked_session = setup_panel(&locked_server).await;
    let lockout_peer = "203.0.113.10:5000";
    for attempt in 0..5 {
        let (status, _headers, _body) = send(
            &locked_server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/login",
                    Some(&json!({"username": "admin", "password": "bad-lockout-secret"})),
                    None,
                ),
                lockout_peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "attempt {attempt}");
    }
    let (status, headers, body) = send(
        &locked_server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/login",
                Some(&json!({"username": "admin", "password": "Passw0rd!"})),
                None,
            ),
            lockout_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after"));
    assert_eq!(body_json(&body)["code"], "too_many_attempts");

    let (status, _headers, _body) = send(
        &locked_server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/change-password",
                Some(&json!({"currentPassword": "Passw0rd!", "newPassword": "NewPassw0rd!"})),
                Some(&locked_session.cookie),
            ),
            lockout_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &locked_server.db,
        200,
    )
    .expect("audit events");
    let locked_logins: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "panel.login_locked")
        .collect();
    assert!(locked_logins.len() >= 2, "trigger + hit lock events");
    for event in &locked_logins {
        assert_eq!(event.outcome, "locked");
        let retry_after = event
            .detail_json
            .as_ref()
            .and_then(|detail| detail.get("retryAfterSecs"))
            .and_then(Value::as_u64);
        assert!(
            retry_after.is_some_and(|seconds| seconds > 0),
            "missing retryAfterSecs: {:?}",
            event.detail_json
        );
    }
    let failed_logins = events
        .iter()
        .filter(|event| event.event_type == "panel.login" && event.outcome == "failed")
        .count();
    assert_eq!(failed_logins, 5);
    let locked_changes: Vec<_> = events
        .iter()
        .filter(|event| {
            event.event_type == "panel.change_password" && event.outcome == "locked"
        })
        .collect();
    assert_eq!(locked_changes.len(), 1);
    let serialized = serde_json::to_string(&events).expect("serialize audit events");
    assert!(!serialized.contains("bad-lockout-secret"));
    assert!(!serialized.contains("Passw0rd!"));
}

#[tokio::test]
async fn panel_security_bans_management_and_persistence_chain() {
    let server = TestServer::start(TestServerOptions::default()).await;

    // Protected route requires an authenticated panel session.
    let (status, _headers, _body) = send(
        &server.router,
        request_builder(Method::GET, "/api/panel/security/bans")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let session = setup_panel(&server).await;
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::GET,
            "/api/panel/security/bans",
            None,
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["disabledByEnv"], json!(false));
    assert_eq!(payload["currentIp"], json!("127.0.0.1"));
    assert_eq!(payload["trustedProxiesConfigured"], json!(false));
    assert_eq!(
        payload["panelLogin"],
        json!({
            "enabled": true,
            "progressiveEnabled": true,
            "exemptLoopback": true,
            "failureThreshold": 5,
            "baseBanMinutes": 5,
            "banScope": "panel",
        })
    );
    assert_eq!(
        payload["gatewayApi"],
        json!({
            "enabled": true,
            "threshold": 100,
            "windowSecs": 900,
            "banMinutes": 60,
            "exemptLoopback": true,
        })
    );
    assert_eq!(payload["items"], json!([]));

    // Panel login policy validation.
    for invalid in [
        json!({
            "enabled": true,
            "progressiveEnabled": true,
            "exemptLoopback": true,
            "failureThreshold": 0,
            "baseBanMinutes": 5,
            "banScope": "panel",
        }),
        json!({
            "enabled": true,
            "progressiveEnabled": true,
            "exemptLoopback": true,
            "failureThreshold": 5,
            "baseBanMinutes": 1441,
            "banScope": "panel",
        }),
        json!({
            "enabled": true,
            "progressiveEnabled": true,
            "exemptLoopback": true,
            "failureThreshold": 5,
            "baseBanMinutes": 5,
            "banScope": "gateway",
        }),
    ] {
        let (status, _headers, body) = send(
            &server.router,
            json_request(
                Method::PUT,
                "/api/panel/security/bans/panel-policy",
                Some(&invalid),
                Some(&session.cookie),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body_json(&body)["error"], "invalid_input");
    }

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/panel-policy",
            Some(&json!({
                "enabled": true,
                "progressiveEnabled": true,
                "exemptLoopback": true,
                "failureThreshold": 2,
                "baseBanMinutes": 5,
                "banScope": "panel",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["panelLogin"]["failureThreshold"], json!(2));

    // Gateway policy validation and persistence.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/gateway-policy",
            Some(&json!({
                "enabled": true,
                "threshold": 0,
                "windowSecs": 900,
                "banMinutes": 60,
                "exemptLoopback": true,
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["error"], "invalid_input");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/gateway-policy",
            Some(&json!({
                "enabled": true,
                "threshold": 2,
                "windowSecs": 60,
                "banMinutes": 1,
                "exemptLoopback": true,
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(
        payload["gatewayApi"],
        json!({
            "enabled": true,
            "threshold": 2,
            "windowSecs": 60,
            "banMinutes": 1,
            "exemptLoopback": true,
        })
    );
    let stored = server
        .db
        .with_conn(|conn| db_get(conn, DbTable::Settings, "gateway_ip_bans"))
        .expect("read gateway ip bans settings")
        .expect("gateway_ip_bans row");
    let stored_state: ai_toolbox_lib::plugins::api_keys::PersistedGatewayIpBanState =
        serde_json::from_value(stored).expect("parse gateway_ip_bans");
    assert_eq!(stored_state.config.threshold, 2);
    assert_eq!(stored_state.config.window_secs, 60);

    let reloaded_panel_state =
        crate::security::PanelSecurityState::new(server.db.clone(), false, false, false);
    let saved_panel_policy = reloaded_panel_state.panel_login_brute_force_config();
    assert_eq!(saved_panel_policy.failure_threshold, 2);
    assert_eq!(saved_panel_policy.base_ban_minutes, 5);
    assert_eq!(saved_panel_policy.ban_scope, "panel");

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        500,
    )
    .expect("audit events");
    assert!(events.iter().any(|event| {
        event.event_type == "security.ip_ban_policy_updated"
            && event.actor.as_deref() == Some("admin")
            && event.target.as_deref() == Some("panel_login")
    }));
    assert!(events.iter().any(|event| {
        event.event_type == "security.ip_ban_policy_updated"
            && event.actor.as_deref() == Some("admin")
            && event.target.as_deref() == Some("gateway_api_key")
    }));

    // Progressive 3x escalation (5 -> 15 -> 45 -> ... capped at 1440 min)
    // inside the 24h escalation window.
    let security = server.state.security.clone();
    let escalating_ip: IpAddr = "198.51.100.77".parse().unwrap();
    let mut now = 1_000_000u64;
    for expected_secs in [300u64, 900, 2700, 8100, 24300, 72900, 86400] {
        assert!(security
            .record_panel_login_failure(escalating_ip, now, None)
            .is_none());
        let entry = security
            .record_panel_login_failure(escalating_ip, now, None)
            .expect("second failure triggers automatic ban");
        assert_eq!(entry.source.as_str(), "panel_login");
        assert_eq!(entry.scope.as_str(), "panel");
        assert_eq!(entry.failure_count, 2);
        assert!(!entry.permanent);
        assert_eq!(
            entry.expires_at.expect("expiresAt") - entry.banned_at,
            expected_secs
        );
        assert_eq!(entry.remaining_secs, Some(expected_secs));
        now += expected_secs + 1;
    }

    // A successful login clears the failure window and escalation level.
    let reset_ip: IpAddr = "198.51.100.78".parse().unwrap();
    let reset_now = 2_000_000u64;
    assert!(security
        .record_panel_login_failure(reset_ip, reset_now, None)
        .is_none());
    let first = security
        .record_panel_login_failure(reset_ip, reset_now, None)
        .expect("first ban");
    assert_eq!(first.expires_at.unwrap() - first.banned_at, 300);
    assert!(security
        .panel_login_retry_after(reset_ip, reset_now + 301)
        .is_none());
    match server
        .state
        .auth
        .login_at(reset_ip, "admin", "Passw0rd!", reset_now + 302)
        .unwrap()
    {
        LoginOutcome::Issued(_) => {}
        other => panic!("login after ban expiry should succeed: {other:?}"),
    }
    assert!(security
        .record_panel_login_failure(reset_ip, reset_now + 303, None)
        .is_none());
    let after_reset = security
        .record_panel_login_failure(reset_ip, reset_now + 303, None)
        .expect("second cycle ban");
    assert_eq!(
        after_reset.expires_at.unwrap() - after_reset.banned_at,
        300,
        "successful login must reset progressive escalation"
    );

    // HTTP auto ban from a non-loopback peer using the saved threshold=2 policy.
    let auto_ban_peer = "203.0.113.20:5000";
    for attempt in 0..2 {
        let (status, _headers, body) = send(
            &server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/login",
                    Some(&json!({"username": "admin", "password": "wrong-password"})),
                    None,
                ),
                auto_ban_peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "attempt {attempt}");
        assert_eq!(body_json(&body)["code"], "invalid_credentials");
    }
    let (status, headers, body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/login",
                Some(&json!({"username": "admin", "password": "Passw0rd!"})),
                None,
            ),
            auto_ban_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after"));
    assert_eq!(body_json(&body)["code"], "too_many_attempts");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::GET,
            "/api/panel/security/bans",
            None,
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    let auto_entry = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["ip"] == json!("203.0.113.20") && entry["source"] == json!("panel_login")
        })
        .expect("panel_login auto ban item");
    assert_eq!(auto_entry["scope"], json!("panel"));
    assert_eq!(auto_entry["permanent"], json!(false));
    assert_eq!(auto_entry["failureCount"], json!(2));
    assert!(auto_entry["expiresAt"].as_u64().is_some());
    assert!(auto_entry["remainingSecs"]
        .as_u64()
        .is_some_and(|secs| secs <= 300 && secs > 0));

    // Unauthenticated panel access from an auto-banned IP is blocked.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/api/panel/status")
                .body(Body::empty())
                .unwrap(),
            auto_ban_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_banned");

    // An authenticated administrator session is not locked out by an
    // automatic panel_login ban.
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/api/panel/status")
                .header(COOKIE, session.cookie.clone())
                .body(Body::empty())
                .unwrap(),
            auto_ban_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Unban the auto ban, log in successfully, then trigger a fresh ban: the
    // duration must return to the 5 minute base.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::DELETE,
            "/api/panel/security/bans",
            Some(&json!({"ip": "203.0.113.20", "source": "panel_login"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["removed"], json!(1));
    assert!(!payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["ip"] == json!("203.0.113.20")));

    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/login",
                Some(&json!({"username": "admin", "password": "Passw0rd!"})),
                None,
            ),
            auto_ban_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    for _ in 0..2 {
        let (status, _headers, _body) = send(
            &server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/login",
                    Some(&json!({"username": "admin", "password": "wrong-password"})),
                    None,
                ),
                auto_ban_peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::GET,
            "/api/panel/security/bans",
            None,
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    let auto_entry = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["ip"] == json!("203.0.113.20") && entry["source"] == json!("panel_login")
        })
        .expect("re-banned panel_login entry");
    assert_eq!(
        auto_entry["expiresAt"].as_u64().unwrap() - auto_entry["bannedAt"].as_u64().unwrap(),
        300,
        "unban + successful login must reset progressive escalation"
    );

    // Manual bans: invalid IP, self-lockout protection, loopback exemption.
    for (peer, target, expected_code, expected_message_part) in [
        (
            "203.0.113.30:5000",
            "203.0.113.30",
            "would_lock_out_current_ip",
            "lock out",
        ),
        (
            "203.0.113.30:5000",
            "127.0.0.1",
            "invalid_input",
            "Loopback",
        ),
        (
            "203.0.113.30:5000",
            "not-an-ip",
            "invalid_input",
            "Invalid IP",
        ),
    ] {
        let (status, _headers, body) = send(
            &server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/security/bans",
                    Some(&json!({"ip": target, "durationMinutes": 10, "reason": "test"})),
                    Some(&session.cookie),
                ),
                peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "target {target}");
        let payload = body_json(&body);
        assert_eq!(payload["error"], json!(expected_code), "target {target}");
        assert!(
            payload["message"]
                .as_str()
                .is_some_and(|message| message.contains(expected_message_part)),
            "unexpected message for {target}: {payload}"
        );
    }

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/security/bans",
            Some(&json!({
                "ip": "198.51.100.40",
                "durationMinutes": 30,
                "reason": "  suspicious client  ",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    let timed_entry = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["ip"] == json!("198.51.100.40"))
        .expect("timed manual ban");
    assert_eq!(timed_entry["source"], json!("manual"));
    assert_eq!(timed_entry["scope"], json!("all"));
    assert_eq!(timed_entry["reason"], json!("suspicious client"));
    assert_eq!(timed_entry["failureCount"], json!(0));
    assert_eq!(timed_entry["permanent"], json!(false));
    assert_eq!(
        timed_entry["expiresAt"].as_u64().unwrap() - timed_entry["bannedAt"].as_u64().unwrap(),
        1800
    );

    // Manual bans block even authenticated panel sessions from that IP.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/api/panel/status")
                .header(COOKIE, session.cookie.clone())
                .body(Body::empty())
                .unwrap(),
            "198.51.100.40:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_banned");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/security/bans",
            Some(&json!({"ip": "198.51.100.41"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    let permanent_entry = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["ip"] == json!("198.51.100.41"))
        .expect("permanent manual ban");
    assert_eq!(permanent_entry["source"], json!("manual"));
    assert_eq!(permanent_entry["scope"], json!("all"));
    assert_eq!(permanent_entry["permanent"], json!(true));
    assert!(permanent_entry["expiresAt"].is_null());
    assert!(permanent_entry["remainingSecs"].is_null());

    server
        .plugin_manager
        .api_keys()
        .add_manual_ip_ban(
            "198.51.100.50".parse().unwrap(),
            Some(45),
            Some("gateway manual".to_string()),
            "gateway",
        );
    server
        .plugin_manager
        .api_keys()
        .persist_ip_bans(&server.db)
        .expect("persist gateway manual ban");
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::GET,
            "/api/panel/security/bans",
            None,
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    let gateway_entry = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["ip"] == json!("198.51.100.50"))
        .expect("gateway manual entry");
    assert_eq!(gateway_entry["source"], json!("manual"));
    assert_eq!(gateway_entry["scope"], json!("gateway"));
    assert_eq!(gateway_entry["reason"], json!("gateway manual"));

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        500,
    )
    .expect("audit events");
    let manual_event = events
        .iter()
        .find(|event| {
            event.event_type == "security.ip_manual_banned"
                && event.target.as_deref() == Some("198.51.100.40")
        })
        .expect("manual ban audit");
    assert_eq!(manual_event.actor.as_deref(), Some("admin"));
    assert_eq!(manual_event.outcome, "success");
    let detail = manual_event.detail_json.as_ref().expect("detail");
    assert_eq!(detail["durationMinutes"], json!(30));
    assert_eq!(detail["permanent"], json!(false));
    assert_eq!(detail["reason"], json!("suspicious client"));

    // Restart persistence: fresh instances restore active panel + gateway bans.
    let reloaded_security =
        crate::security::PanelSecurityState::new(server.db.clone(), false, false, false);
    let reloaded_panel_bans = reloaded_security.list_panel_bans();
    assert_eq!(
        reloaded_security
            .panel_login_brute_force_config()
            .failure_threshold,
        2
    );
    for expected_ip in ["203.0.113.20", "198.51.100.40", "198.51.100.41"] {
        assert!(
            reloaded_panel_bans
                .iter()
                .any(|entry| entry.ip == expected_ip),
            "missing persisted panel ban for {expected_ip}: {reloaded_panel_bans:?}"
        );
    }
    assert!(!reloaded_panel_bans
        .iter()
        .any(|entry| entry.ip == "198.51.100.78"));
    let reloaded_gateway = ai_toolbox_lib::plugins::api_keys::ApiKeyRuntime::new();
    reloaded_gateway
        .load_ip_bans(&server.db)
        .expect("load gateway bans");
    assert_eq!(reloaded_gateway.get_ip_ban_policy().threshold, 2);
    assert!(reloaded_gateway.list_ip_bans().iter().any(|entry| {
        entry.ip == "198.51.100.50" && entry.source == "manual" && entry.scope == "gateway"
    }));

    // Single unban removes the matching panel ban and persists.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::DELETE,
            "/api/panel/security/bans",
            Some(&json!({"ip": "198.51.100.40", "source": "manual"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["removed"], json!(1));
    assert!(!payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["ip"] == json!("198.51.100.40")));
    let after_single_unban =
        crate::security::PanelSecurityState::new(server.db.clone(), false, false, false);
    assert!(!after_single_unban
        .list_panel_bans()
        .iter()
        .any(|entry| entry.ip == "198.51.100.40"));

    // Single unban removes a gateway ban (manual source covers both scopes).
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::DELETE,
            "/api/panel/security/bans",
            Some(&json!({"ip": "198.51.100.50", "source": "manual"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["removed"], json!(1));
    let reloaded_after_gateway_unban = ai_toolbox_lib::plugins::api_keys::ApiKeyRuntime::new();
    reloaded_after_gateway_unban
        .load_ip_bans(&server.db)
        .expect("reload gateway bans");
    let remaining_gateway_bans = reloaded_after_gateway_unban.list_ip_bans();
    assert!(remaining_gateway_bans
        .iter()
        .all(|entry| entry.ip != "198.51.100.50"));
    assert!(remaining_gateway_bans.iter().any(|entry| {
        entry.ip == "198.51.100.41" && entry.source == "manual"
    }));

    // Clear all removes panel + gateway bans together.
    server
        .plugin_manager
        .api_keys()
        .add_manual_ip_ban(
            "198.51.100.51".parse().unwrap(),
            None,
            Some("gw clear".to_string()),
            "gateway",
        );
    server
        .plugin_manager
        .api_keys()
        .persist_ip_bans(&server.db)
        .expect("persist gateway clear seed");
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::DELETE,
            "/api/panel/security/bans",
            Some(&json!({"all": true})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["removed"], json!(3));
    assert_eq!(payload["items"], json!([]));
    let cleared =
        crate::security::PanelSecurityState::new(server.db.clone(), false, false, false);
    assert!(cleared.list_panel_bans().is_empty());
    let cleared_gateway = ai_toolbox_lib::plugins::api_keys::ApiKeyRuntime::new();
    cleared_gateway
        .load_ip_bans(&server.db)
        .expect("load cleared gateway bans");
    assert!(cleared_gateway.list_ip_bans().is_empty());

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        500,
    )
    .expect("audit events");
    assert!(events.iter().any(|event| {
        event.event_type == "security.ip_ban_removed"
            && event.target.as_deref() == Some("198.51.100.40")
    }));
    assert!(events.iter().any(|event| {
        event.event_type == "security.ip_ban_removed"
            && event.target.as_deref() == Some("198.51.100.50")
    }));
    assert!(events.iter().any(|event| {
        event.event_type == "security.ip_ban_removed"
            && event.target.as_deref() == Some("all")
            && event
                .detail_json
                .as_ref()
                .and_then(|detail| detail["count"].as_u64())
                == Some(3)
    }));
}

#[tokio::test]
async fn panel_security_ip_ban_disable_env_bypasses_blocking() {
    let server = TestServer::start(TestServerOptions {
        ip_ban_disabled_by_env: true,
        ..Default::default()
    })
    .await;
    let session = setup_panel(&server).await;

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::GET,
            "/api/panel/security/bans",
            None,
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["disabledByEnv"], json!(true));
    assert_eq!(payload["items"], json!([]));

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/security/bans",
            Some(&json!({
                "ip": "198.51.100.60",
                "durationMinutes": 60,
                "reason": "env disabled test",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Bans remain listed but no longer block panel or gateway traffic.
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/api/panel/status")
                .body(Body::empty())
                .unwrap(),
            "198.51.100.60:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(server
        .state
        .security
        .check_panel_ban("198.51.100.60".parse().unwrap())
        .is_none());
    assert!(server
        .state
        .security
        .check_gateway_ban("198.51.100.60".parse().unwrap())
        .is_none());

    // Automatic login bans are not recorded while ban blocking is disabled.
    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/panel-policy",
            Some(&json!({
                "enabled": true,
                "progressiveEnabled": true,
                "exemptLoopback": true,
                "failureThreshold": 2,
                "baseBanMinutes": 5,
                "banScope": "panel",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let peer = "203.0.113.90:5000";
    for _ in 0..3 {
        let (status, _headers, _body) = send(
            &server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/login",
                    Some(&json!({"username": "admin", "password": "wrong-password"})),
                    None,
                ),
                peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/login",
                Some(&json!({"username": "admin", "password": "Passw0rd!"})),
                None,
            ),
            peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::GET,
            "/api/panel/security/bans",
            None,
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert!(!payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["ip"] == json!("203.0.113.90")));
}

#[tokio::test]
async fn panel_security_covers_oauth_route_with_ip_whitelist_and_entry_cookie() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    // Panel-scoped IP whitelist allowing only loopback.
    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/ip-whitelist",
            Some(&json!({
                "enabled": true,
                "exemptLoopback": false,
                "scope": "panel",
                "rules": [{"cidr": "127.0.0.1"}]
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // A non-whitelisted IP is rejected on the OAuth relay route.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/oauth/complete-url",
                Some(&json!({"callbackUrl": "http://127.0.0.1:1/auth/callback"})),
                Some(&session.cookie),
            ),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_not_allowed");

    // Enable the dedicated panel entry path.
    let (status, headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/panel-entry",
            Some(&json!({"enabled": true, "entryPath": "Entry-Path_01"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entry_cookie = cookie_pair(
        &set_cookie_with_prefix(&headers, "ai-toolbox-panel-entry=")
            .expect("panel entry Set-Cookie"),
    );

    // Loopback is allowed by the whitelist rule, but without the entry cookie
    // the OAuth relay route is hidden as 404.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/oauth/complete-url",
            Some(&json!({"callbackUrl": "http://127.0.0.1:1/auth/callback"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body_json(&body)["error"], "not_found");

    // With the entry cookie the request reaches the handler (missing
    // callbackUrl returns 400 invalid_request, not 403/404).
    let combined_cookie = format!("{}; {entry_cookie}", session.cookie);
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/oauth/complete-url",
            Some(&json!({})),
            Some(&combined_cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body_json(&body)["code"], "invalid_request");
}

#[tokio::test]
async fn panel_security_auto_login_ban_allows_valid_refresh_cookie() {
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;

    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/panel-policy",
            Some(&json!({
                "enabled": true,
                "progressiveEnabled": true,
                "exemptLoopback": true,
                "failureThreshold": 2,
                "baseBanMinutes": 5,
                "banScope": "panel",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let banned_peer = "203.0.113.21:5000";
    for _ in 0..2 {
        let (status, _headers, _body) = send(
            &server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/login",
                    Some(&json!({"username": "admin", "password": "wrong-password"})),
                    None,
                ),
                banned_peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    // The next login attempt from the banned IP hits the automatic ban.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/login",
                Some(&json!({"username": "admin", "password": "Passw0rd!"})),
                None,
            ),
            banned_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body_json(&body)["code"], "too_many_attempts");

    // The refresh cookie check is read-only: repeated probes never consume or
    // rotate the token.
    assert!(server
        .state
        .auth
        .has_valid_refresh_token(&session.refresh_token));
    assert!(server
        .state
        .auth
        .has_valid_refresh_token(&session.refresh_token));
    assert!(!server
        .state
        .auth
        .has_valid_refresh_token("not-a-real-refresh-token"));

    // Without a refresh cookie the auto ban still blocks the refresh route.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            json_request(Method::POST, "/api/panel/refresh", Some(&json!({})), None),
            banned_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_banned");

    // A fully invalid cookie (unknown access token + bogus refresh token) is
    // rejected by the ban middleware too.
    let bogus_cookie = "ai-toolbox-panel=stale-access-token.not-a-real-refresh";
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/refresh",
                Some(&json!({})),
                Some(bogus_cookie),
            ),
            banned_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_banned");

    // A valid refresh cookie renews the session even while the IP is banned.
    let (status, headers, body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/refresh",
                Some(&json!({})),
                Some(&session.cookie),
            ),
            banned_peer,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "refresh failed: {}",
        String::from_utf8_lossy(&body)
    );
    let payload = body_json(&body);
    assert_eq!(payload["ok"], json!(true));
    let refreshed = parse_panel_session(&headers);
    assert_ne!(refreshed.refresh_token, session.refresh_token);
    assert_ne!(refreshed.access_token, session.access_token);

    // The rotated refresh cookie keeps working for the next renewal.
    let (status, _headers, _body) = send(
        &server.router,
        with_peer(
            json_request(
                Method::POST,
                "/api/panel/refresh",
                Some(&json!({})),
                Some(&refreshed.cookie),
            ),
            banned_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Non-refresh panel routes remain blocked for unauthenticated requests.
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            request_builder(Method::GET, "/api/panel/status")
                .body(Body::empty())
                .unwrap(),
            banned_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body_json(&body)["error"], "ip_banned");
}

#[tokio::test]
async fn panel_manual_ban_mirrors_to_gateway_guard_and_unbans_by_source() {
    // Split-port deployment: the gateway listener only enforces its own
    // `IpBruteForceGuard`, so panel manual bans must be mirrored there.
    let server = TestServer::start(TestServerOptions {
        panel_port: Some(40001),
        gateway_port: Some(40002),
        ..Default::default()
    })
    .await;
    let session = setup_panel(&server).await;

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/security/bans",
            Some(&json!({
                "ip": "198.51.100.70",
                "durationMinutes": 15,
                "reason": "mirror me",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    let matching: Vec<_> = payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["ip"] == json!("198.51.100.70"))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "mirrored manual ban must not duplicate in the merged list: {payload}"
    );
    assert_eq!(matching[0]["source"], json!("manual"));

    let mirrored = server
        .plugin_manager
        .api_keys()
        .check_ip_banned("198.51.100.70".parse().unwrap())
        .expect("gateway guard mirrors the manual ban");
    assert_eq!(mirrored.source, "manual");
    assert_eq!(mirrored.scope, "all");
    assert_eq!(mirrored.reason.as_deref(), Some("mirror me"));
    assert_eq!(
        mirrored.expires_at.unwrap() - mirrored.banned_at,
        15 * 60
    );

    // The mirrored ban is persisted for restarts.
    let reloaded = ai_toolbox_lib::plugins::api_keys::ApiKeyRuntime::new();
    reloaded.load_ip_bans(&server.db).expect("reload gateway bans");
    assert!(reloaded.list_ip_bans().iter().any(|entry| {
        entry.ip == "198.51.100.70" && entry.source == "manual" && entry.scope == "all"
    }));

    // Unbanning the manual source removes both sides but counts one logical ban.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::DELETE,
            "/api/panel/security/bans",
            Some(&json!({"ip": "198.51.100.70", "source": "manual"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["removed"], json!(1));
    assert!(server
        .plugin_manager
        .api_keys()
        .check_ip_banned("198.51.100.70".parse().unwrap())
        .is_none());
    assert!(payload["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["ip"] != json!("198.51.100.70")));

    // Source isolation: a gateway `gateway_api_key` auto-ban for the same IP
    // survives unbanning a panel-only `manual` ban.
    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/gateway-policy",
            Some(&json!({
                "enabled": true,
                "threshold": 1,
                "windowSecs": 60,
                "banMinutes": 1,
                "exemptLoopback": true,
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let auto_ip: IpAddr = "198.51.100.71".parse().unwrap();
    let api_keys = server.plugin_manager.api_keys();
    assert!(api_keys.record_auth_failure(auto_ip).is_none());
    let auto_entry = api_keys.record_auth_failure(auto_ip).expect("auto ban");
    assert_eq!(auto_entry.source, "gateway_api_key");
    api_keys
        .persist_ip_bans(&server.db)
        .expect("persist auto ban");

    // Store a panel-only manual ban directly (simulating a panel record that
    // has no mirrored gateway copy).
    server
        .state
        .security
        .add_panel_manual_ban(
            "127.0.0.1".parse().unwrap(),
            "198.51.100.71",
            Some(15),
            Some("panel only"),
        )
        .expect("panel manual ban");

    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::DELETE,
            "/api/panel/security/bans",
            Some(&json!({"ip": "198.51.100.71", "source": "manual"})),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let payload = body_json(&body);
    assert_eq!(payload["removed"], json!(1));
    let remaining = server
        .plugin_manager
        .api_keys()
        .check_ip_banned(auto_ip)
        .expect("gateway_api_key auto ban must not be removed by a manual unban");
    assert_eq!(remaining.source, "gateway_api_key");
    let items = payload["items"].as_array().unwrap();
    assert!(items.iter().any(|entry| {
        entry["ip"] == json!("198.51.100.71")
            && entry["source"] == json!("gateway_api_key")
    }));
    assert!(!items.iter().any(|entry| {
        entry["ip"] == json!("198.51.100.71") && entry["source"] == json!("manual")
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_proxy_preauth_ban_expired_key_and_dynamic_body_limit() {
    let _lock = GLOBAL_STATE_LOCK.lock().await;
    let _guard = GlobalGatewayStateGuard;
    let server = TestServer::start(TestServerOptions::default()).await;
    let session = setup_panel(&server).await;
    set_internal_peer_secret(TEST_INTERNAL_PEER_SECRET.to_string());

    let mut persisted = gateway_settings::load_settings_from_sqlite_state(&server.db).unwrap();
    persisted.listen_host = "127.0.0.1".to_string();
    persisted.listen_port = 45678;
    gateway_settings::save_settings_to_sqlite_state(&server.db, persisted.clone()).unwrap();
    let start_status = {
        let gateway_state = server.app.state::<ProxyGatewayState>();
        let mut manager = gateway_state.manager.lock().unwrap();
        manager.set_server_listen_override("127.0.0.1", 0).unwrap();
        manager
            .start_with_context_and_app(
                persisted.clone(),
                server.db.clone(),
                ProxyGatewayPaths::new(server.data_dir.clone()),
                server.app.clone(),
            )
            .expect("start gateway with server override")
    };
    assert!(start_status.running);
    set_server_fail_closed(true);

    // Lower the gateway brute-force threshold through the panel API.
    let (status, _headers, body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/gateway-policy",
            Some(&json!({
                "enabled": true,
                "threshold": 2,
                "windowSecs": 60,
                "banMinutes": 1,
                "exemptLoopback": true,
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_json(&body)["gatewayApi"]["threshold"], json!(2));

    // An expired key is rejected with api_key_expired and never counted.
    let (_expired_record, expired_secret) = ai_toolbox_lib::plugins::api_keys::store::create_api_key(
        &server.db,
        ai_toolbox_lib::plugins::api_keys::types::CreatePluginApiKeyInput {
            name: "expired key".to_string(),
            expires_at: Some("2020-01-01T00:00:00Z".to_string()),
            enabled: Some(true),
            ..Default::default()
        },
    )
    .expect("create expired key");
    server
        .plugin_manager
        .api_keys()
        .refresh(&server.db)
        .expect("refresh plugin API keys");

    let request_body = r#"{"model":"m","messages":[]}"#;
    let expired_header = format!("Bearer {expired_secret}");
    let (status, _headers, body) = send(
        &server.router,
        with_peer(
            gateway_messages_request(Some(&expired_header), request_body),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body_json(&body)["error"], "api_key_expired");
    assert!(server.plugin_manager.api_keys().list_ip_bans().is_empty());

    // Invalid attempts beyond threshold=2 trigger a gateway ban; the expired
    // key above must not contribute a failure to this count.
    for attempt in 0..3 {
        let (status, _headers, body) = send(
            &server.router,
            with_peer(
                gateway_messages_request(
                    Some("Bearer sk-atb-not-a-real-key"),
                    request_body,
                ),
                "203.0.113.10:5000",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "attempt {attempt}");
        assert_eq!(body_json(&body)["error"], "invalid_api_key");
        let bans = server.plugin_manager.api_keys().list_ip_bans();
        if attempt < 2 {
            assert!(bans.is_empty(), "attempt {attempt} must not ban yet");
        } else {
            assert_eq!(bans.len(), 1, "third invalid attempt triggers ban");
        }
    }
    let bans = server.plugin_manager.api_keys().list_ip_bans();
    assert_eq!(bans.len(), 1);
    assert_eq!(bans[0].ip, "203.0.113.10");
    assert_eq!(bans[0].source.as_str(), "gateway_api_key");
    assert_eq!(bans[0].scope.as_str(), "gateway");
    assert_eq!(bans[0].failure_count, 3);

    // Subsequent requests hit the pre-auth ban check and answer 429 without
    // reading the body or forwarding to the internal gateway.
    let (status, headers, body) = send(
        &server.router,
        with_peer(
            gateway_messages_request(Some("Bearer sk-atb-not-a-real-key"), request_body),
            "203.0.113.10:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after"));
    let payload = body_json(&body);
    assert_eq!(payload["error"], "ip_temporarily_banned");
    assert_eq!(payload["source"], "gateway_api_key");
    assert_eq!(payload["scope"], "gateway");
    assert!(payload["retry_after_secs"]
        .as_u64()
        .is_some_and(|secs| secs > 0 && secs <= 60));

    let events = ai_toolbox_lib::db::security_audit::list_recent_security_audit_events(
        &server.db,
        200,
    )
    .expect("audit events");
    let ban_event = events
        .iter()
        .find(|event| event.event_type == "security.ip_brute_force_banned")
        .expect("brute force ban audit");
    assert_eq!(ban_event.client_ip.as_deref(), Some("203.0.113.10"));
    assert_eq!(ban_event.outcome, "blocked");
    let detail = ban_event.detail_json.as_ref().expect("detail");
    assert_eq!(detail["failureCount"], json!(3));
    assert_eq!(detail["banSecs"], json!(60));
    assert_eq!(detail["windowSecs"], json!(60));

    // Ban + policy were persisted to SQLite for restart recovery.
    let reloaded_gateway = ai_toolbox_lib::plugins::api_keys::ApiKeyRuntime::new();
    reloaded_gateway
        .load_ip_bans(&server.db)
        .expect("load gateway bans");
    assert_eq!(reloaded_gateway.get_ip_ban_policy().threshold, 2);
    assert!(reloaded_gateway.list_ip_bans().iter().any(|entry| {
        entry.ip == "203.0.113.10" && entry.source == "gateway_api_key"
    }));

    // A panel manual ban (scope all) blocks gateway traffic in pre-auth.
    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::POST,
            "/api/panel/security/bans",
            Some(&json!({
                "ip": "203.0.113.60",
                "durationMinutes": 30,
                "reason": "gateway block",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, headers, body) = send(
        &server.router,
        with_peer(
            gateway_messages_request(None, request_body),
            "203.0.113.60:5000",
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after"));
    let payload = body_json(&body);
    assert_eq!(payload["error"], "ip_temporarily_banned");
    assert_eq!(payload["source"], "manual");
    assert_eq!(payload["scope"], "all");

    // Automatic panel_login bans with banScope=all also block gateway traffic.
    let (status, _headers, _body) = send(
        &server.router,
        json_request(
            Method::PUT,
            "/api/panel/security/bans/panel-policy",
            Some(&json!({
                "enabled": true,
                "progressiveEnabled": true,
                "exemptLoopback": true,
                "failureThreshold": 2,
                "baseBanMinutes": 5,
                "banScope": "all",
            })),
            Some(&session.cookie),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let all_scope_peer = "203.0.113.70:5000";
    for _ in 0..2 {
        let (status, _headers, _body) = send(
            &server.router,
            with_peer(
                json_request(
                    Method::POST,
                    "/api/panel/login",
                    Some(&json!({"username": "admin", "password": "wrong-password"})),
                    None,
                ),
                all_scope_peer,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, headers, body) = send(
        &server.router,
        with_peer(
            gateway_messages_request(None, request_body),
            all_scope_peer,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key("retry-after"));
    let payload = body_json(&body);
    assert_eq!(payload["error"], "ip_temporarily_banned");
    assert_eq!(payload["source"], "panel_login");
    assert_eq!(payload["scope"], "all");

    // Hot update of max_request_body_mb applies to the proxy body buffer.
    let runtime_port = start_status.listen_port.expect("gateway listen port");
    {
        let gateway_state = server.app.state::<ProxyGatewayState>();
        let mut manager = gateway_state.manager.lock().unwrap();
        let mut updated = persisted.clone();
        updated.listen_host = start_status.listen_host.clone();
        updated.listen_port = runtime_port;
        updated.max_request_body_mb = 1;
        manager
            .update_runtime_settings(updated)
            .expect("update runtime body limit");
    }
    assert_eq!(
        server
            .app
            .state::<ProxyGatewayState>()
            .effective_max_request_body_bytes(),
        1024 * 1024
    );
    let oversized = vec![b'a'; 1024 * 1024 + 1024];
    let request = request_builder(Method::POST, "/anthropic/v1/messages")
        .header(CONTENT_TYPE, "application/json")
        .header(CONTENT_LENGTH, oversized.len().to_string())
        .body(Body::from(oversized))
        .unwrap();
    let (status, _headers, body) =
        send(&server.router, with_peer(request, "127.0.0.1:5000")).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body_json(&body)["code"], "payload_too_large");

    server.stop_gateway();
}
