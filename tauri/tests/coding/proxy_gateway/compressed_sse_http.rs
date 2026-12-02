//! Compressed upstream SSE responses.
//!
//! Same-protocol routes relay the body verbatim (gzip bytes and their
//! `Content-Encoding` pass through untouched). Routes the pipeline must read as
//! text — privacy restoration, cross-protocol conversion, the Ollama NDJSON
//! adapter — decode a gzip stream before the wrappers and aggregators see it,
//! and fail closed before the first byte for codings with no streaming decoder.
//! A non-streaming client's compressed reply is decompressed and aggregated.

use super::support::*;
use ai_toolbox_lib::coding::proxy_gateway::request_log;
use ai_toolbox_lib::coding::proxy_gateway::types::{
    GatewayRequestLogDetail, ProxyGatewayRequestLogListInput,
};
use ai_toolbox_lib::http_client;
use serde_json::{json, Value};
use std::io::Write as _;
use std::time::Duration;
use tokio::net::TcpListener;

fn gzip(body: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body).unwrap();
    encoder.finish().unwrap()
}

async fn accept_upstream(listener: &TcpListener) -> tokio::net::TcpStream {
    tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .expect("gateway must send the upstream request")
        .unwrap()
        .0
}

/// Find the request-side placeholder the gateway expects the response to echo.
fn find_privacy_placeholder(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let start = text.find("__AITB_PRIV_")?;
            let tail = &text[start + "__AITB_PRIV_".len()..];
            let end = tail.find("__")?;
            Some(text[start..start + "__AITB_PRIV_".len() + end + 2].to_string())
        }
        Value::Array(items) => items.iter().find_map(find_privacy_placeholder),
        Value::Object(map) => map.values().find_map(find_privacy_placeholder),
        _ => None,
    }
}

#[tokio::test]
async fn same_protocol_compressed_stream_is_forwarded_byte_identically() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let plaintext = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_gzip\"}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_gzip\",",
        "\"status\":\"completed\",\"output\":[],",
        "\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n"
    );
    let compressed = gzip(plaintext.as_bytes());
    let expected = compressed.clone();
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut socket, "/v1/responses").await;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "gzip")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({"role": "user", "content": "ping"})]);
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_encoding = response
        .headers()
        .get("content-encoding")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert_eq!(content_encoding.as_deref(), Some("gzip"));
    // Byte identity also proves the writer appended no plaintext error event:
    // that would corrupt the compressed payload the client is decoding.
    assert_eq!(
        bytes.as_ref(),
        expected.as_slice(),
        "the compressed SSE body must pass through unchanged"
    );
}

/// With privacy enabled the body must be decoded before restoration: parsing
/// gzip as UTF-8 used to fail the stream, and skipping restoration would leak
/// the request-side placeholder to the client.
#[tokio::test]
async fn privacy_restores_a_gzip_compressed_sse_stream() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format_with_privacy(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let request = read_mock_request(&mut socket, "/v1/responses").await;
        assert!(
            !request.to_string().contains("alice@example.com"),
            "the upstream request must be redacted: {request}"
        );
        let placeholder =
            find_privacy_placeholder(&request).expect("redacted request carries a placeholder");
        let plaintext = [
            json!({"type":"response.created","response":{"id":"resp_privacy_gzip"}}),
            json!({
                "type":"response.output_text.delta",
                "delta": format!("mail {placeholder}"),
                "item_id":"msg_1","output_index":0,"content_index":0
            }),
            json!({
                "type":"response.completed",
                "response":{
                    "id":"resp_privacy_gzip","status":"completed","output":[],
                    "usage":{"input_tokens":3,"output_tokens":1}
                }
            }),
        ]
        .into_iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect::<String>();
        let compressed = gzip(plaintext.as_bytes());
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "gzip")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({
        "role": "user",
        "content": "send it to alice@example.com"
    })]);
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_encoding = response.headers().get("content-encoding").cloned();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        content_encoding.is_none(),
        "the restored stream is plaintext, so the entity header must be gone"
    );
    let text = String::from_utf8(bytes.to_vec()).expect("restored SSE is UTF-8");
    assert!(
        text.contains("mail alice@example.com"),
        "the placeholder must be restored before forwarding: {text}"
    );
    assert!(
        !text.contains("__AITB_PRIV_"),
        "no unresolved placeholder may reach the client: {text}"
    );
    assert!(
        text.contains("response.completed"),
        "the decoded stream must keep its terminal event: {text}"
    );
}

/// A gzip trailer is the only integrity check for the member. If it is corrupt
/// the decoder must fail the stream; the gateway then renders its protocol
/// error event instead of ending the chunked body as if the member completed.
#[tokio::test]
async fn privacy_gzip_corrupt_trailer_renders_a_stream_error() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format_with_privacy(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let request = read_mock_request(&mut socket, "/v1/responses").await;
        let placeholder =
            find_privacy_placeholder(&request).expect("redacted request carries a placeholder");
        let plaintext = format!(
            "data: {}\n\n",
            json!({
                "type":"response.output_text.delta",
                "delta": format!("mail {placeholder}"),
                "item_id":"msg_1","output_index":0,"content_index":0
            })
        );
        let mut compressed = gzip(plaintext.as_bytes());
        let crc_offset = compressed.len() - 8;
        compressed[crc_offset] ^= 0xff;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "gzip")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({
        "role": "user",
        "content": "send it to alice@example.com"
    })]);
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_encoding = response.headers().get("content-encoding").cloned();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(content_encoding.is_none());
    let text = String::from_utf8(bytes.to_vec()).expect("restored stream is UTF-8");
    assert!(
        text.contains("mail alice@example.com"),
        "frames decoded before the trailer check still reach the client: {text}"
    );
    assert!(
        text.contains("event: response.failed"),
        "a corrupt trailer must not look like a clean end of stream: {text}"
    );
    assert!(
        text.contains("privacy_restore_failed"),
        "the client must see the privacy restore failure category: {text}"
    );
    assert!(
        text.contains("gzip trailer crc mismatch"),
        "the failure detail must reach the client: {text}"
    );
}

/// Privacy restoration has no streaming decoder for this coding, so the turn
/// must fail explicitly instead of passing compressed bytes through (which
/// would leak the request-side placeholder) or parsing them as UTF-8.
#[tokio::test]
async fn privacy_rejects_an_undecodable_compressed_stream_before_the_first_byte() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format_with_privacy(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let compressed = zstd::stream::encode_all(
        std::io::Cursor::new(
            b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_zstd\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n",
        ),
        0,
    )
    .unwrap();
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut socket, "/v1/responses").await;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "zstd")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({
        "role": "user",
        "content": "send it to alice@example.com"
    })]);
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_encoding = response.headers().get("content-encoding").cloned();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 502, "{}", String::from_utf8_lossy(&bytes));
    assert!(content_encoding.is_none());
    let text = String::from_utf8(bytes.to_vec()).expect("the failure body is plaintext JSON");
    assert!(
        text.contains("upstream_stream_first_chunk_failed"),
        "{text}"
    );
    assert!(
        text.contains("privacy_stream_content_encoding_unsupported"),
        "the client must see the coding limitation: {text}"
    );
}

fn only_recorded_detail(gateway: &RunningGateway) -> GatewayRequestLogDetail {
    for _ in 0..100 {
        let summaries = request_log::list_request_logs(
            &gateway.paths(),
            ProxyGatewayRequestLogListInput { limit: Some(10) },
        )
        .expect("list request logs");
        if let Some(trace_id) = summaries.first().map(|summary| summary.trace_id.clone()) {
            if let Some(detail) = request_log::get_request_log_detail(&gateway.paths(), &trace_id)
                .expect("read request log")
            {
                return detail;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("one recorded request with a JSONL detail");
}

/// A gzip stream is the one coding the text paths can decode incrementally, so
/// a cross-protocol route converts it instead of failing closed.
#[tokio::test]
async fn cross_protocol_gzip_compressed_stream_is_converted_after_decompression() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "anthropic",
    );
    let plaintext = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_gzip\",",
        "\"model\":\"claude-test\",\"usage\":{\"input_tokens\":3,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,",
        "\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,",
        "\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello from gzip\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},",
        "\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );
    let compressed = gzip(plaintext.as_bytes());
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut socket, "/v1/messages").await;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "gzip")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({"role": "user", "content": "ping"})]);
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_encoding = response.headers().get("content-encoding").cloned();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        content_encoding.is_none(),
        "the converted stream is plaintext, so the entity header must be gone"
    );
    let text = String::from_utf8(bytes.to_vec()).expect("converted SSE is UTF-8");
    assert!(
        text.contains("Hello from gzip"),
        "the decoded text must survive conversion: {text}"
    );
    assert!(
        text.contains("response.completed"),
        "the converted stream must keep a Responses terminal event: {text}"
    );
    let detail = only_recorded_detail(&gateway);
    let upstream_snapshot = detail
        .upstream_response_body
        .as_deref()
        .expect("cross-protocol gzip stream must record plaintext upstream snapshot");
    assert!(
        upstream_snapshot.contains("Hello from gzip")
            && upstream_snapshot.contains("event: message_start"),
        "upstream_response_body must capture decoded plaintext SSE rather than raw gzip bytes: {upstream_snapshot:?}"
    );
}

/// Codings other than gzip have no streaming decoder, so a route that must
/// convert fails closed before the first byte reaches the client.
#[tokio::test]
async fn cross_protocol_compressed_stream_fails_closed_before_the_first_byte() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "anthropic",
    );
    let compressed = zstd::stream::encode_all(
        std::io::Cursor::new(
            b"event: message_start\ndata: {\"type\":\"message_start\"}\n\n",
        ),
        0,
    )
    .unwrap();
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut socket, "/v1/messages").await;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "zstd")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({"role": "user", "content": "ping"})]);
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_encoding = response.headers().get("content-encoding").cloned();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    // The failure is known before the first byte reaches the client, so it is
    // reported as a pre-stream 502 instead of an SSE event — the same contract
    // every other first-chunk failure follows.
    assert_eq!(status, 502, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        content_encoding.is_none(),
        "the fail-closed body is plaintext, so the entity header must be gone"
    );
    let text = String::from_utf8(bytes.to_vec()).expect("the failure body is plaintext JSON");
    assert!(
        text.contains("upstream_stream_first_chunk_failed"),
        "{text}"
    );
    assert!(
        text.contains("cross-protocol conversion requires identity or gzip encoding"),
        "{text}"
    );
}

#[tokio::test]
async fn compressed_sse_for_a_non_streaming_client_is_aggregated_after_decompression() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_chat",
    );
    let plaintext = concat!(
        "data: {\"id\":\"chatcmpl_gzip\",\"object\":\"chat.completion.chunk\",\"created\":1,",
        "\"model\":\"fixture-model\",\"choices\":[{\"index\":0,",
        "\"delta\":{\"role\":\"assistant\",\"content\":\"Hello from gzip\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl_gzip\",\"object\":\"chat.completion.chunk\",\"created\":1,",
        "\"model\":\"fixture-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],",
        "\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
        "data: [DONE]\n\n"
    );
    let compressed = gzip(plaintext.as_bytes());
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut socket, "/v1/chat/completions").await;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "gzip")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let request = responses_request(vec![json!({"role": "user", "content": "ping"})]);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let content_encoding = response.headers().get("content-encoding").cloned();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 200);
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    assert!(
        content_encoding.is_none(),
        "the aggregated body is plaintext JSON, so the entity header must be gone"
    );
    let body: serde_json::Value =
        serde_json::from_slice(&bytes).expect("aggregated body must be JSON");
    assert_eq!(body["status"], "completed", "{body}");
    assert!(
        body.to_string().contains("Hello from gzip"),
        "the decompressed summary must survive aggregation: {body}"
    );
    assert_eq!(body["usage"]["input_tokens"], 10, "{body}");
    assert_eq!(body["usage"]["output_tokens"], 5, "{body}");
}

/// Codex remote-compaction passthrough reads the upstream SSE reply before
/// deciding whether it is a native `compaction` item; a compressed reply must
/// be decoded first or the item is lost and the gateway retries with its own
/// summary request.
#[tokio::test]
async fn compressed_sse_native_compaction_passthrough_survives_decompression() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "openai_responses",
    );
    let plaintext = concat!(
        "event: response.output_item.added\n",
        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"compaction\",",
        "\"encrypted_content\":\"gAAAAABq-cipher\"}}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_native\",",
        "\"status\":\"completed\",\"output\":[{\"type\":\"compaction\",",
        "\"encrypted_content\":\"gAAAAABq-cipher\"}],",
        "\"usage\":{\"input_tokens\":21,\"output_tokens\":9}}}\n\n"
    );
    let compressed = gzip(plaintext.as_bytes());
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let _ = read_mock_request(&mut socket, "/v1/responses").await;
        write_mock_reply_with_headers(
            &mut socket,
            200,
            &[("Content-Encoding", "gzip")],
            &compressed,
            true,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let mut request = responses_request(vec![json!({
        "type": "message",
        "role": "user",
        "content": [{"type": "input_text", "text": "compact the session"}]
    })]);
    request["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "compaction_trigger"}));
    request["stream"] = json!(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    upstream.await.unwrap();

    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        text.contains("\"type\":\"compaction\""),
        "the native compaction item must survive the passthrough: {text}"
    );
}
