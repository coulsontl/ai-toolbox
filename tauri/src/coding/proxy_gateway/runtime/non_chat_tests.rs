//! Regression tests for the non-chat gateway endpoints.
//!
//! Every test drives the real gateway routing path (`route_request`) against a
//! local scripted HTTP upstream so request adaptation, URL construction,
//! response conversion, usage extraction, key rotation and model-router
//! capability filtering are all exercised end to end.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use futures_util::StreamExt;
use serde_json::{json, Value};

use super::http_io::{DebugHttpRequest, DebugHttpResponse};
use super::upstream::route_request;
use super::GatewayRuntimeContext;
use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomHeaderOverride, GatewayCliKey, ProxyGatewaySettings,
};
use crate::coding::proxy_gateway::usage_parser::{from_non_chat_response_body, SseUsageCollector};
use crate::db::helpers::db_put;
use crate::db::schema::DbTable;
use crate::db::SqliteDbState;
use crate::plugins::api_keys::store::{create_api_key, update_api_key};
use crate::plugins::api_keys::types::{
    ApiKeyAccessScope, CreatePluginApiKeyInput, UpdatePluginApiKeyInput,
};
use crate::plugins::custom_channels::{
    self, ChannelEndpointFormat, CustomChannelCreateInput, CustomChannelEndpointOverride,
    CustomChannelModel, GatewayRequestType,
};
use crate::plugins::gateway_bridge::{PluginModelInfo, PluginProviderRow};
use crate::plugins::model_router::{
    upsert_model_route, ModelRouteTargetInput, PluginModelRouteUpsertInput,
};
use crate::plugins::store::set_api_key_auth_enabled;

// ---- Test harness -----------------------------------------------------------

fn setup() -> (tempfile::TempDir, SqliteDbState, GatewayRuntimeContext) {
    setup_with(Vec::new(), |_| {})
}

fn setup_with(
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

fn channel_model(id: &str, api_id: &str) -> CustomChannelModel {
    CustomChannelModel {
        id: id.to_string(),
        name: String::new(),
        api_id: api_id.to_string(),
    }
}

fn endpoint_override(protocol: &str, base_url: &str, path: &str) -> CustomChannelEndpointOverride {
    CustomChannelEndpointOverride {
        protocol: protocol.to_string(),
        base_url: base_url.to_string(),
        path: path.to_string(),
    }
}

fn header_override(op: &str, name: &str, value: &str) -> CustomHeaderOverride {
    CustomHeaderOverride {
        op: op.to_string(),
        name: name.to_string(),
        value: value.to_string(),
        from: String::new(),
        to: String::new(),
    }
}

fn body_override(op: &str, path: &str, value: Value) -> CustomBodyOverride {
    CustomBodyOverride {
        op: op.to_string(),
        path: path.to_string(),
        value: Some(value),
        ..CustomBodyOverride::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn create_channel(
    db: &SqliteDbState,
    name: &str,
    protocol: &str,
    base_url: &str,
    api_key: &str,
    models: Vec<CustomChannelModel>,
    endpoints: Vec<CustomChannelEndpointOverride>,
    header_overrides: Vec<CustomHeaderOverride>,
    body_overrides: Vec<CustomBodyOverride>,
) -> String {
    custom_channels::create_custom_channel(
        db,
        CustomChannelCreateInput {
            name: name.to_string(),
            protocol: protocol.to_string(),
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            key_strategy: None,
            header_overrides: (!header_overrides.is_empty()).then_some(header_overrides),
            body_overrides: (!body_overrides.is_empty()).then_some(body_overrides),
            transform_options: None,
            endpoints: (!endpoints.is_empty()).then_some(endpoints),
            model_protocols: None,
            tags: None,
            models,
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            usage_query: None,
            enabled: Some(true),
            remark: None,
            proxy: None,
            rate_limit: None,
        },
    )
    .expect("create custom channel")
    .id
}

fn debug_request(path: &str, body: &Value) -> DebugHttpRequest {
    let body = serde_json::to_vec(body).expect("serialize request body");
    DebugHttpRequest {
        id: 1,
        method: "POST".to_string(),
        path: path.to_string(),
        headers: vec![
            ("Host".to_string(), "127.0.0.1".to_string()),
            ("Content-Type".to_string(), "application/json".to_string()),
            ("Content-Length".to_string(), body.len().to_string()),
        ],
        body,
    }
}

fn with_bearer(mut request: DebugHttpRequest, secret: &str) -> DebugHttpRequest {
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
    request
        .headers
        .push(("Authorization".to_string(), format!("Bearer {secret}")));
    request
}

fn send(context: &GatewayRuntimeContext, request: DebugHttpRequest) -> DebugHttpResponse {
    crate::host::async_runtime::block_on(route_request(&request, context))
}

fn response_json(response: &DebugHttpResponse) -> Value {
    serde_json::from_slice(&response.body).unwrap_or_else(|error| {
        panic!(
            "response body is not JSON ({error}): {}",
            String::from_utf8_lossy(&response.body)
        )
    })
}

fn header_value<'a>(response: &'a DebugHttpResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

struct TestMultipartPart<'a> {
    name: &'a str,
    filename: Option<&'a str>,
    content: &'a [u8],
}

fn build_multipart(
    boundary: &str,
    line_ending: &str,
    parts: &[TestMultipartPart<'_>],
) -> Vec<u8> {
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{boundary}{line_ending}").as_bytes());
        let disposition = match part.filename {
            Some(filename) => format!(
                "Content-Disposition: form-data; name=\"{}\"; filename=\"{filename}\"{line_ending}",
                part.name
            ),
            None => format!(
                "Content-Disposition: form-data; name=\"{}\"{line_ending}",
                part.name
            ),
        };
        body.extend_from_slice(disposition.as_bytes());
        if part.filename.is_some() {
            body.extend_from_slice(
                format!("Content-Type: application/octet-stream{line_ending}").as_bytes(),
            );
        }
        body.extend_from_slice(line_ending.as_bytes());
        body.extend_from_slice(part.content);
        body.extend_from_slice(line_ending.as_bytes());
    }
    body.extend_from_slice(format!("--{boundary}--{line_ending}").as_bytes());
    body
}

fn multipart_request(path: &str, content_type: &str, body: &[u8]) -> DebugHttpRequest {
    DebugHttpRequest {
        id: 1,
        method: "POST".to_string(),
        path: path.to_string(),
        headers: vec![
            ("Host".to_string(), "127.0.0.1".to_string()),
            ("Content-Type".to_string(), content_type.to_string()),
            ("Content-Length".to_string(), body.len().to_string()),
        ],
        body: body.to_vec(),
    }
}

fn reply_bytes(status: &str, headers: &[(&str, &str)], body: Vec<u8>) -> MockReply {
    MockReply {
        status: status.to_string(),
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect(),
        body,
    }
}

fn dechunk_body(mut raw: &[u8]) -> Vec<u8> {
    let mut decoded = Vec::new();
    loop {
        let Some(position) = raw.windows(2).position(|window| window == b"\r\n") else {
            break;
        };
        let size_text = std::str::from_utf8(&raw[..position]).unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16).unwrap_or(0);
        raw = &raw[position + 2..];
        if size == 0 {
            break;
        }
        let take = size.min(raw.len());
        decoded.extend_from_slice(&raw[..take]);
        raw = &raw[take..];
        if raw.starts_with(b"\r\n") {
            raw = &raw[2..];
        }
    }
    decoded
}

fn parse_http_response(raw: &[u8]) -> (String, Vec<(String, String)>, Vec<u8>) {
    let header_end = find_header_end(raw).expect("HTTP response headers");
    let header_text = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().unwrap_or_default().to_string();
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
        })
        .collect::<Vec<_>>();
    let body = &raw[header_end..];
    let chunked = headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    });
    let decoded = if chunked {
        dechunk_body(body)
    } else {
        body.to_vec()
    };
    (status_line, headers, decoded)
}

fn write_response_over_tcp(
    mut response: DebugHttpResponse,
    settings: &ProxyGatewaySettings,
) -> (std::io::Result<()>, Vec<u8>, DebugHttpResponse) {
    let settings = settings.clone();
    crate::host::async_runtime::block_on(async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        let (write_result, client_bytes) = futures_util::future::join(
            async {
                let result = super::http_io::write_response(
                    &mut server,
                    &mut response,
                    std::time::Instant::now(),
                    &settings,
                )
                .await;
                use tokio::io::AsyncWriteExt as _;
                let _ = server.shutdown().await;
                result
            },
            async {
                use tokio::io::AsyncReadExt;
                let mut collected = Vec::new();
                let mut buffer = [0_u8; 4096];
                loop {
                    match client.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => collected.extend_from_slice(&buffer[..read]),
                    }
                }
                collected
            },
        )
        .await;
        (write_result, client_bytes, response)
    })
}

// ---- Scripted mock upstream -------------------------------------------------

#[derive(Clone)]
struct MockReply {
    status: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn json_reply(status: &str, body: &str) -> MockReply {
    MockReply {
        status: status.to_string(),
        headers: Vec::new(),
        body: body.as_bytes().to_vec(),
    }
}

fn reply_with_headers(status: &str, headers: &[(&str, &str)], body: &str) -> MockReply {
    MockReply {
        status: status.to_string(),
        headers: headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect(),
        body: body.as_bytes().to_vec(),
    }
}

#[derive(Clone, Debug)]
struct CapturedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl CapturedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "captured request body is not JSON ({error}): {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

struct MockUpstream {
    base_url: String,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
}

impl MockUpstream {
    fn requests(&self) -> Vec<CapturedRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn last_request(&self) -> CapturedRequest {
        self.requests()
            .last()
            .cloned()
            .expect("upstream received a request")
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn spawn_mock_upstream(replies: Vec<MockReply>) -> MockUpstream {
    assert!(!replies.is_empty(), "at least one reply is required");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
    let addr = listener.local_addr().expect("mock address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let sink = requests.clone();
    std::thread::spawn(move || {
        let mut reply_index = 0_usize;
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut raw = Vec::new();
            let mut buffer = [0u8; 8192];
            let mut header_end: Option<(usize, usize)> = None;
            loop {
                let read = match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => read,
                    Err(_) => break,
                };
                raw.extend_from_slice(&buffer[..read]);
                if header_end.is_none() {
                    if let Some(end) = find_header_end(&raw) {
                        let header_text = String::from_utf8_lossy(&raw[..end]);
                        let content_length = header_text
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.trim().eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        header_end = Some((end, content_length));
                    }
                }
                if header_end.is_some_and(|(end, length)| raw.len() >= end + length) {
                    break;
                }
            }
            let Some((end, _)) = header_end else {
                continue;
            };
            let header_text = String::from_utf8_lossy(&raw[..end]).to_string();
            let mut lines = header_text.split("\r\n");
            let request_line = lines.next().unwrap_or_default();
            let mut request_parts = request_line.split_whitespace();
            let method = request_parts.next().unwrap_or_default().to_string();
            let target = request_parts.next().unwrap_or_default().to_string();
            let headers = lines
                .filter_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    Some((name.trim().to_ascii_lowercase(), value.trim().to_string()))
                })
                .collect::<Vec<_>>();
            let body = raw[end..].to_vec();
            sink.lock().unwrap().push(CapturedRequest {
                method,
                target,
                headers,
                body,
            });

            let reply = &replies[reply_index.min(replies.len().saturating_sub(1))];
            reply_index += 1;
            let mut response = format!("HTTP/1.1 {}\r\n", reply.status);
            if !reply
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            {
                response.push_str("Content-Type: application/json\r\n");
            }
            for (name, value) in &reply.headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str(&format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                reply.body.len()
            ));
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.write_all(&reply.body);
            let _ = stream.flush();
        }
    });
    MockUpstream {
        base_url: format!("http://{addr}"),
        requests,
    }
}

fn plugin_row(id: &str, model_ids: &[&str]) -> PluginProviderRow {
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

fn route_target(
    id: &str,
    provider_id: &str,
    target_model: &str,
    priority: i32,
) -> ModelRouteTargetInput {
    ModelRouteTargetInput {
        id: Some(id.to_string()),
        provider_id: provider_id.to_string(),
        target_model: target_model.to_string(),
        priority: Some(priority),
        weight: Some(100),
        enabled: Some(true),
        ..ModelRouteTargetInput::default()
    }
}

fn install_route(
    db: &SqliteDbState,
    model_id: &str,
    model_type: &str,
    targets: Vec<ModelRouteTargetInput>,
) {
    let input = PluginModelRouteUpsertInput {
        model_id: model_id.to_string(),
        model_type: Some(model_type.to_string()),
        load_balancer_strategy: Some("failover".to_string()),
        sticky_mode: Some("disabled".to_string()),
        targets: Some(targets),
        ..PluginModelRouteUpsertInput::default()
    };
    upsert_model_route(db, input).expect("install model route");
}

fn create_scoped_key(
    db: &SqliteDbState,
    name: &str,
    channel_scope: ApiKeyAccessScope,
    allowed_channels: &[&str],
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
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create plugin API key");
    (record.id, secret)
}

fn refresh_api_keys(db: &SqliteDbState, context: &GatewayRuntimeContext) {
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .api_keys()
        .refresh(db)
        .expect("refresh API keys");
}

fn enable_api_key_auth(db: &SqliteDbState, context: &GatewayRuntimeContext) {
    set_api_key_auth_enabled(db, true).expect("enable API key auth");
    refresh_api_keys(db, context);
}

// ---- Embeddings -------------------------------------------------------------

#[test]
fn openai_and_jina_embeddings_passthrough_and_cross_protocol() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1,0.2],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":4,"total_tokens":4}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Embeddings",
        "openai-embeddings",
        &upstream.base_url,
        "sk-embed-key",
        vec![channel_model("public-embed", "vendor-embed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/embeddings"),
            &json!({"model": "public-embed", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"][0]["embedding"], json!([0.1, 0.2]));
    assert_eq!(response.token_usage.input_tokens, Some(4));
    assert_eq!(response.token_usage.output_tokens, Some(0));
    assert_eq!(response.token_usage.total_tokens(), Some(4));
    let captured = upstream.last_request();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.target, "/v1/embeddings");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-embed-key"));
    assert_eq!(captured.json()["model"], "vendor-embed");
    assert_eq!(captured.json()["input"], "hello");

    // Jina inbound routed to an OpenAI-protocol upstream: the `task` field is
    // dropped and the response is normalized to the shared list shape.
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/jina/v1/embeddings"),
            &json!({"model": "public-embed", "input": "hello", "task": "retrieval.query", "dimensions": 256}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"][0]["index"], 0);
    assert_eq!(response.token_usage.total_tokens(), Some(4));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-embed");
    assert_eq!(upstream_body["input"], "hello");
    assert_eq!(upstream_body["dimensions"], 256);
    assert!(upstream_body.get("task").is_none());
}

#[test]
fn openai_embeddings_to_gemini_single_batch_and_gemini_passthrough() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"embedding":{"values":[0.1,0.2,0.3]}}"#),
        json_reply(
            "200 OK",
            r#"{"embeddings":[{"values":[1.0,2.0]},{"values":[3.0,4.0]}]}"#,
        ),
        json_reply("200 OK", r#"{"embedding":{"values":[0.5,0.6]}}"#),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Gemini Embeddings",
        "gemini-embeddings",
        &upstream.base_url,
        "gemini-secret-key",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    // Single string input -> :embedContent
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/embeddings"),
            &json!({
                "model": "gemini-embed-model",
                "input": "hello",
                "dimensions": 3,
                "task": "retrieval.query",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["object"], "list");
    assert_eq!(body["model"], "gemini-embed-model");
    assert_eq!(body["data"][0]["object"], "embedding");
    assert_eq!(body["data"][0]["index"], 0);
    assert_eq!(body["data"][0]["embedding"], json!([0.1, 0.2, 0.3]));
    let captured = upstream.last_request();
    assert_eq!(
        captured.target,
        "/v1beta/models/gemini-embed-model:embedContent"
    );
    assert_eq!(
        captured.header("x-goog-api-key"),
        Some("gemini-secret-key")
    );
    assert!(captured.header("authorization").is_none());
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "models/gemini-embed-model");
    assert_eq!(upstream_body["content"]["parts"][0]["text"], "hello");
    assert_eq!(upstream_body["taskType"], "RETRIEVAL_QUERY");
    assert_eq!(upstream_body["outputDimensionality"], 3);

    // Multiple string inputs -> :batchEmbedContents
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/embeddings"),
            &json!({"model": "gemini-embed-model", "input": ["a", "b"]}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["data"].as_array().map(Vec::len), Some(2));
    assert_eq!(body["data"][0]["embedding"], json!([1.0, 2.0]));
    assert_eq!(body["data"][1]["index"], 1);
    assert_eq!(body["data"][1]["embedding"], json!([3.0, 4.0]));
    let captured = upstream.last_request();
    assert_eq!(
        captured.target,
        "/v1beta/models/gemini-embed-model:batchEmbedContents"
    );
    let upstream_body = captured.json();
    let requests = upstream_body["requests"].as_array().expect("requests");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["model"], "models/gemini-embed-model");
    assert_eq!(requests[0]["content"]["parts"][0]["text"], "a");
    assert_eq!(requests[1]["content"]["parts"][0]["text"], "b");
    assert!(requests[0].get("taskType").is_none());

    // Gemini inbound to a Gemini upstream is a same-format passthrough.
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1beta/models/gemini-embed-model:embedContent"),
            &json!({
                "content": {"parts": [{"text": "hi"}]},
                "taskType": "SEMANTIC_SIMILARITY",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response_json(&response),
        json!({"embedding": {"values": [0.5, 0.6]}})
    );
    let captured = upstream.last_request();
    assert_eq!(
        captured.target,
        "/v1beta/models/gemini-embed-model:embedContent"
    );
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "models/gemini-embed-model");
    assert_eq!(upstream_body["taskType"], "SEMANTIC_SIMILARITY");
    assert_eq!(upstream_body["content"]["parts"][0]["text"], "hi");
}

#[test]
fn gemini_inbound_embeddings_convert_to_openai_upstream() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"object":"list","data":[{"object":"embedding","embedding":[0.7,0.8],"index":0}],"model":"vendor-embed"}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1],"index":0},{"object":"embedding","embedding":[0.2],"index":1}],"model":"vendor-embed"}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Embeddings",
        "openai-embeddings",
        &upstream.base_url,
        "sk-openai-key",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1beta/models/gemini-embed-model:embedContent"),
            &json!({
                "content": {"parts": [{"text": "hello"}]},
                "taskType": "RETRIEVAL_QUERY",
                "outputDimensionality": 2,
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response_json(&response),
        json!({"embedding": {"values": [0.7, 0.8]}})
    );
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "gemini-embed-model");
    assert_eq!(upstream_body["input"], "hello");
    assert_eq!(upstream_body["dimensions"], 2);
    assert!(upstream_body.get("task").is_none());

    let response = send(
        &context,
        debug_request(
            &format!(
                "/plugin/{channel_id}/v1beta/models/gemini-embed-model:batchEmbedContents"
            ),
            &json!({
                "requests": [
                    {"content": {"parts": [{"text": "a"}]}, "outputDimensionality": 4},
                    {"content": {"parts": [{"text": "b"}]}},
                ],
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response_json(&response),
        json!({
            "embeddings": [
                {"values": [0.1]},
                {"values": [0.2]},
            ]
        })
    );
    let captured = upstream.last_request();
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "gemini-embed-model");
    assert_eq!(upstream_body["input"], json!(["a", "b"]));
    assert_eq!(upstream_body["dimensions"], 4);
}

#[test]
fn openai_embeddings_to_jina_cross_protocol_and_jina_passthrough() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.3,0.4],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":5,"total_tokens":5}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Jina Embeddings",
        "jina-embeddings",
        &upstream.base_url,
        "jina-secret-key",
        vec![channel_model("public-embed", "vendor-embed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/embeddings"),
            &json!({"model": "public-embed", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"][0]["embedding"], json!([0.3, 0.4]));
    assert_eq!(body["model"], "vendor-embed");
    assert_eq!(response.token_usage.input_tokens, Some(5));
    assert_eq!(response.token_usage.total_tokens(), Some(5));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");
    assert_eq!(captured.header("authorization"), Some("Bearer jina-secret-key"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-embed");
    assert_eq!(upstream_body["input"], "hello");
    assert_eq!(upstream_body["task"], "text-matching");

    // Jina inbound keeps its task and passthrough response verbatim.
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/jina/v1/embeddings"),
            &json!({"model": "public-embed", "input": "hello", "task": "retrieval.query"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["data"][0]["embedding"], json!([0.3, 0.4]));
    let captured = upstream.last_request();
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-embed");
    assert_eq!(upstream_body["task"], "retrieval.query");
    assert_eq!(response.token_usage.total_tokens(), Some(5));
}

#[test]
fn custom_endpoint_path_base_url_and_overrides_apply() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.9],"index":0}],"model":"vendor-embed"}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Override Channel",
        "openai-chat",
        "https://ignored.example.com",
        "sk-override-key",
        vec![channel_model("public-embed", "vendor-embed")],
        vec![endpoint_override(
            "openai-embeddings",
            &format!("{}/custom-prefix/v1", upstream.base_url),
            "/custom/{model}:embed",
        )],
        vec![header_override("set", "X-Custom", "yes")],
        vec![body_override("set", "user", json!("override-user"))],
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/embeddings"),
            &json!({"model": "public-embed", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let captured = upstream.last_request();
    assert_eq!(
        captured.target,
        "/custom-prefix/v1/custom/vendor-embed:embed"
    );
    assert_eq!(captured.header("x-custom"), Some("yes"));
    assert_eq!(captured.header("authorization"), Some("Bearer sk-override-key"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-embed");
    assert_eq!(upstream_body["user"], "override-user");
}

#[test]
fn embedding_url_dedupes_version_segment_and_uses_endpoint_base_url() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1],"index":0}],"model":"m"}"#,
    )]);
    let (_dir, db, context) = setup();

    let versioned = create_channel(
        &db,
        "Versioned",
        "openai-embeddings",
        &format!("{}/v1", upstream.base_url),
        "sk-versioned",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{versioned}/v1/embeddings"),
            &json!({"model": "embed-plain", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(upstream.last_request().target, "/v1/embeddings");

    let override_base = create_channel(
        &db,
        "Base Override",
        "openai-chat",
        "https://ignored.example.com",
        "sk-base-override",
        Vec::new(),
        vec![endpoint_override(
            "openai-embeddings",
            &format!("{}/alt/v1", upstream.base_url),
            "",
        )],
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{override_base}/v1/embeddings"),
            &json!({"model": "embed-alt", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(upstream.last_request().target, "/alt/v1/embeddings");
}

// ---- Rerank -----------------------------------------------------------------

#[test]
fn rerank_routes_rewrite_model_and_extract_usage() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-rerank","object":"list","results":[{"index":1,"relevance_score":0.9,"document":{"text":"b"}},{"index":0,"relevance_score":0.2}],"usage":{"prompt_tokens":15,"total_tokens":15}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Jina Rerank",
        "jina-rerank",
        &upstream.base_url,
        "sk-rerank-key",
        vec![channel_model("public-rerank", "vendor-rerank")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    for path in [format!("/plugin/{channel_id}/v1/rerank"), format!("/plugin/{channel_id}/jina/v1/rerank")] {
        let response = send(
            &context,
            debug_request(
                &path,
                &json!({
                    "model": "public-rerank",
                    "query": "what is rust",
                    "documents": ["a", "b"],
                    "top_n": 2,
                    "return_documents": true,
                }),
            ),
        );
        assert_eq!(response.status_code, 200, "{path}");
        let body = response_json(&response);
        assert_eq!(body["results"][0]["index"], 1);
        assert_eq!(body["results"][0]["relevance_score"], 0.9);
        assert_eq!(response.token_usage.input_tokens, Some(15));
        assert_eq!(response.token_usage.output_tokens, Some(0));
        assert_eq!(response.token_usage.total_tokens(), Some(15));
        let captured = upstream.last_request();
        assert_eq!(captured.target, "/v1/rerank");
        assert_eq!(captured.header("authorization"), Some("Bearer sk-rerank-key"));
        let upstream_body = captured.json();
        assert_eq!(upstream_body["model"], "vendor-rerank");
        assert_eq!(upstream_body["query"], "what is rust");
        assert_eq!(upstream_body["documents"], json!(["a", "b"]));
        assert_eq!(upstream_body["top_n"], 2);
        assert_eq!(upstream_body["return_documents"], true);
    }

    let calls_before = upstream.request_count();
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/rerank"),
            &json!({"model": "public-rerank", "query": "q", "documents": []}),
        ),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert_eq!(upstream.request_count(), calls_before);
}

// ---- TypeSafe SystemOne -----------------------------------------------------

#[test]
fn systemone_rewrites_model_unwraps_envelope_and_rejects_streaming() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"model":"vendor-sys","answers":{"a":1},"usage":{"input_tokens":20,"output_tokens":4}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"success":true,"result":{"model":"vendor-sys","answers":{"a":2},"usage":{"input_tokens":7,"output_tokens":3}}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"success":false,"error":{"message":"upstream exploded"}}"#,
        ),
        json_reply("200 OK", r#"{"success":"yes","result":{"answers":{"a":1}}}"#),
        json_reply("200 OK", r#"{"success":true}"#),
        json_reply("200 OK", r#"{"success":true,"result":{}}"#),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "TypeSafe SystemOne",
        "typesafe-systemone",
        &upstream.base_url,
        "sk-systemone-key",
        vec![channel_model("public-sys", "vendor-sys")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let request_body = json!({
        "model": "public-sys",
        "state": {"counter": 1},
        "questions": [{"id": "q1", "text": "what?"}],
    });

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/systemone"),
            &request_body,
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["answers"]["a"], 1);
    assert_eq!(response.token_usage.input_tokens, Some(20));
    assert_eq!(response.token_usage.output_tokens, Some(4));
    assert_eq!(response.token_usage.total_tokens(), Some(24));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/systemone");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-systemone-key"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-sys");
    assert_eq!(upstream_body["state"]["counter"], 1);
    assert_eq!(upstream_body["questions"][0]["id"], "q1");

    // /typesafe/v1/systemone with a Cloudflare Workers AI envelope.
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/typesafe/v1/systemone"),
            &request_body,
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body, json!({"model": "vendor-sys", "answers": {"a": 2}, "usage": {"input_tokens": 7, "output_tokens": 3}}));
    assert!(body.get("success").is_none());
    assert_eq!(response.token_usage.input_tokens, Some(7));
    assert_eq!(response.token_usage.output_tokens, Some(3));
    assert_eq!(response.token_usage.total_tokens(), Some(10));

    let path = format!("/plugin/{channel_id}/v1/systemone");
    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(response.error_category.as_deref(), Some("systemone_upstream_error"));
    assert_eq!(response_json(&response)["message"], "upstream exploded");

    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response_json(&response)["message"],
        "systemone response envelope has an invalid success flag"
    );

    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response_json(&response)["message"],
        "systemone response envelope is missing result"
    );

    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response_json(&response)["message"],
        "systemone response envelope result is empty"
    );

    // `stream: true` is rejected locally and never reaches the upstream.
    let calls_before = upstream.request_count();
    let mut streaming_body = request_body.clone();
    streaming_body["stream"] = json!(true);
    let response = send(&context, debug_request(&path, &streaming_body));
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message.contains("streaming is not supported")));
    assert_eq!(upstream.request_count(), calls_before);
}

// ---- OpenAI Decisions -------------------------------------------------------

#[test]
fn decisions_rewrites_model_extracts_usage_and_rejects_streaming() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-dec","answers":[{"decision":"allow"}],"usage":{"input_tokens":33}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Decisions",
        "openai-decisions",
        &upstream.base_url,
        "sk-decisions-key",
        vec![channel_model("public-dec", "vendor-dec")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let path = format!("/plugin/{channel_id}/v1/decisions");
    let request_body = json!({
        "model": "public-dec",
        "input": "hello",
        "questions": [{"id": "q1"}],
    });
    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["answers"][0]["decision"], "allow");
    assert_eq!(response.token_usage.input_tokens, Some(33));
    assert_eq!(response.token_usage.total_tokens(), Some(33));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/decisions");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-decisions-key"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-dec");
    assert_eq!(upstream_body["input"], "hello");
    assert_eq!(upstream_body["questions"][0]["id"], "q1");

    let calls_before = upstream.request_count();
    let mut streaming_body = request_body;
    streaming_body["stream"] = json!(true);
    let response = send(&context, debug_request(&path, &streaming_body));
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert_eq!(upstream.request_count(), calls_before);
}

// ---- Image Generation -------------------------------------------------------

#[test]
fn image_generation_json_passthrough_and_sse_streaming() {
    let sse_body = concat!(
        "event: image_generation.partial_image\n",
        "data: {\"type\":\"image_generation.partial_image\",\"b64_json\":\"AA\"}\n",
        "\n",
        "event: image_generation.completed\n",
        "data: {\"type\":\"image_generation.completed\",\"b64_json\":\"BB\",\"usage\":{\"total_tokens\":100,\"input_tokens\":10,\"output_tokens\":90}}\n",
        "\n",
    );
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"created":1,"data":[{"b64_json":"AAAA"}],"usage":{"total_tokens":100,"input_tokens":10,"output_tokens":90}}"#,
        ),
        reply_with_headers(
            "200 OK",
            &[("Content-Type", "text/event-stream")],
            sse_body,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Images",
        "openai-image-generation",
        &upstream.base_url,
        "sk-image-key",
        vec![channel_model("public-img", "vendor-img")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let path = format!("/plugin/{channel_id}/v1/images/generations");
    let response = send(
        &context,
        debug_request(
            &path,
            &json!({"model": "public-img", "prompt": "a cat"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["data"][0]["b64_json"], "AAAA");
    assert_eq!(response.token_usage.input_tokens, Some(10));
    assert_eq!(response.token_usage.output_tokens, Some(90));
    assert_eq!(response.token_usage.total_tokens(), Some(100));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/images/generations");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-image-key"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-img");
    assert_eq!(upstream_body["prompt"], "a cat");

    let response = send(
        &context,
        debug_request(
            &path,
            &json!({"model": "public-img", "prompt": "a cat", "stream": true}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert!(response.is_streaming);
    assert_eq!(
        header_value(&response, "content-type"),
        Some("text/event-stream")
    );
    assert!(response.body.is_empty());
    assert_eq!(response.response_body_bytes, 0);
    let captured = upstream.last_request();
    assert_eq!(captured.json()["stream"], true);

    let mut stream = response.body_stream.expect("streaming body");
    let mut forwarded = Vec::new();
    while let Some(chunk) = crate::host::async_runtime::block_on(stream.next()) {
        forwarded.extend_from_slice(&chunk.expect("stream chunk"));
    }
    assert_eq!(String::from_utf8(forwarded.clone()).unwrap(), sse_body);
    let usage = from_non_chat_response_body(&forwarded);
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(90));
    assert_eq!(usage.total_tokens(), Some(100));

    let mut collector = SseUsageCollector::default();
    collector.push_chunk(GatewayCliKey::OpenCode, &forwarded);
    assert_eq!(collector.terminal_kind(), Some(crate::coding::proxy_gateway::usage_parser::SseTerminalKind::Success));
    let collected_usage = collector.finish(GatewayCliKey::OpenCode);
    assert_eq!(collected_usage.input_tokens, Some(10));
    assert_eq!(collected_usage.output_tokens, Some(90));
    assert_eq!(collected_usage.total_tokens(), Some(100));
}

// ---- Model router and capability filtering ----------------------------------

#[test]
fn model_router_skips_channels_without_capable_endpoint_and_fails_over() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":3,"total_tokens":3}}"#,
    )]);
    let (_dir, db, context) = setup_with(vec![plugin_row("demo-plugin", &["plugin-model"])], |_| {});
    let chat_only = create_channel(
        &db,
        "Chat Only",
        "openai-chat",
        "https://chat-only.example.com",
        "sk-chat-only",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let embeddings = create_channel(
        &db,
        "Embeddings Channel",
        "openai-embeddings",
        &upstream.base_url,
        "sk-embed-router",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "embed-route",
        "embedding",
        vec![
            route_target("target-chat", &chat_only, "chat-model", 0),
            route_target("target-plugin", "demo-plugin", "plugin-model", 1),
            route_target("target-embed", &embeddings, "vendor-embed", 2),
        ],
    );

    let request = debug_request(
        "/plugin/model-router/v1/embeddings",
        &json!({"model": "embed-route", "input": "hello"}),
    );
    let response = send(&context, request);
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["data"][0]["embedding"], json!([0.1]));
    assert_eq!(
        response.provider_id.as_deref(),
        Some(embeddings.as_str())
    );
    assert_eq!(response.requested_model.as_deref(), Some("embed-route"));
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-embed"));
    assert_eq!(response.cli_key, Some(GatewayCliKey::OpenCode));
    assert!(response.failover);
    let attempts = &response.provider_attempts;
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0].provider_id.as_deref(), Some(chat_only.as_str()));
    assert_eq!(attempts[0].error_category.as_deref(), Some("unsupported_endpoint"));
    assert!(!attempts[0].success);
    assert_eq!(attempts[1].provider_id.as_deref(), Some("demo-plugin"));
    assert_eq!(attempts[1].error_category.as_deref(), Some("unsupported_endpoint"));
    assert!(!attempts[1].success);
    assert_eq!(attempts[2].provider_id.as_deref(), Some(embeddings.as_str()));
    assert_eq!(attempts[2].status_code, Some(200));
    assert!(attempts[2].success);

    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");
    assert_eq!(captured.json()["model"], "vendor-embed");
    assert_eq!(
        captured.header("authorization"),
        Some("Bearer sk-embed-router")
    );
    assert_eq!(response.token_usage.total_tokens(), Some(3));
}

#[test]
fn model_router_returns_501_when_no_target_supports_the_endpoint() {
    let (_dir, db, context) = setup();
    let chat_only = create_channel(
        &db,
        "Chat Only",
        "openai-chat",
        "https://chat-only.example.com",
        "sk-chat-only",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "rerank-route",
        "rerank",
        vec![route_target("target-chat", &chat_only, "chat-model", 0)],
    );

    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/rerank",
            &json!({"model": "rerank-route", "query": "q", "documents": ["a"]}),
        ),
    );
    assert_eq!(response.status_code, 501);
    let body = response_json(&response);
    assert_eq!(body["error"], "unsupported_endpoint");
    assert_eq!(response.error_category.as_deref(), Some("unsupported_endpoint"));
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("unsupported_endpoint")
    );
    assert!(!response.provider_attempts[0].success);
}

#[test]
fn model_router_current_protocol_shapes_for_systemone_decisions_and_image() {
    let systemone_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-sys","answers":{"ok":true},"usage":{"input_tokens":2,"output_tokens":1}}"#,
    )]);
    let decisions_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-dec","answers":[],"usage":{"input_tokens":6}}"#,
    )]);
    let image_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"created":1,"data":[{"b64_json":"AA"}],"usage":{"total_tokens":8,"input_tokens":2,"output_tokens":6}}"#,
    )]);
    let (_dir, db, context) = setup();
    let systemone_channel = create_channel(
        &db,
        "SystemOne",
        "typesafe-systemone",
        &systemone_upstream.base_url,
        "sk-sys",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let decisions_channel = create_channel(
        &db,
        "Decisions",
        "openai-decisions",
        &decisions_upstream.base_url,
        "sk-dec",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let image_channel = create_channel(
        &db,
        "Images",
        "openai-image-generation",
        &image_upstream.base_url,
        "sk-img",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "sys-route",
        "systemone",
        vec![route_target("t-sys", &systemone_channel, "vendor-sys", 0)],
    );
    install_route(
        &db,
        "dec-route",
        "decisions",
        vec![route_target("t-dec", &decisions_channel, "vendor-dec", 0)],
    );
    install_route(
        &db,
        "image-route",
        "image",
        vec![route_target("t-img", &image_channel, "vendor-img", 0)],
    );

    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/systemone",
            &json!({"model": "sys-route", "state": {}, "questions": [{"q": 1}]}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["answers"]["ok"], true);
    assert_eq!(response.token_usage.total_tokens(), Some(3));

    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/decisions",
            &json!({"model": "dec-route", "input": "x", "questions": []}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.token_usage.input_tokens, Some(6));

    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/images/generations",
            &json!({"model": "image-route", "prompt": "cat"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.token_usage.total_tokens(), Some(8));
}

// ---- API key authentication and channel scope -------------------------------

#[test]
fn api_key_auth_and_channel_scope_apply_to_non_chat_routes() {
    let allowed_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1],"index":0}],"model":"m","usage":{"prompt_tokens":2,"total_tokens":2}}"#,
    )]);
    let second_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.2],"index":0}],"model":"m","usage":{"prompt_tokens":2,"total_tokens":2}}"#,
    )]);
    let (_dir, db, context) = setup();
    let allowed_channel = create_channel(
        &db,
        "Allowed Embeddings",
        "openai-embeddings",
        &allowed_upstream.base_url,
        "sk-allowed-channel",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let second_channel = create_channel(
        &db,
        "Second Embeddings",
        "openai-embeddings",
        &second_upstream.base_url,
        "sk-second-channel",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let chat_channel = create_channel(
        &db,
        "Chat Channel",
        "openai-chat",
        "https://chat-only.example.com",
        "sk-chat-channel",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    enable_api_key_auth(&db, &context);

    let path = format!("/plugin/{allowed_channel}/v1/embeddings");
    let body = json!({"model": "embed-model", "input": "hello"});

    // Missing key -> 401
    let response = send(&context, debug_request(&path, &body));
    assert_eq!(response.status_code, 401);
    assert_eq!(response_json(&response)["error"], "invalid_api_key");

    // Wrong channel scope -> 403 before any upstream call.
    let (_, wrong_secret) = create_scoped_key(
        &db,
        "wrong-channel",
        ApiKeyAccessScope::Selected,
        &[chat_channel.as_str()],
    );
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(debug_request(&path, &body), &wrong_secret),
    );
    assert_eq!(response.status_code, 403);
    assert_eq!(
        response_json(&response)["error"],
        "api_key_channel_forbidden"
    );

    // channel_scope None may not use any channel.
    let (_, none_secret) = create_scoped_key(&db, "no-channel", ApiKeyAccessScope::None, &[]);
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(debug_request(&path, &body), &none_secret),
    );
    assert_eq!(response.status_code, 403);
    assert_eq!(
        response_json(&response)["error"],
        "api_key_channel_forbidden"
    );
    assert_eq!(allowed_upstream.request_count(), 0);

    // Valid scoped key -> 200 and attributed to the key.
    let (allowed_key_id, allowed_secret) = create_scoped_key(
        &db,
        "allowed",
        ApiKeyAccessScope::Selected,
        &[allowed_channel.as_str()],
    );
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(debug_request(&path, &body), &allowed_secret),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.api_key_id.as_deref(), Some(allowed_key_id.as_str()));
    assert_eq!(allowed_upstream.request_count(), 1);

    // Model router targets are filtered by the same key scope.
    install_route(
        &db,
        "embed-route",
        "embedding",
        vec![
            route_target("t-allowed", &allowed_channel, "embed-model", 0),
            route_target("t-second", &second_channel, "embed-model", 1),
        ],
    );
    let route_request_body = json!({"model": "embed-route", "input": "hello"});
    let (second_key_id, second_secret) = create_scoped_key(
        &db,
        "second-only",
        ApiKeyAccessScope::Selected,
        &[second_channel.as_str()],
    );
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(
            debug_request("/plugin/model-router/v1/embeddings", &route_request_body),
            &second_secret,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.api_key_id.as_deref(), Some(second_key_id.as_str()));
    assert_eq!(
        response.provider_id.as_deref(),
        Some(second_channel.as_str())
    );
    assert_eq!(allowed_upstream.request_count(), 1);
    assert_eq!(second_upstream.request_count(), 1);

    // A key whose scope excludes every target gets 403, not a 404/502.
    let (_, unrelated_secret) = create_scoped_key(
        &db,
        "unrelated",
        ApiKeyAccessScope::Selected,
        &[chat_channel.as_str()],
    );
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(
            debug_request("/plugin/model-router/v1/embeddings", &route_request_body),
            &unrelated_secret,
        ),
    );
    assert_eq!(response.status_code, 403);
    assert_eq!(
        response_json(&response)["error"],
        "api_key_channel_forbidden"
    );
    assert_eq!(allowed_upstream.request_count(), 1);
    assert_eq!(second_upstream.request_count(), 1);
}

// ---- Custom channel multi-key rotation --------------------------------------

#[test]
fn custom_channel_multi_key_rotates_on_429_and_cools_the_key() {
    let upstream = spawn_mock_upstream(vec![
        reply_with_headers(
            "429 Too Many Requests",
            &[("Retry-After", "30")],
            r#"{"error":"rate limited"}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"object":"list","data":[{"object":"embedding","embedding":[0.5],"index":0}],"model":"m"}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"object":"list","data":[{"object":"embedding","embedding":[0.6],"index":0}],"model":"m"}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Multi Key",
        "openai-embeddings",
        &upstream.base_url,
        "sk-key-1,sk-key-2",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let path = format!("/plugin/{channel_id}/v1/embeddings");
    let body = json!({"model": "embed-model", "input": "hello"});

    let response = send(&context, debug_request(&path, &body));
    assert_eq!(response.status_code, 200);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 2);
    let first_key = requests[0]
        .header("authorization")
        .expect("first authorization")
        .to_string();
    let second_key = requests[1]
        .header("authorization")
        .expect("second authorization")
        .to_string();
    let mut expected = vec![
        "Bearer sk-key-1".to_string(),
        "Bearer sk-key-2".to_string(),
    ];
    expected.sort();
    let mut observed = vec![first_key.clone(), second_key.clone()];
    observed.sort();
    assert_eq!(observed, expected, "both keys must be tried in turn");
    assert_eq!(response_json(&response)["data"][0]["embedding"], json!([0.5]));

    // The rate-limited key is cooling down, so the next request starts on the
    // healthy key instead of hitting 429 again.
    let response = send(&context, debug_request(&path, &body));
    assert_eq!(response.status_code, 200);
    let requests = upstream.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].header("authorization"),
        Some(second_key.as_str())
    );
}

// ---- Magpie root non-chat routes --------------------------------------------

#[test]
fn magpie_root_embeddings_routes_provider_slash_model() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.2,0.3],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":3,"total_tokens":3}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Magpie Embeddings",
        "openai-embeddings",
        &upstream.base_url,
        "sk-magpie-embed",
        vec![channel_model("public-embed", "vendor-embed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let composite_model = format!("{channel_id}/public-embed");

    let response = send(
        &context,
        debug_request(
            "/v1/embeddings",
            &json!({"model": composite_model, "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.route_name, "magpie");
    assert_eq!(
        header_value(&response, "X-Magpie-Provider"),
        Some(channel_id.as_str())
    );
    assert_eq!(
        header_value(&response, "X-Magpie-Model"),
        Some(composite_model.as_str())
    );
    assert_eq!(response_json(&response)["data"][0]["embedding"], json!([0.2, 0.3]));
    assert_eq!(response.token_usage.total_tokens(), Some(3));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");
    assert_eq!(captured.json()["model"], "vendor-embed");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-magpie-embed"));

    let response = send(
        &context,
        debug_request(
            "/v1/embeddings",
            &json!({"model": "missing-slash", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_model");
}

// ---- Observability ----------------------------------------------------------

#[test]
fn observability_records_non_chat_usage_summary_and_detail() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":12,"total_tokens":12}}"#,
    )]);
    let (_dir, db, context) = setup_with(Vec::new(), |settings| {
        settings.request_log_enabled = true;
        settings.metrics_enabled = true;
        settings.store_headers = true;
        settings.store_request_body = true;
        settings.store_response_body = true;
    });
    let channel_id = create_channel(
        &db,
        "Observability",
        "openai-embeddings",
        &upstream.base_url,
        "sk-observability",
        vec![channel_model("public-embed", "vendor-embed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let request = debug_request(
        &format!("/plugin/{channel_id}/v1/embeddings"),
        &json!({"model": "public-embed", "input": "hello"}),
    );
    let response = send(&context, request.clone());
    assert_eq!(response.status_code, 200);

    let started_at = chrono::Utc::now();
    let ended_at = chrono::Utc::now();
    super::observability::record_gateway_observability(
        &request,
        &response,
        &context,
        started_at,
        ended_at,
    );

    let logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &crate::coding::proxy_gateway::types::GatewayRequestLogFilters::default(),
        0,
        10,
        true,
    )
    .expect("request logs");
    let item = logs.data.first().expect("request log row");
    let detail = crate::coding::proxy_gateway::request_log::get_request_log_detail(
        context.paths.as_ref().expect("gateway paths"),
        &item.trace_id,
    )
    .expect("read request detail")
    .expect("jsonl request detail");
    assert_eq!(detail.summary.route_name, "plugin");
    assert_eq!(detail.summary.provider_id.as_deref(), Some(channel_id.as_str()));
    assert_eq!(detail.summary.requested_model.as_deref(), Some("public-embed"));
    assert_eq!(detail.summary.upstream_model_id.as_deref(), Some("vendor-embed"));
    assert_eq!(detail.summary.input_tokens, Some(12));
    assert_eq!(detail.summary.total_tokens, Some(12));
    assert!(detail.summary.success);
    assert!(detail
        .upstream_request_body
        .as_deref()
        .is_some_and(|body| body.contains("vendor-embed")));
}

// ---- Multipart parsing ------------------------------------------------------

#[test]
fn multipart_parses_quoted_and_unquoted_boundaries_and_preserves_binary_bytes() {
    let binary_png = [
        0x89_u8, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0xFF, 0xFE, 0x00, 0x7F, 0x80,
        b'P', b'N', b'G', 0x00,
    ];
    let boundary = "----abc123";
    let quoted_content_type = format!("multipart/form-data; BOUNDARY=\"{boundary}\"");
    let unquoted_content_type = format!("multipart/form-data; boundary={boundary}");
    let body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-model",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: "describe 图片".as_bytes(),
            },
            TestMultipartPart {
                name: "image",
                filename: Some("photo.png"),
                content: &binary_png,
            },
        ],
    );

    assert_eq!(
        super::multipart::extract_multipart_field(&quoted_content_type, &body, "model")
            .as_deref(),
        Some("public-model")
    );
    assert_eq!(
        super::multipart::extract_multipart_field(&unquoted_content_type, &body, "prompt")
            .as_deref(),
        Some("describe 图片")
    );
    assert_eq!(
        super::multipart::extract_multipart_field(&unquoted_content_type, &body, "stream"),
        None
    );
    assert!(super::multipart::multipart_has_part(
        &quoted_content_type,
        &body,
        &["image", "image[]"]
    ));
    assert!(!super::multipart::multipart_has_part(
        &quoted_content_type,
        &body,
        &["mask"]
    ));

    let rewritten = super::multipart::rewrite_multipart_text_field(
        &quoted_content_type,
        &body,
        "model",
        "vendor-model-longer",
    )
    .expect("model rewrite");
    assert_eq!(
        rewritten.len(),
        body.len() + "vendor-model-longer".len() - "public-model".len()
    );
    assert_eq!(
        super::multipart::extract_multipart_field(&quoted_content_type, &rewritten, "model")
            .as_deref(),
        Some("vendor-model-longer")
    );
    let expected = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-model-longer",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: "describe 图片".as_bytes(),
            },
            TestMultipartPart {
                name: "image",
                filename: Some("photo.png"),
                content: &binary_png,
            },
        ],
    );
    assert_eq!(rewritten, expected, "only the model part content may change");
    assert!(rewritten
        .windows(binary_png.len())
        .any(|window| window == binary_png));

    // LF-only multipart framing is accepted and rewritten just as losslessly.
    let lf_body = build_multipart(
        boundary,
        "\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-model",
            },
            TestMultipartPart {
                name: "image[]",
                filename: Some("many.png"),
                content: &binary_png,
            },
        ],
    );
    assert!(lf_body.windows(binary_png.len()).any(|window| window == binary_png));
    assert!(super::multipart::multipart_has_part(
        &unquoted_content_type,
        &lf_body,
        &["image", "image[]"]
    ));
    let lf_rewritten = super::multipart::rewrite_multipart_text_field(
        &unquoted_content_type,
        &lf_body,
        "model",
        "vendor-model",
    )
    .expect("lf model rewrite");
    let expected_lf = build_multipart(
        boundary,
        "\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-model",
            },
            TestMultipartPart {
                name: "image[]",
                filename: Some("many.png"),
                content: &binary_png,
            },
        ],
    );
    assert_eq!(lf_rewritten, expected_lf);
}

#[test]
fn multipart_rejects_invalid_inputs_without_panicking() {
    let valid_body = b"--abc\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nx\r\n--abc--\r\n";

    let error = super::multipart::parse_multipart_parts("multipart/form-data", valid_body)
        .expect_err("missing boundary");
    assert!(error.contains("boundary"), "{error}");

    let error =
        super::multipart::parse_multipart_parts("multipart/form-data; boundary=\"\"", valid_body)
            .expect_err("empty boundary");
    assert!(error.contains("boundary"), "{error}");

    let error = super::multipart::parse_multipart_parts(
        "application/json; boundary=abc",
        valid_body,
    )
    .expect_err("wrong media type");
    assert!(error.contains("multipart/form-data"), "{error}");

    let error = super::multipart::parse_multipart_parts("multipart/form-data; boundary=abc", b"")
        .expect_err("empty body");
    assert!(error.contains("empty"), "{error}");

    let missing_close = b"--abc\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nx\r\n";
    let error =
        super::multipart::parse_multipart_parts("multipart/form-data; boundary=abc", missing_close)
            .expect_err("missing closing boundary");
    assert!(error.contains("closing boundary"), "{error}");

    assert_eq!(
        super::multipart::extract_multipart_field("multipart/form-data", valid_body, "model"),
        None
    );
    assert!(!super::multipart::multipart_has_part(
        "multipart/form-data; boundary=abc",
        missing_close,
        &["model"]
    ));
    assert_eq!(
        super::multipart::rewrite_multipart_text_field(
            "multipart/form-data; boundary=abc",
            missing_close,
            "model",
            "y"
        ),
        None
    );
    assert_eq!(
        super::multipart::rewrite_multipart_text_field(
            "multipart/form-data; boundary=abc",
            valid_body,
            "missing",
            "y"
        ),
        None
    );
}

// ---- Image edits ------------------------------------------------------------

#[test]
fn image_edit_multipart_rewrites_model_losslessly_and_json_applies_overrides() {
    let binary_png = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0xFF, 0x00, 0xFE, 0x42,
    ];
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"created":1,"data":[{"b64_json":"AAAA"}],"usage":{"total_tokens":100,"input_tokens":10,"output_tokens":90}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"created":2,"data":[{"b64_json":"BBBB"}],"usage":{"total_tokens":8,"input_tokens":2,"output_tokens":6}}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Image Edit",
        "openai-image-edit",
        &upstream.base_url,
        "sk-edit-key",
        vec![channel_model("public-edit", "vendor-edit")],
        Vec::new(),
        Vec::new(),
        vec![body_override("set", "user", json!("override-user"))],
    );

    let boundary = "----editboundary";
    let content_type = format!("multipart/form-data; boundary=\"{boundary}\"");
    let request_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-edit",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"make it blue",
            },
            TestMultipartPart {
                name: "image",
                filename: Some("input.png"),
                content: &binary_png,
            },
        ],
    );
    let path = format!("/plugin/{channel_id}/v1/images/edits");
    let response = send(
        &context,
        multipart_request(&path, &content_type, &request_body),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["data"][0]["b64_json"], "AAAA");
    assert_eq!(response.token_usage.input_tokens, Some(10));
    assert_eq!(response.token_usage.output_tokens, Some(90));
    assert_eq!(response.token_usage.total_tokens(), Some(100));

    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/images/edits");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-edit-key"));
    assert_eq!(captured.header("content-type"), Some(content_type.as_str()));
    let expected_upstream_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-edit",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"make it blue",
            },
            TestMultipartPart {
                name: "image",
                filename: Some("input.png"),
                content: &binary_png,
            },
        ],
    );
    assert_eq!(captured.body, expected_upstream_body);
    assert!(super::multipart::extract_multipart_field(
        &content_type,
        &captured.body,
        "user"
    )
    .is_none());

    // JSON mode applies both model rewrite and body overrides.
    let json_mode_response = send(
        &context,
        debug_request(
            &path,
            &json!({
                "model": "public-edit",
                "prompt": "edit this",
                "image": "data:image/png;base64,AAAA",
            }),
        ),
    );
    assert_eq!(json_mode_response.status_code, 200);
    assert_eq!(response_json(&json_mode_response)["data"][0]["b64_json"], "BBBB");
    assert_eq!(json_mode_response.token_usage.total_tokens(), Some(8));
    let captured = upstream.last_request();
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-edit");
    assert_eq!(upstream_body["prompt"], "edit this");
    assert_eq!(upstream_body["user"], "override-user");

    // Multipart requests validate required fields before calling upstream.
    let calls_before = upstream.request_count();
    let bad_body = build_multipart(
        boundary,
        "\r\n",
        &[TestMultipartPart {
            name: "model",
            filename: None,
            content: b"public-edit",
        }],
    );
    let response = send(
        &context,
        multipart_request(&path, &content_type, &bad_body),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    let response = send(
        &context,
        multipart_request(&path, "multipart/form-data", &request_body),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert_eq!(upstream.request_count(), calls_before);
}

#[test]
fn image_edit_stream_true_forwards_sse_partial_images() {
    let sse_body = concat!(
        "event: image_generation.partial_image\n",
        "data: {\"type\":\"image_generation.partial_image\",\"b64_json\":\"AA\"}\n",
        "\n",
        "event: image_generation.completed\n",
        "data: {\"type\":\"image_generation.completed\",\"b64_json\":\"BB\",\"usage\":{\"total_tokens\":100,\"input_tokens\":10,\"output_tokens\":90}}\n",
        "\n",
    );
    let upstream = spawn_mock_upstream(vec![
        reply_with_headers(
            "200 OK",
            &[("Content-Type", "text/event-stream")],
            sse_body,
        ),
        reply_with_headers(
            "200 OK",
            &[("Content-Type", "text/event-stream")],
            sse_body,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "SSE Image Edit",
        "openai-image-edit",
        &upstream.base_url,
        "sk-edit-sse",
        vec![channel_model("public-edit", "vendor-edit")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let path = format!("/plugin/{channel_id}/v1/images/edits");

    let response = send(
        &context,
        debug_request(
            &path,
            &json!({"model": "public-edit", "prompt": "edit", "stream": true}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert!(response.is_streaming);
    assert_eq!(
        header_value(&response, "content-type"),
        Some("text/event-stream")
    );
    assert_eq!(upstream.last_request().json()["stream"], true);
    let (write_result, client_bytes, response) =
        write_response_over_tcp(response, &ProxyGatewaySettings::default());
    assert!(write_result.is_ok());
    let (status_line, _, forwarded) = parse_http_response(&client_bytes);
    assert!(status_line.starts_with("HTTP/1.1 200"));
    assert_eq!(String::from_utf8(forwarded).unwrap(), sse_body);
    assert_eq!(
        response.stream_outcome,
        crate::coding::proxy_gateway::types::GatewayStreamOutcome::Completed
    );
    assert_eq!(response.token_usage.input_tokens, Some(10));
    assert_eq!(response.token_usage.output_tokens, Some(90));
    assert_eq!(response.token_usage.total_tokens(), Some(100));

    // Multipart stream=true uses the same SSE path and preserves the file.
    let boundary = "----editsse";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let binary_png = [0x89_u8, 0x50, 0x4E, 0x47, 0x00, 0xFF];
    let request_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-edit",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"edit",
            },
            TestMultipartPart {
                name: "image",
                filename: Some("a.png"),
                content: &binary_png,
            },
            TestMultipartPart {
                name: "stream",
                filename: None,
                content: b"true",
            },
        ],
    );
    let response = send(
        &context,
        multipart_request(&path, &content_type, &request_body),
    );
    assert_eq!(response.status_code, 200);
    assert!(response.is_streaming);
    let captured = upstream.last_request();
    assert_eq!(
        super::multipart::extract_multipart_field(
            &content_type,
            &captured.body,
            "stream"
        )
        .as_deref(),
        Some("true")
    );
    let expected_upstream_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-edit",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"edit",
            },
            TestMultipartPart {
                name: "image",
                filename: Some("a.png"),
                content: &binary_png,
            },
            TestMultipartPart {
                name: "stream",
                filename: None,
                content: b"true",
            },
        ],
    );
    assert_eq!(captured.body, expected_upstream_body);
    let (write_result, client_bytes, response) =
        write_response_over_tcp(response, &ProxyGatewaySettings::default());
    assert!(write_result.is_ok());
    let (_, _, forwarded) = parse_http_response(&client_bytes);
    assert_eq!(String::from_utf8(forwarded).unwrap(), sse_body);
    assert_eq!(
        response.stream_outcome,
        crate::coding::proxy_gateway::types::GatewayStreamOutcome::Completed
    );
}

#[test]
fn image_edit_model_router_skips_unsupported_channel_and_fails_over() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"created":1,"data":[{"b64_json":"CCCC"}],"usage":{"total_tokens":9,"input_tokens":3,"output_tokens":6}}"#,
    )]);
    let (_dir, db, context) = setup();
    let chat_only = create_channel(
        &db,
        "Chat Only",
        "openai-chat",
        "https://chat-only.example.com",
        "sk-chat-only",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let edit_channel = create_channel(
        &db,
        "Image Edit Channel",
        "openai-image-edit",
        &upstream.base_url,
        "sk-edit-router",
        vec![channel_model("public-edit", "vendor-edit")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "edit-route",
        "image",
        vec![
            route_target("target-chat", &chat_only, "chat-model", 0),
            route_target("target-edit", &edit_channel, "public-edit", 1),
        ],
    );

    let boundary = "----routeredit";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let binary_png = [0x89_u8, 0x50, 0x4E, 0x47, 0x00, 0xFF, 0x01];
    let request_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"edit-route",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"route me",
            },
            TestMultipartPart {
                name: "image[]",
                filename: Some("a.png"),
                content: &binary_png,
            },
        ],
    );
    let response = send(
        &context,
        multipart_request(
            "/plugin/model-router/v1/images/edits",
            &content_type,
            &request_body,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some(edit_channel.as_str()));
    assert_eq!(response.requested_model.as_deref(), Some("edit-route"));
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-edit"));
    assert!(response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("unsupported_endpoint")
    );
    assert_eq!(response.provider_attempts[1].status_code, Some(200));
    assert_eq!(response.token_usage.total_tokens(), Some(9));

    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/images/edits");
    assert_eq!(captured.header("content-type"), Some(content_type.as_str()));
    let expected_upstream_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-edit",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"route me",
            },
            TestMultipartPart {
                name: "image[]",
                filename: Some("a.png"),
                content: &binary_png,
            },
        ],
    );
    assert_eq!(captured.body, expected_upstream_body);
}

// ---- Audio speech -----------------------------------------------------------

#[test]
fn audio_speech_non_stream_preserves_binary_audio_and_content_type() {
    let mp3_bytes = vec![
        0x49, 0x44, 0x33, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF, 0xFB, 0x90, 0x00, 0xFE,
    ];
    let wav_bytes = b"RIFF\x24\x00\x00\x00WAVEfmt \x00\x01\x02\xFF".to_vec();
    let upstream = spawn_mock_upstream(vec![
        reply_bytes(
            "200 OK",
            &[("Content-Type", "audio/mpeg")],
            mp3_bytes.clone(),
        ),
        reply_bytes(
            "200 OK",
            &[("Content-Type", "audio/wav")],
            wav_bytes.clone(),
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Speech",
        "openai-audio-speech",
        &upstream.base_url,
        "sk-speech-key",
        vec![channel_model("public-tts", "vendor-tts")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let path = format!("/plugin/{channel_id}/v1/audio/speech");

    let response = send(
        &context,
        debug_request(
            &path,
            &json!({
                "model": "public-tts",
                "input": "hello world",
                "voice": "alloy",
                "response_format": "mp3",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(header_value(&response, "content-type"), Some("audio/mpeg"));
    assert_eq!(response.body, mp3_bytes);
    assert_eq!(response.response_body_bytes, mp3_bytes.len() as u64);
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/audio/speech");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-speech-key"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-tts");
    assert_eq!(upstream_body["input"], "hello world");
    assert_eq!(upstream_body["voice"], "alloy");

    let response = send(
        &context,
        debug_request(
            &path,
            &json!({
                "model": "public-tts",
                "input": "second",
                "voice": "nova",
                "response_format": "wav",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(header_value(&response, "content-type"), Some("audio/wav"));
    assert_eq!(response.body, wav_bytes);

    let calls_before = upstream.request_count();
    for body in [
        json!({"model": "public-tts", "input": "hi"}),
        json!({"model": "public-tts", "input": "", "voice": "alloy"}),
        json!({"model": "public-tts", "input": "hi", "voice": "alloy", "stream_format": "webm"}),
    ] {
        let response = send(&context, debug_request(&path, &body));
        assert_eq!(response.status_code, 400);
        assert_eq!(response_json(&response)["error"], "invalid_request");
    }
    let response = send(
        &context,
        debug_request(
            &path,
            &json!({"model": "public-tts", "input": "hi", "voice": "alloy", "stream_format": "webm"}),
        ),
    );
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message.contains("unsupported stream_format")));
    assert_eq!(upstream.request_count(), calls_before);
}

#[test]
fn audio_speech_stream_format_audio_streams_binary_chunks_to_completion() {
    let mp3_bytes: Vec<u8> = (0..4096)
        .map(|index| match index % 6 {
            0 => 0x00,
            1 => 0xFF,
            2 => 0xFE,
            3 => (index % 251) as u8,
            _ => b'A',
        })
        .collect();
    let upstream = spawn_mock_upstream(vec![reply_bytes(
        "200 OK",
        &[("Content-Type", "audio/mpeg")],
        mp3_bytes.clone(),
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Streaming Speech",
        "openai-audio-speech",
        &upstream.base_url,
        "sk-speech-stream",
        vec![channel_model("public-tts", "vendor-tts")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/audio/speech"),
            &json!({
                "model": "public-tts",
                "input": "stream this",
                "voice": "alloy",
                "stream_format": "audio",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert!(response.is_streaming);
    assert_eq!(header_value(&response, "content-type"), Some("audio/mpeg"));
    assert_eq!(upstream.last_request().json()["stream_format"], "audio");

    let settings = ProxyGatewaySettings {
        store_response_body: true,
        log_max_body_size_kb: 64,
        ..ProxyGatewaySettings::default()
    };
    let (write_result, client_bytes, response) = write_response_over_tcp(response, &settings);
    assert!(write_result.is_ok());
    let (status_line, headers, forwarded) = parse_http_response(&client_bytes);
    assert!(status_line.starts_with("HTTP/1.1 200"));
    assert!(headers.iter().any(|(name, value)| {
        name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked")
    }));
    assert!(headers
        .iter()
        .any(|(name, value)| name == "content-type" && value == "audio/mpeg"));
    assert_eq!(forwarded, mp3_bytes);
    assert_eq!(response.stream_outcome, crate::coding::proxy_gateway::types::GatewayStreamOutcome::Completed);
    assert_ne!(response.stream_outcome, crate::coding::proxy_gateway::types::GatewayStreamOutcome::Incomplete);
    assert_eq!(response.response_body_bytes, mp3_bytes.len() as u64);
    assert!(response.first_token_ms.is_some());
    assert!(response.body.is_empty(), "binary streaming must skip text snapshot");
    assert_eq!(response.token_usage.total_tokens(), None);
}

#[test]
fn audio_speech_stream_format_sse_forwards_event_stream() {
    let sse_body = concat!(
        "event: speech.audio.delta\n",
        "data: {\"type\":\"speech.audio.delta\",\"audio\":\"AAAA\"}\n",
        "\n",
        "event: speech.audio.done\n",
        "data: {\"type\":\"speech.audio.done\",\"usage\":{\"input_tokens\":5,\"output_tokens\":20,\"total_tokens\":25}}\n",
        "\n",
    );
    let upstream = spawn_mock_upstream(vec![reply_with_headers(
        "200 OK",
        &[("Content-Type", "text/event-stream")],
        sse_body,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "SSE Speech",
        "openai-audio-speech",
        &upstream.base_url,
        "sk-speech-sse",
        vec![channel_model("public-tts", "vendor-tts")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/audio/speech"),
            &json!({
                "model": "public-tts",
                "input": "speak",
                "voice": "alloy",
                "stream_format": "sse",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert!(response.is_streaming);
    assert_eq!(
        header_value(&response, "content-type"),
        Some("text/event-stream")
    );
    assert_eq!(upstream.last_request().json()["stream_format"], "sse");

    let (write_result, client_bytes, response) =
        write_response_over_tcp(response, &ProxyGatewaySettings::default());
    assert!(write_result.is_ok());
    let (_, headers, forwarded) = parse_http_response(&client_bytes);
    assert!(headers
        .iter()
        .any(|(name, value)| name == "content-type" && value.contains("text/event-stream")));
    assert_eq!(String::from_utf8(forwarded).unwrap(), sse_body);
    assert_eq!(
        response.stream_outcome,
        crate::coding::proxy_gateway::types::GatewayStreamOutcome::Completed
    );
    assert!(response.stream_terminal_delivered);
}

// ---- Audio transcriptions ---------------------------------------------------

#[test]
fn audio_transcription_multipart_rewrites_model_and_extracts_usage() {
    let audio_bytes = vec![
        b'I', b'D', b'3', 0x00, 0xFF, 0xFE, 0x80, 0x01, 0x02, 0x00, 0x7F,
    ];
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"text":"hello world","usage":{"input_tokens":11,"output_tokens":7,"total_tokens":18}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Transcriptions",
        "openai-audio-transcriptions",
        &upstream.base_url,
        "sk-stt-key",
        vec![channel_model("public-stt", "vendor-stt")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let boundary = "----sttboundary";
    let content_type = format!("multipart/form-data; boundary=\"{boundary}\"");
    let request_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-stt",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"transcribe this",
            },
            TestMultipartPart {
                name: "response_format",
                filename: None,
                content: b"json",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.mp3"),
                content: &audio_bytes,
            },
        ],
    );
    let path = format!("/plugin/{channel_id}/v1/audio/transcriptions");
    let response = send(
        &context,
        multipart_request(&path, &content_type, &request_body),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["text"], "hello world");
    assert_eq!(
        header_value(&response, "content-type"),
        Some("application/json")
    );
    assert_eq!(response.token_usage.input_tokens, Some(11));
    assert_eq!(response.token_usage.output_tokens, Some(7));
    assert_eq!(response.token_usage.total_tokens(), Some(18));

    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/audio/transcriptions");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-stt-key"));
    assert_eq!(captured.header("content-type"), Some(content_type.as_str()));
    let expected_upstream_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-stt",
            },
            TestMultipartPart {
                name: "prompt",
                filename: None,
                content: b"transcribe this",
            },
            TestMultipartPart {
                name: "response_format",
                filename: None,
                content: b"json",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.mp3"),
                content: &audio_bytes,
            },
        ],
    );
    assert_eq!(captured.body, expected_upstream_body);

    // Required fields and malformed multipart are rejected locally.
    let calls_before = upstream.request_count();
    let missing_file = build_multipart(
        boundary,
        "\r\n",
        &[TestMultipartPart {
            name: "model",
            filename: None,
            content: b"public-stt",
        }],
    );
    let response = send(
        &context,
        multipart_request(&path, &content_type, &missing_file),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    let response = send(
        &context,
        multipart_request(&path, "multipart/form-data", &request_body),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert_eq!(upstream.request_count(), calls_before);
}

#[test]
fn audio_transcription_text_plain_and_stream_sse_passthrough() {
    let srt_body = "1\n00:00:00,000 --> 00:00:01,000\nhello\n";
    let sse_body = concat!(
        "event: transcript.text.delta\n",
        "data: {\"type\":\"transcript.text.delta\",\"delta\":\"hel\"}\n",
        "\n",
        "event: transcript.text.delta\n",
        "data: {\"type\":\"transcript.text.delta\",\"delta\":\"lo\"}\n",
        "\n",
        "event: transcript.text.done\n",
        "data: {\"type\":\"transcript.text.done\",\"text\":\"hello\",\"usage\":{\"input_tokens\":4,\"output_tokens\":3,\"total_tokens\":7}}\n",
        "\n",
    );
    let upstream = spawn_mock_upstream(vec![
        reply_with_headers(
            "200 OK",
            &[("Content-Type", "text/plain; charset=utf-8")],
            srt_body,
        ),
        reply_with_headers(
            "200 OK",
            &[("Content-Type", "text/event-stream")],
            sse_body,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "STT Text and SSE",
        "openai-audio-transcriptions",
        &upstream.base_url,
        "sk-stt-text",
        vec![channel_model("public-stt", "vendor-stt")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let boundary = "----stttext";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let path = format!("/plugin/{channel_id}/v1/audio/transcriptions");

    let srt_request = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-stt",
            },
            TestMultipartPart {
                name: "response_format",
                filename: None,
                content: b"srt",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.wav"),
                content: b"RIFF\x00\xFF\xFEaudio",
            },
        ],
    );
    let response = send(
        &context,
        multipart_request(&path, &content_type, &srt_request),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        header_value(&response, "content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(String::from_utf8(response.body.clone()).unwrap(), srt_body);
    assert_eq!(response.token_usage.total_tokens(), None);
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/audio/transcriptions");

    let stream_request = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"public-stt",
            },
            TestMultipartPart {
                name: "stream",
                filename: None,
                content: b"true",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.wav"),
                content: b"RIFF\x00\xFF\xFEaudio",
            },
        ],
    );
    let response = send(
        &context,
        multipart_request(&path, &content_type, &stream_request),
    );
    assert_eq!(response.status_code, 200);
    assert!(response.is_streaming);
    assert_eq!(
        header_value(&response, "content-type"),
        Some("text/event-stream")
    );
    let captured = upstream.last_request();
    assert_eq!(
        super::multipart::extract_multipart_field(
            &content_type,
            &captured.body,
            "stream"
        )
        .as_deref(),
        Some("true")
    );
    let (write_result, client_bytes, response) =
        write_response_over_tcp(response, &ProxyGatewaySettings::default());
    assert!(write_result.is_ok());
    let (_, _, forwarded) = parse_http_response(&client_bytes);
    assert_eq!(String::from_utf8(forwarded).unwrap(), sse_body);
    assert_eq!(
        response.stream_outcome,
        crate::coding::proxy_gateway::types::GatewayStreamOutcome::Completed
    );
    assert!(response.stream_terminal_delivered);
}

#[test]
fn audio_transcription_magpie_root_multipart_splits_provider_and_model() {
    let audio_bytes = vec![0x00, 0xFF, 0xFE, b'A', b'U', b'D', b'I', b'O'];
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"text":"magpie","usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Magpie STT",
        "openai-audio-transcriptions",
        &upstream.base_url,
        "sk-magpie-stt",
        vec![channel_model("public-stt", "vendor-stt")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let composite_model = format!("{channel_id}/public-stt");
    let boundary = "----magpiestt";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let request_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: composite_model.as_bytes(),
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.ogg"),
                content: &audio_bytes,
            },
        ],
    );
    let response = send(
        &context,
        multipart_request("/v1/audio/transcriptions", &content_type, &request_body),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.route_name, "magpie");
    assert_eq!(
        header_value(&response, "X-Magpie-Provider"),
        Some(channel_id.as_str())
    );
    assert_eq!(
        header_value(&response, "X-Magpie-Model"),
        Some(composite_model.as_str())
    );
    assert_eq!(response.token_usage.total_tokens(), Some(3));
    assert_eq!(response_json(&response)["text"], "magpie");

    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/audio/transcriptions");
    assert_eq!(captured.header("content-type"), Some(content_type.as_str()));
    let expected_upstream_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-stt",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.ogg"),
                content: &audio_bytes,
            },
        ],
    );
    assert_eq!(captured.body, expected_upstream_body);

    let calls_before = upstream.request_count();
    let bad_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"missing-slash",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.ogg"),
                content: &audio_bytes,
            },
        ],
    );
    let response = send(
        &context,
        multipart_request("/v1/audio/transcriptions", &content_type, &bad_body),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_model");
    assert_eq!(upstream.request_count(), calls_before);
}

// ---- Audio translations -----------------------------------------------------

#[test]
fn audio_translation_multipart_and_model_router_routing() {
    let audio_bytes = vec![0x00, 0x01, 0xFF, 0xFE, b'R', b'A', b'W'];
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"text":"translated","usage":{"input_tokens":6,"output_tokens":2,"total_tokens":8}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"text":"routed translation","usage":{"input_tokens":6,"output_tokens":3,"total_tokens":9}}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Translations",
        "openai-audio-translations",
        &upstream.base_url,
        "sk-translate-key",
        vec![channel_model("public-tr", "vendor-tr")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "translate-route",
        "audio",
        vec![route_target(
            "target-translate",
            &channel_id,
            "public-tr",
            0,
        )],
    );
    let boundary = "----translate";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let make_body = |model: &str| {
        build_multipart(
            boundary,
            "\r\n",
            &[
                TestMultipartPart {
                    name: "model",
                    filename: None,
                    content: model.as_bytes(),
                },
                TestMultipartPart {
                    name: "file",
                    filename: Some("audio.mp3"),
                    content: &audio_bytes,
                },
            ],
        )
    };

    let direct_body = make_body("public-tr");
    let response = send(
        &context,
        multipart_request(
            &format!("/plugin/{channel_id}/v1/audio/translations"),
            &content_type,
            &direct_body,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["text"], "translated");
    assert_eq!(response.token_usage.total_tokens(), Some(8));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/audio/translations");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-translate-key"));
    assert_eq!(captured.body, make_body("vendor-tr"));

    let route_body = make_body("translate-route");
    let response = send(
        &context,
        multipart_request(
            "/plugin/model-router/v1/audio/translations",
            &content_type,
            &route_body,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response.provider_id.as_deref(), Some(channel_id.as_str()));
    assert_eq!(response.requested_model.as_deref(), Some("translate-route"));
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-tr"));
    assert_eq!(response_json(&response)["text"], "routed translation");
    assert_eq!(response.token_usage.total_tokens(), Some(9));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/audio/translations");
    assert_eq!(captured.body, make_body("vendor-tr"));
}

#[test]
fn audio_translation_model_router_and_direct_route_return_501_without_capable_endpoint() {
    let upstream = spawn_mock_upstream(vec![json_reply("200 OK", r#"{"text":"unused"}"#)]);
    let (_dir, db, context) = setup();
    let chat_only = create_channel(
        &db,
        "Chat Only",
        "openai-chat",
        "https://chat-only.example.com",
        "sk-chat-only",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "translate-chat-route",
        "audio",
        vec![route_target("target-chat", &chat_only, "chat-model", 0)],
    );
    let boundary = "----translateless";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let route_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"translate-chat-route",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.mp3"),
                content: b"\x00\xFFaudio",
            },
        ],
    );
    let response = send(
        &context,
        multipart_request(
            "/plugin/model-router/v1/audio/translations",
            &content_type,
            &route_body,
        ),
    );
    assert_eq!(response.status_code, 501);
    let body = response_json(&response);
    assert_eq!(body["error"], "unsupported_endpoint");
    assert_eq!(response.error_category.as_deref(), Some("unsupported_endpoint"));
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("unsupported_endpoint")
    );
    assert!(!response.provider_attempts[0].success);

    let direct_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"chat-model",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.mp3"),
                content: b"\x00\xFFaudio",
            },
        ],
    );
    let response = send(
        &context,
        multipart_request(
            &format!("/plugin/{chat_only}/v1/audio/translations"),
            &content_type,
            &direct_body,
        ),
    );
    assert_eq!(response.status_code, 501);
    assert_eq!(response_json(&response)["error"], "unsupported_endpoint");
    assert_eq!(upstream.request_count(), 0);
}

// ---- Observability for binary / multipart bodies ----------------------------

#[test]
fn observability_omits_multipart_request_body_and_keeps_usage_attempts_and_api_key() {
    let audio_bytes = b"\x00\xFF\xFE\x01RAW_AUDIO_MARKER\x02\x80".to_vec();
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"text":"logged","usage":{"input_tokens":11,"output_tokens":7,"total_tokens":18}}"#,
    )]);
    let (_dir, db, context) = setup_with(Vec::new(), |settings| {
        settings.request_log_enabled = true;
        settings.metrics_enabled = true;
        settings.store_headers = true;
        settings.store_request_body = true;
        settings.store_response_body = true;
    });
    let channel_id = create_channel(
        &db,
        "Observability STT",
        "openai-audio-transcriptions",
        &upstream.base_url,
        "sk-observability-stt",
        vec![channel_model("public-stt", "vendor-stt")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "obs-stt-route",
        "audio",
        vec![route_target(
            "target-obs-stt",
            &channel_id,
            "public-stt",
            0,
        )],
    );
    enable_api_key_auth(&db, &context);
    let (key_id, secret) = create_scoped_key(
        &db,
        "stt-log-key",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
    );
    refresh_api_keys(&db, &context);

    let boundary = "----obsstt";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let request_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"obs-stt-route",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.mp3"),
                content: &audio_bytes,
            },
        ],
    );
    let expected_upstream_body = build_multipart(
        boundary,
        "\r\n",
        &[
            TestMultipartPart {
                name: "model",
                filename: None,
                content: b"vendor-stt",
            },
            TestMultipartPart {
                name: "file",
                filename: Some("audio.mp3"),
                content: &audio_bytes,
            },
        ],
    );
    let request = with_bearer(
        multipart_request(
            "/plugin/model-router/v1/audio/transcriptions",
            &content_type,
            &request_body,
        ),
        &secret,
    );
    let response = send(&context, request.clone());
    assert_eq!(response.status_code, 200);
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));

    let started_at = chrono::Utc::now();
    let ended_at = chrono::Utc::now();
    super::observability::record_gateway_observability(
        &request,
        &response,
        &context,
        started_at,
        ended_at,
    );
    let logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &crate::coding::proxy_gateway::types::GatewayRequestLogFilters::default(),
        0,
        10,
        true,
    )
    .expect("request logs");
    let item = logs.data.first().expect("request log row");
    let detail = crate::coding::proxy_gateway::request_log::get_request_log_detail(
        context.paths.as_ref().expect("gateway paths"),
        &item.trace_id,
    )
    .expect("read request detail")
    .expect("jsonl request detail");
    assert_eq!(detail.summary.status_code, Some(200));
    assert_eq!(detail.summary.response_body_bytes, response.body.len() as u64);
    assert_eq!(detail.summary.input_tokens, Some(11));
    assert_eq!(detail.summary.output_tokens, Some(7));
    assert_eq!(detail.summary.total_tokens, Some(18));
    assert_eq!(detail.summary.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(detail.provider_attempts.len(), 1);
    assert!(detail.provider_attempts[0].success);

    for (stored, expected_len) in [
        (detail.request_body.as_deref(), request_body.len()),
        (
            detail.upstream_request_body.as_deref(),
            expected_upstream_body.len(),
        ),
    ] {
        let stored = stored.expect("multipart body metadata");
        assert!(stored.contains("multipart body omitted"), "{stored}");
        assert!(stored.contains("multipart/form-data"), "{stored}");
        assert!(stored.contains(&format!("bytes={expected_len}")), "{stored}");
        assert!(!stored.contains("RAW_AUDIO_MARKER"), "{stored}");
        assert!(!stored.contains('\u{FFFD}'), "{stored}");
    }
    let response_body = detail.response_body.as_deref().expect("response body");
    assert!(response_body.contains("logged"));
    assert!(response_body.contains("usage"));
}

#[test]
fn observability_records_binary_audio_response_as_compact_metadata() {
    let mp3_bytes = b"ID3\x04\x00\xFF\xFE\x80MP3_RAW_MARKER\x00\x7F".to_vec();
    let upstream = spawn_mock_upstream(vec![reply_bytes(
        "200 OK",
        &[("Content-Type", "audio/mpeg")],
        mp3_bytes.clone(),
    )]);
    let (_dir, db, context) = setup_with(Vec::new(), |settings| {
        settings.request_log_enabled = true;
        settings.metrics_enabled = true;
        settings.store_headers = true;
        settings.store_request_body = true;
        settings.store_response_body = true;
    });
    let channel_id = create_channel(
        &db,
        "Observability Speech",
        "openai-audio-speech",
        &upstream.base_url,
        "sk-observability-speech",
        vec![channel_model("public-tts", "vendor-tts")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "obs-speech-route",
        "audio",
        vec![route_target(
            "target-obs-speech",
            &channel_id,
            "public-tts",
            0,
        )],
    );
    enable_api_key_auth(&db, &context);
    let (key_id, secret) = create_scoped_key(
        &db,
        "speech-log-key",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
    );
    refresh_api_keys(&db, &context);
    let request = with_bearer(
        debug_request(
            "/plugin/model-router/v1/audio/speech",
            &json!({"model": "obs-speech-route", "input": "logged", "voice": "alloy"}),
        ),
        &secret,
    );
    let response = send(&context, request.clone());
    assert_eq!(response.status_code, 200);
    assert_eq!(response.body, mp3_bytes);
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));

    let started_at = chrono::Utc::now();
    let ended_at = chrono::Utc::now();
    super::observability::record_gateway_observability(
        &request,
        &response,
        &context,
        started_at,
        ended_at,
    );
    let logs = crate::coding::proxy_gateway::usage_stats::request_logs(
        &db,
        &crate::coding::proxy_gateway::types::GatewayRequestLogFilters::default(),
        0,
        10,
        true,
    )
    .expect("request logs");
    let item = logs.data.first().expect("request log row");
    let detail = crate::coding::proxy_gateway::request_log::get_request_log_detail(
        context.paths.as_ref().expect("gateway paths"),
        &item.trace_id,
    )
    .expect("read request detail")
    .expect("jsonl request detail");
    assert_eq!(detail.summary.status_code, Some(200));
    assert_eq!(detail.summary.response_body_bytes, mp3_bytes.len() as u64);
    assert_eq!(detail.summary.api_key_id.as_deref(), Some(key_id.as_str()));
    assert_eq!(detail.provider_attempts.len(), 1);
    assert!(detail.provider_attempts[0].success);
    let response_body = detail.response_body.as_deref().expect("response metadata");
    assert!(response_body.contains("binary body omitted"), "{response_body}");
    assert!(response_body.contains("content_type=audio/mpeg"), "{response_body}");
    assert!(
        response_body.contains(&format!("bytes={}", mp3_bytes.len())),
        "{response_body}"
    );
    assert!(!response_body.contains("MP3_RAW_MARKER"), "{response_body}");
    assert!(!response_body.contains('\u{FFFD}'), "{response_body}");
    // The JSON request body is still stored normally.
    assert!(detail
        .request_body
        .as_deref()
        .is_some_and(|body| body.contains("obs-speech-route")));
    assert!(detail
        .upstream_request_body
        .as_deref()
        .is_some_and(|body| body.contains("vendor-tts")));
}

// ---- Video tasks -----------------------------------------------------------

fn request_with_method(method: &str, path: &str) -> DebugHttpRequest {
    DebugHttpRequest {
        id: 1,
        method: method.to_string(),
        path: path.to_string(),
        headers: vec![
            ("Host".to_string(), "127.0.0.1".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: Vec::new(),
    }
}

fn build_video_multipart(
    boundary: &str,
    parts: &[(&str, Option<(&str, &str)>, &[u8])],
) -> Vec<u8> {
    let mut body = Vec::new();
    for (name, file, content) in parts {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        match file {
            Some((filename, content_type)) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
                )
                .as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
            ),
        }
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

fn video_task_record(
    db: &SqliteDbState,
    task_id: &str,
) -> Option<super::video_tasks::VideoTaskRecord> {
    super::video_tasks::get_video_task(db, task_id).expect("query video task")
}

#[test]
fn openai_video_json_passthrough_create_get_delete_and_method_gate() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"id":"video_json_1","object":"video","status":"queued","model":"vendor-video","created_at":1700000000}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"video_json_1","object":"video","status":"completed","model":"vendor-video","prompt":"hello","video_url":"https://cdn.example/v1.mp4","created_at":1700000000,"completed_at":1700000100,"usage":{"completion_tokens":10,"total_tokens":12}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"video_json_1","object":"video.deleted","deleted":true}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Video",
        "openai-video",
        &upstream.base_url,
        "sk-video",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &json!({
                "model": "public-video",
                "prompt": "hello",
                "seconds": "8",
                "size": "1280x720",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let created = response_json(&response);
    assert_eq!(created["id"], "video_json_1");
    assert_eq!(created["object"], "video");
    assert_eq!(created["status"], "queued");
    let create_request = upstream.last_request();
    assert_eq!(create_request.method, "POST");
    assert_eq!(create_request.target, "/v1/videos");
    assert_eq!(
        create_request.header("authorization"),
        Some("Bearer sk-video")
    );
    let create_body = create_request.json();
    assert_eq!(create_body["model"], "vendor-video");
    assert_eq!(create_body["prompt"], "hello");
    assert_eq!(create_body["seconds"], "8");
    assert_eq!(create_body["size"], "1280x720");

    let record = video_task_record(&db, "video_json_1").expect("task record");
    assert_eq!(record.channel_id, channel_id);
    assert_eq!(record.endpoint_format.protocol(), "openai-video");
    assert_eq!(record.upstream_task_id, "video_json_1");
    assert_eq!(record.requested_model, "public-video");
    assert_eq!(record.upstream_model, "vendor-video");
    assert_eq!(record.api_key_id, None);

    // Non-POST on the create path and non-GET/DELETE on the item path are 405.
    let wrong_method = send(
        &context,
        request_with_method("GET", &format!("/plugin/{channel_id}/v1/videos")),
    );
    assert_eq!(wrong_method.status_code, 405);
    let wrong_item_method = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/videos/video_json_1"),
            &json!({}),
        ),
    );
    assert_eq!(wrong_item_method.status_code, 405);
    let put_item = send(
        &context,
        request_with_method(
            "PUT",
            &format!("/plugin/{channel_id}/v1/videos/video_json_1"),
        ),
    );
    assert_eq!(put_item.status_code, 405);
    assert_eq!(upstream.request_count(), 1);

    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{channel_id}/v1/videos/video_json_1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let fetched = response_json(&response);
    assert_eq!(fetched["status"], "completed");
    assert_eq!(fetched["video_url"], "https://cdn.example/v1.mp4");
    let get_request = upstream.last_request();
    assert_eq!(get_request.method, "GET");
    assert_eq!(get_request.target, "/v1/videos/video_json_1");
    assert!(get_request.body.is_empty());
    assert_eq!(
        get_request.header("authorization"),
        Some("Bearer sk-video")
    );

    let response = send(
        &context,
        request_with_method(
            "DELETE",
            &format!("/plugin/{channel_id}/v1/videos/video_json_1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let deleted = response_json(&response);
    assert_eq!(deleted["id"], "video_json_1");
    assert_eq!(deleted["object"], "video.deleted");
    assert_eq!(deleted["deleted"], true);
    let delete_request = upstream.last_request();
    assert_eq!(delete_request.method, "DELETE");
    assert_eq!(delete_request.target, "/v1/videos/video_json_1");
    assert!(delete_request.body.is_empty());
    assert!(video_task_record(&db, "video_json_1").is_none());
}

#[test]
fn openai_video_multipart_passthrough_rewrites_model_losslessly() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"id":"video_mp_1","object":"video","status":"queued"}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Video Multipart",
        "openai-video",
        &upstream.base_url,
        "sk-video-mp",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let boundary = "video-part-boundary";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let reference_bytes: &[u8] = b"\x89PNG\r\n\x1a\nREFERENCE_BYTES_MARKER";
    let body = build_video_multipart(
        boundary,
        &[
            ("model", None, b"public-video"),
            ("prompt", None, b"a red fox"),
            ("seconds", None, b"5"),
            ("size", None, b"1280x720"),
            ("input_reference", Some(("ref.png", "image/png")), reference_bytes),
        ],
    );
    let response = send(
        &context,
        multipart_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &content_type,
            &body,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "video_mp_1");

    let captured = upstream.last_request();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.target, "/v1/videos");
    assert_eq!(
        captured.header("content-type"),
        Some(content_type.as_str())
    );
    let sent_body = String::from_utf8_lossy(&captured.body);
    assert!(sent_body.contains("name=\"model\"\r\n\r\nvendor-video"), "{sent_body}");
    assert!(sent_body.contains("a red fox"));
    assert!(!sent_body.contains("public-video"));
    assert!(captured
        .body
        .windows(reference_bytes.len())
        .any(|window| window == reference_bytes));
    assert!(captured
        .body
        .windows(boundary.len())
        .any(|window| window == boundary.as_bytes()));

    let record = video_task_record(&db, "video_mp_1").expect("mp task record");
    assert_eq!(record.endpoint_format.protocol(), "openai-video");
    assert_eq!(record.requested_model, "public-video");
    assert_eq!(record.upstream_model, "vendor-video");

    let body_without_prompt = build_video_multipart(
        boundary,
        &[
            ("model", None, b"public-video"),
            ("input_reference", Some(("ref.png", "image/png")), reference_bytes),
        ],
    );
    let missing_prompt = send(
        &context,
        multipart_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &content_type,
            &body_without_prompt,
        ),
    );
    assert_eq!(missing_prompt.status_code, 400);
    assert_eq!(upstream.request_count(), 1);
}

#[test]
fn seedance_video_passthrough_create_get_delete_with_version_dedupe() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"cgt-1"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"cgt-1","model":"vendor-seed","status":"succeeded","content":{"video_url":"https://cdn.example/s.mp4"},"usage":{"completion_tokens":20,"total_tokens":25},"created_at":1700000000,"updated_at":1700000020,"duration":5,"ratio":"16:9","resolution":"720p"}"#,
        ),
        reply_bytes("204 No Content", &[], Vec::new()),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Seedance Video",
        "seedance-video",
        &format!("{}/api/v3", upstream.base_url),
        "sk-seedance",
        vec![channel_model("public-seed", "vendor-seed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks"),
            &json!({
                "model": "public-seed",
                "content": [{"type": "text", "text": "sunrise"}],
                "duration": 5,
                "ratio": "16:9",
                "resolution": "720p",
                "seed": 7,
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response), json!({"id": "cgt-1"}));
    let create_request = upstream.last_request();
    assert_eq!(create_request.method, "POST");
    assert_eq!(
        create_request.target,
        "/api/v3/contents/generations/tasks"
    );
    let create_body = create_request.json();
    assert_eq!(create_body["model"], "vendor-seed");
    assert_eq!(create_body["content"][0]["text"], "sunrise");
    assert_eq!(create_body["duration"], 5);
    assert_eq!(create_body["seed"], 7);

    let wrong_method = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks"),
        ),
    );
    assert_eq!(wrong_method.status_code, 405);

    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks/cgt-1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let fetched = response_json(&response);
    assert_eq!(fetched["status"], "succeeded");
    assert_eq!(fetched["content"]["video_url"], "https://cdn.example/s.mp4");
    assert_eq!(fetched["duration"], 5);
    let get_request = upstream.last_request();
    assert_eq!(get_request.method, "GET");
    assert_eq!(
        get_request.target,
        "/api/v3/contents/generations/tasks/cgt-1"
    );
    assert!(get_request.body.is_empty());

    let response = send(
        &context,
        request_with_method(
            "DELETE",
            &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks/cgt-1"),
        ),
    );
    assert_eq!(response.status_code, 204);
    assert!(response.body.is_empty());
    let delete_request = upstream.last_request();
    assert_eq!(delete_request.method, "DELETE");
    assert_eq!(
        delete_request.target,
        "/api/v3/contents/generations/tasks/cgt-1"
    );
    assert!(video_task_record(&db, "cgt-1").is_none());
}

#[test]
fn openai_video_to_seedance_conversion_create_get_delete() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"seed-task-1"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"seed-task-1","model":"vendor-video","status":"running","created_at":1700000000,"updated_at":1700000010}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"seed-task-1","model":"vendor-video","status":"succeeded","content":{"video_url":"https://cdn.example/seed.mp4"},"usage":{"completion_tokens":30,"total_tokens":40},"created_at":1700000000,"updated_at":1700000100,"duration":6,"ratio":"16:9","resolution":"720p"}"#,
        ),
        reply_bytes("204 No Content", &[], Vec::new()),
    ]);
    let (_dir, _db, context) = setup();
    let channel_id = create_channel(
        &_db,
        "Seedance Upstream",
        "seedance-video",
        &upstream.base_url,
        "sk-seedance-convert",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &json!({
                "model": "public-video",
                "prompt": "a cat surfing",
                "seconds": "6",
                "size": "1280x720",
                "seed": 42,
                "generate_audio": true,
                "camera_fixed": true,
                "watermark": false,
                "draft": false,
                "service_tier": "flex",
                "execution_expires_after": 3600,
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let created = response_json(&response);
    assert_eq!(created["id"], "seed-task-1");
    assert_eq!(created["object"], "video");
    assert_eq!(created["model"], "public-video");
    assert_eq!(created["status"], "queued");
    assert!(created["created_at"].is_i64());

    let captured = upstream.last_request();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.target, "/api/v3/contents/generations/tasks");
    let sent = captured.json();
    assert_eq!(sent["model"], "vendor-video");
    assert_eq!(
        sent["content"],
        json!([{"type": "text", "text": "a cat surfing"}])
    );
    assert_eq!(sent["duration"], 6);
    assert_eq!(sent["ratio"], "16:9");
    assert_eq!(sent["resolution"], "720p");
    assert_eq!(sent["seed"], 42);
    assert_eq!(sent["generate_audio"], true);
    assert_eq!(sent["camera_fixed"], true);
    assert_eq!(sent["watermark"], false);
    assert_eq!(sent["draft"], false);
    assert_eq!(sent["service_tier"], "flex");
    assert_eq!(sent["execution_expires_after"], 3600);
    assert!(sent.get("prompt").is_none());
    assert!(sent.get("size").is_none());
    assert!(sent.get("seconds").is_none());

    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{channel_id}/v1/videos/seed-task-1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let running = response_json(&response);
    assert_eq!(running["id"], "seed-task-1");
    assert_eq!(running["object"], "video");
    assert_eq!(running["status"], "in_progress");
    assert_eq!(running["model"], "vendor-video");
    assert_eq!(running["created_at"], 1700000000);
    assert!(running.get("video_url").is_none());
    assert_eq!(upstream.last_request().method, "GET");
    assert_eq!(
        upstream.last_request().target,
        "/api/v3/contents/generations/tasks/seed-task-1"
    );

    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{channel_id}/v1/videos/seed-task-1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let completed = response_json(&response);
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["video_url"], "https://cdn.example/seed.mp4");
    assert_eq!(completed["completed_at"], 1700000100);
    assert_eq!(completed["seconds"], "6");
    assert_eq!(
        completed["usage"],
        json!({"completion_tokens": 30, "total_tokens": 40})
    );
    assert_eq!(completed["ratio"], "16:9");
    assert_eq!(completed["resolution"], "720p");

    let response = send(
        &context,
        request_with_method(
            "DELETE",
            &format!("/plugin/{channel_id}/v1/videos/seed-task-1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let deleted = response_json(&response);
    assert_eq!(deleted["id"], "seed-task-1");
    assert_eq!(deleted["object"], "video.deleted");
    assert_eq!(deleted["deleted"], true);
    let delete_request = upstream.last_request();
    assert_eq!(delete_request.method, "DELETE");
    assert_eq!(
        delete_request.target,
        "/api/v3/contents/generations/tasks/seed-task-1"
    );
    assert!(video_task_record(&_db, "seed-task-1").is_none());
}

#[test]
fn openai_video_multipart_to_seedance_converts_reference_image_to_data_url() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"id":"seed-mp-1"}"#,
    )]);
    let (_dir, _db, context) = setup();
    let channel_id = create_channel(
        &_db,
        "Seedance Multipart",
        "seedance-video",
        &upstream.base_url,
        "sk-seedance-mp",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let boundary = "seedance-mp-boundary";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\nPNG_IMAGE_MARKER";
    let body = build_video_multipart(
        boundary,
        &[
            ("model", None, b"public-video"),
            ("prompt", None, b"animated dance"),
            ("seconds", None, b"4"),
            ("size", None, b"720x1280"),
            ("input_reference", Some(("ref.png", "image/png")), png_bytes),
        ],
    );
    let response = send(
        &context,
        multipart_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &content_type,
            &body,
        ),
    );
    assert_eq!(response.status_code, 200);
    let created = response_json(&response);
    assert_eq!(created["id"], "seed-mp-1");
    assert_eq!(created["object"], "video");
    assert_eq!(created["model"], "public-video");
    assert_eq!(created["status"], "queued");

    let captured = upstream.last_request();
    assert_eq!(captured.target, "/api/v3/contents/generations/tasks");
    let sent = captured.json();
    assert_eq!(sent["model"], "vendor-video");
    assert_eq!(sent["duration"], 4);
    assert_eq!(sent["ratio"], "9:16");
    assert_eq!(sent["resolution"], "720p");
    let expected_data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png_bytes)
    );
    assert_eq!(
        sent["content"],
        json!([
            {"type": "text", "text": "animated dance"},
            {
                "type": "image_url",
                "image_url": {"url": expected_data_url},
                "role": "first_frame",
            }
        ])
    );
}

#[test]
fn seedance_to_openai_conversion_create_get_delete() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"id":"video-up-1","object":"video","status":"queued"}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"video-up-1","object":"video","status":"completed","model":"vendor-video","video_url":"https://cdn.example/up.mp4","created_at":1700000000,"completed_at":1700000050,"seconds":"8","size":"1920x1080","usage":{"completion_tokens":50,"total_tokens":60}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"video-up-1","object":"video.deleted","deleted":true}"#,
        ),
    ]);
    let (_dir, _db, context) = setup();
    let channel_id = create_channel(
        &_db,
        "OpenAI Upstream",
        "openai-video",
        &upstream.base_url,
        "sk-openai-up",
        vec![channel_model("public-seed", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks"),
            &json!({
                "model": "public-seed",
                "content": [
                    {"type": "text", "text": "part one"},
                    {"type": "text", "text": "part two"},
                    {"type": "image_url", "image_url": {"url": "https://img.example/ref.png"}},
                ],
                "duration": 8,
                "ratio": "16:9",
                "resolution": "1080p",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response), json!({"id": "video-up-1"}));
    let create_request = upstream.last_request();
    assert_eq!(create_request.method, "POST");
    assert_eq!(create_request.target, "/v1/videos");
    let sent = create_request.json();
    assert_eq!(sent["model"], "vendor-video");
    assert_eq!(sent["prompt"], "part one\npart two");
    assert_eq!(sent["seconds"], "8");
    assert_eq!(sent["size"], "1920x1080");
    assert_eq!(sent["input_reference"], "https://img.example/ref.png");

    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!(
                "/plugin/{channel_id}/doubao/v3/contents/generations/tasks/video-up-1"
            ),
        ),
    );
    assert_eq!(response.status_code, 200);
    let fetched = response_json(&response);
    assert_eq!(fetched["id"], "video-up-1");
    assert_eq!(fetched["model"], "vendor-video");
    assert_eq!(fetched["status"], "succeeded");
    assert_eq!(
        fetched["content"],
        json!({"video_url": "https://cdn.example/up.mp4"})
    );
    assert_eq!(fetched["created_at"], 1700000000);
    assert_eq!(fetched["updated_at"], 1700000050);
    assert_eq!(fetched["duration"], 8);
    assert_eq!(fetched["ratio"], "16:9");
    assert_eq!(fetched["resolution"], "1080p");
    assert_eq!(
        fetched["usage"],
        json!({"completion_tokens": 50, "total_tokens": 60})
    );
    let get_request = upstream.last_request();
    assert_eq!(get_request.method, "GET");
    assert_eq!(get_request.target, "/v1/videos/video-up-1");

    let response = send(
        &context,
        request_with_method(
            "DELETE",
            &format!(
                "/plugin/{channel_id}/doubao/v3/contents/generations/tasks/video-up-1"
            ),
        ),
    );
    assert_eq!(response.status_code, 204);
    assert!(response.body.is_empty());
    let delete_request = upstream.last_request();
    assert_eq!(delete_request.method, "DELETE");
    assert_eq!(delete_request.target, "/v1/videos/video-up-1");
    assert!(video_task_record(&_db, "video-up-1").is_none());
}

#[test]
fn openai_video_size_maps_to_seedance_ratio_and_resolution() {
    let upstream = spawn_mock_upstream(vec![json_reply("200 OK", r#"{"id":"size-task"}"#)]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Seedance Sizes",
        "seedance-video",
        &upstream.base_url,
        "sk-seedance-size",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    for (size, expected_ratio, expected_resolution) in [
        ("1280x720", "16:9", "720p"),
        ("720x1280", "9:16", "720p"),
        ("1920x1080", "16:9", "1080p"),
        ("1080x1920", "9:16", "1080p"),
        ("1024x1024", "1:1", "720p"),
        ("720x720", "1:1", "720p"),
        ("1080x1080", "1:1", "1080p"),
        ("640x480", "4:3", "480p"),
        ("480x640", "3:4", "480p"),
    ] {
        let response = send(
            &context,
            debug_request(
                &format!("/plugin/{channel_id}/v1/videos"),
                &json!({"model": "public-video", "prompt": "size test", "size": size}),
            ),
        );
        assert_eq!(response.status_code, 200, "{size}");
        let sent = upstream.last_request().json();
        assert_eq!(sent["ratio"], expected_ratio, "{size}");
        assert_eq!(sent["resolution"], expected_resolution, "{size}");
    }

    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &json!({
                "model": "public-video",
                "prompt": "explicit wins",
                "size": "1280x720",
                "ratio": "9:16",
                "resolution": "1080p",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let sent = upstream.last_request().json();
    assert_eq!(sent["ratio"], "9:16");
    assert_eq!(sent["resolution"], "1080p");

    let requests_before = upstream.request_count();
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/videos"),
            &json!({"model": "public-video", "prompt": "bad size", "size": "999x999"}),
        ),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert_eq!(upstream.request_count(), requests_before);
}

#[test]
fn video_model_router_failover_and_task_ownership_isolation() {
    let upstream_a = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"id":"task-route-1","object":"video","status":"queued","model":"vendor-a","created_at":1700000000}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"task-route-1","object":"video","status":"in_progress","model":"vendor-a","created_at":1700000000}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"task-route-1","object":"video.deleted","deleted":true}"#,
        ),
    ]);
    let upstream_no_video = spawn_mock_upstream(vec![json_reply("200 OK", "{}")]);
    let upstream_other = spawn_mock_upstream(vec![json_reply("200 OK", "{}")]);
    let upstream_c = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"task-owned-c"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"task-owned-c","object":"video","status":"queued"}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_a = create_channel(
        &db,
        "Video A",
        "openai-video",
        &upstream_a.base_url,
        "sk-a",
        vec![channel_model("public-a", "vendor-a")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let channel_no_video = create_channel(
        &db,
        "No Video",
        "openai-embeddings",
        &upstream_no_video.base_url,
        "sk-no-video",
        vec![channel_model("public-b", "vendor-b")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let channel_other = create_channel(
        &db,
        "Video Other",
        "openai-video",
        &upstream_other.base_url,
        "sk-other",
        vec![channel_model("public-o", "vendor-o")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let channel_c = create_channel(
        &db,
        "Video C",
        "openai-video",
        &upstream_c.base_url,
        "sk-c",
        vec![channel_model("public-c", "vendor-c")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "route-video",
        "video",
        vec![
            route_target("target-no-video", &channel_no_video, "public-b", 0),
            route_target("target-a", &channel_a, "public-a", 1),
        ],
    );
    enable_api_key_auth(&db, &context);
    let (key_a_id, secret_a) = create_scoped_key(
        &db,
        "video-key-a",
        ApiKeyAccessScope::Selected,
        &[
            channel_a.as_str(),
            channel_no_video.as_str(),
            channel_other.as_str(),
            channel_c.as_str(),
        ],
    );
    let (_key_b_id, secret_b) = create_scoped_key(
        &db,
        "video-key-b",
        ApiKeyAccessScope::Selected,
        &[channel_a.as_str()],
    );
    let (key_c_id, secret_c) = create_scoped_key(
        &db,
        "video-key-c",
        ApiKeyAccessScope::Selected,
        &[channel_a.as_str(), channel_c.as_str()],
    );
    refresh_api_keys(&db, &context);

    let response = send(
        &context,
        with_bearer(
            debug_request(
                "/plugin/model-router/v1/videos",
                &json!({"model": "route-video", "prompt": "hi"}),
            ),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 200);
    let created = response_json(&response);
    assert_eq!(created["id"], "task-route-1");
    assert_eq!(created["model"], "vendor-a");
    assert_eq!(created["status"], "queued");
    assert_eq!(response.requested_model.as_deref(), Some("route-video"));
    assert_eq!(response.provider_id.as_deref(), Some(channel_a.as_str()));
    assert!(response.failover);
    assert_eq!(upstream_no_video.request_count(), 0);
    assert_eq!(upstream_other.request_count(), 0);
    assert_eq!(upstream_a.request_count(), 1);
    let route_create = upstream_a.last_request();
    assert_eq!(route_create.method, "POST");
    assert_eq!(route_create.target, "/v1/videos");
    assert_eq!(route_create.json()["model"], "vendor-a");

    let record = video_task_record(&db, "task-route-1").expect("routed task record");
    assert_eq!(record.channel_id, channel_a);
    assert_eq!(record.requested_model, "route-video");
    assert_eq!(record.upstream_model, "vendor-a");
    assert_eq!(record.api_key_id.as_deref(), Some(key_a_id.as_str()));

    let response = send(
        &context,
        with_bearer(
            request_with_method("GET", "/plugin/model-router/v1/videos/task-route-1"),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 200);
    let fetched = response_json(&response);
    assert_eq!(fetched["id"], "task-route-1");
    assert_eq!(fetched["status"], "in_progress");
    assert_eq!(upstream_a.request_count(), 2);
    let route_get = upstream_a.last_request();
    assert_eq!(route_get.method, "GET");
    assert_eq!(route_get.target, "/v1/videos/task-route-1");

    // Another API key cannot read or delete key A's task (404, no upstream call).
    for method in ["GET", "DELETE"] {
        let response = send(
            &context,
            with_bearer(
                request_with_method(method, "/plugin/model-router/v1/videos/task-route-1"),
                &secret_b,
            ),
        );
        assert_eq!(response.status_code, 404, "{method}");
        assert_eq!(response_json(&response)["error"], "video_task_not_found");
    }
    assert_eq!(upstream_a.request_count(), 2);

    // Direct channel routing cannot read another channel's task.
    for method in ["GET", "DELETE"] {
        let response = send(
            &context,
            with_bearer(
                request_with_method(
                    method,
                    &format!("/plugin/{channel_other}/v1/videos/task-route-1"),
                ),
                &secret_a,
            ),
        );
        assert_eq!(response.status_code, 404, "{method}");
        assert_eq!(response_json(&response)["error"], "video_task_not_found");
    }
    assert_eq!(upstream_other.request_count(), 0);
    assert_eq!(upstream_a.request_count(), 2);

    // A key that created a task but lost access to its channel gets 403.
    let response = send(
        &context,
        with_bearer(
            debug_request(
                &format!("/plugin/{channel_c}/v1/videos"),
                &json!({"model": "public-c", "prompt": "owned by c"}),
            ),
            &secret_c,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "task-owned-c");
    assert_eq!(upstream_c.request_count(), 1);
    update_api_key(
        &db,
        UpdatePluginApiKeyInput {
            id: key_c_id.clone(),
            channel_scope: Some(ApiKeyAccessScope::Selected),
            allowed_channel_ids: Some(vec![channel_a.clone()]),
            ..Default::default()
        },
    )
    .expect("revoke channel c from key");
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(
            request_with_method("GET", "/plugin/model-router/v1/videos/task-owned-c"),
            &secret_c,
        ),
    );
    assert_eq!(response.status_code, 403);
    assert_eq!(
        response_json(&response)["error"],
        "api_key_channel_forbidden"
    );
    assert_eq!(upstream_c.request_count(), 1);

    let response = send(
        &context,
        with_bearer(
            request_with_method("DELETE", "/plugin/model-router/v1/videos/task-route-1"),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["deleted"], true);
    assert_eq!(upstream_a.request_count(), 3);
    let route_delete = upstream_a.last_request();
    assert_eq!(route_delete.method, "DELETE");
    assert_eq!(route_delete.target, "/v1/videos/task-route-1");
    assert!(video_task_record(&db, "task-route-1").is_none());
}

#[test]
fn video_task_url_uses_custom_path_placeholder_append_and_default() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"custom-task-id"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"custom-task-id","object":"video","status":"queued"}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"custom-task-id","object":"video.deleted","deleted":true}"#,
        ),
        json_reply("200 OK", r#"{"id":"custom-task-2"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"custom-task-2","object":"video","status":"queued"}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"custom-task-2","object":"video.deleted","deleted":true}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let placeholder_channel = create_channel(
        &db,
        "Placeholder Path",
        "openai-chat",
        "https://ignored.example.com",
        "sk-placeholder",
        vec![channel_model("public-video", "vendor-video")],
        vec![endpoint_override(
            "openai-video",
            &format!("{}/alt", upstream.base_url),
            "/custom/jobs/{id}",
        )],
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{placeholder_channel}/v1/videos"),
            &json!({"model": "public-video", "prompt": "placeholder"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "custom-task-id");

    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{placeholder_channel}/v1/videos/custom-task-id?trace=1"),
        ),
    );
    assert_eq!(response.status_code, 200);
    let captured = upstream.last_request();
    assert_eq!(captured.method, "GET");
    assert_eq!(captured.target, "/alt/custom/jobs/custom-task-id?trace=1");
    assert!(captured.body.is_empty());
    assert_eq!(
        captured.header("authorization"),
        Some("Bearer sk-placeholder")
    );

    let response = send(
        &context,
        request_with_method(
            "DELETE",
            &format!("/plugin/{placeholder_channel}/v1/videos/custom-task-id"),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        upstream.last_request().target,
        "/alt/custom/jobs/custom-task-id"
    );
    assert!(video_task_record(&db, "custom-task-id").is_none());

    let append_channel = create_channel(
        &db,
        "Append Path",
        "openai-chat",
        "https://ignored.example.com",
        "sk-append",
        vec![channel_model("public-video", "vendor-video")],
        vec![endpoint_override(
            "openai-video",
            &upstream.base_url,
            "/custom/videos",
        )],
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{append_channel}/v1/videos"),
            &json!({"model": "public-video", "prompt": "append"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "custom-task-2");
    let response = send(
        &context,
        request_with_method(
            "GET",
            &format!("/plugin/{append_channel}/v1/videos/custom-task-2"),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        upstream.last_request().target,
        "/custom/videos/custom-task-2"
    );
    let response = send(
        &context,
        request_with_method(
            "DELETE",
            &format!("/plugin/{append_channel}/v1/videos/custom-task-2"),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        upstream.last_request().target,
        "/custom/videos/custom-task-2"
    );
}

#[test]
fn magpie_root_video_supports_json_and_multipart() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"magpie-video-1"}"#),
        json_reply("200 OK", r#"{"id":"magpie-video-2"}"#),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Magpie Video",
        "openai-video",
        &upstream.base_url,
        "sk-magpie-video",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    let response = send(
        &context,
        debug_request(
            "/v1/videos",
            &json!({
                "model": format!("{channel_id}/public-video"),
                "prompt": "via magpie",
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "magpie-video-1");
    let first = upstream.last_request();
    assert_eq!(first.method, "POST");
    assert_eq!(first.target, "/v1/videos");
    let sent = first.json();
    assert_eq!(sent["model"], "vendor-video");
    assert_eq!(sent["prompt"], "via magpie");
    let record = video_task_record(&db, "magpie-video-1").expect("magpie task record");
    assert_eq!(record.channel_id, channel_id);
    assert_eq!(record.requested_model, "public-video");

    let boundary = "magpie-video-boundary";
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let composite_model = format!("{channel_id}/public-video");
    let body = build_video_multipart(
        boundary,
        &[
            ("model", None, composite_model.as_bytes()),
            ("prompt", None, b"magpie multipart"),
            ("seconds", None, b"4"),
        ],
    );
    let response = send(
        &context,
        multipart_request("/v1/videos", &content_type, &body),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "magpie-video-2");
    let second = upstream.last_request();
    assert_eq!(second.method, "POST");
    assert_eq!(second.target, "/v1/videos");
    let sent_body = String::from_utf8_lossy(&second.body);
    assert!(
        sent_body.contains("name=\"model\"\r\n\r\nvendor-video"),
        "{sent_body}"
    );
    assert!(sent_body.contains("magpie multipart"));
    assert!(!sent_body.contains("public-video"));
}

#[test]
fn video_tasks_prune_records_older_than_seven_days_on_put() {
    let (_dir, db, _context) = setup();
    let old_record = super::video_tasks::VideoTaskRecord {
        task_id: "old-task".to_string(),
        channel_id: "channel-1".to_string(),
        endpoint_format: ChannelEndpointFormat::OpenAiVideo,
        upstream_task_id: "old-task".to_string(),
        requested_model: "public".to_string(),
        upstream_model: "vendor".to_string(),
        api_key_id: None,
        account_key: None,
        created_at: (chrono::Utc::now() - chrono::Duration::days(8)).to_rfc3339(),
    };
    super::video_tasks::put_video_task(&db, &old_record).expect("put old task");
    assert!(video_task_record(&db, "old-task").is_none());

    let fresh_record = super::video_tasks::VideoTaskRecord {
        task_id: "fresh-task".to_string(),
        api_key_id: Some("key-1".to_string()),
        created_at: chrono::Utc::now().to_rfc3339(),
        ..old_record
    };
    super::video_tasks::put_video_task(&db, &fresh_record).expect("put fresh task");
    let stored = video_task_record(&db, "fresh-task").expect("fresh task kept");
    assert_eq!(stored, fresh_record);
    assert!(super::video_tasks::delete_video_task(&db, "fresh-task").expect("delete task"));
    assert!(video_task_record(&db, "fresh-task").is_none());
}

#[test]
fn seedance_default_path_dedupe_matches_base_url_shape() {
    let default_path = "/api/v3/contents/generations/tasks".to_string();
    for (base, expected) in [
        (
            "https://ark.example.com",
            "https://ark.example.com/api/v3/contents/generations/tasks",
        ),
        (
            "https://ark.example.com/api/v3",
            "https://ark.example.com/api/v3/contents/generations/tasks",
        ),
        (
            "https://ark.example.com/v3",
            "https://ark.example.com/v3/contents/generations/tasks",
        ),
        (
            "https://ark.example.com/prefix/api/v3",
            "https://ark.example.com/prefix/api/v3/contents/generations/tasks",
        ),
        (
            "https://ark.example.com/prefix/v3",
            "https://ark.example.com/prefix/v3/contents/generations/tasks",
        ),
    ] {
        assert_eq!(
            super::non_chat::apply_base_version_dedupe(base, default_path.clone()),
            expected,
            "{base}"
        );
    }
    // Existing `/v1/...` default paths keep their original dedupe behavior.
    assert_eq!(
        super::non_chat::apply_base_version_dedupe(
            "https://api.example.com/v3",
            "/v1/embeddings".to_string()
        ),
        "https://api.example.com/v3/embeddings"
    );
}

#[test]
fn seedance_default_path_and_custom_path_regressions() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"task-bare"}"#),
        json_reply("200 OK", r#"{"id":"task-bare","status":"succeeded"}"#),
        reply_bytes("204 No Content", &[], Vec::new()),
        json_reply("200 OK", r#"{"id":"task-api"}"#),
        json_reply("200 OK", r#"{"id":"task-api","status":"succeeded"}"#),
        reply_bytes("204 No Content", &[], Vec::new()),
        json_reply("200 OK", r#"{"id":"task-v3"}"#),
        json_reply("200 OK", r#"{"id":"task-v3","status":"succeeded"}"#),
        reply_bytes("204 No Content", &[], Vec::new()),
        json_reply("200 OK", r#"{"id":"task-custom"}"#),
        json_reply("200 OK", r#"{"id":"task-custom","status":"succeeded"}"#),
        reply_bytes("204 No Content", &[], Vec::new()),
    ]);
    let (_dir, db, context) = setup();
    let bare_channel = create_channel(
        &db,
        "Seedance Bare",
        "seedance-video",
        &upstream.base_url,
        "sk-bare",
        vec![channel_model("public-bare", "vendor-seed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let api_channel = create_channel(
        &db,
        "Seedance API V3",
        "seedance-video",
        &format!("{}/api/v3", upstream.base_url),
        "sk-api",
        vec![channel_model("public-api", "vendor-seed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let v3_channel = create_channel(
        &db,
        "Seedance V3",
        "seedance-video",
        &format!("{}/v3", upstream.base_url),
        "sk-v3",
        vec![channel_model("public-v3", "vendor-seed")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let custom_channel = create_channel(
        &db,
        "Seedance Custom Path",
        "openai-chat",
        "https://ignored.example.com",
        "sk-custom",
        vec![channel_model("public-custom", "vendor-seed")],
        vec![endpoint_override(
            "seedance-video",
            &format!("{}/custom-base", upstream.base_url),
            "/custom/tasks",
        )],
        Vec::new(),
        Vec::new(),
    );

    let exercise = |channel_id: &str,
                    model: &str,
                    task_id: &str,
                    create_target: &str,
                    task_target: &str| {
        let response = send(
            &context,
            debug_request(
                &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks"),
                &json!({
                    "model": model,
                    "content": [{"type": "text", "text": "regression"}],
                }),
            ),
        );
        assert_eq!(response.status_code, 200, "{create_target}");
        assert_eq!(response_json(&response)["id"], task_id);
        let create_request = upstream.last_request();
        assert_eq!(create_request.method, "POST");
        assert_eq!(create_request.target, create_target);

        let response = send(
            &context,
            request_with_method(
                "GET",
                &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks/{task_id}"),
            ),
        );
        assert_eq!(response.status_code, 200, "{task_target}");
        assert_eq!(response_json(&response)["id"], task_id);
        let get_request = upstream.last_request();
        assert_eq!(get_request.method, "GET");
        assert_eq!(get_request.target, task_target);

        let response = send(
            &context,
            request_with_method(
                "DELETE",
                &format!("/plugin/{channel_id}/doubao/v3/contents/generations/tasks/{task_id}"),
            ),
        );
        assert_eq!(response.status_code, 204, "{task_target}");
        let delete_request = upstream.last_request();
        assert_eq!(delete_request.method, "DELETE");
        assert_eq!(delete_request.target, task_target);
    };

    exercise(
        &bare_channel,
        "public-bare",
        "task-bare",
        "/api/v3/contents/generations/tasks",
        "/api/v3/contents/generations/tasks/task-bare",
    );
    exercise(
        &api_channel,
        "public-api",
        "task-api",
        "/api/v3/contents/generations/tasks",
        "/api/v3/contents/generations/tasks/task-api",
    );
    exercise(
        &v3_channel,
        "public-v3",
        "task-v3",
        "/v3/contents/generations/tasks",
        "/v3/contents/generations/tasks/task-v3",
    );
    exercise(
        &custom_channel,
        "public-custom",
        "task-custom",
        "/custom-base/custom/tasks",
        "/custom-base/custom/tasks/task-custom",
    );
}

#[test]
fn direct_video_error_body_with_id_does_not_record_task() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "400 Bad Request",
            r#"{"id":"err_123","error":{"message":"bad prompt","type":"invalid_request_error"}}"#,
        ),
        json_reply(
            "500 Internal Server Error",
            r#"{"id":"err_456","error":{"message":"upstream exploded"}}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "OpenAI Video Errors",
        "openai-video",
        &upstream.base_url,
        "sk-video-errors",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );

    for (expected_status, error_id, requests_before) in
        [(400_u16, "err_123", 0_usize), (500_u16, "err_456", 1_usize)]
    {
        let response = send(
            &context,
            debug_request(
                &format!("/plugin/{channel_id}/v1/videos"),
                &json!({"model": "public-video", "prompt": "hello"}),
            ),
        );
        assert_eq!(response.status_code, expected_status);
        assert_eq!(response_json(&response)["id"], error_id);
        assert_eq!(upstream.request_count(), requests_before + 1);
        assert!(
            video_task_record(&db, error_id).is_none(),
            "{error_id} must not be recorded"
        );

        let fetched = send(
            &context,
            request_with_method(
                "GET",
                &format!("/plugin/{channel_id}/v1/videos/{error_id}"),
            ),
        );
        assert_eq!(fetched.status_code, 404);
        assert_eq!(response_json(&fetched)["error"], "video_task_not_found");
        assert_eq!(upstream.request_count(), requests_before + 1);
    }
}

#[test]
fn magpie_root_video_task_get_delete_lifecycle_and_ownership() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"magpie-life-1"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"magpie-life-1","object":"video","status":"in_progress","created_at":1700000000}"#,
        ),
        json_reply("200 OK", r#"{"id":"magpie-life-2"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"magpie-life-1","object":"video.deleted","deleted":true}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Magpie Lifecycle Video",
        "openai-video",
        &upstream.base_url,
        "sk-magpie-life",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let other_channel_id = create_channel(
        &db,
        "Other Video",
        "openai-video",
        "https://other.example.com",
        "sk-other-video",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    enable_api_key_auth(&db, &context);
    let (key_a_id, secret_a) = create_scoped_key(
        &db,
        "magpie-video-key-a",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
    );
    let (_key_b_id, secret_b) = create_scoped_key(
        &db,
        "magpie-video-key-b",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
    );
    let (key_c_id, secret_c) = create_scoped_key(
        &db,
        "magpie-video-key-c",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
    );
    refresh_api_keys(&db, &context);

    let response = send(
        &context,
        with_bearer(
            debug_request(
                "/v1/videos",
                &json!({
                    "model": format!("{channel_id}/public-video"),
                    "prompt": "root lifecycle",
                }),
            ),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "magpie-life-1");
    assert_eq!(upstream.request_count(), 1);
    let create_request = upstream.last_request();
    assert_eq!(create_request.method, "POST");
    assert_eq!(create_request.target, "/v1/videos");
    let record = video_task_record(&db, "magpie-life-1").expect("magpie task record");
    assert_eq!(record.channel_id, channel_id);
    assert_eq!(record.api_key_id.as_deref(), Some(key_a_id.as_str()));

    let response = send(
        &context,
        with_bearer(
            request_with_method("GET", "/v1/videos/magpie-life-1"),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 200);
    // GET task polling is exempt from quota/rate-limit admission: it keeps
    // name/outcome attribution but must not stamp `api_key_id`, otherwise
    // polling would be counted into the persisted per-key request quota.
    assert_eq!(
        response.api_key_id, None,
        "Magpie root GET must not attribute api_key_id to the key"
    );
    assert_eq!(
        response.api_key_name.as_deref(),
        Some("magpie-video-key-a"),
        "Magpie root GET must keep the key name for observability"
    );
    assert_eq!(response.auth_outcome.as_deref(), Some("api_key"));
    assert_eq!(response_json(&response)["status"], "in_progress");
    assert_eq!(response.route_name, "magpie");
    assert_eq!(
        header_value(&response, "x-magpie-provider"),
        Some(channel_id.as_str())
    );
    let expected_composite_model = format!("{channel_id}/public-video");
    assert_eq!(
        header_value(&response, "x-magpie-model"),
        Some(expected_composite_model.as_str())
    );
    let get_request = upstream.last_request();
    assert_eq!(get_request.method, "GET");
    assert_eq!(get_request.target, "/v1/videos/magpie-life-1");
    assert!(get_request.body.is_empty());

    // Another API key cannot read or delete key A's task.
    for method in ["GET", "DELETE"] {
        let response = send(
            &context,
            with_bearer(
                request_with_method(method, "/v1/videos/magpie-life-1"),
                &secret_b,
            ),
        );
        assert_eq!(response.status_code, 404, "{method}");
        assert_eq!(response_json(&response)["error"], "video_task_not_found");
        assert!(
            header_value(&response, "x-magpie-model").is_none(),
            "error responses must not leak task route headers"
        );
    }
    assert_eq!(upstream.request_count(), 2);

    // Only GET and DELETE are allowed on a root video task item.
    for method in ["POST", "PUT"] {
        let request = if method == "POST" {
            debug_request("/v1/videos/magpie-life-1", &json!({}))
        } else {
            request_with_method(method, "/v1/videos/magpie-life-1")
        };
        let response = send(&context, with_bearer(request, &secret_a));
        assert_eq!(response.status_code, 405, "{method}");
    }
    assert_eq!(upstream.request_count(), 2);

    let response = send(
        &context,
        with_bearer(
            request_with_method("GET", "/v1/videos/missing-task"),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 404);
    assert_eq!(response_json(&response)["error"], "video_task_not_found");

    let response = send(
        &context,
        with_bearer(
            debug_request(
                "/v1/videos",
                &json!({
                    "model": format!("{channel_id}/public-video"),
                    "prompt": "key c task",
                }),
            ),
            &secret_c,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(response_json(&response)["id"], "magpie-life-2");
    assert_eq!(upstream.request_count(), 3);
    update_api_key(
        &db,
        UpdatePluginApiKeyInput {
            id: key_c_id,
            channel_scope: Some(ApiKeyAccessScope::Selected),
            allowed_channel_ids: Some(vec![other_channel_id]),
            ..Default::default()
        },
    )
    .expect("revoke channel from key c");
    refresh_api_keys(&db, &context);
    let response = send(
        &context,
        with_bearer(
            request_with_method("GET", "/v1/videos/magpie-life-2"),
            &secret_c,
        ),
    );
    assert_eq!(response.status_code, 403);
    assert_eq!(
        response_json(&response)["error"],
        "api_key_channel_forbidden"
    );
    assert_eq!(
        response.api_key_id, None,
        "a channel-forbidden rejection must not be attributed to the key"
    );
    assert_eq!(upstream.request_count(), 3);

    let response = send(
        &context,
        with_bearer(
            request_with_method("DELETE", "/v1/videos/magpie-life-1"),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response.api_key_id.as_deref(),
        Some(key_a_id.as_str()),
        "Magpie root DELETE must attribute the authenticated key"
    );
    let deleted = response_json(&response);
    assert_eq!(deleted["id"], "magpie-life-1");
    assert_eq!(deleted["object"], "video.deleted");
    assert_eq!(deleted["deleted"], true);
    let delete_request = upstream.last_request();
    assert_eq!(delete_request.method, "DELETE");
    assert_eq!(delete_request.target, "/v1/videos/magpie-life-1");
    assert!(video_task_record(&db, "magpie-life-1").is_none());

    let response = send(
        &context,
        with_bearer(
            request_with_method("GET", "/v1/videos/magpie-life-1"),
            &secret_a,
        ),
    );
    assert_eq!(response.status_code, 404);
    assert_eq!(upstream.request_count(), 4);
}

#[test]
fn magpie_root_video_get_polling_is_exempt_from_request_quota_and_baseline() {
    let upstream = spawn_mock_upstream(vec![
        json_reply("200 OK", r#"{"id":"magpie-poll-1"}"#),
        json_reply(
            "200 OK",
            r#"{"id":"magpie-poll-1","object":"video","status":"in_progress","created_at":1700000000}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"id":"magpie-poll-1","object":"video","status":"completed","created_at":1700000000}"#,
        ),
    ]);
    let (_dir, db, context) = setup_with(Vec::new(), |settings| {
        settings.request_log_enabled = true;
    });
    let channel_id = create_channel(
        &db,
        "Magpie Polling Video",
        "openai-video",
        &upstream.base_url,
        "sk-magpie-poll",
        vec![channel_model("public-video", "vendor-video")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    enable_api_key_auth(&db, &context);
    let (record, secret) = create_api_key(
        &db,
        CreatePluginApiKeyInput {
            name: "magpie-video-polling-key".to_string(),
            channel_scope: Some(ApiKeyAccessScope::Selected),
            allowed_channel_ids: Some(vec![channel_id.clone()]),
            max_total_requests: Some(1),
            ..CreatePluginApiKeyInput::default()
        },
    )
    .expect("create plugin API key");
    refresh_api_keys(&db, &context);

    let create_request = with_bearer(
        debug_request(
            "/v1/videos",
            &json!({
                "model": format!("{channel_id}/public-video"),
                "prompt": "root polling",
            }),
        ),
        &secret,
    );
    let create_response = send(&context, create_request.clone());
    assert_eq!(
        create_response.status_code, 200,
        "{:?}",
        create_response.body
    );
    assert_eq!(
        create_response.api_key_id.as_deref(),
        Some(record.id.as_str()),
        "video creation is quota-admitted and attributed"
    );
    let now = chrono::Utc::now();
    super::observability::record_gateway_observability(
        &create_request,
        &create_response,
        &context,
        now,
        now,
    );
    assert_eq!(
        context
            .plugin_manager
            .as_ref()
            .expect("plugin manager")
            .api_keys()
            .cached_quota_request_count(&record.id),
        Some(1)
    );

    // Poll the task twice: GET is exempt, so it must not stamp api_key_id nor
    // add to the persisted request quota baseline.
    for _ in 0..2 {
        let get_request = with_bearer(
            request_with_method("GET", "/v1/videos/magpie-poll-1"),
            &secret,
        );
        let get_response = send(&context, get_request.clone());
        assert_eq!(get_response.status_code, 200, "{:?}", get_response.body);
        assert_eq!(
            get_response.api_key_id, None,
            "exempt GET polling must not attribute api_key_id"
        );
        assert_eq!(
            get_response.api_key_name.as_deref(),
            Some("magpie-video-polling-key")
        );
        assert_eq!(get_response.auth_outcome.as_deref(), Some("api_key"));
        super::observability::record_gateway_observability(
            &get_request,
            &get_response,
            &context,
            now,
            now,
        );
    }
    let summary = crate::plugins::api_keys::usage::api_key_usage_summary(&db, &record.id)
        .expect("api key usage summary");
    assert_eq!(
        summary.request_count, 1,
        "only the video creation counts toward the persisted request quota baseline"
    );
    assert_eq!(
        context
            .plugin_manager
            .as_ref()
            .expect("plugin manager")
            .api_keys()
            .cached_quota_request_count(&record.id),
        Some(1)
    );
}

// ---- Decisions <-> System One bridging and plugin boundaries ----------------

#[test]
fn decisions_bridges_to_typesafe_systemone_channel_and_rejects_unmappable_fields() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"success":true,"result":{"model":"vendor-sys","answers":{"safe":{"type":"noul","noul":0.8},"kind":{"type":"choice","choice":false,"confidence":0.5,"probabilities":{"yes":0.25,"false":0.75}},"rank":{"type":"score","score":1.0,"confidence":0.5,"probabilities":{"low":0.25,"high":0.75}}},"usage":{"input_tokens":10,"output_tokens":5}}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"success":false,"error":{"message":"upstream exploded"}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"model":"vendor-sys","answers":"not-an-object"}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "SystemOne Only",
        "typesafe-systemone",
        &upstream.base_url,
        "sk-sys-bridge",
        vec![channel_model("public-dec", "vendor-sys")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let path = format!("/plugin/{channel_id}/v1/decisions");
    let request_body = json!({
        "model": "public-dec",
        "input": "is this safe?",
        "questions": [
            {"type": "predicate", "name": "safe", "instructions": "is it safe"},
            {"type": "choice", "name": "kind", "instructions": "pick one",
             "choices": [{"value": "yes", "description": "it is"}, {"value": false}]},
            {"type": "score", "name": "rank", "instructions": "how sure",
             "levels": [{"label": "low"}, {"label": "high"}]},
        ],
    });

    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["model"], "vendor-sys");
    assert_eq!(body["usage"]["input_tokens"], 10);
    assert_eq!(body["usage"]["output_tokens"], 5);
    assert_eq!(body["usage"]["total_tokens"], 15);
    let answers = body["answers"].as_array().expect("answers array");
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[0]["type"], "predicate");
    assert_eq!(answers[0]["name"], "safe");
    assert_eq!(answers[0]["probability"], 0.8);
    assert_eq!(answers[1]["type"], "choice");
    assert_eq!(answers[1]["name"], "kind");
    assert_eq!(answers[1]["choice"], false);
    assert_eq!(answers[1]["confidence"], 0.5);
    assert_eq!(
        answers[1]["probabilities"],
        json!([
            {"value": "yes", "probability": 0.25},
            {"value": false, "probability": 0.75}
        ])
    );
    assert_eq!(answers[2]["type"], "score");
    assert_eq!(answers[2]["name"], "rank");
    assert_eq!(answers[2]["score"], 1.0);
    assert_eq!(response.token_usage.input_tokens, Some(10));
    assert_eq!(response.token_usage.output_tokens, Some(5));
    assert_eq!(response.token_usage.total_tokens(), Some(15));
    let captured = upstream.last_request();
    assert_eq!(captured.method, "POST");
    assert_eq!(captured.target, "/v1/systemone");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-sys-bridge"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-sys");
    assert_eq!(upstream_body["state"], "is this safe?");
    assert_eq!(upstream_body["questions"]["safe"]["type"], "noul");
    assert_eq!(
        upstream_body["questions"]["safe"]["instructions"],
        "is it safe"
    );
    assert_eq!(upstream_body["questions"]["kind"]["type"], "choice");
    assert_eq!(
        upstream_body["questions"]["kind"]["criteria"],
        json!({"yes": "it is", "false": null})
    );
    assert_eq!(upstream_body["questions"]["rank"]["type"], "score");
    assert_eq!(
        upstream_body["questions"]["rank"]["criteria"],
        json!(["low", "high"])
    );
    assert!(upstream_body.get("input").is_none());

    // Unmappable Decisions fields fail locally and never reach the upstream.
    let calls_before = upstream.request_count();
    let mut unmappable = request_body.clone();
    unmappable["temperature"] = json!(0.2);
    let response = send(&context, debug_request(&path, &unmappable));
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message
            .contains("\"temperature\" has no counterpart in System One")));
    assert_eq!(upstream.request_count(), calls_before);

    // A System One error envelope and an unreadable System One answer both map
    // to `decisions_upstream_error`.
    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response.error_category.as_deref(),
        Some("decisions_upstream_error")
    );
    assert_eq!(response_json(&response)["message"], "upstream exploded");

    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response.error_category.as_deref(),
        Some("decisions_upstream_error")
    );
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message.contains("is not a System One answer")));
}

#[test]
fn decisions_endpoint_passes_through_system_one_shaped_body() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-sys","answers":{"q":{"type":"noul","noul":0.9}}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "SystemOne Only",
        "typesafe-systemone",
        &upstream.base_url,
        "sk-sys",
        vec![channel_model("public-dec", "vendor-sys")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let response = send(
        &context,
        debug_request(
            &format!("/plugin/{channel_id}/v1/decisions"),
            &json!({
                "model": "public-dec",
                "state": "hello",
                "questions": {"q": {"type": "noul", "instructions": "ok?"}}
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["answers"]["q"]["noul"], 0.9);
    assert!(body.get("success").is_none());
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/systemone");
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-sys");
    assert_eq!(upstream_body["state"], "hello");
    assert_eq!(upstream_body["questions"]["q"]["type"], "noul");
}

#[test]
fn systemone_bridges_to_openai_decisions_channel_and_rejects_unmappable_fields() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"model":"vendor-dec","answers":[{"type":"predicate","name":"p","probability":0.9},{"type":"choice","name":"c","choice":false,"confidence":0.75,"probabilities":[{"value":"yes","probability":0.25},{"value":false,"probability":0.75}]},{"type":"score","name":"s","score":0.5,"confidence":0.6,"probabilities":[{"label":"low","probability":0.4},{"label":"high","probability":0.6}]},{"type":"refusal"}],"usage":{"input_tokens":7,"output_tokens":3}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"model":"vendor-dec","answers":"not-an-array"}"#,
        ),
    ]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Decisions Only",
        "openai-decisions",
        &upstream.base_url,
        "sk-dec",
        vec![channel_model("public-sys", "vendor-dec")],
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let path = format!("/plugin/{channel_id}/v1/systemone");
    let request_body = json!({
        "model": "public-sys",
        "state": "is this safe?",
        "questions": {
            "p": {"type": "noul", "instructions": "p?"},
            "c": {"type": "choice", "instructions": "c?", "criteria": {"yes": "yes", "false": null}},
            "s": {"type": "score", "instructions": "s?", "criteria": ["low", "high"]},
            "r": {"type": "noul", "instructions": "r?"}
        }
    });
    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["model"], "vendor-dec");
    assert_eq!(
        body["usage"],
        json!({"input_tokens": 7, "output_tokens": 3})
    );
    assert_eq!(
        body["answers"]["p"],
        json!({"type": "noul", "noul": 0.9})
    );
    assert_eq!(body["answers"]["c"]["type"], "choice");
    assert_eq!(body["answers"]["c"]["choice"], "false");
    assert_eq!(body["answers"]["c"]["confidence"], 0.75);
    assert_eq!(body["answers"]["s"]["type"], "score");
    assert_eq!(body["answers"]["s"]["score"], 0.5);
    assert_eq!(body["answers"]["r"], json!({"type": "refusal"}));
    assert_eq!(response.token_usage.input_tokens, Some(7));
    assert_eq!(response.token_usage.output_tokens, Some(3));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/decisions");
    assert_eq!(captured.header("authorization"), Some("Bearer sk-dec"));
    let upstream_body = captured.json();
    assert_eq!(upstream_body["model"], "vendor-dec");
    assert_eq!(upstream_body["input"], "is this safe?");
    let questions = upstream_body["questions"].as_array().expect("questions");
    assert_eq!(questions.len(), 4);
    assert_eq!(
        questions[0],
        json!({"name": "p", "instructions": "p?", "type": "predicate"})
    );
    assert_eq!(questions[1]["type"], "choice");
    assert_eq!(
        questions[1]["choices"],
        json!([
            {"value": "yes", "description": "yes"},
            {"value": "false"}
        ])
    );
    assert_eq!(questions[2]["type"], "score");
    assert_eq!(
        questions[2]["levels"],
        json!([{"label": "low"}, {"label": "high"}])
    );
    assert_eq!(questions[3]["name"], "r");

    // Unmappable System One fields fail locally.
    let calls_before = upstream.request_count();
    let mut unmappable = request_body.clone();
    unmappable["temperature"] = json!(0.5);
    let response = send(&context, debug_request(&path, &unmappable));
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message
            .contains("\"temperature\" has no counterpart in OpenAI's Decisions API")));
    assert_eq!(upstream.request_count(), calls_before);

    // A malformed Decisions answer maps to `systemone_upstream_error`.
    let response = send(&context, debug_request(&path, &request_body));
    assert_eq!(response.status_code, 502);
    assert_eq!(
        response.error_category.as_deref(),
        Some("systemone_upstream_error")
    );
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message.contains("is not a Decisions answer")));
}

#[test]
fn model_router_fails_over_across_decisions_and_systemone_protocols() {
    let failing_decisions_upstream = spawn_mock_upstream(vec![json_reply(
        "500 Internal Server Error",
        r#"{"error":"decisions boom"}"#,
    )]);
    let systemone_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-sys","answers":{"safe":{"type":"noul","noul":0.8}},"usage":{"input_tokens":4,"output_tokens":2}}"#,
    )]);
    let failing_systemone_upstream = spawn_mock_upstream(vec![json_reply(
        "500 Internal Server Error",
        r#"{"error":"systemone boom"}"#,
    )]);
    let decisions_upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"model":"vendor-dec","answers":[{"type":"predicate","name":"ok","probability":0.7}],"usage":{"input_tokens":3,"output_tokens":1}}"#,
    )]);
    let (_dir, db, context) = setup();
    let failing_decisions = create_channel(
        &db,
        "Decisions Fails",
        "openai-decisions",
        &failing_decisions_upstream.base_url,
        "sk-fail",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let systemone = create_channel(
        &db,
        "SystemOne",
        "typesafe-systemone",
        &systemone_upstream.base_url,
        "sk-sys",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let failing_systemone = create_channel(
        &db,
        "SystemOne Fails",
        "typesafe-systemone",
        &failing_systemone_upstream.base_url,
        "sk-sys-fail",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let decisions = create_channel(
        &db,
        "Decisions",
        "openai-decisions",
        &decisions_upstream.base_url,
        "sk-dec",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "decisions-route",
        "decisions",
        vec![
            route_target("t-fail", &failing_decisions, "decisions-fail", 0),
            route_target("t-sys", &systemone, "vendor-sys", 1),
        ],
    );
    install_route(
        &db,
        "systemone-route",
        "systemone",
        vec![
            route_target("t-sys-fail", &failing_systemone, "systemone-fail", 0),
            route_target("t-dec", &decisions, "vendor-dec", 1),
        ],
    );

    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/decisions",
            &json!({
                "model": "decisions-route",
                "input": "safe?",
                "questions": [
                    {"type": "predicate", "name": "safe", "instructions": "safe?"}
                ]
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["answers"][0]["type"], "predicate");
    assert_eq!(body["answers"][0]["probability"], 0.8);
    assert_eq!(response.provider_id.as_deref(), Some(systemone.as_str()));
    assert!(response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert!(!response.provider_attempts[0].success);
    assert_eq!(response.provider_attempts[0].status_code, Some(500));
    assert!(response.provider_attempts[1].success);
    let captured = systemone_upstream.last_request();
    assert_eq!(captured.target, "/v1/systemone");
    assert_eq!(captured.json()["state"], "safe?");

    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/systemone",
            &json!({
                "model": "systemone-route",
                "state": "safe?",
                "questions": {
                    "ok": {"type": "noul", "instructions": "ok?"}
                }
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["answers"]["ok"], json!({"type": "noul", "noul": 0.7}));
    assert_eq!(response.provider_id.as_deref(), Some(decisions.as_str()));
    assert!(response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert!(!response.provider_attempts[0].success);
    assert!(response.provider_attempts[1].success);
    let captured = decisions_upstream.last_request();
    assert_eq!(captured.target, "/v1/decisions");
    assert_eq!(captured.json()["input"], "safe?");
}

#[test]
fn chat_only_custom_channel_returns_501_for_decisions_and_systemone() {
    let (_dir, db, context) = setup();
    let chat_only = create_channel(
        &db,
        "Chat Only",
        "openai-chat",
        "https://chat-only.example.com",
        "sk-chat",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let decisions = send(
        &context,
        debug_request(
            &format!("/plugin/{chat_only}/v1/decisions"),
            &json!({
                "model": "m",
                "input": "x",
                "questions": [
                    {"type": "predicate", "name": "p", "instructions": "p?"}
                ]
            }),
        ),
    );
    assert_eq!(decisions.status_code, 501);
    assert_eq!(response_json(&decisions)["error"], "unsupported_endpoint");
    assert_eq!(
        decisions.error_category.as_deref(),
        Some("unsupported_endpoint")
    );
    let systemone = send(
        &context,
        debug_request(
            &format!("/plugin/{chat_only}/v1/systemone"),
            &json!({
                "model": "m",
                "state": "x",
                "questions": {"p": {"type": "noul", "instructions": "p?"}}
            }),
        ),
    );
    assert_eq!(systemone.status_code, 501);
    assert_eq!(response_json(&systemone)["error"], "unsupported_endpoint");
    assert_eq!(
        systemone.error_category.as_deref(),
        Some("unsupported_endpoint")
    );
}

#[test]
fn plugin_non_chat_direct_route_enforces_decide_and_capability_boundaries() {
    let mut row = plugin_row("decider-plugin", &["decision-model", "chat-model"]);
    row.decide = false;
    row.models[0].decides = true;
    row.models[1].outputs_said = true;
    row.models[1].outputs = vec!["text".to_string()];
    let (_dir, _db, context) = setup_with(vec![row], |_| {});

    let response = send(
        &context,
        debug_request(
            "/plugin/decider-plugin/v1/decisions",
            &json!({
                "model": "decision-model",
                "input": "x",
                "questions": [
                    {"type": "predicate", "name": "p", "instructions": "p?"}
                ]
            }),
        ),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message.contains("decides: true")
            && message.contains("decide: true")));
    assert_eq!(response.provider_id.as_deref(), Some("decider-plugin"));

    let response = send(
        &context,
        debug_request(
            "/plugin/decider-plugin/v1/embeddings",
            &json!({"model": "chat-model", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 501);
    assert_eq!(response_json(&response)["error"], "unsupported_endpoint");
    assert_eq!(
        response.error_category.as_deref(),
        Some("unsupported_endpoint")
    );
    assert_eq!(response.provider_id.as_deref(), Some("decider-plugin"));

    let response = send(
        &context,
        debug_request(
            "/plugin/ghost-plugin/v1/embeddings",
            &json!({"model": "any-model", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 404);
    assert_eq!(
        response_json(&response)["error"],
        "plugin_provider_not_found"
    );
}

#[test]
fn model_router_skips_uncapable_plugin_and_handles_decide_unsaid_failover() {
    let upstream = spawn_mock_upstream(vec![
        json_reply(
            "200 OK",
            r#"{"object":"list","data":[{"object":"embedding","embedding":[0.5],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":2,"total_tokens":2}}"#,
        ),
        json_reply(
            "200 OK",
            r#"{"success":true,"result":{"model":"vendor-sys","answers":{"safe":{"type":"noul","noul":0.8}},"usage":{"input_tokens":6,"output_tokens":2}}}"#,
        ),
    ]);
    let mut row = plugin_row("explicit-plugin", &["chat-only-model", "decision-model"]);
    row.decide = false;
    row.models[0].outputs_said = true;
    row.models[0].outputs = vec!["text".to_string()];
    row.models[1].decides = true;
    let (_dir, db, context) = setup_with(vec![row], |_| {});
    let embeddings = create_channel(
        &db,
        "Embeddings",
        "openai-embeddings",
        &upstream.base_url,
        "sk-embed",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let systemone = create_channel(
        &db,
        "SystemOne",
        "typesafe-systemone",
        &upstream.base_url,
        "sk-sys",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "embed-plugin-route",
        "embedding",
        vec![
            route_target("t-plugin-embed", "explicit-plugin", "chat-only-model", 0),
            route_target("t-custom-embed", &embeddings, "vendor-embed", 1),
        ],
    );
    install_route(
        &db,
        "decisions-plugin-only",
        "decisions",
        vec![route_target(
            "t-plugin-decide",
            "explicit-plugin",
            "decision-model",
            0,
        )],
    );
    install_route(
        &db,
        "decisions-plugin-failover",
        "decisions",
        vec![
            route_target("t-plugin-decide-2", "explicit-plugin", "decision-model", 0),
            route_target("t-custom-sys", &systemone, "vendor-sys", 1),
        ],
    );

    // Embedding route: the plugin lacks the capability, the custom channel succeeds.
    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/embeddings",
            &json!({"model": "embed-plugin-route", "input": "hello"}),
        ),
    );
    assert_eq!(response.status_code, 200);
    assert_eq!(
        response_json(&response)["data"][0]["embedding"],
        json!([0.5])
    );
    assert!(response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(
        response.provider_attempts[0].provider_id.as_deref(),
        Some("explicit-plugin")
    );
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("unsupported_endpoint")
    );
    assert!(response.provider_attempts[1].success);
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");

    // A Decisions route with only the mislabeled plugin returns its DecideUnsaid 400.
    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/decisions",
            &json!({
                "model": "decisions-plugin-only",
                "input": "safe?",
                "questions": [
                    {"type": "predicate", "name": "safe", "instructions": "safe?"}
                ]
            }),
        ),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response_json(&response)["error"], "invalid_request");
    assert!(response_json(&response)["message"]
        .as_str()
        .is_some_and(|message| message.contains("decides: true")));
    assert_eq!(response.provider_attempts.len(), 1);
    assert_eq!(
        response.provider_attempts[0].provider_id.as_deref(),
        Some("explicit-plugin")
    );
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("invalid_request")
    );

    // With a capable typesafe-systemone target after the plugin, the route
    // continues and succeeds through the bridged System One request.
    let response = send(
        &context,
        debug_request(
            "/plugin/model-router/v1/decisions",
            &json!({
                "model": "decisions-plugin-failover",
                "input": "safe?",
                "questions": [
                    {"type": "predicate", "name": "safe", "instructions": "safe?"}
                ]
            }),
        ),
    );
    assert_eq!(response.status_code, 200);
    let body = response_json(&response);
    assert_eq!(body["answers"][0]["type"], "predicate");
    assert_eq!(body["answers"][0]["probability"], 0.8);
    assert!(response.failover);
    assert_eq!(response.provider_attempts.len(), 2);
    assert_eq!(
        response.provider_attempts[0].error_category.as_deref(),
        Some("invalid_request")
    );
    assert!(response.provider_attempts[1].success);
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/systemone");
}

#[test]
fn plugin_url_and_reference_helpers_follow_the_plugin_contract() {
    use super::non_chat::{
        build_plugin_non_chat_url, build_plugin_request_headers, build_plugin_video_task_url,
        is_plugin_placeholder_url, plugin_provider_reference,
    };
    use crate::plugins::gateway_bridge::PluginAccountStrategy;

    let url = build_plugin_non_chat_url(
        "https://plugin.example/v1",
        ChannelEndpointFormat::OpenAiEmbeddings,
        GatewayRequestType::Embedding,
        "text-embedding-3",
        false,
        None,
    )
    .expect("v1 base");
    assert_eq!(url.as_str(), "https://plugin.example/v1/embeddings");

    let url = build_plugin_non_chat_url(
        "https://plugin.example/v2",
        ChannelEndpointFormat::OpenAiEmbeddings,
        GatewayRequestType::Embedding,
        "text-embedding-3",
        false,
        Some("request=1"),
    )
    .expect("v2 base");
    assert_eq!(url.as_str(), "https://plugin.example/v2/embeddings?request=1");

    let url = build_plugin_non_chat_url(
        "https://plugin.invalid",
        ChannelEndpointFormat::OpenAiEmbeddings,
        GatewayRequestType::Embedding,
        "m",
        false,
        None,
    )
    .expect("placeholder base");
    assert_eq!(url.as_str(), "https://plugin.invalid/embeddings");
    assert!(is_plugin_placeholder_url(&url));

    let url = build_plugin_non_chat_url(
        "https://plugin.example/v1?base=1",
        ChannelEndpointFormat::OpenAiEmbeddings,
        GatewayRequestType::Embedding,
        "m",
        false,
        Some("request=1"),
    )
    .expect("query merge");
    assert_eq!(
        url.as_str(),
        "https://plugin.example/v1/embeddings?base=1&request=1"
    );
    assert!(!is_plugin_placeholder_url(&url));

    let url = build_plugin_non_chat_url(
        "agy://local/v1",
        ChannelEndpointFormat::OpenAiAudioSpeech,
        GatewayRequestType::AudioSpeech,
        "tts-1",
        false,
        None,
    )
    .expect("virtual scheme");
    assert_eq!(url.as_str(), "agy://local/v1/audio/speech");
    assert!(!is_plugin_placeholder_url(&url));

    let video =
        build_plugin_video_task_url("https://plugin.example/v1", "task-1", Some("key=2"))
            .expect("video task");
    assert_eq!(
        video.as_str(),
        "https://plugin.example/v1/videos/task-1?key=2"
    );
    let video = build_plugin_video_task_url("https://plugin.example/v2", "task-1", None)
        .expect("video task v2");
    assert_eq!(video.as_str(), "https://plugin.example/v2/videos/task-1");

    let pinned = plugin_provider_reference("plugin-demo", "provider-a", Some("account-b"));
    assert_eq!(pinned.plugin_spec, "plugin-demo");
    assert_eq!(pinned.provider_id, "provider-a");
    assert_eq!(pinned.account_key.as_deref(), Some("account-b"));
    assert_eq!(pinned.account_strategy, PluginAccountStrategy::Single);
    let auto = plugin_provider_reference("plugin-demo", "provider-a", Some("  "));
    assert_eq!(auto.account_key, None);
    assert_eq!(auto.account_strategy, PluginAccountStrategy::AutoRotate);

    let mut request = debug_request(
        "/plugin/provider-a/v1/images/edits",
        &json!({"model": "m"}),
    );
    request
        .headers
        .push(("Authorization".to_string(), "Bearer sk-client".to_string()));
    request
        .headers
        .push(("x-api-key".to_string(), "sk-other".to_string()));
    request
        .headers
        .push(("X-Magpie-Session".to_string(), "session-1".to_string()));
    request.headers.push((
        "X-Magpie-Caller-Agent".to_string(),
        "upstream-gateway".to_string(),
    ));
    request
        .headers
        .push(("X-Unrelated".to_string(), "drop-me".to_string()));
    let headers = build_plugin_request_headers(
        &request,
        "multipart/form-data; boundary=abc123",
        "application/json",
    );
    assert_eq!(
        headers
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("multipart/form-data; boundary=abc123")
    );
    assert_eq!(
        headers.get("accept").and_then(|value| value.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        headers
            .get("x-magpie-session")
            .and_then(|value| value.to_str().ok()),
        Some("session-1")
    );
    assert_eq!(
        headers
            .get("x-magpie-caller-agent")
            .and_then(|value| value.to_str().ok()),
        Some("upstream-gateway")
    );
    assert!(headers.get("authorization").is_none());
    assert!(headers.get("x-api-key").is_none());
    assert!(headers.get("x-unrelated").is_none());
}

#[test]
fn plugin_provider_overlays_apply_to_non_chat_headers_and_json_body() {
    use super::non_chat::{
        apply_plugin_body_overrides, apply_plugin_request_header_overrides,
        build_plugin_request_headers, load_plugin_provider_request_overlays,
    };

    let (_dir, db, _context) = setup();
    crate::plugins::store::set_provider_overrides(
        &db,
        "demo",
        vec![
            header_override("set", "X-Channel-Test", "on"),
            header_override("set", "Content-Type", "application/vnd.custom+json"),
            CustomHeaderOverride {
                op: "rename".to_string(),
                from: "x-magpie-session".to_string(),
                to: "x-mapped-session".to_string(),
                ..CustomHeaderOverride::default()
            },
        ],
        vec![body_override("set", "metadata.tier", json!("gold"))],
    )
    .unwrap();

    let mut request = debug_request(
        "/plugin/demo/v1/embeddings",
        &json!({"model": "model-a", "input": "hi"}),
    );
    request
        .headers
        .push(("X-Magpie-Session".to_string(), "session-1".to_string()));
    let overlays = load_plugin_provider_request_overlays(&db, "demo");
    let mut headers =
        build_plugin_request_headers(&request, "application/json", "application/json");
    apply_plugin_request_header_overrides(&mut headers, &overlays.header_overrides);
    assert_eq!(
        headers
            .get("x-channel-test")
            .and_then(|value| value.to_str().ok()),
        Some("on")
    );
    assert_eq!(
        headers
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("application/vnd.custom+json")
    );
    assert_eq!(
        headers
            .get("x-mapped-session")
            .and_then(|value| value.to_str().ok()),
        Some("session-1")
    );
    assert!(headers.get("x-magpie-session").is_none());

    let mut body = json!({"model": "model-a", "input": "hi"});
    apply_plugin_body_overrides(&mut body, &overlays.body_overrides);
    assert_eq!(body["metadata"]["tier"], json!("gold"));

    // Unknown providers yield empty overlays and leave headers/body untouched.
    let empty = load_plugin_provider_request_overlays(&db, "missing");
    assert!(empty.header_overrides.is_empty());
    assert!(empty.body_overrides.is_empty());
    let mut untouched = json!({"model": "model-a"});
    apply_plugin_body_overrides(&mut untouched, &empty.body_overrides);
    assert_eq!(untouched, json!({"model": "model-a"}));
}

#[test]
fn plugin_video_task_record_binds_the_serving_account() {
    let (_dir, db, _context) = setup();
    let request = debug_request(
        "/plugin/demo-plugin/v1/videos",
        &json!({"model": "public-video", "prompt": "a cat"}),
    );
    let inbound = super::non_chat::parse_inbound_request(
        &request,
        GatewayRequestType::Video,
        ChannelEndpointFormat::OpenAiVideo,
        "",
    )
    .expect("parse video inbound");
    let mut response = super::http_io::json_response(
        200,
        "OK",
        json!({"id": "task-123", "status": "queued"}),
        "test",
        None,
        "ok",
    );
    response.plugin_account = Some("account-b".to_string());
    super::non_chat::record_video_task_from_response(
        &db,
        "demo-plugin",
        ChannelEndpointFormat::OpenAiVideo,
        &inbound,
        "vendor-video",
        Some("api-key-1"),
        &response,
    );
    let task = super::video_tasks::get_video_task(&db, "task-123")
        .expect("read task")
        .expect("task recorded");
    assert_eq!(task.channel_id, "demo-plugin");
    assert_eq!(task.endpoint_format, ChannelEndpointFormat::OpenAiVideo);
    assert_eq!(task.upstream_task_id, "task-123");
    assert_eq!(task.requested_model, "public-video");
    assert_eq!(task.upstream_model, "vendor-video");
    assert_eq!(task.api_key_id.as_deref(), Some("api-key-1"));
    assert_eq!(task.account_key.as_deref(), Some("account-b"));
}


#[test]
fn root_compat_serves_embeddings_through_the_model_router_with_api_key_attribution() {
    let upstream = spawn_mock_upstream(vec![json_reply(
        "200 OK",
        r#"{"object":"list","data":[{"object":"embedding","embedding":[0.1],"index":0}],"model":"vendor-embed","usage":{"prompt_tokens":3,"total_tokens":3}}"#,
    )]);
    let (_dir, db, context) = setup();
    let channel_id = create_channel(
        &db,
        "Embeddings Channel",
        "openai-embeddings",
        &upstream.base_url,
        "sk-embed-root",
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    install_route(
        &db,
        "embed-route",
        "embedding",
        vec![route_target("target-embed", &channel_id, "vendor-embed", 0)],
    );
    let (key_id, secret) = create_scoped_key(
        &db,
        "embed key",
        ApiKeyAccessScope::Selected,
        &[channel_id.as_str()],
    );
    enable_api_key_auth(&db, &context);
    crate::plugins::store::set_model_router_settings_with_root_compat(
        &db,
        "adaptive",
        "disabled",
        1800,
        Some(true),
    )
    .unwrap();
    context
        .plugin_manager
        .as_ref()
        .expect("plugin manager")
        .model_router()
        .set_root_compat_enabled(true);

    let unauthorized = send(
        &context,
        debug_request(
            "/v1/embeddings",
            &json!({"model": "embed-route", "input": "hello"}),
        ),
    );
    assert_eq!(unauthorized.status_code, 401);

    let request = with_bearer(
        debug_request(
            "/v1/embeddings",
            &json!({"model": "embed-route", "input": "hello"}),
        ),
        &secret,
    );
    let response = send(&context, request);
    assert_eq!(
        response.status_code,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    let body = response_json(&response);
    assert_eq!(body["data"][0]["embedding"], json!([0.1]));
    assert_eq!(response.route_name, "plugin");
    assert_eq!(response.provider_id.as_deref(), Some(channel_id.as_str()));
    assert_eq!(response.requested_model.as_deref(), Some("embed-route"));
    assert_eq!(response.upstream_model_id.as_deref(), Some("vendor-embed"));
    assert_eq!(response.api_key_id.as_deref(), Some(key_id.as_str()));
    let captured = upstream.last_request();
    assert_eq!(captured.target, "/v1/embeddings");
    assert_eq!(captured.json()["model"], "vendor-embed");
}