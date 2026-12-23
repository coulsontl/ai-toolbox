//! The one-shot retry for a summarization turn whose `tool_choice` was
//! rejected by a third-party Responses gateway.

use super::super::compat::codex_remote_compaction::RemoteCompactionCompat;
use super::super::compat::provider_kind::ProviderBodyCompat;
use super::super::providers::UpstreamProvider;
use super::super::upstream::GatewayForwardError;
use crate::coding::proxy_gateway::model_health::GatewayFailureKind;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use serde_json::Value;

/// Some third-party Responses gateways reject a summarization turn's
/// `tool_choice: "none"` with a bare HTTP 400 ("Invalid request"). Dropping the
/// field and retrying once is what cc-switch does
/// (`compaction_retry_without_tool_choice`, measured against Kimi For Coding);
/// the tool inventory itself must stay for the replayed call history.
pub(in crate::coding::proxy_gateway::runtime) fn should_attempt_compaction_tool_choice_rectifier(
    remote_compaction: RemoteCompactionCompat,
    provider: &UpstreamProvider,
    status_code: u16,
) -> bool {
    remote_compaction.is_summarize()
        && provider.target_protocol == AiProtocol::OpenAiResponses
        && ProviderBodyCompat::from_provider_meta(Some(&provider.meta), provider.target_protocol)
            != Some(ProviderBodyCompat::CodexOfficial)
        && status_code == 400
}

/// The retry body for a summary turn whose `tool_choice: "none"` was rejected.
/// Only that field is removed: the tool inventory stays, and the summary
/// instructions are already in place.
pub(in crate::coding::proxy_gateway::runtime) fn build_compaction_tool_choice_retry_body(
    body: &[u8],
) -> Result<Option<Vec<u8>>, GatewayForwardError> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    // Only a request that actually declares callable tools (top-level `tools`
    // or an `input[]` tool carrier) was given the forced `tool_choice: "none"`
    // by the summarizer shape; anything else is not this rectifier's request.
    if !super::super::compat::codex_responses::request_has_tools(&value) {
        return Ok(None);
    }
    let Some(object) = value.as_object_mut() else {
        return Ok(None);
    };
    if object.get("tool_choice").and_then(Value::as_str) != Some("none") {
        return Ok(None);
    }
    object.remove("tool_choice");
    serde_json::to_vec(&value)
        .map(Some)
        .map_err(|error| GatewayForwardError {
            message: format!("Failed to serialize compaction tool_choice retry body: {error}"),
            kind: GatewayFailureKind::GatewayParse,
            upstream_request_body: None,
            upstream_response_body: None,
            upstream_response_body_bytes: 0,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn retry_value(body: &Value) -> Option<Value> {
        let bytes = serde_json::to_vec(body).unwrap();
        build_compaction_tool_choice_retry_body(&bytes)
            .unwrap()
            .map(|retried| serde_json::from_slice(&retried).unwrap())
    }

    #[test]
    fn retry_drops_tool_choice_when_top_level_tools_are_declared() {
        let request = json!({
            "tools": [{ "type": "function", "name": "shell" }],
            "tool_choice": "none",
            "parallel_tool_calls": true,
            "input": [],
        });
        let retried = retry_value(&request).expect("retry expected");
        assert!(retried.get("tool_choice").is_none());
        assert_eq!(retried["tools"], request["tools"]);
        assert_eq!(retried["parallel_tool_calls"], json!(true));
    }

    #[test]
    fn retry_drops_tool_choice_when_input_carries_tools() {
        for carrier in ["additional_tools", "tool_search_output"] {
            let request = json!({
                "input": [
                    { "type": "message", "role": "user", "content": "hi" },
                    {
                        "type": carrier,
                        "tools": [{ "type": "custom", "name": "exec" }],
                    },
                ],
                "tool_choice": "none",
            });
            let retried = retry_value(&request).expect("retry expected");
            assert!(retried.get("tool_choice").is_none(), "{carrier}");
            assert_eq!(retried["input"][1], request["input"][1], "{carrier}");
        }
    }

    #[test]
    fn retry_is_refused_when_no_callable_tools_are_declared() {
        for request in [
            json!({
                "input": [{ "type": "message", "role": "user", "content": "hi" }],
                "tool_choice": "none",
            }),
            json!({
                "tools": [],
                "input": [],
                "tool_choice": "none",
            }),
            json!({
                "input": [{ "type": "additional_tools", "tools": [] }],
                "tool_choice": "none",
            }),
            json!({
                "input": [{ "type": "additional_tools", "tools": [{ "name": "x" }] }],
                "tool_choice": "auto",
            }),
        ] {
            assert!(retry_value(&request).is_none(), "must refuse {request}");
        }
        assert!(build_compaction_tool_choice_retry_body(b"not-json")
            .unwrap()
            .is_none());
    }
}
