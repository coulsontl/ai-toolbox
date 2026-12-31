//! Gateway HTTP regressions for the built-in model router.
//!
//! The Bun host is not available in unit tests, so the transport seam in
//! `upstream.rs` replaces only the per-target send; routing, sticky state,
//! failover, privacy and the middleware tail all stay real.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::http_io::{json_response, DebugHttpRequest, DebugHttpResponse};
use super::upstream::{
    authorize_server_fail_closed_request_with_mode, route_request, route_request_with_options,
    set_model_router_test_sender, strip_gateway_api_key_query, GatewayRequestOptions,
};
use super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::model_health::GatewayFailureKind;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    AppProxyConfig, GatewayCliKey, GatewayModelHealthScope, ModelHealthStateKind,
    ProxyGatewaySettings,
};
use crate::db::helpers::{db_create, db_put};
use crate::db::schema::{Cli, DbTable};
use crate::db::SqliteDbState;
use crate::plugins::api_keys::store::create_api_key;
use crate::plugins::api_keys::types::{
    ApiKeyAccessScope, ApiKeyRateLimitConfig, CreatePluginApiKeyInput,
};
use crate::plugins::custom_channels;
use crate::plugins::gateway_bridge::{PluginModelInfo, PluginProviderRow};
use crate::plugins::model_router::{
    set_model_route_enabled, upsert_model_route, ModelRouteTargetInput, ModelRouteTargetWhen,
    PluginModelRouteRecord, PluginModelRouteUpsertInput,
};
use crate::plugins::store::{set_api_key_auth_enabled, set_api_key_network_access};

type TestSenderResult = Result<DebugHttpResponse, (String, GatewayFailureKind)>;
type TestSenderFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = TestSenderResult> + Send>>;

struct SenderGuard;

impl Drop for SenderGuard {
    fn drop(&mut self) {
        set_model_router_test_sender(None);
    }
}

fn install_test_sender(
    sender: impl Fn(String, String, AiProtocol, String) -> TestSenderFuture + Send + Sync + 'static,
) -> SenderGuard {
    set_model_router_test_sender(Some(Arc::new(sender)));
    SenderGuard
}

fn ok_response(provider_id: &str, upstream_model_id: &str) -> DebugHttpResponse {
    json_response(
        200,
        "OK",
        json!({
            "ok": true,
            "channel": provider_id,
            "upstream_model": upstream_model_id,
        }),
        "test",
        None,
        "model router test sender",
    )
}

fn responses_provider_row(id: &str) -> PluginProviderRow {
    let mut row = provider_row(id);
    row.npm = "@ai-sdk/openai".to_string();
    for model in &mut row.models {
        model.npm = "@ai-sdk/openai".to_string();
    }
    row
}

fn sse_test_response(
    chunks: Vec<&'static str>,
    upstream_request_body: Vec<u8>,
) -> DebugHttpResponse {
    let mut response = json_response(
        200,
        "OK",
        json!({}),
        "test",
        None,
        "model router streaming test sender",
    );
    response.headers = vec![(
        "Content-Type".to_string(),
        "text/event-stream".to_string(),
    )];
    response.is_streaming = true;
    let stream = futures_util::stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<Vec<u8>, String>(chunk.as_bytes().to_vec())),
    );
    response.body_stream = Some(Box::pin(stream));
    response.upstream_request_body = Some(upstream_request_body);
    response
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

fn chat_request(session: Option<&str>) -> DebugHttpRequest {
    let mut request = debug_request(
        "POST",
        "/plugin/model-router/v1/chat/completions",
        br#"{"model":"smart-model","messages":[{"role":"user","content":"hi"}]}"#,
    );
    if let Some(session) = session {
        request
            .headers
            .push(("x-session-id".to_string(), session.to_string()));
    }
    request
}

fn send_chat(context: &GatewayRuntimeContext, session: Option<&str>) -> DebugHttpResponse {
    crate::host::async_runtime::block_on(route_request(&chat_request(session), context))
}

fn chat_request_for_model(model: &str) -> DebugHttpRequest {
    let body = chat_body(json!({
        "model": model,
        "messages": [{"role": "user", "content": "hi"}],
    }));
    debug_request("POST", "/plugin/model-router/v1/chat/completions", &body)
}

fn send_chat_for_model(context: &GatewayRuntimeContext, model: &str) -> DebugHttpResponse {
    crate::host::async_runtime::block_on(route_request(&chat_request_for_model(model), context))
}

fn payment_required_response(body: Value) -> DebugHttpResponse {
    json_response(
        402,
        "Payment Required",
        body,
        "test",
        None,
        "simulated upstream 402",
    )
}

fn target_for_model(
    id: &str,
    provider_id: &str,
    target_model: &str,
    priority: i32,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        id: Some(id.to_string()),
        provider_id: provider_id.to_string(),
        target_model: target_model.to_string(),
        weight: Some(100),
        priority: Some(priority),
        ..ModelRouteTargetInput::default()
    }
}

fn create_test_plugin_key(
    db: &SqliteDbState,
    name: &str,
    allowed_channels: &[&str],
    enabled: bool,
) -> (String, String) {
    create_test_plugin_key_with_ips(db, name, allowed_channels, &[], enabled)
}

fn create_test_plugin_key_with_ips(
    db: &SqliteDbState,
    name: &str,
    allowed_channels: &[&str],
    allowed_ips: &[&str],
    enabled: bool,
) -> (String, String) {
    let (record, secret) = create_api_key(
        db,
        CreatePluginApiKeyInput {
            name: name.to_string(),
            remark: None,
            key: None,
            channel_scope: None,
            allowed_channel_ids: Some(
                allowed_channels
                    .iter()
                    .map(|channel| channel.to_string())
                    .collect(),
            ),
            tool_scope: None,
            allowed_tool_names: None,
            allowed_ips: Some(allowed_ips.iter().map(|ip| ip.to_string()).collect()),
            enabled: Some(enabled),
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create plugin API key");
    (record.id, secret)
}

fn create_test_scoped_plugin_key(
    db: &SqliteDbState,
    name: &str,
    channel_scope: Option<ApiKeyAccessScope>,
    allowed_channels: &[&str],
    tool_scope: Option<ApiKeyAccessScope>,
    allowed_tools: &[&str],
) -> (String, String) {
    let (record, secret) = create_api_key(
        db,
        CreatePluginApiKeyInput {
            name: name.to_string(),
            channel_scope,
            allowed_channel_ids: Some(
                allowed_channels
                    .iter()
                    .map(|channel| channel.to_string())
                    .collect(),
            ),
            tool_scope,
            allowed_tool_names: Some(
                allowed_tools
                    .iter()
                    .map(|tool| tool.to_string())
                    .collect(),
            ),
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create scoped plugin API key");
    (record.id, secret)
}

fn remote_options(peer_ip: &str) -> GatewayRequestOptions {
    GatewayRequestOptions {
        is_loopback_peer: false,
        peer_ip: Some(peer_ip.parse().expect("peer IP")),
        ..GatewayRequestOptions::default()
    }
}

fn set_network_access(
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
    allow_remote: bool,
    allowed_ips: &[&str],
) {
    set_api_key_network_access(
        db,
        allow_remote,
        allowed_ips.iter().map(|ip| ip.to_string()).collect(),
    )
    .expect("set plugin API key network access");
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .api_keys()
        .refresh(db)
        .expect("refresh plugin API keys");
}

fn enable_plugin_api_key_auth(db: &SqliteDbState, context: &GatewayRuntimeContext) {
    set_api_key_auth_enabled(db, true).expect("enable plugin API key auth");
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .api_keys()
        .refresh(db)
        .expect("refresh plugin API keys");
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

fn without_api_key(mut request: DebugHttpRequest) -> DebugHttpRequest {
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    request
}

fn provider_row(id: &str) -> PluginProviderRow {
    provider_row_with_models(id, &["vendor-model"])
}

fn provider_row_with_models(id: &str, model_ids: &[&str]) -> PluginProviderRow {
    PluginProviderRow {
        id: id.to_string(),
        spec: format!("plugin-{id}"),
        name: format!("Channel {id}"),
        api: format!("https://{id}.example/v1"),
        npm: "@ai-sdk/openai-compatible".to_string(),
        models: model_ids
            .iter()
            .map(|model_id| PluginModelInfo {
                id: (*model_id).to_string(),
                name: (*model_id).to_string(),
                npm: "@ai-sdk/openai-compatible".to_string(),
                ..PluginModelInfo::default()
            })
            .collect(),
        ..PluginProviderRow::default()
    }
}

fn target(provider_id: &str, weight: u32, priority: i32) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        provider_id: provider_id.to_string(),
        target_model: "vendor-model".to_string(),
        weight: Some(weight),
        priority: Some(priority),
        ..ModelRouteTargetInput::default()
    }
}

fn target_with_id(
    id: &str,
    provider_id: &str,
    weight: u32,
    priority: i32,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        id: Some(id.to_string()),
        ..target(provider_id, weight, priority)
    }
}

fn when(condition: Value) -> ModelRouteTargetWhen {
    ModelRouteTargetWhen {
        enabled: true,
        condition: Some(serde_json::from_value(condition).expect("condition json")),
    }
}

fn target_with_when(
    provider_id: &str,
    weight: u32,
    priority: i32,
    when: ModelRouteTargetWhen,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        when: Some(when),
        ..target(provider_id, weight, priority)
    }
}

fn chat_body(value: Value) -> Vec<u8> {
    serde_json::to_vec(&value).expect("chat body")
}

fn install_route(
    db: &SqliteDbState,
    model_id: &str,
    strategy: &str,
    targets: Vec<ModelRouteTargetInput>,
) -> PluginModelRouteRecord {
    let mut input = PluginModelRouteUpsertInput {
        model_id: model_id.to_string(),
        targets: Some(targets),
        ..PluginModelRouteUpsertInput::default()
    };
    input.load_balancer_strategy = Some(strategy.to_string());
    upsert_model_route(db, input).expect("install model route")
}

fn setup(
    rows: Vec<PluginProviderRow>,
) -> (tempfile::TempDir, SqliteDbState, GatewayRuntimeContext) {
    setup_with_settings(rows, |_| {})
}

fn setup_with_settings(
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
    let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
    manager.gateway().seed_provider_rows_for_test(rows);
    let mut settings = ProxyGatewaySettings {
        request_log_enabled: false,
        metrics_enabled: false,
        ..ProxyGatewaySettings::default()
    };
    configure(&mut settings);
    let context = GatewayRuntimeContext::new(settings, Some(db.clone()), None)
        .with_plugin_manager(manager);
    (dir, db, context)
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
    let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
    manager.gateway().seed_provider_rows_for_test(rows);
    let mut settings = ProxyGatewaySettings {
        request_log_enabled: false,
        metrics_enabled: false,
        ..ProxyGatewaySettings::default()
    };
    configure(&mut settings);
    let paths = crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(dir.path());
    let context = GatewayRuntimeContext::new(settings, Some(db.clone()), Some(paths))
        .with_plugin_manager(manager);
    (dir, db, context)
}

fn install_route_with_sticky_mode(
    db: &SqliteDbState,
    model_id: &str,
    strategy: &str,
    sticky_mode: &str,
    targets: Vec<ModelRouteTargetInput>,
) -> PluginModelRouteRecord {
    let mut input = PluginModelRouteUpsertInput {
        model_id: model_id.to_string(),
        targets: Some(targets),
        ..PluginModelRouteUpsertInput::default()
    };
    input.load_balancer_strategy = Some(strategy.to_string());
    input.sticky_mode = Some(sticky_mode.to_string());
    upsert_model_route(db, input).expect("install model route")
}

fn gateway_backend_error_body() -> DebugHttpResponse {
    json_response(
        502,
        "Bad Gateway",
        json!({"error": {"message": "upstream overloaded"}}),
        "test",
        None,
        "simulated upstream 502",
    )
}

fn record_observability(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    response: &DebugHttpResponse,
) {
    let started_at = chrono::Utc::now();
    let ended_at = chrono::Utc::now();
    super::observability::record_gateway_observability(
        request,
        response,
        context,
        started_at,
        ended_at,
    );
}

fn read_only_request_detail(
    db: &SqliteDbState,
    context: &GatewayRuntimeContext,
) -> crate::coding::proxy_gateway::types::GatewayRequestLogDetail {
    let logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        db,
        &crate::coding::proxy_gateway::types::GatewayRequestLogFilters::default(),
        0,
        10,
        true,
    )
    .expect("request logs");
    let item = logs.data.first().expect("request log row");
    crate::coding::proxy_gateway::request_log::get_request_log_detail(
        context.paths.as_ref().expect("gateway paths"),
        &item.trace_id,
    )
    .expect("read request detail")
    .expect("jsonl request detail")
}

/// A direct custom channel pointing at the mock upstream.
fn create_test_custom_channel(db: &SqliteDbState, base_url: &str) -> String {
    create_test_custom_channel_with_protocol(db, "openai-chat", base_url)
}

fn create_test_custom_channel_with_protocol(
    db: &SqliteDbState,
    protocol: &str,
    base_url: &str,
) -> String {
    custom_channels::create_custom_channel(
        db,
        custom_channels::CustomChannelCreateInput {
            name: "Custom Channel".to_string(),
            protocol: protocol.to_string(),
            base_url: base_url.to_string(),
            api_key: "sk-test-1234567890".to_string(),
            key_strategy: None,
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: vec![custom_channels::CustomChannelModel {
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
    .expect("create custom channel")
    .id
}

fn header_end_index(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

/// Minimal one-shot OpenAI-chat upstream that records the raw request.
fn spawn_mock_chat_upstream() -> (String, Arc<Mutex<String>>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock address");
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        let mut header_end: Option<(usize, usize)> = None;
        loop {
            let read = match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => break,
            };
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
        *sink.lock().unwrap() = String::from_utf8_lossy(&request).to_string();
        let body = r#"{"id":"chatcmpl-test","object":"chat.completion","created":1,"model":"public-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    });
    (format!("http://{addr}"), captured)
}

type MockReply = (String, Vec<(String, String)>, String);

const CHAT_COMPLETION_OK_BODY: &str = r#"{"id":"chatcmpl-test","object":"chat.completion","created":1,"model":"public-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#;

const ANTHROPIC_MESSAGE_OK_BODY: &str = r#"{"id":"msg_test","type":"message","role":"assistant","model":"vendor-model","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#;

fn mock_reply(
    status_line: &str,
    body: &str,
    headers: &[(&str, &str)],
) -> MockReply {
    (
        status_line.to_string(),
        headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect(),
        body.to_string(),
    )
}

/// Scripted local HTTP upstream that records every request it receives and
/// repeats the last reply if more requests arrive.
fn spawn_scripted_chat_upstream(
    replies: Vec<MockReply>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    assert!(!replies.is_empty(), "at least one scripted reply is required");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock address");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    std::thread::spawn(move || {
        let mut reply_index = 0_usize;
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            let mut header_end: Option<(usize, usize)> = None;
            loop {
                let read = match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(_) => break,
                };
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
            sink.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).to_string());
            let (status_line, headers, body) =
                &replies[reply_index.min(replies.len().saturating_sub(1))];
            reply_index += 1;
            let mut response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (name, value) in headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str("\r\n");
            response.push_str(body);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), captured)
}

fn send_direct_custom_channel_request(
    context: &GatewayRuntimeContext,
    channel_id: &str,
) -> DebugHttpResponse {
    let body = chat_body(json!({
        "model": "public-model",
        "messages": [{"role": "user", "content": "hi"}],
    }));
    let path = format!("/plugin/{channel_id}/v1/chat/completions");
    let request = debug_request("POST", &path, &body);
    crate::host::async_runtime::block_on(route_request(&request, context))
}

fn rate_limit_response(retry_after: Option<&str>, body: Value) -> DebugHttpResponse {
    let mut response = json_response(
        429,
        "Too Many Requests",
        body,
        "test",
        None,
        "simulated upstream 429",
    );
    if let Some(retry_after) = retry_after {
        response
            .headers
            .push(("Retry-After".to_string(), retry_after.to_string()));
    }
    response
}

fn streaming_chunk_response(chunks: Vec<Vec<u8>>) -> DebugHttpResponse {
    let mut response = json_response(200, "OK", json!({}), "test", None, "simulated stream");
    response.headers = vec![("Content-Type".to_string(), "text/event-stream".to_string())];
    response.is_streaming = true;
    response.body_stream = Some(Box::pin(futures_util::stream::iter(
        chunks
            .into_iter()
            .map(Ok::<Vec<u8>, String>)
            .collect::<Vec<_>>(),
    )));
    response
}

fn empty_non_stream_response() -> DebugHttpResponse {
    let mut response = json_response(200, "OK", json!({}), "test", None, "simulated empty reply");
    response.body = Vec::new();
    response
}

fn insert_plugin_provider_record(
    db: &SqliteDbState,
    cli: Cli,
    name: &str,
    sort_index: i64,
    plugin_provider_id: &str,
    plugin_spec: &str,
) {
    insert_plugin_provider_record_with_meta(
        db,
        cli,
        name,
        sort_index,
        plugin_provider_id,
        plugin_spec,
        json!({}),
    );
}

fn insert_plugin_provider_record_with_meta(
    db: &SqliteDbState,
    cli: Cli,
    name: &str,
    sort_index: i64,
    plugin_provider_id: &str,
    plugin_spec: &str,
    extra_meta: Value,
) {
    insert_plugin_provider_record_with_settings(
        db,
        cli,
        name,
        sort_index,
        plugin_provider_id,
        plugin_spec,
        extra_meta,
        json!({}),
    );
}

fn insert_plugin_provider_record_with_settings(
    db: &SqliteDbState,
    cli: Cli,
    name: &str,
    sort_index: i64,
    plugin_provider_id: &str,
    plugin_spec: &str,
    extra_meta: Value,
    settings: Value,
) {
    let mut meta = json!({
        "pluginProvider": {
            "pluginSpec": plugin_spec,
            "providerId": plugin_provider_id,
            "accountStrategy": "auto_rotate"
        }
    });
    if let (Some(meta_object), Some(extra)) = (meta.as_object_mut(), extra_meta.as_object()) {
        for (key, value) in extra {
            meta_object.insert(key.clone(), value.clone());
        }
    }
    db.with_conn(|conn| {
        db_create(
            conn,
            DbTable::CliProvider(cli),
            &json!({
                "name": name,
                "category": "custom",
                "settings_config": serde_json::to_string(&settings).expect("settings json"),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
                "sort_index": sort_index,
                "meta": meta
            }),
        )
    })
    .expect("insert plugin provider record");
}

fn insert_model_router_takeover_provider(db: &SqliteDbState) {
    insert_plugin_provider_record(
        db,
        Cli::Claude,
        "模型路由",
        0,
        "model-router",
        "builtin:model-router",
    );
}

#[test]
fn model_router_catalog_lists_only_enabled_routes() {
    let (_dir, db, context) = setup(Vec::new());
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let disabled = install_route(
        &db,
        "disabled-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    set_model_route_enabled(&db, &disabled.id, false).expect("disable route");
    // An enabled route whose targets are all disabled can never serve a
    // request, so it must not be published either.
    let mut disabled_target = target("channel-a", 100, 0);
    disabled_target.enabled = Some(false);
    install_route(&db, "no-enabled-target", "failover", vec![disabled_target]);

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/plugin/model-router/v1/models", b""),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    let ids = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["smart-model".to_string()]);

    let gemini = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/plugin/model-router/v1beta/models", b""),
        &context,
    ));
    assert_eq!(gemini.status_code, 200);
    let body: Value = serde_json::from_slice(&gemini.body).expect("json body");
    let names = body["models"]
        .as_array()
        .expect("models array")
        .iter()
        .map(|model| model["name"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(names, vec!["models/smart-model".to_string()]);
}

#[test]
fn model_router_rejects_unknown_disabled_and_empty_routes() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    // No route for the requested model: never pass through.
    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 404);
    assert_eq!(response.error_category.as_deref(), Some("model_not_found"));
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "model_not_found");

    // A disabled route behaves like a missing one.
    let route = install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    set_model_route_enabled(&db, &route.id, false).expect("disable route");
    assert_eq!(send_chat(&context, None).status_code, 404);

    // An enabled route whose only target is disabled has nothing to serve.
    set_model_route_enabled(&db, &route.id, true).expect("enable route");
    let mut disabled_target = target("channel-a", 100, 0);
    disabled_target.enabled = Some(false);
    let saved = upsert_model_route(
        &db,
        PluginModelRouteUpsertInput {
            id: Some(route.id.clone()),
            model_id: "smart-model".to_string(),
            targets: Some(vec![disabled_target]),
            ..PluginModelRouteUpsertInput::default()
        },
    )
    .expect("disable the only target");
    assert!(saved.targets.iter().all(|target| !target.enabled));
    assert_eq!(send_chat(&context, None).status_code, 404);

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "no target may be contacted"
    );
}

#[test]
fn model_router_sticky_pins_the_session_to_the_channel_that_served_it() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    let route = install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let sequence = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = sequence.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    // Priority 0 serves the first request, so the session is pinned to it.
    let first = send_chat(&context, Some("session-1"));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(first.attempt_count, 1);

    // Swap the priority layers: without sticky state channel-b would now win.
    let saved = upsert_model_route(
        &db,
        PluginModelRouteUpsertInput {
            id: Some(route.id.clone()),
            model_id: "smart-model".to_string(),
            load_balancer_strategy: Some("failover".to_string()),
            targets: Some(vec![
                target_with_id("target-a", "channel-a", 100, 5),
                target_with_id("target-b", "channel-b", 100, 0),
            ]),
            ..PluginModelRouteUpsertInput::default()
        },
    )
    .expect("swap priorities");
    assert_eq!(saved.targets.len(), 2);

    let second = send_chat(&context, Some("session-1"));
    assert_eq!(second.status_code, 200);
    assert_eq!(
        second.provider_id.as_deref(),
        Some("channel-a"),
        "the sticky channel is hoisted ahead of the priority layers"
    );
    assert_eq!(second.attempt_count, 1);

    // Another session sees the new priority order.
    let third = send_chat(&context, Some("session-2"));
    assert_eq!(third.status_code, 200);
    assert_eq!(third.provider_id.as_deref(), Some("channel-b"));

    assert_eq!(
        *sequence.lock().unwrap(),
        vec![
            "channel-a".to_string(),
            "channel-a".to_string(),
            "channel-b".to_string()
        ]
    );
}

#[test]
fn model_router_fails_over_to_the_next_priority_channel() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0), target("channel-b", 100, 1)],
    );
    let sequence = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = sequence.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Err((
                        "channel-a exploded".to_string(),
                        GatewayFailureKind::Connection,
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.requested_model.as_deref(), Some("smart-model"));
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-model"));
    assert_eq!(response.attempt_count, 2);
    assert_eq!(
        *sequence.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()]
    );
}

#[test]
fn model_router_reports_the_last_failure_with_the_real_attempt_count() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0), target("channel-b", 100, 1)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |_provider_id, _upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Err((
                    "upstream exploded".to_string(),
                    GatewayFailureKind::Upstream5xx,
                ))
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response.error_category.as_deref(),
        Some("upstream_5xx"),
        "the last failure classification is reported"
    );
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "upstream_forward_failed");
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert!(response.failover, "a cross-channel retry is a failover");
    // A transport failure must log with the same billing metadata a success
    // response would carry, otherwise failed attempts price differently.
    assert_eq!(
        response.cost_multiplier.as_deref(),
        Some("1.0"),
        "the 502 branch keeps the gateway billing multiplier"
    );
    assert_eq!(response.pricing_model_source.as_deref(), Some("upstream"));
    assert_eq!(response.fast_cost_multiplier, None);
    assert_eq!(response.ultrafast_cost_multiplier, None);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn model_router_fails_over_on_retryable_http_statuses_and_marks_failover() {
    for status in [500_u16, 503_u16, 401_u16] {
        let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
        install_route(
            &db,
            "smart-model",
            "failover",
            vec![target("channel-a", 100, 0), target("channel-b", 100, 1)],
        );
        let _guard = install_test_sender(
            move |provider_id, upstream_model_id, _protocol, _base_url| {
                Box::pin(async move {
                    if provider_id == "channel-a" {
                        Ok(json_response(
                            status,
                            "Upstream Error",
                            json!({ "error": "simulated upstream failure" }),
                            "test",
                            None,
                            "simulated upstream failure",
                        ))
                    } else {
                        Ok(ok_response(&provider_id, &upstream_model_id))
                    }
                })
            },
        );

        let response = send_chat(&context, Some(&format!("session-{status}")));
        assert_eq!(response.status_code, 200, "status {status}");
        assert_eq!(
            response.provider_id.as_deref(),
            Some("channel-b"),
            "status {status} must fail over"
        );
        assert_eq!(response.attempt_count, 2, "status {status}");
        assert!(response.failover, "status {status} is a failover");
        assert_eq!(response.requested_model.as_deref(), Some("smart-model"));
    }
}

#[test]
fn model_router_returns_the_final_http_failure_with_failover_metadata() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0), target("channel-b", 100, 1)],
    );
    let _guard = install_test_sender(
        move |_provider_id, _upstream_model_id, _protocol, _base_url| {
            Box::pin(async {
                Ok(json_response(
                    503,
                    "Service Unavailable",
                    json!({ "error": "upstream_unavailable" }),
                    "test",
                    None,
                    "every channel is unavailable",
                ))
            })
        },
    );

    let response = send_chat(&context, Some("session-all-failed"));
    assert_eq!(response.status_code, 503);
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover, "the final failure crossed channels");
    assert_eq!(response.requested_model.as_deref(), Some("smart-model"));
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
}

#[test]
fn model_router_request_schema_failure_short_circuits_the_chain() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0), target("channel-b", 100, 1)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, _upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Err((
                    format!("{provider_id} rejected the request shape"),
                    GatewayFailureKind::RequestSchema,
                ))
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 400);
    assert_eq!(response.error_category.as_deref(), Some("request_schema"));
    assert_eq!(response.attempt_count, 1);
    assert!(!response.failover);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a local shape error must not try another channel"
    );
}

#[test]
fn model_router_takeover_cli_routes_through_the_router_chain() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    insert_model_router_takeover_provider(&db);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock()
                .unwrap()
                .push((provider_id.clone(), upstream_model_id.clone()));
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"smart-model","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.requested_model.as_deref(), Some("smart-model"));
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-model"));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![("channel-a".to_string(), "vendor-model".to_string())]
    );
}

#[test]
fn direct_model_router_requests_inherit_cli_billing_defaults() {
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        // `/plugin/<id>/v1/chat/completions` borrows the Kimi conversion
        // pipeline, so its per-CLI app config is the billing default.
        settings.app_configs.insert(
            GatewayCliKey::Kimi,
            AppProxyConfig {
                cost_multiplier: Some("2.5".to_string()),
                pricing_model_source: Some("request".to_string()),
                ..AppProxyConfig::default()
            },
        );
    });
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(&chat_request(None), &context));
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response.cost_multiplier.as_deref(),
        Some("2.5"),
        "a direct model-router route inherits the CLI's app-config multiplier"
    );
    assert_eq!(
        response.pricing_model_source.as_deref(),
        Some("requested"),
        "a direct model-router route inherits the CLI's pricing source"
    );
    assert_eq!(response.fast_cost_multiplier, None);
    assert_eq!(response.ultrafast_cost_multiplier, None);
}

#[test]
fn model_router_takeover_inherits_provider_billing_metadata() {
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        // Distinct defaults prove the router does not fall back to them when
        // the takeover provider declares its own billing configuration.
        settings.app_configs.insert(
            GatewayCliKey::Claude,
            AppProxyConfig {
                cost_multiplier: Some("1.0".to_string()),
                pricing_model_source: Some("upstream".to_string()),
                ..AppProxyConfig::default()
            },
        );
    });
    insert_plugin_provider_record_with_meta(
        &db,
        Cli::Claude,
        "模型路由",
        0,
        "model-router",
        "builtin:model-router",
        json!({
            "costMultiplier": "2.5",
            "pricingModelSource": "request",
            "fastCostMultiplier": "2",
            "ultrafastCostMultiplier": "4"
        }),
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"smart-model","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(
        response.cost_multiplier.as_deref(),
        Some("2.5"),
        "the takeover provider's multiplier wins over the CLI default"
    );
    assert_eq!(response.pricing_model_source.as_deref(), Some("requested"));
    assert_eq!(
        response.fast_cost_multiplier.as_deref(),
        Some("2"),
        "tier multipliers are part of the inherited billing metadata"
    );
    assert_eq!(response.ultrafast_cost_multiplier.as_deref(), Some("4"));
}

#[test]
fn model_router_takeover_codex_catalog_uses_the_live_route_list() {
    let (_dir, db, context) = setup(Vec::new());
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    db.with_conn(|conn| {
        db_create(
            conn,
            DbTable::CliProvider(Cli::Codex),
            &json!({
                "name": "模型路由",
                "category": "custom",
                "settings_config": "{}",
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
                "meta": {
                    "pluginProvider": {
                        "pluginSpec": "builtin:model-router",
                        "providerId": "model-router",
                        "accountStrategy": "auto_rotate"
                    }
                }
            }),
        )
    })
    .expect("insert codex takeover provider");

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/openai/v1/models", b""),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    let ids = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["smart-model".to_string()]);
}

#[test]
fn model_router_fails_over_on_http_429_and_pins_the_channel_that_succeeded() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(json_response(
                        429,
                        "Too Many Requests",
                        json!({"error": "rate_limit_exceeded"}),
                        "test",
                        None,
                        "simulated upstream 429",
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let first = send_chat(&context, Some("session-429"));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(first.attempt_count, 2);
    assert_eq!(
        attempted.lock().unwrap().as_slice(),
        &["channel-a".to_string(), "channel-b".to_string()]
    );

    // Sticky cache must point to channel-b (not the failed channel-a).
    let second = send_chat(&context, Some("session-429"));
    assert_eq!(second.status_code, 200);
    assert_eq!(second.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(second.attempt_count, 1);
}

#[test]
fn model_router_count_tokens_skips_non_anthropic_targets_to_reach_an_anthropic_channel() {
    let mut anthropic_row = provider_row("channel-anthropic");
    anthropic_row.npm = "@ai-sdk/anthropic".to_string();
    anthropic_row.models[0].npm = "@ai-sdk/anthropic".to_string();
    let (_dir, db, context) = setup(vec![provider_row("channel-openai"), anthropic_row]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-openai", "channel-openai", 100, 0),
            target_with_id("target-anthropic", "channel-anthropic", 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let request = debug_request(
        "POST",
        "/plugin/model-router/v1/messages/count_tokens",
        br#"{"model":"smart-model","messages":[{"role":"user","content":"hi"}]}"#,
    );
    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-anthropic"));
    assert_eq!(
        attempted.lock().unwrap().as_slice(),
        &["channel-anthropic".to_string()]
    );
}

#[test]
fn model_router_resolves_a_one_m_context_marker_but_echoes_the_client_model() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    insert_model_router_takeover_provider(&db);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock()
                .unwrap()
                .push((provider_id.clone(), upstream_model_id.clone()));
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"smart-model[1m]","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(
        response.requested_model.as_deref(),
        Some("smart-model[1m]"),
        "the client-visible model keeps its context marker"
    );
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-model"));
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[("channel-a".to_string(), "vendor-model".to_string())],
        "the marker is stripped before the target lookup"
    );
}

#[test]
fn model_router_gemini_path_resolves_an_encoded_one_m_context_marker() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock()
                .unwrap()
                .push((provider_id.clone(), upstream_model_id.clone()));
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1beta/models/smart-model%5b1m%5d:generateContent",
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(
        response.requested_model.as_deref(),
        Some("smart-model%5b1m%5d"),
        "the Gemini path segment is echoed unchanged"
    );
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-model"));
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[("channel-a".to_string(), "vendor-model".to_string())]
    );
}

#[test]
fn model_router_delegates_to_a_router_that_sits_after_a_failing_provider() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    // The first candidate names a plugin provider that is not installed, so
    // its resolution fails locally; the router follows it in the chain.
    insert_plugin_provider_record(
        &db,
        Cli::Claude,
        "Missing channel",
        0,
        "missing-channel",
        "plugin-missing",
    );
    insert_plugin_provider_record(
        &db,
        Cli::Claude,
        "模型路由",
        1,
        "model-router",
        "builtin:model-router",
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"smart-model","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert!(
        response.failover,
        "the router answered after another provider"
    );
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &["channel-a".to_string()],
        "the router must never be sent to the Bun host as a plugin provider"
    );
}

#[test]
fn model_router_takeover_catalog_uses_the_router_when_it_is_not_first() {
    let (_dir, db, context) = setup(Vec::new());
    insert_plugin_provider_record(
        &db,
        Cli::Codex,
        "Other channel",
        0,
        "channel-other",
        "plugin-other",
    );
    insert_plugin_provider_record(
        &db,
        Cli::Codex,
        "模型路由",
        1,
        "model-router",
        "builtin:model-router",
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/openai/v1/models", b""),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    let ids = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|model| model["id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec!["smart-model".to_string()],
        "the router's live route list owns the catalog wherever it sits"
    );
}

#[test]
fn model_router_preserves_each_targets_protocol_url_and_vendor_model_id() {
    let openai_row = PluginProviderRow {
        id: "channel-openai".to_string(),
        spec: "plugin-openai".to_string(),
        name: "OpenAI Channel".to_string(),
        api: "https://channel-openai.example".to_string(),
        npm: "@ai-sdk/openai-compatible".to_string(),
        models: vec![PluginModelInfo {
            id: "public-openai".to_string(),
            name: "Public OpenAI".to_string(),
            npm: "@ai-sdk/openai-compatible".to_string(),
            url: "https://vendor-openai.example".to_string(),
            api_id: "vendor-openai".to_string(),
            ..PluginModelInfo::default()
        }],
        ..PluginProviderRow::default()
    };
    let anthropic_row = PluginProviderRow {
        id: "channel-anthropic".to_string(),
        spec: "plugin-anthropic".to_string(),
        name: "Anthropic Channel".to_string(),
        api: "https://channel-anthropic.example".to_string(),
        npm: "@ai-sdk/anthropic".to_string(),
        models: vec![PluginModelInfo {
            id: "public-anthropic".to_string(),
            name: "Public Anthropic".to_string(),
            npm: "@ai-sdk/anthropic".to_string(),
            url: "https://vendor-anthropic.example".to_string(),
            api_id: "vendor-anthropic".to_string(),
            ..PluginModelInfo::default()
        }],
        ..PluginProviderRow::default()
    };
    let (_dir, db, context) = setup(vec![openai_row, anthropic_row]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            ModelRouteTargetInput {
                provider_id: "channel-openai".to_string(),
                target_model: "public-openai".to_string(),
                weight: Some(100),
                priority: Some(0),
                ..ModelRouteTargetInput::default()
            },
            ModelRouteTargetInput {
                provider_id: "channel-anthropic".to_string(),
                target_model: "public-anthropic".to_string(),
                weight: Some(100),
                priority: Some(1),
                ..ModelRouteTargetInput::default()
            },
        ],
    );
    let seen = Arc::new(Mutex::new(
        Vec::<(String, String, AiProtocol, String)>::new(),
    ));
    let log = seen.clone();
    let _guard = install_test_sender(move |provider_id, upstream_model_id, protocol, base_url| {
        log.lock().unwrap().push((
            provider_id.clone(),
            upstream_model_id.clone(),
            protocol,
            base_url.clone(),
        ));
        Box::pin(async move {
            if provider_id == "channel-openai" {
                Ok(json_response(
                    500,
                    "Internal Server Error",
                    json!({ "error": "openai_channel_failed" }),
                    "test",
                    None,
                    "simulated OpenAI channel failure",
                ))
            } else {
                Ok(ok_response(&provider_id, &upstream_model_id))
            }
        })
    });

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-anthropic"));
    assert_eq!(
        response.upstream_model_id.as_deref(),
        Some("vendor-anthropic"),
        "the vendor id travels as the target model"
    );
    assert_eq!(response.requested_model.as_deref(), Some("smart-model"));
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover);

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            (
                "channel-openai".to_string(),
                "vendor-openai".to_string(),
                AiProtocol::OpenAiChat,
                "https://vendor-openai.example".to_string(),
            ),
            (
                "channel-anthropic".to_string(),
                "vendor-anthropic".to_string(),
                AiProtocol::AnthropicMessages,
                "https://vendor-anthropic.example".to_string(),
            ),
        ],
        "each target keeps its own protocol, model URL and vendor id"
    );

    // `send_upstream_request` resolves the target model again with the vendor
    // id it is about to send. That second lookup must keep the model-level URL
    // and npm instead of falling back to the channel defaults.
    let manager = context.plugin_manager.as_ref().expect("plugin manager");
    for (provider_id, vendor_model, protocol, base_url) in [
        (
            "channel-openai",
            "vendor-openai",
            AiProtocol::OpenAiChat,
            "https://vendor-openai.example",
        ),
        (
            "channel-anthropic",
            "vendor-anthropic",
            AiProtocol::AnthropicMessages,
            "https://vendor-anthropic.example",
        ),
    ] {
        let endpoint = crate::host::async_runtime::block_on(
            crate::plugins::gateway_bridge::resolve_plugin_provider_endpoint(
                manager,
                None,
                provider_id,
                vendor_model,
                AiProtocol::OpenAiChat,
            ),
        )
        .expect("resolve by vendor id");
        assert_eq!(endpoint.base_url, base_url, "{provider_id}");
        assert_eq!(endpoint.target_protocol, protocol, "{provider_id}");
        assert_eq!(
            endpoint.upstream_model_id.as_deref(),
            Some(vendor_model),
            "{provider_id}"
        );
    }
}

#[test]
fn model_router_conditions_split_targets_by_estimated_prompt_tokens() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-short"),
        provider_row("channel-long"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-short",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "prompt_tokens",
                    "operator": "lt",
                    "value": 10,
                })),
            ),
            target_with_when(
                "channel-long",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "prompt_tokens",
                    "operator": "gte",
                    "value": 10,
                })),
            ),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let short = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            br#"{"model":"smart-model","messages":[{"role":"user","content":"hi"}]}"#,
        ),
        &context,
    ));
    assert_eq!(short.status_code, 200);
    assert_eq!(short.provider_id.as_deref(), Some("channel-short"));

    let long_body = chat_body(json!({
        "model": "smart-model",
        "messages": [{ "role": "user", "content": "a".repeat(400) }],
    }));
    let long = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            &long_body,
        ),
        &context,
    ));
    assert_eq!(long.status_code, 200);
    assert_eq!(long.provider_id.as_deref(), Some("channel-long"));
}

#[test]
fn model_router_conditions_match_multimodal_content() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-text"),
        provider_row("channel-image"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-text",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "has_image",
                    "operator": "eq",
                    "value": false,
                })),
            ),
            target_with_when(
                "channel-image",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "has_image",
                    "operator": "eq",
                    "value": true,
                })),
            ),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let text = send_chat(&context, None);
    assert_eq!(text.status_code, 200);
    assert_eq!(text.provider_id.as_deref(), Some("channel-text"));

    let image_body = chat_body(json!({
        "model": "smart-model",
        "messages": [{
            "role": "user",
            "content": [
                { "type": "text", "text": "describe this" },
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
            ],
        }],
    }));
    let image = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            &image_body,
        ),
        &context,
    ));
    assert_eq!(image.status_code, 200);
    assert_eq!(image.provider_id.as_deref(), Some("channel-image"));
}

#[test]
fn model_router_conditions_match_the_stream_flag() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-plain"),
        provider_row("channel-stream"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-plain",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "stream",
                    "operator": "eq",
                    "value": false,
                })),
            ),
            target_with_when(
                "channel-stream",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "stream",
                    "operator": "eq",
                    "value": true,
                })),
            ),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let plain = send_chat(&context, None);
    assert_eq!(plain.status_code, 200);
    assert_eq!(plain.provider_id.as_deref(), Some("channel-plain"));

    let stream_body = chat_body(json!({
        "model": "smart-model",
        "stream": true,
        "messages": [{ "role": "user", "content": "hi" }],
    }));
    let stream = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            &stream_body,
        ),
        &context,
    ));
    assert_eq!(stream.status_code, 200);
    assert_eq!(stream.provider_id.as_deref(), Some("channel-stream"));
}

#[test]
fn model_router_conditions_match_the_request_format() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-chat"),
        provider_row("channel-responses"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-chat",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "request_format",
                    "operator": "eq",
                    "value": "openai/chat_completions",
                })),
            ),
            target_with_when(
                "channel-responses",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "request_format",
                    "operator": "eq",
                    "value": "openai/responses",
                })),
            ),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let chat = send_chat(&context, None);
    assert_eq!(chat.status_code, 200);
    assert_eq!(chat.provider_id.as_deref(), Some("channel-chat"));

    let responses = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/responses",
            br#"{"model":"smart-model","input":"hello"}"#,
        ),
        &context,
    ));
    assert_eq!(responses.status_code, 200);
    assert_eq!(responses.provider_id.as_deref(), Some("channel-responses"));
}

#[test]
fn model_router_conditions_match_reasoning_effort() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-low"),
        provider_row("channel-high"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-low",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "reasoning_effort",
                    "operator": "eq",
                    "value": "low",
                })),
            ),
            target_with_when(
                "channel-high",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "reasoning_effort",
                    "operator": "eq",
                    "value": "high",
                })),
            ),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let low_body = chat_body(json!({
        "model": "smart-model",
        "reasoning_effort": "LOW",
        "messages": [{ "role": "user", "content": "hi" }],
    }));
    let low = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            &low_body,
        ),
        &context,
    ));
    assert_eq!(low.status_code, 200);
    assert_eq!(low.provider_id.as_deref(), Some("channel-low"));

    let high_body = chat_body(json!({
        "model": "smart-model",
        "reasoning": { "effort": " high " },
        "messages": [{ "role": "user", "content": "hi" }],
    }));
    let high = crate::host::async_runtime::block_on(route_request(
        &debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            &high_body,
        ),
        &context,
    ));
    assert_eq!(high.status_code, 200);
    assert_eq!(high.provider_id.as_deref(), Some("channel-high"));
}

#[test]
fn model_router_conditions_match_request_headers() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-default"),
        provider_row("channel-premium"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-premium",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "request_header.x-magpie-tier",
                    "operator": "eq",
                    "value": "premium",
                })),
            ),
            // A lower priority target without conditions serves every other
            // request.
            target("channel-default", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let default = send_chat(&context, None);
    assert_eq!(default.status_code, 200);
    assert_eq!(default.provider_id.as_deref(), Some("channel-default"));

    let mut premium_request = chat_request(None);
    premium_request
        .headers
        .push(("X-Magpie-Tier".to_string(), "premium".to_string()));
    let premium = crate::host::async_runtime::block_on(route_request(&premium_request, &context));
    assert_eq!(premium.status_code, 200);
    assert_eq!(premium.provider_id.as_deref(), Some("channel-premium"));
}

#[test]
fn model_router_sticky_session_moves_when_conditions_stop_matching() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-text"),
        provider_row("channel-image"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-text",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "has_image",
                    "operator": "eq",
                    "value": false,
                })),
            ),
            target_with_when(
                "channel-image",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "has_image",
                    "operator": "eq",
                    "value": true,
                })),
            ),
        ],
    );

    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    // Bind the session to the text-only channel.
    let first = send_chat(&context, Some("conditional-session"));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-text"));

    // The same session now sends an image request: the sticky channel no
    // longer matches, so the router must fall through to the image channel.
    let image_body = chat_body(json!({
        "model": "smart-model",
        "messages": [{
            "role": "user",
            "content": [
                { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
            ],
        }],
    }));
    let mut image_request = debug_request(
        "POST",
        "/plugin/model-router/v1/chat/completions",
        &image_body,
    );
    image_request
        .headers
        .push(("x-session-id".to_string(), "conditional-session".to_string()));
    let image = crate::host::async_runtime::block_on(route_request(&image_request, &context));
    assert_eq!(image.status_code, 200);
    assert_eq!(image.provider_id.as_deref(), Some("channel-image"));
    assert_eq!(image.attempt_count, 1);
}

#[test]
fn model_router_returns_503_when_no_enabled_target_matches_conditions() {
    let (_dir, db, context) = setup(vec![
        provider_row("channel-image"),
        provider_row("channel-stream"),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_when(
                "channel-image",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "has_image",
                    "operator": "eq",
                    "value": true,
                })),
            ),
            target_with_when(
                "channel-stream",
                100,
                0,
                when(json!({
                    "type": "condition",
                    "field": "stream",
                    "operator": "eq",
                    "value": true,
                })),
            ),
        ],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 503);
    assert_eq!(
        response.error_category.as_deref(),
        Some("model_router_no_matching_targets")
    );
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "model_router_no_matching_targets");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn plugin_api_key_auth_is_off_by_default_and_passes_requests_through() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let manager = context.plugin_manager.as_ref().expect("plugin manager");
    assert!(
        !manager.api_keys().auth_enabled(),
        "the key switch defaults to off"
    );
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    // The request carries `Authorization: Bearer gateway`, which is not a
    // generated key. With the switch off it must be ignored, exactly like a
    // request without any credential.
    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.api_key_id, None);
}

#[test]
fn plugin_api_key_auth_rejects_missing_unknown_and_disabled_keys() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (key_id, secret) = create_test_plugin_key(&db, "enabled key", &["channel-a"], true);
    let (_disabled_id, disabled_secret) =
        create_test_plugin_key(&db, "disabled key", &["channel-a"], false);
    enable_plugin_api_key_auth(&db, &context);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let rejected = [
        ("missing", None),
        ("unknown", Some("sk-atb-unknown-secret")),
        ("disabled", Some(disabled_secret.as_str())),
    ];
    for (label, credential) in rejected {
        let request = match credential {
            Some(secret) => with_api_key(chat_request(None), secret),
            None => without_api_key(chat_request(None)),
        };
        let response = crate::host::async_runtime::block_on(route_request(&request, &context));
        assert_eq!(response.status_code, 401, "{label}");
        let body: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(body["error"], "invalid_api_key", "{label}");
        assert_eq!(response.api_key_id, None, "{label}");
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "a rejected request must never reach a channel"
    );

    let accepted = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(None), &secret),
        &context,
    ));
    assert_eq!(accepted.status_code, 200);
    assert_eq!(accepted.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(
        accepted.api_key_id.as_deref(),
        Some(key_id.as_str()),
        "the serving response is attributed to the authenticating key"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn plugin_api_key_scope_rejects_a_direct_channel_before_forwarding() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    let (_key_id, secret) = create_test_plugin_key(&db, "b-only", &["channel-b"], true);
    enable_plugin_api_key_auth(&db, &context);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &with_api_key(
            debug_request(
                "POST",
                "/plugin/channel-a/v1/messages",
                br#"{"model":"vendor-model","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
            &secret,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 403);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "api_key_channel_forbidden");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the forbidden channel must not be contacted"
    );
}

#[test]
fn model_router_catalog_filters_routes_by_api_key_channel_scope() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    install_route(
        &db,
        "other-model",
        "failover",
        vec![target("channel-b", 100, 0)],
    );
    let (_key_id, secret) = create_test_plugin_key(&db, "a-only", &["channel-a"], true);
    let (_all_key_id, all_secret) = create_test_plugin_key(&db, "all channels", &[], true);
    enable_plugin_api_key_auth(&db, &context);

    let catalog_ids = |secret: &str| {
        let response = crate::host::async_runtime::block_on(route_request(
            &with_api_key(
                debug_request("GET", "/plugin/model-router/v1/models", b""),
                secret,
            ),
            &context,
        ));
        assert_eq!(response.status_code, 200);
        let body: Value = serde_json::from_slice(&response.body).expect("json body");
        let mut ids = body["data"]
            .as_array()
            .expect("data array")
            .iter()
            .map(|model| model["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    };

    assert_eq!(
        catalog_ids(&secret),
        vec!["smart-model".to_string()],
        "a scoped key only sees routes that reach its channels"
    );
    assert_eq!(
        catalog_ids(&all_secret),
        vec!["other-model".to_string(), "smart-model".to_string()],
        "an unscoped key still sees every enabled route"
    );
}

#[test]
fn model_router_inference_only_considers_channels_allowed_for_the_key() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target("channel-b", 100, 0),
            target("channel-a", 100, 1),
        ],
    );
    let (key_id, secret) = create_test_plugin_key(&db, "a-only", &["channel-a"], true);
    enable_plugin_api_key_auth(&db, &context);
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(None), &secret),
        &context,
    ));
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response.provider_id.as_deref(),
        Some("channel-a"),
        "channel-b is higher priority but the key may not use it"
    );
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(
        *attempted.lock().unwrap(),
        vec!["channel-a".to_string()],
        "the forbidden channel is never attempted"
    );
}

#[test]
fn model_router_returns_403_when_the_key_may_use_no_matching_channel() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-b", 100, 0)],
    );
    let (_key_id, secret) = create_test_plugin_key(&db, "a-only", &["channel-a"], true);
    enable_plugin_api_key_auth(&db, &context);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &with_api_key(chat_request(None), &secret),
        &context,
    ));
    assert_eq!(response.status_code, 403);
    assert_eq!(
        response.error_category.as_deref(),
        Some("api_key_channel_forbidden"),
        "a key that fits no matching channel is distinct from a 503"
    );
    assert_eq!(
        response.api_key_id, None,
        "a 403 channel rejection must not be recorded as key usage"
    );
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "api_key_channel_forbidden");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn gateway_key_query_stripping_keeps_other_parameters() {
    assert_eq!(
        strip_gateway_api_key_query(Some("key=secret&alt=sse")).as_deref(),
        Some("alt=sse")
    );
    assert_eq!(
        strip_gateway_api_key_query(Some("alt=sse&key=secret")).as_deref(),
        Some("alt=sse")
    );
    assert_eq!(
        strip_gateway_api_key_query(Some("KEY=secret&alt=sse")).as_deref(),
        Some("alt=sse"),
        "the parameter name is matched case-insensitively"
    );
    assert_eq!(strip_gateway_api_key_query(Some("key=secret")), None);
    assert_eq!(strip_gateway_api_key_query(None), None);
    assert_eq!(
        strip_gateway_api_key_query(Some("alt=sse")).as_deref(),
        Some("alt=sse"),
        "a query without a gateway key is forwarded unchanged"
    );
}

#[test]
fn gateway_key_query_is_stripped_before_the_model_router_forwards() {
    let (_dir, db, context) = setup(Vec::new());
    let (base_url, captured) = spawn_mock_chat_upstream();
    let channel_id = create_test_custom_channel(&db, &base_url);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![ModelRouteTargetInput {
            target_model: "public-model".to_string(),
            ..target(&channel_id, 100, 0)
        }],
    );
    let (_key_id, secret) = create_test_plugin_key(&db, "all channels", &[], true);
    enable_plugin_api_key_auth(&db, &context);

    let mut request = without_api_key(chat_request(None));
    request.path = format!("/plugin/model-router/v1/chat/completions?key={secret}&alt=sse");

    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 200);
    let captured = captured.lock().unwrap().clone();
    let request_line = captured.lines().next().expect("upstream request line");
    assert!(
        request_line.starts_with("POST /v1/chat/completions?"),
        "unexpected upstream request line: {request_line}"
    );
    assert!(
        request_line.contains("alt=sse"),
        "unrelated query parameters must survive: {request_line}"
    );
    assert!(
        !request_line.contains("key="),
        "the gateway key must never reach the upstream URL: {request_line}"
    );
    assert!(
        !captured.contains(&secret),
        "the plaintext gateway key must never reach the upstream"
    );
}

#[test]
fn gateway_key_query_is_stripped_before_a_direct_channel_forward() {
    let (_dir, db, context) = setup(Vec::new());
    let (base_url, captured) = spawn_mock_chat_upstream();
    let channel_id = create_test_custom_channel(&db, &base_url);
    let (_key_id, secret) = create_test_plugin_key(&db, "all channels", &[], true);
    enable_plugin_api_key_auth(&db, &context);

    let mut request = without_api_key(debug_request(
        "POST",
        "/placeholder",
        br#"{"model":"public-model","messages":[{"role":"user","content":"hi"}]}"#,
    ));
    request.path = format!("/plugin/{channel_id}/v1/chat/completions?key={secret}&alt=sse");

    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 200);
    let captured = captured.lock().unwrap().clone();
    let request_line = captured.lines().next().expect("upstream request line");
    assert!(
        request_line.contains("alt=sse"),
        "unrelated query parameters must survive: {request_line}"
    );
    assert!(
        !request_line.contains("key="),
        "the gateway key must never reach the upstream URL: {request_line}"
    );
    assert!(
        !captured.contains(&secret),
        "the plaintext gateway key must never reach the upstream"
    );
}

// ---- non-local connections -------------------------------------------------

#[test]
fn remote_peers_only_reach_health_and_plugin_routes() {
    let (_dir, _db, context) = setup(vec![provider_row("channel-a")]);

    let health = crate::host::async_runtime::block_on(route_request_with_options(
        &debug_request("GET", "/health", b""),
        &context,
        &remote_options("192.168.31.10"),
    ));
    assert_eq!(health.status_code, 200, "health probes stay public");

    for (method, path) in [
        ("POST", "/anthropic/v1/messages"),
        ("POST", "/openai/v1/chat/completions"),
        ("POST", "/grok/v1/chat/completions"),
        ("POST", "/agent/demo/v1/messages"),
        ("GET", "/claude-desktop/v1/models"),
    ] {
        let request = debug_request(
            method,
            path,
            br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
        );
        let response = crate::host::async_runtime::block_on(route_request_with_options(
            &request,
            &context,
            &remote_options("192.168.31.10"),
        ));
        assert_eq!(response.status_code, 403, "{path}");
        let body: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(body["error"], "remote_route_forbidden", "{path}");
        assert_eq!(
            body["message"],
            "Only authenticated /plugin/* routes are accessible from non-local addresses.",
            "{path}"
        );
        assert_eq!(
            response.error_category.as_deref(),
            Some("remote_route_forbidden"),
            "{path}"
        );
    }

    // The same provider route is not blocked for a loopback peer (it may still
    // fail for other reasons, but never with the remote-route rejection).
    let loopback = crate::host::async_runtime::block_on(route_request_with_options(
        &debug_request(
            "POST",
            "/anthropic/v1/messages",
            br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#,
        ),
        &context,
        &GatewayRequestOptions::default(),
    ));
    assert_ne!(loopback.status_code, 403);
}

#[test]
fn remote_plugin_routes_require_api_key_authentication() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );

    for (method, path, body) in [
        ("GET", "/plugin/model-router/v1/models", b"".as_slice()),
        ("GET", "/plugin/channel-a/v1", b"".as_slice()),
        (
            "POST",
            "/plugin/channel-a/v1/messages",
            br#"{"model":"vendor-model","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#
                .as_slice(),
        ),
    ] {
        let request = debug_request(method, path, body);
        let response = crate::host::async_runtime::block_on(route_request_with_options(
            &request,
            &context,
            &remote_options("192.168.31.10"),
        ));
        assert_eq!(response.status_code, 403, "{path}");
        let response_body: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(response_body["error"], "remote_auth_required", "{path}");
        assert_eq!(
            response.error_category.as_deref(),
            Some("remote_auth_required"),
            "{path}"
        );
    }

    // A loopback probe stays available while authentication is off.
    let loopback_probe = crate::host::async_runtime::block_on(route_request_with_options(
        &debug_request("GET", "/plugin/channel-a/v1", b""),
        &context,
        &GatewayRequestOptions::default(),
    ));
    assert_eq!(loopback_probe.status_code, 200);
}

#[test]
fn global_ip_allowlist_limits_remote_plugin_requests() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (_key_id, secret) = create_test_plugin_key(&db, "all channels", &[], true);
    enable_plugin_api_key_auth(&db, &context);
    set_network_access(&db, &context, true, &["192.168.31.0/24"]);
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let allowed = crate::host::async_runtime::block_on(route_request_with_options(
        &with_api_key(chat_request(None), &secret),
        &context,
        &remote_options("192.168.31.10"),
    ));
    assert_eq!(allowed.status_code, 200);
    assert_eq!(allowed.provider_id.as_deref(), Some("channel-a"));

    let denied = crate::host::async_runtime::block_on(route_request_with_options(
        &with_api_key(chat_request(None), &secret),
        &context,
        &remote_options("10.0.0.5"),
    ));
    assert_eq!(denied.status_code, 403);
    let body: Value = serde_json::from_slice(&denied.body).expect("json body");
    assert_eq!(body["error"], "api_key_ip_forbidden");
    assert_eq!(
        denied.api_key_id, None,
        "an IP rejection must not be recorded as key usage"
    );

    // Loopback is always exempt, even when the global list does not contain it.
    let loopback = crate::host::async_runtime::block_on(route_request_with_options(
        &with_api_key(chat_request(None), &secret),
        &context,
        &GatewayRequestOptions::default(),
    ));
    assert_eq!(loopback.status_code, 200);
}

#[test]
fn single_key_ip_allowlist_rejects_other_remote_addresses() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (key_id, secret) =
        create_test_plugin_key_with_ips(&db, "lan key", &[], &["192.168.31.3"], true);
    enable_plugin_api_key_auth(&db, &context);
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let allowed = crate::host::async_runtime::block_on(route_request_with_options(
        &with_api_key(chat_request(None), &secret),
        &context,
        &remote_options("192.168.31.3"),
    ));
    assert_eq!(allowed.status_code, 200);
    assert_eq!(allowed.api_key_id.as_deref(), Some(key_id.as_str()));

    let denied = crate::host::async_runtime::block_on(route_request_with_options(
        &with_api_key(chat_request(None), &secret),
        &context,
        &remote_options("192.168.31.10"),
    ));
    assert_eq!(denied.status_code, 403);
    let body: Value = serde_json::from_slice(&denied.body).expect("json body");
    assert_eq!(body["error"], "api_key_ip_forbidden");
    assert_eq!(
        denied.api_key_id, None,
        "a per-key IP rejection must not pollute usage attribution"
    );

    // The stale remote allowlist never locks the local user out.
    let loopback = crate::host::async_runtime::block_on(route_request_with_options(
        &with_api_key(chat_request(None), &secret),
        &context,
        &GatewayRequestOptions::default(),
    ));
    assert_eq!(loopback.status_code, 200);
    assert_eq!(loopback.api_key_id.as_deref(), Some(key_id.as_str()));
}

#[test]
fn fail_closed_guard_requires_api_key_for_remote_gateway_routes() {
    let (_dir, _db, context) = setup(vec![provider_row("channel-a")]);
    let remote = remote_options("192.168.31.10");
    let body = br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;

    for (method, path) in [
        ("POST", "/anthropic/v1/messages"),
        ("POST", "/openai/v1/chat/completions"),
        ("POST", "/grok/v1/chat/completions"),
        ("POST", "/agent/demo/v1/messages"),
        ("GET", "/claude-desktop/v1/models"),
        ("POST", "/health"),
        ("POST", "/mcp/plugins"),
        ("GET", "/mcp/plugins"),
    ] {
        let request = without_api_key(debug_request(method, path, body));
        let rejected = authorize_server_fail_closed_request_with_mode(
            true, &request, &context, &remote,
        )
        .expect_err(path);
        assert_eq!(rejected.status_code, 401, "{path}");
        assert_eq!(
            rejected.error_category.as_deref(),
            Some("invalid_api_key"),
            "{path}"
        );
        let payload: Value = serde_json::from_slice(&rejected.body).expect("json body");
        assert_eq!(payload["error"], "invalid_api_key", "{path}");

        assert!(
            authorize_server_fail_closed_request_with_mode(false, &request, &context, &remote)
                .is_ok(),
            "desktop mode keeps existing remote-route behaviour for {path}"
        );
    }

    for (method, path) in [
        ("GET", "/health"),
        ("HEAD", "/health"),
        ("GET", "/plugin/channel-a/v1"),
        ("HEAD", "/plugin/channel-a/v1"),
        ("GET", "/agent/demo"),
    ] {
        let request = without_api_key(debug_request(method, path, b""));
        assert!(
            authorize_server_fail_closed_request_with_mode(true, &request, &context, &remote)
                .is_ok(),
            "probe {method} {path} stays reachable without an API key"
        );
    }

    let loopback = without_api_key(debug_request("POST", "/anthropic/v1/messages", body));
    assert!(authorize_server_fail_closed_request_with_mode(
        true,
        &loopback,
        &context,
        &GatewayRequestOptions::default(),
    )
    .is_ok());
}

#[test]
fn fail_closed_guard_enforces_global_and_per_key_ip_allowlists() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let (_key_id, secret) =
        create_test_plugin_key_with_ips(&db, "lan key", &[], &["192.168.31.10"], true);
    enable_plugin_api_key_auth(&db, &context);
    set_network_access(&db, &context, true, &["192.168.31.0/24"]);

    let body = br#"{"model":"m","messages":[{"role":"user","content":"hi"}]}"#;
    let request = with_api_key(
        debug_request("POST", "/anthropic/v1/messages", body),
        &secret,
    );

    assert!(authorize_server_fail_closed_request_with_mode(
        true,
        &request,
        &context,
        &remote_options("192.168.31.10"),
    )
    .is_ok());

    let invalid_key = with_api_key(
        debug_request("POST", "/anthropic/v1/messages", body),
        "not-the-configured-secret",
    );
    let rejected = authorize_server_fail_closed_request_with_mode(
        true,
        &invalid_key,
        &context,
        &remote_options("192.168.31.10"),
    )
    .expect_err("invalid key");
    assert_eq!(rejected.status_code, 401);
    assert_eq!(
        rejected.error_category.as_deref(),
        Some("invalid_api_key")
    );

    let outside_global = authorize_server_fail_closed_request_with_mode(
        true,
        &request,
        &context,
        &remote_options("10.0.0.5"),
    )
    .expect_err("outside global allowlist");
    assert_eq!(outside_global.status_code, 403);
    assert_eq!(
        outside_global.error_category.as_deref(),
        Some("api_key_ip_forbidden")
    );

    let outside_key_list = authorize_server_fail_closed_request_with_mode(
        true,
        &request,
        &context,
        &remote_options("192.168.31.11"),
    )
    .expect_err("outside per-key allowlist");
    assert_eq!(outside_key_list.status_code, 403);
    assert_eq!(
        outside_key_list.error_category.as_deref(),
        Some("api_key_ip_forbidden")
    );

    set_api_key_auth_enabled(&db, false).expect("disable auth");
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .api_keys()
        .refresh(&db)
        .expect("refresh plugin API keys");
    assert!(
        authorize_server_fail_closed_request_with_mode(
            true,
            &request,
            &context,
            &remote_options("192.168.31.10"),
        )
        .is_ok(),
        "an enabled configured key restores fail-closed access even while the desktop switch is off"
    );
    let no_key = without_api_key(debug_request("POST", "/anthropic/v1/messages", body));
    let auth_disabled = authorize_server_fail_closed_request_with_mode(
        true,
        &no_key,
        &context,
        &remote_options("192.168.31.10"),
    )
    .expect_err("missing key while auth switch off");
    assert_eq!(auth_disabled.status_code, 401);
    assert_eq!(
        auth_disabled.error_category.as_deref(),
        Some("invalid_api_key")
    );
}

#[tokio::test]
async fn plugin_tools_mcp_enforces_effective_tool_scope() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let (_restricted_id, restricted_secret) =
        create_test_plugin_key(&db, "restricted", &["channel-a"], true);
    let (_global_id, global_secret) = create_test_plugin_key(&db, "global", &[], true);
    let (_search_id, search_secret) = create_test_scoped_plugin_key(
        &db,
        "search only",
        Some(ApiKeyAccessScope::None),
        &[],
        Some(ApiKeyAccessScope::Selected),
        &["web_search", "web_fetch"],
    );
    let (_no_tools_id, no_tools_secret) = create_test_scoped_plugin_key(
        &db,
        "no tools",
        Some(ApiKeyAccessScope::All),
        &[],
        Some(ApiKeyAccessScope::None),
        &[],
    );
    enable_plugin_api_key_auth(&db, &context);

    let body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    for path in ["/mcp/plugins", "/mcp/magpie/tools"] {
        // Legacy global key (no explicit tool scope, empty channels) keeps all tools.
        let global = with_api_key(debug_request("POST", path, body), &global_secret);
        let allowed = route_request_with_options(
            &global,
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(allowed.status_code, 200, "{path}");

        // Legacy channel-scoped key derives toolScope 'none' and is denied.
        let restricted = with_api_key(debug_request("POST", path, body), &restricted_secret);
        let rejected = route_request_with_options(
            &restricted,
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(rejected.status_code, 403, "{path}");
        assert_eq!(
            rejected.error_category.as_deref(),
            Some("api_key_tool_forbidden"),
            "{path}"
        );
        let payload: Value = serde_json::from_slice(&rejected.body).expect("json body");
        assert_eq!(payload["error"], "api_key_tool_forbidden", "{path}");
        assert_eq!(
            payload["message"], "This API key is not allowed to access MCP tools.",
            "{path}"
        );

        // Explicit toolScope 'none' is denied even with unrestricted channels.
        let no_tools = with_api_key(debug_request("POST", path, body), &no_tools_secret);
        let rejected = route_request_with_options(
            &no_tools,
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(rejected.status_code, 403, "{path}");
        assert_eq!(
            rejected.error_category.as_deref(),
            Some("api_key_tool_forbidden"),
            "{path}"
        );

        // A selected search-tools key may reach the endpoint.
        let search = with_api_key(debug_request("POST", path, body), &search_secret);
        let allowed = route_request_with_options(
            &search,
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(allowed.status_code, 200, "{path}");

        let missing = without_api_key(debug_request("POST", path, body));
        let unauthorized = route_request_with_options(
            &missing,
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(unauthorized.status_code, 401, "{path}");
    }
}

#[tokio::test]
async fn scoped_api_key_filters_mcp_tools_and_rejects_unauthorized_calls() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let (_key_id, secret) = create_test_scoped_plugin_key(
        &db,
        "search only",
        Some(ApiKeyAccessScope::None),
        &[],
        Some(ApiKeyAccessScope::Selected),
        &["web_search", "web_fetch"],
    );
    enable_plugin_api_key_auth(&db, &context);

    // tools/list returns only tools allowed by the key. No search sources are
    // enabled in this test, so the filtered built-in list is empty; plugin
    // tools that might exist are never listed for this key.
    let list = with_api_key(
        debug_request(
            "POST",
            "/mcp/plugins",
            br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        ),
        &secret,
    );
    let response = route_request_with_options(
        &list,
        &context,
        &GatewayRequestOptions::default(),
    )
    .await;
    assert_eq!(response.status_code, 200);
    let payload: Value = serde_json::from_slice(&response.body).expect("json body");
    let tools = payload["result"]["tools"].as_array().expect("tools array");
    assert!(
        tools.iter().all(|tool| matches!(
            tool["name"].as_str(),
            Some("web_search" | "web_fetch")
        )),
        "{payload}"
    );

    // Calling an unauthorized plugin tool is refused as JSON-RPC invalid params
    // before any host lookup or tool execution; Bun must stay stopped.
    let denied = with_api_key(
        debug_request(
            "POST",
            "/mcp/plugins",
            br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"demo_secret","arguments":{}}}"#,
        ),
        &secret,
    );
    let response = route_request_with_options(
        &denied,
        &context,
        &GatewayRequestOptions::default(),
    )
    .await;
    assert_eq!(response.status_code, 200);
    let payload: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(payload["error"]["code"], -32602);
    assert_eq!(
        payload["error"]["message"],
        "tool 'demo_secret' is not allowed for this API key"
    );
    let manager = context.plugin_manager.as_ref().expect("plugin manager");
    assert!(
        !manager.host().status().await.running,
        "an unauthorized tool call must not start Bun"
    );

    // An allowed built-in tool passes the key gate and reaches the normal
    // search-tool path (here it reports no enabled search source).
    let allowed = with_api_key(
        debug_request(
            "POST",
            "/mcp/plugins",
            br#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"web_search","arguments":{"queries":["rust"]}}}"#,
        ),
        &secret,
    );
    let response = route_request_with_options(
        &allowed,
        &context,
        &GatewayRequestOptions::default(),
    )
    .await;
    assert_eq!(response.status_code, 200);
    let payload: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(payload["error"]["code"], -32602);
    assert!(
        payload["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.contains("is not allowed for this API key")),
        "{payload}"
    );
    assert!(!manager.host().status().await.running);
}

#[tokio::test]
async fn channel_none_api_key_is_forbidden_on_plugin_and_magpie_inference() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (_key_id, secret) = create_test_scoped_plugin_key(
        &db,
        "search only",
        Some(ApiKeyAccessScope::None),
        &[],
        Some(ApiKeyAccessScope::Selected),
        &["web_search", "web_fetch"],
    );
    enable_plugin_api_key_auth(&db, &context);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let direct_body =
        br#"{"model":"vendor-model","messages":[{"role":"user","content":"hi"}]}"#;
    let magpie_body =
        br#"{"model":"channel-a/vendor-model","messages":[{"role":"user","content":"hi"}]}"#;
    for (path, request_body) in [
        ("/plugin/channel-a/v1/chat/completions", direct_body.as_slice()),
        ("/plugin/model-router/v1/chat/completions", direct_body.as_slice()),
        ("/v1/chat/completions", magpie_body.as_slice()),
    ] {
        let response = route_request_with_options(
            &with_api_key(debug_request("POST", path, request_body), &secret),
            &context,
            &GatewayRequestOptions::default(),
        )
        .await;
        assert_eq!(response.status_code, 403, "{path}");
        let payload: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(payload["error"], "api_key_channel_forbidden", "{path}");
        assert_eq!(
            response.api_key_id, None,
            "{path}: forbidden requests are not billed to the key"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // An unknown model route leaks nothing and is not billed either.
    let unknown = route_request_with_options(
        &with_api_key(chat_request_for_model("missing-model"), &secret),
        &context,
        &GatewayRequestOptions::default(),
    )
    .await;
    assert_eq!(unknown.status_code, 403);
    assert_eq!(
        unknown.error_category.as_deref(),
        Some("api_key_channel_forbidden")
    );
    assert_eq!(unknown.api_key_id, None);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Model catalogs filter down to an empty list rather than 403.
    let router_catalog = route_request_with_options(
        &with_api_key(
            debug_request("GET", "/plugin/model-router/v1/models", b""),
            &secret,
        ),
        &context,
        &GatewayRequestOptions::default(),
    )
    .await;
    assert_eq!(router_catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&router_catalog.body).expect("json body");
    assert_eq!(payload["data"], json!([]));

    let magpie_catalog = route_request_with_options(
        &with_api_key(debug_request("GET", "/v1/models", b""), &secret),
        &context,
        &GatewayRequestOptions::default(),
    )
    .await;
    assert_eq!(magpie_catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&magpie_catalog.body).expect("json body");
    assert_eq!(payload["data"], json!([]));
}

// ---- real-time model-level channel availability ----------------------------

#[test]
fn model_router_skips_a_plugin_channel_whose_model_was_removed() {
    let (_dir, db, context) = setup(Vec::new());
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .gateway()
        .seed_provider_rows_for_test(vec![
            provider_row_with_models("channel-high", &["other-model"]),
            provider_row_with_models("channel-low", &["vendor-model"]),
        ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-high", "channel-high", 100, 0),
            target_with_id("target-low", "channel-low", 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = send_chat(&context, Some("removed-model-session"));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-low"));
    assert_eq!(
        response.attempt_count, 1,
        "the skipped channel must not be counted as an attempted upstream"
    );
    assert!(!response.failover);
    assert_eq!(
        *attempted.lock().unwrap(),
        vec!["channel-low".to_string()],
        "the high-priority channel that removed the model must never be contacted"
    );
}

#[test]
fn model_router_skips_a_custom_channel_whose_model_was_removed() {
    let (_dir, db, context) = setup(Vec::new());
    let removed_channel = create_test_custom_channel(&db, "https://removed.example/v1");
    custom_channels::update_custom_channel(
        &db,
        custom_channels::CustomChannelUpdateInput {
            id: removed_channel.clone(),
            name: None,
            protocol: None,
            base_url: None,
            api_key: None,
            api_keys: None,
            disabled_api_keys: None,
            key_strategy: None,
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: Some(vec![custom_channels::CustomChannelModel {
                id: "retired-model".to_string(),
                name: String::new(),
                api_id: String::new(),
            }]),
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            enabled: None,
            remark: None,
            usage_query: None,
            proxy: None,
            rate_limit: None,
        },
    )
    .expect("remove the routed model from the custom channel");
    let valid_channel = create_test_custom_channel(&db, "https://valid.example/v1");
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-removed", &removed_channel, 100, 0),
            target_with_id("target-valid", &valid_channel, 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some(valid_channel.as_str()));
    assert_eq!(response.attempt_count, 1);
    assert_eq!(
        *attempted.lock().unwrap(),
        vec![valid_channel],
        "the removed-model custom channel must be skipped without a request"
    );
}

#[test]
fn model_router_returns_502_when_every_channel_removed_the_target_model() {
    let (_dir, db, context) = setup(vec![
        provider_row_with_models("channel-a", &["retired-model"]),
        provider_row_with_models("channel-b", &["another-model"]),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0), target("channel-b", 100, 1)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 502);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "model_router_targets_unavailable");
    assert_eq!(response.error_category.as_deref(), Some("model_router_targets_unavailable"));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "no channel whose model list lacks the target may be contacted"
    );
    assert_eq!(response.attempt_count, 0);
}

#[test]
fn model_router_sticky_session_moves_off_a_target_whose_model_was_removed() {
    let (_dir, db, context) = setup(vec![
        provider_row_with_models("channel-a", &["vendor-model"]),
        provider_row_with_models("channel-b", &["vendor-model"]),
    ]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    // Priority 0 serves the first request, pinning the session to channel-a.
    let first = send_chat(&context, Some("sticky-removed-model"));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-a"));

    // channel-a removes its model: the next request skips the pinned target
    // and re-pins the session to channel-b without contacting channel-a.
    let manager = context.plugin_manager.as_ref().expect("plugin manager");
    manager
        .gateway()
        .seed_provider_rows_for_test(vec![
            provider_row_with_models("channel-a", &["retired-model"]),
            provider_row_with_models("channel-b", &["vendor-model"]),
        ]);
    let second = send_chat(&context, Some("sticky-removed-model"));
    assert_eq!(second.status_code, 200);
    assert_eq!(second.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(second.attempt_count, 1);

    // Restoring channel-a's model proves the sticky entry moved: channel-a is
    // priority 0 again, yet the session stays pinned to channel-b.
    manager
        .gateway()
        .seed_provider_rows_for_test(vec![
            provider_row_with_models("channel-a", &["vendor-model"]),
            provider_row_with_models("channel-b", &["vendor-model"]),
        ]);
    let third = send_chat(&context, Some("sticky-removed-model"));
    assert_eq!(third.status_code, 200);
    assert_eq!(third.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(third.attempt_count, 1);

    assert_eq!(
        *attempted.lock().unwrap(),
        vec![
            "channel-a".to_string(),
            "channel-b".to_string(),
            "channel-b".to_string(),
        ]
    );
}

// ---- failover attempt observability ----------------------------------------

#[test]
fn model_router_failover_records_failed_and_successful_attempts() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(gateway_backend_error_body())
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert!(response.failover);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 2);

    let failed = &response.provider_attempts[0];
    assert_eq!(failed.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(failed.status_code, Some(502));
    assert!(!failed.success);
    assert_eq!(failed.error_category.as_deref(), Some("upstream_5xx"));
    assert!(
        failed
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("upstream overloaded"),
        "the upstream error message is surfaced: {:?}",
        failed.error_message
    );
    assert_eq!(failed.attempt_count, 1);
    assert_eq!(failed.total_attempt_count, 1);
    assert!(failed.started_at.is_some());
    assert!(failed.duration_ms.is_some());
    assert_eq!(failed.sticky_hit, None);

    let succeeded = &response.provider_attempts[1];
    assert_eq!(succeeded.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(succeeded.status_code, Some(200));
    assert!(succeeded.success);
    assert_eq!(succeeded.error_category, None);
    assert_eq!(succeeded.attempt_count, 1);
    assert_eq!(succeeded.total_attempt_count, 2);
    assert_eq!(succeeded.sticky_hit, None);
}

#[test]
fn model_router_failover_attempts_persist_to_jsonl_detail() {
    let (_dir, db, context) = setup_with_paths(
        vec![provider_row("channel-a"), provider_row("channel-b")],
        |settings| {
            settings.request_log_enabled = true;
            settings.store_request_body = true;
            settings.store_response_body = true;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(gateway_backend_error_body())
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let request = chat_request(Some("session-jsonl"));
    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 200);
    record_observability(&context, &request, &response);

    let detail = read_only_request_detail(&db, &context);
    assert_eq!(detail.summary.attempt_count, 1);
    assert_eq!(detail.summary.total_attempt_count, 2);
    assert!(detail.summary.failover);
    assert_eq!(detail.provider_attempts.len(), 2);
    assert_eq!(
        detail.provider_attempts[0].error_category.as_deref(),
        Some("upstream_5xx")
    );
    assert!(detail.provider_attempts[0]
        .error_message
        .as_deref()
        .unwrap_or_default()
        .contains("upstream overloaded"));
    assert_eq!(detail.provider_attempts[0].sticky_hit, None);
    assert_eq!(detail.provider_attempts[0].total_attempt_count, 1);
    assert!(detail.provider_attempts[1].success);
    assert_eq!(detail.provider_attempts[1].status_code, Some(200));
    assert_eq!(detail.provider_attempts[1].total_attempt_count, 2);
}

#[test]
fn model_router_sticky_hit_is_recorded_on_the_attempt() {
    let (_dir, db, context) = setup_with_paths(
        vec![provider_row("channel-a"), provider_row("channel-b")],
        |settings| {
            settings.request_log_enabled = true;
            settings.store_request_body = true;
            settings.store_response_body = true;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let first = send_chat(&context, Some("sticky-hit-session"));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(first.provider_attempts[0].sticky_hit, None);

    let request = chat_request(Some("sticky-hit-session"));
    let second = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(second.status_code, 200);
    assert_eq!(second.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(second.attempt_count, 1);
    assert_eq!(second.provider_attempts.len(), 1);
    assert_eq!(second.provider_attempts[0].sticky_hit, Some(true));

    record_observability(&context, &request, &second);
    let detail = read_only_request_detail(&db, &context);
    assert_eq!(detail.provider_attempts.len(), 1);
    assert_eq!(detail.provider_attempts[0].sticky_hit, Some(true));
}

#[test]
fn model_router_records_sticky_session_metadata_on_success() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route_with_sticky_mode(
        &db,
        "smart-model",
        "failover",
        "prefer_previous_channel",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    enable_plugin_api_key_auth(&db, &context);
    let (key_id, secret) =
        create_test_plugin_key(&db, "Sticky Meta Key", &["channel-a", "channel-b"], true);
    let manager = context.plugin_manager.as_ref().expect("plugin manager");
    manager
        .api_keys()
        .refresh(&db)
        .expect("refresh plugin API keys");
    let _guard = install_test_sender(|provider_id, upstream_model_id, _protocol, _base_url| {
        Box::pin(async move {
            let mut response = ok_response(&provider_id, &upstream_model_id);
            response.plugin_account = Some(format!("{provider_id}#account"));
            Ok(response)
        })
    });

    let request = with_api_key(chat_request(Some("sticky-meta-session")), &secret);
    let first = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-a"));

    let entries = manager.model_router().list_sticky_entries(Some("smart-model"));
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.session_key, "sticky-meta-session");
    assert_eq!(entry.session_source, "x-session-id");
    assert_eq!(entry.target_id, "target-a");
    assert_eq!(entry.provider_id, "channel-a");
    assert_eq!(entry.target_model, "vendor-model");
    assert_eq!(entry.account_key.as_deref(), Some("channel-a#account"));
    assert_eq!(entry.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(entry.api_key_name.as_deref(), Some("Sticky Meta Key"));
    assert_eq!(entry.hit_count, 0);
    assert!(entry.last_used_at > 0);
    assert!(entry.remaining_secs > 0);

    let second = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(second.status_code, 200);
    assert_eq!(second.provider_id.as_deref(), Some("channel-a"));
    let entries = manager.model_router().list_sticky_entries(Some("smart-model"));
    assert_eq!(entries[0].hit_count, 1);

    // Body `prompt_cache_key` records its own source; a header still wins when
    // both are present.
    let body = chat_body(json!({
        "model": "smart-model",
        "prompt_cache_key": "cache-session",
        "messages": [{"role": "user", "content": "hi"}],
    }));
    let body_request = with_api_key(
        debug_request("POST", "/plugin/model-router/v1/chat/completions", &body),
        &secret,
    );
    let third = crate::host::async_runtime::block_on(route_request(&body_request, &context));
    assert_eq!(third.status_code, 200);
    let entries = manager.model_router().list_sticky_entries(Some("smart-model"));
    let body_entry = entries
        .iter()
        .find(|entry| entry.session_key == "cache-session")
        .expect("body session entry");
    assert_eq!(body_entry.session_source, "prompt_cache_key");

    let mut header_request = with_api_key(
        debug_request(
            "POST",
            "/plugin/model-router/v1/chat/completions",
            &chat_body(json!({
                "model": "smart-model",
                "prompt_cache_key": "ignored-cache-session",
                "messages": [{"role": "user", "content": "hi"}],
            })),
        ),
        &secret,
    );
    header_request
        .headers
        .push(("x-magpie-session".to_string(), "header-session".to_string()));
    let fourth = crate::host::async_runtime::block_on(route_request(&header_request, &context));
    assert_eq!(fourth.status_code, 200);
    let entries = manager.model_router().list_sticky_entries(Some("smart-model"));
    let header_entry = entries
        .iter()
        .find(|entry| entry.session_key == "header-session")
        .expect("header session entry");
    assert_eq!(header_entry.session_source, "x-magpie-session");
}

#[test]
fn model_router_transport_failure_then_success_records_both_attempts() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Err((
                        "channel-a connection refused".to_string(),
                        GatewayFailureKind::Connection,
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 2);

    let failed = &response.provider_attempts[0];
    assert_eq!(failed.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(failed.status_code, Some(502));
    assert!(!failed.success);
    assert_eq!(failed.error_category.as_deref(), Some("connection"));
    assert!(failed
        .error_message
        .as_deref()
        .unwrap_or_default()
        .contains("channel-a connection refused"));
    assert_eq!(failed.attempt_count, 1);
    assert_eq!(failed.total_attempt_count, 1);

    let succeeded = &response.provider_attempts[1];
    assert_eq!(succeeded.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(succeeded.status_code, Some(200));
    assert!(succeeded.success);
    assert_eq!(succeeded.attempt_count, 1);
    assert_eq!(succeeded.total_attempt_count, 2);
}

#[test]
fn model_router_all_targets_failing_returns_every_attempt() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        move |_provider_id, _upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(gateway_backend_error_body()) })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 502);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 2);
    assert!(response.provider_attempts.iter().all(|attempt| !attempt.success));
    assert_eq!(response.provider_attempts[0].provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.provider_attempts[0].total_attempt_count, 1);
    assert_eq!(response.provider_attempts[1].provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.provider_attempts[1].total_attempt_count, 2);
}

#[test]
fn model_router_prefer_previous_within_priority_returns_to_the_primary_when_healthy() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route_with_sticky_mode(
        &db,
        "smart-model",
        "failover",
        "prefer_previous_within_priority",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let a_failures = Arc::new(AtomicUsize::new(0));
    let counter = a_failures.clone();
    let _guard = install_test_sender(move |provider_id, upstream_model_id, _protocol, _base_url| {
        log.lock().unwrap().push(provider_id.clone());
        let fail_once = provider_id == "channel-a"
            && counter.fetch_add(1, Ordering::SeqCst) == 0;
        Box::pin(async move {
            if fail_once {
                Ok(gateway_backend_error_body())
            } else {
                Ok(ok_response(&provider_id, &upstream_model_id))
            }
        })
    });

    let first = send_chat(&context, Some("sticky-return-session"));
    assert_eq!(first.status_code, 200);
    assert_eq!(first.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(first.attempt_count, 2);

    let second = send_chat(&context, Some("sticky-return-session"));
    assert_eq!(second.status_code, 200);
    assert_eq!(
        second.provider_id.as_deref(),
        Some("channel-a"),
        "a healthy primary should win back over the sticky lower-priority backup"
    );
    assert_eq!(second.attempt_count, 1);
    assert!(!second.failover);
    assert_eq!(
        *attempted.lock().unwrap(),
        vec![
            "channel-a".to_string(),
            "channel-b".to_string(),
            "channel-a".to_string(),
        ]
    );
}

#[test]
fn model_router_cooling_primary_is_skipped_for_a_healthy_lower_priority_channel() {
    let (_dir, db, context) = setup_with_paths(
        vec![provider_row("channel-a"), provider_row("channel-b")],
        |settings| {
            // Two 502s (2 points each) must enter cooling so the regression
            // exercises the cross-priority ordering.
            settings.model_failure_score_threshold = 4;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let attempted = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempted.clone();
    let _guard = install_test_sender(move |provider_id, upstream_model_id, _protocol, _base_url| {
        log.lock().unwrap().push(provider_id.clone());
        Box::pin(async move {
            if provider_id == "channel-a" {
                Ok(gateway_backend_error_body())
            } else {
                Ok(ok_response(&provider_id, &upstream_model_id))
            }
        })
    });

    for _ in 0..2 {
        let response = send_chat(&context, None);
        assert_eq!(response.status_code, 200);
        assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
        assert_eq!(response.attempt_count, 2);
    }

    let response = send_chat(&context, Some("fresh-session-after-cooling"));
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(
        response.attempt_count, 1,
        "the cooling primary must not be contacted when a healthy lower-priority channel exists"
    );
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(response.provider_attempts[0].sticky_hit, None);
    assert_eq!(
        *attempted.lock().unwrap(),
        vec![
            "channel-a".to_string(),
            "channel-b".to_string(),
            "channel-a".to_string(),
            "channel-b".to_string(),
            "channel-b".to_string(),
        ]
    );
}

#[test]
fn model_router_model_scoped_402_does_not_affect_other_models_on_same_channel() {
    let (_dir, db, context) = setup_with_paths(
        vec![
            provider_row_with_models("channel-a", &["vendor-model-a", "vendor-model-b"]),
            provider_row_with_models("channel-c", &["vendor-model-a"]),
        ],
        |_| {},
    );
    install_route(
        &db,
        "model-a",
        "failover",
        vec![
            target_for_model("target-a-primary", "channel-a", "vendor-model-a", 0),
            target_for_model("target-a-backup", "channel-c", "vendor-model-a", 1),
        ],
    );
    install_route(
        &db,
        "model-b",
        "failover",
        vec![target_for_model(
            "target-b-primary",
            "channel-a",
            "vendor-model-b",
            0,
        )],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock()
                .unwrap()
                .push(format!("{provider_id}:{upstream_model_id}"));
            Box::pin(async move {
                if provider_id == "channel-a" && upstream_model_id == "vendor-model-a" {
                    Ok(payment_required_response(json!({
                        "error": {"message": "模型额度超额或余额不足"}
                    })))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let model_a_first = send_chat_for_model(&context, "model-a");
    assert_eq!(
        model_a_first.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&model_a_first.body)
    );
    assert_eq!(model_a_first.provider_id.as_deref(), Some("channel-c"));
    assert_eq!(model_a_first.attempt_count, 2);
    assert!(model_a_first.failover);

    // Model B on the same channel must still hit the high-priority channel.
    let model_b = send_chat_for_model(&context, "model-b");
    assert_eq!(
        model_b.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&model_b.body)
    );
    assert_eq!(model_b.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(model_b.attempt_count, 1);
    assert_eq!(
        model_b.provider_attempts[0].provider_id.as_deref(),
        Some("channel-a")
    );

    // Model A stays on the lower-priority channel while its cooldown is active.
    let model_a_second = send_chat_for_model(&context, "model-a");
    assert_eq!(
        model_a_second.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&model_a_second.body)
    );
    assert_eq!(model_a_second.provider_id.as_deref(), Some("channel-c"));
    assert_eq!(model_a_second.attempt_count, 1);
    assert_eq!(
        *attempts.lock().unwrap(),
        vec![
            "channel-a:vendor-model-a".to_string(),
            "channel-c:vendor-model-a".to_string(),
            "channel-a:vendor-model-b".to_string(),
            "channel-c:vendor-model-a".to_string(),
        ]
    );

    let registry = context
        .health_registry
        .as_ref()
        .expect("paths install health registry")
        .lock()
        .unwrap();
    let items = registry.health_items();
    let model_a_health = items
        .iter()
        .find(|item| {
            item.scope == GatewayModelHealthScope::Model
                && item.provider_id == "channel-a"
                && item.upstream_model_id.as_deref() == Some("vendor-model-a")
        })
        .expect("model-a health entry");
    assert_eq!(model_a_health.state, ModelHealthStateKind::CoolingDown);
    assert_eq!(
        model_a_health.last_error_category.as_deref(),
        Some("model_quota")
    );
    assert!(
        !items
            .iter()
            .any(|item| item.upstream_model_id.as_deref() == Some("vendor-model-b")),
        "model-b must not be cooled by model-a's 402: {items:?}"
    );
}

#[test]
fn model_router_account_scoped_402_cools_entire_channel() {
    let (_dir, db, context) = setup_with_paths(
        vec![
            provider_row_with_models("channel-a", &["vendor-model-a", "vendor-model-b"]),
            provider_row_with_models("channel-c", &["vendor-model-a"]),
            provider_row_with_models("channel-d", &["vendor-model-b"]),
        ],
        |_| {},
    );
    install_route(
        &db,
        "model-a",
        "failover",
        vec![
            target_for_model("target-a-primary", "channel-a", "vendor-model-a", 0),
            target_for_model("target-a-backup", "channel-c", "vendor-model-a", 1),
        ],
    );
    install_route(
        &db,
        "model-b",
        "failover",
        vec![
            target_for_model("target-b-primary", "channel-a", "vendor-model-b", 0),
            target_for_model("target-b-backup", "channel-d", "vendor-model-b", 1),
        ],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock()
                .unwrap()
                .push(format!("{provider_id}:{upstream_model_id}"));
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(payment_required_response(json!({
                        "error": {"message": "Insufficient credits"}
                    })))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let model_a = send_chat_for_model(&context, "model-a");
    assert_eq!(
        model_a.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&model_a.body)
    );
    assert_eq!(model_a.provider_id.as_deref(), Some("channel-c"));
    assert_eq!(model_a.attempt_count, 2);

    let model_b = send_chat_for_model(&context, "model-b");
    assert_eq!(
        model_b.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&model_b.body)
    );
    assert_eq!(model_b.provider_id.as_deref(), Some("channel-d"));
    assert_eq!(model_b.attempt_count, 1);
    assert_eq!(model_b.provider_attempts.len(), 1);
    assert_eq!(
        model_b.provider_attempts[0].provider_id.as_deref(),
        Some("channel-d")
    );
    assert_eq!(
        *attempts.lock().unwrap(),
        vec![
            "channel-a:vendor-model-a".to_string(),
            "channel-c:vendor-model-a".to_string(),
            "channel-d:vendor-model-b".to_string(),
        ]
    );

    let registry = context
        .health_registry
        .as_ref()
        .expect("paths install health registry")
        .lock()
        .unwrap();
    let items = registry.health_items();
    let provider_health = items
        .iter()
        .find(|item| {
            item.scope == GatewayModelHealthScope::Provider && item.provider_id == "channel-a"
        })
        .expect("provider health entry");
    assert_eq!(provider_health.state, ModelHealthStateKind::CoolingDown);
    assert_eq!(provider_health.last_error_category.as_deref(), Some("auth"));
}

#[test]
fn model_router_single_cooling_target_short_circuits_without_escalating_backoff() {
    let (_dir, db, context) = setup_with_paths(vec![provider_row("channel-a")], |settings| {
        settings.model_failure_score_threshold = 5;
        settings.model_base_cooldown_seconds = 60;
        settings.model_max_cooldown_seconds = 600;
        settings.half_open_success_required = 1;
    });
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target_with_id("target-a", "channel-a", 100, 0)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if call == 0 {
                    Ok(payment_required_response(json!({
                        "error": {"message": "模型额度超额或余额不足"}
                    })))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let first = send_chat(&context, None);
    assert_eq!(
        first.status_code,
        402,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    assert_eq!(first.error_category.as_deref(), Some("model_quota"));
    assert_eq!(first.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let initial_retry_at = {
        let registry = context
            .health_registry
            .as_ref()
            .expect("paths install health registry")
            .lock()
            .unwrap();
        let items = registry.health_items();
        assert_eq!(items.len(), 1, "{items:?}");
        let item = &items[0];
        assert_eq!(item.scope, GatewayModelHealthScope::Model);
        assert_eq!(item.provider_id, "channel-a");
        assert_eq!(item.state, ModelHealthStateKind::CoolingDown);
        assert_eq!(item.consecutive_open_count, 1);
        assert_eq!(item.last_error_category.as_deref(), Some("model_quota"));
        item.next_retry_at.expect("cooldown deadline")
    };

    for _ in 0..3 {
        let response = send_chat(&context, None);
        assert_eq!(
            response.status_code,
            503,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(response.error_category.as_deref(), Some("cooling_down"));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"], "model_temporarily_unavailable");
        assert_eq!(
            body["message"],
            "All model route channels for this model are cooling down; no upstream request was attempted."
        );
        assert_eq!(body["skipped_providers"], json!(["channel-a"]));
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a cooling route must not touch the upstream again"
    );

    {
        let mut registry = context
            .health_registry
            .as_ref()
            .expect("paths install health registry")
            .lock()
            .unwrap();
        let items = registry.health_items();
        let item = items
            .iter()
            .find(|item| item.upstream_model_id.as_deref() == Some("vendor-model"))
            .expect("cooling item");
        assert_eq!(item.consecutive_open_count, 1);
        assert_eq!(item.next_retry_at, Some(initial_retry_at));

        // Expire the cooldown into Probing: the target becomes eligible again.
        registry.refresh_due_cooldowns(chrono::Utc::now() + chrono::Duration::seconds(3600));
        let items = registry.health_items();
        let item = items
            .iter()
            .find(|item| item.upstream_model_id.as_deref() == Some("vendor-model"))
            .expect("probing item");
        assert_eq!(item.state, ModelHealthStateKind::Probing);
    }

    let recovered = send_chat(&context, None);
    assert_eq!(
        recovered.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&recovered.body)
    );
    assert_eq!(recovered.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let registry = context
        .health_registry
        .as_ref()
        .expect("paths install health registry")
        .lock()
        .unwrap();
    assert!(
        registry.health_items().is_empty(),
        "a successful probe resets model health"
    );
}

#[test]
fn model_router_channel_resolve_failure_counts_as_attempt_and_marks_failover() {
    let (_dir, db, context) = setup(vec![provider_row("channel-b")]);
    let missing_channel = ModelRouteTargetInput {
        id: Some("target-missing".to_string()),
        plugin_spec: Some("builtin:custom-channel".to_string()),
        provider_id: "custom-missing-channel".to_string(),
        target_model: "vendor-model".to_string(),
        priority: Some(0),
        weight: Some(100),
        ..ModelRouteTargetInput::default()
    };
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            missing_channel.clone(),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let _guard = install_test_sender(
        |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert!(response.failover, "a skipped resolve is still a failover attempt");
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 2);

    let failed = &response.provider_attempts[0];
    assert_eq!(
        failed.provider_id.as_deref(),
        Some("custom-missing-channel")
    );
    assert_eq!(
        failed.error_category.as_deref(),
        Some("channel_resolve_failed")
    );
    assert!(!failed.success);
    assert_eq!(failed.status_code, None);
    assert_eq!(failed.attempt_count, 1);
    assert_eq!(failed.total_attempt_count, 1);
    assert!(failed
        .error_message
        .as_deref()
        .is_some_and(|message| !message.trim().is_empty()));

    let succeeded = &response.provider_attempts[1];
    assert_eq!(succeeded.provider_id.as_deref(), Some("channel-b"));
    assert!(succeeded.success);
    assert_eq!(succeeded.attempt_count, 1);
    assert_eq!(succeeded.total_attempt_count, 2);

    let (_dir2, db2, context2) = setup(Vec::new());
    install_route(&db2, "smart-model", "failover", vec![missing_channel]);
    let response = send_chat(&context2, None);
    assert_eq!(response.status_code, 502);
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(response.provider_attempts[0].total_attempt_count, 1);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("channel_resolve_failed")
    );
}

// ---- unified retry engine: model-router target retries ----------------------

#[test]
fn model_router_retries_the_same_target_before_failing_over() {
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        settings.per_provider_retry_count = 1;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
        // Direct `/plugin/model-router` borrows Kimi's conversion pipeline; its
        // retry settings must come from the global defaults, not this override.
        settings.app_configs.insert(
            GatewayCliKey::Kimi,
            AppProxyConfig {
                per_provider_retry_count: Some(0),
                max_retry_count: Some(0),
                retry_interval_secs: Some(3600),
                ..AppProxyConfig::default()
            },
        );
    });
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    Ok(gateway_backend_error_body())
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 2);
    assert!(!response.failover, "a same-target retry is not a failover");
    assert_eq!(response.provider_attempts.len(), 2);

    let failed = &response.provider_attempts[0];
    assert_eq!(failed.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(failed.status_code, Some(502));
    assert!(!failed.success);
    assert_eq!(failed.error_category.as_deref(), Some("upstream_5xx"));
    assert_eq!(failed.attempt_count, 1);
    assert_eq!(failed.total_attempt_count, 1);
    assert_eq!(failed.retry_wait_ms, None);

    let succeeded = &response.provider_attempts[1];
    assert_eq!(succeeded.provider_id.as_deref(), Some("channel-a"));
    assert!(succeeded.success);
    assert_eq!(succeeded.status_code, Some(200));
    assert_eq!(succeeded.attempt_count, 2);
    assert_eq!(succeeded.total_attempt_count, 2);
    assert_eq!(succeeded.retry_wait_ms, None);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn model_router_retry_budget_truncates_across_targets() {
    let (_dir, db, context) = setup_with_settings(
        vec![provider_row("channel-a"), provider_row("channel-b")],
        |settings| {
            settings.per_provider_retry_count = 5;
            settings.max_retry_count = 1;
            settings.retry_interval_secs = 0;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let called = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = called.clone();
    let _guard =
        install_test_sender(move |provider_id, _upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id);
            Box::pin(async { Ok(gateway_backend_error_body()) })
        });

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 502);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 2);
    assert!(!response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(
        *called.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-a".to_string()],
        "max_retry_count=1 allows one same-target retry and stops before the second target"
    );
}

#[test]
fn model_router_non_final_429_fails_over_immediately() {
    let (_dir, db, context) = setup_with_settings(
        vec![provider_row("channel-a"), provider_row("channel-b")],
        |settings| {
            settings.per_provider_retry_count = 1;
            settings.max_retry_count = 4;
            settings.retry_interval_secs = 0;
            settings.rate_limit_retry_budget_secs = 5;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(rate_limit_response(
                        Some("5"),
                        json!({"error": {"message": "rate limited"}}),
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let started = std::time::Instant::now();
    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()],
        "a non-final 429 target must fail over without waiting"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "a non-final 429 must not sleep before failing over"
    );
}

#[test]
fn model_router_final_target_waits_out_recoverable_429_within_budget() {
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        settings.per_provider_retry_count = 0;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
        settings.rate_limit_retry_budget_secs = 5;
    });
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    Ok(rate_limit_response(
                        Some("1"),
                        json!({"error": {"message": "limited"}}),
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 2);
    assert!(!response.failover);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(response.provider_attempts[0].retry_wait_ms, None);
    assert_eq!(response.provider_attempts[1].retry_wait_ms, Some(1000));
}

#[test]
fn model_router_hard_quota_429_fails_over_without_waiting() {
    let (_dir, db, context) = setup_with_settings(
        vec![provider_row("channel-a"), provider_row("channel-b")],
        |settings| {
            settings.per_provider_retry_count = 1;
            settings.max_retry_count = 4;
            settings.retry_interval_secs = 0;
            settings.rate_limit_retry_budget_secs = 5;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(rate_limit_response(
                        Some("5"),
                        json!({"error": {"code": "insufficient_quota", "message": "quota exhausted"}}),
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let started = std::time::Instant::now();
    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()]
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "a hard-quota 429 must not wait before failing over"
    );
}

#[test]
fn model_router_hard_quota_429_returns_without_retry() {
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        settings.per_provider_retry_count = 2;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
        settings.rate_limit_retry_budget_secs = 5;
    });
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |_provider_id, _upstream_model_id, _protocol, _base_url| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(rate_limit_response(
                    Some("5"),
                    json!({"error": {"code": "insufficient_quota", "message": "quota exhausted"}}),
                ))
            })
        },
    );

    let started = std::time::Instant::now();
    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 429);
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempt_count, 1);
    assert!(!response.failover);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("rate_limit")
    );
    assert!(
        response.provider_attempts[0]
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("quota exhausted")
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn model_router_streaming_first_chunk_failure_fails_over() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(streaming_chunk_response(Vec::new()))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()]
    );
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(response.provider_attempts[0].status_code, Some(502));
    assert!(!response.provider_attempts[0].success);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("timeout")
    );
    assert!(response.provider_attempts[1].success);
}

#[test]
fn model_router_streaming_protocol_error_fails_over() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(streaming_chunk_response(vec![
                        b"event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_failed\",\"status\":\"failed\",\"error\":{\"message\":\"boom\"},\"output\":[]}}\n\n"
                            .to_vec(),
                    ]))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()]
    );
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(response.provider_attempts[0].status_code, Some(502));
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("upstream_bad_request")
    );
    assert!(response.provider_attempts[1].success);
}

#[test]
fn model_router_empty_non_stream_response_fails_over() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 1),
        ],
    );
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(empty_non_stream_response())
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = send_chat(&context, None);
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(response.attempt_count, 2);
    assert!(response.failover);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()]
    );
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(response.provider_attempts[0].status_code, Some(502));
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("empty_response")
    );
    assert!(response.provider_attempts[1].success);
}

// ---- unified retry engine: model-router first in CLI takeover chain ---------

fn anthropic_takeover_request(model: &str) -> DebugHttpRequest {
    debug_request(
        "POST",
        "/anthropic/v1/messages",
        &serde_json::to_vec(&json!({
            "model": model,
            "max_tokens": 8,
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .expect("anthropic body"),
    )
}

fn insert_custom_channel_takeover_provider(
    db: &SqliteDbState,
    cli: Cli,
    name: &str,
    sort_index: i64,
    channel_id: &str,
) {
    insert_plugin_provider_record_with_meta(
        db,
        cli,
        name,
        sort_index,
        channel_id,
        custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
        json!({"apiFormat": "anthropic_messages"}),
    );
}

#[test]
fn model_router_first_takeover_degrades_to_next_cli_provider_after_all_targets_fail() {
    let (base_url, captured) =
        spawn_scripted_chat_upstream(vec![mock_reply("200 OK", ANTHROPIC_MESSAGE_OK_BODY, &[])]);
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let channel_id = create_test_custom_channel_with_protocol(&db, "anthropic", &base_url);
    insert_model_router_takeover_provider(&db);
    insert_custom_channel_takeover_provider(&db, Cli::Claude, "Fallback custom", 1, &channel_id);
    install_route(
        &db,
        "public-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let router_calls = Arc::new(AtomicUsize::new(0));
    let counter = router_calls.clone();
    let _guard = install_test_sender(move |_provider_id, _model, _protocol, _base_url| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(gateway_backend_error_body()) })
    });

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(router_calls.load(Ordering::SeqCst), 1);
    assert!(response.failover);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 2);
    let failed = &response.provider_attempts[0];
    assert_eq!(failed.provider_id.as_deref(), Some("channel-a"));
    assert!(!failed.success);
    assert_eq!(failed.status_code, Some(502));
    assert_eq!(failed.total_attempt_count, 1);
    let succeeded = &response.provider_attempts[1];
    assert!(succeeded.success);
    assert_eq!(succeeded.provider_name.as_deref(), Some("Fallback custom"));
    assert_eq!(succeeded.status_code, Some(200));
    assert_eq!(succeeded.total_attempt_count, 2);
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn model_router_first_takeover_shares_retry_budget_with_outer_fallback() {
    let (base_url, _captured) =
        spawn_scripted_chat_upstream(vec![mock_reply("200 OK", ANTHROPIC_MESSAGE_OK_BODY, &[])]);
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        settings.per_provider_retry_count = 5;
        settings.max_retry_count = 2;
        settings.retry_interval_secs = 0;
    });
    let channel_id = create_test_custom_channel_with_protocol(&db, "anthropic", &base_url);
    insert_model_router_takeover_provider(&db);
    insert_custom_channel_takeover_provider(&db, Cli::Claude, "Fallback custom", 1, &channel_id);
    install_route(
        &db,
        "public-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let router_calls = Arc::new(AtomicUsize::new(0));
    let counter = router_calls.clone();
    let _guard = install_test_sender(move |_provider_id, _model, _protocol, _base_url| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(gateway_backend_error_body()) })
    });

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        router_calls.load(Ordering::SeqCst),
        3,
        "one initial attempt plus max_retry_count=2 retries"
    );
    assert_eq!(response.attempt_count, 3);
    assert_eq!(response.provider_attempt_count, 3);
    assert_eq!(response.provider_attempts.len(), 3);
    assert_eq!(
        _captured.lock().unwrap().len(),
        0,
        "the outer fallback must not be attempted after the shared retry budget is spent"
    );
}

#[test]
fn model_router_first_takeover_model_not_found_degrades_when_outer_candidate_exists() {
    let (base_url, captured) =
        spawn_scripted_chat_upstream(vec![mock_reply("200 OK", ANTHROPIC_MESSAGE_OK_BODY, &[])]);
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let channel_id = create_test_custom_channel_with_protocol(&db, "anthropic", &base_url);
    insert_model_router_takeover_provider(&db);
    insert_custom_channel_takeover_provider(&db, Cli::Claude, "Fallback custom", 1, &channel_id);

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert!(response.failover);
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 1);
    assert!(response.provider_attempts[0].success);
    assert_eq!(
        response.provider_attempts[0].provider_name.as_deref(),
        Some("Fallback custom")
    );
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[test]
fn model_router_first_takeover_model_not_found_returns_404_when_only_candidate() {
    let (_dir, db, context) = setup(Vec::new());
    insert_model_router_takeover_provider(&db);

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(response.status_code, 404);
    assert_eq!(response.error_category.as_deref(), Some("model_not_found"));
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["error"], "model_not_found");
}

#[test]
fn model_router_last_takeover_preserves_prior_provider_attempts_on_early_failure() {
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "502 Bad Gateway",
        r#"{"type":"error","error":{"type":"overloaded_error","message":"upstream overloaded"}}"#,
        &[],
    )]);
    let (_dir, db, context) = setup(Vec::new());
    let channel_id = create_test_custom_channel_with_protocol(&db, "anthropic", &base_url);
    insert_custom_channel_takeover_provider(&db, Cli::Claude, "Primary custom", 0, &channel_id);
    insert_plugin_provider_record(
        &db,
        Cli::Claude,
        "模型路由",
        1,
        "model-router",
        "builtin:model-router",
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(response.status_code, 404, "{:?}", response.body);
    assert_eq!(response.error_category.as_deref(), Some("model_not_found"));
    assert_eq!(response.attempt_count, 1);
    assert!(response.failover);
    assert_eq!(response.provider_attempts.len(), 1);
    let failed = &response.provider_attempts[0];
    assert_eq!(failed.provider_name.as_deref(), Some("Primary custom"));
    assert_eq!(failed.status_code, Some(502));
    assert!(!failed.success);
    assert_eq!(captured.lock().unwrap().len(), 1);
}

// ---- unified retry engine: direct single-channel plugin routes --------------

#[test]
fn direct_custom_channel_retries_same_provider_on_502() {
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply(
            "502 Bad Gateway",
            r#"{"error":{"message":"upstream overloaded"}}"#,
            &[],
        ),
        mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
    ]);
    let (_dir, db, context) = setup_with_settings(Vec::new(), |settings| {
        settings.per_provider_retry_count = 1;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
    });
    let channel_id = create_test_custom_channel(&db, &base_url);

    let response = send_direct_custom_channel_request(&context, &channel_id);
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 2);
    assert!(!response.failover);
    assert_eq!(response.provider_attempts.len(), 2);

    let failed = &response.provider_attempts[0];
    assert_eq!(failed.status_code, Some(502));
    assert!(!failed.success);
    assert_eq!(failed.error_category.as_deref(), Some("upstream_5xx"));
    assert_eq!(failed.attempt_count, 1);
    assert_eq!(failed.total_attempt_count, 1);

    let succeeded = &response.provider_attempts[1];
    assert_eq!(succeeded.status_code, Some(200));
    assert!(succeeded.success);
    assert_eq!(succeeded.attempt_count, 2);
    assert_eq!(succeeded.total_attempt_count, 2);
    assert_eq!(captured.lock().unwrap().len(), 2);
}

#[test]
fn direct_custom_channel_waits_out_recoverable_429_within_budget() {
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply(
            "429 Too Many Requests",
            r#"{"error":{"message":"rate limited"}}"#,
            &[("Retry-After", "1")],
        ),
        mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
    ]);
    let (_dir, db, context) = setup_with_settings(Vec::new(), |settings| {
        settings.per_provider_retry_count = 0;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
        settings.rate_limit_retry_budget_secs = 5;
    });
    let channel_id = create_test_custom_channel(&db, &base_url);

    let response = send_direct_custom_channel_request(&context, &channel_id);
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 2);
    assert!(!response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(response.provider_attempts[1].retry_wait_ms, Some(1000));
    assert_eq!(captured.lock().unwrap().len(), 2);
}

#[test]
fn direct_custom_channel_hard_quota_429_is_not_retried() {
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![mock_reply(
        "429 Too Many Requests",
        r#"{"error":{"code":"insufficient_quota","message":"quota exhausted"}}"#,
        &[("Retry-After", "1")],
    )]);
    let (_dir, db, context) = setup_with_settings(Vec::new(), |settings| {
        settings.per_provider_retry_count = 2;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
        settings.rate_limit_retry_budget_secs = 5;
    });
    let channel_id = create_test_custom_channel(&db, &base_url);

    let started = std::time::Instant::now();
    let response = send_direct_custom_channel_request(&context, &channel_id);
    assert_eq!(response.status_code, 429);
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempt_count, 1);
    assert!(!response.failover);
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("rate_limit")
    );
    assert_eq!(
        captured.lock().unwrap().len(),
        1,
        "a hard-quota 429 must not be retried"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn direct_custom_channel_ignores_borrowed_cli_app_config_overrides() {
    let (base_url, captured) = spawn_scripted_chat_upstream(vec![
        mock_reply(
            "502 Bad Gateway",
            r#"{"error":{"message":"upstream overloaded"}}"#,
            &[],
        ),
        mock_reply("200 OK", CHAT_COMPLETION_OK_BODY, &[]),
    ]);
    let (_dir, db, context) = setup_with_settings(Vec::new(), |settings| {
        settings.per_provider_retry_count = 1;
        settings.max_retry_count = 4;
        settings.retry_interval_secs = 0;
        // `/plugin/<channel_id>/v1/chat/completions` borrows Kimi's pipeline.
        // These per-CLI retry overrides must not reach the direct plugin route.
        settings.app_configs.insert(
            GatewayCliKey::Kimi,
            AppProxyConfig {
                per_provider_retry_count: Some(0),
                max_retry_count: Some(0),
                retry_interval_secs: Some(3600),
                ..AppProxyConfig::default()
            },
        );
    });
    let channel_id = create_test_custom_channel(&db, &base_url);

    let response = send_direct_custom_channel_request(&context, &channel_id);
    assert_eq!(response.status_code, 200, "{:?}", response.body);
    assert_eq!(response.attempt_count, 2);
    assert_eq!(response.provider_attempt_count, 2);
    assert_eq!(captured.lock().unwrap().len(), 2);
}

const RESPONSES_QUEUED_CHUNK: &str = concat!(
    "event: response.queued\n",
    "data: {\"type\":\"response.queued\",\"response\":{\"id\":\"resp_1\",\"status\":\"queued\",\"output\":[]}}\n\n"
);
const RESPONSES_OPAQUE_FAILED_CHUNK: &str = concat!(
    "event: response.failed\n",
    "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1\",\"status\":\"failed\",\"error\":{\"code\":\"invalid_encrypted_content\",\"message\":\"The encrypted content could not be verified\"}}}\n\n"
);
const RESPONSES_SUCCESS_CHUNK: &str = concat!(
    "event: response.output_text.delta\n",
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n"
);

fn responses_request(path: &str, body: &[u8]) -> DebugHttpRequest {
    debug_request("POST", path, body)
}

#[test]
fn model_router_retries_same_target_on_2xx_sse_opaque_state_rejection() {
    let (_dir, db, context) = setup_with_paths(
        vec![
            responses_provider_row("channel-a"),
            responses_provider_row("channel-b"),
        ],
        |settings| {
            settings.model_failure_score_threshold = 1;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target("channel-a", 100, 0),
            target("channel-b", 100, 1),
        ],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, _upstream_model_id, protocol, _base_url| {
            assert_eq!(protocol, AiProtocol::OpenAiResponses);
            log.lock().unwrap().push(provider_id);
            let call = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if call == 0 {
                    let upstream_body = serde_json::to_vec(&json!({
                        "model": "vendor-model",
                        "input": [
                            {"type":"message","role":"user","content":"hi"},
                            {"type":"reasoning","id":"rs_1","encrypted_content":"gAAAA-old"}
                        ]
                    }))
                    .unwrap();
                    Ok(sse_test_response(
                        vec![RESPONSES_QUEUED_CHUNK, RESPONSES_OPAQUE_FAILED_CHUNK],
                        upstream_body,
                    ))
                } else {
                    let upstream_body = serde_json::to_vec(&json!({
                        "model": "vendor-model",
                        "input": [{"type":"message","role":"user","content":"hi"}]
                    }))
                    .unwrap();
                    Ok(sse_test_response(
                        vec![RESPONSES_SUCCESS_CHUNK],
                        upstream_body,
                    ))
                }
            })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &responses_request(
            "/plugin/model-router/v1/responses",
            br#"{"model":"smart-model","stream":true,"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
        ),
        &context,
    ));
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempt_count, 1);
    assert!(!response.failover);
    assert_eq!(response.provider_attempts.len(), 1);
    assert!(response.provider_attempts[0].success);
    assert_eq!(
        *attempts.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-a".to_string()],
        "the opaque-state retry must stay on the same target"
    );
    let registry = context
        .health_registry
        .as_ref()
        .expect("paths install health registry")
        .lock()
        .unwrap();
    assert!(
        registry.health_items().is_empty(),
        "a retried 2xx SSE opaque-state rejection must not score health"
    );
}

#[test]
fn model_router_rect023_stream_rejection_is_terminal_without_failover_or_health_penalty() {
    let (_dir, db, context) = setup_with_paths(
        vec![
            responses_provider_row("channel-a"),
            responses_provider_row("channel-b"),
        ],
        |settings| {
            settings.model_failure_score_threshold = 1;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target("channel-a", 100, 0),
            target("channel-b", 100, 1),
        ],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(
        move |provider_id, _upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            let call = counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if call < 2 {
                    let upstream_body = serde_json::to_vec(&json!({
                        "model": "vendor-model",
                        "input": [
                            {"type":"message","role":"user","content":"hi"},
                            {"type":"reasoning","id":"rs_1","encrypted_content":"gAAAA-old"},
                            {"type":"agent_message","author":"/root","recipient":"/root/worker",
                             "content":[{"type":"encrypted_content","encrypted_content":"gAAAA-task"}]}
                        ]
                    }))
                    .unwrap();
                    Ok(sse_test_response(
                        vec![RESPONSES_QUEUED_CHUNK, RESPONSES_OPAQUE_FAILED_CHUNK],
                        upstream_body,
                    ))
                } else {
                    Ok(ok_response(&provider_id, "vendor-model"))
                }
            })
        },
    );
    let request = responses_request(
        "/plugin/model-router/v1/responses",
        br#"{"model":"smart-model","stream":true,"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]},{"type":"reasoning","id":"rs_1","encrypted_content":"gAAAA-old"},{"type":"agent_message","author":"/root","recipient":"/root/worker","content":[{"type":"encrypted_content","encrypted_content":"gAAAA-task"}]}]}"#,
    );

    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(response.status_code, 400);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["error"]["code"], "unreadable_encrypted_agent_task");
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempt_count, 1);
    assert!(!response.failover);
    assert_eq!(response.provider_attempts.len(), 1);
    assert!(!response.provider_attempts[0].success);
    assert_eq!(response.provider_attempts[0].total_attempt_count, 1);
    assert_eq!(
        *attempts.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-a".to_string()],
        "RECT-023 must not retry a third time or fail over to channel-b"
    );
    {
        let registry = context
            .health_registry
            .as_ref()
            .expect("paths install health registry")
            .lock()
            .unwrap();
        assert!(
            registry.health_items().is_empty(),
            "the local terminal 400 must not score health"
        );
    }

    // With a threshold of 1, any recorded health failure would cool channel-a
    // and the next request would skip straight to channel-b.
    let next = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(
        next.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&next.body)
    );
    assert_eq!(next.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(next.attempt_count, 1);
    assert_eq!(
        *attempts.lock().unwrap(),
        vec![
            "channel-a".to_string(),
            "channel-a".to_string(),
            "channel-a".to_string()
        ]
    );
}

#[test]
fn model_router_unreadable_agent_task_response_is_terminal_without_failover() {
    let (_dir, db, context) = setup_with_paths(
        vec![
            responses_provider_row("channel-a"),
            responses_provider_row("channel-b"),
        ],
        |settings| {
            settings.model_failure_score_threshold = 1;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target("channel-a", 100, 0),
            target("channel-b", 100, 1),
        ],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(json_response(
                        400,
                        "Bad Request",
                        json!({
                            "error": {
                                "type": "invalid_request_error",
                                "code": "unreadable_encrypted_agent_task",
                                "message": "The sub-agent task is encrypted."
                            }
                        }),
                        "test",
                        None,
                        "local terminal verdict",
                    ))
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &responses_request(
            "/plugin/model-router/v1/responses",
            br#"{"model":"smart-model","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
        ),
        &context,
    ));
    assert_eq!(response.status_code, 400);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["error"]["code"], "unreadable_encrypted_agent_task");
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempts.len(), 1);
    assert!(!response.failover);
    assert_eq!(*attempts.lock().unwrap(), vec!["channel-a".to_string()]);
    let registry = context
        .health_registry
        .as_ref()
        .expect("paths install health registry")
        .lock()
        .unwrap();
    assert!(registry.health_items().is_empty());
}

const MODEL_ROUTER_FAILURE_ENVELOPE_REQUEST_BODY: &[u8] =
    br#"{"model":"smart-model","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#;

fn model_router_failure_envelope_response() -> DebugHttpResponse {
    json_response(
        200,
        "OK",
        json!({
            "id": "resp_failed",
            "status": "failed",
            "error": {
                "type": "server_error",
                "message": "upstream generation failed"
            }
        }),
        "test",
        None,
        "upstream 2xx protocol failure envelope",
    )
}

#[test]
fn model_router_non_stream_2xx_failure_envelope_returns_502_without_health_penalty() {
    let (_dir, db, context) = setup_with_paths(
        vec![responses_provider_row("channel-a")],
        |settings| {
            settings.model_failure_score_threshold = 1;
        },
    );
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target_with_id("target-a", "channel-a", 100, 0)],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let _guard = install_test_sender(
        move |provider_id, _upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move { Ok(model_router_failure_envelope_response()) })
        },
    );

    let response = crate::host::async_runtime::block_on(route_request(
        &responses_request(
            "/plugin/model-router/v1/responses",
            MODEL_ROUTER_FAILURE_ENVELOPE_REQUEST_BODY,
        ),
        &context,
    ));

    assert_eq!(
        response.status_code,
        502,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["error"]["type"], "server_error", "{body}");
    assert_eq!(body["error"]["message"], "upstream generation failed", "{body}");
    assert_eq!(response.upstream_status_code, Some(200));
    assert_eq!(
        response.error_category.as_deref(),
        Some("upstream_bad_request")
    );
    assert_eq!(response.provider_id.as_deref(), Some("channel-a"));
    assert_eq!(response.attempt_count, 1);
    assert_eq!(response.provider_attempt_count, 1);
    assert!(!response.failover);
    assert_eq!(*attempts.lock().unwrap(), vec!["channel-a".to_string()]);
    let registry = context
        .health_registry
        .as_ref()
        .expect("paths install health registry")
        .lock()
        .unwrap();
    assert!(
        registry.health_items().is_empty(),
        "a non-stream 2xx failure envelope must not deduct health: {:?}",
        registry.health_items()
    );
}

#[test]
fn model_router_non_stream_2xx_failure_envelope_fails_over_without_router_failure_penalty() {
    let (_dir, db, context) = setup_with_paths(
        vec![
            responses_provider_row("channel-a"),
            responses_provider_row("channel-b"),
        ],
        |settings| {
            settings.model_failure_score_threshold = 1;
        },
    );
    install_route(
        &db,
        "smart-model",
        "adaptive",
        vec![
            target_with_id("target-a", "channel-a", 100, 0),
            target_with_id("target-b", "channel-b", 100, 0),
        ],
    );
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = attempts.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock().unwrap().push(provider_id.clone());
            Box::pin(async move {
                if provider_id == "channel-a" {
                    Ok(model_router_failure_envelope_response())
                } else {
                    Ok(ok_response(&provider_id, &upstream_model_id))
                }
            })
        },
    );

    let first = crate::host::async_runtime::block_on(route_request(
        &responses_request(
            "/plugin/model-router/v1/responses",
            MODEL_ROUTER_FAILURE_ENVELOPE_REQUEST_BODY,
        ),
        &context,
    ));
    assert_eq!(
        first.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&first.body)
    );
    assert_eq!(first.provider_id.as_deref(), Some("channel-b"));
    assert_eq!(first.attempt_count, 2);
    assert!(first.failover);
    assert_eq!(first.provider_attempts.len(), 2);
    assert_eq!(first.provider_attempts[0].status_code, Some(502));
    assert_eq!(
        first.provider_attempts[0].error_category.as_deref(),
        Some("upstream_bad_request")
    );
    assert!(first.provider_attempts[1].success);
    assert_eq!(
        *attempts.lock().unwrap(),
        vec!["channel-a".to_string(), "channel-b".to_string()]
    );
    {
        let registry = context
            .health_registry
            .as_ref()
            .expect("paths install health registry")
            .lock()
            .unwrap();
        assert!(
            registry.health_items().is_empty(),
            "failover caused by a 2xx failure envelope must not deduct health: {:?}",
            registry.health_items()
        );
    }

    // The adaptive route must pick channel-a first again: neither the health
    // registry nor ModelRouterRuntime::record_failure may have penalized it.
    let second = crate::host::async_runtime::block_on(route_request(
        &responses_request(
            "/plugin/model-router/v1/responses",
            MODEL_ROUTER_FAILURE_ENVELOPE_REQUEST_BODY,
        ),
        &context,
    ));
    assert_eq!(
        second.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&second.body)
    );
    assert_eq!(
        *attempts.lock().unwrap(),
        vec![
            "channel-a".to_string(),
            "channel-b".to_string(),
            "channel-a".to_string(),
            "channel-b".to_string()
        ],
        "a 2xx failure envelope must not record a model-router failure penalty"
    );

}

// ---- gateway takeover plugin API key enforcement ---------------------------

fn insert_claude_model_router_takeover_provider_with_key(db: &SqliteDbState, api_key: &str) {
    insert_plugin_provider_record_with_settings(
        db,
        Cli::Claude,
        "模型路由",
        0,
        "model-router",
        "builtin:model-router",
        json!({"apiFormat": "anthropic_messages"}),
        json!({
            "env": {
                "ANTHROPIC_AUTH_TOKEN": api_key,
                "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123"
            }
        }),
    );
}

fn insert_codex_model_router_takeover_provider_with_key(db: &SqliteDbState, api_key: &str) {
    insert_plugin_provider_record_with_settings(
        db,
        Cli::Codex,
        "模型路由",
        0,
        "model-router",
        "builtin:model-router",
        json!({"apiFormat": "openai_chat"}),
        json!({
            "config": "model_provider = \"custom\"\n",
            "auth": {"OPENAI_API_KEY": api_key}
        }),
    );
}

fn insert_manual_claude_router_provider(db: &SqliteDbState, api_key: &str) {
    let settings = json!({
        "env": {
            "ANTHROPIC_AUTH_TOKEN": api_key,
            "ANTHROPIC_BASE_URL": "http://127.0.0.1:37123/plugin/model-router/v1"
        }
    });
    db.with_conn(|conn| {
        db_create(
            conn,
            DbTable::CliProvider(Cli::Claude),
            &json!({
                "name": "Manual router",
                "category": "custom",
                "settings_config": serde_json::to_string(&settings).expect("settings json"),
                "extra_settings_config": "{}",
                "is_applied": true,
                "is_disabled": false,
                "sort_index": 0,
                "meta": {"apiFormat": "anthropic_messages"}
            }),
        )
    })
    .expect("insert manual router provider");
}

fn insert_plugin_channel_takeover_provider_with_key(
    db: &SqliteDbState,
    cli: Cli,
    provider_id: &str,
    plugin_spec: &str,
    api_key: &str,
) {
    insert_plugin_provider_record_with_settings(
        db,
        cli,
        "Plugin channel",
        0,
        provider_id,
        plugin_spec,
        json!({"apiFormat": "anthropic_messages"}),
        json!({"env": {"ANTHROPIC_AUTH_TOKEN": api_key}}),
    );
}

fn insert_custom_channel_takeover_provider_with_key(
    db: &SqliteDbState,
    cli: Cli,
    name: &str,
    sort_index: i64,
    channel_id: &str,
    api_key: &str,
) {
    insert_plugin_provider_record_with_settings(
        db,
        cli,
        name,
        sort_index,
        channel_id,
        custom_channels::CUSTOM_CHANNEL_PLUGIN_SPEC,
        json!({"apiFormat": "anthropic_messages"}),
        json!({"env": {"ANTHROPIC_AUTH_TOKEN": api_key}}),
    );
}

fn clear_cli_providers(db: &SqliteDbState, context: &GatewayRuntimeContext, cli: Cli) {
    let table = DbTable::CliProvider(cli).name();
    db.with_conn(|conn| {
        conn.execute(&format!("DELETE FROM {table}"), [])
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
    .expect("clear cli providers");
    context.clear_provider_cache().expect("clear provider cache");
}

fn codex_chat_request(model: &str) -> DebugHttpRequest {
    debug_request(
        "POST",
        "/openai/v1/chat/completions",
        &serde_json::to_vec(&json!({
            "model": model,
            "messages": [{"role": "user", "content": "hi"}],
        }))
        .expect("codex body"),
    )
}

fn ok_response_with_usage(provider_id: &str, upstream_model_id: &str) -> DebugHttpResponse {
    let mut response = json_response(
        200,
        "OK",
        json!({
            "id": "chatcmpl-test",
            "object": "chat.completion",
            "created": 1,
            "model": upstream_model_id,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "ok"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 60, "completion_tokens": 60, "total_tokens": 120},
            "channel": provider_id
        }),
        "test",
        None,
        "model router usage test sender",
    );
    response.token_usage.input_tokens = Some(60);
    response.token_usage.output_tokens = Some(60);
    response
}

fn insert_model_pricing_for_test(
    db: &SqliteDbState,
    model_id: &str,
    input_cost: &str,
    output_cost: &str,
) {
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

#[test]
fn takeover_model_router_provider_authenticates_stored_key_and_attributes_usage() {
    let (_dir, db, context) = setup_with_paths(vec![provider_row("channel-a")], |settings| {
        settings.request_log_enabled = true;
        settings.listen_host = "127.0.0.1".to_string();
        settings.listen_port = 37123;
    });
    let (key_id, secret) = create_test_plugin_key(&db, "takeover key", &[], true);
    enable_plugin_api_key_auth(&db, &context);
    insert_claude_model_router_takeover_provider_with_key(&db, &secret);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    insert_model_pricing_for_test(&db, "smart-model", "100", "100");
    insert_model_pricing_for_test(&db, "vendor-model", "100", "100");
    let _guard = install_test_sender(|provider_id, upstream_model_id, _protocol, _base_url| {
        Box::pin(async move { Ok(ok_response_with_usage(&provider_id, &upstream_model_id)) })
    });

    let request = anthropic_takeover_request("smart-model");
    let response = crate::host::async_runtime::block_on(route_request(&request, &context));
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));

    record_observability(&context, &request, &response);
    let summary = crate::plugins::api_keys::usage::api_key_usage_summary(&db, &key_id)
        .expect("api key usage summary");
    assert_eq!(summary.request_count, 1);
    assert_eq!(summary.success_count, 1);
    assert_eq!(summary.total_tokens, 120);
    assert!(
        summary
            .total_cost_usd
            .parse::<f64>()
            .expect("numeric cost")
            > 0.0,
        "stored cost must be positive: {}",
        summary.total_cost_usd
    );
}

#[test]
fn manual_custom_model_router_provider_authenticates_its_own_api_key() {
    let (_dir, db, context) = setup_with_settings(vec![provider_row("channel-a")], |settings| {
        settings.listen_host = "127.0.0.1".to_string();
        settings.listen_port = 37123;
    });
    let (key_id, secret) = create_test_plugin_key(&db, "manual key", &[], true);
    enable_plugin_api_key_auth(&db, &context);
    insert_manual_claude_router_provider(&db, &secret);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let _guard = install_test_sender(|provider_id, upstream_model_id, _protocol, _base_url| {
        Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
    });

    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("smart-model"),
        &context,
    ));
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));
}

#[test]
fn codex_takeover_model_router_provider_authenticates_its_stored_api_key() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let (key_id, secret) = create_test_plugin_key(&db, "codex key", &[], true);
    enable_plugin_api_key_auth(&db, &context);
    insert_codex_model_router_takeover_provider_with_key(&db, &secret);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let _guard = install_test_sender(|provider_id, upstream_model_id, _protocol, _base_url| {
        Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
    });

    let response = crate::host::async_runtime::block_on(route_request(
        &codex_chat_request("smart-model"),
        &context,
    ));
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));
}

#[test]
fn takeover_model_router_rejects_invalid_disabled_and_placeholder_keys() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let (_, disabled_secret) = create_test_plugin_key(&db, "disabled", &[], false);
    let (_valid_id, valid_secret) = create_test_plugin_key(&db, "valid", &[], true);
    enable_plugin_api_key_auth(&db, &context);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(move |provider_id, upstream_model_id, _protocol, _base_url| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
    });

    for (label, api_key) in [
        ("unknown", "sk-atb-unknown-takeover-key"),
        ("disabled", disabled_secret.as_str()),
    ] {
        clear_cli_providers(&db, &context, Cli::Claude);
        insert_claude_model_router_takeover_provider_with_key(&db, api_key);
        let response = crate::host::async_runtime::block_on(route_request(
            &anthropic_takeover_request("smart-model"),
            &context,
        ));
        assert_eq!(response.status_code, 401, "{label}");
        assert_eq!(response.error_category.as_deref(), Some("invalid_api_key"));
        assert_eq!(response.api_key_id, None, "{label}");
        let body: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(body["error"], "invalid_api_key", "{label}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Placeholder keys keep the historical unauthenticated takeover behavior.
    for (label, settings) in [
        ("plugin placeholder", json!({"env": {"ANTHROPIC_AUTH_TOKEN": "ai-toolbox-plugin"}})),
        ("managed placeholder", json!({})),
    ] {
        clear_cli_providers(&db, &context, Cli::Claude);
        insert_plugin_provider_record_with_settings(
            &db,
            Cli::Claude,
            "模型路由",
            0,
            "model-router",
            "builtin:model-router",
            json!({"apiFormat": "anthropic_messages"}),
            settings,
        );
        let response = crate::host::async_runtime::block_on(route_request(
            &anthropic_takeover_request("smart-model"),
            &context,
        ));
        assert_eq!(
            response.status_code,
            200,
            "{label}: {}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(response.api_key_id, None, "{label}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // With authentication switched off the stored key is not enforced.
    crate::plugins::store::set_api_key_auth_enabled(&db, false).expect("disable auth");
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .api_keys()
        .refresh(&db)
        .expect("refresh keys");
    clear_cli_providers(&db, &context, Cli::Claude);
    insert_claude_model_router_takeover_provider_with_key(&db, &valid_secret);
    let response = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("smart-model"),
        &context,
    ));
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(response.api_key_id, None);
}

#[test]
fn takeover_model_router_enforces_key_channel_scope() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    let (_key_id, secret) = create_test_plugin_key(&db, "a-only", &["channel-a"], true);
    let (_none_key_id, none_secret) = create_test_scoped_plugin_key(
        &db,
        "no channels",
        Some(ApiKeyAccessScope::None),
        &[],
        None,
        &[],
    );
    enable_plugin_api_key_auth(&db, &context);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-b", 100, 0)],
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let _guard = install_test_sender(move |provider_id, upstream_model_id, _protocol, _base_url| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
    });

    for (label, api_key) in [("wrong channel", secret.as_str()), ("no channel", none_secret.as_str())] {
        clear_cli_providers(&db, &context, Cli::Claude);
        insert_claude_model_router_takeover_provider_with_key(&db, api_key);
        let response = crate::host::async_runtime::block_on(route_request(
            &anthropic_takeover_request("smart-model"),
            &context,
        ));
        assert_eq!(response.status_code, 403, "{label}");
        assert_eq!(
            response.error_category.as_deref(),
            Some("api_key_channel_forbidden"),
            "{label}"
        );
        assert_eq!(response.api_key_id, None, "{label}");
        let body: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(body["error"], "api_key_channel_forbidden", "{label}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn takeover_single_channel_rejects_disallowed_key_before_forwarding() {
    let (_dir, db, context) = setup(Vec::new());
    let (_key_id, secret) = create_test_plugin_key(&db, "b-only", &["channel-b"], true);
    enable_plugin_api_key_auth(&db, &context);
    let channel_id = create_test_custom_channel(&db, "http://127.0.0.1:1");

    clear_cli_providers(&db, &context, Cli::Claude);
    insert_plugin_channel_takeover_provider_with_key(
        &db,
        Cli::Claude,
        "channel-a",
        "plugin-channel-a",
        &secret,
    );
    let plugin_channel = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(plugin_channel.status_code, 403);
    assert_eq!(
        plugin_channel.error_category.as_deref(),
        Some("api_key_channel_forbidden")
    );
    assert_eq!(plugin_channel.api_key_id, None);

    clear_cli_providers(&db, &context, Cli::Claude);
    insert_custom_channel_takeover_provider_with_key(
        &db,
        Cli::Claude,
        "Custom channel",
        0,
        &channel_id,
        &secret,
    );
    let custom_channel = crate::host::async_runtime::block_on(route_request(
        &anthropic_takeover_request("public-model"),
        &context,
    ));
    assert_eq!(custom_channel.status_code, 403);
    assert_eq!(
        custom_channel.error_category.as_deref(),
        Some("api_key_channel_forbidden")
    );
    assert_eq!(custom_channel.api_key_id, None);
}

#[test]
fn takeover_openai_models_filters_catalog_by_stored_key_scope() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a"), provider_row("channel-b")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    install_route(
        &db,
        "other-model",
        "failover",
        vec![target("channel-b", 100, 0)],
    );
    let (_key_id, secret) = create_test_plugin_key(&db, "a-only", &["channel-a"], true);
    let (_none_key_id, none_secret) = create_test_scoped_plugin_key(
        &db,
        "no channels",
        Some(ApiKeyAccessScope::None),
        &[],
        None,
        &[],
    );
    enable_plugin_api_key_auth(&db, &context);

    let catalog_ids = |api_key: &str| {
        clear_cli_providers(&db, &context, Cli::Codex);
        insert_codex_model_router_takeover_provider_with_key(&db, api_key);
        let response = crate::host::async_runtime::block_on(route_request(
            &debug_request("GET", "/openai/v1/models", b""),
            &context,
        ));
        assert_eq!(
            response.status_code,
            200,
            "{}",
            String::from_utf8_lossy(&response.body)
        );
        let body: Value = serde_json::from_slice(&response.body).expect("json body");
        let mut ids = body["data"]
            .as_array()
            .expect("data array")
            .iter()
            .map(|model| model["id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    };

    assert_eq!(catalog_ids(&secret), vec!["smart-model".to_string()]);
    assert!(
        catalog_ids(&none_secret).is_empty(),
        "a key scoped to no channel sees an empty catalog instead of a 403"
    );

    clear_cli_providers(&db, &context, Cli::Codex);
    insert_codex_model_router_takeover_provider_with_key(&db, "sk-atb-unknown-models-key");
    let invalid = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/openai/v1/models", b""),
        &context,
    ));
    assert_eq!(invalid.status_code, 401);
    assert_eq!(invalid.error_category.as_deref(), Some("invalid_api_key"));
    let body: Value = serde_json::from_slice(&invalid.body).expect("json body");
    assert_eq!(body["error"], "invalid_api_key");

    // A non-router plugin channel applies the same key check to its catalog.
    clear_cli_providers(&db, &context, Cli::Codex);
    insert_plugin_provider_record_with_settings(
        &db,
        Cli::Codex,
        "Plugin channel",
        0,
        "channel-b",
        "plugin-channel-b",
        json!({"apiFormat": "openai_chat"}),
        json!({"auth": {"OPENAI_API_KEY": secret}}),
    );
    let disallowed = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/openai/v1/models", b""),
        &context,
    ));
    assert_eq!(disallowed.status_code, 403);
    assert_eq!(
        disallowed.error_category.as_deref(),
        Some("api_key_channel_forbidden")
    );

    clear_cli_providers(&db, &context, Cli::Codex);
    insert_plugin_provider_record_with_settings(
        &db,
        Cli::Codex,
        "Plugin channel",
        0,
        "channel-a",
        "plugin-channel-a",
        json!({"apiFormat": "openai_chat"}),
        json!({"auth": {"OPENAI_API_KEY": "sk-atb-unknown-models-key"}}),
    );
    let invalid_channel = crate::host::async_runtime::block_on(route_request(
        &debug_request("GET", "/openai/v1/models", b""),
        &context,
    ));
    assert_eq!(invalid_channel.status_code, 401);
    assert_eq!(
        invalid_channel.error_category.as_deref(),
        Some("invalid_api_key")
    );
}


// ---- Root compatibility mode ------------------------------------------------

#[inline(never)]
fn send_root_request(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
) -> DebugHttpResponse {
    send_root_request_with_options(context, request, &GatewayRequestOptions::default())
}

#[inline(never)]
fn send_root_request_with_options(
    context: &GatewayRuntimeContext,
    request: &DebugHttpRequest,
    options: &GatewayRequestOptions,
) -> DebugHttpResponse {
    crate::host::async_runtime::block_on(route_request_with_options(request, context, options))
}


fn enable_root_compat(db: &SqliteDbState, context: &GatewayRuntimeContext) {
    crate::plugins::store::set_model_router_settings_with_root_compat(
        db,
        "adaptive",
        "disabled",
        1800,
        Some(true),
    )
    .expect("enable root compat setting");
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .model_router()
        .set_root_compat_enabled(true);
}

fn with_host_token(mut request: DebugHttpRequest, token: &str) -> DebugHttpRequest {
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    request.headers.push((
        "x-ai-toolbox-host-token".to_string(),
        token.to_string(),
    ));
    request
}

#[test]
fn plugin_manager_sync_applies_the_stored_root_compat_switch() {
    let (_dir, db, context) = setup(Vec::new());
    let manager = context.plugin_manager.as_ref().expect("plugin manager");
    assert!(!manager.model_router().root_compat_enabled());

    crate::plugins::store::set_model_router_settings_with_root_compat(
        &db,
        "adaptive",
        "disabled",
        1800,
        Some(true),
    )
    .unwrap();
    assert!(manager.sync_model_router_root_compat());
    assert!(manager.model_router().root_compat_enabled());

    crate::plugins::store::set_model_router_settings_with_root_compat(
        &db,
        "adaptive",
        "disabled",
        1800,
        Some(false),
    )
    .unwrap();
    assert!(!manager.sync_model_router_root_compat());
    assert!(!manager.model_router().root_compat_enabled());
}

#[test]
fn root_compat_disabled_keeps_magpie_root_and_rejects_short_gemini_and_mcp() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (base_url, captured) = spawn_mock_chat_upstream();
    let channel_id = create_test_custom_channel(&db, &base_url);

    let catalog = send_root_request(&context, &debug_request("GET", "/v1/models", b""));
    assert_eq!(catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&catalog.body).expect("json body");
    let ids: Vec<&str> = payload["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.contains(&"channel-a/vendor-model"), "{payload}");
    assert!(
        !ids.contains(&"smart-model"),
        "disabled root compat keeps the Magpie catalog: {payload}"
    );

    let magpie_body = chat_body(json!({
        "model": format!("{channel_id}/public-model"),
        "messages": [{"role": "user", "content": "hi"}],
    }));
    let chat = send_root_request(
        &context,
        &debug_request("POST", "/v1/chat/completions", &magpie_body),
    );
    assert_eq!(chat.status_code, 200);
    assert_eq!(chat.route_name, "magpie");
    assert_eq!(chat.provider_id.as_deref(), Some(channel_id.as_str()));
    let upstream_request = captured.lock().unwrap().clone();
    assert!(
        upstream_request.starts_with("POST /v1/chat/completions "),
        "{upstream_request}"
    );

    for (method, path, body) in [
        ("GET", "/v1beta/models", b"".as_slice()),
        (
            "POST",
            "/v1beta/models/vendor-model:generateContent",
            br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#.as_slice(),
        ),
        (
            "POST",
            "/mcp",
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.as_slice(),
        ),
    ] {
        let response = send_root_request(&context, &debug_request(method, path, body));
        assert_eq!(response.status_code, 404, "{method} {path}");
        assert_eq!(response.route_name, "unknown", "{method} {path}");
    }
}

#[test]
fn root_compat_routes_models_inference_and_attributes_api_keys() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (allowed_key_id, allowed_secret) =
        create_test_plugin_key(&db, "channel-a key", &["channel-a"], true);
    let (_denied_key_id, denied_secret) =
        create_test_plugin_key(&db, "channel-b key", &["channel-b"], true);
    enable_plugin_api_key_auth(&db, &context);
    enable_root_compat(&db, &context);

    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let log = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            log.lock()
                .unwrap()
                .push((provider_id.clone(), upstream_model_id.clone()));
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let catalog = send_root_request(&context, &with_api_key(debug_request("GET", "/v1/models", b""), &allowed_secret));
    assert_eq!(catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&catalog.body).expect("json body");
    let data = payload["data"].as_array().expect("data array");
    assert_eq!(data.len(), 1, "{payload}");
    assert_eq!(data[0]["id"], "smart-model");
    assert_eq!(data[0]["owned_by"], "model-router");

    let filtered_catalog = send_root_request(&context, &with_api_key(debug_request("GET", "/v1/models", b""), &denied_secret));
    assert_eq!(filtered_catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&filtered_catalog.body).expect("json body");
    assert_eq!(payload["data"], json!([]));

    let unauthorized = send_root_request(&context, &without_api_key(debug_request("GET", "/v1/models", b"")));
    assert_eq!(unauthorized.status_code, 401);
    let payload: Value = serde_json::from_slice(&unauthorized.body).expect("json body");
    assert_eq!(payload["error"], "invalid_api_key");

    for (path, body) in [
        (
            "/v1/chat/completions",
            br#"{"model":"smart-model","messages":[{"role":"user","content":"hi"}]}"#
                .as_slice(),
        ),
        (
            "/v1/responses",
            br#"{"model":"smart-model","input":"hello"}"#.as_slice(),
        ),
        (
            "/v1/messages",
            br#"{"model":"smart-model","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#
                .as_slice(),
        ),
    ] {
        let response = send_root_request_with_options(
            &context,
            &with_api_key(debug_request("POST", path, body), &allowed_secret),
            &GatewayRequestOptions::default(),
        );
        assert_eq!(
            response.status_code,
            200,
            "{path}: {}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(response.provider_id.as_deref(), Some("channel-a"), "{path}");
        assert_eq!(
            response.upstream_model_id.as_deref(),
            Some("vendor-model"),
            "{path}"
        );
        assert_eq!(
            response.api_key_id.as_deref(),
            Some(allowed_key_id.as_str()),
            "{path}"
        );
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        3,
        "every inference route reached the model router target"
    );

    let unknown = send_root_request_with_options(&context, &with_api_key(
            debug_request(
                "POST",
                "/v1/chat/completions",
                br#"{"model":"missing-model","messages":[{"role":"user","content":"hi"}]}"#,
            ),
            &allowed_secret,
        ), &GatewayRequestOptions::default());
    assert_eq!(unknown.status_code, 404);
    let payload: Value = serde_json::from_slice(&unknown.body).expect("json body");
    assert_eq!(payload["error"], "model_not_found");

    // A key with an RPM limit is enforced on the root compatibility surface.
    let (limited_key_id, limited_secret) = create_api_key(
        &db,
        CreatePluginApiKeyInput {
            name: "limited root compat key".to_string(),
            allowed_channel_ids: Some(vec!["channel-a".to_string()]),
            rate_limit: Some(ApiKeyRateLimitConfig {
                rpm: Some(1),
                ..ApiKeyRateLimitConfig::default()
            }),
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create limited key");
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .api_keys()
        .refresh(&db)
        .expect("refresh plugin API keys");
    let limited_request = || {
        with_api_key(
            debug_request(
                "POST",
                "/v1/chat/completions",
                br#"{"model":"smart-model","messages":[{"role":"user","content":"hi"}]}"#,
            ),
            &limited_secret,
        )
    };
    let first = send_root_request_with_options(&context, &limited_request(), &GatewayRequestOptions::default());
    assert_eq!(first.status_code, 200);
    assert_eq!(first.api_key_id.as_deref(), Some(limited_key_id.id.as_str()));
    let second = send_root_request_with_options(&context, &limited_request(), &GatewayRequestOptions::default());
    assert_eq!(second.status_code, 429);
}

#[test]
fn router_and_root_compat_catalogs_and_inference_respect_api_key_model_allowlist() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-allowed",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    install_route(
        &db,
        "smart-blocked",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (record, secret) = create_api_key(
        &db,
        CreatePluginApiKeyInput {
            name: "model allowlist key".to_string(),
            allowed_channel_ids: Some(vec!["channel-a".to_string()]),
            allowed_models: Some(vec!["smart-allowed".to_string()]),
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create model allowlist key");
    enable_plugin_api_key_auth(&db, &context);
    enable_root_compat(&db, &context);
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_counter = seen.clone();
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            seen_counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    for path in ["/plugin/model-router/v1/models", "/v1/models"] {
        let response = send_root_request_with_options(
            &context,
            &with_api_key(debug_request("GET", path, b""), &secret),
            &GatewayRequestOptions::default(),
        );
        assert_eq!(response.status_code, 200, "{path}");
        let payload: Value = serde_json::from_slice(&response.body).expect("json body");
        let ids: Vec<&str> = payload["data"]
            .as_array()
            .expect("data array")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["smart-allowed"], "{path}");
    }
    for path in [
        "/plugin/model-router/v1beta/models",
        "/v1beta/models",
    ] {
        let response = send_root_request_with_options(
            &context,
            &with_api_key(debug_request("GET", path, b""), &secret),
            &GatewayRequestOptions::default(),
        );
        assert_eq!(response.status_code, 200, "{path}");
        let payload: Value = serde_json::from_slice(&response.body).expect("json body");
        let names: Vec<&str> = payload["models"]
            .as_array()
            .expect("models array")
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect();
        assert_eq!(names, vec!["models/smart-allowed"], "{path}");
    }

    for path in [
        "/v1/chat/completions",
        "/plugin/model-router/v1/chat/completions",
    ] {
        let body = chat_body(json!({
            "model": "smart-blocked",
            "messages": [{"role": "user", "content": "hi"}],
        }));
        let response = send_root_request_with_options(
            &context,
            &with_api_key(debug_request("POST", path, &body), &secret),
            &GatewayRequestOptions::default(),
        );
        assert_eq!(
            response.status_code,
            403,
            "{path}: {:?}",
            String::from_utf8_lossy(&response.body)
        );
        assert_eq!(
            response.error_category.as_deref(),
            Some("api_key_model_forbidden"),
            "{path}"
        );
        assert_eq!(
            response.auth_outcome.as_deref(),
            Some("rejected_model"),
            "{path}"
        );
        assert!(response.api_key_id.is_none(), "{path}");
        assert_eq!(
            response.requested_model.as_deref(),
            Some("smart-blocked"),
            "{path}"
        );
        let payload: Value = serde_json::from_slice(&response.body).expect("json body");
        assert_eq!(payload["error"], "api_key_model_forbidden", "{path}");
        assert_eq!(
            payload["message"],
            "This API key is not allowed to use this model.",
            "{path}"
        );
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "forbidden models must never reach the upstream"
    );

    let allowed_body = chat_body(json!({
        "model": "smart-allowed",
        "messages": [{"role": "user", "content": "hi"}],
    }));
    let allowed = send_root_request_with_options(
        &context,
        &with_api_key(debug_request("POST", "/v1/chat/completions", &allowed_body), &secret),
        &GatewayRequestOptions::default(),
    );
    assert_eq!(
        allowed.status_code,
        200,
        "{:?}",
        String::from_utf8_lossy(&allowed.body)
    );
    assert_eq!(allowed.api_key_id.as_deref(), Some(record.id.as_str()));
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn root_compat_serves_gemini_catalog_generate_and_count_tokens() {
    let mut anthropic_row = provider_row("channel-anthropic");
    anthropic_row.npm = "@ai-sdk/anthropic".to_string();
    anthropic_row.models[0].npm = "@ai-sdk/anthropic".to_string();
    let (_dir, db, context) = setup(vec![provider_row("channel-openai"), anthropic_row]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![
            target_with_id("target-openai", "channel-openai", 100, 0),
            target_with_id("target-anthropic", "channel-anthropic", 100, 1),
        ],
    );
    let (key_id, secret) = create_test_plugin_key(
        &db,
        "root compat channels",
        &["channel-openai", "channel-anthropic"],
        true,
    );
    enable_plugin_api_key_auth(&db, &context);
    enable_root_compat(&db, &context);
    let _guard = install_test_sender(
        move |provider_id, upstream_model_id, _protocol, _base_url| {
            Box::pin(async move { Ok(ok_response(&provider_id, &upstream_model_id)) })
        },
    );

    let catalog = send_root_request_with_options(&context, &with_api_key(debug_request("GET", "/v1beta/models", b""), &secret), &GatewayRequestOptions::default());
    assert_eq!(catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&catalog.body).expect("json body");
    assert_eq!(payload["models"][0]["name"], "models/smart-model", "{payload}");

    let generate = send_root_request_with_options(&context, &with_api_key(
            debug_request(
                "POST",
                "/v1beta/models/smart-model:generateContent",
                br#"{"contents":[{"role":"user","parts":[{"text":"hi"}]}]}"#,
            ),
            &secret,
        ), &GatewayRequestOptions::default());
    assert_eq!(
        generate.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&generate.body)
    );
    assert_eq!(generate.provider_id.as_deref(), Some("channel-openai"));
    assert_eq!(generate.requested_model.as_deref(), Some("smart-model"));
    assert_eq!(generate.upstream_model_id.as_deref(), Some("vendor-model"));
    assert_eq!(generate.api_key_id.as_deref(), Some(key_id.as_str()));

    let count_tokens = send_root_request_with_options(&context, &with_api_key(
            debug_request(
                "POST",
                "/v1/messages/count_tokens",
                br#"{"model":"smart-model","messages":[{"role":"user","content":"hi"}]}"#,
            ),
            &secret,
        ), &GatewayRequestOptions::default());
    assert_eq!(count_tokens.status_code, 200);
    assert_eq!(
        count_tokens.provider_id.as_deref(),
        Some("channel-anthropic")
    );
    // `/count_tokens` is exempt from API key quota/rate-limit admission: it
    // keeps name/outcome attribution for logs but must not stamp `api_key_id`
    // (which feeds the persisted per-key request quota baseline).
    assert_eq!(count_tokens.api_key_id, None);
    assert_eq!(
        count_tokens.api_key_name.as_deref(),
        Some("root compat channels")
    );
    assert_eq!(count_tokens.auth_outcome.as_deref(), Some("api_key"));

    let unauthorized = send_root_request_with_options(&context, &without_api_key(debug_request("GET", "/v1beta/models", b"")), &GatewayRequestOptions::default());
    assert_eq!(unauthorized.status_code, 401);
}

#[test]
fn root_compat_keeps_magpie_quotas_and_trusted_host_token_on_the_magpie_surface() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    install_route(
        &db,
        "smart-model",
        "failover",
        vec![target("channel-a", 100, 0)],
    );
    let (_key_id, secret) = create_test_plugin_key(&db, "channel-a key", &["channel-a"], true);
    enable_plugin_api_key_auth(&db, &context);
    enable_root_compat(&db, &context);
    let (base_url, captured) = spawn_mock_chat_upstream();
    let channel_id = create_test_custom_channel(&db, &base_url);

    let quotas = send_root_request_with_options(&context, &with_api_key(debug_request("GET", "/v1/magpie/quotas", b""), &secret), &GatewayRequestOptions::default());
    assert_eq!(quotas.status_code, 200);
    assert_eq!(quotas.route_name, "magpie");

    let router_catalog = send_root_request_with_options(&context, &with_api_key(debug_request("GET", "/v1/models", b""), &secret), &GatewayRequestOptions::default());
    assert_eq!(router_catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&router_catalog.body).expect("json body");
    assert_eq!(payload["data"][0]["id"], "smart-model", "{payload}");

    let token = crate::plugins::gateway_host_token();
    let magpie_catalog = send_root_request_with_options(&context, &with_host_token(debug_request("GET", "/v1/models", b""), token), &GatewayRequestOptions::default());
    assert_eq!(magpie_catalog.status_code, 200);
    let payload: Value = serde_json::from_slice(&magpie_catalog.body).expect("json body");
    let ids: Vec<&str> = payload["data"]
        .as_array()
        .expect("data array")
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert!(ids.contains(&"channel-a/vendor-model"), "{payload}");
    assert!(!ids.contains(&"smart-model"), "{payload}");

    let magpie_body = chat_body(json!({
        "model": format!("{channel_id}/public-model"),
        "messages": [{"role": "user", "content": "hi"}],
    }));
    let magpie_chat = send_root_request_with_options(
        &context,
        &with_host_token(
            debug_request("POST", "/v1/chat/completions", &magpie_body),
            token,
        ),
        &GatewayRequestOptions::default(),
    );
    assert_eq!(magpie_chat.status_code, 200);
    assert_eq!(magpie_chat.route_name, "magpie");
    assert_eq!(magpie_chat.provider_id.as_deref(), Some(channel_id.as_str()));
    let upstream_request = captured.lock().unwrap().clone();
    assert!(
        upstream_request.starts_with("POST /v1/chat/completions "),
        "{upstream_request}"
    );
}

#[test]
fn root_compat_serves_mcp_on_root_mcp_with_tool_scope_and_keeps_mcp_plugins() {
    let (_dir, db, context) = setup(vec![provider_row("channel-a")]);
    let (_global_id, global_secret) = create_test_plugin_key(&db, "global", &[], true);
    let (_search_id, search_secret) = create_test_scoped_plugin_key(
        &db,
        "search only",
        Some(ApiKeyAccessScope::None),
        &[],
        Some(ApiKeyAccessScope::Selected),
        &["web_search", "web_fetch"],
    );
    let (_no_tools_id, no_tools_secret) = create_test_scoped_plugin_key(
        &db,
        "no tools",
        Some(ApiKeyAccessScope::All),
        &[],
        Some(ApiKeyAccessScope::None),
        &[],
    );
    enable_plugin_api_key_auth(&db, &context);
    enable_root_compat(&db, &context);

    let body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
    for path in ["/mcp", "/mcp/plugins"] {
        let allowed = send_root_request_with_options(&context, &with_api_key(debug_request("POST", path, body), &global_secret), &GatewayRequestOptions::default());
        assert_eq!(allowed.status_code, 200, "{path}");

        let search = send_root_request_with_options(&context, &with_api_key(debug_request("POST", path, body), &search_secret), &GatewayRequestOptions::default());
        assert_eq!(search.status_code, 200, "{path}");

        let denied = send_root_request_with_options(&context, &with_api_key(debug_request("POST", path, body), &no_tools_secret), &GatewayRequestOptions::default());
        assert_eq!(denied.status_code, 403, "{path}");
        assert_eq!(
            denied.error_category.as_deref(),
            Some("api_key_tool_forbidden"),
            "{path}"
        );

        let missing = send_root_request_with_options(&context, &without_api_key(debug_request("POST", path, body)), &GatewayRequestOptions::default());
        assert_eq!(missing.status_code, 401, "{path}");
    }

    let remote = send_root_request_with_options(
        &context,
        &with_api_key(debug_request("POST", "/mcp", body), &global_secret),
        &remote_options("192.168.31.10"),
    );
    assert_eq!(remote.status_code, 403);
    let payload: Value = serde_json::from_slice(&remote.body).expect("json body");
    assert_eq!(payload["error"], "loopback_only");
}

#[test]
fn root_compat_probe_paths_pass_fail_closed_guard_but_root_and_mcp_do_not() {
    let (_dir, _db, context) = setup(vec![provider_row("channel-a")]);
    let remote = remote_options("192.168.31.10");

    for method in ["GET", "HEAD"] {
        for path in ["/v1", "/v1/", "/v1beta", "/v1beta/"] {
            let request = without_api_key(debug_request(method, path, b""));
            assert!(
                authorize_server_fail_closed_request_with_mode(true, &request, &context, &remote)
                    .is_ok(),
                "{method} {path} must stay a probe"
            );
        }
    }

    for (method, path) in [
        ("POST", "/v1"),
        ("GET", "/v1beta/models"),
        ("GET", "/"),
        ("GET", "/mcp"),
        ("POST", "/mcp"),
        ("GET", "/v1/chat/completions"),
    ] {
        let request = without_api_key(debug_request(method, path, b""));
        let rejected =
            authorize_server_fail_closed_request_with_mode(true, &request, &context, &remote)
                .expect_err(&format!("{method} {path} must not be a probe"));
        assert_eq!(rejected.status_code, 401, "{method} {path}");
        assert_eq!(
            rejected.error_category.as_deref(),
            Some("invalid_api_key"),
            "{method} {path}"
        );
    }
}
