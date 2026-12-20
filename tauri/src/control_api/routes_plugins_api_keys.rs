//! `/v1/plugins/api-keys/*` routes for the plugin gateway API keys.
//!
//! `api-keys` is a reserved plugin namespace: it is dispatched before the
//! generic plugin `:id` arms so `GET /v1/plugins/api-keys` is the key list, not
//! a plugin lookup. Every handler calls the existing `plugins_*_api_key*`
//! Tauri commands (which own validation, the runtime refresh and the change
//! event); this module only validates the HTTP shape, gates writes through
//! `approve_write` and redacts the response boundary.
//!
//! Plaintext secrets never leave over HTTP: there is no reveal endpoint, and
//! creation / rotation responses return only the masked [`PluginApiKeyView`].
//! The desktop workspace is the only place that shows the full secret.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted};
use super::ServerContext;
use crate::plugins::api_keys::commands as api_key_commands;
use crate::plugins::api_keys::ip_filter::normalize_and_validate_allowed_ips;
use crate::plugins::api_keys::store as api_key_store;
use crate::plugins::api_keys::types::{
    ApiKeyAccessScope, CreatePluginApiKeyInput, PluginApiKeyView,
    SetPluginApiKeyNetworkAccessInput, UpdatePluginApiKeyInput,
};
use crate::plugins::{store as plugin_store, PluginManagerState};

/// The only writable fields on create and update.
const API_KEY_FIELDS: [&str; 8] = [
    "name",
    "remark",
    "channelScope",
    "allowedChannelIds",
    "allowedIps",
    "toolScope",
    "allowedToolNames",
    "enabled",
];
const USAGE_RANGES: [&str; 4] = ["today", "last_7_days", "last_30_days", "all"];

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_api_key_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("api-keys")
}

/// Fixed sub-paths of the collection that must never be read as a key id.
/// Kept separate from the `:id` arms so a wrong method still answers 405
/// instead of probing for a key called `auth` or `network`.
fn fixed_collection_sub_path(segments: &[String]) -> Option<&'static str> {
    match segments.get(2).map(String::as_str) {
        Some("auth") => Some("auth"),
        Some("network") => Some("network"),
        _ => None,
    }
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    let id = segments.get(2).map(String::as_str);
    let tail = segments.get(3).map(String::as_str);
    // `auth` and `network` are fixed sub-paths of the collection, not key ids.
    if let Some(sub_path) = fixed_collection_sub_path(segments) {
        return match (sub_path, method, segments.len()) {
            ("auth", &Method::PUT, 3) => set_auth(context, body).await,
            ("network", &Method::PUT, 3) => set_network(context, body).await,
            _ => Err(api_key_route_error(method, segments)),
        };
    }
    match (method, segments.len(), id, tail) {
        (&Method::GET, 2, _, _) => list_api_keys(context),
        (&Method::POST, 2, _, _) => create_api_key(context, body).await,
        (&Method::GET, 3, Some(id), _) => get_api_key(context, id),
        (&Method::PUT, 3, Some(id), _) => update_api_key(context, id, body).await,
        (&Method::PUT, 4, Some(id), Some("enabled")) => {
            set_enabled(context, id, body).await
        }
        (&Method::POST, 4, Some(id), Some("rotate")) => rotate_api_key(context, id).await,
        (&Method::DELETE, 3, Some(id), _) => delete_api_key(context, id).await,
        (&Method::GET, 4, Some(id), Some("usage")) => usage(context, id, query),
        _ => Err(api_key_route_error(method, segments)),
    }
}

// ---- Handlers ---------------------------------------------------------------

fn list_api_keys(context: &ServerContext) -> ApiResult<Value> {
    let response =
        api_key_commands::plugins_list_api_keys(context.app.clone(), manager_state(context))
            .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(response)?))
}

fn get_api_key(context: &ServerContext, raw_id: &str) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?;
    let view = existing_api_key(context, id)?;
    Ok(redacted(serde_json::to_value(view)?))
}

async fn set_auth(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let enabled = parse_enabled_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.set_auth",
        format!(
            "{} plugin gateway API key authentication",
            if enabled { "Enable" } else { "Disable" }
        ),
        None,
        false,
    )
    .await?;
    let response = api_key_commands::plugins_set_api_key_auth_enabled(
        context.app.clone(),
        manager_state(context),
        enabled,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(response)?))
}

/// Enable/disable non-local access and edit the global source allowlist.
///
/// The authentication precondition is checked against the database before the
/// approval dialog opens: allowing `0.0.0.0` without key authentication would
/// expose every `/plugin/*` route to the LAN.
async fn set_network(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_network_input(body)?;
    let settings = plugin_store::get_plugin_settings(manager_state(context).db())
        .map_err(ApiError::from)?;
    ensure_remote_access_allowed(settings.api_key_auth_enabled, &input)?;
    let summary = match input.allow_remote {
        Some(true) => "Allow non-local connections to the plugin gateway".to_string(),
        Some(false) => "Block non-local connections to the plugin gateway".to_string(),
        None => "Update the plugin gateway source IP allowlist".to_string(),
    };
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.set_network",
        summary,
        None,
        false,
    )
    .await?;
    let response = api_key_commands::plugins_set_api_key_network_access(
        context.app.clone(),
        manager_state(context),
        input,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(response)?))
}

async fn create_api_key(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let input = parse_create_input(body)?;
    validate_create_access_scopes(&input)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.create",
        format!("Create plugin API key '{}'", input.name),
        None,
        false,
    )
    .await?;
    let created = api_key_commands::plugins_create_api_key(
        context.app.clone(),
        manager_state(context),
        input,
    )
    .map_err(ApiError::from)?;
    // Only the masked view crosses the HTTP boundary; `secretKey` stays in the
    // desktop workspace.
    Ok(redacted(serde_json::to_value(created.item)?))
}

async fn update_api_key(
    context: &ServerContext,
    raw_id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?.to_string();
    // A typo in the path must be a 404 without opening an approval dialog.
    let current = existing_api_key(context, &id)?;
    let input = parse_update_input(body, &id)?;
    validate_update_access_scopes(&current, &input)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.update",
        format!("Update plugin API key '{}'", current.name),
        Some(id.clone()),
        false,
    )
    .await?;
    let updated = api_key_commands::plugins_update_api_key(
        context.app.clone(),
        manager_state(context),
        input,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(updated)?))
}

async fn set_enabled(context: &ServerContext, raw_id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?.to_string();
    let current = existing_api_key(context, &id)?;
    let enabled = parse_enabled_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.set_enabled",
        format!(
            "{} plugin API key '{}'",
            if enabled { "Enable" } else { "Disable" },
            current.name
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    let updated = api_key_commands::plugins_set_api_key_enabled(
        context.app.clone(),
        manager_state(context),
        id,
        enabled,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(updated)?))
}

async fn rotate_api_key(context: &ServerContext, raw_id: &str) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?.to_string();
    let current = existing_api_key(context, &id)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.api_key.rotate",
        format!("Rotate the secret of plugin API key '{}'", current.name),
        Some(id.clone()),
        false,
    )
    .await?;
    let rotated = api_key_commands::plugins_rotate_api_key(
        context.app.clone(),
        manager_state(context),
        id,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(rotated.item)?))
}

async fn delete_api_key(context: &ServerContext, raw_id: &str) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?.to_string();
    let current = existing_api_key(context, &id)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.api_key.delete",
        format!("Delete plugin API key '{}'", current.name),
        Some(id.clone()),
        false,
    )
    .await?;
    api_key_commands::plugins_delete_api_key(
        context.app.clone(),
        manager_state(context),
        id.clone(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "id": id, "deleted": true })))
}

fn usage(
    context: &ServerContext,
    raw_id: &str,
    query: &HashMap<String, String>,
) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?;
    existing_api_key(context, id)?;
    let range = parse_usage_range(query)?;
    let detail = api_key_commands::plugins_get_api_key_usage(
        manager_state(context),
        id.to_string(),
        Some(range.to_string()),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(detail)?))
}

// ---- Request parsing --------------------------------------------------------

/// `{ "enabled": true|false }` exactly; unknown keys and non-booleans are a
/// 400 before any approval dialog.
fn parse_enabled_body(body: &Value) -> ApiResult<bool> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["enabled"])?;
    match object.get("enabled") {
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(ApiError::bad_request("'enabled' must be a boolean")),
    }
}

fn parse_create_input(body: &Value) -> ApiResult<CreatePluginApiKeyInput> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &API_KEY_FIELDS)?;
    Ok(CreatePluginApiKeyInput {
        name: required_name(object)?,
        remark: optional_string_field(object, "remark")?,
        // Custom hidden secrets are desktop-only; Control API keeps the
        // documented field set and always lets the backend generate the key.
        key: None,
        channel_scope: parse_optional_access_scope(object, "channelScope")?,
        allowed_channel_ids: parse_optional_string_list(object, "allowedChannelIds")?,
        tool_scope: parse_optional_access_scope(object, "toolScope")?,
        allowed_tool_names: parse_optional_string_list(object, "allowedToolNames")?,
        allowed_ips: optional_allowed_ips(object)?,
        enabled: optional_bool_field(object, "enabled")?,
    })
}

fn parse_update_input(body: &Value, id: &str) -> ApiResult<UpdatePluginApiKeyInput> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'name', 'remark', 'channelScope', 'allowedChannelIds', 'toolScope', 'allowedToolNames', 'allowedIps' or 'enabled'",
        ));
    }
    reject_unknown_fields(object, &API_KEY_FIELDS)?;
    Ok(UpdatePluginApiKeyInput {
        id: id.to_string(),
        name: optional_name(object)?,
        remark: optional_string_field(object, "remark")?,
        key: None,
        channel_scope: parse_optional_access_scope(object, "channelScope")?,
        allowed_channel_ids: parse_optional_string_list(object, "allowedChannelIds")?,
        tool_scope: parse_optional_access_scope(object, "toolScope")?,
        allowed_tool_names: parse_optional_string_list(object, "allowedToolNames")?,
        allowed_ips: optional_allowed_ips(object)?,
        enabled: optional_bool_field(object, "enabled")?,
    })
}

/// Validate the channel/tool scope combinations before the approval dialog
/// opens, using the same resolvers the store applies on write. For updates
/// the stored record's view supplies the existing lists for fallback rules.
fn validate_create_access_scopes(input: &CreatePluginApiKeyInput) -> ApiResult<()> {
    let (channel_scope, _) = api_key_store::resolve_create_channel_scope(
        input.channel_scope,
        input.allowed_channel_ids.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    api_key_store::resolve_create_tool_scope(
        input.tool_scope,
        input.allowed_tool_names.as_deref(),
        channel_scope,
    )
    .map_err(ApiError::bad_request)?;
    Ok(())
}

fn validate_update_access_scopes(
    current: &PluginApiKeyView,
    input: &UpdatePluginApiKeyInput,
) -> ApiResult<()> {
    api_key_store::resolve_update_channel_scope(
        current.channel_scope,
        &current.allowed_channel_ids,
        input.channel_scope,
        input.allowed_channel_ids.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    api_key_store::resolve_update_tool_scope(
        current.tool_scope,
        &current.allowed_tool_names,
        input.tool_scope,
        input.allowed_tool_names.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    Ok(())
}

/// `PUT /v1/plugins/api-keys/network` body: at least one of `allowRemote` and
/// `allowedIps`; both are optional so the switch and the allowlist can be
/// edited independently.
fn parse_network_input(body: &Value) -> ApiResult<SetPluginApiKeyNetworkAccessInput> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'allowRemote' or 'allowedIps'",
        ));
    }
    reject_unknown_fields(object, &["allowRemote", "allowedIps"])?;
    Ok(SetPluginApiKeyNetworkAccessInput {
        allow_remote: optional_bool_field(object, "allowRemote")?,
        allowed_ips: optional_allowed_ips(object)?,
    })
}

/// Non-local access is only meaningful when requests are authenticated;
/// reject it before the approval dialog instead of failing after the user
/// already approved. Pure so the route contract is unit-testable.
fn ensure_remote_access_allowed(
    auth_enabled: bool,
    input: &SetPluginApiKeyNetworkAccessInput,
) -> ApiResult<()> {
    if input.allow_remote == Some(true) && !auth_enabled {
        return Err(ApiError::bad_request(
            "Cannot allow non-local connections while plugin API key authentication is disabled. Enable API key authentication first.",
        ));
    }
    Ok(())
}

fn parse_usage_range(query: &HashMap<String, String>) -> ApiResult<&'static str> {
    match query.get("range").map(|value| value.trim()) {
        None => Ok("all"),
        Some(value) => USAGE_RANGES
            .iter()
            .copied()
            .find(|candidate| *candidate == value)
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "'range' must be one of today, last_7_days, last_30_days or all, got '{value}'"
                ))
            }),
    }
}

fn require_object(body: &Value) -> ApiResult<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))
}

fn reject_unknown_fields(object: &Map<String, Value>, allowed: &[&str]) -> ApiResult<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown plugin API key field '{key}'"
            )));
        }
    }
    Ok(())
}

fn required_name(object: &Map<String, Value>) -> ApiResult<String> {
    match object.get("name") {
        Some(Value::String(value)) if !value.trim().is_empty() => {
            Ok(value.trim().to_string())
        }
        Some(Value::String(_)) | None => Err(ApiError::bad_request("'name' is required")),
        Some(_) => Err(ApiError::bad_request("'name' must be a string")),
    }
}

/// `null` and an omitted field both mean "keep the stored name".
fn optional_name(object: &Map<String, Value>) -> ApiResult<Option<String>> {
    match object.get("name") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.trim().is_empty() => {
            Ok(Some(value.trim().to_string()))
        }
        Some(Value::String(_)) => Err(ApiError::bad_request("'name' must not be empty")),
        Some(_) => Err(ApiError::bad_request("'name' must be a string")),
    }
}

fn optional_string_field(object: &Map<String, Value>, key: &str) -> ApiResult<Option<String>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim().to_string())),
        Some(_) => Err(ApiError::bad_request(format!("'{key}' must be a string"))),
    }
}

fn optional_bool_field(object: &Map<String, Value>, key: &str) -> ApiResult<Option<bool>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ApiError::bad_request(format!("'{key}' must be a boolean"))),
    }
}

/// `channelScope` / `toolScope`: only `"all"`, `"selected"` or `"none"`,
/// trimmed and matched exactly lowercase like the other enum fields.
fn parse_optional_access_scope(
    object: &Map<String, Value>,
    field: &str,
) -> ApiResult<Option<ApiKeyAccessScope>> {
    match object.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => match raw.trim() {
            "all" => Ok(Some(ApiKeyAccessScope::All)),
            "selected" => Ok(Some(ApiKeyAccessScope::Selected)),
            "none" => Ok(Some(ApiKeyAccessScope::None)),
            other => Err(ApiError::bad_request(format!(
                "'{field}' must be one of all, selected or none, got '{other}'"
            ))),
        },
        Some(_) => Err(ApiError::bad_request(format!(
            "'{field}' must be a string"
        ))),
    }
}

/// `allowedChannelIds` / `allowedToolNames` is a string array; empty entries
/// are rejected instead of silently widening the key.
fn parse_optional_string_list(
    object: &Map<String, Value>,
    key: &str,
) -> ApiResult<Option<Vec<String>>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let text = item.as_str().ok_or_else(|| {
                    ApiError::bad_request(format!("'{key}' entries must be strings"))
                })?;
                let text = text.trim();
                if text.is_empty() {
                    return Err(ApiError::bad_request(format!(
                        "'{key}' entries must not be empty"
                    )));
                }
                values.push(text.to_string());
            }
            Ok(Some(values))
        }
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be an array of strings"
        ))),
    }
}

/// `allowedIps` is an array of IP / CIDR rules. Entries must not be blank (a
/// blank entry would silently widen the allowlist) and every rule is validated
/// and canonicalized before the approval dialog opens.
fn optional_allowed_ips(object: &Map<String, Value>) -> ApiResult<Option<Vec<String>>> {
    let entries = match object.get("allowedIps") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                let text = item.as_str().ok_or_else(|| {
                    ApiError::bad_request("'allowedIps' entries must be strings")
                })?;
                let text = text.trim();
                if text.is_empty() {
                    return Err(ApiError::bad_request(
                        "'allowedIps' entries must not be empty",
                    ));
                }
                values.push(text.to_string());
            }
            values
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'allowedIps' must be an array of strings",
            ))
        }
    };
    normalize_and_validate_allowed_ips(&entries)
        .map(Some)
        .map_err(ApiError::bad_request)
}

// ---- Shared helpers ---------------------------------------------------------

fn require_api_key_id(raw: &str) -> ApiResult<&str> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(ApiError::not_found("Plugin API key id is required"));
    }
    Ok(id)
}

/// The existence check that runs before every approval dialog.
fn existing_api_key(context: &ServerContext, id: &str) -> ApiResult<PluginApiKeyView> {
    let found = api_key_commands::plugins_get_api_key(manager_state(context), id.to_string())
        .map_err(ApiError::from)?;
    existing_api_key_from(found, id)
}

fn existing_api_key_from(
    found: Option<PluginApiKeyView>,
    id: &str,
) -> ApiResult<PluginApiKeyView> {
    found.ok_or_else(|| ApiError::not_found(format!("Plugin API key '{id}' was not found")))
}

fn is_known_api_key_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "api-keys"]
            | ["plugins", "api-keys", _]
            | ["plugins", "api-keys", _, "enabled"]
            | ["plugins", "api-keys", _, "rotate"]
            | ["plugins", "api-keys", _, "usage"]
    )
}

fn api_key_route_error(method: &Method, segments: &[String]) -> ApiError {
    if is_known_api_key_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!("Unknown plugin route '/{}'", segments.join("/")))
    }
}

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::api_keys::types::{
        PluginApiKeyCreatedView, PluginApiKeyListResponse, PluginApiKeyUsageBreakdownRow,
        PluginApiKeyUsageDetail, PluginApiKeyUsageSummary,
    };
    use serde_json::json;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn sample_view() -> PluginApiKeyView {
        PluginApiKeyView {
            id: "key-1".to_string(),
            name: "Primary".to_string(),
            remark: String::new(),
            key_prefix: "sk-atb-".to_string(),
            key_last4: "abcd".to_string(),
            key_preview: "sk-atb-••••••••abcd".to_string(),
            enabled: true,
            channel_scope: ApiKeyAccessScope::Selected,
            allowed_channel_ids: vec!["channel-a".to_string()],
            tool_scope: ApiKeyAccessScope::All,
            allowed_tool_names: Vec::new(),
            allowed_ips: vec!["192.168.31.0/24".to_string()],
            created_at: "2026-12-13T00:00:00+08:00".to_string(),
            updated_at: "2026-12-13T00:00:00+08:00".to_string(),
            usage: PluginApiKeyUsageSummary {
                request_count: 3,
                success_count: 2,
                input_tokens: 100,
                output_tokens: 20,
                cache_read_tokens: 10,
                cache_creation_tokens: 5,
                total_tokens: 135,
                total_cost_usd: "0.001200".to_string(),
                last_used_at: None,
            },
        }
    }

    #[test]
    fn the_api_keys_namespace_is_reserved_before_plugin_ids() {
        for parts in [
            vec!["plugins", "api-keys"],
            vec!["plugins", "api-keys", "auth"],
            vec!["plugins", "api-keys", "network"],
            vec!["plugins", "api-keys", "key-1"],
            vec!["plugins", "api-keys", "key-1", "enabled"],
            vec!["plugins", "api-keys", "key-1", "rotate"],
            vec!["plugins", "api-keys", "key-1", "usage"],
        ] {
            assert!(is_api_key_route(&segments(&parts)), "{parts:?}");
        }
        assert!(!is_api_key_route(&segments(&["plugins", "api-keys-other"])));
        assert!(!is_api_key_route(&segments(&["plugins"])));
        assert!(!is_api_key_route(&segments(&["readers", "api-keys"])));
    }

    #[test]
    fn auth_and_network_are_fixed_sub_paths_not_key_ids() {
        assert_eq!(
            fixed_collection_sub_path(&segments(&["plugins", "api-keys", "auth"])),
            Some("auth")
        );
        assert_eq!(
            fixed_collection_sub_path(&segments(&["plugins", "api-keys", "network"])),
            Some("network")
        );
        // A real key id must still reach the `:id` arms.
        assert_eq!(
            fixed_collection_sub_path(&segments(&["plugins", "api-keys", "key-1"])),
            None
        );
        assert_eq!(
            fixed_collection_sub_path(&segments(&["plugins", "api-keys"])),
            None
        );
    }

    #[test]
    fn known_api_key_paths_get_405_and_unknown_leaves_get_404() {
        let method = Method::PATCH;
        for parts in [
            vec!["plugins", "api-keys"],
            vec!["plugins", "api-keys", "auth"],
            vec!["plugins", "api-keys", "network"],
            vec!["plugins", "api-keys", "key-1"],
            vec!["plugins", "api-keys", "key-1", "enabled"],
            vec!["plugins", "api-keys", "key-1", "rotate"],
            vec!["plugins", "api-keys", "key-1", "usage"],
        ] {
            assert_eq!(
                api_key_route_error(&method, &segments(&parts)).status,
                405,
                "{parts:?}"
            );
        }
        assert_eq!(
            api_key_route_error(&method, &segments(&["plugins", "api-keys", "key-1", "extra"]))
                .status,
            404
        );
        assert_eq!(
            api_key_route_error(&method, &segments(&["plugins", "api-keys", "auth", "extra"]))
                .status,
            404
        );
        assert_eq!(
            api_key_route_error(
                &method,
                &segments(&["plugins", "api-keys", "network", "extra"])
            )
            .status,
            404
        );
    }

    #[test]
    fn auth_and_enabled_bodies_require_exactly_one_boolean() {
        assert!(parse_enabled_body(&json!({ "enabled": true })).unwrap());
        assert!(!parse_enabled_body(&json!({ "enabled": false })).unwrap());

        for body in [
            json!({}),
            json!([]),
            json!({ "enabled": "true" }),
            json!({ "enabled": 1 }),
            json!({ "enabled": null }),
            json!({ "enabled": true, "extra": 1 }),
        ] {
            let error = parse_enabled_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn create_requires_a_name_and_rejects_unknown_or_mistyped_fields() {
        let input = parse_create_input(&json!({
            "name": " Primary ",
            "remark": " note ",
            "channelScope": "selected",
            "allowedChannelIds": [" channel-a ", "channel-b"],
            "toolScope": "selected",
            "allowedToolNames": [" web_search ", "web_fetch"],
            "allowedIps": [" 192.168.31.3/24 ", "fe80::1", "192.168.31.3/24"],
            "enabled": false,
        }))
        .unwrap();
        assert_eq!(input.name, "Primary");
        assert_eq!(input.remark.as_deref(), Some("note"));
        assert_eq!(input.channel_scope, Some(ApiKeyAccessScope::Selected));
        assert_eq!(
            input.allowed_channel_ids,
            Some(vec!["channel-a".to_string(), "channel-b".to_string()])
        );
        assert_eq!(input.tool_scope, Some(ApiKeyAccessScope::Selected));
        assert_eq!(
            input.allowed_tool_names,
            Some(vec!["web_search".to_string(), "web_fetch".to_string()])
        );
        // Host bits are masked and duplicates collapse before approval.
        assert_eq!(
            input.allowed_ips,
            Some(vec!["192.168.31.0/24".to_string(), "fe80::1".to_string()])
        );
        assert_eq!(input.enabled, Some(false));

        // Omitted optionals stay absent; the backend then defaults to enabled,
        // every channel and any source address.
        let input = parse_create_input(&json!({ "name": "Secondary" })).unwrap();
        assert!(input.remark.is_none());
        assert!(input.channel_scope.is_none());
        assert!(input.allowed_channel_ids.is_none());
        assert!(input.tool_scope.is_none());
        assert!(input.allowed_tool_names.is_none());
        assert!(input.allowed_ips.is_none());
        assert!(input.enabled.is_none());

        for body in [
            json!({}),
            json!({ "name": "" }),
            json!({ "name": "   " }),
            json!({ "name": 42 }),
            json!({ "name": "x", "unknown": true }),
            json!({ "name": "x", "enabled": "yes" }),
            json!({ "name": "x", "remark": 1 }),
            json!({ "name": "x", "allowedChannelIds": "channel-a" }),
            json!({ "name": "x", "allowedChannelIds": [42] }),
            json!({ "name": "x", "allowedChannelIds": [""] }),
            json!({ "name": "x", "allowedToolNames": "web_search" }),
            json!({ "name": "x", "allowedToolNames": [42] }),
            json!({ "name": "x", "allowedToolNames": [""] }),
            json!({ "name": "x", "channelScope": "ALL" }),
            json!({ "name": "x", "channelScope": "everyone" }),
            json!({ "name": "x", "channelScope": 1 }),
            json!({ "name": "x", "toolScope": true }),
            json!({ "name": "x", "allowedIps": "192.168.31.3" }),
            json!({ "name": "x", "allowedIps": [42] }),
            json!({ "name": "x", "allowedIps": [""] }),
            json!({ "name": "x", "allowedIps": ["not-an-ip"] }),
            json!({ "name": "x", "allowedIps": ["192.168.31.0/33"] }),
            json!([]),
        ] {
            let error = parse_create_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn update_rejects_empty_unknown_or_empty_name_bodies() {
        let input = parse_update_input(
            &json!({
                "name": " Renamed ",
                "remark": "",
                "channelScope": "all",
                "allowedChannelIds": ["channel-c"],
                "toolScope": "none",
                "allowedToolNames": ["web_search"],
                "allowedIps": ["10.0.0.0/8", "10.0.0.0/8"],
                "enabled": true,
            }),
            "key-1",
        )
        .unwrap();
        assert_eq!(input.id, "key-1");
        assert_eq!(input.name.as_deref(), Some("Renamed"));
        assert_eq!(input.remark.as_deref(), Some(""));
        assert_eq!(input.channel_scope, Some(ApiKeyAccessScope::All));
        assert_eq!(
            input.allowed_channel_ids,
            Some(vec!["channel-c".to_string()])
        );
        assert_eq!(input.tool_scope, Some(ApiKeyAccessScope::None));
        assert_eq!(
            input.allowed_tool_names,
            Some(vec!["web_search".to_string()])
        );
        assert_eq!(input.allowed_ips, Some(vec!["10.0.0.0/8".to_string()]));
        assert_eq!(input.enabled, Some(true));

        // `null` means "keep the stored value" for every optional field; an
        // empty array clears the IP allowlist.
        let input = parse_update_input(
            &json!({
                "name": null,
                "remark": null,
                "channelScope": null,
                "allowedChannelIds": null,
                "toolScope": null,
                "allowedToolNames": null,
                "allowedIps": null,
                "enabled": null
            }),
            "key-1",
        )
        .unwrap();
        assert!(input.name.is_none());
        assert!(input.remark.is_none());
        assert!(input.channel_scope.is_none());
        assert!(input.allowed_channel_ids.is_none());
        assert!(input.tool_scope.is_none());
        assert!(input.allowed_tool_names.is_none());
        assert!(input.allowed_ips.is_none());
        assert!(input.enabled.is_none());

        let input = parse_update_input(&json!({ "allowedIps": [] }), "key-1").unwrap();
        assert_eq!(input.allowed_ips, Some(Vec::new()));

        for body in [
            json!({}),
            json!([]),
            json!({ "unknown": true }),
            json!({ "name": "" }),
            json!({ "name": "   " }),
            json!({ "name": 42 }),
            json!({ "enabled": "yes" }),
            json!({ "allowedChannelIds": ["ok", 1] }),
            json!({ "channelScope": "Selected" }),
            json!({ "toolScope": "" }),
            json!({ "allowedToolNames": ["ok", 1] }),
            json!({ "allowedIps": ["ok"] }),
            json!({ "allowedIps": [true] }),
            json!({ "allowedIps": [""] }),
        ] {
            let error = parse_update_input(&body, "key-1").unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn network_body_accepts_either_field_and_canonicalizes_allowlists() {
        let input = parse_network_input(&json!({ "allowRemote": true })).unwrap();
        assert_eq!(input.allow_remote, Some(true));
        assert!(input.allowed_ips.is_none());

        let input = parse_network_input(&json!({
            "allowRemote": false,
            "allowedIps": [" 192.168.31.3/24 ", "::ffff:192.168.31.3", "fd00::/8"],
        }))
        .unwrap();
        assert_eq!(input.allow_remote, Some(false));
        assert_eq!(
            input.allowed_ips,
            Some(vec![
                "192.168.31.0/24".to_string(),
                "192.168.31.3".to_string(),
                "fd00::/8".to_string()
            ])
        );

        // An empty array clears the global allowlist.
        let input = parse_network_input(&json!({ "allowedIps": [] })).unwrap();
        assert_eq!(input.allowed_ips, Some(Vec::new()));

        for body in [
            json!({}),
            json!([]),
            json!({ "unknown": true }),
            json!({ "allowRemote": "true" }),
            json!({ "allowRemote": 1 }),
            json!({ "allowedIps": "192.168.31.3" }),
            json!({ "allowedIps": [42] }),
            json!({ "allowedIps": [""] }),
            json!({ "allowedIps": ["not-an-ip"] }),
            json!({ "allowedIps": ["192.168.31.0/33"] }),
        ] {
            let error = parse_network_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn create_access_scope_combinations_are_validated_before_approval() {
        let validate = |body: Value| -> ApiResult<()> {
            let input = parse_create_input(&body)?;
            validate_create_access_scopes(&input)
        };

        // Valid combinations.
        for body in [
            json!({ "name": "default" }),
            json!({
                "name": "channel selected",
                "channelScope": "selected",
                "allowedChannelIds": ["channel-a"]
            }),
            json!({
                "name": "legacy channel list",
                "allowedChannelIds": ["channel-a"]
            }),
            json!({
                "name": "tool selected",
                "channelScope": "none",
                "toolScope": "selected",
                "allowedToolNames": ["web_search", "web_fetch"]
            }),
            json!({
                "name": "tools only",
                "toolScope": "selected",
                "allowedToolNames": ["web_search"]
            }),
            json!({
                "name": "blocked",
                "channelScope": "none",
                "toolScope": "none"
            }),
            json!({
                "name": "channel none tools all",
                "channelScope": "none",
                "toolScope": "all"
            }),
        ] {
            assert!(validate(body.clone()).is_ok(), "{body}");
        }

        // Contradictory combinations must be 400 well before `approve_write`.
        for body in [
            json!({
                "name": "x",
                "channelScope": "all",
                "allowedChannelIds": ["channel-a"]
            }),
            json!({
                "name": "x",
                "channelScope": "none",
                "allowedChannelIds": ["channel-a"]
            }),
            json!({ "name": "x", "channelScope": "selected" }),
            json!({
                "name": "x",
                "channelScope": "selected",
                "allowedChannelIds": []
            }),
            json!({
                "name": "x",
                "toolScope": "all",
                "allowedToolNames": ["web_search"]
            }),
            json!({
                "name": "x",
                "toolScope": "none",
                "allowedToolNames": ["web_search"]
            }),
            json!({ "name": "x", "toolScope": "selected" }),
            json!({
                "name": "x",
                "toolScope": "selected",
                "allowedToolNames": []
            }),
        ] {
            let error = validate(body.clone()).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn update_access_scope_combinations_merge_with_the_stored_key() {
        let selected_view = PluginApiKeyView {
            channel_scope: ApiKeyAccessScope::Selected,
            allowed_channel_ids: vec!["channel-a".to_string()],
            tool_scope: ApiKeyAccessScope::Selected,
            allowed_tool_names: vec!["web_search".to_string()],
            ..sample_view()
        };
        let all_view = PluginApiKeyView {
            channel_scope: ApiKeyAccessScope::All,
            allowed_channel_ids: Vec::new(),
            tool_scope: ApiKeyAccessScope::All,
            allowed_tool_names: Vec::new(),
            ..sample_view()
        };
        let legacy_channel_view = PluginApiKeyView {
            channel_scope: ApiKeyAccessScope::Selected,
            allowed_channel_ids: vec!["channel-a".to_string()],
            tool_scope: ApiKeyAccessScope::None,
            allowed_tool_names: Vec::new(),
            ..sample_view()
        };
        let validate = |current: &PluginApiKeyView, body: Value| -> ApiResult<()> {
            let input = parse_update_input(&body, "key-1")?;
            validate_update_access_scopes(current, &input)
        };

        // Omitting both fields on a dimension keeps the stored value.
        assert!(validate(&selected_view, json!({ "remark": "note" })).is_ok());
        assert!(validate(&legacy_channel_view, json!({ "allowedChannelIds": [] })).is_ok());
        // `selected` without a new list falls back to the stored list.
        assert!(validate(
            &selected_view,
            json!({ "channelScope": "selected", "toolScope": "selected" })
        )
        .is_ok());
        // Selecting on a record with no stored list is rejected before approval.
        let error = validate(&all_view, json!({ "channelScope": "selected" })).unwrap_err();
        assert_eq!(error.status, 400);
        let error = validate(&legacy_channel_view, json!({ "toolScope": "selected" })).unwrap_err();
        assert_eq!(error.status, 400);
        // Contradictions stay 400.
        for (current, body) in [
            (
                &selected_view,
                json!({ "channelScope": "all", "allowedChannelIds": ["channel-a"] }),
            ),
            (
                &selected_view,
                json!({ "toolScope": "none", "allowedToolNames": ["web_search"] }),
            ),
            (
                &all_view,
                json!({ "channelScope": "selected", "allowedChannelIds": [] }),
            ),
        ] {
            let error = validate(current, body.clone()).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn remote_access_is_rejected_before_approval_when_auth_is_off() {
        let input = |allow_remote| SetPluginApiKeyNetworkAccessInput {
            allow_remote,
            allowed_ips: None,
        };

        let error = ensure_remote_access_allowed(false, &input(Some(true))).unwrap_err();
        assert_eq!(error.status, 400);
        assert!(error.message.contains("authentication is disabled"));

        for (auth_enabled, allow_remote) in [
            (true, Some(true)),
            (false, Some(false)),
            (false, None),
        ] {
            assert!(
                ensure_remote_access_allowed(auth_enabled, &input(allow_remote)).is_ok(),
                "auth_enabled={auth_enabled} allow_remote={allow_remote:?}"
            );
        }
    }

    #[test]
    fn usage_range_defaults_to_all_and_rejects_unknown_values() {
        let mut query = HashMap::new();
        assert_eq!(parse_usage_range(&query).unwrap(), "all");

        for range in USAGE_RANGES {
            query.insert("range".to_string(), range.to_string());
            assert_eq!(parse_usage_range(&query).unwrap(), range);
        }

        for raw in ["", "year", "LAST_7_DAYS", "all "] {
            query.insert("range".to_string(), raw.to_string());
            let result = parse_usage_range(&query);
            if raw == "all " {
                // Surrounding whitespace is trimmed.
                assert_eq!(result.unwrap(), "all");
            } else {
                assert_eq!(result.unwrap_err().status, 400, "{raw}");
            }
        }
    }

    #[test]
    fn missing_keys_are_404_before_any_approval() {
        let error = existing_api_key_from(None, "missing").unwrap_err();
        assert_eq!(error.status, 404);
        assert_eq!(error.code, "not_found");
        assert_eq!(
            require_api_key_id("  ").unwrap_err().status,
            404,
            "an empty id must not reach the command"
        );
    }

    #[test]
    fn list_redaction_keeps_metadata_and_never_contains_a_secret() {
        let response = PluginApiKeyListResponse {
            auth_enabled: true,
            items: vec![sample_view()],
            allow_remote: true,
            allowed_ips: vec!["192.168.31.0/24".to_string()],
            gateway_running: true,
            gateway_listen_host: "0.0.0.0".to_string(),
            gateway_listen_port: 37123,
            lan_addresses: vec!["192.168.31.3".to_string()],
        };
        let value = redacted(serde_json::to_value(response).unwrap());
        assert_eq!(value["authEnabled"], true);
        assert_eq!(value["allowRemote"], true);
        assert_eq!(value["allowedIps"][0], "192.168.31.0/24");
        assert_eq!(value["gatewayRunning"], true);
        assert_eq!(value["gatewayListenHost"], "0.0.0.0");
        assert_eq!(value["gatewayListenPort"], 37123);
        assert_eq!(value["lanAddresses"][0], "192.168.31.3");

        let item = &value["items"][0];
        assert_eq!(item["id"], "key-1");
        assert_eq!(item["keyPrefix"], "sk-atb-");
        assert_eq!(item["keyLast4"], "abcd");
        assert_eq!(item["keyPreview"], "sk-atb-••••••••abcd");
        assert_eq!(item["enabled"], true);
        assert_eq!(item["channelScope"], "selected");
        assert_eq!(item["allowedChannelIds"][0], "channel-a");
        assert_eq!(item["toolScope"], "all");
        assert_eq!(item["allowedToolNames"], json!([]));
        assert_eq!(item["usage"]["requestCount"], 3);
        assert_eq!(item["usage"]["totalCostUsd"], "0.001200");
        // The public view has no plaintext field at all.
        assert!(item.get("key").is_none());
        assert!(item.get("secretKey").is_none());
        assert!(!value.to_string().contains("sk-atb-AbCd"));
    }

    #[test]
    fn usage_breakdown_ids_survive_redaction() {
        let row = |id: &str| PluginApiKeyUsageBreakdownRow {
            id: id.to_string(),
            label: id.to_string(),
            request_count: 2,
            success_count: 2,
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            total_tokens: 15,
            total_cost_usd: "0.000100".to_string(),
        };
        let detail = PluginApiKeyUsageDetail {
            api_key_id: "key-1".to_string(),
            range: "all".to_string(),
            summary: PluginApiKeyUsageSummary::default(),
            by_model: vec![row("claude-3-5-haiku-20241022")],
            by_channel: vec![row("custom-1234567890abcdef1234")],
        };

        // The usage response goes through the same `redacted()` boundary as
        // `GET /v1/plugins/api-keys/:id/usage`. The long model/channel ids are
        // data, not credentials: the `key`-suffix heuristic must not mask them.
        let value = redacted(serde_json::to_value(detail).unwrap());
        assert_eq!(value["byModel"][0]["id"], "claude-3-5-haiku-20241022");
        assert_eq!(value["byChannel"][0]["id"], "custom-1234567890abcdef1234");
        assert!(value["byModel"][0].get("key").is_none());
        assert!(value["byChannel"][0].get("key").is_none());
        assert!(!value.to_string().contains("***"));
    }

    #[test]
    fn created_view_redaction_masks_only_the_secret_field() {
        let secret = "sk-atb-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789abcd";
        let created = PluginApiKeyCreatedView {
            item: sample_view(),
            secret_key: secret.to_string(),
        };

        // The route returns `created.item` only, so the HTTP body cannot carry
        // the plaintext secret even before redaction.
        let body = redacted(serde_json::to_value(&created.item).unwrap());
        assert!(!body.to_string().contains(secret));
        assert_eq!(body["keyPreview"], "sk-atb-••••••••abcd");

        // If the full created view ever leaked into a response, the boundary
        // masks `secretKey` and keeps the metadata readable.
        let full = redacted(serde_json::to_value(&created).unwrap());
        assert_eq!(full["secretKey"], "***");
        assert_eq!(full["item"]["keyPreview"], "sk-atb-••••••••abcd");
        assert!(!full.to_string().contains(secret));
    }
}
