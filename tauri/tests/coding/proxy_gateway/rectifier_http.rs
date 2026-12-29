//! Reactive reasoning-state rectifiers over the real HTTP route.
//!
//! The unit tests cover the pure detectors and body rebuilders; these drive the
//! gateway so the mounting is covered too: a 4xx rejection must be recognized,
//! the retry must leave on the same provider, and the second request must
//! actually be free of the replayed reasoning state.

use super::support::*;
use ai_toolbox_lib::db::SqliteDbState;
use ai_toolbox_lib::http_client;
use ai_toolbox_lib::plugins::custom_channels;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

async fn accept_upstream(listener: &TcpListener) -> TcpStream {
    tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .expect("gateway must send the next upstream request")
        .unwrap()
        .0
}

fn responses_request() -> Value {
    json!({
        "model": "fixture-model",
        "stream": false,
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "inspect"}]},
            {"type": "reasoning", "summary": [], "content": [
                {"type": "reasoning_text", "text": "private plan"}
            ]},
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "visible"}
            ]}
        ]
    })
}

fn responses_reply() -> Value {
    json!({
        "id": "resp_ok", "object": "response", "status": "completed", "model": "fixture-model",
        "output": [{"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    })
}

#[tokio::test]
async fn responses_content_array_rejection_is_retried_without_reasoning_items() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the first attempt must carry the reasoning item: {first_body}"
        );
        write_mock_reply(
            &mut first,
            400,
            br#"{"error":{"message":"[ArrayParam] [input[2].content] [array_above_max_length] Invalid 'input[2].content': array too long. Expected an array with maximum length 0, but got an array with length 1","type":"invalid_request_error","code":"array_above_max_length"}}"#,
            false,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the retry must not replay reasoning items: {retry_body}"
        );
        assert!(
            retry_body.to_string().contains("visible"),
            "non-reasoning content must survive the retry: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

fn anthropic_request() -> Value {
    json!({
        "model": "fixture-model",
        "stream": false,
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "inspect"}]},
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "private plan"}],
             "encrypted_content": "ai-toolbox.sig.anthropic:private-signature"},
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "visible"}
            ]}
        ]
    })
}

fn anthropic_reply() -> Value {
    json!({
        "id": "msg_ok", "type": "message", "role": "assistant", "model": "claude-sonnet-4-6",
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 1, "output_tokens": 1}
    })
}

#[tokio::test]
async fn anthropic_encrypted_reasoning_rejection_is_retried_without_thinking_blocks() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/messages ").await;
        assert!(
            first_body.to_string().contains("thinking"),
            "the first attempt must replay the thinking block: {first_body}"
        );
        assert!(
            first_body.to_string().contains("private-signature"),
            "the first attempt must replay the provider signature: {first_body}"
        );
        write_mock_reply(
            &mut first,
            400,
            br#"{"type":"error","error":{"type":"invalid_request_error","message":"previous encrypted reasoning state could not be verified: The encrypted content for item rs_09a093d2 could not be decrypted or parsed"}}"#,
            false,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/messages ").await;
        assert!(
            !retry_body.to_string().contains("private-signature"),
            "the retry must not replay the rejected signature: {retry_body}"
        );
        assert!(
            !retry_body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["content"].as_array().is_some_and(|blocks| {
                        blocks.iter().any(|block| {
                            block["type"] == "thinking" || block["type"] == "redacted_thinking"
                        })
                    })
                }),
            "the retry must not replay thinking blocks: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&anthropic_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "anthropic_messages",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&anthropic_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn responses_2xx_failure_envelope_is_retried_without_reasoning_items() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the first attempt must carry the reasoning item: {first_body}"
        );
        // A gateway that answers 200 with a failure document instead of a 4xx.
        write_mock_reply(
            &mut first,
            200,
            &serde_json::to_vec(&json!({
                "id": "resp_failed",
                "status": "failed",
                "error": {
                    "code": "invalid_encrypted_content",
                    "message": "The encrypted content could not be verified"
                }
            }))
            .unwrap(),
            false,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the retry must not replay reasoning items: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn encrypted_sub_agent_task_is_rejected_with_an_explicit_code() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert_eq!(
            first_body["input"].as_array().unwrap().last().unwrap()["type"],
            "agent_message"
        );
        write_mock_reply(
            &mut first,
            400,
            br#"{"error":{"code":"invalid_encrypted_content","message":"The encrypted content could not be verified"}}"#,
            false,
        )
        .await;
        drop(first);

        // The task itself is the only opaque state: repairing it would erase
        // the sub-agent's instructions, so the gateway must not retry.
        let unexpected = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(
            unexpected.is_err(),
            "the gateway must not retry when the current task is encrypted"
        );
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
        |settings| {
            // The local 400 must be terminal even when retries are enabled;
            // otherwise it would cool the provider and fail over.
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 1;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "run the sub-agent"}
                ]},
                {"type": "agent_message", "author": "/root", "recipient": "/root/worker",
                 "content": [{"type": "encrypted_content", "encrypted_content": "gAAAA-task"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "unreadable_encrypted_agent_task");
    upstream.await.unwrap();
}

async fn write_raw_json_reply(socket: &mut TcpStream, status: u16, body: &[u8]) {
    use tokio::io::AsyncWriteExt;
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    socket
        .write_all(
            format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    socket.write_all(body).await.unwrap();
}

fn opaque_failure_envelope() -> Value {
    json!({
        "id": "resp_failed",
        "status": "failed",
        "error": {
            "code": "invalid_encrypted_content",
            "message": "The encrypted content could not be verified"
        }
    })
}

#[tokio::test]
async fn responses_2xx_envelope_without_content_type_is_still_rectified() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the first attempt must carry the reasoning item: {first_body}"
        );
        // A relay that omits `Content-Type` but sends a complete JSON body.
        write_raw_json_reply(
            &mut first,
            200,
            &serde_json::to_vec(&opaque_failure_envelope()).unwrap(),
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the retry must not replay reasoning items: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn encrypted_task_in_2xx_failure_envelope_gets_the_explicit_400() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert_eq!(
            first_body["input"].as_array().unwrap().last().unwrap()["type"],
            "agent_message"
        );
        write_mock_reply(
            &mut first,
            200,
            &serde_json::to_vec(&opaque_failure_envelope()).unwrap(),
            false,
        )
        .await;
        drop(first);

        let unexpected = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(
            unexpected.is_err(),
            "the gateway must not retry when the current task is encrypted"
        );
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "run the sub-agent"}
                ]},
                {"type": "agent_message", "author": "/root", "recipient": "/root/worker",
                 "content": [{"type": "encrypted_content", "encrypted_content": "gAAAA-task"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "unreadable_encrypted_agent_task");
    upstream.await.unwrap();
}

/// P0: a 200 reply may still be a compressed failure envelope. The rectifier
/// must decode it like the 4xx path, recognize the opaque-state rejection and
/// retry; otherwise the compressed JSON never reaches the detector and the
/// turn is lost as an unclassifiable success.
#[tokio::test]
async fn compressed_2xx_failure_envelope_is_rectified() {
    use flate2::write::GzEncoder;
    use std::io::Write;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the first attempt must carry the reasoning item: {first_body}"
        );
        let mut encoder =
            GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder
            .write_all(&serde_json::to_vec(&opaque_failure_envelope()).unwrap())
            .unwrap();
        let compressed = encoder.finish().unwrap();
        write_mock_reply_with_headers(
            &mut first,
            200,
            &[("content-encoding", "gzip")],
            &compressed,
            false,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the retry must not replay reasoning items: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&responses_request())
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

/// An SSE turn whose only unreadable state is the trailing encrypted
/// sub-agent task must end in the explicit local 400, not in a retry or a
/// failover: repairing it would erase the task.
#[tokio::test]
async fn encrypted_sub_agent_task_in_a_first_sse_event_gets_the_explicit_400() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert_eq!(
            first_body["input"].as_array().unwrap().last().unwrap()["type"],
            "agent_message"
        );
        write_mock_reply(
            &mut first,
            200,
            br#"event: response.failed
data: {"type":"response.failed","response":{"status":"failed","error":{"code":"invalid_encrypted_content","message":"The encrypted content could not be verified"}}}

"#,
            true,
        )
        .await;
        drop(first);

        let unexpected = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(
            unexpected.is_err(),
            "the gateway must not retry when the current task is encrypted"
        );
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": true,
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "run the sub-agent"}
                ]},
                {"type": "agent_message", "author": "/root", "recipient": "/root/worker",
                 "content": [{"type": "encrypted_content", "encrypted_content": "gAAAA-task"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "unreadable_encrypted_agent_task");
    upstream.await.unwrap();
}

/// RECT-023: after the reasoning state is stripped once, a second opaque
/// rejection can only be the sub-agent task itself. The gateway must answer
/// the explicit terminal 400 instead of sending a third attempt.
#[tokio::test]
async fn a_second_opaque_rejection_with_an_encrypted_task_is_terminal() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let opaque_400 = br#"{"error":{"code":"invalid_encrypted_content","message":"The encrypted content could not be verified"}}"#;
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the first attempt must carry the reasoning item: {first_body}"
        );
        write_mock_reply(&mut first, 400, opaque_400, false).await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the rectifier must strip the reasoning item: {retry_body}"
        );
        assert_eq!(
            retry_body["input"].as_array().unwrap().last().unwrap()["type"],
            "agent_message",
            "the sub-agent task itself must stay: {retry_body}"
        );
        write_mock_reply(&mut retry, 400, opaque_400, false).await;
        drop(retry);

        let unexpected = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(
            unexpected.is_err(),
            "a second opaque rejection must not trigger another retry or failover"
        );
    });

    let gateway = RunningGateway::new_for_api_format_configured(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
        |settings| {
            // Prove the terminal answer does not go through retry/failover.
            settings.max_retry_count = 3;
            settings.per_provider_retry_count = 1;
        },
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "run the sub-agent"}
                ]},
                {"type": "reasoning", "summary": [], "content": [
                    {"type": "reasoning_text", "text": "private plan"}
                ]},
                {"type": "agent_message", "author": "/root", "recipient": "/root/worker",
                 "content": [{"type": "encrypted_content", "encrypted_content": "gAAAA-task"}]}
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "unreadable_encrypted_agent_task");
    upstream.await.unwrap();
}

const CAPSULE_PREFIX: &str = "ai-toolbox-compact-v1:";
const SENSITIVE_SUMMARY: &str = "handoff notes for alice@example.com";

fn compaction_replay_turn() -> Value {
    json!({
        "model": "fixture-model",
        "stream": false,
        "instructions": "You are a coding agent running in the Codex CLI.",
        "input": [
            { "type": "message", "role": "user", "content": [
                { "type": "input_text", "text": "compact the session" }
            ] },
            { "type": "compaction_trigger" }
        ]
    })
}

#[tokio::test]
async fn replayed_capsule_is_remasked_before_the_rectifier_retry() {
    // Sealing gateway: a Codex compaction turn seals the upstream summary.
    let seal_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let seal_upstream_url = format!("http://{}", seal_listener.local_addr().unwrap());
    let seal_upstream = tokio::spawn(async move {
        let mut native = accept_upstream(&seal_listener).await;
        let native_body = read_mock_request(&mut native, "/v1/responses ").await;
        assert!(
            native_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "compaction_trigger"),
            "the trigger must be offered natively first: {native_body}"
        );
        // An ordinary reply makes the gateway rewrite the turn as a summary.
        write_mock_reply(
            &mut native,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
        drop(native);

        let mut summary = accept_upstream(&seal_listener).await;
        let summary_body = read_mock_request(&mut summary, "/v1/responses ").await;
        assert!(
            !summary_body
                .get("input")
                .and_then(Value::as_array)
                .is_some_and(|input| input
                    .iter()
                    .any(|item| item["type"] == "compaction_trigger")),
            "the retry must be a plain summary request: {summary_body}"
        );
        write_mock_reply(
            &mut summary,
            200,
            &serde_json::to_vec(&json!({
                "id": "resp_summary", "object": "response", "status": "completed",
                "model": "fixture-model",
                "output": [{ "type": "message", "role": "assistant",
                    "content": [{ "type": "output_text", "text": SENSITIVE_SUMMARY }] }],
                "usage": {"input_tokens": 3, "output_tokens": 2, "total_tokens": 5}
            }))
            .unwrap(),
            false,
        )
        .await;
    });

    let seal_gateway = RunningGateway::new_for_api_format(
        &seal_upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let sealed = client
        .post(&seal_gateway.url)
        .json(&compaction_replay_turn())
        .send()
        .await
        .unwrap();
    assert_eq!(sealed.status(), 200);
    let sealed_body: Value = serde_json::from_slice(&sealed.bytes().await.unwrap()).unwrap();
    let capsule = sealed_body
        .pointer("/output/0/encrypted_content")
        .and_then(Value::as_str)
        .expect("the gateway must seal one compaction item")
        .to_string();
    assert!(capsule.starts_with(CAPSULE_PREFIX));
    seal_upstream.await.unwrap();

    // Replay gateway: the Grok route does not expand Codex capsules before
    // sending, so the rectifier is the component that decodes this one.
    let replay_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let replay_upstream_url = format!("http://{}", replay_listener.local_addr().unwrap());
    let replay_upstream = tokio::spawn(async move {
        let opaque_400 = br#"{"error":{"code":"invalid_encrypted_content","message":"The encrypted content could not be verified"}}"#;
        let mut first = accept_upstream(&replay_listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body.to_string().contains(CAPSULE_PREFIX),
            "the first attempt must carry the opaque capsule: {first_body}"
        );
        write_mock_reply(&mut first, 400, opaque_400, false).await;
        drop(first);

        let mut retry = accept_upstream(&replay_listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        let retry_text = retry_body.to_string();
        assert!(
            !retry_text.contains(CAPSULE_PREFIX),
            "the retry must replace the capsule with readable context: {retry_body}"
        );
        assert!(
            !retry_text.contains("alice@example.com"),
            "the retry leaked the plaintext summary value: {retry_body}"
        );
        assert!(
            retry_text.contains("__AITB_PRIV_"),
            "the decoded summary must be masked again: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let replay_gateway = RunningGateway::new_for_grok_responses_with_privacy(
        &replay_upstream_url,
        BodyLogging::Disabled,
    );
    let replay = client
        .post(&replay_gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "inspect"}
                ]},
                {"type": "compaction", "id": "cmp_replayed",
                 "encrypted_content": capsule},
                {"type": "reasoning", "summary": [], "content": [
                    {"type": "reasoning_text", "text": "private plan"}
                ]}
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = replay.status();
    let bytes = replay.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    replay_upstream.await.unwrap();
}

#[tokio::test]
async fn responses_5xx_self_evident_rejection_is_retried_without_reasoning_items() {
    for (status, error_body) in [
        (
            500_u16,
            br#"{"error":{"code":"invalid_encrypted_content","message":"cannot read state"}}"#
                .as_slice(),
        ),
        (
            502_u16,
            br#"{"error":{"message":"The encrypted content for item rs_0907853f could not be verified. Reason: Encrypted content item_id did not match the target item id."}}"#
                .as_slice(),
        ),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            let mut first = accept_upstream(&listener).await;
            let first_body = read_mock_request(&mut first, "/v1/responses ").await;
            assert!(
                first_body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "reasoning"),
                "the first attempt must carry the reasoning item: {first_body}"
            );
            write_mock_reply(&mut first, status, error_body, false).await;
            drop(first);

            let mut retry = accept_upstream(&listener).await;
            let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
            assert!(
                !retry_body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "reasoning"),
                "the retry must not replay reasoning items: {retry_body}"
            );
            assert!(
                retry_body.to_string().contains("visible"),
                "non-reasoning content must survive the retry: {retry_body}"
            );
            write_mock_reply(
                &mut retry,
                200,
                &serde_json::to_vec(&responses_reply()).unwrap(),
                false,
            )
            .await;
        });

        let gateway = RunningGateway::new_for_api_format(
            &upstream_url,
            "custom",
            BodyLogging::Disabled,
            "openai_responses",
        );
        let client = http_client::create_client_no_proxy(10).unwrap();
        let response = client
            .post(&gateway.url)
            .json(&responses_request())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.bytes().await.unwrap();
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        upstream.await.unwrap();
    }
}

fn claude_request_with_thinking(with_thinking_block: bool) -> Value {
    let mut assistant_content = vec![json!({"type": "text", "text": "visible"})];
    if with_thinking_block {
        // An unsigned thinking block converts to a plain reasoning summary.
        // A signed one would carry the gateway's internal `ai-toolbox.sig.*`
        // marker, which every Responses target strips before sending.
        assistant_content.insert(
            0,
            json!({
                "type": "thinking",
                "thinking": "private thought"
            }),
        );
    }
    json!({
        "model": "fixture-model",
        "max_tokens": 1024,
        "stream": false,
        "thinking": {"type": "enabled", "budget_tokens": 4096},
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": assistant_content},
            {"role": "user", "content": "continue"}
        ]
    })
}

#[tokio::test]
async fn claude_to_responses_prefers_encrypted_content_rectifier_and_keeps_reasoning_config() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"
                    && item.to_string().contains("private thought")),
            "the first attempt must carry the converted reasoning state: {first_body}"
        );
        let first_reasoning = first_body["reasoning"].clone();
        assert!(
            first_reasoning.is_object(),
            "thinking budget must produce a top-level reasoning config: {first_body}"
        );
        // This wording matches both the Responses opaque-state detector and
        // Claude's broad thinking-signature matcher.
        write_mock_reply(
            &mut first,
            400,
            br#"{"error":{"code":"invalid_encrypted_content","message":"The encrypted content for item rs_1 could not be verified. Reason: Encrypted content could not be decrypted or parsed."}}"#,
            false,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the retry must strip reasoning items: {retry_body}"
        );
        assert_eq!(
            retry_body["reasoning"], first_reasoning,
            "the Responses rectifier must keep the top-level reasoning config: {retry_body}"
        );
        assert!(
            !retry_body.to_string().contains("private thought"),
            "the retry must not replay the stripped reasoning summary: {retry_body}"
        );
        assert!(
            retry_body.to_string().contains("visible"),
            "non-reasoning content must survive: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_claude_with_api_format(
        &upstream_url,
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&claude_request_with_thinking(true))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn claude_to_responses_does_not_fall_back_to_thinking_rectifier_when_nothing_to_strip() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body.get("reasoning").is_some(),
            "the request must carry a reasoning config: {first_body}"
        );
        assert!(
            !first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "this fixture must not carry replayed reasoning items: {first_body}"
        );
        write_mock_reply(
            &mut first,
            400,
            br#"{"error":{"code":"invalid_encrypted_content","message":"The encrypted content could not be verified"}}"#,
            false,
        )
        .await;
        drop(first);

        let unexpected = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(
            unexpected.is_err(),
            "an opaque-state error with nothing to strip must not fall through to the thinking rectifier"
        );
    });

    let gateway = RunningGateway::new_for_claude_with_api_format(
        &upstream_url,
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&claude_request_with_thinking(false))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn responses_sse_first_event_rejection_is_retried_without_reasoning() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert!(
            first_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the first attempt must carry the reasoning item: {first_body}"
        );
        write_mock_reply(
            &mut first,
            200,
            br#"event: response.failed
data: {"type":"response.failed","response":{"status":"failed","error":{"code":"invalid_encrypted_content","message":"The encrypted content could not be verified"}}}

"#,
            true,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            !retry_body["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "reasoning"),
            "the retry must not replay reasoning items: {retry_body}"
        );
        write_mock_reply(
            &mut retry,
            200,
            br#"event: response.output_text.delta
data: {"type":"response.output_text.delta","delta":"ok"}

event: response.completed
data: {"type":"response.completed","response":{"id":"resp_ok","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}

"#,
            true,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": true,
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "inspect"}
                ]},
                {"type": "reasoning", "summary": [], "content": [
                    {"type": "reasoning_text", "text": "private plan"}
                ]},
                {"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": "visible"}
                ]}
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn claude_responses_optional_sampling_param_retry_removes_only_rejected_field() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut first = accept_upstream(&listener).await;
        let first_body = read_mock_request(&mut first, "/v1/responses ").await;
        assert_eq!(first_body["temperature"], json!(0.5), "{first_body}");
        assert_eq!(first_body["top_p"], json!(0.8), "{first_body}");
        write_mock_reply(
            &mut first,
            400,
            br#"{"error":{"message":"Unsupported parameter: temperature is not supported with this model.","type":"invalid_request_error","param":"temperature","code":"unsupported_parameter"}}"#,
            false,
        )
        .await;
        drop(first);

        let mut retry = accept_upstream(&listener).await;
        let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
        assert!(
            retry_body.get("temperature").is_none(),
            "the rejected sampling field must be removed: {retry_body}"
        );
        assert_eq!(
            retry_body["top_p"],
            json!(0.8),
            "unrelated sampling fields must survive: {retry_body}"
        );
        assert_eq!(retry_body["model"], "fixture-model");
        write_mock_reply(
            &mut retry,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_claude_with_api_format(
        &upstream_url,
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "max_tokens": 128,
            "temperature": 0.5,
            "top_p": 0.8,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    upstream.await.unwrap();
}

#[tokio::test]
async fn claude_classifier_loop_is_rejected_locally_without_upstream_request() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_claude_with_api_format(
        &upstream_url,
        BodyLogging::Disabled,
        "openai_responses",
    );
    let failed_turn = json!({
        "role": "user",
        "content": [{
            "type": "tool_result",
            "tool_use_id": "toolu_classifier",
            "is_error": true,
            "content": "claude-opus-5[1m] is temporarily unavailable, so auto mode cannot determine the safety of Bash right now."
        }]
    });
    let mut messages = vec![json!({"role": "user", "content": "check the connection"})];
    for _ in 0..3 {
        messages.push(json!({
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "toolu_classifier", "name": "Bash", "input": {}}]
        }));
        messages.push(failed_turn.clone());
    }
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "max_tokens": 128,
            "tools": [{
                "name": "Bash",
                "description": "run a shell command",
                "input_schema": {"type": "object"}
            }],
            "messages": messages
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 400, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "classifier_loop_detected", "{body}");
    assert_eq!(body["error"]["type"], "invalid_request_error", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("after three consecutive tool-result turns")),
        "{body}"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), listener.accept())
            .await
            .is_err(),
        "the local classifier guard must not contact the upstream"
    );
}

#[tokio::test]
async fn responses_json_body_with_sse_content_type_is_preserved() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut upstream_socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut upstream_socket, "/v1/responses ").await;
        // Some gateways label a plain JSON Document as text/event-stream. A
        // fragmented JSON object must reach the client intact instead of being
        // fed to the SSE aggregator.
        write_mock_reply(
            &mut upstream_socket,
            200,
            &serde_json::to_vec(&responses_reply()).unwrap(),
            true,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "input": [{"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "hi"}
            ]}]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["id"], "resp_ok", "{body}");
    assert_eq!(body["status"], "completed", "{body}");
    upstream.await.unwrap();
}

#[tokio::test]
async fn grok_native_responses_fills_missing_fields_and_sequence_numbers() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut upstream_socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut upstream_socket, "/v1/responses ").await;
        let events = [
            (
                "response.output_text.delta",
                json!({
                    "type": "response.output_text.delta",
                    "item_id": "msg_1",
                    "output_index": 0,
                    "delta": "ok"
                }),
            ),
            (
                "response.output_item.done",
                json!({
                    "type": "response.output_item.done",
                    "output_index": 1,
                    "item": {
                        "type": "function_call",
                        "id": "fc_1",
                        "call_id": "call_1",
                        "name": "read"
                    }
                }),
            ),
            (
                "response.function_call_arguments.done",
                json!({
                    "type": "response.function_call_arguments.done",
                    "item_id": "fc_1"
                }),
            ),
            (
                "response.completed",
                json!({
                    "type": "response.completed",
                    "response": {
                        "id": "resp_grok",
                        "status": "completed",
                        "output": [
                            {"type": "message", "role": "assistant",
                             "content": [{"type": "output_text", "text": "ok"}]},
                            {"type": "function_call", "id": "fc_1", "call_id": "call_1",
                             "name": "read"}
                        ]
                    }
                }),
            ),
        ];
        let mut sse = String::new();
        for (event_name, data) in events {
            sse.push_str(&format!(
                "event: {event_name}\ndata: {}\n\n",
                serde_json::to_string(&data).unwrap()
            ));
        }
        write_mock_reply(&mut upstream_socket, 200, sse.as_bytes(), true).await;
    });

    let gateway = RunningGateway::new_for_grok_responses_with_privacy(
        &upstream_url,
        BodyLogging::Disabled,
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": true,
            "input": [{"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "inspect"}
            ]}]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status, 200, "{text}");
    for sequence_number in 0..=3 {
        assert!(
            text.contains(&format!("\"sequence_number\":{sequence_number}")),
            "missing sequence_number {sequence_number}: {text}"
        );
    }
    assert!(
        text.contains("\"annotations\":[]"),
        "missing output_text annotations: {text}"
    );
    assert!(
        text.contains("\"arguments\":\"\""),
        "missing function call arguments: {text}"
    );
    assert!(
        text.contains("event: response.output_text.delta\ndata: "),
        "SSE event framing must be preserved: {text}"
    );
    upstream.await.unwrap();
}

fn create_custom_channel_for_gateway_tests(
    db: &SqliteDbState,
    protocol: &str,
    base_url: &str,
) -> String {
    custom_channels::create_custom_channel(
        db,
        custom_channels::CustomChannelCreateInput {
            name: "Gateway HTTP test channel".to_string(),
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
                api_id: "public-model".to_string(),
            }],
            auto_sync_models: None,
            auto_sync_model_pattern: None,
            usage_query: None,
            enabled: None,
            remark: None,
            proxy: None,
            rate_limit: None,
        },
    )
    .expect("create custom channel")
    .id
}

#[tokio::test]
async fn codex_to_anthropic_non_stream_2xx_failure_envelope_returns_502() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut upstream_socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut upstream_socket, "/v1/messages ").await;
        write_mock_reply(
            &mut upstream_socket,
            200,
            br#"{"type":"error","error":{"type":"overloaded_error","message":"Upstream overloaded"}}"#,
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "anthropic_messages",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "input": [{"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "hi"}
            ]}]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 502, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["type"], "overloaded_error", "{body}");
    assert_eq!(body["error"]["message"], "Upstream overloaded", "{body}");
    upstream.await.unwrap();
}

#[tokio::test]
async fn claude_to_responses_non_stream_2xx_failure_envelope_returns_502() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let upstream = tokio::spawn(async move {
        let mut upstream_socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut upstream_socket, "/v1/responses ").await;
        write_mock_reply(
            &mut upstream_socket,
            200,
            br#"{"id":"resp_failed","status":"failed","error":{"type":"server_error","message":"Upstream responses failed"}}"#,
            false,
        )
        .await;
    });

    let gateway = RunningGateway::new_for_claude_with_api_format(
        &upstream_url,
        BodyLogging::Disabled,
        "openai_responses",
    );
    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "max_tokens": 128,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(status, 502, "{}", String::from_utf8_lossy(&bytes));
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["type"], "server_error", "{body}");
    assert_eq!(body["error"]["message"], "Upstream responses failed", "{body}");
    upstream.await.unwrap();
}

#[tokio::test]
async fn codex_compaction_passthrough_stalled_400_and_422_error_bodies_degrade_to_summary_retry() {
    for stalled_status in [400_u16, 422_u16] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let upstream_url = format!("http://{}", listener.local_addr().unwrap());
        let upstream = tokio::spawn(async move {
            use tokio::io::AsyncWriteExt;

            let mut stalled = accept_upstream(&listener).await;
            let first_body = read_mock_request(&mut stalled, "/v1/responses ").await;
            assert!(
                first_body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "compaction_trigger"),
                "the first attempt must offer the trigger: {first_body}"
            );
            let reason = if stalled_status == 422 {
                "Unprocessable Entity"
            } else {
                "Bad Request"
            };
            stalled
                .write_all(
                    format!(
                        "HTTP/1.1 {stalled_status} {reason}\r\nContent-Type: application/json\r\nContent-Length: 1048576\r\nConnection: keep-alive\r\n\r\n{{\"error\":"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            stalled.flush().await.unwrap();

            let mut retry = accept_upstream(&listener).await;
            let retry_body = read_mock_request(&mut retry, "/v1/responses ").await;
            assert!(
                !retry_body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "compaction_trigger"),
                "the stalled error body must degrade to a plain summary retry: {retry_body}"
            );
            assert_eq!(retry_body["stream"], json!(false), "{retry_body}");
            write_mock_reply(
                &mut retry,
                200,
                &serde_json::to_vec(&responses_reply()).unwrap(),
                false,
            )
            .await;
            drop(stalled);
        });

        let gateway = RunningGateway::new_for_api_format_configured(
            &upstream_url,
            "custom",
            BodyLogging::Disabled,
            "openai_responses",
            |settings| {
                settings.non_streaming_timeout_secs = 1;
            },
        );
        let client = http_client::create_client_no_proxy(10).unwrap();
        let started = std::time::Instant::now();
        let response = client
            .post(&gateway.url)
            .json(&compaction_replay_turn())
            .send()
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.bytes().await.unwrap();
        assert_eq!(
            status,
            200,
            "stalled status {stalled_status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "completed", "{body}");
        assert_eq!(body["output"][0]["type"], "compaction", "{body}");
        assert!(
            body["output"][0]["encrypted_content"]
                .as_str()
                .unwrap()
                .starts_with(CAPSULE_PREFIX),
            "{body}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "a stalled {stalled_status} error body must be bounded, took {:?}",
            started.elapsed()
        );
        upstream.await.unwrap();
        drop(gateway);
    }
}

fn claude_classifier_loop_messages() -> Value {
    let failed_turn = json!({
        "role": "user",
        "content": [{
            "type": "tool_result",
            "tool_use_id": "toolu_classifier",
            "is_error": true,
            "content": "claude-opus-5[1m] is temporarily unavailable, so auto mode cannot determine the safety of Bash right now."
        }]
    });
    let mut messages = vec![json!({"role": "user", "content": "check the connection"})];
    for _ in 0..3 {
        messages.push(json!({
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "toolu_classifier", "name": "Bash", "input": {}}]
        }));
        messages.push(failed_turn.clone());
    }
    json!(messages)
}

#[tokio::test]
async fn plugin_anthropic_and_magpie_classifier_loops_are_rejected_locally_without_upstream_request() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_claude_with_api_format(
        &upstream_url,
        BodyLogging::Disabled,
        "anthropic",
    );
    let channel_id =
        create_custom_channel_for_gateway_tests(&gateway.db, "anthropic", &upstream_url);
    let gateway_base = gateway
        .url
        .strip_suffix("/anthropic/v1/messages")
        .expect("gateway base URL");
    let messages = claude_classifier_loop_messages();
    let tools = json!([{
        "name": "Bash",
        "description": "run a shell command",
        "input_schema": {"type": "object"}
    }]);
    let client = http_client::create_client_no_proxy(10).unwrap();

    let plugin_response = client
        .post(format!("{gateway_base}/plugin/{channel_id}/v1/messages"))
        .json(&json!({
            "model": "public-model",
            "max_tokens": 128,
            "tools": tools.clone(),
            "messages": messages.clone()
        }))
        .send()
        .await
        .unwrap();
    let plugin_status = plugin_response.status();
    let plugin_bytes = plugin_response.bytes().await.unwrap();
    assert_eq!(
        plugin_status,
        400,
        "{}",
        String::from_utf8_lossy(&plugin_bytes)
    );
    let plugin_body: Value = serde_json::from_slice(&plugin_bytes).unwrap();
    assert_eq!(
        plugin_body["error"]["code"], "classifier_loop_detected",
        "{plugin_body}"
    );
    assert_eq!(
        plugin_body["error"]["type"], "invalid_request_error",
        "{plugin_body}"
    );

    let magpie_response = client
        .post(format!("{gateway_base}/v1/messages"))
        .json(&json!({
            "model": format!("{channel_id}/public-model"),
            "max_tokens": 128,
            "tools": tools,
            "messages": messages
        }))
        .send()
        .await
        .unwrap();
    let magpie_status = magpie_response.status();
    let magpie_bytes = magpie_response.bytes().await.unwrap();
    assert_eq!(
        magpie_status,
        400,
        "{}",
        String::from_utf8_lossy(&magpie_bytes)
    );
    let magpie_body: Value = serde_json::from_slice(&magpie_bytes).unwrap();
    assert_eq!(
        magpie_body["error"]["code"], "classifier_loop_detected",
        "{magpie_body}"
    );
    assert_eq!(
        magpie_body["error"]["type"], "invalid_request_error",
        "{magpie_body}"
    );

    assert!(
        tokio::time::timeout(Duration::from_millis(300), listener.accept())
            .await
            .is_err(),
        "the local classifier guard must not contact the upstream"
    );
}
