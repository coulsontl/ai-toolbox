//! `/v1/catalog/*` routes for the dynamic models.dev model catalog.
//!
//! The routes adapt the existing `preset_models` commands only: status is a
//! read of the effective catalog, sync refreshes the remote cache (the backend
//! also invalidates its runtime indexes) and returns the lightweight status so
//! the 2,300+ model list never crosses the control-plane boundary.

use hyper::Method;
use serde_json::Value;
use crate::host::Manager;

use super::approval::{decide, ApprovalDecision, RiskLevel};
use super::error::{ApiError, ApiResult};
use super::redact::redact_value;
use super::routes::approve_write;
use super::settings::ControlApiSettings;
use super::ServerContext;
use crate::coding::preset_models::{self, ModelsDevCatalogStatus};
use crate::db::SqliteDbState;

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: Value,
) -> ApiResult<Value> {
    match resolve_catalog_route(method, segments)? {
        CatalogRoute::Status => catalog_status_payload(),
        CatalogRoute::Sync => sync_catalog(context, &body).await,
    }
}

enum CatalogRoute {
    Status,
    Sync,
}

fn resolve_catalog_route(method: &Method, segments: &[String]) -> ApiResult<CatalogRoute> {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["catalog", "status"] if method == Method::GET => Ok(CatalogRoute::Status),
        ["catalog", "status"] => Err(method_not_allowed(method, "/v1/catalog/status")),
        ["catalog", "sync"] if method == Method::POST => Ok(CatalogRoute::Sync),
        ["catalog", "sync"] => Err(method_not_allowed(method, "/v1/catalog/sync")),
        _ => Err(ApiError::not_found(format!(
            "Unknown control API path '/{}'",
            segments.join("/")
        ))),
    }
}

fn method_not_allowed(method: &Method, path: &str) -> ApiError {
    ApiError::new(
        405,
        "method_not_allowed",
        format!("Method {method} is not allowed on '{path}'"),
    )
}

fn catalog_status_payload() -> ApiResult<Value> {
    let status = preset_models::get_models_dev_catalog_status().map_err(ApiError::from)?;
    status_payload(status)
}

async fn sync_catalog(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    // Validate the body before approval so a malformed request never opens a
    // desktop dialog.
    parse_sync_body(body)?;
    ensure_catalog_sync_allowed(&context.settings())?;
    approve_write(
        context,
        RiskLevel::L1,
        "catalog.sync",
        "Sync models.dev model catalog",
        None,
        false,
    )
    .await?;
    let payload = preset_models::refresh_models_dev_catalog(context.app.state::<SqliteDbState>())
        .await
        .map_err(ApiError::from)?;
    status_payload(payload.status)
}

/// Public responses only carry the lightweight status fields, never the full
/// deduplicated `models` list.
fn status_payload(status: ModelsDevCatalogStatus) -> ApiResult<Value> {
    let mut value = serde_json::to_value(status)?;
    redact_value(&mut value);
    Ok(value)
}

/// The sync request carries no fields: an empty object or JSON `null` only.
/// Any top-level key (or a non-object value) is a 400 before approval.
fn parse_sync_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let field = map.keys().next().map(String::as_str).unwrap_or_default();
            Err(ApiError::bad_request(format!(
                "Unknown catalog sync field '{field}'"
            )))
        }
        _ => Err(ApiError::bad_request(
            "Request body must be an empty JSON object",
        )),
    }
}

/// Early read-only rejection sharing the same policy table as
/// `approve_write`. `approve_write` still runs the authoritative check for
/// every non-read-only mode; this gate keeps the 403 `read_only` path pure and
/// testable without a desktop app handle.
fn ensure_catalog_sync_allowed(settings: &ControlApiSettings) -> ApiResult<()> {
    match decide(
        settings.approval_mode,
        RiskLevel::L1,
        settings.auto_approve_local_plugin_reload,
        false,
    ) {
        ApprovalDecision::Deny => Err(ApiError::read_only(
            "The control API is in read-only mode; enable writes in Settings > Agent Integration",
        )),
        ApprovalDecision::Allow | ApprovalDecision::Ask => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_api::settings::ControlApiApprovalMode;
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn status_returns_a_valid_lightweight_payload() {
        let value = catalog_status_payload().expect("catalog status payload");
        let object = value.as_object().expect("status must be a JSON object");
        assert!(matches!(
            object.get("source").and_then(Value::as_str),
            Some("cache" | "bundled")
        ));
        assert!(
            object.contains_key("updatedAt"),
            "missing updatedAt: {value}"
        );
        assert!(object
            .get("providerCount")
            .and_then(Value::as_u64)
            .is_some());
        assert!(object.get("modelCount").and_then(Value::as_u64).is_some());
        assert!(object["modelCount"].as_u64().unwrap_or(0) > 0);
        assert!(
            !object.contains_key("models"),
            "full catalog must not leak: {value}"
        );
    }

    #[test]
    fn route_resolution_returns_405_for_wrong_methods_and_404_for_unknown_paths() {
        let status = segments(&["catalog", "status"]);
        let sync = segments(&["catalog", "sync"]);
        assert!(matches!(
            resolve_catalog_route(&Method::GET, &status).unwrap(),
            CatalogRoute::Status
        ));
        assert!(matches!(
            resolve_catalog_route(&Method::POST, &sync).unwrap(),
            CatalogRoute::Sync
        ));

        assert_eq!(
            resolve_catalog_route(&Method::POST, &status)
                .err()
                .unwrap()
                .status,
            405
        );
        assert_eq!(
            resolve_catalog_route(&Method::GET, &sync)
                .err()
                .unwrap()
                .status,
            405
        );

        for parts in [
            vec!["catalog"],
            vec!["catalog", "extra"],
            vec!["catalog", "status", "extra"],
            vec!["catalog", "sync", "extra"],
        ] {
            assert_eq!(
                resolve_catalog_route(&Method::GET, &segments(&parts))
                    .err()
                    .unwrap()
                    .status,
                404,
                "{parts:?}"
            );
        }
    }

    #[test]
    fn sync_body_validation_rejects_unknown_fields_before_approval() {
        assert!(parse_sync_body(&json!({})).is_ok());
        assert!(parse_sync_body(&Value::Null).is_ok());

        let unknown = parse_sync_body(&json!({ "foo": 1 })).unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("foo"), "{}", unknown.message);

        for body in [json!([]), json!("sync"), json!(1)] {
            assert_eq!(parse_sync_body(&body).unwrap_err().status, 400);
        }
    }

    #[test]
    fn read_only_mode_rejects_catalog_sync_with_403_read_only() {
        let read_only = ControlApiSettings {
            approval_mode: ControlApiApprovalMode::ReadOnly,
            ..ControlApiSettings::default()
        };
        let error = ensure_catalog_sync_allowed(&read_only).unwrap_err();
        assert_eq!(error.status, 403);
        assert_eq!(error.code, "read_only");

        // The default always_ask policy proceeds to the approval dialog.
        assert!(ensure_catalog_sync_allowed(&ControlApiSettings::default()).is_ok());
    }
}
