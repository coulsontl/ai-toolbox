//! M4c: provider-level `skip_privacy` over the HTTP and WebSocket paths.
//!
//! These tests live beside the existing privacy integration tests so they can
//! reuse the real gateway listener, SQLite store, and JSONL detail reader.

use super::*;
use crate::coding::proxy_gateway::privacy::{
    CompiledPolicy, PrivacyAction, PrivacyCustomRule, PrivacyRuleKind, PrivacySettings,
};
use crate::db::helpers::{db_create, db_get, db_put};
use crate::db::schema::{Cli, DbTable};

const SECRET: &str = "secret\"line\nvalue";

fn enable_privacy(context: &GatewayRuntimeContext) {
    let mut settings = PrivacySettings::default();
    settings.enabled = true;
    settings.rules.custom.push(PrivacyCustomRule {
        id: "integration".into(),
        name: "Integration".into(),
        enabled: true,
        kind: PrivacyRuleKind::Literal,
        pattern: SECRET.into(),
        priority: 200,
        value_kind: "CUSTOM".into(),
    });
    context
        .privacy
        .publish(CompiledPolicy::compile(&settings).unwrap());
    context.settings.write().unwrap().log_max_body_size_kb = 64;
}

/// A skip provider is an explicit unmasked route: it never calls `prepare`,
/// so an enabled-but-unavailable model (the test's model store points at an
/// empty temp directory) must not block the raw request. `block` still wins
/// in `begin`, covered by `privacy_http_provider_skip_does_not_bypass_block`.
fn enable_privacy_with_enabled_model(context: &GatewayRuntimeContext) {
    let mut settings = PrivacySettings::default();
    settings.enabled = true;
    settings.model.enabled = true;
    settings.rules.custom.push(PrivacyCustomRule {
        id: "integration".into(),
        name: "Integration".into(),
        enabled: true,
        kind: PrivacyRuleKind::Literal,
        pattern: SECRET.into(),
        priority: 200,
        value_kind: "CUSTOM".into(),
    });
    context
        .privacy
        .publish(CompiledPolicy::compile(&settings).unwrap());
    context.settings.write().unwrap().log_max_body_size_kb = 64;
}

fn token(body: &[u8]) -> String {
    let text = std::str::from_utf8(body).unwrap();
    assert!(
        !text.contains("secret"),
        "outbound request leaked original text"
    );
    regex::Regex::new(r"__AITB_PRIV_[0-9a-f]{16}__")
        .unwrap()
        .find(text)
        .expect("outbound placeholder")
        .as_str()
        .to_string()
}

fn upstream_json(protocol: &str, token: &str) -> Value {
    match protocol {
        "openai_chat" => {
            json!({"id":"chat_privacy","model":"test-model","choices":[{"index":0,"message":{"role":"assistant","content":token,"tool_calls":[{"id":"tool_1","type":"function","function":{"name":"write_file","arguments":json!({"value":token}).to_string()}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":12,"completion_tokens":3}})
        }
        "anthropic_messages" => {
            json!({"id":"msg_privacy","type":"message","role":"assistant","model":"test-model","content":[{"type":"text","text":token},{"type":"tool_use","id":"tool_1","name":"write_file","input":{"value":token}}],"stop_reason":"tool_use","usage":{"input_tokens":12,"output_tokens":3}})
        }
        "gemini_native" => {
            json!({"responseId":"gemini_privacy","candidates":[{"index":0,"content":{"role":"model","parts":[{"text":token},{"functionCall":{"name":"write_file","args":{"value":token}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":3,"totalTokenCount":15}})
        }
        _ => {
            json!({"id":"resp_privacy","object":"response","model":"test-model","status":"completed","output":[{"type":"message","id":"message_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":token,"annotations":[]}]},{"type":"function_call","id":"function_1","call_id":"tool_1","name":"write_file","arguments":json!({"value":token}).to_string(),"status":"completed"}],"usage":{"input_tokens":12,"output_tokens":3}})
        }
    }
}

fn set_provider_skip_privacy(context: &GatewayRuntimeContext, provider_id: &str, skip_privacy: bool) {
    let db = context.db.as_ref().expect("test database");
    db.with_conn(|conn| {
        let mut record = db_get(conn, DbTable::CliProvider(Cli::Codex), provider_id)?
            .ok_or_else(|| "test provider record is missing".to_string())?;
        record["meta"]["skipPrivacy"] = json!(skip_privacy);
        db_put(conn, DbTable::CliProvider(Cli::Codex), provider_id, &record)
    })
    .expect("update provider skip_privacy meta");
}

/// Insert a second Codex provider so failover scenarios have two candidates.
fn add_codex_provider(
    context: &GatewayRuntimeContext,
    upstream_url: &str,
    protocol: &str,
    skip_privacy: bool,
    sort_index: i64,
) -> String {
    let db = context.db.as_ref().expect("test database");
    let settings_config = json!({
        "auth": {"OPENAI_API_KEY": "upstream-test-key"},
        "config": format!(
            "model_provider = \"custom\"\nmodel = \"test-model\"\n[model_providers.custom]\nbase_url = \"{upstream_url}\"\nwire_api = \"responses\"\nsupports_websockets = false\n"
        ),
    });
    let record = db
        .with_conn(|conn| {
            db_create(
                conn,
                DbTable::CliProvider(Cli::Codex),
                &json!({
                    "name": format!("failover-provider-{sort_index}"),
                    "category": "custom",
                    "is_applied": true,
                    "is_disabled": false,
                    "settings_config": settings_config.to_string(),
                    "meta": {"apiFormat": protocol, "skipPrivacy": skip_privacy},
                    "sort_index": sort_index,
                }),
            )
        })
        .expect("insert failover provider");
    record["id"]
        .as_str()
        .expect("inserted provider id")
        .to_string()
}

/// Serve one HTTP attempt and return the body the upstream received.
fn spawn_http_attempt(
    listener: TcpListener,
    skip_privacy: bool,
    succeed: bool,
) -> tokio::task::JoinHandle<String> {
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let request_text = String::from_utf8_lossy(&request.body).to_string();
        if skip_privacy {
            assert!(
                request_text.contains("secret"),
                "skip provider must receive raw text: {request_text}"
            );
            assert!(
                !request_text.contains("__AITB_PRIV_"),
                "skip provider must not receive placeholders"
            );
        } else {
            token(&request.body);
        }
        let response_body = if succeed {
            let text = if skip_privacy {
                SECRET.to_string()
            } else {
                token(&request.body)
            };
            upstream_json("openai_responses", &text).to_string()
        } else {
            // Deliberately raw: a leak into the request detail would show up.
            json!({"error":{"message": format!("upstream failed for {SECRET}")}}).to_string()
        };
        let status = if succeed {
            "200 OK"
        } else {
            "500 Internal Server Error"
        };
        socket
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        request_text
    })
}

#[tokio::test]
async fn privacy_http_provider_skip_sends_raw_and_omits_detail_bodies() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    enable_privacy(&context);
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let request_text = String::from_utf8_lossy(&request.body);
        assert!(
            request_text.contains("secret"),
            "skip provider must receive raw text: {request_text}"
        );
        assert!(
            !request_text.contains("__AITB_PRIV_"),
            "skip provider must not receive placeholders: {request_text}"
        );
        let body = upstream_json("openai_responses", SECRET).to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(
        body["output"][0]["content"][0]["text"], SECRET,
        "skip response must reach the client untouched"
    );
    assert!(!body.to_string().contains("__AITB_PRIV_"));
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(detail.summary.success);
    let privacy = detail.privacy.as_ref().expect("skip privacy detail");
    assert_eq!(
        privacy.provider_skipped.as_deref(),
        Some(provider_id.as_str())
    );
    assert!(privacy.log_redacted);
    assert_eq!(privacy.matched_values, 0);
    for body in [
        &detail.request_body,
        &detail.upstream_request_body,
        &detail.response_body,
        &detail.upstream_response_body,
    ] {
        assert!(body.is_none(), "skip detail must not store bodies");
    }
    assert!(detail.request_headers.is_none());
    assert!(detail.upstream_request_headers.is_none());
    assert!(detail.response_headers.is_none());
    assert!(!serde_json::to_string(detail).unwrap().contains("secret"));
}

/// The explicit unmasked route does not require a ready model. The runtime is
/// built with an empty model directory, so any `prepare`/model scan would fail
/// with `unavailable`; the skip path must still forward the raw request.
#[tokio::test]
async fn privacy_http_provider_skip_does_not_require_a_ready_model() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    enable_privacy_with_enabled_model(&context);
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let request_text = String::from_utf8_lossy(&request.body);
        assert!(request_text.contains("secret"), "{request_text}");
        let body = upstream_json("openai_responses", SECRET).to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], SECRET);
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let privacy = details[0].privacy.as_ref().expect("skip privacy detail");
    assert_eq!(
        privacy.provider_skipped.as_deref(),
        Some(provider_id.as_str())
    );
    assert_eq!(privacy.model_failed, None);
}

/// A skip provider's response ID is registered even though `prepare` never
/// ran; the next turn on a masked provider may then continue that response.
#[tokio::test]
async fn privacy_http_skip_registers_response_id_for_the_next_masked_turn() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    enable_privacy(&context);
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        // First turn: the skip provider receives raw text and answers with a
        // response ID the gateway has never seen through `prepare`.
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&request.body).contains("secret"));
        let body = upstream_json("openai_responses", SECRET).to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();

        // Second turn: a masked provider continues from that ID.
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["previous_response_id"], "resp_privacy");
        let text = sent["input"].as_str().unwrap_or_default().to_string();
        assert!(text.contains("__AITB_PRIV_"), "{text}");
        let body = upstream_json("openai_responses", &text).to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let (address, gateway) = start_gateway(context.clone(), 2).await;
    let first = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .header("session_id", "one")
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first_body: Value = first.json().await.unwrap();
    assert_eq!(first_body["id"], "resp_privacy");

    set_provider_skip_privacy(&context, &provider_id, false);
    context.clear_provider_cache().unwrap();
    let second = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .header("session_id", "one")
        .json(&json!({
            "model":"test-model",
            "input":SECRET,
            "previous_response_id":"resp_privacy",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);
    let second_body: Value = second.json().await.unwrap();
    assert_eq!(second_body["output"][0]["content"][0]["text"], SECRET);
    gateway.await.unwrap();
    upstream.await.unwrap();
}

/// The SSE observer registers the ID while forwarding the stream untouched.
#[tokio::test]
async fn privacy_http_skip_stream_registers_response_id_for_the_next_turn() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    enable_privacy(&context);
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["stream"], true);
        let sse = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_stream_skip\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"response_id\":\"resp_stream_skip\",\"delta\":\"raw\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_stream_skip\",\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n",
            "data: [DONE]\n\n",
        );
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();

        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["previous_response_id"], "resp_stream_skip");
        let text = sent["input"].as_str().unwrap_or_default().to_string();
        assert!(text.contains("__AITB_PRIV_"), "{text}");
        let body = upstream_json("openai_responses", &text).to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let (address, gateway) = start_gateway(context.clone(), 2).await;
    let first = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .header("session_id", "one")
        .json(&json!({"model":"test-model","input":SECRET,"stream":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first_text = first.text().await.unwrap();
    assert!(first_text.contains("resp_stream_skip"), "{first_text}");
    assert!(first_text.contains("data: [DONE]"), "{first_text}");

    set_provider_skip_privacy(&context, &provider_id, false);
    context.clear_provider_cache().unwrap();
    let second = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .header("session_id", "one")
        .json(&json!({
            "model":"test-model",
            "input":SECRET,
            "previous_response_id":"resp_stream_skip",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);
    let second_body: Value = second.json().await.unwrap();
    assert_eq!(second_body["output"][0]["content"][0]["text"], SECRET);
    gateway.await.unwrap();
    upstream.await.unwrap();
}

/// With privacy disabled there is no policy to skip: the provider flag must
/// not attach a skip marker or suppress the normal request/response logs.
#[tokio::test]
async fn privacy_disabled_provider_skip_keeps_the_normal_log_detail() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&request.body).contains("secret"));
        let body = upstream_json("openai_responses", SECRET).to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(
        detail.privacy.is_none(),
        "disabled privacy must not attach a skip detail"
    );
    assert!(
        detail
            .request_body
            .as_deref()
            .is_some_and(|body| body.contains("secret")),
        "disabled privacy must keep the normal request body log"
    );
    assert!(detail.response_body.is_some());
    assert!(detail.request_headers.is_some());
}

/// Privacy disabled means no response-ID bookkeeping at all: an unknown
/// `previous_response_id` is forwarded unchanged and no privacy detail is
/// attached, exactly as before P1-3.
#[tokio::test]
async fn privacy_disabled_skip_forwards_previous_response_id_without_bookkeeping() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["previous_response_id"], "resp_unknown");
        assert_eq!(sent["input"], "hello");
        let body = upstream_json("openai_responses", "hello").to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({
            "model":"test-model",
            "input":"hello",
            "previous_response_id":"resp_unknown",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    assert!(details[0].summary.success);
    assert!(
        details[0].privacy.is_none(),
        "disabled privacy must not attach a skip detail or touch the response store"
    );
}

#[tokio::test]
async fn privacy_http_provider_skip_does_not_bypass_block() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    set_provider_skip_privacy(&context, &provider_id, true);
    let mut settings = PrivacySettings::default();
    settings.enabled = true;
    settings
        .actions
        .insert("CUSTOM".to_string(), PrivacyAction::Block);
    settings.rules.custom.push(PrivacyCustomRule {
        id: "integration".into(),
        name: "Integration".into(),
        enabled: true,
        kind: PrivacyRuleKind::Literal,
        pattern: SECRET.into(),
        priority: 200,
        value_kind: "CUSTOM".into(),
    });
    context
        .privacy
        .publish(CompiledPolicy::compile(&settings).unwrap());

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body = response.text().await.unwrap();
    assert!(body.contains("privacy_request_blocked"), "{body}");
    gateway.await.unwrap();
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "a blocked request must not reach a skip_privacy provider"
    );
}

/// Failover order `first` -> `second`; the first attempt always fails with a
/// body that contains the raw secret so any log leak is visible.
async fn run_skip_failover_case(
    first_skip: bool,
    second_skip: bool,
) -> (
    Value,
    String,
    String,
    String,
    crate::coding::proxy_gateway::types::GatewayRequestLogDetail,
) {
    let first_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let second_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, first_id) = test_context(
        &format!("http://{}/v1", first_listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    enable_privacy(&context);
    context.settings.write().unwrap().max_retry_count = 3;
    if first_skip {
        set_provider_skip_privacy(&context, &first_id, true);
    }
    let second_id = add_codex_provider(
        &context,
        &format!("http://{}/v1", second_listener.local_addr().unwrap()),
        "openai_responses",
        second_skip,
        1,
    );

    let first_attempt = spawn_http_attempt(first_listener, first_skip, false);
    let second_attempt = spawn_http_attempt(second_listener, second_skip, true);

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    gateway.await.unwrap();
    let first_request = first_attempt.await.unwrap();
    let second_request = second_attempt.await.unwrap();
    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    (body, first_request, second_request, second_id, details[0].clone())
}

#[tokio::test]
async fn privacy_http_failover_skip_failure_then_masked_success_restores_and_logs_no_raw() {
    let (body, first_request, second_request, second_id, detail) =
        run_skip_failover_case(true, false).await;
    assert!(
        first_request.contains("secret"),
        "the skip attempt must have received raw text"
    );
    assert!(
        !second_request.contains("secret"),
        "the masked attempt must not receive raw text"
    );
    assert_eq!(
        body["output"][0]["content"][0]["text"], SECRET,
        "the masked attempt's restored reply must reach the client"
    );
    let privacy = detail.privacy.as_ref().expect("masked privacy detail");
    assert_eq!(privacy.provider_skipped, None);
    assert!(privacy.matched_values > 0);
    assert!(privacy.restored_values > 0);
    assert_eq!(detail.summary.provider_id.as_deref(), Some(second_id.as_str()));
    assert!(!serde_json::to_string(&detail).unwrap().contains("secret"));
    assert!(!detail
        .summary
        .error_message
        .as_deref()
        .unwrap_or_default()
        .contains("secret"));
}

#[tokio::test]
async fn privacy_http_failover_masked_failure_then_skip_success_keeps_raw_and_omits_bodies() {
    let (body, first_request, second_request, second_id, detail) =
        run_skip_failover_case(false, true).await;
    assert!(
        !first_request.contains("secret"),
        "the masked attempt must not receive raw text"
    );
    assert!(
        second_request.contains("secret"),
        "the skip attempt must have received raw text"
    );
    assert_eq!(
        body["output"][0]["content"][0]["text"], SECRET,
        "the skip reply must reach the client untouched"
    );
    let privacy = detail
        .privacy
        .as_ref()
        .expect("skip privacy detail after failover");
    assert_eq!(privacy.provider_skipped.as_deref(), Some(second_id.as_str()));
    assert_eq!(detail.summary.provider_id.as_deref(), Some(second_id.as_str()));
    assert!(privacy.log_redacted);
    assert_eq!(privacy.matched_values, 0);
    for body in [
        &detail.request_body,
        &detail.upstream_request_body,
        &detail.response_body,
        &detail.upstream_response_body,
    ] {
        assert!(
            body.is_none(),
            "skip failover detail must not store bodies"
        );
    }
    assert!(detail.request_headers.is_none());
    assert!(!serde_json::to_string(&detail).unwrap().contains("secret"));
}

#[tokio::test]
async fn privacy_websocket_provider_skip_round_trips_raw_and_omits_detail_bodies() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    enable_privacy(&context);
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let request = receive_json(&mut socket).await;
        let request_text = request.to_string();
        assert!(
            request_text.contains("secret"),
            "skip provider must receive raw text: {request_text}"
        );
        assert!(!request_text.contains("__AITB_PRIV_"));
        send_json(
            &mut socket,
            json!({"type":"response.created","response":{"id":"resp_ws_skip"}}),
        )
        .await;
        send_json(
            &mut socket,
            json!({"type":"response.output_text.delta","response_id":"resp_ws_skip","delta":SECRET}),
        )
        .await;
        send_json(
            &mut socket,
            json!({"type":"response.completed","response":{"id":"resp_ws_skip","status":"completed","usage":{"input_tokens":10,"output_tokens":2}}}),
        )
        .await;
        let _ = socket.next().await;
    });

    let (mut client, gateway) = gateway_connection(context.clone()).await;
    send_json(
        &mut client,
        json!({"type":"response.create","model":"test-model","input":SECRET}),
    )
    .await;
    assert_eq!(receive_json(&mut client).await["type"], "response.created");
    assert_eq!(
        receive_json(&mut client).await["delta"],
        SECRET,
        "skip turn must not be restored"
    );
    assert_eq!(
        receive_json(&mut client).await["type"],
        "response.completed"
    );
    let _ = client.close(None).await;
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(detail.summary.success);
    let privacy = detail.privacy.as_ref().expect("skip privacy detail");
    assert_eq!(
        privacy.provider_skipped.as_deref(),
        Some(provider_id.as_str())
    );
    assert!(privacy.log_redacted);
    assert_eq!(privacy.matched_values, 0);
    assert!(detail.request_body.is_none());
    assert!(detail.upstream_request_body.is_none());
    assert!(detail.response_body.is_none());
    assert!(detail.upstream_response_body.is_none());
    assert!(detail.request_headers.is_none());
    assert!(!serde_json::to_string(detail).unwrap().contains("secret"));
}

/// Same disabled-path invariant over the pinned WebSocket transport: a
/// provider flag alone must not mark a turn as an intentional privacy skip.
#[tokio::test]
async fn privacy_disabled_websocket_provider_skip_keeps_the_normal_log_detail() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, provider_id) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    set_provider_skip_privacy(&context, &provider_id, true);

    let upstream = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let request = receive_json(&mut socket).await;
        assert!(request.to_string().contains("secret"));
        send_json(
            &mut socket,
            json!({"type":"response.created","response":{"id":"resp_ws_disabled"}}),
        )
        .await;
        send_json(
            &mut socket,
            json!({"type":"response.output_text.delta","response_id":"resp_ws_disabled","delta":SECRET}),
        )
        .await;
        send_json(
            &mut socket,
            json!({"type":"response.completed","response":{"id":"resp_ws_disabled","status":"completed","usage":{"input_tokens":10,"output_tokens":2}}}),
        )
        .await;
        let _ = socket.next().await;
    });

    let (mut client, gateway) = gateway_connection(context.clone()).await;
    send_json(
        &mut client,
        json!({"type":"response.create","model":"test-model","input":SECRET}),
    )
    .await;
    assert_eq!(receive_json(&mut client).await["type"], "response.created");
    assert_eq!(receive_json(&mut client).await["delta"], SECRET);
    assert_eq!(
        receive_json(&mut client).await["type"],
        "response.completed"
    );
    let _ = client.close(None).await;
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(
        detail.privacy.is_none(),
        "disabled privacy must not attach a skip detail"
    );
    assert!(detail.request_headers.is_some());
    assert!(detail.response_headers.is_some());
}
