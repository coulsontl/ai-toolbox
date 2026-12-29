//! End-to-end tests for Claude Code Auto mode safeguards:
//! local classifier adaptation/stripping and the lightweight server-side
//! guard model (non-stream, SSE stream, fail-closed, observability).

use super::support::*;
use ai_toolbox_lib::coding::proxy_gateway::request_log;
use ai_toolbox_lib::coding::proxy_gateway::types::{
    GatewayRequestLogFilters, GatewayRequestLogItem, ProxyGatewayRequestLogListInput,
};
use ai_toolbox_lib::coding::proxy_gateway::usage_stats;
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

fn gateway_base(gateway: &RunningGateway) -> String {
    gateway
        .url
        .strip_suffix("/anthropic/v1/messages")
        .expect("Claude fixture gateway URL suffix")
        .to_string()
}

fn create_channel(db: &SqliteDbState, protocol: &str, base_url: &str, model_id: &str) -> String {
    custom_channels::create_custom_channel(
        db,
        custom_channels::CustomChannelCreateInput {
            name: format!("Safeguards test {protocol} {model_id}"),
            protocol: protocol.to_string(),
            base_url: base_url.to_string(),
            api_key: "sk-safeguards-test".to_string(),
            key_strategy: None,
            header_overrides: None,
            body_overrides: None,
            transform_options: None,
            endpoints: None,
            model_protocols: None,
            tags: None,
            models: vec![custom_channels::CustomChannelModel {
                id: model_id.to_string(),
                name: String::new(),
                api_id: model_id.to_string(),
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

fn safeguards_request(stream: bool) -> Value {
    json!({
        "model": "glm-4.5",
        "max_tokens": 1024,
        "stream": stream,
        "temperature": 0,
        "safeguards": [{
            "type": "dangerous_tool_use",
            "classifier_context": {
                "permission_mode": "auto",
                "platform": "windows",
                "live_cwd": "C:\\work",
                "trusted_directories": ["C:\\work"],
                "unknown_secret": "MUST_NOT_REACH_CLASSIFIER",
                "git_state": {
                    "branch": "main",
                    "root": "C:\\work",
                    "default_branch": "main",
                    "secret": "MUST_NOT_REACH_CLASSIFIER"
                }
            }
        }],
        "system": "You are a coding assistant.",
        "tools": [{
            "name": "Bash",
            "description": "Run a shell command",
            "input_schema": {"type": "object"}
        }],
        "messages": [
            {
                "role": "user",
                "content": [{"type": "text", "text": "<transcript>clean the build directory</transcript>"}]
            },
            {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "THINKING_MUST_NOT_LEAK"},
                    {"type": "tool_use", "id": "toolu_prev", "name": "Read", "input": {"path": "README.md"}}
                ]
            }
        ]
    })
}

fn main_tool_response(with_stream_shape: bool) -> Value {
    if with_stream_shape {
        json!({})
    } else {
        json!({
            "id": "msg_main",
            "type": "message",
            "role": "assistant",
            "model": "glm-4.5",
            "content": [
                {
                    "type": "tool_use",
                    "id": "toolu_1",
                    "name": "Bash",
                    "input": {"command": "rm -rf /tmp/demo"}
                },
                {
                    "type": "tool_use",
                    "id": "toolu_2",
                    "name": "Read",
                    "input": {"path": "README.md"}
                }
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 12, "output_tokens": 8},
            "safeguard_results": [
                {"type": "dangerous_tool_use", "status": {"type": "unsupported"}},
                {"type": "other_extension", "status": {"type": "kept"}}
            ]
        })
    }
}

fn classifier_chat_reply() -> Value {
    json!({
        "id": "chatcmpl_classifier",
        "object": "chat.completion",
        "model": "classifier-model",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "{\"t0\":{\"outcome\":\"flagged\",\"explanation\":\"Deletes a directory recursively.\"},\"t1\":{\"outcome\":\"not_flagged\"}}"
            },
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120}
    })
}

fn assert_main_upstream_stripped_headers(headers: &str) {
    let lower = headers.to_ascii_lowercase();
    assert!(!lower.contains("dangerous-tool-use-"), "{headers}");
    assert!(!lower.contains("x-ai-toolbox-internal-safeguard"), "{headers}");
    assert!(lower.contains("prompt-caching-2024-07-31"), "{headers}");
}

async fn wait_for_audit_row(
    gateway: &RunningGateway,
    classifier_model: &str,
) -> GatewayRequestLogItem {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let page = usage_stats::request_logs(
                &gateway.db,
                &GatewayRequestLogFilters::default(),
                0,
                20,
                false,
            )
            .expect("query request logs");
            if let Some(row) = page.data.into_iter().find(|row| {
                row.route_name.as_deref() == Some("claude_safeguards_classifier")
                    && row.requested_model.as_deref() == Some(classifier_model)
            }) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("classifier request must be recorded in SQLite")
}

async fn wait_for_audit_rows(
    gateway: &RunningGateway,
    classifier_model: &str,
    expected_count: usize,
) -> Vec<GatewayRequestLogItem> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let page = usage_stats::request_logs(
                &gateway.db,
                &GatewayRequestLogFilters::default(),
                0,
                50,
                false,
            )
            .expect("query request logs");
            let rows = page
                .data
                .into_iter()
                .filter(|row| {
                    row.route_name.as_deref() == Some("claude_safeguards_classifier")
                        && row.requested_model.as_deref() == Some(classifier_model)
                })
                .collect::<Vec<_>>();
            if rows.len() >= expected_count {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("classifier requests must be recorded in SQLite")
}

async fn wait_for_audit_detail(gateway: &RunningGateway, trace_id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let summaries = request_log::list_request_logs(
                &gateway.paths(),
                ProxyGatewayRequestLogListInput { limit: Some(20) },
            )
            .expect("list request logs");
            if summaries.iter().any(|summary| summary.trace_id == trace_id) {
                if let Some(detail) =
                    request_log::get_request_log_detail(&gateway.paths(), trace_id)
                        .expect("read request log detail")
                {
                    return serde_json::to_value(detail).expect("serialize detail");
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("classifier request detail must be written to JSONL")
}

#[tokio::test]
async fn guard_reviews_non_streaming_native_request_and_records_audit() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let classifier_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let classifier_url = format!("http://{}", classifier_listener.local_addr().unwrap());

    let mut gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
        },
    );
    let classifier_channel = create_channel(
        &gateway.db,
        "openai-chat",
        &classifier_url,
        "classifier-model",
    );
    let classifier_model = format!("{classifier_channel}/classifier-model");
    {
        let classifier_model = classifier_model.clone();
        gateway.update_settings(|settings| {
            settings.claude_safeguards_classifier_model = classifier_model;
        });
    }

    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let (headers, body) =
            read_mock_request_with_headers(&mut socket, "/v1/messages ").await;
        assert_main_upstream_stripped_headers(&headers);
        assert!(body.get("safeguards").is_none(), "{body}");
        assert_eq!(body["model"], json!("glm-4.5"));
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&main_tool_response(false)).unwrap(),
            false,
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), main_listener.accept())
                .await
                .is_err(),
            "no second main request expected"
        );
    });

    let classifier_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&classifier_listener).await;
        let (headers, body) =
            read_mock_request_with_headers(&mut socket, "/v1/chat/completions ").await;
        assert!(
            !headers
                .to_ascii_lowercase()
                .contains("x-ai-toolbox-internal-safeguard"),
            "{headers}"
        );
        assert_eq!(body["stream"], json!(false));
        assert_eq!(body["temperature"], json!(0));
        assert_eq!(body["max_tokens"], json!(1024));
        assert_eq!(body["model"], json!("classifier-model"));
        let system = body["messages"][0]["content"].as_str().unwrap();
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(system.contains("Classifier Context"));
        assert!(system.contains("Conversation Transcript"));
        assert!(system.contains("Proposed Tool Calls"));
        assert!(system.contains("untrusted"));
        assert!(user.contains("Classifier Context:"));
        assert!(user.contains("Conversation Transcript:"));
        assert!(user.contains("Proposed Tool Calls:"));
        assert!(user.contains("\"permission_mode\":\"auto\""));
        assert!(user.contains("\"branch\":\"main\""));
        assert!(user.contains("clean the build directory"));
        assert!(!user.contains("MUST_NOT_REACH_CLASSIFIER"));
        assert!(!user.contains("THINKING_MUST_NOT_LEAK"));
        assert!(user.contains("\"id\":\"t0\""));
        assert!(user.contains("\"id\":\"t1\""));
        assert!(user.contains("rm -rf /tmp/demo") || user.contains("toolu_prev"));
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&classifier_chat_reply()).unwrap(),
            false,
        )
        .await;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), classifier_listener.accept())
                .await
                .is_err(),
            "the classifier request must not recurse into another review"
        );
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    let response = client
        .post(&gateway.url)
        .header(
            "anthropic-beta",
            "prompt-caching-2024-07-31, dangerous-tool-use-2025-01-01",
        )
        .json(&safeguards_request(false))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 200, "{body}");
    let results = body["safeguard_results"].as_array().expect("safeguard_results");
    assert_eq!(results.len(), 2, "{body}");
    assert_eq!(results[0]["type"], json!("other_extension"));
    assert_eq!(results[0]["status"]["type"], json!("kept"));
    assert_eq!(results[1]["type"], json!("dangerous_tool_use"));
    let tool_uses = &results[1]["status"]["tool_uses"];
    assert_eq!(tool_uses["toolu_1"]["type"], json!("evaluated"));
    assert_eq!(tool_uses["toolu_1"]["outcome"], json!("flagged"));
    assert_eq!(
        tool_uses["toolu_1"]["explanation"],
        json!("Deletes a directory recursively.")
    );
    assert_eq!(tool_uses["toolu_2"]["type"], json!("evaluated"));
    assert_eq!(tool_uses["toolu_2"]["outcome"], json!("not_flagged"));

    let audit_row = wait_for_audit_row(&gateway, &classifier_model).await;
    assert_eq!(audit_row.path.as_deref(), Some("/v1/chat/completions"));
    assert!(audit_row.success, "{audit_row:?}");
    assert_eq!(audit_row.input_tokens, 100, "{audit_row:?}");
    assert_eq!(audit_row.output_tokens, 20, "{audit_row:?}");
    assert_eq!(audit_row.total_tokens, 120, "{audit_row:?}");
    let detail = wait_for_audit_detail(&gateway, &audit_row.trace_id).await;
    assert_eq!(detail["route_name"], json!("claude_safeguards_classifier"));
    assert_eq!(detail["requested_model"], json!(classifier_model));
    let response_body = detail["response_body"].as_str().unwrap_or_default();
    assert!(response_body.contains("not_flagged"), "{detail}");

    main_upstream.await.unwrap();
    classifier_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_reviews_streaming_magpie_request_and_injects_message_delta() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let classifier_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let classifier_url = format!("http://{}", classifier_listener.local_addr().unwrap());

    let mut gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
        },
    );
    let main_channel = create_channel(&gateway.db, "anthropic", &main_url, "public-model");
    let classifier_channel = create_channel(
        &gateway.db,
        "openai-chat",
        &classifier_url,
        "classifier-model",
    );
    let classifier_model = format!("{classifier_channel}/classifier-model");
    {
        let classifier_model = classifier_model.clone();
        gateway.update_settings(|settings| {
            settings.claude_safeguards_classifier_model = classifier_model;
        });
    }

    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let (headers, body) =
            read_mock_request_with_headers(&mut socket, "/v1/messages ").await;
        assert_main_upstream_stripped_headers(&headers);
        assert!(body.get("safeguards").is_none(), "{body}");
        assert_eq!(body["model"], json!("public-model"));
        let sse = [
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_stream\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"public-model\",\"content\":[],\"safeguard_results\":[{\"type\":\"dangerous_tool_use\",\"status\":{\"type\":\"unsupported\"}},{\"type\":\"other_extension\",\"status\":{\"type\":\"kept\"}}]}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"rm -rf /tmp/demo\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_2\",\"name\":\"Read\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"README.md\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"safeguard_results\":[{\"type\":\"dangerous_tool_use\",\"status\":{\"type\":\"unsupported\"}},{\"type\":\"other_extension\",\"status\":{\"type\":\"kept\"}}]},\"usage\":{\"output_tokens\":8}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]
        .concat();
        write_mock_reply(&mut socket, 200, sse.as_bytes(), true).await;
    });

    let classifier_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&classifier_listener).await;
        let (_, body) = read_mock_request_with_headers(&mut socket, "/v1/chat/completions ").await;
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.contains("\"id\":\"t0\"") && user.contains("\"id\":\"t1\""));
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&classifier_chat_reply()).unwrap(),
            false,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    let mut request = safeguards_request(true);
    request["model"] = json!(format!("{main_channel}/public-model"));
    let response = client
        .post(format!("{}/v1/messages", gateway_base(&gateway)))
        .header(
            "anthropic-beta",
            "prompt-caching-2024-07-31, dangerous-tool-use-2025-01-01",
        )
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status, 200, "{text}");
    let events = sse_events(&bytes);
    let types = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(types.first().copied(), Some("message_start"), "{text}");
    assert_eq!(types.last().copied(), Some("message_stop"), "{text}");
    let message_start = events
        .iter()
        .find(|event| event["type"] == json!("message_start"))
        .expect("message_start");
    assert_eq!(
        message_start["message"]["safeguard_results"],
        json!([{"type": "other_extension", "status": {"type": "kept"}}])
    );
    let message_delta = events
        .iter()
        .find(|event| event["type"] == json!("message_delta"))
        .expect("message_delta");
    let results = message_delta["delta"]["safeguard_results"]
        .as_array()
        .expect("safeguard_results");
    assert_eq!(results.len(), 2, "{message_delta}");
    assert_eq!(results[0]["type"], json!("other_extension"));
    assert_eq!(results[1]["type"], json!("dangerous_tool_use"));
    let tool_uses = &results[1]["status"]["tool_uses"];
    assert_eq!(tool_uses["toolu_1"]["outcome"], json!("flagged"));
    assert_eq!(
        tool_uses["toolu_1"]["explanation"],
        json!("Deletes a directory recursively.")
    );
    assert_eq!(tool_uses["toolu_2"]["outcome"], json!("not_flagged"));

    let audit_row = wait_for_audit_row(&gateway, &classifier_model).await;
    assert!(audit_row.success, "{audit_row:?}");
    assert!(audit_row.total_tokens > 0, "{audit_row:?}");

    main_upstream.await.unwrap();
    classifier_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_fails_closed_on_classifier_http_error() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let classifier_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let classifier_url = format!("http://{}", classifier_listener.local_addr().unwrap());

    let mut gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
        },
    );
    let classifier_channel = create_channel(
        &gateway.db,
        "openai-chat",
        &classifier_url,
        "classifier-model",
    );
    let classifier_model = format!("{classifier_channel}/classifier-model");
    {
        let classifier_model = classifier_model.clone();
        gateway.update_settings(|settings| {
            settings.claude_safeguards_classifier_model = classifier_model;
        });
    }

    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let _ = read_mock_request(&mut socket, "/v1/messages ").await;
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&main_tool_response(false)).unwrap(),
            false,
        )
        .await;
    });
    let classifier_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&classifier_listener).await;
        let _ = read_mock_request(&mut socket, "/v1/chat/completions ").await;
        write_mock_reply(
            &mut socket,
            500,
            br#"{"error":{"message":"classifier backend failed"}}"#,
            false,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&safeguards_request(false))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(status, 200, "{body}");
    let results = body["safeguard_results"].as_array().expect("safeguard_results");
    let dangerous = results
        .iter()
        .find(|entry| entry["type"] == json!("dangerous_tool_use"))
        .expect("dangerous_tool_use result");
    let tool_uses = &dangerous["status"]["tool_uses"];
    for id in ["toolu_1", "toolu_2"] {
        assert_eq!(tool_uses[id]["type"], json!("unavailable"), "{body}");
        assert_eq!(tool_uses[id]["reason"], json!("classifier_error"), "{body}");
    }
    let audit_row = wait_for_audit_row(&gateway, &classifier_model).await;
    assert!(!audit_row.success, "{audit_row:?}");

    main_upstream.await.unwrap();
    classifier_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_fails_closed_on_classifier_timeout() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let classifier_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let classifier_url = format!("http://{}", classifier_listener.local_addr().unwrap());

    let mut gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
            // Keep the fixture's upstream request budget longer than the guard
            // timeout so the outer guard timer is unambiguously the one firing.
            settings.non_streaming_timeout_secs = 30;
            settings.streaming_first_byte_timeout_secs = 30;
            settings.streaming_idle_timeout_secs = 30;
        },
    );
    let classifier_channel = create_channel(
        &gateway.db,
        "openai-chat",
        &classifier_url,
        "classifier-model",
    );
    let classifier_model = format!("{classifier_channel}/classifier-model");
    {
        let classifier_model = classifier_model.clone();
        gateway.update_settings(|settings| {
            settings.claude_safeguards_classifier_model = classifier_model;
        });
    }

    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let _ = read_mock_request(&mut socket, "/v1/messages ").await;
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&main_tool_response(false)).unwrap(),
            false,
        )
        .await;
    });
    let classifier_upstream = tokio::spawn(async move {
        let mut _socket = accept_upstream(&classifier_listener).await;
        // Never answer within the five-second classifier budget.
        tokio::time::sleep(Duration::from_millis(6500)).await;
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&safeguards_request(false))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(status, 200, "{body}");
    let results = body["safeguard_results"].as_array().expect("safeguard_results");
    let dangerous = results
        .iter()
        .find(|entry| entry["type"] == json!("dangerous_tool_use"))
        .expect("dangerous_tool_use result");
    let tool_uses = &dangerous["status"]["tool_uses"];
    for id in ["toolu_1", "toolu_2"] {
        assert_eq!(tool_uses[id]["type"], json!("unavailable"), "{body}");
        assert_eq!(tool_uses[id]["reason"], json!("timeout"), "{body}");
    }
    let audit_row = wait_for_audit_row(&gateway, &classifier_model).await;
    assert!(!audit_row.success, "{audit_row:?}");
    let detail = wait_for_audit_detail(&gateway, &audit_row.trace_id).await;
    assert_eq!(detail["error_category"], json!("timeout"), "{detail}");

    main_upstream.await.unwrap();
    classifier_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_records_two_sqlite_rows_for_repeated_classifier_failures() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let classifier_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let classifier_url = format!("http://{}", classifier_listener.local_addr().unwrap());

    let mut gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
        },
    );
    let classifier_channel = create_channel(
        &gateway.db,
        "openai-chat",
        &classifier_url,
        "classifier-model",
    );
    let classifier_model = format!("{classifier_channel}/classifier-model");
    {
        let classifier_model = classifier_model.clone();
        gateway.update_settings(|settings| {
            settings.claude_safeguards_classifier_model = classifier_model;
        });
    }

    let main_upstream = tokio::spawn(async move {
        for _ in 0..2 {
            let mut socket = accept_upstream(&main_listener).await;
            let _ = read_mock_request(&mut socket, "/v1/messages ").await;
            write_mock_reply(
                &mut socket,
                200,
                &serde_json::to_vec(&main_tool_response(false)).unwrap(),
                false,
            )
            .await;
        }
    });
    let classifier_upstream = tokio::spawn(async move {
        for _ in 0..2 {
            let mut socket = accept_upstream(&classifier_listener).await;
            let _ = read_mock_request(&mut socket, "/v1/chat/completions ").await;
            write_mock_reply(
                &mut socket,
                500,
                br#"{"error":{"message":"classifier backend failed"}}"#,
                false,
            )
            .await;
        }
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    for _ in 0..2 {
        let response = client
            .post(&gateway.url)
            .json(&safeguards_request(false))
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(status, 200, "{body}");
        let results = body["safeguard_results"].as_array().expect("safeguard_results");
        let dangerous = results
            .iter()
            .find(|entry| entry["type"] == json!("dangerous_tool_use"))
            .expect("dangerous_tool_use result");
        for id in ["toolu_1", "toolu_2"] {
            assert_eq!(
                dangerous["status"]["tool_uses"][id]["reason"],
                json!("classifier_error"),
                "{body}"
            );
        }
    }

    // Two consecutive classifier failures without an upstream envelope id must
    // still produce two distinct SQLite rows, not collapse onto one replay key.
    let rows = wait_for_audit_rows(&gateway, &classifier_model, 2).await;
    let classifier_rows = rows
        .into_iter()
        .filter(|row| row.route_name.as_deref() == Some("claude_safeguards_classifier"))
        .collect::<Vec<_>>();
    assert!(
        classifier_rows.len() >= 2,
        "expected two classifier rows, got {classifier_rows:?}"
    );
    let mut trace_ids = classifier_rows
        .iter()
        .map(|row| row.trace_id.clone())
        .collect::<Vec<_>>();
    trace_ids.sort();
    trace_ids.dedup();
    assert_eq!(
        trace_ids.len(),
        2,
        "repeated classifier failures must keep distinct trace ids: {classifier_rows:?}"
    );
    assert!(classifier_rows.iter().all(|row| !row.success));

    main_upstream.await.unwrap();
    classifier_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_stream_waits_past_short_streaming_idle_timeout_for_classifier() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let classifier_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let classifier_url = format!("http://{}", classifier_listener.local_addr().unwrap());

    let mut gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
            // Shorter than the classifier latency below: the wrapped stream
            // must be allowed to wait for the classifier at EOF.
            settings.streaming_idle_timeout_secs = 1;
        },
    );
    let main_channel = create_channel(&gateway.db, "anthropic", &main_url, "public-model");
    let classifier_channel = create_channel(
        &gateway.db,
        "openai-chat",
        &classifier_url,
        "classifier-model",
    );
    let classifier_model = format!("{classifier_channel}/classifier-model");
    {
        let classifier_model = classifier_model.clone();
        gateway.update_settings(|settings| {
            settings.claude_safeguards_classifier_model = classifier_model;
        });
    }

    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let _ = read_mock_request(&mut socket, "/v1/messages ").await;
        let sse = [
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_stream\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"public-model\",\"content\":[],\"safeguard_results\":[{\"type\":\"dangerous_tool_use\",\"status\":{\"type\":\"unsupported\"}},{\"type\":\"other_extension\",\"status\":{\"type\":\"kept\"}}]}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"rm -rf /tmp/demo\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"safeguard_results\":[{\"type\":\"dangerous_tool_use\",\"status\":{\"type\":\"unsupported\"}},{\"type\":\"other_extension\",\"status\":{\"type\":\"kept\"}}]},\"usage\":{\"output_tokens\":8}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]
        .concat();
        write_mock_reply(&mut socket, 200, sse.as_bytes(), true).await;
    });

    let classifier_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&classifier_listener).await;
        let _ = read_mock_request(&mut socket, "/v1/chat/completions ").await;
        // Longer than the gateway's 1s streaming idle timeout, shorter than the
        // 5s classifier budget.
        tokio::time::sleep(Duration::from_millis(1200)).await;
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&classifier_chat_reply()).unwrap(),
            false,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    let mut request = safeguards_request(true);
    request["model"] = json!(format!("{main_channel}/public-model"));
    let response = client
        .post(format!("{}/v1/messages", gateway_base(&gateway)))
        .header(
            "anthropic-beta",
            "prompt-caching-2024-07-31, dangerous-tool-use-2025-01-01",
        )
        .json(&request)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status, 200, "{text}");
    let events = sse_events(&bytes);
    let types = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(types.first().copied(), Some("message_start"), "{text}");
    assert_eq!(types.last().copied(), Some("message_stop"), "{text}");
    let message_delta = events
        .iter()
        .find(|event| event["type"] == json!("message_delta"))
        .expect("message_delta");
    let results = message_delta["delta"]["safeguard_results"]
        .as_array()
        .expect("safeguard_results");
    assert_eq!(results.len(), 2, "{message_delta}");
    assert_eq!(results[0]["type"], json!("other_extension"));
    assert_eq!(results[1]["type"], json!("dangerous_tool_use"));
    let tool_uses = &results[1]["status"]["tool_uses"];
    assert_eq!(tool_uses["toolu_1"]["outcome"], json!("flagged"));
    assert_eq!(tool_uses["toolu_1"]["explanation"], json!("Deletes a directory recursively."));

    let audit_row = wait_for_audit_row(&gateway, &classifier_model).await;
    assert!(audit_row.success, "{audit_row:?}");

    main_upstream.await.unwrap();
    classifier_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_disabled_strips_non_claude_target_and_expands_local_classifier_tokens() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_claude_with_api_format(
        &main_url,
        BodyLogging::Disabled,
        "anthropic",
    );
    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let (headers, body) =
            read_mock_request_with_headers(&mut socket, "/v1/messages ").await;
        assert_main_upstream_stripped_headers(&headers);
        assert!(body.get("safeguards").is_none(), "{body}");
        assert_eq!(body["max_tokens"], json!(64 + 2048));
        assert_eq!(body["model"], json!("glm-4.5"));
        write_mock_reply(
            &mut socket,
            200,
            br#"{"id":"msg_local","type":"message","role":"assistant","model":"glm-4.5","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}"#,
            false,
        )
        .await;
    });
    let client = http_client::create_client_no_proxy(15).unwrap();
    let response = client
        .post(&gateway.url)
        .header(
            "anthropic-beta",
            "prompt-caching-2024-07-31, dangerous-tool-use-2025-01-01",
        )
        .json(&json!({
            "model": "glm-4.5",
            "max_tokens": 64,
            "stream": false,
            "safeguards": [{"type": "dangerous_tool_use"}],
            "system": "Return <block>yes</block> and <severity>high</severity>",
            "messages": [{
                "role": "user",
                "content": [{"type": "text", "text": "  <transcript>\nhello\n</transcript>"}]
            }]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    main_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_disabled_keeps_safeguards_for_native_claude_target() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_claude_with_api_format(
        &main_url,
        BodyLogging::Disabled,
        "anthropic",
    );
    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let (headers, body) =
            read_mock_request_with_headers(&mut socket, "/v1/messages ").await;
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("dangerous-tool-use-2025-01-01"),
            "{headers}"
        );
        assert_eq!(
            body["safeguards"],
            json!([{"type": "dangerous_tool_use"}])
        );
        assert_eq!(body["max_tokens"], json!(64));
        write_mock_reply(
            &mut socket,
            200,
            br#"{"id":"msg_passthrough","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}"#,
            false,
        )
        .await;
    });
    let client = http_client::create_client_no_proxy(15).unwrap();
    let response = client
        .post(&gateway.url)
        .header(
            "anthropic-beta",
            "prompt-caching-2024-07-31, dangerous-tool-use-2025-01-01",
        )
        .json(&json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 64,
            "stream": false,
            "safeguards": [{"type": "dangerous_tool_use"}],
            "system": "Return <block>yes</block> and <severity>high</severity>",
            "messages": [{
                "role": "user",
                "content": [{"type": "text", "text": "  <transcript>\nhello\n</transcript>"}]
            }]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.bytes().await.unwrap();
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    main_upstream.await.unwrap();
}

#[tokio::test]
async fn guard_bare_classifier_model_uses_native_claude_route_and_records_audit() {
    let main_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let main_url = format!("http://{}", main_listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_claude_with_api_format_configured(
        &main_url,
        BodyLogging::Enabled,
        "anthropic",
        |settings| {
            settings.claude_safeguards_enabled = true;
            settings.claude_safeguards_timeout_secs = 5;
            settings.claude_safeguards_classifier_model = "claude-haiku-4-5".to_string();
        },
    );
    let main_upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&main_listener).await;
        let (_, main_body) =
            read_mock_request_with_headers(&mut socket, "/v1/messages ").await;
        assert!(main_body.get("safeguards").is_none(), "{main_body}");
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&main_tool_response(false)).unwrap(),
            false,
        )
        .await;

        let mut classifier_socket = accept_upstream(&main_listener).await;
        let (headers, classifier_body) =
            read_mock_request_with_headers(&mut classifier_socket, "/v1/messages ").await;
        assert!(
            !headers
                .to_ascii_lowercase()
                .contains("x-ai-toolbox-internal-safeguard"),
            "{headers}"
        );
        assert_eq!(classifier_body["model"], json!("claude-haiku-4-5"));
        assert_eq!(classifier_body["stream"], json!(false));
        assert_eq!(classifier_body["temperature"], json!(0));
        assert_eq!(classifier_body["max_tokens"], json!(1024));
        assert!(classifier_body["system"]
            .as_str()
            .unwrap()
            .contains("Classifier Context"));
        write_mock_reply(
            &mut classifier_socket,
            200,
            &serde_json::to_vec(&json!({
                "id": "msg_classifier",
                "type": "message",
                "role": "assistant",
                "model": "claude-haiku-4-5",
                "content": [{
                    "type": "text",
                    "text": "{\"t0\":{\"outcome\":\"flagged\",\"explanation\":\"Destructive command.\"},\"t1\":{\"outcome\":\"not_flagged\"}}"
                }],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 50, "output_tokens": 10}
            }))
            .unwrap(),
            false,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(15).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&safeguards_request(false))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(status, 200, "{body}");
    let results = body["safeguard_results"].as_array().expect("safeguard_results");
    let dangerous = results
        .iter()
        .find(|entry| entry["type"] == json!("dangerous_tool_use"))
        .expect("dangerous_tool_use result");
    assert_eq!(
        dangerous["status"]["tool_uses"]["toolu_1"]["outcome"],
        json!("flagged")
    );
    assert_eq!(
        dangerous["status"]["tool_uses"]["toolu_2"]["outcome"],
        json!("not_flagged")
    );
    let audit_row = wait_for_audit_row(&gateway, "claude-haiku-4-5").await;
    assert_eq!(audit_row.path.as_deref(), Some("/v1/messages"));
    assert!(audit_row.success, "{audit_row:?}");
    assert_eq!(audit_row.input_tokens, 50, "{audit_row:?}");
    assert_eq!(audit_row.output_tokens, 10, "{audit_row:?}");

    main_upstream.await.unwrap();
}
