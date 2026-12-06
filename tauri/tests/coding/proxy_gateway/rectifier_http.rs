//! Reactive reasoning-state rectifiers over the real HTTP route.
//!
//! The unit tests cover the pure detectors and body rebuilders; these drive the
//! gateway so the mounting is covered too: a 4xx rejection must be recognized,
//! the retry must leave on the same provider, and the second request must
//! actually be free of the replayed reasoning state.

use super::support::*;
use ai_toolbox_lib::http_client;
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
