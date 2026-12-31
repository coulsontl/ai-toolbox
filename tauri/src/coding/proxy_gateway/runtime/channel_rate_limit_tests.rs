//! End-to-end regressions for channel rate limiting across gateway forwarding,
//! model routing, per-credential scheduling, concurrency queues and TPM
//! write-back.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::StreamExt;
use rust_decimal::Decimal;
use serde_json::{json, Value};

use super::channel_rate_limit;
use super::http_io::{write_response, DebugHttpRequest, DebugHttpResponse};
use super::upstream::{route_request, route_request_with_options, GatewayRequestOptions};
use super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::types::{
    GatewayRequestLogFilters, GatewayStreamOutcome, ProxyGatewaySettings,
};
use crate::db::helpers::{db_create, db_put};
use crate::db::schema::{Cli, DbTable};
use crate::db::security_audit::sanitize_user_agent;
use crate::db::SqliteDbState;
use crate::plugins::api_keys::store::create_api_key;
use crate::plugins::api_keys::types::{
    ApiKeyAccessScope, ApiKeyRateLimitConfig, CreatePluginApiKeyInput,
};
use crate::plugins::channel_rate_limit::{
    account_subject_key, credential_subject_key, ChannelModelRateLimitRule, ChannelRateLimitConfig,
    ChannelRateLimitStatus, RateLimitScope, RateLimitWindowMode,
};
use crate::plugins::custom_channels::{self, CustomChannelCreateInput, CustomChannelModel};
use crate::plugins::gateway_bridge::{
    self, PluginAccountStrategy, PluginModelInfo, PluginProviderRow, PluginProviderRef,
};
use crate::plugins::model_router::{
    upsert_model_route, ModelRouteTargetInput, PluginModelRouteUpsertInput,
};
use crate::plugins::store;
use crate::plugins::PluginManager;

// ---- harness ---------------------------------------------------------------

fn setup() -> (tempfile::TempDir, SqliteDbState, GatewayRuntimeContext) {
    setup_with_paths(Vec::new(), |_| {})
}

fn setup_with_paths(
    rows: Vec<PluginProviderRow>,
    configure: impl FnOnce(&mut ProxyGatewaySettings),
) -> (tempfile::TempDir, SqliteDbState, GatewayRuntimeContext) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
    db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::Settings,
            "app",
            &json!({"proxy_mode": "direct"}),
        )
    })
    .expect("save app settings");
    let manager = PluginManager::new(db.clone(), dir.path().join("app-data"));
    manager.gateway().seed_provider_rows_for_test(rows);
    let mut settings = ProxyGatewaySettings {
        request_log_enabled: false,
        metrics_enabled: false,
        retry_interval_secs: 0,
        ..ProxyGatewaySettings::default()
    };
    configure(&mut settings);
    let paths = ProxyGatewayPaths::new(dir.path());
    let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths))
        .with_plugin_manager(manager);
    (dir, db, context)
}

fn manager(context: &GatewayRuntimeContext) -> &crate::plugins::PluginManagerState {
    context.plugin_manager.as_ref().expect("plugin manager")
}

fn channel_rate_limit_config(
    scope: RateLimitScope,
    configure: impl FnOnce(&mut ChannelRateLimitConfig),
) -> ChannelRateLimitConfig {
    let mut config = ChannelRateLimitConfig {
        scope,
        ..ChannelRateLimitConfig::default()
    };
    configure(&mut config);
    config
}

fn create_custom_channel(
    db: &SqliteDbState,
    base_url: &str,
    api_key: &str,
    rate_limit: Option<ChannelRateLimitConfig>,
) -> String {
    create_custom_channel_with_models(
        db,
        base_url,
        api_key,
        vec![("public-model", "vendor-model")],
        rate_limit,
    )
}

fn create_custom_channel_with_models(
    db: &SqliteDbState,
    base_url: &str,
    api_key: &str,
    models: Vec<(&str, &str)>,
    rate_limit: Option<ChannelRateLimitConfig>,
) -> String {
    create_custom_channel_configured(db, base_url, api_key, None, models, rate_limit)
}

fn create_custom_channel_configured(
    db: &SqliteDbState,
    base_url: &str,
    api_key: &str,
    key_strategy: Option<&str>,
    models: Vec<(&str, &str)>,
    rate_limit: Option<ChannelRateLimitConfig>,
) -> String {
    custom_channels::create_custom_channel(
        db,
        CustomChannelCreateInput {
            name: "Rate Limited Channel".to_string(),
            protocol: "openai-chat".to_string(),
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            key_strategy: key_strategy.map(str::to_string),
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: models
                .into_iter()
                .map(|(id, api_id)| CustomChannelModel {
                    id: id.to_string(),
                    name: String::new(),
                    api_id: api_id.to_string(),
                })
                .collect(),
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            enabled: None,
            remark: None,
            usage_query: None,
            proxy: None,
            rate_limit,
        },
    )
    .expect("create custom channel")
    .id
}

fn model_rate_limit_rule(
    model_ids: &[&str],
    configure: impl FnOnce(&mut ChannelModelRateLimitRule),
) -> ChannelModelRateLimitRule {
    let mut rule = ChannelModelRateLimitRule {
        model_ids: model_ids.iter().map(|id| (*id).to_string()).collect(),
        ..ChannelModelRateLimitRule::default()
    };
    configure(&mut rule);
    rule
}

fn target_for_custom_model(
    id: &str,
    channel_id: &str,
    model: &str,
    priority: i32,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        id: Some(id.to_string()),
        provider_id: channel_id.to_string(),
        target_model: model.to_string(),
        weight: Some(100),
        priority: Some(priority),
        ..ModelRouteTargetInput::default()
    }
}

fn provider_row(id: &str) -> PluginProviderRow {
    PluginProviderRow {
        id: id.to_string(),
        spec: format!("plugin-{id}"),
        name: format!("Channel {id}"),
        api: format!("https://{id}.example/v1"),
        npm: "@ai-sdk/openai-compatible".to_string(),
        models: vec![PluginModelInfo {
            id: "vendor-model".to_string(),
            name: "vendor-model".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            ..PluginModelInfo::default()
        }],
        ..PluginProviderRow::default()
    }
}

fn provider_row_with_api(id: &str, api: &str) -> PluginProviderRow {
    let mut row = provider_row(id);
    row.api = api.to_string();
    row
}

fn provider_row_with_vendor_model(
    id: &str,
    api: &str,
    public_model_id: &str,
    vendor_model_id: &str,
) -> PluginProviderRow {
    let mut row = provider_row(id);
    row.api = api.to_string();
    row.models = vec![PluginModelInfo {
        id: public_model_id.to_string(),
        name: public_model_id.to_string(),
        npm: "@ai-sdk/openai-compatible".to_string(),
        api_id: vendor_model_id.to_string(),
        ..PluginModelInfo::default()
    }];
    row
}

/// Reserve a local ephemeral port as this runtime's own listener address so a
/// plugin request fails fast at the self-loopback guard right after admission,
/// without starting the plugin host.
fn loopback_api_url() -> (std::net::SocketAddr, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("loopback address");
    drop(listener);
    (addr, format!("http://{addr}/v1"))
}

fn install_gateway_middleware(
    db: &SqliteDbState,
    manager: &crate::plugins::PluginManagerState,
    root: &std::path::Path,
    source: &str,
) {
    use crate::plugins::types::{InstalledPluginRecord, PluginKind};

    let directory = root.join("gateway-middleware-demo");
    std::fs::create_dir_all(&directory).expect("create middleware dir");
    std::fs::write(
        directory.join("package.json"),
        json!({
            "name": "gateway-middleware-demo",
            "magpie": {"middleware": "index.middleware.js"},
        })
        .to_string(),
    )
    .expect("write middleware package.json");
    std::fs::write(directory.join("index.middleware.js"), source)
        .expect("write middleware entry");
    store::upsert_installed_plugin(
        db,
        &InstalledPluginRecord {
            id: "gateway-middleware-demo".to_string(),
            spec: "gateway-middleware-demo".to_string(),
            package_name: "gateway-middleware-demo".to_string(),
            display_name: "Gateway Middleware".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Middleware,
            enabled: true,
            source_type: "local".to_string(),
            local_path: directory.to_string_lossy().to_string(),
            middleware_entry: "index.middleware.js".to_string(),
            ..InstalledPluginRecord::default()
        },
    )
    .expect("install middleware record");
    crate::host::async_runtime::block_on(manager.middleware().reload());
}

fn target_for_custom(
    id: &str,
    channel_id: &str,
    priority: i32,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        id: Some(id.to_string()),
        provider_id: channel_id.to_string(),
        target_model: "public-model".to_string(),
        weight: Some(100),
        priority: Some(priority),
        ..ModelRouteTargetInput::default()
    }
}

fn target_for_plugin_model(
    id: &str,
    provider_id: &str,
    plugin_spec: &str,
    model: &str,
    priority: i32,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        id: Some(id.to_string()),
        plugin_spec: Some(plugin_spec.to_string()),
        provider_id: provider_id.to_string(),
        target_model: model.to_string(),
        weight: Some(100),
        priority: Some(priority),
        ..ModelRouteTargetInput::default()
    }
}

fn install_route(
    db: &SqliteDbState,
    model_id: &str,
    strategy: &str,
    targets: Vec<ModelRouteTargetInput>,
) {
    let mut input = PluginModelRouteUpsertInput {
        model_id: model_id.to_string(),
        targets: Some(targets),
        ..PluginModelRouteUpsertInput::default()
    };
    input.load_balancer_strategy = Some(strategy.to_string());
    upsert_model_route(db, input).expect("install model route");
}

fn debug_request(method: &str, path: &str, body: &[u8]) -> DebugHttpRequest {
    DebugHttpRequest {
        id: 7,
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

fn chat_request(path: &str, model: &str, stream: bool) -> DebugHttpRequest {
    let body = serde_json::to_vec(&json!({
        "model": model,
        "stream": stream,
        "messages": [{"role": "user", "content": "hi"}],
    }))
    .expect("chat body");
    debug_request("POST", path, &body)
}

fn direct_chat_request(channel_id: &str, stream: bool) -> DebugHttpRequest {
    chat_request(
        &format!("/plugin/{channel_id}/v1/chat/completions"),
        "public-model",
        stream,
    )
}

fn model_router_request(stream: bool) -> DebugHttpRequest {
    chat_request(
        "/plugin/model-router/v1/chat/completions",
        "smart-model",
        stream,
    )
}

fn assert_local_rate_limit_response(response: &DebugHttpResponse, code: &str) {
    assert_eq!(
        response.status_code,
        429,
        "expected local 429, body: {}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.error_category.as_deref(), Some(code));
    assert!(response.rate_limit_rejection.is_some());
    let retry_after = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .map(|(_, value)| value.as_str())
        .expect("Retry-After header");
    assert!(
        retry_after.parse::<u64>().expect("numeric Retry-After") >= 1,
        "Retry-After must be positive: {retry_after}"
    );
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"]["code"], code);
    assert_eq!(body["error"]["type"], "rate_limit_error");
}

fn channel_status(
    context: &GatewayRuntimeContext,
    channel_id: &str,
    config: &ChannelRateLimitConfig,
) -> ChannelRateLimitStatus {
    manager(context)
        .rate_limiter()
        .get_channel_status(channel_id, Some(config), &[])
}

fn subject_concurrency_counts(
    context: &GatewayRuntimeContext,
    channel_id: &str,
    config: &ChannelRateLimitConfig,
    subjects: &[(String, Option<String>)],
    subject_key: &str,
) -> (u32, u32) {
    let status = manager(context).rate_limiter().get_channel_status(
        channel_id,
        Some(config),
        subjects,
    );
    let subject = status
        .subjects
        .iter()
        .find(|subject| subject.subject_key == subject_key)
        .expect("subject status");
    let concurrency = subject
        .concurrency
        .as_ref()
        .expect("subject concurrency status");
    (concurrency.in_flight, concurrency.waiting)
}

fn subject_rpm_current(
    context: &GatewayRuntimeContext,
    channel_id: &str,
    config: &ChannelRateLimitConfig,
    subjects: &[(String, Option<String>)],
    subject_key: &str,
) -> u64 {
    let status = manager(context).rate_limiter().get_channel_status(
        channel_id,
        Some(config),
        subjects,
    );
    status
        .subjects
        .iter()
        .find(|subject| subject.subject_key == subject_key)
        .and_then(|subject| subject.rpm.as_ref())
        .map(|rpm| rpm.current)
        .unwrap_or(0)
}

// ---- scripted HTTP upstream ------------------------------------------------

type MockReply = (String, Vec<(String, String)>, String);

fn mock_reply(status_line: &str, body: &str, headers: &[(&str, &str)]) -> MockReply {
    (
        status_line.to_string(),
        headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect(),
        body.to_string(),
    )
}

const CHAT_COMPLETION_OK_BODY: &str = r#"{"id":"chatcmpl-test","object":"chat.completion","created":1,"model":"public-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

const CHAT_COMPLETION_LARGE_USAGE_BODY: &str = r#"{"id":"chatcmpl-test","object":"chat.completion","created":1,"model":"public-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":60,"completion_tokens":60,"total_tokens":120}}"#;

const CHAT_STREAM_LARGE_USAGE_BODY: &str = concat!(
    "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":60,\"completion_tokens\":60,\"total_tokens\":120}}\n\n",
    "data: [DONE]\n\n"
);

const CHAT_STREAM_SMALL_USAGE_BODY: &str = concat!(
    "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
    "data: [DONE]\n\n"
);

fn header_end_index(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn read_http_request(stream: &mut std::net::TcpStream) -> Option<String> {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut header_end: Option<(usize, usize)> = None;
    loop {
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
        if header_end.is_none() {
            if let Some(end) = header_end_index(&request) {
                let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.trim() == "content-length" {
                            value.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                header_end = Some((end, length));
            }
        }
        if header_end.is_some_and(|(end, length)| request.len() >= end + length) {
            break;
        }
    }
    Some(String::from_utf8_lossy(&request).to_string())
}

fn write_http_reply(stream: &mut std::net::TcpStream, reply: &MockReply) {
    let (status_line, headers, body) = reply;
    let has_content_type = headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    let mut response = format!("HTTP/1.1 {status_line}\r\n");
    if !has_content_type {
        response.push_str("Content-Type: application/json\r\n");
    }
    response.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n",
        body.len()
    ));
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(body);
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Local HTTP upstream that records every request and replies in scripted
/// order, handling each connection on its own thread so concurrent gateway
/// requests can overlap.
fn spawn_scripted_chat_upstream(
    replies: Vec<MockReply>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    assert!(!replies.is_empty(), "at least one reply is required");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    let replies = Arc::new(replies);
    let reply_index = Arc::new(Mutex::new(0usize));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                return;
            };
            let sink = sink.clone();
            let replies = replies.clone();
            let reply_index = reply_index.clone();
            std::thread::spawn(move || {
                let Some(request) = read_http_request(&mut stream) else {
                    return;
                };
                sink.lock().unwrap().push(request);
                let reply = {
                    let mut index = reply_index.lock().unwrap();
                    let reply = replies[(*index).min(replies.len().saturating_sub(1))].clone();
                    *index += 1;
                    reply
                };
                write_http_reply(&mut stream, &reply);
            });
        }
    });
    (format!("http://{addr}"), captured)
}

struct ResponseGate {
    open: Mutex<bool>,
    condvar: Condvar,
}

impl ResponseGate {
    fn new() -> Self {
        Self {
            open: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.condvar.wait(open).unwrap();
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.condvar.notify_all();
    }
}

fn spawn_gated_chat_upstream(gate: Arc<ResponseGate>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                return;
            };
            let sink = sink.clone();
            let gate = gate.clone();
            std::thread::spawn(move || {
                let Some(request) = read_http_request(&mut stream) else {
                    return;
                };
                sink.lock().unwrap().push(request);
                gate.wait();
                write_http_reply(
                    &mut stream,
                    &mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
                );
            });
        }
    });
    (format!("http://{addr}"), captured)
}

/// Local upstream whose first connection writes SSE headers plus one chunk
/// and then stays silent until the gateway drops the upstream connection
/// (recording when that happens); later connections receive a normal complete
/// SSE reply.
fn spawn_silent_first_stream_upstream(
    first_chunk: &'static str,
    later_body: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>, Arc<Mutex<Option<Instant>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let closed_at = Arc::new(Mutex::new(None));
    let sink = captured.clone();
    let closed_sink = closed_at.clone();
    std::thread::spawn(move || {
        let mut first_connection = true;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                return;
            };
            let sink = sink.clone();
            let closed_sink = closed_sink.clone();
            let is_first = first_connection;
            first_connection = false;
            std::thread::spawn(move || {
                let Some(request) = read_http_request(&mut stream) else {
                    return;
                };
                sink.lock().unwrap().push(request);
                if is_first {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:X}\r\n{}\r\n",
                        first_chunk.len(),
                        first_chunk
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.flush();
                    // Hold the connection open until the gateway drops it.
                    let mut buffer = [0_u8; 64];
                    while stream.read(&mut buffer).is_ok_and(|read| read > 0) {}
                    *closed_sink.lock().unwrap() = Some(Instant::now());
                } else {
                    write_http_reply(
                        &mut stream,
                        &mock_reply(
                            "200 OK",
                            later_body,
                            &[("Content-Type", "text/event-stream")],
                        ),
                    );
                }
            });
        }
    });
    (format!("http://{addr}"), captured, closed_at)
}

fn scripted_ok_replies(count: usize) -> Vec<MockReply> {
    (0..count)
        .map(|_| mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]))
        .collect()
}

// ---- tests -----------------------------------------------------------------

#[test]
fn model_router_all_rate_limited_returns_local_429_with_retry_after() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(1);
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(1));
    let channel_id = create_custom_channel(&db, &base_url, "sk-primary", Some(config.clone()));
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target_for_custom("target-a", &channel_id, 0)],
    );
    manager(&context)
        .rate_limiter()
        .try_acquire_rate(&channel_id, "", &config)
        .expect("exhaust channel rpm");

    let response = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_local_rate_limit_response(&response, "channel_rpm_exhausted");
    assert!(
        captured.lock().unwrap().is_empty(),
        "a locally rate-limited route must not contact the upstream"
    );
}

#[test]
fn model_router_fails_over_from_rate_limited_primary_without_health_pollution() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |_| {});
    let primary_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(1);
    });
    let (primary_url, primary_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
    let (backup_url, backup_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
    let primary_id =
        create_custom_channel(&db, &primary_url, "sk-primary", Some(primary_config.clone()));
    let backup_id = create_custom_channel(&db, &backup_url, "sk-backup", None);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_for_custom("target-primary", &primary_id, 0),
            target_for_custom("target-backup", &backup_id, 1),
        ],
    );

    let first = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some(primary_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 1);
    assert!(backup_captured.lock().unwrap().is_empty());

    // The primary RPM bucket is now exhausted; the next request must fail
    // over to the backup without marking the primary unhealthy.
    let second = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_eq!(second.status_code, 200, "{:?}", second.body);
    assert_eq!(second.provider_id.as_deref(), Some(backup_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 1);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);
    assert!(
        context
            .health_items()
            .expect("health registry")
            .is_empty(),
        "local rate limiting must not cool down the primary channel"
    );
    assert_eq!(
        second.provider_attempts.len(),
        1,
        "the skipped primary target must not log an upstream failure attempt"
    );
    assert!(second.provider_attempts[0].success);

    // Once the local bucket is reset, the higher-priority primary is selected
    // again: no hidden cooldown or sticky penalty was left behind.
    manager(&context)
        .rate_limiter()
        .reset_channel(&primary_id, None)
        .expect("reset primary rate limit");
    let third = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_eq!(third.status_code, 200);
    assert_eq!(third.provider_id.as_deref(), Some(primary_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 2);
    assert!(
        channel_status(&context, &primary_id, &primary_config)
            .overall
            .expect("channel status")
            .rpm
            .expect("rpm status")
            .exhausted
    );
}

#[test]
fn direct_custom_channel_returns_local_429_for_rpm_rph_and_rpd() {
    for (label, expected_code, configure) in [
        (
            "rpm",
            "channel_rpm_exhausted",
            Box::new(|config: &mut ChannelRateLimitConfig| config.rpm = Some(1))
                as Box<dyn Fn(&mut ChannelRateLimitConfig)>,
        ),
        (
            "rph",
            "channel_rph_exhausted",
            Box::new(|config: &mut ChannelRateLimitConfig| {
                config.rph = Some(1);
                config.window_mode = RateLimitWindowMode::Fixed;
            }),
        ),
        (
            "rpd",
            "channel_rpd_exhausted",
            Box::new(|config: &mut ChannelRateLimitConfig| {
                config.rpd = Some(1);
                config.window_mode = RateLimitWindowMode::Fixed;
            }),
        ),
    ] {
        let (_dir, db, context) = setup();
        let config = channel_rate_limit_config(RateLimitScope::Channel, configure);
        let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
        let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config));
        let path = format!("/plugin/{channel_id}/v1/chat/completions");

        let first = crate::host::async_runtime::block_on(route_request(
            &chat_request(&path, "public-model", false),
            &context,
        ));
        assert_eq!(first.status_code, 200, "{label}: {:?}", first.body);

        let second = crate::host::async_runtime::block_on(route_request(
            &chat_request(&path, "public-model", false),
            &context,
        ));
        assert_local_rate_limit_response(&second, expected_code);
        assert_eq!(
            captured.lock().unwrap().len(),
            1,
            "{label}: local rejection must not contact upstream"
        );
    }
}

#[test]
fn per_credential_custom_channel_skips_exhausted_key_and_reports_all_exhausted() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(1);
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(3));
    let channel_id = create_custom_channel(
        &db,
        &base_url,
        "sk-key-a\nsk-key-b",
        Some(config.clone()),
    );
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    let second = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(second.status_code, 200, "{:?}", second.body);
    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].contains("Bearer sk-key-a") || requests[0].contains("Bearer sk-key-b"),
        "unexpected first key: {}",
        requests[0]
    );
    assert_ne!(
        requests[0]
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("authorization:")),
        requests[1]
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("authorization:")),
        "the second request must rotate to the other API key"
    );

    // Both keys have consumed their per-credential RPM.
    let third = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_local_rate_limit_response(&third, "channel_rpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 2);
    let key_a_exhausted = manager(&context)
        .rate_limiter()
        .evaluate_subject(&channel_id, &credential_subject_key("sk-key-a"), &config);
    let key_b_exhausted = manager(&context)
        .rate_limiter()
        .evaluate_subject(&channel_id, &credential_subject_key("sk-key-b"), &config);
    assert!(key_a_exhausted.exhausted);
    assert!(key_b_exhausted.exhausted);

    // A local rejection must not blacklist either key: resetting the counters
    // immediately allows traffic again.
    manager(&context)
        .rate_limiter()
        .reset_channel(&channel_id, None)
        .expect("reset channel rate limit");
    let fourth = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(fourth.status_code, 200, "{:?}", fourth.body);
    assert_eq!(captured.lock().unwrap().len(), 3);
}

fn seed_plugin_auth(manager: &crate::plugins::PluginManagerState, accounts: &[(&str, &str)]) {
    let paths = manager.paths();
    std::fs::create_dir_all(paths.root()).expect("create plugin data dir");
    let mut auth = serde_json::Map::new();
    for (account, key) in accounts {
        auth.insert(
            (*account).to_string(),
            json!({"type": "api", "key": key}),
        );
    }
    std::fs::write(
        paths.auth_path(),
        serde_json::to_vec(&Value::Object(auth)).expect("serialize auth"),
    )
    .expect("write plugin auth");
}

#[test]
fn per_credential_plugin_accounts_skip_exhausted_accounts() {
    let (_dir, db, context) = setup_with_paths(vec![provider_row("demo")], |_| {});
    let plugin_manager = manager(&context);
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a"), ("demo#2", "sk-b")]);
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(1);
    });
    store::set_provider_rate_limit(&db, "demo", Some(config.clone()))
        .expect("store provider rate limit");

    let limiter = Arc::clone(plugin_manager.rate_limiter());
    limiter
        .try_acquire_rate("demo", &account_subject_key("demo"), &config)
        .expect("exhaust account demo");

    let lease_slot = Arc::new(Mutex::new(None));
    let session = channel_rate_limit::PluginRateLimitSession::new(
        Arc::clone(&limiter),
        "demo".to_string(),
        config.clone(),
        Vec::new(),
        Arc::clone(&lease_slot),
    );
    let selected = crate::host::async_runtime::block_on(
        channel_rate_limit::select_and_admit_plugin_account(
            &session,
            PluginAccountStrategy::AutoRotate,
            "demo",
            &["demo".to_string(), "demo#2".to_string()],
        ),
    )
    .expect("select next non-exhausted account");
    assert_eq!(selected, "demo#2");
    assert!(
        limiter
            .evaluate_subject("demo", &account_subject_key("demo#2"), &config)
            .exhausted,
        "the selected account must have consumed its RPM"
    );
    drop(lease_slot);

    // Single strategy never rotates away from the pinned exhausted account.
    let single_slot = Arc::new(Mutex::new(None));
    let single_session = channel_rate_limit::PluginRateLimitSession::new(
        Arc::clone(&limiter),
        "demo".to_string(),
        config.clone(),
        Vec::new(),
        single_slot,
    );
    let single_error = crate::host::async_runtime::block_on(
        channel_rate_limit::select_and_admit_plugin_account(
            &single_session,
            PluginAccountStrategy::Single,
            "demo",
            &["demo".to_string(), "demo#2".to_string()],
        ),
    )
    .expect_err("single account strategy must reject an exhausted account");
    assert_eq!(single_error.error_code(), "channel_rpm_exhausted");

    // Every account exhausted returns the shortest local rejection.
    let all_slot = Arc::new(Mutex::new(None));
    let all_session = channel_rate_limit::PluginRateLimitSession::new(
        Arc::clone(&limiter),
        "demo".to_string(),
        config.clone(),
        Vec::new(),
        all_slot,
    );
    let all_error = crate::host::async_runtime::block_on(
        channel_rate_limit::select_and_admit_plugin_account(
            &all_session,
            PluginAccountStrategy::AutoRotate,
            "demo",
            &["demo".to_string(), "demo#2".to_string()],
        ),
    )
    .expect_err("all accounts exhausted");
    assert_eq!(all_error.error_code(), "channel_rpm_exhausted");
    assert!(all_error.retry_after_secs >= 1);

    // Accounts remain enabled and selectable: no upstream cooldown was applied.
    let reference = PluginProviderRef {
        plugin_spec: "plugin-demo".to_string(),
        provider_id: "demo".to_string(),
        account_key: None,
        account_strategy: PluginAccountStrategy::AutoRotate,
    };
    let fallback = gateway_bridge::select_plugin_account_with_session(
        plugin_manager,
        &reference,
        None,
    );
    assert!(
        fallback == "demo" || fallback == "demo#2",
        "accounts must not be blacklisted after local rate limiting: {fallback}"
    );
    assert_eq!(
        gateway_bridge::enabled_accounts(plugin_manager, "demo")
            .expect("enabled accounts")
            .len(),
        2
    );
}

#[test]
fn plugin_channel_direct_route_returns_local_429_before_host_send() {
    let (_dir, db, context) = setup_with_paths(vec![provider_row("demo")], |_| {});
    let plugin_manager = manager(&context);
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a")]);
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(1);
    });
    store::set_provider_rate_limit(&db, "demo", Some(config.clone()))
        .expect("store provider rate limit");
    plugin_manager
        .rate_limiter()
        .try_acquire_rate("demo", "", &config)
        .expect("exhaust channel rpm");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request("/plugin/demo/v1/chat/completions", "vendor-model", false),
        &context,
    ));
    assert_local_rate_limit_response(&response, "channel_rpm_exhausted");
    assert_eq!(response.provider_id.as_deref(), Some("demo"));
}

#[tokio::test]
async fn concurrency_queue_waits_one_and_rejects_queue_full_without_consuming_rpm() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(2);
        config.max_concurrent = Some(1);
        config.queue_size = Some(1);
    });
    let gate = Arc::new(ResponseGate::new());
    let (base_url, captured) = spawn_gated_chat_upstream(gate.clone());
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config.clone()));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let request_one = chat_request(&path, "public-model", false);
    let context_one = context.clone();
    let task_one = tokio::spawn(async move {
        route_request(&request_one, &context_one).await
    });

    // Wait until the first request holds the single concurrency slot.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = channel_status(&context, &channel_id, &config);
        if status
            .overall
            .as_ref()
            .and_then(|overall| overall.concurrency.as_ref())
            .is_some_and(|concurrency| concurrency.in_flight == 1)
        {
            break;
        }
        assert!(Instant::now() < deadline, "first request never acquired the slot");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Wait until the first upstream call has actually been received (and is
    // parked on the response gate).
    let deadline = Instant::now() + Duration::from_secs(5);
    while captured.lock().unwrap().len() < 1 {
        assert!(Instant::now() < deadline, "first upstream request never arrived");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let request_two = chat_request(&path, "public-model", false);
    let context_two = context.clone();
    let task_two = tokio::spawn(async move {
        route_request(&request_two, &context_two).await
    });

    // Wait until the second request is queued behind the first.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = channel_status(&context, &channel_id, &config);
        if status
            .overall
            .as_ref()
            .and_then(|overall| overall.concurrency.as_ref())
            .is_some_and(|concurrency| concurrency.waiting == 1)
        {
            break;
        }
        assert!(Instant::now() < deadline, "second request never entered the queue");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // The third request sees a full queue and is rejected locally before any
    // RPM/RPH/RPD counter is consumed.
    let third = route_request(
        &chat_request(&path, "public-model", false),
        &context,
    )
    .await;
    assert_local_rate_limit_response(&third, "channel_queue_full");
    let status_after_third = channel_status(&context, &channel_id, &config);
    let overall = status_after_third.overall.expect("channel overall status");
    assert_eq!(
        overall.rpm.expect("rpm status").current,
        1,
        "the queue-full rejection must not consume an RPM slot"
    );
    assert_eq!(captured.lock().unwrap().len(), 1);

    gate.release();
    let first = task_one.await.expect("first request task");
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    // The non-streaming response still owns the concurrency permit.
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .concurrency
            .expect("concurrency")
            .in_flight,
        1
    );
    drop(first);

    let second = task_two.await.expect("second request task");
    assert_eq!(second.status_code, 200, "{:?}", second.body);
    drop(second);
    let final_status = channel_status(&context, &channel_id, &config);
    let final_overall = final_status.overall.expect("overall");
    assert_eq!(final_overall.concurrency.expect("concurrency").in_flight, 0);
    assert_eq!(final_overall.rpm.expect("rpm").current, 2);
    assert_eq!(captured.lock().unwrap().len(), 2);

    let fourth = route_request(
        &chat_request(&path, "public-model", false),
        &context,
    )
    .await;
    assert_local_rate_limit_response(&fourth, "channel_rpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn streaming_response_holds_concurrency_permit_until_stream_end_or_drop() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(10);
        config.max_concurrent = Some(1);
    });
    let sse_body = concat!(
        "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\n",
        "data: [DONE]\n\n"
    );
    let (base_url, _captured) = spawn_scripted_chat_upstream(vec![
        mock_reply(
            "200 OK",
            sse_body,
            &[("Content-Type", "text/event-stream")],
        ),
        mock_reply(
            "200 OK",
            sse_body,
            &[("Content-Type", "text/event-stream")],
        ),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config.clone()));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let mut response = route_request(&chat_request(&path, "public-model", true), &context).await;
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert!(response.is_streaming);
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .concurrency
            .expect("concurrency")
            .in_flight,
        1,
        "a streaming response must hold the concurrency permit after headers"
    );

    // Reading the stream to its natural end releases the permit.
    let mut stream = response.body_stream.take().expect("stream body");
    while let Some(chunk) = stream.next().await {
        chunk.expect("stream chunk");
    }
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .concurrency
            .expect("concurrency")
            .in_flight,
        0,
        "stream completion must release the concurrency permit"
    );

    // Dropping the response mid-stream also releases the permit.
    let response = route_request(&chat_request(&path, "public-model", true), &context).await;
    assert_eq!(response.status_code, 200);
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .concurrency
            .expect("concurrency")
            .in_flight,
        1
    );
    drop(response);
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .concurrency
            .expect("concurrency")
            .in_flight,
        0
    );
}

#[test]
fn tpm_write_back_rejects_next_request_with_channel_tpm_exhausted() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.tpm = Some(100);
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_COMPLETION_LARGE_USAGE_BODY,
        &[],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config.clone()));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    let tpm_status = channel_status(&context, &channel_id, &config)
        .overall
        .expect("overall")
        .tpm
        .expect("tpm status");
    assert_eq!(tpm_status.current, 120);

    let second = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_local_rate_limit_response(&second, "channel_tpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn streaming_tpm_write_back_uses_usage_parsed_while_streaming() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.tpm = Some(100);
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_STREAM_LARGE_USAGE_BODY,
        &[("Content-Type", "text/event-stream")],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config.clone()));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let mut response = route_request(&chat_request(&path, "public-model", true), &context).await;
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert!(response.is_streaming);
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .tpm
            .expect("tpm status")
            .current,
        0,
        "streaming usage is not known before the body is written"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("loopback addr");
    let client = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect loopback");
    let (mut server, _) = listener.accept().await.expect("accept loopback");
    let reader = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut client = client;
        let mut collected = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match client.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => collected.extend_from_slice(&buffer[..read]),
            }
        }
        collected
    });
    let settings = context.settings_snapshot();
    write_response(&mut server, &mut response, Instant::now(), &settings)
        .await
        .expect("write streaming response");
    drop(server);
    let written = reader.await.expect("reader task");
    assert!(
        String::from_utf8_lossy(&written).contains("[DONE]"),
        "the SSE body must be forwarded"
    );
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .tpm
            .expect("tpm status")
            .current,
        120,
        "streaming usage must be written back when the stream ends"
    );

    let second = route_request(&chat_request(&path, "public-model", false), &context).await;
    assert_local_rate_limit_response(&second, "channel_tpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn connectivity_test_and_models_listing_do_not_consume_rate_limit_counts() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(1);
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(4));
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config.clone()));
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target_for_custom("target-a", &channel_id, 0)],
    );

    // `/models` listing is read-only and must not touch the rate limiter.
    let models = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/plugin/model-router/v1/models", b""),
        &context,
    ));
    assert_eq!(models.status_code, 200, "{:?}", models.body);
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .rpm
            .expect("rpm")
            .current,
        0
    );

    // Connectivity-test options pin a provider and disable health mutation;
    // they are exempt from admission.
    let connectivity_options = GatewayRequestOptions {
        provider_override_id: Some(channel_id.clone()),
        disable_health_mutation: true,
        ..GatewayRequestOptions::default()
    };
    for _ in 0..2 {
        let probe = crate::host::async_runtime::block_on(route_request_with_options(
            &direct_chat_request(&channel_id, false),
            &context,
            &connectivity_options,
        ));
        assert_eq!(probe.status_code, 200, "{:?}", probe.body);
    }
    assert_eq!(
        channel_status(&context, &channel_id, &config)
            .overall
            .expect("overall")
            .rpm
            .expect("rpm")
            .current,
        0,
        "connectivity tests must not consume RPM"
    );
    assert_eq!(captured.lock().unwrap().len(), 2);

    // Real inference still consumes the single RPM slot and then rejects.
    let first = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    let second = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_local_rate_limit_response(&second, "channel_rpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 3);
}

// ---- layered per-model rate limits ----------------------------------------

#[test]
fn model_rule_limits_one_model_without_blocking_sibling_model() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.model_rules = vec![model_rate_limit_rule(&["public-a"], |rule| {
            rule.rpm = Some(1);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
    let channel_id = create_custom_channel_with_models(
        &db,
        &base_url,
        "sk-test",
        vec![("public-a", "vendor-a"), ("public-b", "vendor-b")],
        Some(config.clone()),
    );
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-a", false),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);

    let second = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-a", false),
        &context,
    ));
    assert_local_rate_limit_response(&second, "channel_rpm_exhausted");
    let body: Value = serde_json::from_slice(&second.body).expect("json body");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Model 'public-a'"),
        "rejection must identify the model layer: {}",
        body["error"]["message"]
    );
    assert_eq!(captured.lock().unwrap().len(), 1);

    // Model B shares the channel but not the model rule bucket.
    let third = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-b", false),
        &context,
    ));
    assert_eq!(third.status_code, 200, "{:?}", third.body);
    assert_eq!(captured.lock().unwrap().len(), 2);

    let status = channel_status(&context, &channel_id, &config);
    assert!(status.overall.is_none());
    assert_eq!(status.models.len(), 1);
    assert_eq!(status.models[0].model_id, "public-a");
    assert!(status.models[0].exhausted);
    assert_eq!(
        status.models[0]
            .overall
            .as_ref()
            .expect("model overall")
            .rpm
            .as_ref()
            .expect("model rpm")
            .current,
        1
    );
    assert!(
        status.exhausted,
        "all model rules exhausted without channel defaults"
    );
}

#[test]
fn model_router_fails_over_when_model_rule_exhausted_and_keeps_other_model_primary() {
    let (_dir, db, context) = setup();
    let primary_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.model_rules = vec![model_rate_limit_rule(&["public-a"], |rule| {
            rule.rpm = Some(1);
        })];
    });
    let (primary_url, primary_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(3));
    let (backup_url, backup_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(3));
    let primary_id = create_custom_channel_with_models(
        &db,
        &primary_url,
        "sk-primary",
        vec![("public-a", "vendor-a"), ("public-b", "vendor-b")],
        Some(primary_config.clone()),
    );
    let backup_id = create_custom_channel_with_models(
        &db,
        &backup_url,
        "sk-backup",
        vec![("public-a", "vendor-a"), ("public-b", "vendor-b")],
        None,
    );
    install_route(
        &db,
        "smart-a",
        "failover",
        vec![
            target_for_custom_model("target-primary-a", &primary_id, "public-a", 0),
            target_for_custom_model("target-backup-a", &backup_id, "public-a", 1),
        ],
    );
    install_route(
        &db,
        "smart-b",
        "failover",
        vec![
            target_for_custom_model("target-primary-b", &primary_id, "public-b", 0),
            target_for_custom_model("target-backup-b", &backup_id, "public-b", 1),
        ],
    );
    let router_path = "/plugin/model-router/v1/chat/completions";

    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-a", false),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(first.provider_id.as_deref(), Some(primary_id.as_str()));

    // Primary's model-A rule is exhausted: fail over to backup for model A.
    let second = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-a", false),
        &context,
    ));
    assert_eq!(second.status_code, 200, "{:?}", second.body);
    assert_eq!(second.provider_id.as_deref(), Some(backup_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 1);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);

    // Model B is unaffected by the model-A rule and still prefers primary.
    let third = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-b", false),
        &context,
    ));
    assert_eq!(third.status_code, 200, "{:?}", third.body);
    assert_eq!(third.provider_id.as_deref(), Some(primary_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 2);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);
}

#[test]
fn layered_channel_and_model_rph_limits_share_channel_quota_atomically() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.window_mode = RateLimitWindowMode::Fixed;
        config.rph = Some(5);
        config.model_rules = vec![model_rate_limit_rule(&["public-a"], |rule| {
            rule.window_mode = RateLimitWindowMode::Fixed;
            rule.rph = Some(2);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(6));
    let channel_id = create_custom_channel_with_models(
        &db,
        &base_url,
        "sk-test",
        vec![("public-a", "vendor-a"), ("public-b", "vendor-b")],
        Some(config.clone()),
    );
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    for _ in 0..2 {
        let response = crate::host::async_runtime::block_on(route_request(
            &chat_request(&path, "public-a", false),
            &context,
        ));
        assert_eq!(response.status_code, 200, "{:?}", response.body);
    }
    // Model A is rejected by its model layer and must not consume the channel
    // default quota.
    let rejected_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-a", false),
        &context,
    ));
    assert_local_rate_limit_response(&rejected_a, "channel_rph_exhausted");
    let status_after_a = channel_status(&context, &channel_id, &config);
    assert_eq!(
        status_after_a
            .overall
            .as_ref()
            .expect("channel overall")
            .rph
            .as_ref()
            .expect("channel rph")
            .current,
        2,
        "a model-layer rejection must not consume the channel default bucket"
    );
    assert_eq!(captured.lock().unwrap().len(), 2);

    // Model B can use the remaining 3 channel default slots.
    for _ in 0..3 {
        let response = crate::host::async_runtime::block_on(route_request(
            &chat_request(&path, "public-b", false),
            &context,
        ));
        assert_eq!(response.status_code, 200, "{:?}", response.body);
    }
    let rejected_b = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-b", false),
        &context,
    ));
    assert_local_rate_limit_response(&rejected_b, "channel_rph_exhausted");
    let body: Value = serde_json::from_slice(&rejected_b.body).expect("json body");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Channel RPH"),
        "channel-layer rejection must identify the channel layer: {}",
        body["error"]["message"]
    );
    assert_eq!(captured.lock().unwrap().len(), 5);
    let status = channel_status(&context, &channel_id, &config);
    assert_eq!(
        status
            .overall
            .as_ref()
            .expect("channel overall")
            .rph
            .as_ref()
            .expect("channel rph")
            .current,
        5
    );
    assert!(status.models[0].exhausted);
}

#[test]
fn per_credential_model_rule_rotates_custom_keys_and_keeps_key_one_for_other_model() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.model_rules = vec![model_rate_limit_rule(&["public-a"], |rule| {
            rule.scope = RateLimitScope::PerCredential;
            rule.rpm = Some(1);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(4));
    let channel_id = create_custom_channel_with_models(
        &db,
        &base_url,
        "sk-key-a\nsk-key-b",
        vec![("public-a", "vendor-a"), ("public-b", "vendor-b")],
        Some(config.clone()),
    );
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    for _ in 0..2 {
        let response = crate::host::async_runtime::block_on(route_request(
            &chat_request(&path, "public-a", false),
            &context,
        ));
        assert_eq!(response.status_code, 200, "{:?}", response.body);
    }
    let requests = captured.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let first_auth = requests[0]
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
        .expect("first authorization header");
    let second_auth = requests[1]
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
        .expect("second authorization header");
    assert_ne!(
        first_auth, second_auth,
        "the second model-A request must rotate to the other API key"
    );

    // Both keys have exhausted their model-A bucket.
    let rejected = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-a", false),
        &context,
    ));
    assert_local_rate_limit_response(&rejected, "channel_rpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 2);

    // Model B is not covered by the model rule and still works.
    let model_b = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-b", false),
        &context,
    ));
    assert_eq!(model_b.status_code, 200, "{:?}", model_b.body);
    assert_eq!(captured.lock().unwrap().len(), 3);

    // Key 1 remains admissible for model B even though its model-A bucket is
    // exhausted.
    let limiter = Arc::clone(manager(&context).rate_limiter());
    let lease_slot = Arc::new(Mutex::new(None));
    let session = channel_rate_limit::CustomRateLimitSession::new(
        limiter,
        channel_id,
        config,
        vec!["public-b".to_string()],
        lease_slot,
    );
    let selected = crate::host::async_runtime::block_on(channel_rate_limit::admit_custom_key(
        &session,
        &["sk-key-a".to_string(), "sk-key-b".to_string()],
    ))
    .expect("key 1 must still serve model B");
    assert_eq!(selected, "sk-key-a");
}

#[test]
fn per_credential_model_rule_rotates_plugin_accounts_and_keeps_first_for_other_model() {
    let (_dir, db, context) = setup_with_paths(vec![provider_row("demo")], |_| {});
    let plugin_manager = manager(&context);
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a"), ("demo#2", "sk-b")]);
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.model_rules = vec![model_rate_limit_rule(&["vendor-model"], |rule| {
            rule.scope = RateLimitScope::PerCredential;
            rule.rpm = Some(1);
        })];
    });
    store::set_provider_rate_limit(&db, "demo", Some(config.clone()))
        .expect("store provider rate limit");
    let limiter = Arc::clone(plugin_manager.rate_limiter());
    let admit = |preferred: &str, candidates: &[String]| {
        let lease_slot = Arc::new(Mutex::new(None));
        let session = channel_rate_limit::PluginRateLimitSession::new(
            Arc::clone(&limiter),
            "demo".to_string(),
            config.clone(),
            candidates.to_vec(),
            lease_slot,
        );
        crate::host::async_runtime::block_on(
            channel_rate_limit::select_and_admit_plugin_account(
                &session,
                PluginAccountStrategy::AutoRotate,
                preferred,
                &["demo".to_string(), "demo#2".to_string()],
            ),
        )
    };
    let model_a_candidates = vec!["vendor-model".to_string()];
    let first = admit("demo", &model_a_candidates).expect("first account admitted");
    assert_eq!(first, "demo");
    let second = admit("demo", &model_a_candidates).expect("second account admitted");
    assert_eq!(second, "demo#2");
    let rejected = admit("demo", &model_a_candidates).expect_err("both accounts exhausted");
    assert_eq!(rejected.error_code(), "channel_rpm_exhausted");

    // Account 1 still serves a model that has no matching per-credential rule.
    let model_b_candidates = vec!["other-model".to_string()];
    let model_b = admit("demo", &model_b_candidates).expect("first account still serves model B");
    assert_eq!(model_b, "demo");
}

#[test]
fn layered_tpm_write_back_records_both_channel_and_model_buckets() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.tpm = Some(200);
        config.model_rules = vec![model_rate_limit_rule(&["public-model"], |rule| {
            rule.tpm = Some(100);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_COMPLETION_LARGE_USAGE_BODY,
        &[],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config.clone()));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    let status = channel_status(&context, &channel_id, &config);
    assert_eq!(
        status
            .overall
            .as_ref()
            .expect("channel overall")
            .tpm
            .as_ref()
            .expect("channel tpm")
            .current,
        120
    );
    assert_eq!(
        status.models[0]
            .overall
            .as_ref()
            .expect("model overall")
            .tpm
            .as_ref()
            .expect("model tpm")
            .current,
        120
    );

    // The model TPM bucket is exhausted even though the channel default bucket
    // still has capacity.
    let second = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_local_rate_limit_response(&second, "channel_tpm_exhausted");
    let body: Value = serde_json::from_slice(&second.body).expect("json body");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Model 'public-model'"),
        "rejection must identify the model layer: {}",
        body["error"]["message"]
    );
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn custom_channel_model_removal_keeps_model_rate_limit_rules_without_error() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(10);
        config.model_rules = vec![model_rate_limit_rule(&["public-a"], |rule| {
            rule.rpm = Some(1);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(3));
    let channel_id = create_custom_channel_with_models(
        &db,
        &base_url,
        "sk-test",
        vec![("public-a", "vendor-a"), ("public-b", "vendor-b")],
        Some(config),
    );

    // Removing a model from the channel list must not fail and must not drop
    // the soft-bound model rate limit rule.
    let removal: custom_channels::CustomChannelUpdateInput = serde_json::from_value(json!({
        "id": channel_id,
        "models": [{"id": "public-b", "apiId": "vendor-b"}],
    }))
    .expect("removal update input");
    let updated = custom_channels::update_custom_channel(&db, removal)
        .expect("model removal must not fail because of rate limit rules");
    let kept_rate_limit = updated.rate_limit.clone().expect("rate limit kept");
    assert_eq!(kept_rate_limit.model_rules.len(), 1);
    assert_eq!(
        kept_rate_limit.model_rules[0].model_ids,
        vec!["public-a".to_string()]
    );
    assert_eq!(kept_rate_limit.model_rules[0].rpm, Some(1));
    manager(&context)
        .rate_limiter()
        .sync_channel_config(&updated.id, updated.rate_limit.as_ref());
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let sibling = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-b", false),
        &context,
    ));
    assert_eq!(sibling.status_code, 200, "{:?}", sibling.body);
    assert_eq!(captured.lock().unwrap().len(), 1);
    let status = channel_status(&context, &channel_id, &kept_rate_limit);
    assert_eq!(status.models.len(), 1);
    assert_eq!(status.models[0].model_id, "public-a");
    assert!(!status.models[0].exhausted);

    // Re-adding the model re-activates the preserved rule.
    let readd: custom_channels::CustomChannelUpdateInput = serde_json::from_value(json!({
        "id": channel_id,
        "models": [
            {"id": "public-b", "apiId": "vendor-b"},
            {"id": "public-a", "apiId": "vendor-a"},
        ],
    }))
    .expect("re-add update input");
    custom_channels::update_custom_channel(&db, readd).expect("re-add model");
    let first_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-a", false),
        &context,
    ));
    assert_eq!(first_a.status_code, 200, "{:?}", first_a.body);
    let second_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-a", false),
        &context,
    ));
    assert_local_rate_limit_response(&second_a, "channel_rpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 2);
}

#[test]
fn multi_model_rule_isolates_quota_per_model() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.window_mode = RateLimitWindowMode::Sliding;
        config.model_rules = vec![model_rate_limit_rule(&["model-a", "model-b"], |rule| {
            rule.window_mode = RateLimitWindowMode::Sliding;
            rule.rph = Some(1);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(4));
    let channel_id = create_custom_channel_with_models(
        &db,
        &base_url,
        "sk-test",
        vec![("model-a", "vendor-a"), ("model-b", "vendor-b")],
        Some(config.clone()),
    );
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "model-a", false),
        &context,
    ));
    assert_eq!(first_a.status_code, 200, "{:?}", first_a.body);

    let second_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "model-a", false),
        &context,
    ));
    assert_local_rate_limit_response(&second_a, "channel_rph_exhausted");
    let body: Value = serde_json::from_slice(&second_a.body).expect("json body");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Model 'model-a'"),
        "rejection must identify model-a: {}",
        body["error"]["message"]
    );
    assert_eq!(captured.lock().unwrap().len(), 1);

    // Model B shares the rule parameters but has its own independent quota.
    let first_b = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "model-b", false),
        &context,
    ));
    assert_eq!(first_b.status_code, 200, "{:?}", first_b.body);
    assert_eq!(captured.lock().unwrap().len(), 2);

    let second_b = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "model-b", false),
        &context,
    ));
    assert_local_rate_limit_response(&second_b, "channel_rph_exhausted");
    let body: Value = serde_json::from_slice(&second_b.body).expect("json body");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("Model 'model-b'"),
        "rejection must identify model-b: {}",
        body["error"]["message"]
    );
    assert_eq!(captured.lock().unwrap().len(), 2);

    let status = channel_status(&context, &channel_id, &config);
    assert_eq!(status.models.len(), 2);
    assert_eq!(status.models[0].model_id, "model-a");
    assert!(status.models[0].exhausted);
    assert_eq!(
        status.models[0]
            .overall
            .as_ref()
            .expect("model-a overall")
            .rph
            .as_ref()
            .expect("model-a rph")
            .current,
        1
    );
    assert_eq!(status.models[1].model_id, "model-b");
    assert!(status.models[1].exhausted);
    assert_eq!(
        status.models[1]
            .overall
            .as_ref()
            .expect("model-b overall")
            .rph
            .as_ref()
            .expect("model-b rph")
            .current,
        1
    );
}

#[test]
fn model_router_failover_is_per_model_for_multi_model_rule() {
    let (_dir, db, context) = setup();
    let primary_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.window_mode = RateLimitWindowMode::Sliding;
        config.model_rules = vec![model_rate_limit_rule(&["model-a", "model-b"], |rule| {
            rule.window_mode = RateLimitWindowMode::Sliding;
            rule.rph = Some(1);
        })];
    });
    let (primary_url, primary_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(4));
    let (backup_url, backup_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(4));
    let primary_id = create_custom_channel_with_models(
        &db,
        &primary_url,
        "sk-primary",
        vec![("model-a", "vendor-a"), ("model-b", "vendor-b")],
        Some(primary_config.clone()),
    );
    let backup_id = create_custom_channel_with_models(
        &db,
        &backup_url,
        "sk-backup",
        vec![("model-a", "vendor-a"), ("model-b", "vendor-b")],
        None,
    );
    install_route(
        &db,
        "smart-a",
        "failover",
        vec![
            target_for_custom_model("target-primary-a", &primary_id, "model-a", 0),
            target_for_custom_model("target-backup-a", &backup_id, "model-a", 1),
        ],
    );
    install_route(
        &db,
        "smart-b",
        "failover",
        vec![
            target_for_custom_model("target-primary-b", &primary_id, "model-b", 0),
            target_for_custom_model("target-backup-b", &backup_id, "model-b", 1),
        ],
    );
    let router_path = "/plugin/model-router/v1/chat/completions";

    let first_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-a", false),
        &context,
    ));
    assert_eq!(first_a.status_code, 200, "{:?}", first_a.body);
    assert_eq!(first_a.provider_id.as_deref(), Some(primary_id.as_str()));

    // Primary's model-A bucket is exhausted: fail over to backup for model A.
    let second_a = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-a", false),
        &context,
    ));
    assert_eq!(second_a.status_code, 200, "{:?}", second_a.body);
    assert_eq!(second_a.provider_id.as_deref(), Some(backup_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 1);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);

    // Model B shares the same rule but still prefers primary because its own
    // bucket has its own quota.
    let first_b = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-b", false),
        &context,
    ));
    assert_eq!(first_b.status_code, 200, "{:?}", first_b.body);
    assert_eq!(first_b.provider_id.as_deref(), Some(primary_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 2);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);

    // Model B then exhausts its own bucket and fails over independently.
    let second_b = crate::host::async_runtime::block_on(route_request(
        &chat_request(router_path, "smart-b", false),
        &context,
    ));
    assert_eq!(second_b.status_code, 200, "{:?}", second_b.body);
    assert_eq!(second_b.provider_id.as_deref(), Some(backup_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 2);
    assert_eq!(backup_captured.lock().unwrap().len(), 2);
}

// ---- P0 / P1 regression coverage ------------------------------------------

#[tokio::test]
async fn per_credential_concurrency_rotates_immediately_and_only_queues_when_all_busy() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(10);
        config.max_concurrent = Some(1);
        config.queue_size = Some(1);
    });
    let gate = Arc::new(ResponseGate::new());
    let (base_url, captured) = spawn_gated_chat_upstream(gate.clone());
    let channel_id = create_custom_channel_configured(
        &db,
        &base_url,
        "sk-key-a\nsk-key-b",
        Some("priority"),
        vec![("public-model", "vendor-model")],
        Some(config.clone()),
    );
    let path = format!("/plugin/{channel_id}/v1/chat/completions");
    let subject_a = credential_subject_key("sk-key-a");
    let subject_b = credential_subject_key("sk-key-b");
    let subjects = vec![
        (subject_a.clone(), Some("key-a".to_string())),
        (subject_b.clone(), Some("key-b".to_string())),
    ];

    let request_one = chat_request(&path, "public-model", false);
    let context_one = context.clone();
    let task_one = tokio::spawn(async move { route_request(&request_one, &context_one).await });

    let deadline = Instant::now() + Duration::from_secs(5);
    while captured.lock().unwrap().len() < 1 {
        assert!(
            Instant::now() < deadline,
            "first request never reached the upstream"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let request_two = chat_request(&path, "public-model", false);
    let context_two = context.clone();
    let task_two = tokio::spawn(async move { route_request(&request_two, &context_two).await });

    // The second request must immediately take the other idle key instead of
    // queueing behind the busy first key.
    let deadline = Instant::now() + Duration::from_secs(5);
    while captured.lock().unwrap().len() < 2 {
        assert!(
            Instant::now() < deadline,
            "second request did not rotate to the idle key while the first key was busy"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !task_two.is_finished(),
        "the second request is parked on the response gate, not rejected"
    );
    let requests = captured.lock().unwrap().clone();
    let authorizations: Vec<String> = requests
        .iter()
        .map(|request| {
            request
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
                .unwrap_or_default()
                .to_ascii_lowercase()
        })
        .collect();
    assert!(
        authorizations.contains(&"authorization: bearer sk-key-a".to_string()),
        "first request must use key A: {authorizations:?}"
    );
    assert!(
        authorizations.contains(&"authorization: bearer sk-key-b".to_string()),
        "second request must rotate to key B: {authorizations:?}"
    );

    let request_three = chat_request(&path, "public-model", false);
    let context_three = context.clone();
    let task_three = tokio::spawn(async move { route_request(&request_three, &context_three).await });

    // With both credentials occupying their single slot, the third request
    // enters the bounded queue of the ordered first credential.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if subject_concurrency_counts(
            &context,
            &channel_id,
            &config,
            &subjects,
            &subject_a,
        ) == (1, 1)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "third request never queued behind the busy credentials"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        subject_concurrency_counts(&context, &channel_id, &config, &subjects, &subject_b),
        (1, 0)
    );
    assert!(!task_three.is_finished());
    assert_eq!(captured.lock().unwrap().len(), 2);

    gate.release();
    let first = task_one.await.expect("first request task");
    let second = task_two.await.expect("second request task");
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(second.status_code, 200, "{:?}", second.body);
    assert!(
        !task_three.is_finished(),
        "dropping the busy response has not happened yet"
    );

    drop(first);
    drop(second);
    let third = task_three.await.expect("third request task");
    assert_eq!(third.status_code, 200, "{:?}", third.body);
    assert_eq!(captured.lock().unwrap().len(), 3);
    drop(third);

    let deadline = Instant::now() + Duration::from_secs(5);
    while subject_concurrency_counts(&context, &channel_id, &config, &subjects, &subject_a)
        != (0, 0)
        || subject_concurrency_counts(&context, &channel_id, &config, &subjects, &subject_b)
            != (0, 0)
    {
        assert!(
            Instant::now() < deadline,
            "all concurrency permits should be released"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        subject_rpm_current(&context, &channel_id, &config, &subjects, &subject_a),
        2
    );
    assert_eq!(
        subject_rpm_current(&context, &channel_id, &config, &subjects, &subject_b),
        1
    );
}

#[test]
fn plugin_chat_middleware_rotation_only_charges_the_account_that_passes() {
    let (addr, api) = loopback_api_url();
    let (dir, db, context) = setup_with_paths(vec![provider_row_with_api("demo", &api)], |_| {});
    context.set_listen_addr(addr);
    let plugin_manager = manager(&context);
    install_gateway_middleware(
        &db,
        plugin_manager,
        dir.path(),
        r#"export function onAccount(account, ctx) {
            ctx.state.calls = (ctx.state.calls || 0) + 1;
            return { skip: ctx.state.calls === 1 };
        }"#,
    );
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a"), ("demo#2", "sk-b")]);
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(10);
    });
    store::set_provider_rate_limit(&db, "demo", Some(config.clone())).expect("store config");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request("/plugin/demo/v1/chat/completions", "vendor-model", false),
        &context,
    ));
    assert_ne!(response.status_code, 200, "self-loop must fail the send");
    assert!(
        response.rate_limit_rejection.is_none(),
        "the middleware-selected account was admitted, not rate limited: {:?}",
        response.body
    );
    let subjects = vec![
        (account_subject_key("demo"), Some("demo".to_string())),
        (account_subject_key("demo#2"), Some("demo#2".to_string())),
    ];
    assert_eq!(
        subject_rpm_current(&context, "demo", &config, &subjects, &account_subject_key("demo")),
        0,
        "the account skipped by middleware must not consume quota"
    );
    assert_eq!(
        subject_rpm_current(
            &context,
            "demo",
            &config,
            &subjects,
            &account_subject_key("demo#2"),
        ),
        1,
        "the account accepted after middleware rotation must be charged once"
    );
}

#[test]
fn plugin_chat_middleware_skip_all_charges_no_account() {
    let (addr, api) = loopback_api_url();
    let (_dir, db, context) =
        setup_with_paths(vec![provider_row_with_api("demo", &api)], |_| {});
    context.set_listen_addr(addr);
    let plugin_manager = manager(&context);
    install_gateway_middleware(
        &db,
        plugin_manager,
        _dir.path(),
        r#"export function onAccount() { return { skip: true }; }"#,
    );
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a"), ("demo#2", "sk-b")]);
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(10);
    });
    store::set_provider_rate_limit(&db, "demo", Some(config.clone())).expect("store config");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request("/plugin/demo/v1/chat/completions", "vendor-model", false),
        &context,
    ));
    assert_ne!(response.status_code, 200, "all-skipped candidates must fail");
    assert!(
        response.rate_limit_rejection.is_none(),
        "a middleware veto must fail before admission: {:?}",
        response.body
    );
    let subjects = vec![
        (account_subject_key("demo"), Some("demo".to_string())),
        (account_subject_key("demo#2"), Some("demo#2".to_string())),
    ];
    for account in ["demo", "demo#2"] {
        assert_eq!(
            subject_rpm_current(
                &context,
                "demo",
                &config,
                &subjects,
                &account_subject_key(account),
            ),
            0,
            "account {account} must not consume quota when every candidate is skipped"
        );
    }
}

#[test]
fn custom_channel_two_keys_all_401_preserves_real_upstream_response() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.max_retry_count = 0;
        settings.per_provider_retry_count = 0;
        settings.rate_limit_retry_budget_secs = 0;
    });
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(10);
    });
    let marker = "vendor-401-marker";
    let unauthorized = format!(
        r#"{{"error":{{"message":"{marker}","type":"authentication_error"}}}}"#
    );
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("401 Unauthorized", &unauthorized, &[]),
        mock_reply("401 Unauthorized", &unauthorized, &[]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-key-a\nsk-key-b", Some(config));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(response.status_code, 401, "{:?}", response.body);
    assert!(
        String::from_utf8_lossy(&response.body).contains(marker),
        "real upstream 401 body must be preserved: {}",
        String::from_utf8_lossy(&response.body)
    );
    assert_ne!(
        response.error_category.as_deref(),
        Some("channel_rpm_exhausted")
    );
    assert!(response.rate_limit_rejection.is_none());
    assert_eq!(captured.lock().unwrap().len(), 2);
}

#[test]
fn custom_channel_two_keys_all_429_preserves_real_upstream_response() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.max_retry_count = 0;
        settings.per_provider_retry_count = 0;
        settings.rate_limit_retry_budget_secs = 0;
    });
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(10);
    });
    let marker = "vendor-429-marker";
    let limited = format!(
        r#"{{"error":{{"message":"{marker}","type":"rate_limit_error"}}}}"#
    );
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("429 Too Many Requests", &limited, &[("Retry-After", "1")]),
        mock_reply("429 Too Many Requests", &limited, &[("Retry-After", "1")]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-key-a\nsk-key-b", Some(config));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(response.status_code, 429, "{:?}", response.body);
    assert!(
        String::from_utf8_lossy(&response.body).contains(marker),
        "real upstream 429 body must be preserved: {}",
        String::from_utf8_lossy(&response.body)
    );
    assert_ne!(
        response.error_category.as_deref(),
        Some("channel_rpm_exhausted")
    );
    assert!(response.rate_limit_rejection.is_none());
    assert_eq!(captured.lock().unwrap().len(), 2);
}

#[test]
fn custom_channel_locally_limited_remaining_key_preserves_real_upstream_401() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.max_retry_count = 0;
        settings.per_provider_retry_count = 0;
        settings.rate_limit_retry_budget_secs = 0;
    });
    let config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(1);
    });
    let marker = "vendor-remaining-key-marker";
    let unauthorized = format!(
        r#"{{"error":{{"message":"{marker}","type":"authentication_error"}}}}"#
    );
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("401 Unauthorized", &unauthorized, &[]),
        mock_reply("401 Unauthorized", &unauthorized, &[]),
    ]);
    let channel_id = create_custom_channel(
        &db,
        &base_url,
        "sk-key-a\nsk-key-b",
        Some(config.clone()),
    );
    manager(&context)
        .rate_limiter()
        .try_acquire_rate(
            &channel_id,
            &credential_subject_key("sk-key-b"),
            &config,
        )
        .expect("pre-exhaust the remaining key");
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(response.status_code, 401, "{:?}", response.body);
    assert!(
        String::from_utf8_lossy(&response.body).contains(marker),
        "real upstream 401 must win over a locally exhausted remaining key: {}",
        String::from_utf8_lossy(&response.body)
    );
    assert_ne!(
        response.error_category.as_deref(),
        Some("channel_rpm_exhausted")
    );
    assert!(response.rate_limit_rejection.is_none());
    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "the locally exhausted remaining key must not be contacted"
    );
}

#[test]
fn plugin_chat_direct_admission_matches_vendor_api_id_rule() {
    let (addr, api) = loopback_api_url();
    let (_dir, _db, context) = setup_with_paths(
        vec![provider_row_with_vendor_model(
            "demo",
            &api,
            "public-model",
            "vendor-model",
        )],
        |_| {},
    );
    context.set_listen_addr(addr);
    let plugin_manager = manager(&context);
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a")]);
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.model_rules = vec![model_rate_limit_rule(&["vendor-model"], |rule| {
            rule.rpm = Some(1);
        })];
    });
    store::set_provider_rate_limit(&_db, "demo", Some(config.clone())).expect("store config");

    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request("/plugin/demo/v1/chat/completions", "public-model", false),
        &context,
    ));
    assert_ne!(first.status_code, 429, "{:?}", first.body);
    assert!(first.rate_limit_rejection.is_none());
    let status = channel_status(&context, "demo", &config);
    assert_eq!(status.models.len(), 1);
    assert_eq!(status.models[0].model_id, "vendor-model");
    assert!(status.models[0].exhausted);
    assert_eq!(
        status.models[0]
            .overall
            .as_ref()
            .expect("model status")
            .rpm
            .as_ref()
            .expect("model rpm")
            .current,
        1
    );

    let second = crate::host::async_runtime::block_on(route_request(
        &chat_request("/plugin/demo/v1/chat/completions", "public-model", false),
        &context,
    ));
    assert_local_rate_limit_response(&second, "channel_rpm_exhausted");
}

#[test]
fn model_router_pre_evaluation_matches_plugin_vendor_api_id_rule_and_fails_over() {
    let (addr, api) = loopback_api_url();
    let (_dir, db, context) = setup_with_paths(
        vec![provider_row_with_vendor_model(
            "demo",
            &api,
            "public-model",
            "vendor-model",
        )],
        |_| {},
    );
    context.set_listen_addr(addr);
    let plugin_manager = manager(&context);
    seed_plugin_auth(plugin_manager, &[("demo", "sk-a")]);
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.model_rules = vec![model_rate_limit_rule(&["vendor-model"], |rule| {
            rule.rpm = Some(1);
        })];
    });
    store::set_provider_rate_limit(&db, "demo", Some(config.clone())).expect("store config");
    let rule_limits = config.model_rules[0].limits();
    plugin_manager
        .rate_limiter()
        .try_acquire_rate_layers("demo", &[("model:vendor-model", &rule_limits)])
        .expect("exhaust plugin vendor model rule");

    let evaluation = channel_rate_limit::evaluate_channel_rate_limit(
        &context,
        &db,
        "demo",
        &["public-model", "smart-model"],
    )
    .expect("plugin rate limit evaluation");
    assert!(
        evaluation.exhausted,
        "pre-evaluation must map public-model to vendor-model and see the exhausted rule"
    );

    let (backup_url, backup_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(1));
    let backup_id = create_custom_channel(&db, &backup_url, "sk-backup", None);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_for_plugin_model(
                "target-primary",
                "demo",
                "plugin-demo",
                "public-model",
                0,
            ),
            target_for_custom("target-backup", &backup_id, 1),
        ],
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &model_router_request(false),
        &context,
    ));
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(response.provider_id.as_deref(), Some(backup_id.as_str()));
    assert_eq!(response.provider_attempts.len(), 1);
    assert!(response.provider_attempts[0].success);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);
}

#[test]
fn rate_limit_config_cache_refreshes_on_generation_bumps() {
    let (_dir, db, context) = setup();
    let limiter = Arc::clone(manager(&context).rate_limiter());
    assert!(!limiter.has_any_active_config(&db));
    assert!(limiter.get_cached_channel_config(&db, "demo").is_none());

    let generation_before = crate::plugins::channel_rate_limit::rate_limit_config_generation();
    let provider_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(5);
    });
    store::set_provider_rate_limit(&db, "demo", Some(provider_config.clone()))
        .expect("store provider config");
    let generation_after_provider =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_provider > generation_before);
    assert!(limiter.has_any_active_config(&db));
    assert_eq!(
        limiter.get_cached_channel_config(&db, "demo"),
        Some(provider_config.clone())
    );

    let custom_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(7);
    });
    let custom_id = create_custom_channel(
        &db,
        "https://custom.example/v1",
        "sk-test",
        Some(custom_config.clone()),
    );
    let generation_after_create =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_create > generation_after_provider);
    assert_eq!(
        limiter.get_cached_channel_config(&db, &custom_id),
        Some(custom_config.clone())
    );

    let updated_config = channel_rate_limit_config(RateLimitScope::PerCredential, |config| {
        config.rpm = Some(9);
    });
    let update: custom_channels::CustomChannelUpdateInput = serde_json::from_value(json!({
        "id": custom_id,
        "rateLimit": updated_config,
    }))
    .expect("update input");
    custom_channels::update_custom_channel(&db, update).expect("update custom channel");
    let generation_after_update =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_update > generation_after_create);
    assert_eq!(
        limiter.get_cached_channel_config(&db, &custom_id),
        Some(updated_config.clone())
    );

    let set_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rph = Some(2);
    });
    custom_channels::set_custom_channel_rate_limit(&db, &custom_id, Some(set_config.clone()))
        .expect("set custom rate limit");
    let generation_after_set =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_set > generation_after_update);
    assert_eq!(
        limiter.get_cached_channel_config(&db, &custom_id),
        Some(set_config.clone())
    );

    store::set_provider_rate_limit(&db, "demo", None).expect("clear provider config");
    let generation_after_provider_clear =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_provider_clear > generation_after_set);
    assert!(limiter.has_any_active_config(&db));
    assert!(limiter.get_cached_channel_config(&db, "demo").is_none());
    assert_eq!(
        limiter.get_cached_channel_config(&db, &custom_id),
        Some(set_config.clone())
    );

    custom_channels::set_custom_channel_rate_limit(&db, &custom_id, None)
        .expect("clear custom rate limit");
    let generation_after_custom_clear =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_custom_clear > generation_after_provider_clear);
    assert!(!limiter.has_any_active_config(&db));
    assert!(limiter.get_cached_channel_config(&db, &custom_id).is_none());

    let delete_id = create_custom_channel(
        &db,
        "https://delete.example/v1",
        "sk-delete",
        Some(set_config),
    );
    let generation_after_second_create =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_second_create > generation_after_custom_clear);
    assert!(limiter.has_any_active_config(&db));
    assert!(limiter
        .get_cached_channel_config(&db, &delete_id)
        .is_some());
    custom_channels::delete_custom_channel(&db, &delete_id).expect("delete custom channel");
    let generation_after_delete =
        crate::plugins::channel_rate_limit::rate_limit_config_generation();
    assert!(generation_after_delete > generation_after_second_create);
    assert!(!limiter.has_any_active_config(&db));
    assert!(limiter
        .get_cached_channel_config(&db, &delete_id)
        .is_none());
}

#[test]
fn request_without_configured_tpm_records_no_tpm_events() {
    let (_dir, db, context) = setup();
    let config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(10);
        config.model_rules = vec![model_rate_limit_rule(&["public-model"], |rule| {
            rule.rpm = Some(10);
        })];
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(1));
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", Some(config));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let response = crate::host::async_runtime::block_on(route_request(
        &chat_request(&path, "public-model", false),
        &context,
    ));
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(captured.lock().unwrap().len(), 1);
    assert_eq!(
        manager(&context)
            .rate_limiter()
            .total_tpm_event_count(&channel_id),
        0,
        "a config without any TPM limit must not allocate tpm_events"
    );
}

// ---- model router concurrency-busy (plan A) regressions --------------------

fn model_router_request_with_session(stream: bool, session: &str) -> DebugHttpRequest {
    let mut request = model_router_request(stream);
    request
        .headers
        .push(("x-magpie-session".to_string(), session.to_string()));
    request
}

fn install_route_with_sticky(
    db: &SqliteDbState,
    model_id: &str,
    strategy: &str,
    sticky_mode: &str,
    targets: Vec<ModelRouteTargetInput>,
) {
    let mut input = PluginModelRouteUpsertInput {
        model_id: model_id.to_string(),
        targets: Some(targets),
        ..PluginModelRouteUpsertInput::default()
    };
    input.load_balancer_strategy = Some(strategy.to_string());
    input.sticky_mode = Some(sticky_mode.to_string());
    upsert_model_route(db, input).expect("install model route");
}

fn overall_concurrency_counts(
    context: &GatewayRuntimeContext,
    channel_id: &str,
    config: &ChannelRateLimitConfig,
) -> (u32, u32) {
    let status = channel_status(context, channel_id, config);
    let concurrency = status
        .overall
        .expect("channel overall status")
        .concurrency
        .expect("channel concurrency status");
    (concurrency.in_flight, concurrency.waiting)
}

async fn wait_for_overall_concurrency(
    context: &GatewayRuntimeContext,
    channel_id: &str,
    config: &ChannelRateLimitConfig,
    expected: (u32, u32),
    what: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let actual = overall_concurrency_counts(context, channel_id, config);
        if actual == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: concurrency was {actual:?}, expected {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_captured(
    captured: &Arc<Mutex<Vec<String>>>,
    expected: usize,
    what: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while captured.lock().unwrap().len() < expected {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn model_router_concurrency_busy_primary_overflows_to_ready_backup_and_queues_when_all_busy() {
    let (_dir, db, context) = setup();
    let primary_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.max_concurrent = Some(1);
        config.queue_size = Some(2);
    });
    let backup_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.max_concurrent = Some(1);
    });
    let primary_gate = Arc::new(ResponseGate::new());
    let (primary_url, primary_captured) = spawn_gated_chat_upstream(primary_gate.clone());
    let (backup_url, backup_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(1));
    let primary_id =
        create_custom_channel(&db, &primary_url, "sk-primary", Some(primary_config.clone()));
    let backup_id =
        create_custom_channel(&db, &backup_url, "sk-backup", Some(backup_config.clone()));
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_for_custom("target-primary", &primary_id, 0),
            target_for_custom("target-backup", &backup_id, 1),
        ],
    );

    // Request 1 occupies the P0 primary's single concurrency slot and parks on
    // its upstream gate.
    let request_one = model_router_request(false);
    let context_one = context.clone();
    let task_one = tokio::spawn(async move { route_request(&request_one, &context_one).await });
    wait_for_captured(&primary_captured, 1, "primary upstream request").await;
    wait_for_overall_concurrency(
        &context,
        &primary_id,
        &primary_config,
        (1, 0),
        "primary slot held by request 1",
    )
    .await;

    // Request 2 must overflow to the ready P1 backup immediately instead of
    // queueing behind the busy P0 primary.
    let backup_response = tokio::time::timeout(
        Duration::from_secs(5),
        route_request(&model_router_request(false), &context),
    )
    .await
    .expect("request 2 must not wait for the busy primary");
    assert_eq!(
        backup_response.status_code, 200,
        "{:?}",
        backup_response.body
    );
    assert_eq!(
        backup_response.provider_id.as_deref(),
        Some(backup_id.as_str()),
        "the ready P1 backup must serve the overflow request"
    );
    assert_eq!(primary_captured.lock().unwrap().len(), 1);
    assert_eq!(backup_captured.lock().unwrap().len(), 1);
    // Keep `backup_response` alive: a non-streaming response holds its
    // concurrency permit until it is dropped.
    wait_for_overall_concurrency(
        &context,
        &backup_id,
        &backup_config,
        (1, 0),
        "backup slot held by request 2 response",
    )
    .await;

    // With every healthy channel busy, request 3 falls back to the P0 primary
    // and queues there.
    let request_three = model_router_request(false);
    let context_three = context.clone();
    let task_three = tokio::spawn(async move { route_request(&request_three, &context_three).await });
    wait_for_overall_concurrency(
        &context,
        &primary_id,
        &primary_config,
        (1, 1),
        "request 3 queued on the busy primary",
    )
    .await;
    assert!(!task_three.is_finished());

    // Releasing request 1 frees the primary slot only after its response is
    // dropped; the queued request 3 then proceeds and succeeds.
    primary_gate.release();
    let first = task_one.await.expect("request 1 task");
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    wait_for_overall_concurrency(
        &context,
        &primary_id,
        &primary_config,
        (1, 1),
        "request 1 response holding the primary slot while request 3 waits",
    )
    .await;
    drop(first);
    let third = task_three.await.expect("request 3 task");
    assert_eq!(third.status_code, 200, "{:?}", third.body);
    assert_eq!(third.provider_id.as_deref(), Some(primary_id.as_str()));
    assert_eq!(primary_captured.lock().unwrap().len(), 2);
    drop(third);
    drop(backup_response);
}

async fn assert_sticky_mode_does_not_pin_busy_channel(sticky_mode: &str) {
    let (_dir, db, context) = setup();
    let busy_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.max_concurrent = Some(1);
        config.queue_size = Some(2);
    });
    let idle_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.max_concurrent = Some(1);
    });
    let busy_gate = Arc::new(ResponseGate::new());
    let (busy_url, busy_captured) = spawn_gated_chat_upstream(busy_gate.clone());
    let (idle_url, idle_captured) = spawn_scripted_chat_upstream(scripted_ok_replies(1));
    let busy_id = create_custom_channel(&db, &busy_url, "sk-busy", Some(busy_config.clone()));
    let idle_id = create_custom_channel(&db, &idle_url, "sk-idle", Some(idle_config.clone()));
    install_route_with_sticky(
        &db,
        "smart-model",
        "failover",
        sticky_mode,
        vec![
            target_for_custom("target-busy", &busy_id, 0),
            target_for_custom("target-idle", &idle_id, 0),
        ],
    );
    let session = "sticky-session";
    manager(&context).model_router().record_success(
        Some(session),
        "smart-model",
        "target-busy",
        Duration::from_secs(1800),
    );

    // A direct request occupies the sticky channel's single concurrency slot.
    let direct_request = direct_chat_request(&busy_id, false);
    let direct_context = context.clone();
    let direct_task =
        tokio::spawn(async move { route_request(&direct_request, &direct_context).await });
    wait_for_captured(&busy_captured, 1, "busy channel direct request").await;
    wait_for_overall_concurrency(
        &context,
        &busy_id,
        &busy_config,
        (1, 0),
        "busy channel slot held by the direct request",
    )
    .await;

    // A same-session model router request must switch to the ready same-priority
    // channel instead of waiting on the sticky one.
    let response = tokio::time::timeout(
        Duration::from_secs(5),
        route_request(
            &model_router_request_with_session(false, session),
            &context,
        ),
    )
    .await
    .unwrap_or_else(|_| {
        panic!("{sticky_mode}: request must not wait for the busy sticky channel")
    });
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(
        response.provider_id.as_deref(),
        Some(idle_id.as_str()),
        "{sticky_mode}: the ready channel must serve instead of the busy sticky one"
    );
    assert_eq!(idle_captured.lock().unwrap().len(), 1);
    assert_eq!(
        busy_captured.lock().unwrap().len(),
        1,
        "{sticky_mode}: the busy sticky channel must not be contacted"
    );
    wait_for_overall_concurrency(
        &context,
        &busy_id,
        &busy_config,
        (1, 0),
        "no request queued behind the busy sticky channel",
    )
    .await;

    busy_gate.release();
    let direct = direct_task.await.expect("direct request task");
    assert_eq!(direct.status_code, 200);
    drop(direct);
    drop(response);
}

#[tokio::test]
async fn sticky_prefer_previous_channel_does_not_pin_busy_channel_when_ready_exists() {
    assert_sticky_mode_does_not_pin_busy_channel("prefer_previous_channel").await;
}

#[tokio::test]
async fn sticky_prefer_previous_within_priority_does_not_pin_busy_channel_when_ready_exists() {
    assert_sticky_mode_does_not_pin_busy_channel("prefer_previous_within_priority").await;
}

// ---- API key rate limit & quota regressions --------------------------------

fn create_test_api_key(
    db: &SqliteDbState,
    name: &str,
    channel_scope: ApiKeyAccessScope,
    allowed_channels: &[&str],
    rate_limit: Option<ApiKeyRateLimitConfig>,
    max_total_requests: Option<u64>,
    max_total_cost_usd: Option<&str>,
) -> (String, String) {
    let (record, secret) = create_api_key(
        db,
        CreatePluginApiKeyInput {
            name: name.to_string(),
            channel_scope: Some(channel_scope),
            allowed_channel_ids: Some(
                allowed_channels
                    .iter()
                    .map(|channel| channel.to_string())
                    .collect(),
            ),
            rate_limit,
            max_total_requests,
            max_total_cost_usd: max_total_cost_usd.map(str::to_string),
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create API key");
    (record.id, secret)
}

fn api_key_rate_limit_config(
    configure: impl FnOnce(&mut ApiKeyRateLimitConfig),
) -> ApiKeyRateLimitConfig {
    let mut config = ApiKeyRateLimitConfig::default();
    configure(&mut config);
    config
}

fn enable_api_key_auth(db: &SqliteDbState, context: &GatewayRuntimeContext) {
    store::set_api_key_auth_enabled(db, true).expect("enable API key auth");
    manager(context)
        .api_keys()
        .refresh(db)
        .expect("refresh API keys");
}

fn with_api_key(mut request: DebugHttpRequest, secret: &str) -> DebugHttpRequest {
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    request.headers.push((
        "Authorization".to_string(),
        format!("Bearer {secret}"),
    ));
    request
}

fn api_key_status(
    context: &GatewayRuntimeContext,
    key_id: &str,
    config: &ChannelRateLimitConfig,
) -> ChannelRateLimitStatus {
    manager(context)
        .api_keys()
        .rate_limiter()
        .get_channel_status(key_id, Some(config), &[])
}

fn api_key_rpm_current(
    context: &GatewayRuntimeContext,
    key_id: &str,
    config: &ChannelRateLimitConfig,
) -> u64 {
    api_key_status(context, key_id, config)
        .overall
        .and_then(|overall| overall.rpm)
        .map(|rpm| rpm.current)
        .unwrap_or(0)
}

fn api_key_tpm_current(
    context: &GatewayRuntimeContext,
    key_id: &str,
    config: &ChannelRateLimitConfig,
) -> u64 {
    api_key_status(context, key_id, config)
        .overall
        .and_then(|overall| overall.tpm)
        .map(|tpm| tpm.current)
        .unwrap_or(0)
}

fn api_key_concurrency_counts(
    context: &GatewayRuntimeContext,
    key_id: &str,
    config: &ChannelRateLimitConfig,
) -> (u32, u32) {
    api_key_status(context, key_id, config)
        .overall
        .and_then(|overall| overall.concurrency)
        .map(|concurrency| (concurrency.in_flight, concurrency.waiting))
        .unwrap_or((0, 0))
}

fn channel_rpm_current(
    context: &GatewayRuntimeContext,
    channel_id: &str,
    config: &ChannelRateLimitConfig,
) -> u64 {
    channel_status(context, channel_id, config)
        .overall
        .and_then(|overall| overall.rpm)
        .map(|rpm| rpm.current)
        .unwrap_or(0)
}

async fn wait_for_api_key_concurrency(
    context: &GatewayRuntimeContext,
    key_id: &str,
    config: &ChannelRateLimitConfig,
    expected: (u32, u32),
    what: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let actual = api_key_concurrency_counts(context, key_id, config);
        if actual == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}: API key concurrency was {actual:?}, expected {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn assert_api_key_rate_limit_response(response: &DebugHttpResponse, code: &str) {
    assert_eq!(
        response.status_code,
        429,
        "expected local 429, body: {}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.error_category.as_deref(), Some(code));
    assert_eq!(
        response.auth_outcome.as_deref(),
        Some("rejected_quota"),
        "API key quota/rate-limit rejections must record rejected_quota"
    );
    assert!(
        response.api_key_id.is_none(),
        "an API key rejection must not be attributed"
    );
    assert!(response.rate_limit_rejection.is_some());
    let retry_after = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .map(|(_, value)| value.as_str())
        .expect("Retry-After header");
    assert!(
        retry_after.parse::<u64>().expect("numeric Retry-After") >= 1,
        "Retry-After must be positive: {retry_after}"
    );
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"]["code"], code);
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .starts_with("API key "),
        "message must use the API key wording: {}",
        body["error"]["message"]
    );
}

fn assert_api_key_quota_response(response: &DebugHttpResponse, code: &str) {
    assert_eq!(
        response.status_code,
        429,
        "expected local 429, body: {}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.error_category.as_deref(), Some(code));
    assert!(
        response.api_key_id.is_none(),
        "a quota rejection must not be attributed"
    );
    assert!(
        !response
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("retry-after")),
        "a quota rejection must not send Retry-After"
    );
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"]["code"], code);
    assert_eq!(body["error"]["type"], "insufficient_quota");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .starts_with("API key "));
}

fn insert_model_pricing(db: &SqliteDbState, model_id: &str, input_cost: &str, output_cost: &str) {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO model_pricing (
                model_id, display_name, input_cost_per_million, output_cost_per_million,
                cache_read_cost_per_million, cache_creation_cost_per_million
            ) VALUES (?1, ?1, ?2, ?3, '0', '0')
            ON CONFLICT(model_id) DO UPDATE SET
                input_cost_per_million = excluded.input_cost_per_million,
                output_cost_per_million = excluded.output_cost_per_million,
                cache_read_cost_per_million = excluded.cache_read_cost_per_million,
                cache_creation_cost_per_million = excluded.cache_creation_cost_per_million,
                context_tiers = '[]'",
            rusqlite::params![model_id, input_cost, output_cost],
        )
        .map(|_| ())
        .map_err(|error| error.to_string())
    })
    .expect("insert model pricing");
}

fn stored_api_key_cost(db: &SqliteDbState, key_id: &str) -> Decimal {
    let stored: String = db
        .with_conn(|conn| {
            conn.query_row(
                "SELECT total_cost_usd FROM proxy_request_logs WHERE api_key_id = ?1",
                rusqlite::params![key_id],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())
        })
        .expect("stored request cost");
    Decimal::from_str_exact(&stored).expect("decimal cost")
}

#[test]
fn api_key_rpm_rejects_second_request_and_exemptions_do_not_consume_quota() {
    let (_dir, db, context) = setup();
    let channel_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.rpm = Some(10);
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(4));
    let channel_id =
        create_custom_channel(&db, &base_url, "sk-upstream", Some(channel_config.clone()));
    let key_rate_limit = api_key_rate_limit_config(|config| config.rpm = Some(1));
    let (key_id, secret) = create_test_api_key(
        &db,
        "RPM key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    let key_config = key_rate_limit.to_channel_rate_limit_config();
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(captured.lock().unwrap().len(), 1);
    assert_eq!(api_key_rpm_current(&context, &key_id, &key_config), 1);
    assert_eq!(
        channel_rpm_current(&context, &channel_id, &channel_config),
        1
    );

    // `/models` listing is read-only and exempt from API key rate limits.
    let models = crate::host::async_runtime::block_on(route_request(
        &with_api_key(
            debug_request("GET", &format!("/plugin/{channel_id}/v1/models"), b""),
            &secret,
        ),
        &context,
    ));
    assert_eq!(models.status_code, 200, "{:?}", models.body);
    assert_eq!(api_key_rpm_current(&context, &key_id, &key_config), 1);

    // `/count_tokens` is an Inference route but exempt by path.
    let count_tokens_body = serde_json::to_vec(&json!({
        "model": "public-model",
        "messages": [{"role": "user", "content": "hi"}],
    }))
    .expect("count_tokens body");
    let count_tokens = crate::host::async_runtime::block_on(route_request(
        &with_api_key(
            debug_request(
                "POST",
                &format!("/plugin/{channel_id}/v1/messages/count_tokens"),
                &count_tokens_body,
            ),
            &secret,
        ),
        &context,
    ));
    assert_ne!(
        count_tokens.status_code, 429,
        "count_tokens must be exempt: {:?}",
        count_tokens.body
    );
    assert_eq!(api_key_rpm_current(&context, &key_id, &key_config), 1);
    assert_eq!(
        channel_rpm_current(&context, &channel_id, &channel_config),
        1
    );

    // Second inference is rejected locally by the key's RPM without touching
    // the upstream or the downstream channel limiter.
    let captured_before = captured.lock().unwrap().len();
    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_rate_limit_response(&second, "api_key_rpm_exhausted");
    assert_eq!(
        captured.lock().unwrap().len(),
        captured_before,
        "an API-key-rejected request must not reach the upstream"
    );
    assert_eq!(
        channel_rpm_current(&context, &channel_id, &channel_config),
        1,
        "an API-key rejection must not consume the downstream channel RPM"
    );
}

fn create_anthropic_custom_channel(db: &SqliteDbState, base_url: &str) -> String {
    custom_channels::create_custom_channel(
        db,
        CustomChannelCreateInput {
            name: "Anthropic Channel".to_string(),
            protocol: "anthropic".to_string(),
            base_url: base_url.to_string(),
            api_key: "sk-upstream".to_string(),
            key_strategy: None,
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: vec![CustomChannelModel {
                id: "public-model".to_string(),
                name: String::new(),
                api_id: "vendor-model".to_string(),
            }],
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            enabled: None,
            remark: None,
            usage_query: None,
            proxy: None,
            rate_limit: None,
        },
    )
    .expect("create anthropic custom channel")
    .id
}

#[test]
fn api_key_exempt_count_tokens_does_not_consume_or_persist_request_quota() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.request_log_enabled = true;
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("200 OK", r#"{"input_tokens":5}"#, &[]),
        mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
    ]);
    let channel_id = create_anthropic_custom_channel(&db, &base_url);
    let (key_id, secret) = create_test_api_key(
        &db,
        "Exempt count_tokens key",
        ApiKeyAccessScope::All,
        &[],
        None,
        Some(1),
        None,
    );
    enable_api_key_auth(&db, &context);

    let count_tokens_path = format!("/plugin/{channel_id}/v1/messages/count_tokens");
    let count_tokens_body = serde_json::to_vec(&json!({
        "model": "public-model",
        "messages": [{"role": "user", "content": "hi"}],
    }))
    .expect("count_tokens body");
    let count_tokens_request = with_api_key(
        debug_request("POST", &count_tokens_path, &count_tokens_body),
        &secret,
    );
    let count_tokens = crate::host::async_runtime::block_on(route_request(
        &count_tokens_request,
        &context,
    ));
    assert_eq!(
        count_tokens.status_code, 200,
        "{:?}",
        count_tokens.body
    );
    assert_eq!(
        count_tokens.api_key_id, None,
        "an exempt /count_tokens request must not stamp api_key_id"
    );
    assert_eq!(
        count_tokens.api_key_name.as_deref(),
        Some("Exempt count_tokens key"),
        "the key name stays visible in request logs"
    );
    assert_eq!(count_tokens.auth_outcome.as_deref(), Some("api_key"));
    let now = Utc::now();
    super::observability::record_gateway_observability(
        &count_tokens_request,
        &count_tokens,
        &context,
        now,
        now,
    );
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        None,
        "an exempt request must not reserve quota in memory"
    );
    let summary = crate::plugins::api_keys::usage::api_key_usage_summary(&db, &key_id)
        .expect("api key usage summary");
    assert_eq!(
        summary.request_count, 0,
        "an exempt request must not enter the persisted request quota baseline"
    );

    // A normal inference request still consumes the quota and is attributed.
    let chat_path = format!("/plugin/{channel_id}/v1/chat/completions");
    let chat_request_body = with_api_key(
        chat_request(&chat_path, "public-model", false),
        &secret,
    );
    let first = crate::host::async_runtime::block_on(route_request(
        &chat_request_body,
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1)
    );
    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&chat_path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_quota_response(&second, "api_key_request_quota_exhausted");
    assert_eq!(
        captured.lock().unwrap().len(),
        2,
        "only the count_tokens probe and the first inference may reach upstream"
    );
}

#[test]
fn api_key_rph_and_rpd_rejections_use_api_key_error_codes() {
    for (label, expected_code, configure) in [
        (
            "rph",
            "api_key_rph_exhausted",
            Box::new(|config: &mut ApiKeyRateLimitConfig| {
                config.window_mode = RateLimitWindowMode::Fixed;
                config.rph = Some(1);
            }) as Box<dyn Fn(&mut ApiKeyRateLimitConfig)>,
        ),
        (
            "rpd",
            "api_key_rpd_exhausted",
            Box::new(|config: &mut ApiKeyRateLimitConfig| {
                config.window_mode = RateLimitWindowMode::Fixed;
                config.rpd = Some(1);
            }),
        ),
    ] {
        let (_dir, db, context) = setup();
        let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
        let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
        let key_rate_limit = api_key_rate_limit_config(|config| configure(config));
        let (_key_id, secret) = create_test_api_key(
            &db,
            "Window key",
            ApiKeyAccessScope::All,
            &[],
            Some(key_rate_limit),
            None,
            None,
        );
        enable_api_key_auth(&db, &context);
        let path = format!("/plugin/{channel_id}/v1/chat/completions");

        let first = crate::host::async_runtime::block_on(route_request(
            &with_api_key(chat_request(&path, "public-model", false), &secret),
            &context,
        ));
        assert_eq!(first.status_code, 200, "{label}: {:?}", first.body);

        let second = crate::host::async_runtime::block_on(route_request(
            &with_api_key(chat_request(&path, "public-model", false), &secret),
            &context,
        ));
        assert_api_key_rate_limit_response(&second, expected_code);
        assert_eq!(captured.lock().unwrap().len(), 1, "{label}");
    }
}

#[test]
fn api_key_tpm_write_back_rejects_next_request_after_non_streaming_usage() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_COMPLETION_LARGE_USAGE_BODY,
        &[],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| config.tpm = Some(100));
    let (key_id, secret) = create_test_api_key(
        &db,
        "TPM key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    let key_config = key_rate_limit.to_channel_rate_limit_config();
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(api_key_tpm_current(&context, &key_id, &key_config), 120);

    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_rate_limit_response(&second, "api_key_tpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn api_key_tpm_write_back_after_streaming_usage_rejects_next_request() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_STREAM_LARGE_USAGE_BODY,
        &[("Content-Type", "text/event-stream")],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| config.tpm = Some(100));
    let (key_id, secret) = create_test_api_key(
        &db,
        "Streaming TPM key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    let key_config = key_rate_limit.to_channel_rate_limit_config();
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let mut response = route_request(
        &with_api_key(chat_request(&path, "public-model", true), &secret),
        &context,
    )
    .await;
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert!(response.is_streaming);
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(
        api_key_tpm_current(&context, &key_id, &key_config),
        0,
        "streaming usage is not known before the body is written"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("loopback addr");
    let client = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect loopback");
    let (mut server, _) = listener.accept().await.expect("accept loopback");
    let reader = tokio::spawn(async move {
        use tokio::io::AsyncReadExt;
        let mut client = client;
        let mut collected = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match client.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => collected.extend_from_slice(&buffer[..read]),
            }
        }
        collected
    });
    let settings = context.settings_snapshot();
    write_response(&mut server, &mut response, Instant::now(), &settings)
        .await
        .expect("write streaming response");
    drop(server);
    let written = reader.await.expect("reader task");
    assert!(
        String::from_utf8_lossy(&written).contains("[DONE]"),
        "the SSE body must be forwarded"
    );
    assert_eq!(
        api_key_tpm_current(&context, &key_id, &key_config),
        120,
        "streaming usage must be written back to the API key TPM window"
    );

    let second = route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    )
    .await;
    assert_api_key_rate_limit_response(&second, "api_key_tpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn api_key_concurrency_queue_and_channel_lease_release_without_leaks() {
    let (_dir, db, context) = setup();
    let channel_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.max_concurrent = Some(2);
    });
    let sse_reply = || {
        mock_reply(
            "200 OK",
            CHAT_STREAM_LARGE_USAGE_BODY,
            &[("Content-Type", "text/event-stream")],
        )
    };
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        sse_reply(),
        mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
        sse_reply(),
        sse_reply(),
    ]);
    let channel_id =
        create_custom_channel(&db, &base_url, "sk-upstream", Some(channel_config.clone()));
    let key_rate_limit = api_key_rate_limit_config(|config| {
        config.max_concurrent = Some(1);
        config.queue_size = Some(1);
    });
    let (key_id, secret) = create_test_api_key(
        &db,
        "Concurrency key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    let key_config = key_rate_limit.to_channel_rate_limit_config();
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    // First streaming request holds both the API key and channel leases.
    let mut first = route_request(
        &with_api_key(chat_request(&path, "public-model", true), &secret),
        &context,
    )
    .await;
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert!(first.is_streaming);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (1, 0)
    );
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (1, 0),
        "channel slot held by first stream",
    )
    .await;

    // Second request queues behind the API key's single concurrency slot and
    // has not reached the downstream channel yet.
    let request_two = with_api_key(chat_request(&path, "public-model", false), &secret);
    let context_two = context.clone();
    let task_two = tokio::spawn(async move { route_request(&request_two, &context_two).await });
    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (1, 1),
        "second request queued on the API key slot",
    )
    .await;
    assert_eq!(
        overall_concurrency_counts(&context, &channel_id, &channel_config),
        (1, 0),
        "a request queued on the API key must not touch the channel limiter"
    );
    assert_eq!(captured.lock().unwrap().len(), 1);

    // Third request sees the full API key queue and is rejected locally.
    let third = route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    )
    .await;
    assert_api_key_rate_limit_response(&third, "api_key_concurrency_queue_full");
    assert_eq!(
        overall_concurrency_counts(&context, &channel_id, &channel_config),
        (1, 0)
    );
    assert_eq!(captured.lock().unwrap().len(), 1);

    // Draining the first stream releases both layers; the queued second
    // request proceeds and completes.
    let mut stream = first.body_stream.take().expect("stream body");
    while let Some(chunk) = stream.next().await {
        chunk.expect("stream chunk");
    }
    drop(first);
    let second = task_two.await.expect("second request task");
    assert_eq!(second.status_code, 200, "{:?}", second.body);
    assert_eq!(second.api_key_id.as_deref(), Some(key_id.as_str()));
    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (1, 0),
        "second response holding the API key slot",
    )
    .await;
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (1, 0),
        "second response holding the channel slot",
    )
    .await;
    assert_eq!(captured.lock().unwrap().len(), 2);

    drop(second);
    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (0, 0),
        "API key slot released after second response dropped",
    )
    .await;
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (0, 0),
        "channel slot released after second response dropped",
    )
    .await;

    // Dropping a streaming response mid-stream must release both leases too.
    let fourth = route_request(
        &with_api_key(chat_request(&path, "public-model", true), &secret),
        &context,
    )
    .await;
    assert_eq!(fourth.status_code, 200, "{:?}", fourth.body);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (1, 0)
    );
    assert_eq!(
        overall_concurrency_counts(&context, &channel_id, &channel_config),
        (1, 0)
    );
    drop(fourth);
    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (0, 0),
        "API key slot released after mid-stream drop",
    )
    .await;
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (0, 0),
        "channel slot released after mid-stream drop",
    )
    .await;
}

#[tokio::test]
async fn streaming_client_disconnect_releases_api_key_and_channel_slots_promptly() {
    use tokio::io::AsyncReadExt;

    let (_dir, db, context) = setup();
    let channel_config = channel_rate_limit_config(RateLimitScope::Channel, |config| {
        config.max_concurrent = Some(1);
        config.tpm = Some(100);
    });
    let first_chunk = "data: {\"id\":\"chatcmpl-test\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"public-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n";
    let (base_url, captured, upstream_closed_at) =
        spawn_silent_first_stream_upstream(first_chunk, CHAT_STREAM_SMALL_USAGE_BODY);
    let channel_id =
        create_custom_channel(&db, &base_url, "sk-upstream", Some(channel_config.clone()));
    let key_rate_limit = api_key_rate_limit_config(|config| {
        config.max_concurrent = Some(1);
        config.tpm = Some(100);
    });
    let (key_id, secret) = create_test_api_key(
        &db,
        "Abort key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    let key_config = key_rate_limit.to_channel_rate_limit_config();
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let mut response = route_request(
        &with_api_key(chat_request(&path, "public-model", true), &secret),
        &context,
    )
    .await;
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert!(response.is_streaming);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (1, 0)
    );
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (1, 0),
        "channel slot held by streaming request",
    )
    .await;

    // The gateway writes the streaming body into `gateway_side`; the remote
    // client reads the first chunk and then aborts while the upstream is silent.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("loopback addr");
    let mut remote_client = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect loopback");
    let (mut gateway_side, _) = listener.accept().await.expect("accept loopback");
    let settings = context.settings_snapshot();
    let write_task = tokio::spawn(async move {
        let result =
            write_response(&mut gateway_side, &mut response, Instant::now(), &settings).await;
        (result, response)
    });

    let mut received = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !received.windows(5).any(|window| window == b"delta") {
        let read = remote_client
            .read(&mut buffer)
            .await
            .expect("read first chunk");
        assert!(read > 0, "gateway closed before the first chunk arrived");
        received.extend_from_slice(&buffer[..read]);
    }
    let disconnect_at = Instant::now();
    drop(remote_client);

    let (result, response) = tokio::time::timeout(Duration::from_secs(1), write_task)
        .await
        .expect("streaming write must return promptly after client disconnect")
        .expect("write task join");
    let release_elapsed = disconnect_at.elapsed();
    assert!(result.is_err(), "client disconnect must fail the write");
    assert!(
        release_elapsed < Duration::from_secs(1),
        "streaming write returned {release_elapsed:?} after client disconnect"
    );
    assert_eq!(response.stream_outcome, GatewayStreamOutcome::Canceled);

    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (0, 0),
        "API key slot released after client disconnect",
    )
    .await;
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (0, 0),
        "channel slot released after client disconnect",
    )
    .await;
    assert_eq!(api_key_tpm_current(&context, &key_id, &key_config), 0);
    assert_eq!(
        channel_status(&context, &channel_id, &channel_config)
            .overall
            .expect("overall")
            .tpm
            .expect("tpm status")
            .current,
        0
    );

    // The upstream connection must be dropped right after the client abort.
    let upstream_closed = loop {
        if let Some(closed_at) = *upstream_closed_at.lock().unwrap() {
            break closed_at;
        }
        assert!(
            disconnect_at.elapsed() < Duration::from_secs(1),
            "upstream connection was not closed after client disconnect"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let upstream_close_elapsed = upstream_closed.duration_since(disconnect_at);
    assert!(
        upstream_close_elapsed < Duration::from_secs(1),
        "upstream closed {upstream_close_elapsed:?} after client disconnect"
    );

    // The next normal streaming request is admitted immediately.
    let next = route_request(
        &with_api_key(chat_request(&path, "public-model", true), &secret),
        &context,
    )
    .await;
    assert_eq!(next.status_code, 200, "{:?}", next.body);
    assert!(next.is_streaming);
    assert_eq!(captured.lock().unwrap().len(), 2);
    drop(next);
    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (0, 0),
        "API key slot released after next request dropped",
    )
    .await;
    wait_for_overall_concurrency(
        &context,
        &channel_id,
        &channel_config,
        (0, 0),
        "channel slot released after next request dropped",
    )
    .await;
}

#[test]
fn api_key_total_requests_quota_rolls_back_on_403_and_blocks_after_success() {
    let (_dir, db, context) = setup();
    let (url_a, captured_a) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
    let (url_b, captured_b) = spawn_scripted_chat_upstream(scripted_ok_replies(1));
    let channel_a = create_custom_channel(&db, &url_a, "sk-a", None);
    let channel_b = create_custom_channel(&db, &url_b, "sk-b", None);
    install_route(
        &db,
        "smart-a",
        "failover",
        vec![target_for_custom("target-a", &channel_a, 0)],
    );
    install_route(
        &db,
        "smart-b",
        "failover",
        vec![target_for_custom("target-b", &channel_b, 0)],
    );
    let (key_id, secret) = create_test_api_key(
        &db,
        "Quota key",
        ApiKeyAccessScope::Selected,
        &[channel_a.as_str()],
        None,
        Some(1),
        None,
    );
    enable_api_key_auth(&db, &context);
    let router_path = "/plugin/model-router/v1/chat/completions";

    // The model route only offers a channel this key may not use: 403 is not
    // usage, so the reserved request must be rolled back.
    let forbidden = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(router_path, "smart-b", false), &secret),
        &context,
    ));
    assert_eq!(forbidden.status_code, 403, "{:?}", forbidden.body);
    assert_eq!(
        forbidden.error_category.as_deref(),
        Some("api_key_channel_forbidden")
    );
    assert!(forbidden.api_key_id.is_none());
    assert!(captured_b.lock().unwrap().is_empty());
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(0),
        "a 403 channel rejection must roll back the reserved request"
    );

    // The allowed route succeeds and consumes the single reserved request.
    let allowed = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(router_path, "smart-a", false), &secret),
        &context,
    ));
    assert_eq!(allowed.status_code, 200, "{:?}", allowed.body);
    assert_eq!(allowed.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(captured_a.lock().unwrap().len(), 1);
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1)
    );

    // The next request is rejected by the all-time request quota.
    let exhausted = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(router_path, "smart-a", false), &secret),
        &context,
    ));
    assert_api_key_quota_response(&exhausted, "api_key_request_quota_exhausted");
    assert_eq!(captured_a.lock().unwrap().len(), 1);
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1)
    );
}

#[test]
fn api_key_total_requests_quota_rolls_back_when_rate_limit_rejects() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| config.rpm = Some(1));
    let (key_id, secret) = create_test_api_key(
        &db,
        "Quota rollback key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit),
        Some(2),
        None,
    );
    enable_api_key_auth(&db, &context);
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1)
    );

    // The second request reserves the remaining request quota, then is rejected
    // by the key's RPM limiter: the reservation must be rolled back.
    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_rate_limit_response(&second, "api_key_rpm_exhausted");
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1),
        "a rate-limit rejection must roll back the reserved request"
    );
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn api_key_total_cost_quota_records_observability_cost_and_blocks_next_request() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.request_log_enabled = true;
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_COMPLETION_LARGE_USAGE_BODY,
        &[],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    insert_model_pricing(&db, "public-model", "100", "100");
    insert_model_pricing(&db, "vendor-model", "100", "100");
    let (key_id, secret) = create_test_api_key(
        &db,
        "Cost quota key",
        ApiKeyAccessScope::All,
        &[],
        None,
        None,
        Some("0.01"),
    );
    enable_api_key_auth(&db, &context);
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let request = with_api_key(chat_request(&path, "public-model", false), &secret);
    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));

    // Real observability write-back: 60 input + 60 output tokens at $100/M
    // costs $0.012, exceeding the $0.01 quota.
    let now = Utc::now();
    super::observability::record_gateway_observability(
        &request, &response, &context, now, now,
    );
    let stored_cost = stored_api_key_cost(&db, &key_id);
    assert!(
        stored_cost > Decimal::from_str_exact("0.01").unwrap(),
        "stored cost {stored_cost} must exceed the quota"
    );

    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_quota_response(&second, "api_key_cost_quota_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn api_key_dual_quota_stops_at_request_limit_first() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(2));
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let (key_id, secret) = create_test_api_key(
        &db,
        "Request-first key",
        ApiKeyAccessScope::All,
        &[],
        None,
        Some(1),
        Some("100"),
    );
    enable_api_key_auth(&db, &context);
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let first = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_eq!(first.status_code, 200, "{:?}", first.body);
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1)
    );

    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_quota_response(&second, "api_key_request_quota_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn api_key_dual_quota_stops_at_cost_limit_first_without_consuming_requests() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.request_log_enabled = true;
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "200 OK",
        CHAT_COMPLETION_LARGE_USAGE_BODY,
        &[],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    insert_model_pricing(&db, "public-model", "100", "100");
    insert_model_pricing(&db, "vendor-model", "100", "100");
    let (key_id, secret) = create_test_api_key(
        &db,
        "Cost-first key",
        ApiKeyAccessScope::All,
        &[],
        None,
        Some(100),
        Some("0.01"),
    );
    enable_api_key_auth(&db, &context);
    let path = format!("/plugin/{channel_id}/v1/chat/completions");

    let request = with_api_key(chat_request(&path, "public-model", false), &secret);
    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    let now = Utc::now();
    super::observability::record_gateway_observability(
        &request, &response, &context, now, now,
    );
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1)
    );

    let second = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(&path, "public-model", false), &secret),
        &context,
    ));
    assert_api_key_quota_response(&second, "api_key_cost_quota_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1),
        "a cost-quota rejection must not consume a request reservation"
    );
}

// ---- gateway takeover API key rate limits & quotas -------------------------

fn insert_claude_takeover_provider_with_key(
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    plugin_provider_id: &str,
    plugin_spec: &str,
    api_key: &str,
) {
    db.with_conn(|conn| {
        db_create(
            conn,
            DbTable::CliProvider(Cli::Claude),
            &json!({
                "name": "Takeover provider",
                "category": "custom",
                "settings_config": serde_json::to_string(&json!({
                    "env": {
                        "ANTHROPIC_AUTH_TOKEN": api_key,
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123"
                    }
                }))
                .expect("settings json"),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
                "sort_index": 0,
                "meta": {
                    "apiFormat": "anthropic_messages",
                    "pluginProvider": {
                        "pluginSpec": plugin_spec,
                        "providerId": plugin_provider_id,
                        "accountStrategy": "auto_rotate"
                    }
                }
            }),
        )
    })
    .expect("insert takeover provider");
    context.clear_provider_cache().expect("clear provider cache");
}

fn insert_claude_custom_channel_takeover_provider(
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    sort_index: i64,
    channel_id: &str,
    api_key: &str,
) {
    db.with_conn(|conn| {
        db_create(
            conn,
            DbTable::CliProvider(Cli::Claude),
            &json!({
                "name": format!("Takeover custom {sort_index}"),
                "category": "custom",
                "settings_config": serde_json::to_string(&json!({
                    "env": {
                        "ANTHROPIC_AUTH_TOKEN": api_key,
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123"
                    }
                }))
                .expect("settings json"),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
                "sort_index": sort_index,
                "meta": {
                    "apiFormat": "anthropic_messages",
                    "pluginProvider": {
                        "pluginSpec": custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
                        "providerId": channel_id,
                        "accountStrategy": "auto_rotate"
                    }
                }
            }),
        )
    })
    .expect("insert custom channel takeover provider");
    context.clear_provider_cache().expect("clear provider cache");
}

fn anthropic_takeover_request(model: &str, stream: bool) -> DebugHttpRequest {
    let body = serde_json::to_vec(&json!({
        "model": model,
        "max_tokens": 16,
        "stream": stream,
        "messages": [{"role": "user", "content": "hi"}],
    }))
    .expect("anthropic body");
    debug_request("POST", "/anthropic/v1/messages", &body)
}

#[test]
fn takeover_path_api_key_quota_blocks_after_success_and_records_usage() {
    let (_dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.request_log_enabled = true;
    });
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("200 OK", CHAT_COMPLETION_LARGE_USAGE_BODY, &[]),
        mock_reply("200 OK", CHAT_COMPLETION_LARGE_USAGE_BODY, &[]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    insert_model_pricing(&db, "public-model", "100", "100");
    insert_model_pricing(&db, "vendor-model", "100", "100");
    let (key_id, secret) = create_test_api_key(
        &db,
        "Takeover quota key",
        ApiKeyAccessScope::All,
        &[],
        None,
        Some(1),
        None,
    );
    enable_api_key_auth(&db, &context);
    insert_claude_custom_channel_takeover_provider(&db, &context, 0, &channel_id, &secret);

    let request = anthropic_takeover_request("public-model", false);
    let first = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(
        first.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    let now = Utc::now();
    super::observability::record_gateway_observability(&request, &first, &context, now, now);
    assert!(stored_api_key_cost(&db, &key_id) > Decimal::ZERO);
    let summary = crate::plugins::api_keys::usage::api_key_usage_summary(&db, &key_id)
        .expect("api key usage summary");
    assert_eq!(summary.request_count, 1);
    assert_eq!(summary.total_tokens, 120);

    let second = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_api_key_quota_response(&second, "api_key_request_quota_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn takeover_path_api_key_rpm_rejects_second_request_without_attribution() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(scripted_ok_replies(3));
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| config.rpm = Some(1));
    let (key_id, secret) = create_test_api_key(
        &db,
        "Takeover rpm key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    insert_claude_custom_channel_takeover_provider(&db, &context, 0, &channel_id, &secret);

    let first = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_eq!(
        first.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    let key_config = key_rate_limit.to_channel_rate_limit_config();
    assert_eq!(api_key_rpm_current(&context, &key_id, &key_config), 1);

    let second = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_api_key_rate_limit_response(&second, "api_key_rpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn takeover_path_api_key_concurrency_rejects_third_and_releases_stream_slot() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply(
            "200 OK",
            CHAT_STREAM_LARGE_USAGE_BODY,
            &[("Content-Type", "text/event-stream")],
        ),
        mock_reply("200 OK", CHAT_COMPLETION_LARGE_USAGE_BODY, &[]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| {
        config.max_concurrent = Some(1);
        config.queue_size = Some(1);
    });
    let (key_id, secret) = create_test_api_key(
        &db,
        "Takeover concurrency key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    insert_claude_custom_channel_takeover_provider(&db, &context, 0, &channel_id, &secret);
    let key_config = key_rate_limit.to_channel_rate_limit_config();

    let mut first = route_request(&anthropic_takeover_request("public-model", true), &context).await;
    assert_eq!(
        first.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    assert!(first.is_streaming);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (1, 0)
    );

    let queued_request = anthropic_takeover_request("public-model", false);
    let queued_context = context.clone();
    let queued_task = tokio::spawn(async move {
        route_request(&queued_request, &queued_context).await
    });
    wait_for_api_key_concurrency(
        &context,
        &key_id,
        &key_config,
        (1, 1),
        "second request queued on the takeover key slot",
    )
    .await;

    let third = route_request(&anthropic_takeover_request("public-model", false), &context).await;
    assert_api_key_rate_limit_response(&third, "api_key_concurrency_queue_full");
    assert_eq!(captured.lock().unwrap().len(), 1);

    let mut stream = first.body_stream.take().expect("stream body");
    while let Some(chunk) = stream.next().await {
        chunk.expect("stream chunk");
    }
    drop(first);
    let second = queued_task.await.expect("queued request task");
    assert_eq!(
        second.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&second.body)
    );
    assert_eq!(second.api_key_id.as_deref(), Some(key_id.as_str()));
    drop(second);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (0, 0),
        "completed non-streaming response must release its concurrency slot"
    );
}

#[test]
fn takeover_path_api_key_tpm_write_back_rejects_next_request() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("200 OK", CHAT_COMPLETION_LARGE_USAGE_BODY, &[]),
        mock_reply("200 OK", CHAT_COMPLETION_LARGE_USAGE_BODY, &[]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| config.tpm = Some(120));
    let (key_id, secret) = create_test_api_key(
        &db,
        "Takeover tpm key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        None,
        None,
    );
    enable_api_key_auth(&db, &context);
    insert_claude_custom_channel_takeover_provider(&db, &context, 0, &channel_id, &secret);
    let key_config = key_rate_limit.to_channel_rate_limit_config();

    let first = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_eq!(
        first.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    assert_eq!(first.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(api_key_tpm_current(&context, &key_id, &key_config), 120);

    let second = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_api_key_rate_limit_response(&second, "api_key_tpm_exhausted");
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn takeover_outer_failover_rolls_back_api_key_quota_and_concurrency() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply(
            "502 Bad Gateway",
            r#"{"error":{"message":"upstream overloaded"}}"#,
            &[],
        ),
        mock_reply("200 OK", CHAT_COMPLETION_LARGE_USAGE_BODY, &[]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    install_route(
        &db,
        "public-model",
        "failover",
        vec![target_for_custom("target-a", &channel_id, 0)],
    );
    let key_rate_limit = api_key_rate_limit_config(|config| {
        config.max_concurrent = Some(1);
        config.queue_size = Some(1);
        config.queue_timeout_ms = Some(200);
    });
    let (key_id, secret) = create_test_api_key(
        &db,
        "Takeover failover key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        Some(1),
        None,
    );
    enable_api_key_auth(&db, &context);
    insert_claude_takeover_provider_with_key(
        &db,
        &context,
        "model-router",
        "builtin:model-router",
        &secret,
    );
    insert_claude_custom_channel_takeover_provider(&db, &context, 1, &channel_id, &secret);
    let key_config = key_rate_limit.to_channel_rate_limit_config();

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));
    assert!(response.failover);
    assert_eq!(captured.lock().unwrap().len(), 2);
    assert_eq!(
        manager(&context).api_keys().cached_quota_request_count(&key_id),
        Some(1),
        "the failed router candidate must roll back its request reservation"
    );
    drop(response);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (0, 0),
        "the failed router candidate must release its concurrency slot"
    );
}

#[test]
fn takeover_last_candidate_failure_attributes_api_key_and_keeps_quota() {
    let (_dir, db, context) = setup();
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "502 Bad Gateway",
        r#"{"error":{"message":"upstream overloaded"}}"#,
        &[],
    )]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-upstream", None);
    let key_rate_limit = api_key_rate_limit_config(|config| {
        config.max_concurrent = Some(1);
        config.queue_size = Some(1);
        config.queue_timeout_ms = Some(200);
    });
    let (key_id, secret) = create_test_api_key(
        &db,
        "Takeover last candidate key",
        ApiKeyAccessScope::All,
        &[],
        Some(key_rate_limit.clone()),
        Some(1),
        None,
    );
    enable_api_key_auth(&db, &context);
    insert_claude_custom_channel_takeover_provider(&db, &context, 0, &channel_id, &secret);
    let key_config = key_rate_limit.to_channel_rate_limit_config();

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model", false),
        &context,
    ));
    assert_eq!(
        response.status_code,
        502,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(captured.lock().unwrap().len(), 1);
    assert_eq!(
        response.api_key_id.as_deref(),
        Some(key_id.as_str()),
        "the returned last-candidate failure must be attributed to the key"
    );
    assert_eq!(
        manager(&context)
            .api_keys()
            .cached_quota_request_count(&key_id),
        Some(1),
        "the returned last-candidate failure must consume its request reservation"
    );
    drop(response);
    assert_eq!(
        api_key_concurrency_counts(&context, &key_id, &key_config),
        (0, 0),
        "the returned last-candidate failure must release its concurrency slot"
    );
}

// ---- security audit columns (schema v44) -----------------------------------

#[tokio::test]
async fn security_audit_columns_persist_and_are_searchable_for_plugin_api_key_requests() {
    let (dir, db, context) = setup_with_paths(Vec::new(), |settings| {
        settings.request_log_enabled = true;
        settings.metrics_enabled = true;
    });
    let paths = ProxyGatewayPaths::new(dir.path());
    let second_reply_body = CHAT_COMPLETION_OK_BODY.replace("chatcmpl-test", "chatcmpl-open");
    let (base_url, _captured) = spawn_scripted_chat_upstream(vec![
        mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
        mock_reply("200 OK", &second_reply_body, &[]),
    ]);
    let channel_id = create_custom_channel(&db, &base_url, "sk-test", None);
    let (key_id, secret) = create_test_api_key(
        &db,
        "审计 Key",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
        None,
        None,
        None,
    );
    enable_api_key_auth(&db, &context);

    let raw_user_agent = format!("AuditAgent/1.0\tX-Test\t{}", "b".repeat(300));
    let expected_user_agent =
        sanitize_user_agent(Some(&raw_user_agent)).expect("sanitized user agent");
    assert_eq!(expected_user_agent.chars().count(), 256);
    assert!(expected_user_agent.starts_with("AuditAgent/1.0 X-Test "));

    let mut request = with_api_key(direct_chat_request(&channel_id, false), &secret);
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("user-agent"));
    request
        .headers
        .push(("User-Agent".to_string(), raw_user_agent));

    let options = GatewayRequestOptions {
        is_loopback_peer: true,
        peer_ip: Some("::ffff:192.0.2.10".parse().expect("peer ip")),
        ..Default::default()
    };
    let response = route_request_with_options(&request, &context, &options).await;
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.client_ip.as_deref(), Some("192.0.2.10"));
    assert_eq!(
        response.user_agent.as_deref(),
        Some(expected_user_agent.as_str())
    );
    assert_eq!(response.auth_outcome.as_deref(), Some("api_key"));
    assert_eq!(response.api_key_name.as_deref(), Some("审计 Key"));
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));

    super::observability::record_gateway_observability(
        &request,
        &response,
        &context,
        Utc::now(),
        Utc::now(),
    );
    let persisted = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters::default(),
        0,
        10,
        false,
    )
    .expect("request logs");
    let item = persisted
        .data
        .iter()
        .find(|item| item.client_ip.as_deref() == Some("192.0.2.10"))
        .expect("persisted row");
    assert_eq!(
        item.user_agent.as_deref(),
        Some(expected_user_agent.as_str())
    );
    assert_eq!(item.auth_outcome.as_deref(), Some("api_key"));
    assert_eq!(item.api_key_name.as_deref(), Some("审计 Key"));
    let trace_id = item.trace_id.clone();

    let detail = crate::coding::proxy_gateway::usage_stats::request_log_detail_from_summary(
        &db, &trace_id,
    )
    .expect("detail")
    .expect("detail row");
    assert_eq!(detail.summary.client_ip.as_deref(), Some("192.0.2.10"));
    assert_eq!(
        detail.summary.user_agent.as_deref(),
        Some(expected_user_agent.as_str())
    );
    assert_eq!(detail.summary.auth_outcome.as_deref(), Some("api_key"));
    assert_eq!(detail.summary.api_key_name.as_deref(), Some("审计 Key"));

    let jsonl_detail = crate::coding::proxy_gateway::request_log::get_request_log_detail(
        &paths, &trace_id,
    )
    .expect("jsonl detail")
    .expect("jsonl row");
    assert_eq!(
        jsonl_detail.summary.client_ip.as_deref(),
        Some("192.0.2.10")
    );
    assert_eq!(
        jsonl_detail.summary.user_agent.as_deref(),
        Some(expected_user_agent.as_str())
    );
    assert_eq!(jsonl_detail.summary.auth_outcome.as_deref(), Some("api_key"));
    assert_eq!(jsonl_detail.summary.api_key_name.as_deref(), Some("审计 Key"));

    // Deleting the key keeps the name snapshot on historical rows.
    crate::plugins::api_keys::store::delete_api_key(&db, &key_id).expect("delete key");
    manager(&context)
        .api_keys()
        .refresh(&db)
        .expect("refresh keys");
    let after_delete =
        crate::coding::proxy_gateway::usage_stats::request_log_detail_from_summary(&db, &trace_id)
            .expect("detail")
            .expect("detail row");
    assert_eq!(
        after_delete.summary.api_key_name.as_deref(),
        Some("审计 Key")
    );
    assert_eq!(after_delete.summary.auth_outcome.as_deref(), Some("api_key"));

    // Search by client IP and by API key name.
    let by_ip = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            search: Some("192.0.2.10".to_string()),
            ..Default::default()
        },
        0,
        10,
        false,
    )
    .expect("search by ip");
    assert_eq!(by_ip.total, 1);
    assert_eq!(by_ip.data[0].trace_id, trace_id);
    let by_name = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            search: Some("审计".to_string()),
            ..Default::default()
        },
        0,
        10,
        false,
    )
    .expect("search by key name");
    assert_eq!(by_name.total, 1);
    assert_eq!(by_name.data[0].trace_id, trace_id);
    let no_match = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            search: Some("203.0.113.77".to_string()),
            ..Default::default()
        },
        0,
        10,
        false,
    )
    .expect("search miss");
    assert_eq!(no_match.total, 0);

    // 401 invalid API key.
    let unauthorized_request = direct_chat_request(&channel_id, false);
    let unauthorized_options = GatewayRequestOptions {
        is_loopback_peer: true,
        peer_ip: Some("192.0.2.11".parse().expect("peer ip")),
        ..Default::default()
    };
    let unauthorized =
        route_request_with_options(&unauthorized_request, &context, &unauthorized_options).await;
    assert_eq!(unauthorized.status_code, 401);
    assert_eq!(
        unauthorized.auth_outcome.as_deref(),
        Some("rejected_invalid_key")
    );
    assert!(unauthorized.api_key_name.is_none());
    super::observability::record_gateway_observability(
        &unauthorized_request,
        &unauthorized,
        &context,
        Utc::now(),
        Utc::now(),
    );
    let rejected_logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            search: Some("192.0.2.11".to_string()),
            ..Default::default()
        },
        0,
        10,
        false,
    )
    .expect("rejected logs");
    assert_eq!(rejected_logs.total, 1);
    assert_eq!(
        rejected_logs.data[0].auth_outcome.as_deref(),
        Some("rejected_invalid_key")
    );
    assert!(rejected_logs.data[0].api_key_name.is_none());

    // 403 channel-forbidden API key.
    let (_restricted_key_id, restricted_secret) = create_test_api_key(
        &db,
        "受限 Key",
        ApiKeyAccessScope::Selected,
        &["other-channel"],
        None,
        None,
        None,
    );
    manager(&context)
        .api_keys()
        .refresh(&db)
        .expect("refresh keys");
    let forbidden_request = with_api_key(direct_chat_request(&channel_id, false), &restricted_secret);
    let forbidden_options = GatewayRequestOptions {
        is_loopback_peer: true,
        peer_ip: Some("192.0.2.12".parse().expect("peer ip")),
        ..Default::default()
    };
    let forbidden =
        route_request_with_options(&forbidden_request, &context, &forbidden_options).await;
    assert_eq!(
        forbidden.status_code,
        403,
        "{}",
        String::from_utf8_lossy(&forbidden.body)
    );
    assert_eq!(forbidden.auth_outcome.as_deref(), Some("rejected_channel"));
    assert_eq!(forbidden.api_key_name.as_deref(), Some("受限 Key"));
    super::observability::record_gateway_observability(
        &forbidden_request,
        &forbidden,
        &context,
        Utc::now(),
        Utc::now(),
    );
    let forbidden_logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            search: Some("192.0.2.12".to_string()),
            ..Default::default()
        },
        0,
        10,
        false,
    )
    .expect("forbidden logs");
    assert_eq!(forbidden_logs.total, 1);
    assert_eq!(
        forbidden_logs.data[0].auth_outcome.as_deref(),
        Some("rejected_channel")
    );
    assert_eq!(
        forbidden_logs.data[0].api_key_name.as_deref(),
        Some("受限 Key")
    );

    // Loopback request with key authentication disabled.
    store::set_api_key_auth_enabled(&db, false).expect("disable API key auth");
    manager(&context)
        .api_keys()
        .refresh(&db)
        .expect("refresh keys");
    let open_request = direct_chat_request(&channel_id, false);
    let open_options = GatewayRequestOptions {
        is_loopback_peer: true,
        peer_ip: Some("192.0.2.13".parse().expect("peer ip")),
        ..Default::default()
    };
    let open = route_request_with_options(&open_request, &context, &open_options).await;
    assert_eq!(
        open.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&open.body)
    );
    assert_eq!(open.auth_outcome.as_deref(), Some("loopback_open"));
    assert!(open.api_key_name.is_none());
    super::observability::record_gateway_observability(
        &open_request,
        &open,
        &context,
        Utc::now(),
        Utc::now(),
    );
    let open_logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &GatewayRequestLogFilters {
            search: Some("192.0.2.13".to_string()),
            ..Default::default()
        },
        0,
        10,
        false,
    )
    .expect("open logs");
    assert_eq!(open_logs.total, 1);
    assert_eq!(
        open_logs.data[0].auth_outcome.as_deref(),
        Some("loopback_open")
    );
    assert!(open_logs.data[0].api_key_name.is_none());
}
