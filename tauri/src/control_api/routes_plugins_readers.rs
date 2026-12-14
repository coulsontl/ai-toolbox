//! `/v1/plugins/readers` routes.
//!
//! `readers` is a reserved plugin namespace: it is dispatched before the
//! generic plugin `:id` arms, so `GET /v1/plugins/readers` lists readers
//! instead of looking up a plugin id.
//!
//! Every handler calls the existing `plugins_*_reader*` Tauri commands. This
//! module only verifies the HTTP request shape, validates bodies before asking
//! the desktop user for approval, and redacts the response boundary; it never
//! reads SQLite or writes a file itself.
//!
//! There is no binding namespace: enabling a plugin whose reader declares an
//! exact `(toolKey, sourceKind)` target is the routing decision.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::redact_value;
use super::routes::approve_write;
use super::ServerContext;
use crate::plugins::commands as plugin_commands;
use crate::plugins::types::ReaderProbeInput;
use crate::plugins::PluginManagerState;

const PROBE_FIELDS: [&str; 5] = ["pluginId", "readerId", "toolKey", "sourceKind", "limit"];
const RUNTIME_PROBE_FIELDS: [&str; 2] = ["runtime", "path"];

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_reader_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("readers")
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    let _ = query;
    match (
        segments.get(1).map(String::as_str),
        method,
        segments.len(),
        segments.get(2).map(String::as_str),
    ) {
        (Some("readers"), &Method::GET, 2, _) => list_readers(context).await,
        (Some("readers"), &Method::POST, 3, Some("probe")) => probe(context, body).await,
        (Some("readers"), &Method::POST, 3, Some("runtime-probe")) => {
            runtime_probe(context, body).await
        }
        _ => Err(reader_route_error(method, segments)),
    }
}

async fn list_readers(context: &ServerContext) -> ApiResult<Value> {
    let readers = plugin_commands::plugins_list_readers(manager_state(context))
        .await
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(readers)?))
}

async fn probe(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_probe_input(body)?;
    {
        let manager = manager_state(context);
        validate_probe_target(&manager, &input)?;
    }
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.reader.probe",
        format!(
            "Probe reader '{}' of plugin '{}'",
            input.reader_id, input.plugin_id
        ),
        Some(input.plugin_id.clone()),
        false,
    )
    .await?;
    let result = plugin_commands::plugins_probe_reader(manager_state(context), input)
        .await
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

/// L0 runtime probe for the settings page and `aitoolbox reader runtime-probe`.
///
/// It never persists the path and never starts a worker; it only validates the
/// request shape and forwards to the existing Tauri command.
async fn runtime_probe(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let (runtime, path) = parse_runtime_probe_input(body)?;
    let result = plugin_commands::plugins_probe_reader_runtime_path(
        manager_state(context),
        runtime,
        path,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

// ---- Request parsing --------------------------------------------------------

fn parse_probe_input(body: &Value) -> ApiResult<ReaderProbeInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Probe body must be a JSON object"))?;
    reject_unknown_fields(object, &PROBE_FIELDS, "probe")?;
    let plugin_id = required_text(object, "pluginId")?;
    let reader_id = required_text(object, "readerId")?;
    let tool_key = optional_text(object, "toolKey")?;
    let source_kind = optional_text(object, "sourceKind")?;
    if tool_key.is_some() && source_kind.is_none() {
        return Err(ApiError::bad_request(
            "'sourceKind' is required when 'toolKey' is provided",
        ));
    }
    Ok(ReaderProbeInput {
        plugin_id,
        reader_id,
        tool_key,
        source_kind,
        limit: parse_limit(object)?,
    })
}

/// `{ "runtime": "node" | "bun", "path"?: string }`.
///
/// The runtime whitelist is enforced here so an unsupported value is rejected
/// before the command runs; `path` defaults to the empty "auto-detect" string.
fn parse_runtime_probe_input(body: &Value) -> ApiResult<(String, String)> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Runtime probe body must be a JSON object"))?;
    reject_unknown_fields(object, &RUNTIME_PROBE_FIELDS, "runtime probe")?;
    let runtime = required_text(object, "runtime")?.to_ascii_lowercase();
    if runtime != "node" && runtime != "bun" {
        return Err(ApiError::bad_request(format!(
            "Unsupported reader runtime '{runtime}'; expected 'node' or 'bun'"
        )));
    }
    let path = match object.get("path") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.trim().to_string(),
        Some(_) => return Err(ApiError::bad_request("'path' must be a string")),
    };
    Ok((runtime, path))
}

/// Validate one persisted source selector with the same rule as the desktop
/// command.
fn validate_selector(value: &str, field: &str) -> ApiResult<()> {
    plugin_commands::normalize_reader_selector(value, field).map_err(ApiError::bad_request)?;
    Ok(())
}

/// Validate the optional `(toolKey, sourceKind)` of a probe before approval.
///
/// Uses the same authoritative gate as the desktop command: the selectors must
/// be well-formed, the host must support the target, the plugin must be
/// installed and enabled, and its reader must declare the exact target. A
/// wildcard declaration never auto-routes, so it cannot be probed as one.
fn validate_probe_target(
    manager: &PluginManagerState,
    input: &ReaderProbeInput,
) -> ApiResult<()> {
    if let Some(source_kind) = input.source_kind.as_deref() {
        validate_selector(source_kind, "sourceKind")?;
    }
    let Some(raw_tool_key) = input.tool_key.as_deref() else {
        return Ok(());
    };
    let tool_key = plugin_commands::normalize_reader_tool_key(raw_tool_key, "toolKey")
        .map_err(ApiError::bad_request)?;
    let source_kind = input.source_kind.as_deref().ok_or_else(|| {
        ApiError::bad_request("'sourceKind' is required when 'toolKey' is provided")
    })?;
    let source_kind = plugin_commands::normalize_reader_selector(source_kind, "sourceKind")
        .map_err(ApiError::bad_request)?;
    plugin_commands::validate_host_reader_target(manager, &tool_key, &source_kind)
        .map_err(ApiError::bad_request)?;
    plugin_commands::validate_probe_reader_target(manager, input).map_err(reader_command_error)
}

fn reject_unknown_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
    label: &str,
) -> ApiResult<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown {label} field '{key}'"
            )));
        }
    }
    Ok(())
}

fn required_text(object: &Map<String, Value>, key: &str) -> ApiResult<String> {
    match object.get(key) {
        Some(Value::String(value)) if !value.trim().is_empty() => {
            Ok(value.trim().to_string())
        }
        Some(Value::String(_)) | None => Err(ApiError::bad_request(format!(
            "'{key}' is required"
        ))),
        Some(_) => Err(ApiError::bad_request(format!("'{key}' must be a string"))),
    }
}

fn optional_text(object: &Map<String, Value>, key: &str) -> ApiResult<Option<String>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let value = value.trim();
            Ok((!value.is_empty()).then(|| value.to_string()))
        }
        Some(_) => Err(ApiError::bad_request(format!("'{key}' must be a string"))),
    }
}

fn parse_limit(object: &Map<String, Value>) -> ApiResult<Option<usize>> {
    match object.get("limit") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let limit = value
                .as_u64()
                .filter(|limit| *limit > 0)
                .ok_or_else(|| {
                    ApiError::bad_request("'limit' must be a positive integer")
                })?;
            usize::try_from(limit)
                .map(Some)
                .map_err(|_| ApiError::bad_request("'limit' is too large"))
        }
    }
}

// ---- Shared helpers ---------------------------------------------------------

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

fn redacted(mut value: Value) -> Value {
    redact_value(&mut value);
    value
}

/// Reader command validation errors are user input errors, not server
/// faults. A missing plugin is a 404; a disabled plugin or a selector the
/// package does not provide is a 400.
fn reader_command_error(message: String) -> ApiError {
    let lowered = message.to_ascii_lowercase();
    if lowered.contains("not installed") || lowered.contains("not found") {
        ApiError::not_found(message)
    } else if lowered.contains("invalid")
        || lowered.contains("unsupported")
        || lowered.contains("does not provide")
        || lowered.contains("does not support")
        || lowered.contains("does not declare")
        || lowered.contains("is disabled")
        || lowered.contains("required")
    {
        ApiError::bad_request(message)
    } else {
        ApiError::internal(message)
    }
}

fn is_known_reader_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "readers"]
            | ["plugins", "readers", "probe"]
            | ["plugins", "readers", "runtime-probe"]
    )
}

fn reader_route_error(method: &Method, segments: &[String]) -> ApiError {
    // Only known paths return 405 Method Not Allowed; unknown leaves return
    // 404 so a typo cannot be mistaken for an unsupported method.
    if is_known_reader_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!(
            "Unknown plugin route '/{}'",
            segments.join("/")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    /// Minimal plugin manager over a test database. The temp dir must stay
    /// alive for the whole test because the manager points its paths at it.
    fn test_manager() -> (tempfile::TempDir, PluginManagerState) {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, dir.path().join("appdata"));
        (dir, manager)
    }

    /// Install one enabled reader plugin that declares the given supports.
    fn install_reader_plugin(
        manager: &PluginManagerState,
        supports: Vec<crate::plugins::types::PluginReaderSupport>,
    ) {
        crate::plugins::store::upsert_installed_plugin(
            manager.db(),
            &crate::plugins::types::InstalledPluginRecord {
                id: "demo".to_string(),
                spec: "demo".to_string(),
                package_name: "demo".to_string(),
                display_name: "Demo Reader".to_string(),
                version: "1.0.0".to_string(),
                kind: crate::plugins::types::PluginKind::Extension,
                enabled: true,
                source_type: "local".to_string(),
                readers: vec![crate::plugins::types::PluginReaderManifest {
                    id: "reader-a".to_string(),
                    protocol_version: 1,
                    runtime: "node".to_string(),
                    entry: "worker.js".to_string(),
                    capabilities: vec!["discover".to_string()],
                    supports,
                }],
                ..crate::plugins::types::InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    fn exact_supports() -> Vec<crate::plugins::types::PluginReaderSupport> {
        vec![
            crate::plugins::types::PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec![
                    "qodercli".to_string(),
                    "qodercli_cn".to_string(),
                    "claude".to_string(),
                    "gemini".to_string(),
                ],
            },
            crate::plugins::types::PluginReaderSupport {
                source_kind: "dynamic_model_labels".to_string(),
                tools: vec!["qodercli".to_string(), "qodercli_cn".to_string()],
            },
        ]
    }

    #[test]
    fn reserved_namespaces_never_fall_through_to_plugin_ids() {
        for parts in [
            vec!["plugins", "readers"],
            vec!["plugins", "readers", "probe"],
            vec!["plugins", "readers", "runtime-probe"],
        ] {
            assert!(
                is_reader_route(&segments(&parts)),
                "/{} must stay in the reader namespace",
                parts.join("/")
            );
        }
        for parts in [
            vec!["plugins"],
            vec!["plugins", "reader"],
            vec!["plugins", "readers-x"],
            vec!["plugins", "reader-binding"],
            vec!["plugins", "reader-bindings"],
            vec!["plugins", "demo"],
        ] {
            assert!(
                !is_reader_route(&segments(&parts)),
                "/{} must not be captured",
                parts.join("/")
            );
        }
    }

    #[test]
    fn route_errors_distinguish_405_from_404() {
        for parts in [
            vec!["plugins", "readers"],
            vec!["plugins", "readers", "probe"],
            vec!["plugins", "readers", "runtime-probe"],
        ] {
            let error = reader_route_error(&Method::PATCH, &segments(&parts));
            assert_eq!(error.status, 405, "/{}", parts.join("/"));
        }

        for parts in [
            vec!["plugins", "readers", "extra"],
            vec!["plugins", "readers", "probe", "extra"],
            vec!["plugins", "readers", "runtime-probe", "extra"],
            vec!["plugins", "reader-bindings"],
            vec!["plugins", "reader-bindings", "extra"],
        ] {
            let error = reader_route_error(&Method::GET, &segments(&parts));
            assert_eq!(error.status, 404, "/{}", parts.join("/"));
        }
    }

    #[test]
    fn probe_body_is_strict() {
        let input = parse_probe_input(&json!({
            "pluginId": "demo",
            "readerId": "qoder-transcripts",
        }))
        .unwrap();
        assert_eq!(input.plugin_id, "demo");
        assert_eq!(input.reader_id, "qoder-transcripts");
        assert!(input.tool_key.is_none());
        assert!(input.source_kind.is_none());
        assert!(input.limit.is_none());

        let input = parse_probe_input(&json!({
            "pluginId": " demo ",
            "readerId": "reader-a",
            "toolKey": "qodercli",
            "sourceKind": "transcript",
            "limit": 5,
        }))
        .unwrap();
        assert_eq!(input.plugin_id, "demo");
        assert_eq!(input.tool_key.as_deref(), Some("qodercli"));
        assert_eq!(input.source_kind.as_deref(), Some("transcript"));
        assert_eq!(input.limit, Some(5));

        for body in [
            json!([]),
            json!({"readerId": "reader-a"}),
            json!({"pluginId": "demo"}),
            json!({"pluginId": "", "readerId": "reader-a"}),
            json!({"pluginId": "demo", "readerId": "   "}),
            json!({"pluginId": 1, "readerId": "reader-a"}),
            json!({"pluginId": "demo", "readerId": "reader-a", "extra": true}),
            json!({"pluginId": "demo", "readerId": "reader-a", "toolKey": "qodercli"}),
            json!({"pluginId": "demo", "readerId": "reader-a", "toolKey": 1}),
            json!({"pluginId": "demo", "readerId": "reader-a", "sourceKind": 1}),
            json!({"pluginId": "demo", "readerId": "reader-a", "limit": 0}),
            json!({"pluginId": "demo", "readerId": "reader-a", "limit": -1}),
            json!({"pluginId": "demo", "readerId": "reader-a", "limit": 1.5}),
            json!({"pluginId": "demo", "readerId": "reader-a", "limit": "5"}),
        ] {
            let error = parse_probe_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn command_errors_map_to_client_statuses() {
        assert_eq!(
            reader_command_error("Plugin 'demo' is not installed".to_string()).status,
            404
        );
        assert_eq!(
            reader_command_error("Plugin 'demo' is disabled".to_string()).status,
            400
        );
        assert_eq!(
            reader_command_error("Plugin 'demo' does not provide reader 'x'".to_string()).status,
            400
        );
        assert_eq!(
            reader_command_error("Invalid toolKey 'bad key'".to_string()).status,
            400
        );
        assert_eq!(
            reader_command_error("The database is unavailable".to_string()).status,
            500
        );
    }

    #[test]
    fn invalid_selectors_are_rejected_before_approval() {
        for (value, field) in [
            ("Bad Key", "toolKey"),
            ("qoder cli", "toolKey"),
            ("", "toolKey"),
            ("Bad Source", "sourceKind"),
        ] {
            let error = validate_selector(value, field).unwrap_err();
            assert_eq!(error.status, 400, "{field}={value:?}");
        }
        assert!(validate_selector("qodercli", "toolKey").is_ok());
        assert!(validate_selector("dynamic_model_labels", "sourceKind").is_ok());
    }

    #[test]
    fn dynamic_agent_probe_targets_are_rejected_before_approval() {
        let (_dir, manager) = test_manager();
        let input = ReaderProbeInput {
            plugin_id: "demo".to_string(),
            reader_id: "reader-a".to_string(),
            tool_key: Some("Agent:Missing".to_string()),
            source_kind: Some("transcript".to_string()),
            limit: None,
        };
        let error = validate_probe_target(&manager, &input).unwrap_err();
        assert_eq!(error.status, 400);

        // Plugin agents only expose transcripts.
        let input = ReaderProbeInput {
            plugin_id: "demo".to_string(),
            reader_id: "reader-a".to_string(),
            tool_key: Some("agent:missing".to_string()),
            source_kind: Some("dynamic_model_labels".to_string()),
            limit: None,
        };
        let error = validate_probe_target(&manager, &input).unwrap_err();
        assert_eq!(error.status, 400);
    }

    #[test]
    fn unsupported_probe_targets_are_rejected_before_approval() {
        let (_dir, manager) = test_manager();
        install_reader_plugin(&manager, exact_supports());
        for (tool_key, source_kind) in [
            ("codex", "transcript"),
            ("qwencode", "transcript"),
            ("gemini", "dynamic_model_labels"),
            ("qodercli", "unknown_source"),
        ] {
            let input = ReaderProbeInput {
                plugin_id: "demo".to_string(),
                reader_id: "reader-a".to_string(),
                tool_key: Some(tool_key.to_string()),
                source_kind: Some(source_kind.to_string()),
                limit: None,
            };
            let error = validate_probe_target(&manager, &input).unwrap_err();
            assert_eq!(error.status, 400, "{tool_key}/{source_kind}");
        }

        for (tool_key, source_kind) in [
            ("qodercli", "transcript"),
            ("qodercli_cn", "transcript"),
            ("claude", "transcript"),
            ("gemini", "transcript"),
            ("qodercli", "dynamic_model_labels"),
            ("qodercli_cn", "dynamic_model_labels"),
        ] {
            let input = ReaderProbeInput {
                plugin_id: "demo".to_string(),
                reader_id: "reader-a".to_string(),
                tool_key: Some(tool_key.to_string()),
                source_kind: Some(source_kind.to_string()),
                limit: None,
            };
            assert!(
                validate_probe_target(&manager, &input).is_ok(),
                "{tool_key}/{source_kind}"
            );
        }

        // A handshake-only probe has no target and needs no target validation.
        assert!(validate_probe_target(
            &manager,
            &ReaderProbeInput {
                plugin_id: "demo".to_string(),
                reader_id: "reader-a".to_string(),
                ..ReaderProbeInput::default()
            }
        )
        .is_ok());
        // A lone sourceKind is ignored by the probe but must still be a valid
        // selector, otherwise the request would carry a persisted key shape
        // the storage layer normalizes differently.
        assert!(validate_probe_target(
            &manager,
            &ReaderProbeInput {
                plugin_id: "demo".to_string(),
                reader_id: "reader-a".to_string(),
                source_kind: Some("Bad Source".to_string()),
                ..ReaderProbeInput::default()
            }
        )
        .is_err());
    }

    #[test]
    fn wildcard_probe_targets_are_rejected_before_approval() {
        let (_dir, manager) = test_manager();
        for wildcard in ["*", "agent:*"] {
            install_reader_plugin(
                &manager,
                vec![crate::plugins::types::PluginReaderSupport {
                    source_kind: "transcript".to_string(),
                    tools: vec![wildcard.to_string()],
                }],
            );
            let input = ReaderProbeInput {
                plugin_id: "demo".to_string(),
                reader_id: "reader-a".to_string(),
                tool_key: Some("qodercli".to_string()),
                source_kind: Some("transcript".to_string()),
                limit: None,
            };
            let error = validate_probe_target(&manager, &input).unwrap_err();
            assert_eq!(error.status, 400, "{wildcard}");
        }
    }

    #[test]
    fn runtime_probe_response_keeps_the_camel_case_contract() {
        let value = serde_json::to_value(crate::plugins::types::ReaderRuntimePathProbe {
            ok: true,
            version: Some("v22.11.0".to_string()),
            resolved_path: Some("/usr/bin/node".to_string()),
            source: Some("system".to_string()),
            error: None,
        })
        .unwrap();
        assert_eq!(
            value,
            json!({
                "ok": true,
                "version": "v22.11.0",
                "resolvedPath": "/usr/bin/node",
                "source": "system",
                "error": null,
            })
        );
    }

    #[test]
    fn runtime_probe_body_is_strict_and_defaults_the_path() {
        // Valid bodies: an omitted/null path means "auto-detect" (empty string)
        // and the runtime is normalized to the command's whitelist.
        assert_eq!(
            parse_runtime_probe_input(&json!({"runtime": "node"})).unwrap(),
            ("node".to_string(), String::new())
        );
        assert_eq!(
            parse_runtime_probe_input(&json!({"runtime": " BUN ", "path": null})).unwrap(),
            ("bun".to_string(), String::new())
        );
        assert_eq!(
            parse_runtime_probe_input(&json!({
                "runtime": "node",
                "path": "  /opt/node/bin/node  ",
            }))
            .unwrap(),
            ("node".to_string(), "/opt/node/bin/node".to_string())
        );

        for body in [
            json!([]),
            json!({}),
            json!({"runtime": ""}),
            json!({"runtime": "python"}),
            json!({"runtime": "binary"}),
            json!({"runtime": 1}),
            json!({"runtime": "node", "path": 1}),
            json!({"runtime": "node", "unknown": true}),
        ] {
            let error = parse_runtime_probe_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }
}
