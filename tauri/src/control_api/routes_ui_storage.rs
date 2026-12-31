//! `/v1/ui/storage*` routes bridging the webview `localStorage`.
//!
//! Reads (list/get) are L0. Setting or deleting one key is L1. Clearing keys is
//! L2 because a prefix/all clear can wipe page state the user relies on. Every
//! query/body is validated before approval so a malformed call never opens a
//! desktop dialog, and approval summaries never echo stored values.

use std::collections::HashMap;
use std::time::Duration;

use hyper::Method;
use serde_json::Value;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted, reject_unknown_fields};
use super::ui_storage::{
    request_ui_storage, UiStorageOp, MAX_UI_STORAGE_VALUE_BYTES, UI_STORAGE_TIMEOUT_SECS,
};
use super::ServerContext;

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: Value,
) -> ApiResult<Value> {
    match resolve_ui_storage_route(method, segments)? {
        UiStorageRoute::List => list_storage(context, query).await,
        UiStorageRoute::Get => get_storage_item(context, query).await,
        UiStorageRoute::Set => set_storage_item(context, &body).await,
        UiStorageRoute::Delete => delete_storage_item(context, query, &body).await,
        UiStorageRoute::Clear => clear_storage(context, &body).await,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UiStorageRoute {
    List,
    Get,
    Set,
    Delete,
    Clear,
}

fn resolve_ui_storage_route(method: &Method, segments: &[String]) -> ApiResult<UiStorageRoute> {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["ui", "storage"] if method == Method::GET => Ok(UiStorageRoute::List),
        ["ui", "storage"] => Err(method_not_allowed(method, "/v1/ui/storage")),
        ["ui", "storage", "item"] if method == Method::GET => Ok(UiStorageRoute::Get),
        ["ui", "storage", "item"] if method == Method::PUT => Ok(UiStorageRoute::Set),
        ["ui", "storage", "item"] if method == Method::DELETE => Ok(UiStorageRoute::Delete),
        ["ui", "storage", "item"] => Err(method_not_allowed(method, "/v1/ui/storage/item")),
        ["ui", "storage", "clear"] if method == Method::POST => Ok(UiStorageRoute::Clear),
        ["ui", "storage", "clear"] => Err(method_not_allowed(method, "/v1/ui/storage/clear")),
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

fn ui_storage_timeout() -> Duration {
    Duration::from_secs(UI_STORAGE_TIMEOUT_SECS)
}

fn reject_unknown_query_params(
    query: &HashMap<String, String>,
    allowed: &[&str],
) -> ApiResult<()> {
    let mut keys: Vec<&str> = query.keys().map(String::as_str).collect();
    keys.sort_unstable();
    for key in keys {
        if !allowed.contains(&key) {
            return Err(ApiError::bad_request(format!(
                "Unknown query parameter '{key}'"
            )));
        }
    }
    Ok(())
}

fn parse_list_query(query: &HashMap<String, String>) -> ApiResult<(Option<String>, bool)> {
    reject_unknown_query_params(query, &["prefix", "keysOnly"])?;
    let prefix = query.get("prefix").cloned();
    let keys_only = match query.get("keysOnly").map(String::as_str) {
        None => false,
        Some("true") | Some("1") => true,
        Some("false") | Some("0") => false,
        Some(other) => {
            return Err(ApiError::bad_request(format!(
                "Invalid 'keysOnly' value '{other}': expected true, false, 1, or 0"
            )));
        }
    };
    Ok((prefix, keys_only))
}

/// Reads the required `key` query parameter. Keys are opaque localStorage
/// strings, so only an empty value is rejected; surrounding whitespace is kept.
fn parse_key_query(query: &HashMap<String, String>) -> ApiResult<String> {
    reject_unknown_query_params(query, &["key"])?;
    let key = query
        .get("key")
        .ok_or_else(|| ApiError::bad_request("'key' is required"))?;
    if key.is_empty() {
        return Err(ApiError::bad_request("'key' must be a non-empty string"));
    }
    Ok(key.clone())
}

#[derive(Debug)]
struct SetStorageRequest {
    key: String,
    value: String,
}

fn parse_set_body(body: &Value) -> ApiResult<SetStorageRequest> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(object, &["key", "value"], "UI storage set")?;
    let key = object
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("'key' is required and must be a string"))?;
    if key.is_empty() {
        return Err(ApiError::bad_request("'key' must be a non-empty string"));
    }
    let value = object
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("'value' is required and must be a string"))?;
    if value.len() > MAX_UI_STORAGE_VALUE_BYTES {
        return Err(ApiError::bad_request(format!(
            "'value' exceeds the maximum size of {MAX_UI_STORAGE_VALUE_BYTES} bytes"
        )));
    }
    Ok(SetStorageRequest {
        key: key.to_string(),
        value: value.to_string(),
    })
}

fn parse_delete_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let field = map.keys().next().map(String::as_str).unwrap_or_default();
            Err(ApiError::bad_request(format!(
                "Unknown UI storage delete field '{field}'"
            )))
        }
        _ => Err(ApiError::bad_request(
            "Request body must be an empty JSON object",
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClearStorageRequest {
    All,
    Prefix(String),
}

fn parse_clear_body(body: &Value) -> ApiResult<ClearStorageRequest> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(object, &["prefix", "all"], "UI storage clear")?;
    let prefix = match object.get("prefix") {
        None => None,
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(_) => {
            return Err(ApiError::bad_request("'prefix' must be a non-empty string"));
        }
    };
    let all = match object.get("all") {
        None => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => {
            return Err(ApiError::bad_request("'all' must be a boolean"));
        }
    };
    match (all, prefix) {
        (Some(true), None) => Ok(ClearStorageRequest::All),
        (all, Some(prefix)) if all != Some(true) => Ok(ClearStorageRequest::Prefix(prefix)),
        _ => Err(ApiError::bad_request(
            "Provide exactly one of 'all': true or a non-empty 'prefix'",
        )),
    }
}

fn set_approval_summary(key: &str, value_bytes: usize) -> String {
    format!("Set UI localStorage key '{key}' ({value_bytes} bytes)")
}

fn delete_approval_summary(key: &str) -> String {
    format!("Delete UI localStorage key '{key}'")
}

fn clear_approval_summary(request: &ClearStorageRequest) -> String {
    match request {
        ClearStorageRequest::All => "Clear all UI localStorage keys".to_string(),
        ClearStorageRequest::Prefix(prefix) => {
            format!("Clear UI localStorage keys with prefix '{prefix}'")
        }
    }
}

fn get_storage_response(key: &str, result: Value) -> ApiResult<Value> {
    if result.get("exists") == Some(&Value::Bool(false)) {
        return Err(ApiError::not_found(format!(
            "UI storage key '{key}' not found"
        )));
    }
    Ok(redacted(result))
}

async fn list_storage(
    context: &ServerContext,
    query: &HashMap<String, String>,
) -> ApiResult<Value> {
    let (prefix, keys_only) = parse_list_query(query)?;
    let result = request_ui_storage(
        &context.app,
        &context.ui_storage,
        UiStorageOp::List,
        None,
        None,
        prefix,
        keys_only,
        ui_storage_timeout(),
    )
    .await?;
    Ok(redacted(result))
}

async fn get_storage_item(
    context: &ServerContext,
    query: &HashMap<String, String>,
) -> ApiResult<Value> {
    let key = parse_key_query(query)?;
    let result = request_ui_storage(
        &context.app,
        &context.ui_storage,
        UiStorageOp::Get,
        Some(key.clone()),
        None,
        None,
        false,
        ui_storage_timeout(),
    )
    .await?;
    get_storage_response(&key, result)
}

async fn set_storage_item(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_set_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "ui.storage.set",
        set_approval_summary(&request.key, request.value.len()),
        Some(request.key.clone()),
        false,
    )
    .await?;
    let result = request_ui_storage(
        &context.app,
        &context.ui_storage,
        UiStorageOp::Set,
        Some(request.key),
        Some(request.value),
        None,
        false,
        ui_storage_timeout(),
    )
    .await?;
    Ok(redacted(result))
}

async fn delete_storage_item(
    context: &ServerContext,
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    let key = parse_key_query(query)?;
    parse_delete_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "ui.storage.delete",
        delete_approval_summary(&key),
        Some(key.clone()),
        false,
    )
    .await?;
    let result = request_ui_storage(
        &context.app,
        &context.ui_storage,
        UiStorageOp::Delete,
        Some(key),
        None,
        None,
        false,
        ui_storage_timeout(),
    )
    .await?;
    Ok(redacted(result))
}

async fn clear_storage(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_clear_body(body)?;
    let prefix = match &request {
        ClearStorageRequest::All => None,
        ClearStorageRequest::Prefix(prefix) => Some(prefix.clone()),
    };
    approve_write(
        context,
        RiskLevel::L2,
        "ui.storage.clear",
        clear_approval_summary(&request),
        prefix.clone(),
        false,
    )
    .await?;
    let result = request_ui_storage(
        &context.app,
        &context.ui_storage,
        UiStorageOp::Clear,
        None,
        None,
        prefix,
        false,
        ui_storage_timeout(),
    )
    .await?;
    Ok(redacted(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn route_resolution_matches_storage_paths_and_rejects_unknown_ones() {
        assert!(matches!(
            resolve_ui_storage_route(&Method::GET, &segments(&["ui", "storage"])).unwrap(),
            UiStorageRoute::List
        ));
        assert!(matches!(
            resolve_ui_storage_route(&Method::GET, &segments(&["ui", "storage", "item"])).unwrap(),
            UiStorageRoute::Get
        ));
        assert!(matches!(
            resolve_ui_storage_route(&Method::PUT, &segments(&["ui", "storage", "item"])).unwrap(),
            UiStorageRoute::Set
        ));
        assert!(matches!(
            resolve_ui_storage_route(&Method::DELETE, &segments(&["ui", "storage", "item"]))
                .unwrap(),
            UiStorageRoute::Delete
        ));
        assert!(matches!(
            resolve_ui_storage_route(&Method::POST, &segments(&["ui", "storage", "clear"]))
                .unwrap(),
            UiStorageRoute::Clear
        ));

        for (method, parts) in [
            (Method::POST, vec!["ui", "storage"]),
            (Method::DELETE, vec!["ui", "storage"]),
            (Method::POST, vec!["ui", "storage", "item"]),
            (Method::PATCH, vec!["ui", "storage", "item"]),
            (Method::GET, vec!["ui", "storage", "clear"]),
            (Method::DELETE, vec!["ui", "storage", "clear"]),
        ] {
            let error = resolve_ui_storage_route(&method, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 405, "{method} {parts:?}");
            assert_eq!(error.code, "method_not_allowed", "{method} {parts:?}");
        }

        for parts in [
            vec![],
            vec!["ui"],
            vec!["ui", "other"],
            vec!["ui", "storage", "other"],
            vec!["ui", "storage", "item", "extra"],
            vec!["ui", "storage", "clear", "extra"],
            vec!["ui", "storage", "clear", "prefix"],
            vec!["storage"],
        ] {
            let error = resolve_ui_storage_route(&Method::GET, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 404, "{parts:?}");
            assert_eq!(error.code, "not_found", "{parts:?}");
        }
    }

    #[test]
    fn list_query_parses_prefix_and_keys_only() {
        assert_eq!(parse_list_query(&HashMap::new()).unwrap(), (None, false));
        assert_eq!(
            parse_list_query(&query(&[("prefix", "ai-toolbox:")])).unwrap(),
            (Some("ai-toolbox:".to_string()), false)
        );
        for raw in ["true", "1"] {
            assert!(
                parse_list_query(&query(&[("keysOnly", raw)])).unwrap().1,
                "keysOnly={raw}"
            );
        }
        for raw in ["false", "0"] {
            assert!(
                !parse_list_query(&query(&[("keysOnly", raw)])).unwrap().1,
                "keysOnly={raw}"
            );
        }
    }

    #[test]
    fn list_query_rejects_unknown_params_and_invalid_booleans() {
        for raw in ["yes", "TRUE", "", "2"] {
            let error = parse_list_query(&query(&[("keysOnly", raw)])).unwrap_err();
            assert_eq!(error.status, 400, "keysOnly={raw:?}");
            assert_eq!(error.code, "bad_request");
        }
        let unknown = parse_list_query(&query(&[("limit", "10")])).unwrap_err();
        assert_eq!(unknown.status, 400);
        assert_eq!(unknown.code, "bad_request");
        assert!(unknown.message.contains("limit"), "{}", unknown.message);
    }

    #[test]
    fn key_query_requires_a_non_empty_key_and_preserves_whitespace() {
        assert_eq!(
            parse_key_query(&query(&[("key", " my key ")])).unwrap(),
            " my key "
        );
        for missing in [HashMap::new(), query(&[("key", "")])] {
            let error = parse_key_query(&missing).unwrap_err();
            assert_eq!(error.status, 400);
            assert_eq!(error.code, "bad_request");
        }
        let unknown = parse_key_query(&query(&[("key", "a"), ("prefix", "b")])).unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("prefix"), "{}", unknown.message);
    }

    #[test]
    fn set_body_accepts_key_and_value_and_rejects_invalid_shapes() {
        let parsed = parse_set_body(&json!({ "key": "k", "value": "v" })).unwrap();
        assert_eq!(parsed.key, "k");
        assert_eq!(parsed.value, "v");
        assert!(parse_set_body(&json!({ "key": "k", "value": "" })).is_ok());
        // Keys are not trimmed: surrounding spaces are legal localStorage keys.
        assert_eq!(
            parse_set_body(&json!({ "key": " k ", "value": "v" }))
                .unwrap()
                .key,
            " k "
        );

        let unknown =
            parse_set_body(&json!({ "key": "k", "value": "v", "extra": true })).unwrap_err();
        assert_eq!(unknown.status, 400);
        assert_eq!(unknown.code, "bad_request");
        assert!(unknown.message.contains("extra"), "{}", unknown.message);

        for body in [
            json!(null),
            json!([]),
            json!("text"),
            json!({}),
            json!({ "key": "k" }),
            json!({ "value": "v" }),
            json!({ "key": "", "value": "v" }),
            json!({ "key": 1, "value": "v" }),
            json!({ "key": "k", "value": 1 }),
            json!({ "key": "k", "value": null }),
        ] {
            let error = parse_set_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
            assert_eq!(error.code, "bad_request", "body={body}");
        }
    }

    #[test]
    fn set_body_enforces_the_single_value_size_limit() {
        let exact = "a".repeat(MAX_UI_STORAGE_VALUE_BYTES);
        assert!(parse_set_body(&json!({ "key": "k", "value": exact })).is_ok());
        let too_large = "a".repeat(MAX_UI_STORAGE_VALUE_BYTES + 1);
        let error = parse_set_body(&json!({ "key": "k", "value": too_large })).unwrap_err();
        assert_eq!(error.status, 400);
        assert!(
            error.message.contains("1048576"),
            "{}",
            error.message
        );
    }

    #[test]
    fn delete_body_accepts_only_empty_object_or_null() {
        assert!(parse_delete_body(&Value::Null).is_ok());
        assert!(parse_delete_body(&json!({})).is_ok());
        for body in [json!({ "key": "k" }), json!([]), json!("x"), json!(1)] {
            assert_eq!(
                parse_delete_body(&body).unwrap_err().status,
                400,
                "body={body}"
            );
        }
    }

    #[test]
    fn clear_body_requires_exactly_one_of_all_true_or_prefix() {
        assert_eq!(
            parse_clear_body(&json!({ "all": true })).unwrap(),
            ClearStorageRequest::All
        );
        assert_eq!(
            parse_clear_body(&json!({ "prefix": "app:" })).unwrap(),
            ClearStorageRequest::Prefix("app:".to_string())
        );
        assert_eq!(
            parse_clear_body(&json!({ "prefix": "app:", "all": false })).unwrap(),
            ClearStorageRequest::Prefix("app:".to_string())
        );

        for body in [
            json!(null),
            json!([]),
            json!({}),
            json!({ "all": false }),
            json!({ "all": true, "prefix": "app:" }),
            json!({ "prefix": "" }),
            json!({ "prefix": null }),
            json!({ "prefix": 1 }),
            json!({ "all": "true" }),
            json!({ "all": true, "extra": 1 }),
        ] {
            let error = parse_clear_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
            assert_eq!(error.code, "bad_request", "body={body}");
        }
    }

    #[test]
    fn approval_summaries_describe_the_operation_without_echoing_values() {
        let secret_value = "api_key = \"sk-live-secret\"";
        let summary = set_approval_summary("token", secret_value.len());
        assert_eq!(
            summary,
            format!(
                "Set UI localStorage key 'token' ({} bytes)",
                secret_value.len()
            )
        );
        assert!(!summary.contains("sk-live-secret"), "{summary}");

        assert_eq!(
            delete_approval_summary("token"),
            "Delete UI localStorage key 'token'"
        );
        assert_eq!(
            clear_approval_summary(&ClearStorageRequest::All),
            "Clear all UI localStorage keys"
        );
        assert_eq!(
            clear_approval_summary(&ClearStorageRequest::Prefix("app:".to_string())),
            "Clear UI localStorage keys with prefix 'app:'"
        );
    }

    #[test]
    fn get_response_maps_missing_keys_to_404_and_redacts_values() {
        let missing = get_storage_response(
            "token",
            json!({ "key": "token", "exists": false, "value": null, "sizeBytes": 0 }),
        )
        .unwrap_err();
        assert_eq!(missing.status, 404);
        assert_eq!(missing.code, "not_found");
        assert!(missing.message.contains("token"), "{}", missing.message);

        let present = get_storage_response(
            "provider",
            json!({
                "key": "provider",
                "exists": true,
                "value": "{\"apiKey\":\"sk-live-secret\",\"model\":\"demo\"}",
                "sizeBytes": 48,
            }),
        )
        .unwrap();
        let text = present.to_string();
        assert!(!text.contains("sk-live-secret"), "value leaked: {text}");
        assert_eq!(present["exists"], true);
        assert_eq!(present["key"], "provider");
    }

    #[test]
    fn list_and_write_responses_cross_the_redaction_boundary() {
        let list = redacted(json!({
            "count": 1,
            "items": [{
                "key": "provider",
                "value": "{\"apiKey\":\"sk-live-secret\"}",
                "sizeBytes": 28,
            }]
        }));
        assert!(!list.to_string().contains("sk-live-secret"), "{list}");

        let cleared = redacted(json!({
            "removedCount": 1,
            "removedKeys": ["provider"],
            "note": "password=hunter2"
        }));
        assert!(!cleared.to_string().contains("hunter2"), "{cleared}");
    }
}
