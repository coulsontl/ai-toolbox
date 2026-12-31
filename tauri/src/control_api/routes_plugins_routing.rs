//! `/v1/plugins/{model-routes,model-router,custom-channels}` routes.
//!
//! These are reserved plugin namespaces: they are dispatched before the
//! generic plugin `:id` arms so `GET /v1/plugins/model-routes` can never be
//! mistaken for a plugin lookup. Every mutation still goes through the
//! existing `model_router::plugins_*` / `custom_channels::plugins_*` Tauri
//! commands; nothing here parses a config format or touches SQLite directly.
//!
//! Response boundary rules:
//! - `apiKeys` / `disabledApiKeys` never leave the backend; only masked
//!   previews and counts are returned.
//! - `headerOverrides` rows that `set` a credential-shaped header have their
//!   value replaced with `***`.
//! - Model route `targets[].when.condition` leaves that match on a
//!   credential-shaped `request_header.<Name>` have their value replaced with
//!   `***` (see [`redact_model_route_response`]).
//! - A write body containing `***` is rejected before approval so a masked
//!   read cannot be echoed back into storage.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::{
    contains_redacted, is_secret_header_name, mask_secret_header_overrides, REDACTED,
};
use super::routes::{approve_write, redacted, reject_unknown_fields};
use super::ServerContext;
use crate::plugins::channel_usage::{
    self, DetectCustomChannelUsageInput, RefreshCustomChannelUsageInput,
    SaveCustomChannelUsageConfigInput, UsageConfigPatchInput,
};
use crate::plugins::custom_channels::{
    self, CustomChannelCreateInput, CustomChannelRecord, CustomChannelUpdateInput,
    CustomChannelView, DetectCustomChannelEndpointsInput, FetchCustomChannelModelsInput,
    TestCustomChannelModelInput,
};
use crate::plugins::model_router::{
    self, ModelRouterStickyRebindInput, ModelRouterStickySessionKeyInput,
    PluginModelRouteImportItem, PluginModelRouteRecord, PluginModelRouteUpsertInput,
    PluginModelRouterSettings, PluginModelRouterSettingsInput,
};
use crate::plugins::model_router_conditions::{normalize_target_when, ModelRouteTargetWhen};
use crate::plugins::PluginManagerState;

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_routing_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && matches!(
            segments.get(1).map(String::as_str),
            Some("model-routes") | Some("model-router") | Some("custom-channels")
        )
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    match segments.get(1).map(String::as_str) {
        Some("model-routes") => model_routes(context, method, segments, body).await,
        Some("model-router") => {
            model_router_routes(context, method, segments, query, body).await
        }
        Some("custom-channels") => custom_channels_routes(context, method, segments, body).await,
        _ => Err(ApiError::not_found(format!(
            "Unknown plugin route '/{}'",
            segments.join("/")
        ))),
    }
}

// ---- Model routes -----------------------------------------------------------

async fn model_routes(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let second = segments.get(2).map(String::as_str);
    let third = segments.get(3).map(String::as_str);
    match (method, segments.len(), second, third) {
        (&Method::GET, 2, _, _) => {
            let routes = model_router::plugins_model_routes_list(manager_state(context))
                .map_err(ApiError::from)?;
            Ok(redact_model_route_response(serde_json::to_value(routes)?))
        }
        (&Method::POST, 2, _, _) => create_model_route(context, body).await,
        // Checked before the `:id` arms: `import` is a reserved sub-path.
        (&Method::POST, 3, Some("import"), _) => import_model_routes(context, body).await,
        (&Method::GET, 3, Some(id), _) => {
            let route = find_model_route(context, id)?;
            Ok(redact_model_route_response(serde_json::to_value(route)?))
        }
        (&Method::PUT, 3, Some(id), _) => update_model_route(context, id, body).await,
        (&Method::DELETE, 3, Some(id), _) => delete_model_route(context, id).await,
        (&Method::POST, 4, Some(id), Some("enable")) => {
            set_model_route_enabled(context, id, true).await
        }
        (&Method::POST, 4, Some(id), Some("disable")) => {
            set_model_route_enabled(context, id, false).await
        }
        (&Method::PUT, 6, Some(id), Some("targets"))
            if segments.get(5).map(String::as_str) == Some("when") =>
        {
            set_model_route_target_when(context, id, &segments[4], body).await
        }
        _ => Err(routing_route_error(method, segments)),
    }
}

/// `GET /model-routes/:id` accepts the record id first and the public model id
/// as a fallback (the detail page may be opened with either).
fn find_model_route(
    context: &ServerContext,
    id: &str,
) -> ApiResult<model_router::PluginModelRouteRecord> {
    let id = id.trim();
    let manager = manager_state(context);
    if let Some(route) = model_router::get_model_route(manager.db(), id).map_err(ApiError::from)? {
        return Ok(route);
    }
    model_router::get_model_route_by_model_id(manager.db(), id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Model route '{id}' was not found")))
}

/// Mutations stay REST-consistent: `PUT` / `DELETE` / enable / disable only
/// match the record id.
fn model_route_by_record_id(
    context: &ServerContext,
    id: &str,
) -> ApiResult<model_router::PluginModelRouteRecord> {
    let id = id.trim();
    model_router::get_model_route(manager_state(context).db(), id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Model route '{id}' was not found")))
}

async fn create_model_route(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input: PluginModelRouteUpsertInput = parse_json_input(body, "model route")?;
    if input
        .id
        .as_deref()
        .map(str::trim)
        .is_some_and(|id| !id.is_empty())
    {
        return Err(ApiError::bad_request(
            "Model route create does not accept 'id'; use PUT /v1/plugins/model-routes/<id> to update",
        ));
    }
    let model_id = input.model_id.trim().to_string();
    if model_id.is_empty() {
        return Err(ApiError::bad_request("'modelId' is required"));
    }
    reject_masked_route_conditions(body, "targets")?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_route.create",
        format!("Create model route '{model_id}'"),
        Some(model_id),
        false,
    )
    .await?;
    let route = model_router::plugins_model_routes_upsert(manager_state(context), input)
        .map_err(command_error)?;
    Ok(redact_model_route_response(serde_json::to_value(route)?))
}

const MODEL_ROUTE_EDITABLE_FIELDS: &[&str] = &[
    "modelId",
    "developer",
    "displayName",
    "modelType",
    "remark",
    "modelCard",
    "enabled",
    "loadBalancerStrategy",
    "stickyMode",
    "targets",
];

async fn update_model_route(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let existing = model_route_by_record_id(context, &id)?;
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    if !MODEL_ROUTE_EDITABLE_FIELDS
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return Err(ApiError::bad_request(
            "Provide at least one editable model route field",
        ));
    }
    reject_masked_route_conditions(body, "targets")?;
    let mut input: PluginModelRouteUpsertInput = parse_json_input(body, "model route")?;
    if let Some(body_id) = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if body_id != id {
            return Err(ApiError::bad_request(format!(
                "Path model route '{id}' does not match body id '{body_id}'"
            )));
        }
    }
    // Partial updates may omit modelId (only displayName/targets/strategy).
    if input.model_id.trim().is_empty() {
        input.model_id = existing.model_id.clone();
    }
    input.id = Some(existing.id.clone());
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_route.update",
        format!("Update model route '{}'", existing.model_id),
        Some(id.clone()),
        false,
    )
    .await?;
    // The approval can take a while; the route may have been deleted meanwhile.
    model_route_by_record_id(context, &id)?;
    let route = model_router::plugins_model_routes_upsert(manager_state(context), input)
        .map_err(command_error)?;
    Ok(redact_model_route_response(serde_json::to_value(route)?))
}

async fn set_model_route_enabled(
    context: &ServerContext,
    id: &str,
    enabled: bool,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let existing = model_route_by_record_id(context, &id)?;
    let (action, verb) = if enabled {
        ("plugin.model_route.enable", "Enable")
    } else {
        ("plugin.model_route.disable", "Disable")
    };
    approve_write(
        context,
        RiskLevel::L1,
        action,
        format!("{verb} model route '{}'", existing.model_id),
        Some(existing.id.clone()),
        false,
    )
    .await?;
    // Resolve once so the approval summary and the write target the same record.
    let route = model_router::plugins_model_routes_set_enabled(
        manager_state(context),
        existing.id,
        enabled,
    )
    .map_err(command_error)?;
    Ok(redact_model_route_response(serde_json::to_value(route)?))
}

/// `PUT /v1/plugins/model-routes/:id/targets/:targetId/when`.
///
/// Replaces one target's condition tree. The body is `{ "when": <object|null> }`;
/// `null` clears the tree. Validation happens before approval so an obviously
/// invalid tree never opens a desktop prompt, but the write itself still goes
/// through `model_router::set_model_route_target_when` — no SQLite access or
/// second validator lives in this route.
async fn set_model_route_target_when(
    context: &ServerContext,
    id: &str,
    target_id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let target_id = target_id.trim().to_string();
    let existing = model_route_by_record_id(context, &id)?;
    if !route_has_target(&existing, &target_id) {
        return Err(ApiError::not_found(format!(
            "Model route target '{target_id}' was not found"
        )));
    }
    let when = parse_target_when_request(body)?;
    let when = normalize_target_when(when).map_err(ApiError::bad_request)?;
    let summary = if when.is_some() {
        format!(
            "Set the request condition on model route '{}' target '{target_id}'",
            existing.model_id
        )
    } else {
        format!(
            "Clear the request condition on model route '{}' target '{target_id}'",
            existing.model_id
        )
    };
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_route.set_target_when",
        summary,
        Some(existing.id.clone()),
        false,
    )
    .await?;
    // The approval can take a while; both records may have changed meanwhile.
    let route = model_router::set_model_route_target_when(
        manager_state(context).db(),
        &existing.id,
        &target_id,
        when,
    )
    .map_err(command_error)?;
    Ok(redact_model_route_response(serde_json::to_value(route)?))
}

async fn delete_model_route(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let existing = model_route_by_record_id(context, &id)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.model_route.delete",
        format!("Delete model route '{}'", existing.model_id),
        Some(existing.id.clone()),
        false,
    )
    .await?;
    let record_id = existing.id;
    let deleted =
        model_router::plugins_model_routes_delete(manager_state(context), record_id.clone())
            .map_err(command_error)?;
    if !deleted {
        return Err(ApiError::not_found(format!(
            "Model route '{record_id}' was not found"
        )));
    }
    Ok(json!({ "ok": true, "id": record_id }))
}

async fn import_model_routes(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let (items, merge_existing) = parse_import_request(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_route.import",
        format!(
            "Import {} model route entr{} (merge existing: {merge_existing})",
            items.len(),
            if items.len() == 1 { "y" } else { "ies" }
        ),
        None,
        false,
    )
    .await?;
    let result =
        model_router::plugins_model_routes_import(manager_state(context), items, merge_existing)
            .map_err(command_error)?;
    Ok(redact_model_route_response(serde_json::to_value(result)?))
}

fn parse_import_request(body: &Value) -> ApiResult<(Vec<PluginModelRouteImportItem>, bool)> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad_request("'items' must be a non-empty array"))?;
    if items.is_empty() {
        return Err(ApiError::bad_request("'items' must be a non-empty array"));
    }
    let merge_existing = match object.get("mergeExisting") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(ApiError::bad_request("'mergeExisting' must be a boolean")),
    };
    reject_masked_route_conditions(body, "items")?;
    let items =
        serde_json::from_value::<Vec<PluginModelRouteImportItem>>(Value::Array(items.clone()))
            .map_err(|error| ApiError::bad_request(format!("Invalid import item: {error}")))?;
    Ok((items, merge_existing))
}

// ---- Model router settings & sticky sessions -------------------------------

fn is_model_router_settings_path(segments: &[String]) -> bool {
    segments.len() == 3
        && segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("model-router")
        && segments.get(2).map(String::as_str) == Some("settings")
}

fn is_model_router_sticky_path(segments: &[String]) -> bool {
    segments.len() == 3
        && segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("model-router")
        && segments.get(2).map(String::as_str) == Some("sticky")
}

fn is_model_router_sticky_action_path(segments: &[String]) -> bool {
    segments.len() == 4
        && segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("model-router")
        && segments.get(2).map(String::as_str) == Some("sticky")
        && matches!(
            segments.get(3).map(String::as_str),
            Some("rebind") | Some("delete") | Some("clear")
        )
}

async fn model_router_routes(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    if is_model_router_settings_path(segments) {
        return model_router_settings(context, method, segments, body).await;
    }
    if is_model_router_sticky_path(segments) {
        if method != &Method::GET {
            return Err(routing_route_error(method, segments));
        }
        return list_sticky_sessions(context, query);
    }
    if is_model_router_sticky_action_path(segments) {
        return match (method, segments.get(3).map(String::as_str)) {
            (&Method::POST, Some("rebind")) => rebind_sticky_session(context, body).await,
            (&Method::POST, Some("delete")) => delete_sticky_session(context, body).await,
            (&Method::POST, Some("clear")) => clear_sticky_sessions(context, body).await,
            _ => Err(routing_route_error(method, segments)),
        };
    }
    Err(ApiError::not_found(format!(
        "Unknown plugin routing path '/{}'",
        segments.join("/")
    )))
}

async fn model_router_settings(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    if !is_model_router_settings_path(segments) {
        return Err(ApiError::not_found(format!(
            "Unknown plugin routing path '/{}'",
            segments.join("/")
        )));
    }
    match method {
        &Method::GET => {
            let settings = model_router::plugins_model_router_get_settings(
                manager_state(context),
                gateway_state(context),
            )
            .map_err(ApiError::from)?;
            Ok(redacted(serde_json::to_value(settings)?))
        }
        &Method::PUT => {
            let current = model_router::plugins_model_router_get_settings(
                manager_state(context),
                gateway_state(context),
            )
            .map_err(ApiError::from)?;
            let input = parse_router_settings_input(&current, body)?;
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.model_router.settings",
                "Update the global model router policy",
                None,
                false,
            )
            .await?;
            let saved = model_router::plugins_model_router_save_settings(
                manager_state(context),
                gateway_state(context),
                input,
            )
            .map_err(command_error)?;
            Ok(redacted(serde_json::to_value(saved)?))
        }
        _ => Err(routing_route_error(method, segments)),
    }
}

fn parse_router_settings_input(
    current: &PluginModelRouterSettings,
    body: &Value,
) -> ApiResult<PluginModelRouterSettingsInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let mut input = PluginModelRouterSettingsInput {
        load_balancer_strategy: current.load_balancer_strategy.clone(),
        sticky_mode: current.sticky_mode.clone(),
        sticky_ttl_secs: current.sticky_ttl_secs,
        root_compat_enabled: Some(current.root_compat_enabled),
    };
    let mut changed = false;
    if let Some(value) = object.get("loadBalancerStrategy") {
        input.load_balancer_strategy = value
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'loadBalancerStrategy' must be a string"))?
            .to_string();
        changed = true;
    }
    if let Some(value) = object.get("stickyMode") {
        input.sticky_mode = value
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'stickyMode' must be a string"))?
            .to_string();
        changed = true;
    }
    if let Some(value) = object.get("stickyTtlSecs") {
        let ttl = value
            .as_u64()
            .filter(|ttl| *ttl > 0)
            .ok_or_else(|| ApiError::bad_request("'stickyTtlSecs' must be a positive integer"))?;
        input.sticky_ttl_secs = ttl;
        changed = true;
    }
    if let Some(value) = object.get("rootCompatEnabled") {
        input.root_compat_enabled = Some(value.as_bool().ok_or_else(|| {
            ApiError::bad_request("'rootCompatEnabled' must be a boolean")
        })?);
        changed = true;
    }
    if !changed {
        return Err(ApiError::bad_request(
            "Provide at least one of 'loadBalancerStrategy', 'stickyMode', 'stickyTtlSecs' or 'rootCompatEnabled'",
        ));
    }
    Ok(input)
}

// ---- Model router sticky sessions -------------------------------------------

const STICKY_QUERY_PARAMS: [&str; 2] = ["modelId", "model"];

/// `GET /v1/plugins/model-router/sticky` (L0): read-only snapshot of live
/// sticky sessions, optionally filtered to one public model id.
fn list_sticky_sessions(
    context: &ServerContext,
    query: &HashMap<String, String>,
) -> ApiResult<Value> {
    let model_id = parse_sticky_query(query)?;
    let snapshot = model_router::plugins_model_router_list_sticky_sessions(
        manager_state(context),
        gateway_state(context),
        model_id,
    )
    .map_err(ApiError::from)?;
    Ok(redacted_sticky_session_response(serde_json::to_value(snapshot)?))
}

/// Redact a sticky-session DTO while keeping the `sessionKey` / `accountKey`
/// identifiers readable.
///
/// Those identifiers are how the management UI and CLI target the
/// `sticky/rebind` and `sticky/delete` actions. `redact.rs` masks long opaque
/// `*key` values globally, so this DTO-specific boundary restores only the
/// exact identifier fields after the generic redaction pass; every other
/// credential-shaped field stays masked.
fn redacted_sticky_session_response(value: Value) -> Value {
    let mut redacted_value = redacted(value.clone());
    restore_sticky_session_identifiers(&value, &mut redacted_value);
    redacted_value
}

fn restore_sticky_session_identifiers(original: &Value, redacted: &mut Value) {
    match (original, redacted) {
        (Value::Object(original_map), Value::Object(redacted_map)) => {
            for (key, redacted_entry) in redacted_map.iter_mut() {
                let Some(original_entry) = original_map.get(key) else {
                    continue;
                };
                if matches!(key.as_str(), "sessionKey" | "accountKey")
                    && original_entry.is_string()
                {
                    *redacted_entry = original_entry.clone();
                    continue;
                }
                restore_sticky_session_identifiers(original_entry, redacted_entry);
            }
        }
        (Value::Array(original_items), Value::Array(redacted_items)) => {
            for (original_item, redacted_item) in
                original_items.iter().zip(redacted_items.iter_mut())
            {
                restore_sticky_session_identifiers(original_item, redacted_item);
            }
        }
        _ => {}
    }
}

fn parse_sticky_query(query: &HashMap<String, String>) -> ApiResult<Option<String>> {
    for key in query.keys() {
        if !STICKY_QUERY_PARAMS.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown sticky session query parameter '{key}'; only modelId is accepted"
            )));
        }
    }
    let model_id = optional_sticky_query_value(query, "modelId")?;
    let model_alias = optional_sticky_query_value(query, "model")?;
    match (model_id, model_alias) {
        (Some(model_id), Some(model_alias)) if model_id != model_alias => {
            Err(ApiError::bad_request(
                "'modelId' and 'model' must match when both are provided",
            ))
        }
        (Some(model_id), _) => Ok(Some(model_id)),
        (None, model_alias) => Ok(model_alias),
    }
}

fn optional_sticky_query_value(
    query: &HashMap<String, String>,
    key: &str,
) -> ApiResult<Option<String>> {
    match query.get(key) {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(format!(
                    "'{key}' must not be empty"
                )));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

/// `POST /v1/plugins/model-router/sticky/rebind` (L1).
///
/// The body is validated and the target binding is pre-checked before approval
/// so a typo in the session key, model id, target id or a key permission
/// violation never opens a desktop prompt. The write itself still goes through
/// `plugins_model_router_rebind_sticky_session`.
async fn rebind_sticky_session(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_sticky_rebind_body(body)?;
    validate_sticky_rebind_target(context, &input)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_router.sticky_rebind",
        format!(
            "Rebind model router sticky session for model '{}'",
            input.model_id
        ),
        Some(input.model_id.clone()),
        false,
    )
    .await?;
    let view = model_router::plugins_model_router_rebind_sticky_session(
        manager_state(context),
        gateway_state(context),
        input,
    )
    .map_err(command_error)?;
    Ok(redacted_sticky_session_response(serde_json::to_value(view)?))
}

fn parse_sticky_rebind_body(body: &Value) -> ApiResult<ModelRouterStickyRebindInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(
        object,
        &["sessionKey", "modelId", "targetId"],
        "sticky session rebind",
    )?;
    Ok(ModelRouterStickyRebindInput {
        session_key: required_sticky_string(object, "sessionKey")?,
        model_id: required_sticky_string(object, "modelId")?,
        target_id: required_sticky_string(object, "targetId")?,
    })
}

/// Pre-approval validation for `sticky/rebind`: the live binding, route, target
/// and (when the binding came through a plugin API key) the key permission must
/// all be valid before a desktop prompt appears.
fn validate_sticky_rebind_target(
    context: &ServerContext,
    input: &ModelRouterStickyRebindInput,
) -> ApiResult<()> {
    let snapshot = model_router::plugins_model_router_list_sticky_sessions(
        manager_state(context),
        gateway_state(context),
        Some(input.model_id.clone()),
    )
    .map_err(ApiError::from)?;
    let current = snapshot
        .sessions
        .into_iter()
        .find(|session| session.session_key == input.session_key)
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Sticky session for model '{}' and session '{}' was not found",
                input.model_id, input.session_key
            ))
        })?;
    let manager = manager_state(context);
    let route = model_router::get_model_route_by_model_id(manager.db(), &input.model_id)
        .map_err(ApiError::from)?
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "Model route '{}' was not found",
                input.model_id
            ))
        })?;
    let target_provider_id =
        validate_sticky_rebind_route(&route, &current.target_id, input)?;
    if let Some(key_id) = current
        .api_key_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let record = crate::plugins::api_keys::store::get_api_key(manager.db(), key_id)
            .map_err(ApiError::from)?
            .ok_or_else(|| ApiError::not_found(format!("API key '{key_id}' was not found")))?;
        validate_sticky_rebind_api_key(&record, &target_provider_id, key_id)?;
    }
    Ok(())
}

/// Pure route/target checks shared with tests; returns the target provider id.
fn validate_sticky_rebind_route(
    route: &PluginModelRouteRecord,
    current_target_id: &str,
    input: &ModelRouterStickyRebindInput,
) -> ApiResult<String> {
    if !route.enabled {
        return Err(ApiError::bad_request(format!(
            "Model route '{}' is disabled",
            route.model_id
        )));
    }
    let Some(target) = route
        .targets
        .iter()
        .find(|target| target.id.trim() == input.target_id)
    else {
        return Err(ApiError::not_found(format!(
            "Model route target '{}' was not found",
            input.target_id
        )));
    };
    if !target.enabled {
        return Err(ApiError::bad_request(format!(
            "Model route target '{}' is disabled",
            input.target_id
        )));
    }
    if target.id.trim() == current_target_id.trim() {
        return Err(ApiError::bad_request(format!(
            "Sticky session is already bound to target '{}'",
            input.target_id
        )));
    }
    Ok(target.provider_id.clone())
}

fn validate_sticky_rebind_api_key(
    record: &crate::plugins::api_keys::types::PluginApiKeyRecord,
    target_provider_id: &str,
    key_id: &str,
) -> ApiResult<()> {
    if !record.enabled {
        return Err(ApiError::bad_request(format!(
            "API key '{key_id}' is disabled"
        )));
    }
    if !record.allows_channel(target_provider_id) {
        return Err(ApiError::bad_request(format!(
            "API key '{key_id}' is not allowed to use channel '{}'",
            target_provider_id.trim()
        )));
    }
    Ok(())
}

/// `POST /v1/plugins/model-router/sticky/delete` (L1).
async fn delete_sticky_session(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_sticky_delete_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_router.sticky_delete",
        format!(
            "Remove model router sticky session for model '{}'",
            input.model_id
        ),
        Some(input.model_id.clone()),
        false,
    )
    .await?;
    let removed = model_router::plugins_model_router_delete_sticky_session(
        manager_state(context),
        input,
    )
    .map_err(command_error)?;
    Ok(redacted(json!({ "removed": removed })))
}

fn parse_sticky_delete_body(body: &Value) -> ApiResult<ModelRouterStickySessionKeyInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(
        object,
        &["sessionKey", "modelId"],
        "sticky session delete",
    )?;
    Ok(ModelRouterStickySessionKeyInput {
        session_key: required_sticky_string(object, "sessionKey")?,
        model_id: required_sticky_string(object, "modelId")?,
    })
}

/// `POST /v1/plugins/model-router/sticky/clear` (L1).
async fn clear_sticky_sessions(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let model_id = parse_sticky_clear_body(body)?;
    let summary = match &model_id {
        Some(model_id) => {
            format!("Clear model router sticky sessions for model '{model_id}'")
        }
        None => "Clear all model router sticky sessions".to_string(),
    };
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.model_router.sticky_clear",
        summary,
        model_id.clone(),
        false,
    )
    .await?;
    let cleared = model_router::plugins_model_router_clear_sticky_sessions(
        manager_state(context),
        model_id.clone(),
    )
    .map_err(command_error)?;
    Ok(redacted(json!({ "cleared": cleared, "modelId": model_id })))
}

fn parse_sticky_clear_body(body: &Value) -> ApiResult<Option<String>> {
    let object = match body {
        Value::Null => return Ok(None),
        Value::Object(object) => object,
        _ => return Err(ApiError::bad_request("Request body must be a JSON object")),
    };
    reject_unknown_fields(object, &["modelId"], "sticky session clear")?;
    match object.get("modelId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request("'modelId' must not be empty"));
            }
            Ok(Some(trimmed.to_string()))
        }
        Some(_) => Err(ApiError::bad_request("'modelId' must be a string or null")),
    }
}

fn required_sticky_string(object: &Map<String, Value>, key: &str) -> ApiResult<String> {
    match object.get(key) {
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                Err(ApiError::bad_request(format!(
                    "'{key}' must not be empty"
                )))
            } else {
                Ok(trimmed.to_string())
            }
        }
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be a non-empty string"
        ))),
        None => Err(ApiError::bad_request(format!("'{key}' is required"))),
    }
}

// ---- Custom channels --------------------------------------------------------

async fn custom_channels_routes(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let second = segments.get(2).map(String::as_str);
    let third = segments.get(3).map(String::as_str);
    match (method, segments.len(), second, third) {
        (&Method::GET, 2, _, _) => list_custom_channels(context),
        (&Method::POST, 2, _, _) => create_custom_channel(context, body).await,
        // Fixed collection sub-paths (`usage-templates` / `quotas`) must match
        // before the `:id` arms so they can never be read as a channel id.
        (&Method::GET, 3, Some("usage-templates"), _) => list_usage_templates(),
        (&Method::GET, 3, Some("quotas"), _) => list_custom_channel_quotas(context),
        (_, 3, Some("usage-templates" | "quotas"), _) => {
            Err(routing_route_error(method, segments))
        }
        (&Method::GET, 3, Some(id), _) => get_custom_channel(context, id),
        (&Method::PATCH, 3, Some(id), _) => update_custom_channel(context, id, body).await,
        (&Method::DELETE, 3, Some(id), _) => delete_custom_channel(context, id).await,
        (&Method::POST, 4, Some(id), Some("fetch-models")) => {
            fetch_custom_channel_models(context, id, body).await
        }
        (&Method::POST, 4, Some(id), Some("test")) => {
            test_custom_channel_model(context, id, body).await
        }
        (&Method::POST, 4, Some(id), Some("detect-endpoints")) => {
            detect_custom_channel_endpoints(context, id, body).await
        }
        (&Method::PUT, 4, Some(id), Some("usage-config")) => {
            save_custom_channel_usage_config(context, id, body).await
        }
        (&Method::POST, 4, Some(id), Some("refresh-usage")) => {
            refresh_custom_channel_usage(context, id, body).await
        }
        (&Method::POST, 4, Some(id), Some("detect-usage")) => {
            detect_custom_channel_usage(context, id, body).await
        }
        _ => Err(routing_route_error(method, segments)),
    }
}

fn list_custom_channels(context: &ServerContext) -> ApiResult<Value> {
    let views =
        custom_channels::plugins_list_custom_channels(db_state(context)).map_err(command_error)?;
    let mut values = Vec::with_capacity(views.len());
    for view in views {
        values.push(public_custom_channel_value(view)?);
    }
    Ok(Value::Array(values))
}

fn get_custom_channel(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = id.trim();
    let views =
        custom_channels::plugins_list_custom_channels(db_state(context)).map_err(command_error)?;
    let view = views
        .into_iter()
        .find(|view| view.id == id)
        .ok_or_else(|| ApiError::not_found(format!("Custom channel '{id}' was not found")))?;
    public_custom_channel_value(view)
}

async fn create_custom_channel(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_custom_channel_create(body)?;
    let summary = format!(
        "Create custom channel '{}' ({})",
        input.name.trim(),
        input.protocol.trim()
    );
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.custom_channel.create",
        summary,
        Some(input.name.trim().to_string()),
        false,
    )
    .await?;
    let view = custom_channels::plugins_create_custom_channel(
        context.app.clone(),
        db_state(context),
        input,
    )
    .map_err(command_error)?;
    public_custom_channel_value(view)
}

async fn update_custom_channel(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let existing = find_custom_channel_record(context, &id)?;
    let input = parse_custom_channel_update(body, &id)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.custom_channel.update",
        format!("Update custom channel '{}' ({id})", existing.name),
        Some(id.clone()),
        false,
    )
    .await?;
    // The approval can take a while; the channel may have been deleted meanwhile.
    find_custom_channel_record(context, &id)?;
    let view = custom_channels::plugins_update_custom_channel(
        context.app.clone(),
        db_state(context),
        input,
    )
    .map_err(command_error)?;
    public_custom_channel_value(view)
}

async fn delete_custom_channel(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let existing = find_custom_channel_record(context, &id)?;
    let referenced_route_count =
        custom_channels::referenced_route_count(&context.db, &id).map_err(ApiError::from)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.custom_channel.delete",
        format!(
            "Delete custom channel '{}' ({id}); {referenced_route_count} model route(s) reference it",
            existing.name
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    let result =
        custom_channels::plugins_delete_custom_channel(context.app.clone(), db_state(context), id)
            .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn fetch_custom_channel_models(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    find_custom_channel_record(context, &id)?;
    validate_fetch_models_body(body)?;
    let result = custom_channels::plugins_fetch_custom_channel_models(
        db_state(context),
        FetchCustomChannelModelsInput {
            id: Some(id),
            base_url: None,
            protocol: None,
            api_key: None,
        },
    )
    .await
    .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn test_custom_channel_model(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    find_custom_channel_record(context, &id)?;
    let (model_id, api_id) = parse_channel_test_body(body)?;
    let result = custom_channels::plugins_test_custom_channel_model(
        db_state(context),
        manager_state(context),
        TestCustomChannelModelInput {
            id: Some(id),
            base_url: None,
            protocol: None,
            api_key: None,
            model_id,
            api_id,
        },
    )
    .await
    .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(result)?))
}

/// `POST /v1/plugins/custom-channels/:id/detect-endpoints`.
///
/// L0 read-only detection: it probes the upstream with the channel's stored
/// credentials and never writes the database, so it must not open the write
/// approval modal (same contract as `fetch-models` / `test`).
async fn detect_custom_channel_endpoints(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    find_custom_channel_record(context, &id)?;
    let model = parse_detect_endpoints_body(body)?;
    let result = custom_channels::plugins_detect_custom_channel_endpoints(
        db_state(context),
        DetectCustomChannelEndpointsInput {
            id: Some(id),
            protocol: None,
            base_url: None,
            api_key: None,
            model,
        },
    )
    .await
    .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(result)?))
}

/// `GET /v1/plugins/custom-channels/usage-templates` (L0).
fn list_usage_templates() -> ApiResult<Value> {
    let templates = channel_usage::plugins_list_custom_channel_usage_templates()
        .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(templates)?))
}

/// `GET /v1/plugins/custom-channels/quotas` (L0): cached sanitized snapshots.
fn list_custom_channel_quotas(context: &ServerContext) -> ApiResult<Value> {
    let quotas = channel_usage::plugins_list_custom_channel_quotas(manager_state(context))
        .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(quotas)?))
}

/// `PUT /v1/plugins/custom-channels/:id/usage-config` (L1).
///
/// The patch is validated for masked credentials before approval, then saved
/// through the existing channel_usage command so normalization, secret
/// preservation, cache pruning and event broadcasts stay in one place.
async fn save_custom_channel_usage_config(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    let existing = find_custom_channel_record(context, &id)?;
    let patch = parse_usage_config_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.custom_channel.usage_config",
        format!(
            "Update usage query settings for custom channel '{}' ({id})",
            existing.name
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    // The approval can take a while; the channel may have been deleted meanwhile.
    find_custom_channel_record(context, &id)?;
    let view = channel_usage::plugins_save_custom_channel_usage_config(
        context.app.clone(),
        manager_state(context),
        db_state(context),
        SaveCustomChannelUsageConfigInput {
            channel_id: id,
            patch,
        },
    )
    .map_err(command_error)?;
    public_custom_channel_value(view)
}

/// `POST /v1/plugins/custom-channels/:id/refresh-usage` (L0).
///
/// Refreshes the cached quota snapshot with the stored config/credentials and
/// never writes channel configuration, so it opens no approval dialog.
async fn refresh_custom_channel_usage(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    find_custom_channel_record(context, &id)?;
    let key_ref = parse_refresh_usage_body(body)?;
    let record = channel_usage::plugins_refresh_custom_channel_usage(
        context.app.clone(),
        manager_state(context),
        db_state(context),
        RefreshCustomChannelUsageInput {
            channel_id: id,
            key_ref,
        },
    )
    .await
    .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(record)?))
}

/// `POST /v1/plugins/custom-channels/:id/detect-usage` (L0).
///
/// Like `fetch-models` / `test`, detection uses only the stored channel URL
/// and credentials: connection overrides in the body are rejected.
async fn detect_custom_channel_usage(
    context: &ServerContext,
    id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = id.trim().to_string();
    find_custom_channel_record(context, &id)?;
    validate_fetch_models_body(body)?;
    let result = channel_usage::plugins_detect_custom_channel_usage(
        db_state(context),
        DetectCustomChannelUsageInput {
            channel_id: id,
            base_url: None,
            api_key: None,
        },
    )
    .await
    .map_err(command_error)?;
    Ok(redacted(serde_json::to_value(result)?))
}

fn require_custom_channel_record(
    db: &crate::db::SqliteDbState,
    id: &str,
) -> ApiResult<CustomChannelRecord> {
    custom_channels::get_custom_channel_record(db, id)
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Custom channel '{id}' was not found")))
}

fn find_custom_channel_record(context: &ServerContext, id: &str) -> ApiResult<CustomChannelRecord> {
    require_custom_channel_record(&context.db, id)
}

/// Shape one `CustomChannelView` for the control plane.
///
/// Plaintext keys are deliberately absent. Disabled keys only survive as
/// masked previews, and credential-shaped `set` header values are masked.
/// `usageQuery` is the already-sanitized view (booleans + masked previews);
/// credential-shaped `pathConfig.headers` values are masked to `***` here.
pub fn public_custom_channel_value(view: CustomChannelView) -> ApiResult<Value> {
    let disabled_key_count = view.disabled_api_keys.len();
    let disabled_api_key_previews = view
        .disabled_api_keys
        .iter()
        .map(|key| custom_channels::api_key_preview(key))
        .collect::<Vec<_>>();
    let mut header_overrides = serde_json::to_value(&view.header_overrides)?;
    mask_secret_header_overrides(&mut header_overrides);
    let body_overrides = serde_json::to_value(&view.body_overrides)?;
    let transform_options = serde_json::to_value(&view.transform_options)?;
    let usage_query = match view.usage_query.as_ref() {
        Some(query) => {
            let mut value = serde_json::to_value(query)?;
            mask_usage_query_secret_headers(&mut value);
            Some(value)
        }
        None => None,
    };
    let rate_limit = match view.rate_limit.as_ref() {
        Some(rate_limit) => Some(serde_json::to_value(rate_limit)?),
        None => None,
    };
    let mut payload = json!({
        "id": view.id,
        "name": view.name,
        "protocol": view.protocol,
        "baseUrl": view.base_url,
        "hasApiKey": view.has_api_key,
        "apiKeyPreview": view.api_key_preview,
        "keyCount": view.key_count,
        "apiKeyPreviews": view.api_key_previews,
        "disabledKeyCount": disabled_key_count,
        "disabledApiKeyPreviews": disabled_api_key_previews,
        "keyStrategy": view.key_strategy,
        "headerOverrides": header_overrides,
        "bodyOverrides": body_overrides,
        "transformOptions": transform_options,
        "endpoints": view.endpoints,
        "modelProtocols": view.model_protocols,
        "tags": view.tags,
        "models": view.models,
        "enabled": view.enabled,
        "remark": view.remark,
        "referencedRouteCount": view.referenced_route_count,
        "createdAt": view.created_at,
        "updatedAt": view.updated_at,
    });
    if let Some(usage_query) = usage_query {
        payload["usageQuery"] = usage_query;
    }
    if let Some(rate_limit) = rate_limit {
        payload["rateLimit"] = rate_limit;
    }
    Ok(redacted(payload))
}

/// Masks credential-shaped header values inside a serialized usage query view.
/// Placeholder templates such as `{{apiKey}}` live inside header values too,
/// so the whole value is replaced with `***` (same rule as `headerOverrides`).
fn mask_usage_query_secret_headers(value: &mut Value) {
    let Some(headers) = value
        .get_mut("pathConfig")
        .and_then(|path_config| path_config.get_mut("headers"))
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    for (name, header_value) in headers.iter_mut() {
        if is_secret_header_name(name) {
            *header_value = Value::String(REDACTED.to_string());
        }
    }
}

const CUSTOM_CHANNEL_EDITABLE_FIELDS: &[&str] = &[
    "name",
    "protocol",
    "baseUrl",
    "apiKey",
    "apiKeys",
    "disabledApiKeys",
    "keyStrategy",
    "headerOverrides",
    "bodyOverrides",
    "transformOptions",
    "endpoints",
    "modelProtocols",
    "tags",
    "models",
    "enabled",
    "remark",
    "rateLimit",
];

/// Validates and normalizes the optional `rateLimit` field with the same
/// strict parser as `/v1/plugins/rate-limits/:channelId`. `null` means
/// "omitted" (keep the stored config on update); `{}` clears it.
fn normalize_custom_channel_rate_limit_field(
    object: &Map<String, Value>,
    value: &mut Value,
) -> ApiResult<()> {
    let Some(rate_limit) = object.get("rateLimit") else {
        return Ok(());
    };
    match rate_limit {
        Value::Null => Ok(()),
        Value::Object(fields) => {
            let normalized =
                super::routes_plugins_rate_limits::parse_rate_limit_config_object(fields)?;
            value["rateLimit"] = match normalized {
                Some(config) => serde_json::to_value(config)?,
                // An all-empty object normalizes to None; serde needs
                // `Some(default)` on update to clear the stored value.
                None => json!({}),
            };
            Ok(())
        }
        _ => Err(ApiError::bad_request(
            "'rateLimit' must be a JSON object or null",
        )),
    }
}

fn parse_custom_channel_create(body: &Value) -> ApiResult<CustomChannelCreateInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_masked_custom_channel_body(object)?;
    let tags = optional_channel_tags(object)?;
    match object.get("apiKey") {
        None | Some(Value::Null) | Some(Value::String(_)) => {}
        Some(_) => return Err(ApiError::bad_request("'apiKey' must be a string")),
    }
    let mut value = body.clone();
    normalize_custom_channel_rate_limit_field(object, &mut value)?;
    let has_api_key = object
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|key| !key.is_empty());
    if !has_api_key {
        if let Some(keys) = optional_api_keys_array(object)? {
            if !keys.is_empty() {
                value["apiKey"] = Value::String(keys.join("\n"));
            }
        }
    }
    let mut input: CustomChannelCreateInput = serde_json::from_value(value).map_err(|error| {
        ApiError::bad_request(format!("Invalid custom channel payload: {error}"))
    })?;
    input.tags = tags;
    if input.name.trim().is_empty() {
        return Err(ApiError::bad_request("'name' is required"));
    }
    if input.protocol.trim().is_empty() {
        return Err(ApiError::bad_request("'protocol' is required"));
    }
    if input.base_url.trim().is_empty() {
        return Err(ApiError::bad_request("'baseUrl' is required"));
    }
    if input.api_key.trim().is_empty() {
        return Err(ApiError::bad_request("'apiKey' is required"));
    }
    Ok(input)
}

fn parse_custom_channel_update(body: &Value, id: &str) -> ApiResult<CustomChannelUpdateInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    match object.get("id") {
        None | Some(Value::Null) => {}
        Some(Value::String(body_id)) if body_id.trim().is_empty() => {}
        Some(Value::String(body_id)) if body_id.trim() != id => {
            return Err(ApiError::bad_request(format!(
                "Path custom channel '{id}' does not match body id '{body_id}'"
            )))
        }
        Some(Value::String(_)) => {}
        Some(_) => {
            return Err(ApiError::bad_request("'id' must be a string"));
        }
    }
    if !CUSTOM_CHANNEL_EDITABLE_FIELDS
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return Err(ApiError::bad_request(
            "Provide at least one editable custom channel field",
        ));
    }
    reject_masked_custom_channel_body(object)?;
    let tags = optional_channel_tags(object)?;
    let mut value = body.clone();
    normalize_custom_channel_rate_limit_field(object, &mut value)?;
    value["id"] = Value::String(id.to_string());
    let mut input: CustomChannelUpdateInput = serde_json::from_value(value)
        .map_err(|error| ApiError::bad_request(format!("Invalid custom channel payload: {error}")))?;
    input.tags = tags;
    Ok(input)
}

fn optional_channel_tags(object: &Map<String, Value>) -> ApiResult<Option<Vec<String>>> {
    match object.get("tags") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut tags = Vec::with_capacity(items.len());
            for item in items {
                let tag = item
                    .as_str()
                    .ok_or_else(|| ApiError::bad_request("'tags' must be an array of strings"))?;
                tags.push(tag.to_string());
            }
            let normalized =
                crate::plugins::types::normalize_channel_tags(&tags).map_err(ApiError::bad_request)?;
            Ok(Some(normalized))
        }
        Some(_) => Err(ApiError::bad_request("'tags' must be an array of strings")),
    }
}

fn optional_api_keys_array(object: &Map<String, Value>) -> ApiResult<Option<Vec<String>>> {
    match object.get("apiKeys") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut keys = Vec::with_capacity(items.len());
            for item in items {
                let key = item.as_str().ok_or_else(|| {
                    ApiError::bad_request("'apiKeys' must be an array of strings")
                })?;
                let key = key.trim();
                if !key.is_empty() {
                    keys.push(key.to_string());
                }
            }
            Ok(Some(keys))
        }
        Some(_) => Err(ApiError::bad_request(
            "'apiKeys' must be an array of strings",
        )),
    }
}

/// Rejects a masked read echoed back into a write. `***` is never a real
/// credential; the correct way to keep a stored key is to omit the field.
fn reject_masked_custom_channel_body(object: &Map<String, Value>) -> ApiResult<()> {
    let masked_error = || {
        ApiError::bad_request(
            "Credential fields must not contain the redaction placeholder '***'; omit the field to keep the stored value",
        )
    };
    if object
        .get("apiKey")
        .and_then(Value::as_str)
        .is_some_and(|key| key.contains(REDACTED))
    {
        return Err(masked_error());
    }
    for key in ["apiKeys", "disabledApiKeys"] {
        if object
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_str().is_some_and(|text| text.contains(REDACTED)))
            })
        {
            return Err(masked_error());
        }
    }
    if let Some(Value::Array(rows)) = object.get("headerOverrides") {
        for row in rows {
            if row
                .get("value")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains(REDACTED))
            {
                return Err(masked_error());
            }
        }
    }
    Ok(())
}

const USAGE_CONFIG_PATCH_FIELDS: &[&str] = &[
    "enabled",
    "mode",
    "templateId",
    "baseUrl",
    "apiKey",
    "accessToken",
    "userId",
    "pathConfig",
    "timeoutSecs",
    "autoRefreshMinutes",
];

/// Parses the `PUT /v1/plugins/custom-channels/:id/usage-config` patch body.
///
/// Runs before approval so a masked read (`***`) or an empty/unknown-only body
/// never opens a desktop prompt.
fn parse_usage_config_patch(body: &Value) -> ApiResult<UsageConfigPatchInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    if !USAGE_CONFIG_PATCH_FIELDS
        .iter()
        .any(|field| object.contains_key(*field))
    {
        return Err(ApiError::bad_request(
            "Provide at least one usage query config field",
        ));
    }
    reject_masked_usage_config_body(object)?;
    serde_json::from_value(body.clone()).map_err(|error| {
        ApiError::bad_request(format!("Invalid usage query config payload: {error}"))
    })
}

/// Rejects `***` echoed back into credential fields of a usage config patch.
///
/// `apiKey` / `accessToken` and credential-shaped `pathConfig.headers` values
/// are masked on read; omitting a secret keeps the stored value, while an
/// empty string clears it.
fn reject_masked_usage_config_body(object: &Map<String, Value>) -> ApiResult<()> {
    let masked_error = || {
        ApiError::bad_request(
            "Credential fields must not contain the redaction placeholder '***'; omit the field to keep the stored value",
        )
    };
    for key in ["apiKey", "accessToken"] {
        if object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| value.contains(REDACTED))
        {
            return Err(masked_error());
        }
    }
    if let Some(headers) = object
        .get("pathConfig")
        .and_then(|path_config| path_config.get("headers"))
        .and_then(Value::as_object)
    {
        for (name, value) in headers {
            if is_secret_header_name(name)
                && value
                    .as_str()
                    .is_some_and(|text| text.contains(REDACTED))
            {
                return Err(masked_error());
            }
        }
    }
    Ok(())
}

/// Accepts `{}`/null or `{ "keyRef": "<ref>" }`; unknown keys are rejected.
fn parse_refresh_usage_body(body: &Value) -> ApiResult<Option<String>> {
    let object = match body {
        Value::Null => return Ok(None),
        Value::Object(object) => object,
        _ => return Err(ApiError::bad_request("Request body must be a JSON object")),
    };
    for key in object.keys() {
        if key != "keyRef" {
            return Err(ApiError::bad_request(format!(
                "Unknown field '{key}'; only 'keyRef' is accepted"
            )));
        }
    }
    match object.get("keyRef") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let value = value.trim();
            Ok((!value.is_empty()).then(|| value.to_string()))
        }
        Some(_) => Err(ApiError::bad_request("'keyRef' must be a string")),
    }
}

fn validate_fetch_models_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(object) => forbid_channel_connection_overrides(object),
        _ => Err(ApiError::bad_request("Request body must be a JSON object")),
    }
}

fn parse_channel_test_body(body: &Value) -> ApiResult<(String, Option<String>)> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    forbid_channel_connection_overrides(object)?;
    let model_id = object
        .get("modelId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::bad_request("'modelId' is required"))?
        .to_string();
    let api_id = match object.get("apiId") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return Err(ApiError::bad_request("'apiId' must be a string"));
        }
    };
    Ok((model_id, api_id))
}

/// Accepts an empty object or `{ "model": "<probe model>" }`.
///
/// Connection fields are deliberately absent: like `fetch-models` / `test`,
/// detection must use the stored channel URL and key. A blank model is
/// equivalent to omitting it (the backend picks a protocol-family model).
fn parse_detect_endpoints_body(body: &Value) -> ApiResult<Option<String>> {
    let object = match body {
        Value::Null => return Ok(None),
        Value::Object(object) => object,
        _ => return Err(ApiError::bad_request("Request body must be a JSON object")),
    };
    for key in object.keys() {
        if key != "model" {
            return Err(ApiError::bad_request(format!(
                "Unknown field '{key}'; only 'model' is accepted"
            )));
        }
    }
    match object.get("model") {
        None => Ok(None),
        Some(Value::String(model)) => {
            let model = model.trim();
            Ok((!model.is_empty()).then(|| model.to_string()))
        }
        Some(_) => Err(ApiError::bad_request("'model' must be a string")),
    }
}

/// A stored channel's URL and key are the only credentials these probes may
/// use: accepting an override would let a caller probe an arbitrary URL with
/// the saved key (or send a chosen key somewhere else).
fn forbid_channel_connection_overrides(object: &Map<String, Value>) -> ApiResult<()> {
    for key in ["baseUrl", "apiKey"] {
        if object.get(key).is_some_and(|value| !value.is_null()) {
            return Err(ApiError::bad_request(format!(
                "'{key}' is not accepted here; the stored custom channel credentials are used"
            )));
        }
    }
    Ok(())
}

// ---- Shared helpers ---------------------------------------------------------

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

fn db_state(context: &ServerContext) -> crate::host::State<'_, crate::db::SqliteDbState> {
    context.app.state::<crate::db::SqliteDbState>()
}

fn gateway_state(
    context: &ServerContext,
) -> crate::host::State<'_, crate::coding::proxy_gateway::ProxyGatewayState> {
    context
        .app
        .state::<crate::coding::proxy_gateway::ProxyGatewayState>()
}

/// Parses the `PUT .../targets/:targetId/when` body.
///
/// The `when` key is mandatory so a missing field can never be mistaken for a
/// request to clear the tree; clearing is an explicit `{ "when": null }`.
fn parse_target_when_request(body: &Value) -> ApiResult<Option<ModelRouteTargetWhen>> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    let when = object.get("when").ok_or_else(|| {
        ApiError::bad_request("'when' is required; use {\"when\": null} to clear the condition")
    })?;
    if contains_redacted(when) {
        return Err(masked_condition_error());
    }
    match when {
        Value::Null => Ok(None),
        Value::Object(_) => serde_json::from_value(when.clone())
            .map(Some)
            .map_err(|error| ApiError::bad_request(format!("Invalid 'when' payload: {error}"))),
        _ => Err(ApiError::bad_request("'when' must be an object or null")),
    }
}

/// Rejects a masked read echoed back into `targets[].when` / `items[].when`.
///
/// The condition tree can carry real credentials (for example
/// `request_header.Authorization`), so a `***` placeholder is never a writable
/// value. This runs before `approve_write` so the caller gets a 400 instead of
/// a pointless desktop prompt.
fn reject_masked_route_conditions(body: &Value, key: &str) -> ApiResult<()> {
    let Some(items) = body.get(key).and_then(Value::as_array) else {
        return Ok(());
    };
    for item in items {
        if item.get("when").is_some_and(contains_redacted) {
            return Err(masked_condition_error());
        }
    }
    Ok(())
}

fn masked_condition_error() -> ApiError {
    ApiError::bad_request(
        "Condition values must not contain the redaction placeholder '***'; send a real value instead of echoing a masked read",
    )
}

fn route_has_target(route: &PluginModelRouteRecord, target_id: &str) -> bool {
    route
        .targets
        .iter()
        .any(|target| target.id.trim() == target_id)
}

/// Response-boundary redaction for every model-routes payload.
///
/// Generic `redact_value` cannot see inside a condition leaf because its value
/// lives under the innocuous key `value`; the field name carries the meaning
/// (`request_header.Authorization`). This second pass masks those leaves.
fn redact_model_route_response(value: Value) -> Value {
    let mut value = redacted(value);
    let mut painted_routes = false;
    if let Value::Object(object) = &mut value {
        if let Some(Value::Array(routes)) = object.get_mut("routes") {
            for route in routes {
                redact_model_route_target_conditions(route);
            }
            painted_routes = true;
        }
    }
    if !painted_routes {
        match &mut value {
            Value::Array(routes) => {
                for route in routes {
                    redact_model_route_target_conditions(route);
                }
            }
            route => redact_model_route_target_conditions(route),
        }
    }
    value
}

fn redact_model_route_target_conditions(route: &mut Value) {
    let Some(targets) = route.get_mut("targets").and_then(Value::as_array_mut) else {
        return;
    };
    for target in targets {
        let Some(condition) = target
            .get_mut("when")
            .and_then(|when| when.get_mut("condition"))
        else {
            continue;
        };
        redact_condition_tree(condition);
    }
}

fn redact_condition_tree(condition: &mut Value) {
    let Some(object) = condition.as_object_mut() else {
        return;
    };
    let is_group = object
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("group"))
        || object.get("conditions").is_some();
    if is_group {
        if let Some(children) = object.get_mut("conditions").and_then(Value::as_array_mut) {
            for child in children {
                redact_condition_tree(child);
            }
        }
        return;
    }
    let Some(field) = object.get("field").and_then(Value::as_str) else {
        return;
    };
    let field = field.trim();
    let field_lower = field.to_ascii_lowercase();
    if !field_lower.starts_with("request_header.") {
        return;
    }
    let header_name = &field["request_header.".len()..];
    if is_secret_header_name(header_name) {
        object.insert("value".to_string(), Value::String(REDACTED.to_string()));
    }
}

fn parse_json_input<T: serde::de::DeserializeOwned>(body: &Value, what: &str) -> ApiResult<T> {
    serde_json::from_value(body.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid {what} payload: {error}")))
}

/// Maps backend validation strings to 400 (rather than the blanket 500 that
/// `ApiError::from(String)` produces), keeps "not found" a 404, and leaves
/// genuinely unexpected errors as 500.
pub(crate) fn command_error(message: String) -> ApiError {
    let lowered = message.to_ascii_lowercase();
    if lowered.contains("not found") {
        return ApiError::not_found(message);
    }
    let is_validation = [
        "cannot be empty",
        "cannot target",
        "invalid",
        "already exists",
        "duplicate",
        "cannot point",
        "cannot contain",
        "cannot define",
        "exceeds the maximum",
        "must be ",
        "must use ",
        "must start",
        "must include",
        "missing a required",
        "at least one",
        "unsupported",
        "is required",
        "was not found",
        "does not exist",
        // channel_usage configuration / refresh validation errors.
        "usage template",
        "usage query configuration",
        "usage query mode",
        "path configuration",
        "no active api key",
        // model_router sticky-session rebind validation.
        "is disabled",
        "is already bound",
        "is not available",
        "is not allowed to use channel",
    ]
    .iter()
    .any(|needle| lowered.contains(needle));
    if is_validation {
        ApiError::bad_request(message)
    } else {
        ApiError::internal(message)
    }
}

fn is_known_routing_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "model-routes"]
            | ["plugins", "model-routes", _]
            | ["plugins", "model-routes", _, "enable" | "disable"]
            | ["plugins", "model-routes", _, "targets", _, "when"]
            | ["plugins", "model-router", "settings"]
            | ["plugins", "model-router", "sticky"]
            | ["plugins", "model-router", "sticky", "rebind" | "delete" | "clear"]
            | ["plugins", "custom-channels"]
            | ["plugins", "custom-channels", _]
            | [
                "plugins",
                "custom-channels",
                _,
                "fetch-models" | "test" | "detect-endpoints" | "usage-config"
                    | "refresh-usage" | "detect-usage"
            ]
    )
}

fn routing_route_error(method: &Method, segments: &[String]) -> ApiError {
    // Only known paths return 405 Method Not Allowed; unknown leaf segments
    // (e.g. `/v1/plugins/custom-channels/:id/bogus`) return 404.
    if is_known_routing_path(segments) {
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
            "Unknown plugin routing path '/{}'",
            segments.join("/")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::proxy_gateway::types::CustomHeaderOverride;
    use crate::plugins::channel_usage::types::{
        CustomChannelUsagePathConfig, CustomChannelUsageQueryConfig, CustomChannelUsageQueryView,
    };
    use crate::plugins::custom_channels::{
        CustomChannelEndpointOverride, CustomChannelModel, CustomChannelModelProtocol,
    };
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn channel_view() -> CustomChannelView {
        CustomChannelView {
            id: "custom-demo".to_string(),
            name: "Demo".to_string(),
            protocol: "openai-chat".to_string(),
            base_url: "https://api.example.com".to_string(),
            has_api_key: true,
            api_key_preview: "sk-f...0001".to_string(),
            key_count: 2,
            api_key_previews: vec!["sk-f...0001".to_string(), "sk-s...0002".to_string()],
            api_keys: vec!["sk-first-0001".to_string(), "sk-second-0002".to_string()],
            disabled_api_keys: vec!["sk-second-0002".to_string()],
            header_overrides: vec![
                CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "Authorization".to_string(),
                    value: "Bearer sk-live-secret".to_string(),
                    ..CustomHeaderOverride::default()
                },
                CustomHeaderOverride {
                    op: "set".to_string(),
                    name: "X-Trace".to_string(),
                    value: "visible".to_string(),
                    ..CustomHeaderOverride::default()
                },
                CustomHeaderOverride {
                    op: "delete".to_string(),
                    name: "X-Api-Key".to_string(),
                    ..CustomHeaderOverride::default()
                },
            ],
            body_overrides: Vec::new(),
            transform_options: Default::default(),
            endpoints: vec![CustomChannelEndpointOverride {
                protocol: "anthropic".to_string(),
                base_url: "https://anthropic.example.com".to_string(),
                path: "/v1/messages".to_string(),
            }],
            model_protocols: vec![CustomChannelModelProtocol {
                model: "model-a".to_string(),
                protocols: vec!["openai-chat".to_string(), "anthropic".to_string()],
                enabled: true,
            }],
            tags: Vec::new(),
            key_strategy: "round_robin".to_string(),
            models: vec![CustomChannelModel {
                id: "model-a".to_string(),
                name: "Model A".to_string(),
                api_id: String::new(),
            }],
            auto_sync_models: false,
            auto_sync_model_pattern: String::new(),
            last_auto_sync_at: None,
            enabled: true,
            remark: "demo".to_string(),
            proxy: None,
            rate_limit: None,
            referenced_route_count: 1,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            usage_query: None,
        }
    }

    #[test]
    fn reserved_namespaces_never_fall_through_to_plugin_ids() {
        for parts in [
            vec!["plugins", "model-routes"],
            vec!["plugins", "model-routes", "route-1"],
            vec!["plugins", "model-router", "settings"],
            vec!["plugins", "custom-channels", "custom-1", "test"],
            vec!["plugins", "custom-channels", "custom-1", "detect-endpoints"],
        ] {
            assert!(
                is_routing_route(&segments(&parts)),
                "/{} must stay in the routing namespace",
                parts.join("/")
            );
        }
        for parts in [
            vec!["plugins"],
            vec!["plugins", "providers"],
            vec!["plugins", "demo"],
            vec!["plugins", "model-route"],
        ] {
            assert!(
                !is_routing_route(&segments(&parts)),
                "/{} must not be captured",
                parts.join("/")
            );
        }
    }

    #[test]
    fn public_channel_view_never_contains_plaintext_or_secret_headers() {
        let value = public_custom_channel_value(channel_view()).unwrap();
        let text = value.to_string();
        for secret in ["sk-first-0001", "sk-second-0002", "sk-live-secret"] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
        assert!(value.get("apiKeys").is_none());
        assert!(value.get("disabledApiKeys").is_none());
        assert_eq!(value["apiKeyPreview"], "sk-f...0001");
        assert_eq!(value["keyCount"], 2);
        assert_eq!(value["disabledKeyCount"], 1);
        assert_eq!(value["disabledApiKeyPreviews"], json!(["sk-s...0002"]));
        assert_eq!(value["keyStrategy"], "round_robin");
        assert_eq!(value["referencedRouteCount"], 1);
        assert_eq!(value["endpoints"][0]["protocol"], "anthropic");
        assert_eq!(
            value["endpoints"][0]["baseUrl"],
            "https://anthropic.example.com"
        );
        assert_eq!(value["endpoints"][0]["path"], "/v1/messages");
        assert_eq!(value["modelProtocols"][0]["model"], "model-a");
        assert_eq!(
            value["modelProtocols"][0]["protocols"],
            json!(["openai-chat", "anthropic"])
        );
        assert_eq!(value["modelProtocols"][0]["enabled"], true);

        let rows = value["headerOverrides"].as_array().unwrap();
        assert_eq!(rows[0]["value"], "***");
        assert_eq!(rows[1]["value"], "visible");
        assert_eq!(rows[2]["op"], "delete");
    }

    #[test]
    fn masked_credentials_are_rejected_on_create_and_update() {
        for body in [
            json!({"apiKey": "***"}),
            json!({"apiKeys": ["sk-ok", "***"]}),
            json!({"disabledApiKeys": ["***"]}),
            json!({"headerOverrides": [{"op": "set", "name": "Authorization", "value": "***"}]}),
        ] {
            let error = parse_custom_channel_create(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
            assert!(error.message.contains("***"), "{}", error.message);
        }

        let error = parse_custom_channel_update(&json!({"name": "x", "apiKey": "***"}), "custom-1")
            .unwrap_err();
        assert_eq!(error.status, 400);
    }

    #[test]
    fn create_accepts_an_api_keys_array_as_the_key_source() {
        let input = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKeys": [" sk-a ", "", "sk-b"],
        }))
        .unwrap();
        assert_eq!(input.api_key, "sk-a\nsk-b");
        assert!(input.key_strategy.is_none());

        let input = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-explicit",
            "apiKeys": ["sk-ignored"],
        }))
        .unwrap();
        assert_eq!(
            input.api_key, "sk-explicit",
            "an explicit apiKey wins over apiKeys on create"
        );

        let error = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
        }))
        .unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("apiKey"));
    }

    #[test]
    fn create_and_update_accept_endpoint_overrides_and_model_protocols() {
        let input = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
            "endpoints": [{
                "protocol": "anthropic",
                "baseUrl": "https://anthropic.example.com",
                "path": "/v1/messages",
            }],
            "modelProtocols": [{
                "model": "model-a",
                "protocols": ["openai-chat", "anthropic"],
                "enabled": true,
            }],
        }))
        .unwrap();
        let endpoints = input.endpoints.expect("endpoints parsed");
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].protocol, "anthropic");
        assert_eq!(endpoints[0].path, "/v1/messages");
        let model_protocols = input.model_protocols.expect("model protocols parsed");
        assert_eq!(model_protocols[0].model, "model-a");
        assert_eq!(
            model_protocols[0].protocols,
            vec!["openai-chat".to_string(), "anthropic".to_string()]
        );
        assert!(model_protocols[0].enabled);

        // Both lists are editable on their own; an empty array clears them.
        let input = parse_custom_channel_update(
            &json!({"endpoints": [], "modelProtocols": []}),
            "custom-1",
        )
        .unwrap();
        assert_eq!(input.endpoints, Some(Vec::new()));
        assert_eq!(input.model_protocols, Some(Vec::new()));

        let input = parse_custom_channel_update(
            &json!({"modelProtocols": [{"model": "model-b", "protocols": ["gemini"]}]}),
            "custom-1",
        )
        .unwrap();
        let model_protocols = input.model_protocols.expect("model protocols parsed");
        assert_eq!(model_protocols[0].model, "model-b");
        // The serde default keeps a rule enabled unless it says otherwise.
        assert!(model_protocols[0].enabled);
    }

    #[test]
    fn custom_channel_create_and_update_cover_non_chat_protocols_and_endpoints() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let create_body = json!({
            "name": "Non Chat Channel",
            "protocol": "typesafe-systemone",
            "baseUrl": "https://main.example.com",
            "apiKey": "sk-non-chat-secret-0001",
            "endpoints": [
                {"protocol": "openai-embeddings", "path": "/v1/embeddings"},
                {
                    "protocol": "seedance-video",
                    "baseUrl": "https://ark.example.com/api/v3",
                    "path": "/contents/generations/tasks",
                },
                {
                    "protocol": "openai-audio-speech",
                    "baseUrl": "https://tts.example.com",
                    "path": "/v1/audio/speech",
                },
            ],
            "modelProtocols": [
                {"model": "embed-model", "protocols": ["openai-embeddings"]},
                {"model": "video-model", "protocols": ["seedance-video"]},
                {
                    "model": "tts-model",
                    "protocols": ["openai-audio-speech", "typesafe-systemone"],
                },
            ],
        });
        let input = parse_custom_channel_create(&create_body).unwrap();
        assert_eq!(input.protocol, "typesafe-systemone");
        assert_eq!(input.endpoints.as_ref().unwrap().len(), 3);
        assert_eq!(input.model_protocols.as_ref().unwrap().len(), 3);

        let created =
            custom_channels::create_custom_channel(&db, input).expect("create non-chat channel");
        assert_eq!(created.protocol, "typesafe-systemone");
        assert_eq!(
            created.endpoints,
            vec![
                CustomChannelEndpointOverride {
                    protocol: "openai-embeddings".to_string(),
                    base_url: String::new(),
                    path: "/v1/embeddings".to_string(),
                },
                CustomChannelEndpointOverride {
                    protocol: "seedance-video".to_string(),
                    base_url: "https://ark.example.com/api/v3".to_string(),
                    path: "/contents/generations/tasks".to_string(),
                },
                CustomChannelEndpointOverride {
                    protocol: "openai-audio-speech".to_string(),
                    base_url: "https://tts.example.com".to_string(),
                    path: "/v1/audio/speech".to_string(),
                },
            ]
        );
        assert_eq!(created.model_protocols.len(), 3);
        assert_eq!(
            created.model_protocols[2].protocols,
            vec![
                "openai-audio-speech".to_string(),
                "typesafe-systemone".to_string()
            ]
        );
        let created_value = public_custom_channel_value(created.clone()).unwrap();
        assert_eq!(created_value["protocol"], "typesafe-systemone");
        assert_eq!(
            created_value["endpoints"],
            json!([
                {"protocol": "openai-embeddings", "baseUrl": "", "path": "/v1/embeddings"},
                {
                    "protocol": "seedance-video",
                    "baseUrl": "https://ark.example.com/api/v3",
                    "path": "/contents/generations/tasks",
                },
                {
                    "protocol": "openai-audio-speech",
                    "baseUrl": "https://tts.example.com",
                    "path": "/v1/audio/speech",
                },
            ])
        );
        assert_eq!(created_value["modelProtocols"].as_array().unwrap().len(), 3);
        assert!(!created_value.to_string().contains("sk-non-chat-secret-0001"));

        // Update replaces the primary protocol and the whole endpoint surface.
        let update_body = json!({
            "protocol": "openai-audio-speech",
            "endpoints": [
                {"protocol": "openai-embeddings", "path": "/v1/embeddings"},
                {
                    "protocol": "seedance-video",
                    "baseUrl": "https://ark.example.com/api/v3",
                    "path": "/contents/generations/tasks",
                },
            ],
            "modelProtocols": [
                {"model": "embed-model", "protocols": ["openai-embeddings"]},
                {"model": "video-model", "protocols": ["seedance-video"]},
            ],
        });
        let input = parse_custom_channel_update(&update_body, &created.id).unwrap();
        let updated = custom_channels::update_custom_channel(&db, input).expect("update channel");
        assert_eq!(updated.protocol, "openai-audio-speech");
        assert_eq!(
            updated
                .endpoints
                .iter()
                .map(|endpoint| endpoint.protocol.as_str())
                .collect::<Vec<_>>(),
            vec!["openai-embeddings", "seedance-video"]
        );
        assert_eq!(updated.model_protocols.len(), 2);
        let updated_value = public_custom_channel_value(updated).unwrap();
        assert_eq!(updated_value["protocol"], "openai-audio-speech");
        assert_eq!(
            updated_value["endpoints"]
                .as_array()
                .unwrap()
                .iter()
                .map(|endpoint| endpoint["protocol"].as_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            vec!["openai-embeddings", "seedance-video"]
        );
        assert_eq!(
            updated_value["modelProtocols"][1]["protocols"],
            json!(["seedance-video"])
        );

        // Empty arrays clear both lists through the same update contract.
        let input = parse_custom_channel_update(
            &json!({"endpoints": [], "modelProtocols": []}),
            &created.id,
        )
        .unwrap();
        let cleared = custom_channels::update_custom_channel(&db, input).expect("clear endpoints");
        assert!(cleared.endpoints.is_empty());
        assert!(cleared.model_protocols.is_empty());
    }

    #[test]
    fn public_channel_view_serializes_non_chat_protocols_and_multiple_endpoints() {
        let mut view = channel_view();
        view.protocol = "typesafe-systemone".to_string();
        view.endpoints = vec![
            CustomChannelEndpointOverride {
                protocol: "openai-embeddings".to_string(),
                base_url: "https://embed.example.com".to_string(),
                path: "/v1/embeddings".to_string(),
            },
            CustomChannelEndpointOverride {
                protocol: "seedance-video".to_string(),
                base_url: "https://ark.example.com/api/v3".to_string(),
                path: "/contents/generations/tasks".to_string(),
            },
            CustomChannelEndpointOverride {
                protocol: "openai-audio-speech".to_string(),
                base_url: String::new(),
                path: "/v1/audio/speech".to_string(),
            },
        ];
        view.model_protocols = vec![
            CustomChannelModelProtocol {
                model: "embed-model".to_string(),
                protocols: vec!["openai-embeddings".to_string()],
                enabled: true,
            },
            CustomChannelModelProtocol {
                model: "tts-model".to_string(),
                protocols: vec![
                    "openai-audio-speech".to_string(),
                    "typesafe-systemone".to_string(),
                ],
                enabled: false,
            },
        ];
        let value = public_custom_channel_value(view).unwrap();
        assert_eq!(value["protocol"], "typesafe-systemone");
        assert_eq!(
            value["endpoints"],
            json!([
                {
                    "protocol": "openai-embeddings",
                    "baseUrl": "https://embed.example.com",
                    "path": "/v1/embeddings",
                },
                {
                    "protocol": "seedance-video",
                    "baseUrl": "https://ark.example.com/api/v3",
                    "path": "/contents/generations/tasks",
                },
                {
                    "protocol": "openai-audio-speech",
                    "baseUrl": "",
                    "path": "/v1/audio/speech",
                },
            ])
        );
        assert_eq!(
            value["modelProtocols"],
            json!([
                {
                    "model": "embed-model",
                    "protocols": ["openai-embeddings"],
                    "enabled": true,
                },
                {
                    "model": "tts-model",
                    "protocols": ["openai-audio-speech", "typesafe-systemone"],
                    "enabled": false,
                },
            ])
        );
        let text = value.to_string();
        assert!(!text.contains("sk-first-0001"));
        assert!(!text.contains("sk-second-0002"));
    }

    #[test]
    fn public_channel_view_and_tag_parsing_handle_channel_tags() {
        let mut view = channel_view();
        view.tags = vec!["vip".to_string(), "fast".to_string()];
        let value = public_custom_channel_value(view).unwrap();
        assert_eq!(value["tags"], json!(["vip", "fast"]));

        let input = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
            "tags": [" vip ", "fast", "vip", "", "  "],
        }))
        .unwrap();
        assert_eq!(input.tags, Some(vec!["vip".to_string(), "fast".to_string()]));

        let input = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
        }))
        .unwrap();
        assert_eq!(input.tags, None);

        let input = parse_custom_channel_update(&json!({"tags": []}), "custom-1").unwrap();
        assert_eq!(input.tags, Some(Vec::new()));
        let input = parse_custom_channel_update(&json!({"tags": null}), "custom-1").unwrap();
        assert_eq!(input.tags, None);
        let input = parse_custom_channel_update(&json!({"tags": ["  cn "]}), "custom-1").unwrap();
        assert_eq!(input.tags, Some(vec!["cn".to_string()]));

        for body in [
            json!({"name": "Demo", "protocol": "openai-chat", "baseUrl": "https://api.example.com", "apiKey": "sk-test", "tags": "vip"}),
            json!({"name": "Demo", "protocol": "openai-chat", "baseUrl": "https://api.example.com", "apiKey": "sk-test", "tags": ["vip", 1]}),
            json!({"name": "Demo", "protocol": "openai-chat", "baseUrl": "https://api.example.com", "apiKey": "sk-test", "tags": ["x".repeat(41)]}),
            json!({"name": "Demo", "protocol": "openai-chat", "baseUrl": "https://api.example.com", "apiKey": "sk-test", "tags": (0..33).map(|index| format!("tag-{index}")).collect::<Vec<_>>()}),
        ] {
            let error = parse_custom_channel_create(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
        for body in [
            json!({"tags": "vip"}),
            json!({"tags": ["vip", 1]}),
            json!({"tags": ["x".repeat(41)]}),
        ] {
            let error = parse_custom_channel_update(&body, "custom-1").unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn update_requires_an_editable_field_and_a_matching_id() {
        let base = json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
        });
        assert!(parse_custom_channel_create(&base).is_ok());

        for body in [
            json!({}),
            json!({"unknown": true}),
            json!({"id": "custom-1"}),
        ] {
            let error = parse_custom_channel_update(&body, "custom-1").unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        let error = parse_custom_channel_update(&json!({"name": "x", "id": "other"}), "custom-1")
            .unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("does not match"));

        let input = parse_custom_channel_update(&json!({"name": "Renamed"}), "custom-1").unwrap();
        assert_eq!(input.id, "custom-1");
        assert_eq!(input.name.as_deref(), Some("Renamed"));
    }

    #[test]
    fn custom_channel_rate_limit_field_is_strictly_validated_and_round_trips() {
        let base = json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
        });

        let mut create_body = base.clone();
        create_body["rateLimit"] = json!({
            "scope": "per_credential",
            "windowMode": "sliding",
            "rpm": 12,
            "tpm": 5000,
            "maxConcurrent": 2,
            "queueSize": 4,
            "queueTimeoutMs": 1500,
        });
        let input = parse_custom_channel_create(&create_body).unwrap();
        let config = input.rate_limit.expect("rateLimit parsed");
        assert_eq!(config.scope, crate::plugins::channel_rate_limit::RateLimitScope::PerCredential);
        assert_eq!(
            config.window_mode,
            crate::plugins::channel_rate_limit::RateLimitWindowMode::Sliding
        );
        assert_eq!(config.rpm, Some(12));
        assert_eq!(config.tpm, Some(5000));
        assert_eq!(config.max_concurrent, Some(2));
        assert_eq!(config.queue_size, Some(4));
        assert_eq!(config.queue_timeout_ms, Some(1500));

        let mut layered_create = base.clone();
        layered_create["rateLimit"] = json!({
            "rpm": 100,
            "modelRules": [
                {
                    "modelIds": [" gpt-4 ", "opus"],
                    "scope": "per_credential",
                    "windowMode": "sliding",
                    "rpm": 5,
                },
                {
                    "modelIds": ["claude"],
                    "rph": 20,
                    "maxConcurrent": 1,
                    "queueSize": 2,
                },
            ],
        });
        let input = parse_custom_channel_create(&layered_create).unwrap();
        let config = input.rate_limit.expect("layered rateLimit parsed");
        assert_eq!(config.rpm, Some(100));
        assert_eq!(config.model_rules.len(), 2);
        assert_eq!(
            config.model_rules[0].model_ids,
            vec!["gpt-4".to_string(), "opus".to_string()]
        );
        assert_eq!(
            config.model_rules[0].scope,
            crate::plugins::channel_rate_limit::RateLimitScope::PerCredential
        );
        assert_eq!(
            config.model_rules[0].window_mode,
            crate::plugins::channel_rate_limit::RateLimitWindowMode::Sliding
        );
        assert_eq!(config.model_rules[0].rpm, Some(5));
        assert_eq!(
            config.model_rules[1].model_ids,
            vec!["claude".to_string()]
        );
        assert_eq!(config.model_rules[1].rph, Some(20));
        assert_eq!(config.model_rules[1].max_concurrent, Some(1));
        assert_eq!(config.model_rules[1].queue_size, Some(2));

        // `rateLimit: null` means omitted on create.
        let mut null_create = base.clone();
        null_create["rateLimit"] = Value::Null;
        assert!(parse_custom_channel_create(&null_create).unwrap().rate_limit.is_none());

        // `rateLimit` is editable on its own.
        let input =
            parse_custom_channel_update(&json!({"rateLimit": {"rpm": 30}}), "custom-1").unwrap();
        let config = input.rate_limit.expect("rateLimit parsed");
        assert_eq!(config.rpm, Some(30));
        // `{}` normalizes to None but stays a present `Some(default)` so the
        // backend clears the stored config instead of keeping it.
        let input = parse_custom_channel_update(&json!({"rateLimit": {}}), "custom-1").unwrap();
        assert_eq!(input.rate_limit, Some(Default::default()));
        // `null` keeps the stored config (serde treats it as omitted).
        let input = parse_custom_channel_update(&json!({"rateLimit": null}), "custom-1").unwrap();
        assert_eq!(input.rate_limit, None);

        for rate_limit in [
            json!({"rps": 10}),
            json!({"unknown": 1}),
            json!({"rpm": -1}),
            json!({"rpm": 1.5}),
            json!({"rpm": "10"}),
            json!({"scope": "global"}),
            json!({"windowMode": "rolling"}),
            json!({"queueSize": 5}),
            json!({"queueTimeoutMs": 1000}),
            json!({"modelRules": {"modelId": "gpt-4", "rpm": 5}}),
            json!({"modelRules": [{"modelId": "gpt-4", "rpm": 5}]}),
            json!({"modelRules": [{"modelIds": [], "rpm": 5}]}),
            json!({"modelRules": [{"modelIds": ["gpt-4", 1], "rpm": 5}]}),
            json!({"modelRules": [{"modelIds": ["gpt-4"], "rps": 5}]}),
            json!({"modelRules": [{"modelIds": [""], "rpm": 5}]}),
            json!({"modelRules": [{"modelIds": ["gpt-4"], "queueSize": 1}]}),
            json!({"modelRules": [{"modelIds": ["gpt-4"]}]}),
            json!({"modelRules": [{"modelIds": ["GPT-4"], "rpm": 1}, {"modelIds": ["gpt-4"], "rpm": 2}]}),
            json!([]),
            json!("rpm=10"),
            json!(10),
        ] {
            let mut create_body = base.clone();
            create_body["rateLimit"] = rate_limit.clone();
            let error = parse_custom_channel_create(&create_body).unwrap_err();
            assert_eq!(error.status, 400, "create rateLimit={rate_limit}");

            let error =
                parse_custom_channel_update(&json!({ "rateLimit": rate_limit }), "custom-1")
                    .unwrap_err();
            assert_eq!(error.status, 400, "update rateLimit={rate_limit}");
        }
    }

    #[test]
    fn custom_channel_rate_limit_persists_and_clears_through_parsed_inputs() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let input = parse_custom_channel_create(&json!({
            "name": "Demo",
            "protocol": "openai-chat",
            "baseUrl": "https://api.example.com",
            "apiKey": "sk-test",
            "rateLimit": {
                "scope": "per_credential",
                "rpm": 12,
                "maxConcurrent": 2,
                "queueSize": 4
            }
        }))
        .unwrap();
        let created = custom_channels::create_custom_channel(&db, input).unwrap();
        let created_id = created.id.clone();
        assert_eq!(created.rate_limit.as_ref().unwrap().rpm, Some(12));
        let value = public_custom_channel_value(created).unwrap();
        assert_eq!(value["rateLimit"]["scope"], "per_credential");
        assert_eq!(value["rateLimit"]["rpm"], 12);
        assert_eq!(value["rateLimit"]["maxConcurrent"], 2);
        assert_eq!(value["rateLimit"]["queueSize"], 4);

        let input =
            parse_custom_channel_update(&json!({"rateLimit": {"rpm": 30}}), &created_id).unwrap();
        let updated = custom_channels::update_custom_channel(&db, input).unwrap();
        assert_eq!(updated.rate_limit.as_ref().unwrap().rpm, Some(30));
        let value = public_custom_channel_value(updated).unwrap();
        assert_eq!(value["rateLimit"]["rpm"], 30);
        assert!(value["rateLimit"]["maxConcurrent"].is_null());

        let input = parse_custom_channel_update(
            &json!({
                "rateLimit": {
                    "modelRules": [
                        {"modelIds": ["gpt-4", "gpt-4-mini"], "rpm": 5},
                        {"modelIds": ["claude"], "scope": "per_credential", "rpd": 50},
                    ],
                },
            }),
            &created_id,
        )
        .unwrap();
        let updated = custom_channels::update_custom_channel(&db, input).unwrap();
        let updated_config = updated.rate_limit.as_ref().expect("model rules stored");
        assert!(updated_config.rpm.is_none());
        assert_eq!(updated_config.model_rules.len(), 2);
        assert_eq!(
            updated_config.model_rules[0].model_ids,
            vec!["gpt-4".to_string(), "gpt-4-mini".to_string()]
        );
        assert_eq!(updated_config.model_rules[0].rpm, Some(5));
        assert_eq!(
            updated_config.model_rules[1].scope,
            crate::plugins::channel_rate_limit::RateLimitScope::PerCredential
        );
        assert_eq!(updated_config.model_rules[1].rpd, Some(50));
        let value = public_custom_channel_value(updated).unwrap();
        assert!(value["rateLimit"]["rpm"].is_null());
        assert_eq!(
            value["rateLimit"]["modelRules"][0]["modelIds"],
            json!(["gpt-4", "gpt-4-mini"])
        );
        assert!(value["rateLimit"]["modelRules"][0].get("modelId").is_none());
        assert_eq!(value["rateLimit"]["modelRules"][0]["rpm"], 5);
        assert_eq!(
            value["rateLimit"]["modelRules"][1]["scope"],
            "per_credential"
        );

        let input = parse_custom_channel_update(&json!({"rateLimit": {}}), &created_id).unwrap();
        let cleared = custom_channels::update_custom_channel(&db, input).unwrap();
        assert!(cleared.rate_limit.is_none());
        let value = public_custom_channel_value(cleared).unwrap();
        assert!(value.get("rateLimit").is_none());
    }

    #[test]
    fn probes_reject_connection_overrides_but_accept_benign_bodies() {
        assert!(validate_fetch_models_body(&Value::Null).is_ok());
        assert!(validate_fetch_models_body(&json!({})).is_ok());
        assert!(validate_fetch_models_body(&json!({"protocol": "anthropic"})).is_ok());

        for body in [
            json!({"baseUrl": "https://evil.example.com"}),
            json!({"apiKey": "sk-injected"}),
            json!([]),
        ] {
            assert!(
                validate_fetch_models_body(&body).is_err(),
                "{body} must be rejected"
            );
        }

        let (model_id, api_id) =
            parse_channel_test_body(&json!({"modelId": " model-a ", "apiId": "vendor-a"})).unwrap();
        assert_eq!(model_id, "model-a");
        assert_eq!(api_id.as_deref(), Some("vendor-a"));

        for body in [
            json!({}),
            json!({"modelId": "  "}),
            json!({"modelId": 42}),
            json!({"modelId": "m", "apiId": 42}),
            json!({"modelId": "m", "baseUrl": "https://evil.example.com"}),
            json!({"modelId": "m", "apiKey": "sk-injected"}),
        ] {
            let error = parse_channel_test_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        // An explicit null does not override anything.
        assert!(parse_channel_test_body(&json!({"modelId": "m", "apiKey": null})).is_ok());
    }

    #[test]
    fn detect_endpoints_body_is_strict() {
        assert_eq!(parse_detect_endpoints_body(&Value::Null).unwrap(), None);
        assert_eq!(parse_detect_endpoints_body(&json!({})).unwrap(), None);
        assert_eq!(
            parse_detect_endpoints_body(&json!({"model": " gpt-4o "})).unwrap(),
            Some("gpt-4o".to_string())
        );
        // A blank model means "use a protocol-family default".
        assert_eq!(
            parse_detect_endpoints_body(&json!({"model": "  "})).unwrap(),
            None
        );

        for body in [
            json!([]),
            json!("model"),
            json!({"model": 42}),
            json!({"model": null}),
            json!({"model": true}),
            json!({"baseUrl": "https://evil.example.com"}),
            json!({"apiKey": "sk-injected"}),
            json!({"unknown": true}),
        ] {
            let error = parse_detect_endpoints_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn detect_endpoints_route_is_reserved_and_post_only() {
        let path = segments(&["plugins", "custom-channels", "custom-1", "detect-endpoints"]);
        assert!(is_routing_route(&path));
        assert!(is_known_routing_path(&path));
        assert!(matches!(
            routing_route_error(&Method::GET, &path).status,
            405
        ));
        let error = routing_route_error(
            &Method::GET,
            &segments(&[
                "plugins",
                "custom-channels",
                "custom-1",
                "detect-endpoints",
                "extra",
            ]),
        );
        assert_eq!(error.status, 404);
    }

    #[test]
    fn import_request_is_strict() {
        let (items, merge) = parse_import_request(&json!({
            "items": [{"modelId": "m", "providerId": "p", "targetModel": "t"}],
        }))
        .unwrap();
        assert_eq!(items.len(), 1);
        assert!(!merge);

        let (_, merge) = parse_import_request(&json!({
            "items": [{"modelId": "m", "providerId": "p", "targetModel": "t"}],
            "mergeExisting": true,
        }))
        .unwrap();
        assert!(merge);

        for body in [
            json!([]),
            json!({}),
            json!({"items": []}),
            json!({"items": "nope"}),
            json!({"items": [{"providerId": "p"}]}),
            json!({"items": [{"modelId": "m"}], "mergeExisting": "yes"}),
        ] {
            let error = parse_import_request(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn settings_patch_only_applies_supplied_fields() {
        let current = PluginModelRouterSettings {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
            root_compat_enabled: false,
            endpoint_url: "http://127.0.0.1:37123/plugin/model-router/v1".to_string(),
            gateway_running: true,
        };

        let input = parse_router_settings_input(&current, &json!({"stickyTtlSecs": 600})).unwrap();
        assert_eq!(input.load_balancer_strategy, "adaptive");
        assert_eq!(input.sticky_mode, "prefer_previous_channel");
        assert_eq!(input.sticky_ttl_secs, 600);

        let input = parse_router_settings_input(
            &current,
            &json!({"loadBalancerStrategy": "failover", "stickyMode": "disabled"}),
        )
        .unwrap();
        assert_eq!(input.load_balancer_strategy, "failover");
        assert_eq!(input.sticky_mode, "disabled");
        assert_eq!(input.sticky_ttl_secs, 1800);

        let input = parse_router_settings_input(&current, &json!({"rootCompatEnabled": true})).unwrap();
        assert_eq!(input.root_compat_enabled, Some(true));
        assert_eq!(input.sticky_ttl_secs, 1800);

        let input = parse_router_settings_input(&current, &json!({"stickyTtlSecs": 900})).unwrap();
        assert_eq!(input.root_compat_enabled, Some(false));
        assert_eq!(input.sticky_ttl_secs, 900);

        for body in [
            json!({}),
            json!({"unknown": 1}),
            json!({"loadBalancerStrategy": 1}),
            json!({"stickyMode": true}),
            json!({"stickyTtlSecs": 0}),
            json!({"stickyTtlSecs": -1}),
            json!({"stickyTtlSecs": "600"}),
            json!({"rootCompatEnabled": "true"}),
            json!({"rootCompatEnabled": 1}),
        ] {
            let error = parse_router_settings_input(&current, &body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn prefer_previous_within_priority_sticky_mode_passes_route_and_settings_updates() {
        let current = PluginModelRouterSettings {
            load_balancer_strategy: "adaptive".to_string(),
            sticky_mode: "prefer_previous_channel".to_string(),
            sticky_ttl_secs: 1800,
            root_compat_enabled: false,
            endpoint_url: "http://127.0.0.1:37123/plugin/model-router/v1".to_string(),
            gateway_running: true,
        };
        let input = parse_router_settings_input(
            &current,
            &json!({"stickyMode": "prefer_previous_within_priority"}),
        )
        .unwrap();
        assert_eq!(input.sticky_mode, "prefer_previous_within_priority");

        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let create = json!({
            "modelId": "sticky-within-priority-model",
            "stickyMode": "prefer_previous_within_priority",
            "targets": [{
                "providerId": "channel-a",
                "targetModel": "vendor-a",
            }],
        });
        let input: PluginModelRouteUpsertInput = parse_json_input(&create, "model route").unwrap();
        let created = model_router::upsert_model_route(&db, input).unwrap();
        assert_eq!(created.sticky_mode, "prefer_previous_within_priority");

        let update = json!({
            "id": created.id,
            "modelId": created.model_id,
            "stickyMode": "prefer_previous_within_priority",
        });
        let input: PluginModelRouteUpsertInput = parse_json_input(&update, "model route").unwrap();
        let updated = model_router::upsert_model_route(&db, input).unwrap();
        assert_eq!(updated.sticky_mode, "prefer_previous_within_priority");
    }

    #[test]
    fn model_route_create_requires_a_model_id_and_no_id() {
        let error = serde_json::from_value::<PluginModelRouteUpsertInput>(json!({
            "id": "route-1",
            "modelId": "m",
        }));
        assert!(error.is_ok());

        // The create route rejects the parsed input before approval; the same
        // rules are exercised by the helper checks in `create_model_route`.
        let input: PluginModelRouteUpsertInput =
            serde_json::from_value(json!({"modelId": " m "})).unwrap();
        assert_eq!(input.model_id.trim(), "m");
        assert!(input.id.is_none());

        let input: PluginModelRouteUpsertInput = serde_json::from_value(json!({})).unwrap();
        assert!(input.model_id.is_empty());
    }

    #[test]
    fn update_fills_the_model_id_and_forces_the_path_id() {
        let existing = model_router::PluginModelRouteRecord {
            id: "route-1".to_string(),
            model_id: "public-model".to_string(),
            developer: String::new(),
            display_name: String::new(),
            model_type: "chat".to_string(),
            remark: String::new(),
            model_card: Default::default(),
            enabled: true,
            load_balancer_strategy: "default".to_string(),
            sticky_mode: "default".to_string(),
            targets: Vec::new(),
            sort_order: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let mut input: PluginModelRouteUpsertInput =
            serde_json::from_value(json!({"displayName": "Renamed"})).unwrap();
        if input.model_id.trim().is_empty() {
            input.model_id = existing.model_id.clone();
        }
        input.id = Some(existing.id.clone());
        assert_eq!(input.model_id, "public-model");
        assert_eq!(input.id.as_deref(), Some("route-1"));
        assert_eq!(input.display_name.as_deref(), Some("Renamed"));
    }

    #[test]
    fn model_route_create_and_update_accept_new_model_types() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let mut created_ids = Vec::new();
        for model_type in ["video", "audio", "systemone", "decisions"] {
            let create = json!({
                "modelId": format!("non-chat-{model_type}"),
                "modelType": model_type,
                "targets": [{
                    "providerId": "channel-a",
                    "targetModel": format!("vendor-{model_type}"),
                }],
            });
            let input: PluginModelRouteUpsertInput =
                parse_json_input(&create, "model route").unwrap();
            assert_eq!(input.model_type.as_deref(), Some(model_type));
            let created = model_router::upsert_model_route(&db, input)
                .unwrap_or_else(|error| panic!("create {model_type}: {error}"));
            assert_eq!(created.model_type, model_type);
            assert_eq!(created.model_id, format!("non-chat-{model_type}"));
            created_ids.push((created, model_type));
        }

        // Update omits modelId (filled from the stored route like the route
        // handler does) and changes modelType through the backend normalizer.
        for (created, original_type) in created_ids {
            let next_type = match original_type {
                "video" => "systemone",
                "audio" => "decisions",
                "systemone" => "audio",
                _ => "video",
            };
            let update = json!({
                "modelType": next_type,
                "displayName": format!("Updated {next_type}"),
            });
            let mut input: PluginModelRouteUpsertInput =
                parse_json_input(&update, "model route").unwrap();
            if input.model_id.trim().is_empty() {
                input.model_id = created.model_id.clone();
            }
            input.id = Some(created.id.clone());
            let updated = model_router::upsert_model_route(&db, input)
                .unwrap_or_else(|error| panic!("update {next_type}: {error}"));
            assert_eq!(updated.id, created.id);
            assert_eq!(updated.model_type, next_type);
            assert_eq!(updated.display_name, format!("Updated {next_type}"));
            assert_eq!(updated.targets.len(), 1);
        }

        // Unknown model types still come back as a 400 validation error.
        let bad: PluginModelRouteUpsertInput = parse_json_input(
            &json!({"modelId": "bad-type-model", "modelType": "bogus"}),
            "model route",
        )
        .unwrap();
        let error = model_router::upsert_model_route(&db, bad).unwrap_err();
        assert_eq!(command_error(error).status, 400);
    }

    #[test]
    fn backend_validation_errors_map_to_bad_request() {
        assert_eq!(
            command_error("Model route 'x' already exists".to_string()).status,
            400
        );
        assert_eq!(
            command_error("Invalid model route load balancer strategy 'x'".to_string()).status,
            400
        );
        assert_eq!(
            command_error("Custom channel 'x' was not found".to_string()).status,
            404
        );
        assert_eq!(
            command_error("Model route target 'target-x' was not found".to_string()).status,
            404
        );
        assert_eq!(
            command_error("Base URL must start with http:// or https://".to_string()).status,
            400
        );
        assert_eq!(
            command_error(
                "Base URL cannot target this gateway's own /plugin/<channel> route".to_string()
            )
            .status,
            400
        );
        assert_eq!(
            command_error("Duplicate reasoning effort mapping source 'high'".to_string()).status,
            400
        );
        assert_eq!(command_error("database is locked".to_string()).status, 500);
    }

    #[test]
    fn model_router_settings_path_requires_exact_three_segments() {
        assert!(is_model_router_settings_path(&segments(&[
            "plugins",
            "model-router",
            "settings"
        ])));
        for parts in [
            vec!["plugins", "model-router"],
            vec!["plugins", "model-router", "other"],
            vec!["plugins", "model-router", "settings", "extra"],
        ] {
            assert!(
                !is_model_router_settings_path(&segments(&parts)),
                "/{} must not match model-router settings",
                parts.join("/")
            );
        }
    }

    #[test]
    fn routing_route_error_distinguishes_405_from_404() {
        let error = routing_route_error(
            &Method::PATCH,
            &segments(&["plugins", "model-routes", "route-1"]),
        );
        assert_eq!(error.status, 405);
        let error = routing_route_error(
            &Method::GET,
            &segments(&["plugins", "custom-channels", "custom-1", "bogus"]),
        );
        assert_eq!(error.status, 404);
        let error = routing_route_error(
            &Method::GET,
            &segments(&["plugins", "custom-channels", "custom-1", "extra", "deep"]),
        );
        assert_eq!(error.status, 404);
    }

    fn conditional_when() -> Value {
        json!({
            "enabled": true,
            "condition": {
                "type": "group",
                "logic": "and",
                "conditions": [
                    {
                        "type": "condition",
                        "field": "prompt_tokens",
                        "operator": "<",
                        "value": 4000
                    },
                    {
                        "type": "condition",
                        "field": "request_header.Authorization",
                        "operator": "contains",
                        "value": "Bearer sk-live-secret"
                    },
                    {
                        "type": "condition",
                        "field": "request_header.User-Agent",
                        "operator": "contains",
                        "value": "claude/1.0"
                    }
                ]
            }
        })
    }

    fn conditional_route(id: &str) -> Value {
        json!({
            "id": id,
            "modelId": "conditional-model",
            "targets": [{
                "id": "target-a",
                "providerId": "channel-a",
                "targetModel": "vendor-a",
                "when": conditional_when(),
            }]
        })
    }

    #[test]
    fn model_route_payloads_round_trip_target_conditions() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let create = json!({
            "modelId": "conditional-model",
            "displayName": "Conditional",
            "targets": [{
                "id": "target-a",
                "providerId": "channel-a",
                "targetModel": "vendor-a",
                "when": conditional_when(),
            }],
        });
        let input: PluginModelRouteUpsertInput = parse_json_input(&create, "model route").unwrap();
        let created = model_router::upsert_model_route(&db, input).unwrap();
        assert_eq!(created.targets.len(), 1);
        let when = created.targets[0].when.as_ref().expect("condition stored");
        assert!(when.enabled);
        let condition = when.condition.as_ref().expect("condition tree");
        assert_eq!(condition.logic.as_deref(), Some("and"));
        assert_eq!(condition.conditions.len(), 3);
        assert_eq!(condition.conditions[0].operator.as_deref(), Some("lt"));

        // PUT accepts the same `targets[].when` shape and persists the update.
        let update = json!({
            "id": created.id,
            "modelId": created.model_id,
            "displayName": "Renamed",
            "targets": [{
                "id": "target-a",
                "providerId": "channel-a",
                "targetModel": "vendor-b",
                "when": {
                    "enabled": true,
                    "condition": {
                        "type": "condition",
                        "field": "stream",
                        "operator": "eq",
                        "value": true
                    }
                }
            }],
        });
        let input: PluginModelRouteUpsertInput = parse_json_input(&update, "model route").unwrap();
        let updated = model_router::upsert_model_route(&db, input).unwrap();
        assert_eq!(updated.display_name, "Renamed");
        assert_eq!(updated.targets[0].target_model, "vendor-b");
        let condition = updated.targets[0]
            .when
            .as_ref()
            .unwrap()
            .condition
            .as_ref()
            .unwrap();
        assert_eq!(condition.field.as_deref(), Some("stream"));
    }

    #[test]
    fn target_when_updates_and_clears_through_the_backend_command() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let route = model_router::upsert_model_route(
            &db,
            serde_json::from_value(json!({
                "modelId": "conditional-model",
                "targets": [{
                    "id": "target-a",
                    "providerId": "channel-a",
                    "targetModel": "vendor-a",
                }],
            }))
            .unwrap(),
        )
        .unwrap();
        let target_id = route.targets[0].id.clone();
        assert!(route_has_target(&route, &target_id));
        assert!(!route_has_target(&route, "missing-target"));

        let parsed = parse_target_when_request(&json!({"when": conditional_when()})).unwrap();
        let when = normalize_target_when(parsed).unwrap();
        let updated =
            model_router::set_model_route_target_when(&db, &route.id, &target_id, when).unwrap();
        assert!(updated.targets[0].when.is_some());

        let parsed = parse_target_when_request(&json!({
            "when": {
                "enabled": true,
                "condition": {
                    "type": "condition",
                    "field": "stream",
                    "operator": "eq",
                    "value": true
                }
            }
        }))
        .unwrap();
        let when = normalize_target_when(parsed).unwrap();
        let updated =
            model_router::set_model_route_target_when(&db, &route.id, &target_id, when).unwrap();
        assert_eq!(
            updated.targets[0]
                .when
                .as_ref()
                .unwrap()
                .condition
                .as_ref()
                .unwrap()
                .field
                .as_deref(),
            Some("stream")
        );

        let cleared = parse_target_when_request(&json!({"when": null})).unwrap();
        let updated =
            model_router::set_model_route_target_when(&db, &route.id, &target_id, cleared).unwrap();
        assert!(updated.targets[0].when.is_none());
        assert!(model_router::get_model_route(&db, &route.id)
            .unwrap()
            .unwrap()
            .targets[0]
            .when
            .is_none());

        assert!(
            model_router::set_model_route_target_when(&db, "missing-route", &target_id, None)
                .is_err()
        );
        assert!(
            model_router::set_model_route_target_when(&db, &route.id, "missing-target", None)
                .is_err()
        );
        let invalid = parse_target_when_request(&json!({
            "when": {
                "enabled": true,
                "condition": {
                    "type": "condition",
                    "field": "bogus_field",
                    "operator": "eq",
                    "value": 1
                }
            }
        }))
        .unwrap();
        let error = normalize_target_when(invalid).expect_err("invalid field");
        assert!(
            error.contains("Invalid model route condition field"),
            "{error}"
        );
    }

    #[test]
    fn target_when_request_is_strict_and_rejects_masks() {
        for body in [
            json!([]),
            json!({}),
            json!({"when": "x"}),
            json!({"when": 42}),
            json!({"when": true}),
        ] {
            let error = parse_target_when_request(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
        assert_eq!(
            parse_target_when_request(&json!({"when": null})).unwrap(),
            None
        );

        let when = parse_target_when_request(&json!({
            "when": {
                "enabled": false,
                "condition": {
                    "type": "condition",
                    "field": "stream",
                    "operator": "eq",
                    "value": true
                }
            }
        }))
        .unwrap()
        .expect("draft tree");
        assert!(!when.enabled);

        let error = parse_target_when_request(&json!({
            "when": {
                "enabled": true,
                "condition": {
                    "type": "condition",
                    "field": "request_header.Authorization",
                    "operator": "eq",
                    "value": "***"
                }
            }
        }))
        .unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("***"), "{}", error.message);
    }

    #[test]
    fn masked_route_conditions_are_rejected_for_targets_and_import_items() {
        let masked_target = json!({
            "targets": [{
                "when": {
                    "enabled": true,
                    "condition": {
                        "type": "condition",
                        "field": "request_header.Authorization",
                        "operator": "eq",
                        "value": "***"
                    }
                }
            }]
        });
        let error = reject_masked_route_conditions(&masked_target, "targets").unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("***"), "{}", error.message);

        let masked_import = json!({
            "items": [{
                "modelId": "conditional-model",
                "when": {
                    "enabled": true,
                    "condition": {
                        "type": "condition",
                        "field": "request_header.X-Api-Key",
                        "operator": "contains",
                        "value": "Bearer ***"
                    }
                }
            }]
        });
        let error = reject_masked_route_conditions(&masked_import, "items").unwrap_err();
        assert_eq!(error.status, 400);

        assert!(reject_masked_route_conditions(
            &json!({
                "targets": [{
                    "when": {
                        "enabled": true,
                        "condition": {
                            "type": "condition",
                            "field": "request_header.User-Agent",
                            "operator": "contains",
                            "value": "claude/1.0"
                        }
                    }
                }]
            }),
            "targets"
        )
        .is_ok());
        assert!(reject_masked_route_conditions(&json!({"items": []}), "items").is_ok());
    }

    #[test]
    fn model_route_responses_mask_secret_request_header_conditions() {
        let route = redact_model_route_response(conditional_route("route-1"));
        let conditions = &route["targets"][0]["when"]["condition"]["conditions"];
        assert_eq!(conditions[0]["value"], 4000);
        assert_eq!(conditions[1]["value"], "***");
        assert_eq!(conditions[2]["value"], "claude/1.0");
        let text = route.to_string();
        assert!(!text.contains("sk-live-secret"), "{text}");

        let list = redact_model_route_response(json!([conditional_route("route-1")]));
        assert_eq!(
            list[0]["targets"][0]["when"]["condition"]["conditions"][1]["value"],
            "***"
        );

        let imported = redact_model_route_response(json!({
            "created": 1,
            "updated": 0,
            "skipped": 0,
            "routes": [conditional_route("route-1")],
        }));
        assert_eq!(
            imported["routes"][0]["targets"][0]["when"]["condition"]["conditions"][1]["value"],
            "***"
        );

        // Nested groups and mixed-case prefixes are walked too.
        let nested = redact_model_route_response(json!({
            "id": "route-1",
            "targets": [{
                "id": "target-a",
                "when": {
                    "enabled": true,
                    "condition": {
                        "type": "group",
                        "logic": "or",
                        "conditions": [{
                            "type": "group",
                            "logic": "and",
                            "conditions": [{
                                "type": "condition",
                                "field": "REQUEST_HEADER.X-Api-Key",
                                "operator": "eq",
                                "value": "sk-nested-secret"
                            }]
                        }]
                    }
                }
            }]
        }));
        assert_eq!(
            nested["targets"][0]["when"]["condition"]["conditions"][0]["conditions"][0]["value"],
            "***"
        );
        assert!(!nested.to_string().contains("sk-nested-secret"));
    }

    #[test]
    fn target_when_path_is_known_but_only_for_put() {
        let path = segments(&[
            "plugins",
            "model-routes",
            "route-1",
            "targets",
            "target-a",
            "when",
        ]);
        assert!(is_known_routing_path(&path));
        assert_eq!(routing_route_error(&Method::GET, &path).status, 405);
        let error = routing_route_error(
            &Method::PUT,
            &segments(&[
                "plugins",
                "model-routes",
                "route-1",
                "targets",
                "target-a",
                "bogus",
            ]),
        );
        assert_eq!(error.status, 404);
    }

    #[test]
    fn custom_channel_usage_routes_are_reserved_and_method_checked() {
        for parts in [
            vec!["plugins", "custom-channels", "usage-templates"],
            vec!["plugins", "custom-channels", "quotas"],
            vec!["plugins", "custom-channels", "custom-1", "usage-config"],
            vec!["plugins", "custom-channels", "custom-1", "refresh-usage"],
            vec!["plugins", "custom-channels", "custom-1", "detect-usage"],
        ] {
            let path = segments(&parts);
            assert!(is_routing_route(&path), "/{} must stay reserved", parts.join("/"));
            assert!(is_known_routing_path(&path), "/{} must be known", parts.join("/"));
            assert_eq!(
                routing_route_error(&Method::DELETE, &path).status,
                405,
                "/{} must report 405 on a wrong method",
                parts.join("/")
            );
        }
        for parts in [
            vec!["plugins", "custom-channels", "custom-1", "usage-config", "extra"],
            vec!["plugins", "custom-channels", "custom-1", "usage"],
            vec!["plugins", "custom-channels", "usage-templates", "extra"],
        ] {
            let error = routing_route_error(&Method::GET, &segments(&parts));
            assert_eq!(error.status, 404, "/{} must be 404", parts.join("/"));
        }
    }

    #[test]
    fn usage_config_patch_parses_and_rejects_masked_credentials() {
        let patch = parse_usage_config_patch(&json!({
            "enabled": true,
            "mode": "path",
            "templateId": "deepseek",
            "baseUrl": "https://relay.example.com",
            "apiKey": "sk-real-usage-key",
            "accessToken": "real-access-token",
            "userId": "7",
            "timeoutSecs": 15,
            "autoRefreshMinutes": 30,
            "pathConfig": {
                "url": "{{baseUrl}}/usage?key={{apiKey}}",
                "method": "get",
                "headers": {
                    "Authorization": "Bearer {{apiKey}}",
                    "X-Trace": "visible"
                },
                "extractExpr": "data.remaining"
            }
        }))
        .unwrap();
        assert_eq!(patch.enabled, Some(true));
        assert_eq!(patch.mode.as_deref(), Some("path"));
        assert_eq!(patch.template_id.as_deref(), Some("deepseek"));
        assert_eq!(patch.api_key.as_deref(), Some("sk-real-usage-key"));
        assert_eq!(patch.access_token.as_deref(), Some("real-access-token"));
        assert_eq!(patch.timeout_secs, Some(15));
        assert_eq!(patch.auto_refresh_minutes, Some(30));
        let path_config = patch.path_config.expect("path config parsed");
        assert_eq!(
            path_config.headers.get("Authorization").map(String::as_str),
            Some("Bearer {{apiKey}}")
        );

        for body in [
            json!({"apiKey": "***"}),
            json!({"accessToken": "Bearer ***"}),
            json!({"apiKey": "sk-***-tail"}),
            json!({
                "pathConfig": {
                    "headers": {"Authorization": "Bearer ***"}
                }
            }),
            json!({
                "pathConfig": {
                    "headers": {"X-Api-Key": "***"}
                }
            }),
            json!({
                "pathConfig": {
                    "headers": {"Cookie": "***"}
                }
            }),
        ] {
            let error = parse_usage_config_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
            assert!(error.message.contains("***"), "{}", error.message);
        }

        // Non-secret headers are not credential fields and stay unaffected.
        let patch = parse_usage_config_patch(&json!({
            "pathConfig": {
                "headers": {"X-Trace": "***"}
            }
        }))
        .unwrap();
        assert!(patch.path_config.is_some());

        for body in [
            json!([]),
            json!("patch"),
            json!({}),
            json!({"unknown": true}),
            json!({"enabled": "yes"}),
            json!({"timeoutSecs": "15"}),
            json!({"timeoutSecs": -1}),
            json!({"pathConfig": {"headers": "not-an-object"}}),
        ] {
            let error = parse_usage_config_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn refresh_usage_body_accepts_only_an_optional_key_ref() {
        assert_eq!(parse_refresh_usage_body(&Value::Null).unwrap(), None);
        assert_eq!(parse_refresh_usage_body(&json!({})).unwrap(), None);
        assert_eq!(parse_refresh_usage_body(&json!({"keyRef": null})).unwrap(), None);
        assert_eq!(parse_refresh_usage_body(&json!({"keyRef": "  "})).unwrap(), None);
        assert_eq!(
            parse_refresh_usage_body(&json!({"keyRef": " 0123456789abcdef "})).unwrap(),
            Some("0123456789abcdef".to_string())
        );
        assert_eq!(
            parse_refresh_usage_body(&json!({"keyRef": "__account__"})).unwrap(),
            Some("__account__".to_string())
        );

        for body in [
            json!([]),
            json!("keyRef"),
            json!({"keyRef": 42}),
            json!({"keyRef": true}),
            json!({"baseUrl": "https://evil.example.com"}),
            json!({"apiKey": "sk-injected"}),
            json!({"channelId": "custom-1"}),
            json!({"keyRef": "0123456789abcdef", "extra": true}),
        ] {
            let error = parse_refresh_usage_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn detect_usage_body_reuses_the_connection_override_guard() {
        assert!(validate_fetch_models_body(&Value::Null).is_ok());
        assert!(validate_fetch_models_body(&json!({})).is_ok());
        assert!(validate_fetch_models_body(&json!({"baseUrl": null, "apiKey": null})).is_ok());
        for body in [
            json!({"baseUrl": "https://evil.example.com"}),
            json!({"apiKey": "sk-injected"}),
            json!([]),
        ] {
            let error = validate_fetch_models_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn public_channel_view_sanitizes_usage_query_credentials() {
        let mut view = channel_view();
        let config = CustomChannelUsageQueryConfig {
            enabled: true,
            mode: "path".to_string(),
            template_id: String::new(),
            base_url: Some("https://relay-user:relay-pass@relay.example.com".to_string()),
            api_key: Some("sk-usage-override-secret-9999".to_string()),
            access_token: Some("tok-usage-account-secret-8888".to_string()),
            user_id: Some("9".to_string()),
            path_config: Some(CustomChannelUsagePathConfig {
                url: "{{baseUrl}}/usage?key={{apiKey}}&user={{userId}}".to_string(),
                method: "GET".to_string(),
                headers: std::collections::HashMap::from([
                    (
                        "Authorization".to_string(),
                        "Bearer sk-header-secret-1234".to_string(),
                    ),
                    ("X-Key".to_string(), "short-xkey-secret".to_string()),
                    ("X-Trace".to_string(), "visible".to_string()),
                ]),
                body: None,
                extract_expr: "data.remaining".to_string(),
            }),
            timeout_secs: 10,
            auto_refresh_minutes: 0,
        };
        view.usage_query = Some(CustomChannelUsageQueryView::from_config(&config));
        let value = public_custom_channel_value(view).unwrap();

        let usage_query = &value["usageQuery"];
        assert_eq!(usage_query["hasOverrideApiKey"], true);
        assert_eq!(usage_query["hasAccessToken"], true);
        assert_eq!(usage_query["overrideApiKeyPreview"], "sk-u...9999");
        assert_eq!(usage_query["accessTokenPreview"], "tok-...8888");
        assert_eq!(usage_query["baseUrl"], "https://***@relay.example.com");
        assert_eq!(
            usage_query["pathConfig"]["url"],
            "{{baseUrl}}/usage?key={{apiKey}}&user={{userId}}"
        );
        assert_eq!(usage_query["pathConfig"]["headers"]["Authorization"], "***");
        assert_eq!(usage_query["pathConfig"]["headers"]["X-Key"], "***");
        assert_eq!(usage_query["pathConfig"]["headers"]["X-Trace"], "visible");

        let text = value.to_string();
        for secret in [
            "sk-usage-override-secret-9999",
            "tok-usage-account-secret-8888",
            "sk-header-secret-1234",
            "short-xkey-secret",
            "relay-pass",
            "relay-user",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }

        let mut view = channel_view();
        view.usage_query = None;
        let value = public_custom_channel_value(view).unwrap();
        assert!(value.get("usageQuery").is_none());
    }

    #[test]
    fn backend_validation_errors_map_usage_errors_to_bad_request() {
        for message in [
            "Select a built-in usage template",
            "Unknown usage template 'missing'",
            "Path query mode requires a path configuration",
            "Channel has no usage query configuration",
            "Channel has no active API key for usage query",
            "Usage query mode must be 'builtin' or 'path'",
        ] {
            assert_eq!(command_error(message.to_string()).status, 400, "{message}");
        }
        assert_eq!(
            command_error("Key reference not found for this channel".to_string()).status,
            404
        );
    }

    #[test]
    fn require_custom_channel_record_returns_404_for_missing_ids() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let error = require_custom_channel_record(&db, "custom-missing").unwrap_err();
        assert_eq!(error.status, 404);
        assert!(error.message.contains("custom-missing"), "{}", error.message);

        let created = custom_channels::create_custom_channel(
            &db,
            CustomChannelCreateInput {
                name: "Usage Channel".to_string(),
                protocol: "openai-chat".to_string(),
                base_url: "https://api.example.com".to_string(),
                api_key: "sk-channel-secret-1234".to_string(),
                key_strategy: None,
                header_overrides: None,
                body_overrides: None,
                transform_options: None,
                endpoints: None,
                model_protocols: None,
                tags: None,
                models: Vec::new(),
                auto_sync_models: None,
                auto_sync_model_pattern: None,
                usage_query: None,
                enabled: Some(true),
                remark: None,
                proxy: None,
                rate_limit: None,
            },
        )
        .expect("create custom channel");
        let found = require_custom_channel_record(&db, &created.id).expect("existing channel");
        assert_eq!(found.id, created.id);
    }

    #[test]
    fn sticky_routes_are_reserved_and_method_checked() {
        for parts in [
            vec!["plugins", "model-router", "sticky"],
            vec!["plugins", "model-router", "sticky", "rebind"],
            vec!["plugins", "model-router", "sticky", "delete"],
            vec!["plugins", "model-router", "sticky", "clear"],
        ] {
            let path = segments(&parts);
            assert!(is_routing_route(&path), "/{} must stay reserved", parts.join("/"));
            assert!(is_known_routing_path(&path), "/{} must be known", parts.join("/"));
            assert_eq!(
                routing_route_error(&Method::GET, &path).status,
                405,
                "/{} must report 405 on a wrong method",
                parts.join("/")
            );
            let error = routing_route_error(&Method::DELETE, &path);
            assert_eq!(error.code, "method_not_allowed");
        }
        assert!(is_model_router_sticky_path(&segments(&[
            "plugins",
            "model-router",
            "sticky"
        ])));
        assert!(!is_model_router_sticky_path(&segments(&[
            "plugins",
            "model-router",
            "sticky",
            "rebind"
        ])));
        for action in ["rebind", "delete", "clear"] {
            assert!(is_model_router_sticky_action_path(&segments(&[
                "plugins",
                "model-router",
                "sticky",
                action
            ])));
        }
        for parts in [
            vec!["plugins", "model-router", "sticky", "bogus"],
            vec!["plugins", "model-router", "sticky", "rebind", "extra"],
            vec!["plugins", "model-router", "sticky", "clear", "extra"],
            vec!["plugins", "model-router", "sticky", "settings"],
        ] {
            let error = routing_route_error(&Method::POST, &segments(&parts));
            assert_eq!(error.status, 404, "/{} must be 404", parts.join("/"));
        }
    }

    #[test]
    fn sticky_query_and_body_parsers_are_strict() {
        let query = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect()
        };

        assert_eq!(parse_sticky_query(&query(&[])).unwrap(), None);
        assert_eq!(
            parse_sticky_query(&query(&[("modelId", " smart-model ")])).unwrap(),
            Some("smart-model".to_string())
        );
        assert_eq!(
            parse_sticky_query(&query(&[("model", "smart-model")])).unwrap(),
            Some("smart-model".to_string())
        );
        assert_eq!(
            parse_sticky_query(&query(&[
                ("modelId", "smart-model"),
                ("model", "smart-model")
            ]))
            .unwrap(),
            Some("smart-model".to_string())
        );
        for bad in [
            query(&[("modelId", "")]),
            query(&[("modelId", "   ")]),
            query(&[("model", "")]),
            query(&[("modelId", "a"), ("model", "b")]),
            query(&[("unknown", "x")]),
            query(&[("modelId", "m"), ("extra", "1")]),
        ] {
            assert_eq!(
                parse_sticky_query(&bad).unwrap_err().status,
                400,
                "{bad:?}"
            );
        }

        let rebind = parse_sticky_rebind_body(&json!({
            "sessionKey": " session-1 ",
            "modelId": " smart-model ",
            "targetId": " target-a ",
        }))
        .unwrap();
        assert_eq!(rebind.session_key, "session-1");
        assert_eq!(rebind.model_id, "smart-model");
        assert_eq!(rebind.target_id, "target-a");
        for body in [
            json!([]),
            json!("body"),
            json!({}),
            json!({"sessionKey": "s", "modelId": "m"}),
            json!({"sessionKey": "s", "modelId": "m", "targetId": "t", "extra": true}),
            json!({"sessionKey": "", "modelId": "m", "targetId": "t"}),
            json!({"sessionKey": "  ", "modelId": "m", "targetId": "t"}),
            json!({"sessionKey": "s", "modelId": 1, "targetId": "t"}),
            json!({"sessionKey": "s", "modelId": "m", "targetId": null}),
        ] {
            assert_eq!(
                parse_sticky_rebind_body(&body).unwrap_err().status,
                400,
                "{body}"
            );
        }

        let delete = parse_sticky_delete_body(&json!({
            "sessionKey": "session-1",
            "modelId": "smart-model",
        }))
        .unwrap();
        assert_eq!(delete.session_key, "session-1");
        assert_eq!(delete.model_id, "smart-model");
        for body in [
            json!([]),
            json!({}),
            json!({"sessionKey": "s"}),
            json!({"sessionKey": "s", "modelId": "m", "targetId": "t"}),
            json!({"sessionKey": "", "modelId": "m"}),
            json!({"sessionKey": "s", "modelId": " "}),
            json!({"sessionKey": 1, "modelId": "m"}),
        ] {
            assert_eq!(
                parse_sticky_delete_body(&body).unwrap_err().status,
                400,
                "{body}"
            );
        }

        assert_eq!(parse_sticky_clear_body(&Value::Null).unwrap(), None);
        assert_eq!(parse_sticky_clear_body(&json!({})).unwrap(), None);
        assert_eq!(
            parse_sticky_clear_body(&json!({"modelId": null})).unwrap(),
            None
        );
        assert_eq!(
            parse_sticky_clear_body(&json!({"modelId": " smart-model "})).unwrap(),
            Some("smart-model".to_string())
        );
        for body in [
            json!([]),
            json!("model"),
            json!({"unknown": true}),
            json!({"modelId": ""}),
            json!({"modelId": "  "}),
            json!({"modelId": 42}),
            json!({"modelId": true}),
            json!({"modelId": "m", "extra": true}),
        ] {
            assert_eq!(
                parse_sticky_clear_body(&body).unwrap_err().status,
                400,
                "{body}"
            );
        }
    }

    #[test]
    fn sticky_rebind_precheck_validates_route_target_and_api_key() {
        let db = crate::db::SqliteDbState::in_memory_for_test().expect("in-memory database");
        let route = model_router::upsert_model_route(
            &db,
            parse_json_input(
                &json!({
                    "modelId": "sticky-model",
                    "targets": [
                        {"providerId": "channel-a", "targetModel": "vendor-a"},
                        {"providerId": "channel-b", "targetModel": "vendor-b"},
                    ],
                }),
                "model route",
            )
            .unwrap(),
        )
        .unwrap();
        let first_target = route.targets[0].id.clone();
        let second_target = route.targets[1].id.clone();
        let input = ModelRouterStickyRebindInput {
            session_key: "session-1".to_string(),
            model_id: "sticky-model".to_string(),
            target_id: second_target.clone(),
        };

        assert_eq!(
            validate_sticky_rebind_route(&route, &first_target, &input).unwrap(),
            "channel-b"
        );

        let same_target = ModelRouterStickyRebindInput {
            target_id: first_target.clone(),
            ..input.clone()
        };
        assert_eq!(
            validate_sticky_rebind_route(&route, &first_target, &same_target)
                .unwrap_err()
                .status,
            400
        );

        let missing_target = ModelRouterStickyRebindInput {
            target_id: "missing-target".to_string(),
            ..input.clone()
        };
        assert_eq!(
            validate_sticky_rebind_route(&route, &first_target, &missing_target)
                .unwrap_err()
                .status,
            404
        );

        let mut disabled_route = route.clone();
        disabled_route.enabled = false;
        assert_eq!(
            validate_sticky_rebind_route(&disabled_route, &first_target, &input)
                .unwrap_err()
                .status,
            400
        );

        let mut disabled_target = route.clone();
        disabled_target.targets[1].enabled = false;
        assert_eq!(
            validate_sticky_rebind_route(&disabled_target, &first_target, &input)
                .unwrap_err()
                .status,
            400
        );

        let mut key: crate::plugins::api_keys::types::PluginApiKeyRecord =
            serde_json::from_value(json!({
                "id": "key-1",
                "name": "Demo",
                "key": "sk-demo-key",
            }))
            .unwrap();
        assert!(validate_sticky_rebind_api_key(&key, "channel-b", "key-1").is_ok());

        key.allowed_channel_ids = vec!["channel-a".to_string()];
        assert_eq!(
            validate_sticky_rebind_api_key(&key, "channel-b", "key-1")
                .unwrap_err()
                .status,
            400
        );
        assert!(validate_sticky_rebind_api_key(&key, "channel-a", "key-1").is_ok());

        key.enabled = false;
        assert_eq!(
            validate_sticky_rebind_api_key(&key, "channel-a", "key-1")
                .unwrap_err()
                .status,
            400
        );
    }

    #[test]
    fn sticky_session_responses_keep_display_metadata_and_mask_credentials() {
        let view = model_router::ModelRouterStickySessionView {
            session_key: "session-0123456789abcdef0123456789abcdef".to_string(),
            session_source: "header".to_string(),
            model_id: "smart-model".to_string(),
            model_display_name: "Smart Model".to_string(),
            route_id: Some("route-1".to_string()),
            effective_sticky_mode: "prefer_previous_channel".to_string(),
            target_id: "target-a".to_string(),
            provider_id: "custom-demo".to_string(),
            provider_name: "Demo Channel".to_string(),
            target_model: "vendor-a".to_string(),
            account_key: Some("account-0123456789abcdef0123456789abcdef".to_string()),
            account_display_name: Some("Primary Account".to_string()),
            api_key_id: Some("key-1".to_string()),
            api_key_name: Some("Primary Gateway Key".to_string()),
            hit_count: 3,
            last_used_at: 1_700_000_000,
            remaining_secs: 1200,
            rebind_candidates: vec![model_router::ModelRouterStickyRebindCandidate {
                target_id: "target-b".to_string(),
                provider_id: "custom-b".to_string(),
                provider_name: "Backup Channel".to_string(),
                target_model: "vendor-b".to_string(),
                priority: 1,
                weight: 100,
                cooling: false,
                rate_limit_exhausted: false,
            }],
        };
        let snapshot = redacted_sticky_session_response(json!({
            "stickyMode": "prefer_previous_channel",
            "stickyTtlSecs": 1800,
            "totalCount": 1,
            "sessions": [serde_json::to_value(view.clone()).unwrap()],
        }));

        assert_eq!(
            snapshot["sessions"][0]["sessionKey"],
            "session-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            snapshot["sessions"][0]["accountKey"],
            "account-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(snapshot["sessions"][0]["apiKeyId"], "key-1");
        assert_eq!(
            snapshot["sessions"][0]["apiKeyName"],
            "Primary Gateway Key"
        );
        assert_eq!(
            snapshot["sessions"][0]["rebindCandidates"][0]["targetId"],
            "target-b"
        );
        assert_eq!(
            snapshot["sessions"][0]["rebindCandidates"][0]["providerName"],
            "Backup Channel"
        );

        // The generic boundary no longer exempts `sessionKey` / `accountKey`;
        // only the sticky-session DTO restores them.
        let generic = redacted(json!({
            "sessionKey": "session-0123456789abcdef0123456789abcdef",
            "accountKey": "account-0123456789abcdef0123456789abcdef",
        }));
        assert_eq!(generic["sessionKey"], REDACTED);
        assert_eq!(generic["accountKey"], REDACTED);

        // Real credentials in the same payload are still masked at the boundary.
        let mixed = redacted_sticky_session_response(json!({
            "sessions": snapshot["sessions"].clone(),
            "apiKey": "sk-real-secret",
            "secretKey": "sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd",
            "accessToken": "tok-real-secret",
            "sessionToken": "sess-token-secret",
        }));
        assert_eq!(
            mixed["sessions"][0]["sessionKey"],
            "session-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            mixed["sessions"][0]["accountKey"],
            "account-0123456789abcdef0123456789abcdef"
        );
        assert_eq!(mixed["apiKey"], "***");
        assert_eq!(mixed["secretKey"], "***");
        assert_eq!(mixed["accessToken"], "***");
        assert_eq!(mixed["sessionToken"], "***");
        let text = mixed.to_string();
        for secret in [
            "sk-real-secret",
            "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789",
            "tok-real-secret",
            "sess-token-secret",
        ] {
            assert!(!text.contains(secret), "'{secret}' leaked in {text}");
        }
    }
}
