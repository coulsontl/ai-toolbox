//! Codex tool closure over the real HTTP route with an Anthropic upstream.
//!
//! These tests complement the transformer unit tests: they prove the
//! request-scoped `CodexToolContext` survives the runtime request path, the
//! wrapped tools are the ones actually sent to `/v1/messages`, and both JSON
//! and SSE replies are restored to native Responses tool items for Codex.

use super::support::*;
use ai_toolbox_lib::coding::proxy_gateway::request_log;
use ai_toolbox_lib::coding::proxy_gateway::types::{
    GatewayRequestLogDetail, ProxyGatewayRequestLogListInput,
};
use ai_toolbox_lib::http_client;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

async fn accept_upstream(listener: &TcpListener) -> TcpStream {
    tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .expect("gateway must send an upstream request")
        .unwrap()
        .0
}

fn mixed_request(stream: bool) -> Value {
    json!({
        "model": "fixture-model",
        "stream": stream,
        "tools": [
            {
                "type": "function",
                "name": "shell",
                "description": "Run a shell command",
                "parameters": {
                    "type": "object",
                    "properties": {"cmd": {"type": "string"}},
                    "required": ["cmd"]
                }
            },
            {
                "type": "custom",
                "name": "apply_patch",
                "description": "Apply a patch.",
                "format": {
                    "type": "grammar",
                    "syntax": "lark",
                    "definition": "start: patch"
                }
            },
            {"type": "tool_search"},
            {
                "type": "namespace",
                "name": "mcp__paseo",
                "tools": [
                    {
                        "type": "function",
                        "name": "list_profiles",
                        "description": "List profiles",
                        "parameters": {"type": "object"}
                    },
                    {
                        "type": "custom",
                        "name": "write_file",
                        "description": "Write a file",
                        "format": {
                            "type": "grammar",
                            "syntax": "lark",
                            "definition": "start: /.+/"
                        }
                    }
                ]
            },
            {"type": "web_search"}
        ],
        "tool_choice": {"type": "custom", "name": "apply_patch"},
        "input": [
            {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "find a tool and use it"}]
            },
            {
                "type": "tool_search_call",
                "call_id": "call_search_1",
                "status": "completed",
                "execution": "client",
                "arguments": {"query": "paseo", "limit": 5}
            },
            {
                "type": "tool_search_output",
                "call_id": "call_search_1",
                "status": "completed",
                "execution": "client",
                "tools": [{
                    "type": "namespace",
                    "name": "mcp__loaded",
                    "tools": [{
                        "type": "function",
                        "name": "search",
                        "description": "Search loaded tools",
                        "parameters": {"type": "object"}
                    }]
                }]
            },
            {
                "type": "custom_tool_call",
                "call_id": "call_patch_1",
                "name": "apply_patch",
                "input": "*** Begin Patch\n*** End Patch"
            },
            {
                "type": "custom_tool_call_output",
                "call_id": "call_patch_1",
                "output": "patch applied"
            }
        ]
    })
}

fn forwarded_tool_names(forwarded: &Value) -> Vec<&str> {
    forwarded["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

fn anthropic_tool_reply() -> Value {
    json!({
        "id": "msg_tools",
        "type": "message",
        "role": "assistant",
        "model": "fixture-model",
        "content": [
            {
                "type": "tool_use",
                "id": "toolu_search",
                "name": "tool_search",
                "input": {"query": "paseo", "limit": 2}
            },
            {
                "type": "tool_use",
                "id": "toolu_patch",
                "name": "apply_patch",
                "input": {"input": "*** Begin Patch\n*** End Patch"}
            },
            {
                "type": "tool_use",
                "id": "toolu_write",
                "name": "mcp__paseo__write_file",
                "input": {"input": "file body"}
            },
            {
                "type": "tool_use",
                "id": "toolu_profiles",
                "name": "mcp__paseo__list_profiles",
                "input": {}
            }
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 10, "output_tokens": 5}
    })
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
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("one recorded request with a JSONL detail");
}

#[tokio::test]
async fn responses_to_anthropic_json_keeps_codex_tools_and_restores_calls() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "anthropic",
    );

    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let forwarded = read_mock_request(&mut socket, "/v1/messages").await;
        let names = forwarded_tool_names(&forwarded);
        for expected in [
            "shell",
            "apply_patch",
            "tool_search",
            "mcp__paseo__list_profiles",
            "mcp__paseo__write_file",
            "mcp__loaded__search",
        ] {
            assert!(
                names.contains(&expected),
                "missing forwarded tool {expected}: {names:?}"
            );
        }
        assert!(
            !names.contains(&"web_search"),
            "hosted tools must not be sent to Anthropic: {names:?}"
        );
        assert_eq!(forwarded["tool_choice"]["name"], "apply_patch");

        let messages = forwarded["messages"].as_array().expect("messages");
        let tool_use_names = messages
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter(|part| part["type"] == "tool_use")
            .filter_map(|part| part["name"].as_str())
            .collect::<Vec<_>>();
        assert!(tool_use_names.contains(&"tool_search"));
        assert!(tool_use_names.contains(&"apply_patch"));
        let tool_results = messages
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter(|part| part["type"] == "tool_result")
            .collect::<Vec<_>>();
        assert_eq!(tool_results.len(), 2);
        assert!(tool_results
            .iter()
            .any(|part| part["content"].to_string().contains("mcp__loaded")));

        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&anthropic_tool_reply()).unwrap(),
            false,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&mixed_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let response: Value = response.json().await.unwrap();
    upstream.await.unwrap();

    let output = response["output"].as_array().expect("responses output");
    let item = |call_id: &str| {
        output
            .iter()
            .find(|item| item["call_id"] == call_id)
            .unwrap_or_else(|| panic!("missing output item {call_id}: {output:?}"))
    };

    let search = item("toolu_search");
    assert_eq!(search["type"], "tool_search_call");
    assert_eq!(search["execution"], "client");
    assert_eq!(search["status"], "completed");

    let patch = item("toolu_patch");
    assert_eq!(patch["type"], "custom_tool_call");
    assert_eq!(patch["input"], "*** Begin Patch\n*** End Patch");

    let write = item("toolu_write");
    assert_eq!(write["type"], "custom_tool_call");
    assert_eq!(write["namespace"], "mcp__paseo");

    let profiles = item("toolu_profiles");
    assert_eq!(profiles["type"], "function_call");
    assert_eq!(profiles["namespace"], "mcp__paseo");

    let detail = only_recorded_detail(&gateway);
    assert!(
        detail.rewrites.iter().any(|rewrite| {
            rewrite.kind == "native_tool_filtered"
                && rewrite.detail.as_deref() == Some("web_search")
        }),
        "filtered hosted tool must remain observable: {:?}",
        detail.rewrites
    );
}

#[tokio::test]
async fn responses_to_anthropic_function_only_long_name_roundtrips() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "anthropic",
    );

    let long_name = format!("long_{}", "x".repeat(80));
    let request_long_name = long_name.clone();
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let forwarded = read_mock_request(&mut socket, "/v1/messages").await;
        let names = forwarded_tool_names(&forwarded);
        assert_eq!(names.len(), 1, "one forwarded function: {names:?}");
        let wire_name = names[0];
        assert!(wire_name.len() <= 64, "Anthropic caps tool names at 64");
        assert_ne!(wire_name, request_long_name);
        assert_eq!(forwarded["tool_choice"]["name"], wire_name);

        let reply = json!({
            "id": "msg_long",
            "type": "message",
            "role": "assistant",
            "model": "fixture-model",
            "content": [{
                "type": "tool_use",
                "id": "toolu_long",
                "name": wire_name,
                "input": {"value": 7}
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 3, "output_tokens": 1}
        });
        write_mock_reply(
            &mut socket,
            200,
            &serde_json::to_vec(&reply).unwrap(),
            false,
        )
        .await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "tools": [{
                "type": "function",
                "name": long_name,
                "description": "A very long tool name",
                "parameters": {
                    "type": "object",
                    "properties": {"value": {"type": "integer"}}
                }
            }],
            "tool_choice": {"type": "function", "name": long_name},
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": "call the long tool"}]
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let response: Value = response.json().await.unwrap();
    upstream.await.unwrap();

    let output = response["output"].as_array().expect("responses output");
    assert_eq!(output[0]["type"], "function_call");
    assert_eq!(output[0]["name"], long_name);
    assert_eq!(output[0]["call_id"], "toolu_long");
    assert_eq!(output[0]["arguments"], "{\"value\":7}");
}

#[tokio::test]
async fn responses_to_anthropic_empty_tools_wraps_custom_tool_call_as_object() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Disabled,
        "anthropic",
    );

    let patch =
        "*** Begin Patch\n*** Update File: main.py\n@@\n-print(1)\n+print(2)\n*** End Patch";
    let reply_text = "Summary from the mocked Anthropic upstream.";
    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let forwarded = read_mock_request(&mut socket, "/v1/messages").await;
        assert!(
            forwarded.get("tools").is_none(),
            "empty tools must not be declared upstream: {forwarded}"
        );
        let tool_uses = forwarded["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .filter_map(|message| message["content"].as_array())
            .flatten()
            .filter(|block| block["type"] == "tool_use")
            .collect::<Vec<_>>();
        assert_eq!(tool_uses.len(), 1, "{forwarded}");
        assert_eq!(tool_uses[0]["name"], "apply_patch");
        assert!(
            tool_uses[0]["input"].is_object(),
            "Anthropic tool_use.input must be an object: {}",
            tool_uses[0]
        );
        assert_eq!(tool_uses[0]["input"], json!({"input": patch}));

        let reply = json!({
            "id": "msg_empty_tools",
            "type": "message",
            "role": "assistant",
            "model": "fixture-model",
            "content": [{"type": "text", "text": reply_text}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });
        write_mock_reply(&mut socket, 200, &serde_json::to_vec(&reply).unwrap(), false).await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let response = client
        .post(&gateway.url)
        .json(&json!({
            "model": "fixture-model",
            "stream": false,
            "tools": [],
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "fix main.py"}]
                },
                {
                    "type": "custom_tool_call",
                    "call_id": "call_patch",
                    "name": "apply_patch",
                    "input": patch
                },
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_patch",
                    "output": "patch applied"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": [{
                        "type": "input_text",
                        "text": "Produce the continuation summary now."
                    }]
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    upstream.await.unwrap();
    assert_eq!(status, 200, "{body}");

    let text = body["output"]
        .as_array()
        .expect("responses output")
        .iter()
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>();
    assert!(
        text.contains(&reply_text),
        "response text must reach Codex: {body}"
    );
}

#[tokio::test]
async fn responses_to_anthropic_sse_restores_codex_items() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let upstream_url = format!("http://{}", listener.local_addr().unwrap());
    let gateway = RunningGateway::new_for_api_format(
        &upstream_url,
        "custom",
        BodyLogging::Enabled,
        "anthropic",
    );

    let upstream = tokio::spawn(async move {
        let mut socket = accept_upstream(&listener).await;
        let forwarded = read_mock_request(&mut socket, "/v1/messages").await;
        let names = forwarded_tool_names(&forwarded);
        assert!(names.contains(&"tool_search"));
        assert!(names.contains(&"apply_patch"));

        let wire = [
            "event: message_start\n",
            r#"data: {"type":"message_start","message":{"id":"msg_stream","model":"fixture-model","usage":{"input_tokens":9,"output_tokens":0}}}"#,
            "\n\n",
            "event: content_block_start\n",
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_search","name":"tool_search","input":{}}}"#,
            "\n\n",
            "event: content_block_delta\n",
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"paseo\",\"limit\":2}"}}"#,
            "\n\n",
            "event: content_block_stop\n",
            r#"data: {"type":"content_block_stop","index":0}"#,
            "\n\n",
            "event: content_block_start\n",
            r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_patch","name":"apply_patch","input":{"input":"*** Begin Patch\n*** End Patch"}}}"#,
            "\n\n",
            "event: content_block_stop\n",
            r#"data: {"type":"content_block_stop","index":1}"#,
            "\n\n",
            "event: message_delta\n",
            r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":4}}"#,
            "\n\n",
            "event: message_stop\n",
            r#"data: {"type":"message_stop"}"#,
            "\n\n",
        ]
        .concat();
        write_mock_reply(&mut socket, 200, wire.as_bytes(), true).await;
    });

    let client = http_client::create_client_no_proxy(10).unwrap();
    let request = mixed_request(true);
    let response = client
        .post(&gateway.url)
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    upstream.await.unwrap();

    let values = body
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .collect::<Vec<_>>();
    let done_items = values
        .iter()
        .filter(|value| value["type"] == "response.output_item.done")
        .map(|value| value["item"].clone())
        .collect::<Vec<_>>();
    let item = |call_id: &str| {
        done_items
            .iter()
            .find(|item| item["call_id"] == call_id)
            .unwrap_or_else(|| panic!("missing done item {call_id}: {done_items:?}"))
    };

    let search = item("toolu_search");
    assert_eq!(search["type"], "tool_search_call");
    assert_eq!(search["execution"], "client");
    assert_eq!(search["arguments"], json!({"query": "paseo", "limit": 2}));

    let patch = item("toolu_patch");
    assert_eq!(patch["type"], "custom_tool_call");
    assert_eq!(patch["input"], "*** Begin Patch\n*** End Patch");

    assert!(values.iter().any(|value| {
        value["type"] == "response.custom_tool_call_input.done"
            && value["input"] == "*** Begin Patch\n*** End Patch"
    }));
    assert_eq!(
        values
            .iter()
            .filter(|value| value["type"] == "response.completed")
            .count(),
        1
    );

    let completed = values
        .iter()
        .find(|value| value["type"] == "response.completed")
        .expect("response.completed");
    let completed_output = completed["response"]["output"]
        .as_array()
        .expect("completed output");
    assert!(completed_output
        .iter()
        .any(|item| item["type"] == "tool_search_call" && item["status"] == "completed"));
    assert!(completed_output
        .iter()
        .any(|item| item["type"] == "custom_tool_call" && item["name"] == "apply_patch"));
}
