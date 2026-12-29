//! End-to-end regressions for channel rate limiting across gateway forwarding,
//! model routing, per-credential scheduling, concurrency queues and TPM
//! write-back.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::{json, Value};

use super::channel_rate_limit;
use super::http_io::{write_response, DebugHttpRequest, DebugHttpResponse};
use super::upstream::{route_request, route_request_with_options, GatewayRequestOptions};
use super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::types::ProxyGatewaySettings;
use crate::db::helpers::db_put;
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;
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
    custom_channels::create_custom_channel(
        db,
        CustomChannelCreateInput {
            name: "Rate Limited Channel".to_string(),
            protocol: "openai-chat".to_string(),
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            key_strategy: None,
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
