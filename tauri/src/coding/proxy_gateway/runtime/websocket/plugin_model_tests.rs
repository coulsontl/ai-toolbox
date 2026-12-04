//! M4b-2 end-to-end: a real HTTP request through the gateway uses the plugin
//! detector process and restores its redaction, with failures degrading to
//! rules and never leaking text into logs.

use super::*;
use crate::coding::proxy_gateway::privacy::plugin_models::test_support;
use crate::coding::proxy_gateway::privacy::{CompiledPolicy, PrivacySettings};
use crate::plugins::store;
use crate::plugins::types::{
    InstalledPluginRecord, PluginContributions, PluginKind, PluginPrivacyModelsLauncher,
};

const PLUGIN_MODEL: &str = "plugin:demo:v1";
const DEMO_PLUGIN_ID: &str = "demo";
const PERSON: &str = "Alice";
const EMAIL: &str = "alice@example.com";

fn insert_demo_plugin(context: &GatewayRuntimeContext, mode: &str) {
    let app_data = context.paths.as_ref().unwrap().app_data_dir();
    let plugin_dir = app_data.join("plugin-demo");
    std::fs::create_dir_all(&plugin_dir).unwrap();
    let weights = app_data.join("demo-v1.gguf");
    std::fs::write(&weights, b"weights").unwrap();

    let record = InstalledPluginRecord {
        id: DEMO_PLUGIN_ID.to_string(),
        spec: format!("local:{DEMO_PLUGIN_ID}"),
        package_name: DEMO_PLUGIN_ID.to_string(),
        display_name: "Demo Plugin".to_string(),
        version: "1.0.0".to_string(),
        kind: PluginKind::Provider,
        enabled: true,
        source_type: "local".to_string(),
        local_path: plugin_dir.to_string_lossy().to_string(),
        contributions: PluginContributions {
            has_privacy_models: true,
            privacy_models: Some(PluginPrivacyModelsLauncher {
                command: test_support::stub_executable().to_string_lossy().to_string(),
                args: vec![mode.to_string()],
            }),
            ..PluginContributions::default()
        },
        options: serde_json::json!({
            "models": [{
                "id": "v1",
                "name": "Demo Model",
                "path": weights.to_string_lossy(),
            }]
        }),
        ..InstalledPluginRecord::default()
    };
    store::upsert_installed_plugin(context.db.as_ref().unwrap(), &record).unwrap();
}

fn publish_plugin_privacy(context: &GatewayRuntimeContext, with_email_rule: bool) {
    let mut settings = PrivacySettings {
        enabled: true,
        ..PrivacySettings::default()
    };
    settings.model.enabled = true;
    settings.model.name = Some(PLUGIN_MODEL.into());
    settings.model_scores.insert(PLUGIN_MODEL.into(), 0.8);
    if with_email_rule {
        settings.rules.builtins.push("email".into());
    }
    context
        .privacy
        .publish(CompiledPolicy::compile(&settings).unwrap());
    context.settings.write().unwrap().log_max_body_size_kb = 64;
}

fn placeholder(body: &[u8]) -> String {
    let text = std::str::from_utf8(body).unwrap();
    regex::Regex::new(r"__AITB_PRIV_[0-9a-f]{16}__")
        .unwrap()
        .find(text)
        .expect("outbound placeholder")
        .as_str()
        .to_string()
}

fn responses_body(text: &str) -> String {
    serde_json::json!({
        "id": "resp_plugin",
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
        "usage": {"input_tokens": 12, "output_tokens": 3}
    })
    .to_string()
}

fn assert_logs_do_not_contain(context: &GatewayRuntimeContext, needle: &str) {
    let root = context.paths.as_ref().unwrap().request_log_root();
    let mut checked = 0;
    for entry in std::fs::read_dir(&root).expect("request log directory").flatten() {
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl") {
            continue;
        }
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            !content.contains(needle),
            "{} leaked the original value",
            path.display()
        );
        checked += 1;
    }
    assert!(checked > 0, "expected at least one request log file");
}

#[tokio::test]
async fn plugin_model_redacts_the_upstream_request_and_restores_the_response() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, _) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    insert_demo_plugin(&context, "ok");
    publish_plugin_privacy(&context, false);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&request.body).to_string();
        assert!(text.contains("__AITB_PRIV_"), "outbound body: {text}");
        assert!(!text.contains(PERSON), "outbound body leaked: {text}");
        let body = responses_body(&placeholder(&request.body));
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
        .json(&serde_json::json!({"model":"test-model","input":format!("Hello {PERSON}")}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], PERSON);
    assert!(!body.to_string().contains("__AITB_PRIV_"));
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(detail.summary.success);
    let privacy = detail.privacy.as_ref().expect("privacy detail");
    assert_eq!(privacy.model_used.as_deref(), Some(PLUGIN_MODEL));
    assert_eq!(privacy.model_failed, None);
    let hit = privacy
        .hits
        .iter()
        .find(|hit| hit.by == "model")
        .expect("model hit");
    assert_eq!(hit.rule_id, format!("model:{PLUGIN_MODEL}"));
    assert_eq!(hit.kind, "PRIVATE_PERSON");
    assert_eq!(hit.action, "mask");
    assert_logs_do_not_contain(&context, PERSON);
}

#[tokio::test]
async fn plugin_load_failure_keeps_the_request_and_rule_redaction() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (_directory, context, _) = test_context(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        "openai_responses",
        true,
    );
    insert_demo_plugin(&context, "loaderror");
    publish_plugin_privacy(&context, true);

    let upstream = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = super::super::super::http_io::read_http_request(&mut socket, 0)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&request.body).to_string();
        assert!(text.contains("__AITB_PRIV_"), "outbound body: {text}");
        assert!(!text.contains(EMAIL), "outbound body leaked: {text}");
        let body = responses_body(&placeholder(&request.body));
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
        .json(&serde_json::json!({"model":"test-model","input":format!("mail {EMAIL}")}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["output"][0]["content"][0]["text"], EMAIL);
    gateway.await.unwrap();
    upstream.await.unwrap();

    let details = recorded_details(&context);
    assert_eq!(details.len(), 1);
    let detail = &details[0];
    assert!(detail.summary.success);
    let privacy = detail.privacy.as_ref().expect("privacy detail");
    assert_eq!(privacy.model_used, None);
    assert_eq!(privacy.model_failed.as_deref(), Some("load"));
    assert!(
        privacy.hits.iter().any(|hit| hit.by == "rule"),
        "rule hit expected: {:?}",
        privacy.hits
    );
    assert_logs_do_not_contain(&context, EMAIL);
}
