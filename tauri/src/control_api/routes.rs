//! Top-level route table for `/v1/*`.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{json, Map, Value};

use super::approval::{require_approval, ApprovalContext, ApprovalRequestSpec, RiskLevel};
use super::discovery;
use super::error::{ApiError, ApiResult};
use super::redact::{merge_patch_preserving_secrets, redact_value};
use super::{
    routes_catalog, routes_cli, routes_gateway, routes_mcp, routes_plugins, routes_settings,
    routes_skills, routes_ui_storage, ServerContext,
};

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: Value,
) -> ApiResult<Value> {
    let tail = segments.get(1).map(String::as_str).unwrap_or_default();
    match tail {
        "status" => {
            require_method(method, &[Method::GET])?;
            Ok(status_payload(context))
        }
        "clis" => routes_cli::dispatch(context, method, &segments[1..], query, body).await,
        "plugins" => routes_plugins::dispatch(context, method, &segments[1..], query, body).await,
        "gateway" => routes_gateway::dispatch(context, method, &segments[1..], query, body).await,
        "settings" => {
            routes_settings::dispatch_app_settings(context, method, &segments[1..], body).await
        }
        "privacy" => {
            routes_settings::dispatch_privacy(context, method, &segments[1..], body).await
        }
        "catalog" => routes_catalog::dispatch(context, method, &segments[1..], body).await,
        "skills" => routes_skills::dispatch(context, method, &segments[1..], body).await,
        "mcp" => routes_mcp::dispatch(context, method, &segments[1..], body).await,
        "ui" => {
            routes_ui_storage::dispatch(context, method, &segments[1..], query, body).await
        }
        _ => Err(ApiError::not_found(format!(
            "Unknown control API path '/{}'",
            segments.join("/")
        ))),
    }
}

fn require_method(method: &Method, allowed: &[Method]) -> ApiResult<()> {
    if allowed.iter().any(|candidate| candidate == method) {
        Ok(())
    } else {
        Err(ApiError::new(
            405,
            "method_not_allowed",
            format!("Method {method} is not allowed on this route"),
        ))
    }
}

pub fn status_payload(context: &ServerContext) -> Value {
    let settings = context.settings();
    let running = context.port() != 0;
    let discovery_path = discovery::default_discovery_path();
    json!({
        "app": "ai-toolbox",
        "version": env!("CARGO_PKG_VERSION"),
        "pid": std::process::id(),
        "enabled": settings.enabled,
        "running": running,
        "url": if running { Value::String(context.url()) } else { Value::Null },
        "discoveryFile": discovery_path.to_string_lossy(),
        "dataDir": crate::app_paths::resolved_data_dir().to_string_lossy(),
        "approvalMode": settings.approval_mode,
        "approvalTimeoutSecs": settings.approval_timeout_secs,
        "autoApproveLocalPluginReload": settings.auto_approve_local_plugin_reload,
    })
}

/// One place for write-route approval so the risk level cannot drift between
/// the HTTP layer and the desktop dialog.
pub async fn approve_write(
    context: &ServerContext,
    risk: RiskLevel,
    action: impl Into<String>,
    summary: impl Into<String>,
    target: Option<String>,
    is_local_plugin_reload: bool,
) -> ApiResult<()> {
    let settings = context.settings();
    let approval = ApprovalContext {
        app: &context.app,
        db: &context.db,
        hub: &context.approval,
        settings,
    };
    require_approval(
        &approval,
        ApprovalRequestSpec {
            action: action.into(),
            summary: summary.into(),
            target,
            risk,
            is_local_plugin_reload,
        },
    )
    .await
}

pub fn redacted(value: Value) -> Value {
    let mut value = value;
    redact_value(&mut value);
    value
}

/// Rejects any top-level key that is not in `allowed`, naming the payload in
/// the error (`Unknown {what} field '{key}'`).
pub(crate) fn reject_unknown_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> ApiResult<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown {what} field '{key}'"
            )));
        }
    }
    Ok(())
}

pub fn body_string(body: &Value, key: &str) -> ApiResult<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' is required")))
}

pub fn body_optional_string(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

pub fn body_bool(body: &Value, key: &str) -> Option<bool> {
    body.get(key).and_then(Value::as_bool)
}

/// Applies a partial JSON patch to a typed settings object.
///
/// Only real top-level fields are accepted: an unknown or misspelled key is a
/// 400 instead of a silent no-op. Nested objects are merged and then handed to
/// serde, whose default behaviour ignores unknown nested keys, so a typo inside
/// a nested object is silently dropped rather than rejected. Objects merge
/// recursively, arrays replace wholesale, and `***` / `null` on a credential
/// field keeps the stored value (`merge_patch_preserving_secrets`). The result
/// is deserialized back into the owning type so the existing Tauri command
/// still validates and saves it.
pub fn merge_settings_patch<T>(current: &T, patch: &Value, what: &str) -> ApiResult<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default,
{
    let object = patch
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let allowed = serde_json::to_value(T::default())?;
    let allowed = allowed.as_object().ok_or_else(|| {
        ApiError::internal(format!("{what} settings do not serialize to a JSON object"))
    })?;
    for key in object.keys() {
        if !allowed.contains_key(key) {
            return Err(ApiError::bad_request(format!(
                "Unknown {what} field '{key}'"
            )));
        }
    }
    if object.is_empty() {
        return Err(ApiError::bad_request(format!(
            "Provide at least one {what} field"
        )));
    }
    let mut merged = serde_json::to_value(current)?;
    merge_patch_preserving_secrets(&mut merged, patch.clone());
    serde_json::from_value(merged)
        .map_err(|error| ApiError::bad_request(format!("Invalid {what} patch: {error}")))
}

/// Re-reads the latest settings and merges the original patch into them.
///
/// Write routes validate a patch against a fresh read *before* asking the
/// desktop for approval, so a bad patch becomes a 400 instead of a modal. That
/// snapshot must not be saved afterwards: the dialog can stay open for
/// `approvalTimeoutSecs` (60s by default), and any other settings write landing
/// in the meantime would be rolled back by a full-object save of the stale
/// snapshot. `read_current` is awaited here, i.e. after approval; the remaining
/// read-merge-write window is only between the two DB locks.
pub async fn merge_settings_patch_after_approval<T, Fut>(
    read_current: Fut,
    patch: &Value,
    what: &str,
) -> ApiResult<T>
where
    T: serde::Serialize + serde::de::DeserializeOwned + Default,
    Fut: std::future::Future<Output = ApiResult<T>>,
{
    let latest = read_current.await?;
    merge_settings_patch(&latest, patch, what)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Debug, Default, Serialize, Deserialize)]
    struct NestedFixture {
        keep: String,
        change: String,
    }

    #[derive(Debug, Default, Serialize, Deserialize)]
    struct PatchFixture {
        name: String,
        count: u32,
        api_key: String,
        nested: NestedFixture,
    }

    #[test]
    fn settings_patch_merges_objects_and_keeps_missing_fields() {
        let mut current = PatchFixture::default();
        current.name = "old".to_string();
        current.count = 7;
        current.nested.keep = "kept".to_string();
        current.nested.change = "before".to_string();

        let merged = merge_settings_patch(
            &current,
            &json!({"name": "new", "nested": {"change": "after"}}),
            "fixture",
        )
        .unwrap();
        assert_eq!(merged.name, "new");
        assert_eq!(merged.count, 7);
        assert_eq!(merged.nested.keep, "kept");
        assert_eq!(merged.nested.change, "after");
    }

    #[test]
    fn settings_patch_preserves_stored_secrets_for_masks_and_nulls() {
        let mut current = PatchFixture::default();
        current.api_key = "sk-real".to_string();

        let masked =
            merge_settings_patch(&current, &json!({"api_key": "***"}), "fixture").unwrap();
        assert_eq!(masked.api_key, "sk-real");

        let nulled =
            merge_settings_patch(&current, &json!({"api_key": null}), "fixture").unwrap();
        assert_eq!(nulled.api_key, "sk-real");

        let cleared =
            merge_settings_patch(&current, &json!({"api_key": ""}), "fixture").unwrap();
        assert_eq!(cleared.api_key, "");
    }

    #[test]
    fn settings_patch_rejects_unknown_missing_and_invalid_fields() {
        let current = PatchFixture::default();
        let unknown =
            merge_settings_patch(&current, &json!({"unknown": true}), "fixture").unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("Unknown fixture field 'unknown'"));

        let empty = merge_settings_patch(&current, &json!({}), "fixture").unwrap_err();
        assert_eq!(empty.status, 400);

        let not_object = merge_settings_patch(&current, &json!([]), "fixture").unwrap_err();
        assert_eq!(not_object.status, 400);

        let wrong_type =
            merge_settings_patch(&current, &json!({"count": "seven"}), "fixture").unwrap_err();
        assert_eq!(wrong_type.status, 400);
    }

    /// The approval dialog can stay open for a minute, so the snapshot read for
    /// validation must never be the one saved. This simulates a concurrent
    /// write landing during the wait and asserts the post-approval merge keeps
    /// it while still applying the requested patch.
    #[tokio::test]
    async fn patch_merged_after_approval_keeps_concurrent_writes() {
        let mut validated_snapshot = PatchFixture::default();
        validated_snapshot.name = "before".to_string();
        // Pre-approval validation pass: this result is deliberately discarded.
        let _ = merge_settings_patch(
            &validated_snapshot,
            &json!({"name": "from-patch"}),
            "fixture",
        )
        .unwrap();

        // Another writer changes unrelated fields while the dialog is open.
        let mut latest = validated_snapshot;
        latest.count = 42;
        latest.nested.keep = "written-during-approval".to_string();

        let merged = merge_settings_patch_after_approval(
            async { Ok::<PatchFixture, ApiError>(latest) },
            &json!({"name": "from-patch"}),
            "fixture",
        )
        .await
        .unwrap();

        assert_eq!(merged.name, "from-patch");
        assert_eq!(merged.count, 42, "concurrent count update was rolled back");
        assert_eq!(merged.nested.keep, "written-during-approval");
    }
}
