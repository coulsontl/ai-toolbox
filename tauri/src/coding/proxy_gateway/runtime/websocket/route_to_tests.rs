//! M4d: `route_to` over the real HTTP gateway path.
//!
//! These tests reuse the listener, SQLite store and JSONL detail reader from
//! the sibling WebSocket test module.

use super::*;
use crate::coding::proxy_gateway::privacy::{
    CompiledPolicy, PrivacyAction, PrivacyCustomRule, PrivacyRuleKind, PrivacySettings,
};
use crate::db::helpers::{db_get, db_put};
use crate::db::schema::{Cli, DbTable};

const SECRET: &str = "secret\"line\nvalue";

fn enable_privacy(
    context: &GatewayRuntimeContext,
    action: Option<PrivacyAction>,
    route_to: Option<&str>,
) {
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
    if let Some(action) = action {
        settings.actions.insert("CUSTOM".to_string(), action);
    }
    settings.route_to = route_to.map(str::to_string);
    context
        .privacy
        .publish(CompiledPolicy::compile(&settings).unwrap());
    context.settings.write().unwrap().log_max_body_size_kb = 64;
}

/// Replace the primary Codex provider's config. Dropping the `model` line
/// keeps its `default_model` empty so the requested (route_to) model is what
/// reaches upstream instead of the provider default.
fn configure_primary_provider(
    context: &GatewayRuntimeContext,
    provider_id: &str,
    upstream_url: &str,
    skip_privacy: bool,
) {
    let db = context.db.as_ref().expect("test database");
    db.with_conn(|conn| {
        let mut record = db_get(conn, DbTable::CliProvider(Cli::Codex), provider_id)?
            .ok_or_else(|| "test provider record is missing".to_string())?;
        record["meta"]["skipPrivacy"] = json!(skip_privacy);
        record["settings_config"] = json!({
            "auth": {"OPENAI_API_KEY": "upstream-test-key"},
            "config": format!(
                "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"{upstream_url}\"\nwire_api = \"responses\"\nsupports_websockets = false\n"
            ),
        })
        .to_string()
        .into();
        db_put(conn, DbTable::CliProvider(Cli::Codex), provider_id, &record)
    })
    .expect("update test provider");
}

fn add_codex_provider(
    context: &GatewayRuntimeContext,
    upstream_url: &str,
    skip_privacy: bool,
    sort_index: i64,
) -> String {
    let db = context.db.as_ref().expect("test database");
    let record = db
        .with_conn(|conn| {
            crate::db::helpers::db_create(
                conn,
                DbTable::CliProvider(Cli::Codex),
                &json!({
                    "name": format!("route-provider-{sort_index}"),
                    "category": "custom",
                    "is_applied": true,
                    "is_disabled": false,
                    "settings_config": json!({
                        "auth": {"OPENAI_API_KEY": "upstream-test-key"},
                        "config": format!(
                            "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"{upstream_url}\"\nwire_api = \"responses\"\nsupports_websockets = false\n"
                        ),
                    })
                    .to_string(),
                    "meta": {"apiFormat": "openai_responses", "skipPrivacy": skip_privacy},
                    "sort_index": sort_index,
                }),
            )
        })
        .expect("insert route_to provider");
    record["id"]
        .as_str()
        .expect("inserted provider id")
        .to_string()
}

fn responses_body(text: &str) -> String {
    json!({
        "id": "resp_route_to",
        "object": "response",
        "model": "test-model",
        "status": "completed",
        "output": [{
            "type": "message",
            "id": "message_1",
            "role": "assistant",
            "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": []}]
        }],
        "usage": {"input_tokens": 10, "output_tokens": 2}
    })
    .to_string()
}

async fn write_response(socket: &mut tokio::net::TcpStream, body: &str) {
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
}

#[tokio::test]
async fn route_to_masking_hit_sends_raw_text_to_a_safe_target_model() {
    let first = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let second = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let first_url = format!("http://{}/v1", first.local_addr().unwrap());
    let second_url = format!("http://{}/v1", second.local_addr().unwrap());
    let (_directory, context, primary_id) = test_context(&first_url, "openai_responses", true);
    enable_privacy(&context, None, Some("target-model"));
    configure_primary_provider(&context, &primary_id, &first_url, true);
    add_codex_provider(&context, &second_url, true, 1);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = first.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["model"], "target-model");
        assert!(
            sent["input"]
                .as_str()
                .unwrap_or_default()
                .contains("secret"),
            "the target must receive the raw text: {sent}"
        );
        assert!(!String::from_utf8_lossy(&request.body).contains("__AITB_PRIV_"));
        write_response(&mut socket, &responses_body(SECRET)).await;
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
        "the re-routed response must reach the client untouched"
    );
    assert!(!body.to_string().contains("__AITB_PRIV_"));
    gateway.await.unwrap();
    upstream.await.unwrap();
    assert!(
        timeout(Duration::from_millis(50), second.accept())
            .await
            .is_err(),
        "a successful first attempt must not reach the other provider"
    );

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(detail.summary.success);
    let privacy = detail.privacy.as_ref().expect("route_to privacy detail");
    assert_eq!(privacy.route_to.as_deref(), Some("target-model"));
    assert_eq!(privacy.provider_skipped, None);
    assert!(privacy.hits.is_empty());
    assert_eq!(privacy.matched_values, 0);
    assert!(privacy.log_redacted);
    for body in [
        &detail.request_body,
        &detail.upstream_request_body,
        &detail.response_body,
        &detail.upstream_response_body,
    ] {
        assert!(body.is_none(), "route_to detail must not store bodies");
    }
    assert!(detail.request_headers.is_none());
    assert!(!serde_json::to_string(detail).unwrap().contains("secret"));
}

/// An effective `route_to` turn registers the target response ID, so the next
/// turn on the same provider may continue it even though `prepare` never ran.
#[tokio::test]
async fn route_to_registers_response_id_for_the_next_turn() {
    let first = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let second = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let first_url = format!("http://{}/v1", first.local_addr().unwrap());
    let second_url = format!("http://{}/v1", second.local_addr().unwrap());
    let (_directory, context, primary_id) = test_context(&first_url, "openai_responses", true);
    enable_privacy(&context, None, Some("target-model"));
    configure_primary_provider(&context, &primary_id, &first_url, true);
    add_codex_provider(&context, &second_url, true, 1);

    let upstream = tokio::spawn(async move {
        // First turn: `route_to` sends the raw text to the safe target model.
        let (mut socket, _) = first.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["model"], "target-model");
        assert!(sent["input"]
            .as_str()
            .unwrap_or_default()
            .contains("secret"));
        write_response(&mut socket, &responses_body(SECRET)).await;

        // Second turn: no masking hit, so the normal provider masks; the
        // previous response ID must already be authorized.
        let (mut socket, _) = first.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["model"], "test-model");
        assert_eq!(sent["previous_response_id"], "resp_route_to");
        write_response(&mut socket, &responses_body("hello world")).await;
    });

    let (address, gateway) = start_gateway(context.clone(), 2).await;
    let first_response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .header("session_id", "one")
        .json(&json!({"model":"test-model","input":SECRET}))
        .send()
        .await
        .unwrap();
    assert_eq!(first_response.status(), 200);
    let first_body: Value = first_response.json().await.unwrap();
    assert_eq!(first_body["id"], "resp_route_to");

    // The second turn reaches the normal (previously skipping) provider.
    configure_primary_provider(&context, &primary_id, &first_url, false);
    context.clear_provider_cache().unwrap();
    let second_response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .header("session_id", "one")
        .json(&json!({
            "model":"test-model",
            "input":"hello world",
            "previous_response_id":"resp_route_to",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second_response.status(), 200);
    let second_body: Value = second_response.json().await.unwrap();
    assert_eq!(second_body["output"][0]["content"][0]["text"], "hello world");
    gateway.await.unwrap();
    upstream.await.unwrap();
    assert!(
        timeout(Duration::from_millis(50), second.accept())
            .await
            .is_err(),
        "the normal provider must serve the continuation"
    );
}

#[tokio::test]
async fn route_to_masking_hit_keeps_the_original_route_when_a_candidate_is_masked() {
    let first = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let second = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let first_url = format!("http://{}/v1", first.local_addr().unwrap());
    let second_url = format!("http://{}/v1", second.local_addr().unwrap());
    let (_directory, context, primary_id) = test_context(&first_url, "openai_responses", true);
    enable_privacy(&context, None, Some("target-model"));
    configure_primary_provider(&context, &primary_id, &first_url, false);
    add_codex_provider(&context, &second_url, true, 1);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = first.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["model"], "test-model", "the model must not change");
        let text = String::from_utf8_lossy(&request.body).to_string();
        assert!(
            !text.contains("secret"),
            "the masked provider must not receive raw text: {text}"
        );
        let token = sent["input"].as_str().unwrap_or_default().to_string();
        assert!(
            token.contains("__AITB_PRIV_"),
            "the masked provider must receive a placeholder: {token}"
        );
        write_response(&mut socket, &responses_body(&token)).await;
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
        "the masked attempt's reply must be restored"
    );
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    let privacy = detail.privacy.as_ref().expect("masked privacy detail");
    assert_eq!(privacy.route_to, None);
    assert_eq!(privacy.provider_skipped, None);
    assert!(privacy.matched_values > 0);
    assert!(privacy.restored_values > 0);
    let stored_request = detail.request_body.as_deref().unwrap_or_default();
    assert!(!stored_request.contains("secret"));
}

#[tokio::test]
async fn route_to_without_a_masking_hit_keeps_the_model_and_redacts_normally() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (_directory, context, provider_id) = test_context(&upstream_url, "openai_responses", true);
    enable_privacy(&context, None, Some("target-model"));
    configure_primary_provider(&context, &provider_id, &upstream_url, false);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["model"], "test-model");
        assert_eq!(sent["input"], "hello world");
        write_response(&mut socket, &responses_body("hello world")).await;
    });

    let (address, gateway) = start_gateway(context.clone(), 1).await;
    let response = crate::http_client::create_client_no_proxy(10)
        .unwrap()
        .post(format!("http://{address}/openai/v1/responses"))
        .json(&json!({"model":"test-model","input":"hello world"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], "hello world");
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let privacy = details[0].privacy.as_ref().expect("privacy detail");
    assert_eq!(privacy.route_to, None);
    assert_eq!(privacy.provider_skipped, None);
    assert_eq!(privacy.matched_values, 0);
}

#[tokio::test]
async fn route_to_warn_only_hit_keeps_the_model_and_sends_the_value_unmasked() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (_directory, context, provider_id) = test_context(&upstream_url, "openai_responses", true);
    enable_privacy(&context, Some(PrivacyAction::Warn), Some("target-model"));
    configure_primary_provider(&context, &provider_id, &upstream_url, false);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let sent: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(sent["model"], "test-model", "warn must not re-route");
        assert!(
            sent["input"]
                .as_str()
                .unwrap_or_default()
                .contains("secret"),
            "a warned value is sent as written: {sent}"
        );
        write_response(&mut socket, &responses_body(SECRET)).await;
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
    let privacy = details[0].privacy.as_ref().expect("privacy detail");
    assert_eq!(privacy.route_to, None);
    assert_eq!(privacy.provider_skipped, None);
    assert_eq!(privacy.matched_values, 0);
    assert!(privacy.warned_values > 0);
}

#[tokio::test]
async fn route_to_never_bypasses_a_block_action() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let (_directory, context, provider_id) = test_context(&upstream_url, "openai_responses", true);
    enable_privacy(&context, Some(PrivacyAction::Block), Some("target-model"));
    configure_primary_provider(&context, &provider_id, &upstream_url, true);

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
        "a blocked request must not reach the route_to target"
    );
}
