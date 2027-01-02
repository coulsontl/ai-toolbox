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
use std::net::IpAddr;

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted, reject_unknown_fields};
use super::routes_plugins_rate_limits::{
    parse_optional_u32, parse_optional_u64, parse_window_mode_field,
};
use super::ServerContext;
use crate::plugins::api_keys::brute_force::{
    normalize_gateway_brute_force_config, GatewayBruteForceConfig,
};
use crate::plugins::api_keys::commands as api_key_commands;
use crate::plugins::api_keys::commands::AddManualIpBanInput;
use crate::plugins::api_keys::ip_filter::{
    is_loopback_ip, normalize_and_validate_allowed_ips, unmap_ip,
};
use crate::plugins::api_keys::store as api_key_store;
use crate::plugins::api_keys::types::{
    normalize_allowed_models, normalize_api_key_rate_limit_config, normalize_expires_at,
    normalize_max_total_cost_usd, ApiKeyAccessScope, ApiKeyRateLimitConfig,
    CreatePluginApiKeyInput, PluginApiKeyView, SetPluginApiKeyNetworkAccessInput,
    UpdatePluginApiKeyInput,
};
use crate::plugins::{store as plugin_store, PluginManagerState};

/// The only writable fields on create and update.
const API_KEY_FIELDS: [&str; 13] = [
    "name",
    "remark",
    "channelScope",
    "allowedChannelIds",
    "allowedIps",
    "toolScope",
    "allowedToolNames",
    "enabled",
    "rateLimit",
    "maxTotalCostUsd",
    "maxTotalRequests",
    "expiresAt",
    "allowedModels",
];
/// The only writable fields inside an API key's `rateLimit` object. Unlike the
/// channel rate limit, an API key is its own bucket, so `scope`, `rps` and
/// `modelRules` are rejected as unknown fields.
const API_KEY_RATE_LIMIT_FIELDS: [&str; 8] = [
    "windowMode",
    "rpm",
    "rph",
    "rpd",
    "tpm",
    "maxConcurrent",
    "queueSize",
    "queueTimeoutMs",
];
const USAGE_RANGES: [&str; 4] = ["today", "last_7_days", "last_30_days", "all"];
/// Writable fields of the gateway brute-force policy.
const IP_BAN_POLICY_FIELDS: [&str; 5] = [
    "enabled",
    "threshold",
    "windowSecs",
    "banMinutes",
    "exemptLoopback",
];
/// Writable fields of a manual IP ban.
const IP_BAN_CREATE_FIELDS: [&str; 3] = ["ip", "durationMinutes", "reason"];

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_api_key_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("api-keys")
}

/// Fixed sub-paths of the collection that must never be read as a key id.
/// Kept separate from the `:id` arms so a wrong method still answers 405
/// instead of probing for a key called `auth`, `network` or `ip-bans`.
fn fixed_collection_sub_path(segments: &[String]) -> Option<&'static str> {
    match segments.get(2).map(String::as_str) {
        Some("auth") => Some("auth"),
        Some("network") => Some("network"),
        Some("ip-bans") => Some("ip-bans"),
        _ => None,
    }
}

#[derive(Debug)]
enum ApiKeyRoute<'a> {
    List,
    Create,
    SetAuth,
    SetNetwork,
    ListIpBans,
    SetIpBanPolicy,
    BanIp,
    RemoveIpBan,
    Get(&'a str),
    Update(&'a str),
    Delete(&'a str),
    SetEnabled(&'a str),
    Rotate(&'a str),
    Usage(&'a str),
    LimitStatus(&'a str),
    ResetRateLimit(&'a str),
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    match resolve_api_key_route(method, segments)? {
        ApiKeyRoute::List => list_api_keys(context),
        ApiKeyRoute::Create => create_api_key(context, body).await,
        ApiKeyRoute::SetAuth => set_auth(context, body).await,
        ApiKeyRoute::SetNetwork => set_network(context, body).await,
        ApiKeyRoute::ListIpBans => list_ip_bans(context),
        ApiKeyRoute::SetIpBanPolicy => set_ip_ban_policy(context, body).await,
        ApiKeyRoute::BanIp => ban_ip(context, body).await,
        ApiKeyRoute::RemoveIpBan => remove_ip_ban(context, body).await,
        ApiKeyRoute::Get(id) => get_api_key(context, id),
        ApiKeyRoute::Update(id) => update_api_key(context, id, body).await,
        ApiKeyRoute::Delete(id) => delete_api_key(context, id).await,
        ApiKeyRoute::SetEnabled(id) => set_enabled(context, id, body).await,
        ApiKeyRoute::Rotate(id) => rotate_api_key(context, id).await,
        ApiKeyRoute::Usage(id) => usage(context, id, query),
        ApiKeyRoute::LimitStatus(id) => limit_status(context, id),
        ApiKeyRoute::ResetRateLimit(id) => reset_rate_limit(context, id, body).await,
    }
}

fn resolve_api_key_route<'a>(
    method: &Method,
    segments: &'a [String],
) -> ApiResult<ApiKeyRoute<'a>> {
    // `auth`, `network` and `ip-bans` are fixed sub-paths of the collection,
    // not key ids.
    if let Some(sub_path) = fixed_collection_sub_path(segments) {
        return match (sub_path, method, segments.len()) {
            ("auth", &Method::PUT, 3) => Ok(ApiKeyRoute::SetAuth),
            ("network", &Method::PUT, 3) => Ok(ApiKeyRoute::SetNetwork),
            ("ip-bans", &Method::GET, 3) => Ok(ApiKeyRoute::ListIpBans),
            ("ip-bans", &Method::POST, 3) => Ok(ApiKeyRoute::BanIp),
            ("ip-bans", &Method::DELETE, 3) => Ok(ApiKeyRoute::RemoveIpBan),
            ("ip-bans", &Method::PUT, 4)
                if segments.get(3).map(String::as_str) == Some("policy") =>
            {
                Ok(ApiKeyRoute::SetIpBanPolicy)
            }
            _ => Err(api_key_route_error(method, segments)),
        };
    }
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["plugins", "api-keys"] if method == Method::GET => Ok(ApiKeyRoute::List),
        ["plugins", "api-keys"] if method == Method::POST => Ok(ApiKeyRoute::Create),
        ["plugins", "api-keys", id] if method == Method::GET => Ok(ApiKeyRoute::Get(id)),
        ["plugins", "api-keys", id] if method == Method::PUT => Ok(ApiKeyRoute::Update(id)),
        ["plugins", "api-keys", id] if method == Method::DELETE => Ok(ApiKeyRoute::Delete(id)),
        ["plugins", "api-keys", id, "enabled"] if method == Method::PUT => {
            Ok(ApiKeyRoute::SetEnabled(id))
        }
        ["plugins", "api-keys", id, "rotate"] if method == Method::POST => {
            Ok(ApiKeyRoute::Rotate(id))
        }
        ["plugins", "api-keys", id, "usage"] if method == Method::GET => {
            Ok(ApiKeyRoute::Usage(id))
        }
        ["plugins", "api-keys", id, "rate-limit"] if method == Method::GET => {
            Ok(ApiKeyRoute::LimitStatus(id))
        }
        ["plugins", "api-keys", id, "rate-limit", "reset"] if method == Method::POST => {
            Ok(ApiKeyRoute::ResetRateLimit(id))
        }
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

/// `GET /v1/plugins/api-keys/ip-bans` (L0): the brute-force policy plus every
/// active ban (automatic and manual).
fn list_ip_bans(context: &ServerContext) -> ApiResult<Value> {
    let policy = api_key_commands::plugins_get_ip_ban_policy(manager_state(context))
        .map_err(ApiError::from)?;
    let items = api_key_commands::plugins_list_ip_bans(manager_state(context))
        .map_err(ApiError::from)?;
    Ok(redacted(json!({ "policy": policy, "items": items })))
}

/// `PUT /v1/plugins/api-keys/ip-bans/policy` (L1): partial patch merged onto
/// the stored policy, validated by the backend normalizer before approval.
async fn set_ip_ban_policy(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_ip_ban_policy_patch(body)?;
    let current = api_key_commands::plugins_get_ip_ban_policy(manager_state(context))
        .map_err(ApiError::from)?;
    let validated = resolve_ip_ban_policy(&current, &patch)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.set_ip_ban_policy",
        ip_ban_policy_summary(&validated),
        None,
        false,
    )
    .await?;
    // Re-read after approval so a concurrent policy change is not rolled back.
    let latest = api_key_commands::plugins_get_ip_ban_policy(manager_state(context))
        .map_err(ApiError::from)?;
    let merged = resolve_ip_ban_policy(&latest, &patch)?;
    let saved = api_key_commands::plugins_save_ip_ban_policy(
        context.app.clone(),
        manager_state(context),
        merged,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

/// `POST /v1/plugins/api-keys/ip-bans` (L1): ban one IP manually.
async fn ban_ip(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_manual_ip_ban_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.ban_ip",
        manual_ip_ban_summary(&request),
        Some(request.normalized_ip.clone()),
        false,
    )
    .await?;
    let entry = api_key_commands::plugins_add_manual_ip_ban(
        context.app.clone(),
        manager_state(context),
        request.input,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(entry)?))
}

/// `DELETE /v1/plugins/api-keys/ip-bans` (L1): `{ "ip": ... }` unbans one IP,
/// `{ "all": true }` clears every active ban. The IP travels in the body so
/// IPv6 addresses need no path escaping.
async fn remove_ip_ban(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    match parse_ip_ban_removal_body(body)? {
        IpBanRemovalRequest::Unban { normalized_ip } => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.api_key.unban_ip",
                format!("Unban IP '{normalized_ip}'"),
                Some(normalized_ip.clone()),
                false,
            )
            .await?;
            let removed = api_key_commands::plugins_unban_ip(
                context.app.clone(),
                manager_state(context),
                normalized_ip.clone(),
            )
            .map_err(ApiError::from)?;
            Ok(redacted(json!({ "removed": removed, "ip": normalized_ip })))
        }
        IpBanRemovalRequest::Clear => {
            approve_write(
                context,
                RiskLevel::L1,
                "plugin.api_key.clear_ip_bans",
                "Clear all gateway IP bans",
                None,
                false,
            )
            .await?;
            let removed = api_key_commands::plugins_clear_ip_bans(
                context.app.clone(),
                manager_state(context),
            )
            .map_err(ApiError::from)?;
            Ok(redacted(json!({ "removed": removed, "all": true })))
        }
    }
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

fn limit_status(context: &ServerContext, raw_id: &str) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?;
    existing_api_key(context, id)?;
    let status = api_key_commands::plugins_get_api_key_limit_status(
        manager_state(context),
        id.to_string(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(status)?))
}

async fn reset_rate_limit(
    context: &ServerContext,
    raw_id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = require_api_key_id(raw_id)?.to_string();
    let current = existing_api_key(context, &id)?;
    parse_reset_rate_limit_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.api_key.reset_rate_limit",
        format!(
            "Reset rate limit counters for plugin API key '{}'",
            current.name
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    api_key_commands::plugins_reset_api_key_rate_limit(
        context.app.clone(),
        manager_state(context),
        id.clone(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "id": id, "reset": true })))
}

// ---- Request parsing --------------------------------------------------------

/// `{ "enabled": true|false }` exactly; unknown keys and non-booleans are a
/// 400 before any approval dialog.
fn parse_enabled_body(body: &Value) -> ApiResult<bool> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["enabled"], "plugin API key")?;
    match object.get("enabled") {
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(ApiError::bad_request("'enabled' must be a boolean")),
    }
}

fn parse_create_input(body: &Value) -> ApiResult<CreatePluginApiKeyInput> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &API_KEY_FIELDS, "plugin API key")?;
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
        rate_limit: parse_api_key_rate_limit_field(object)?,
        max_total_cost_usd: parse_max_total_cost_usd_field(object)?,
        max_total_requests: parse_max_total_requests_field(object)?,
        expires_at: parse_expires_at_field(object, false)?,
        allowed_models: parse_allowed_models_field(object)?,
        enabled: optional_bool_field(object, "enabled")?,
    })
}

fn parse_update_input(body: &Value, id: &str) -> ApiResult<UpdatePluginApiKeyInput> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'name', 'remark', 'channelScope', 'allowedChannelIds', 'toolScope', 'allowedToolNames', 'allowedIps', 'enabled', 'rateLimit', 'maxTotalCostUsd', 'maxTotalRequests', 'expiresAt' or 'allowedModels'",
        ));
    }
    reject_unknown_fields(object, &API_KEY_FIELDS, "plugin API key")?;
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
        rate_limit: parse_api_key_rate_limit_field(object)?,
        max_total_cost_usd: parse_max_total_cost_usd_field(object)?,
        max_total_requests: parse_max_total_requests_field(object)?,
        expires_at: parse_expires_at_field(object, true)?,
        allowed_models: parse_allowed_models_field(object)?,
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
    reject_unknown_fields(object, &["allowRemote", "allowedIps"], "plugin API key")?;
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

// ---- IP ban request parsing -------------------------------------------------

/// Partial gateway brute-force policy patch. Every field is optional; unknown
/// fields and wrong types are rejected before the approval dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct IpBanPolicyPatch {
    enabled: Option<bool>,
    threshold: Option<u32>,
    window_secs: Option<u64>,
    ban_minutes: Option<u64>,
    exempt_loopback: Option<bool>,
}

impl IpBanPolicyPatch {
    fn apply(&self, current: &GatewayBruteForceConfig) -> GatewayBruteForceConfig {
        GatewayBruteForceConfig {
            enabled: self.enabled.unwrap_or(current.enabled),
            threshold: self.threshold.unwrap_or(current.threshold),
            window_secs: self.window_secs.unwrap_or(current.window_secs),
            ban_minutes: self.ban_minutes.unwrap_or(current.ban_minutes),
            exempt_loopback: self.exempt_loopback.unwrap_or(current.exempt_loopback),
        }
    }
}

fn parse_ip_ban_policy_patch(body: &Value) -> ApiResult<IpBanPolicyPatch> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'enabled', 'threshold', 'windowSecs', 'banMinutes' or 'exemptLoopback'",
        ));
    }
    reject_unknown_fields(object, &IP_BAN_POLICY_FIELDS, "IP ban policy")?;
    Ok(IpBanPolicyPatch {
        enabled: strict_optional_bool_field(object, "enabled")?,
        threshold: strict_optional_u32_field(object, "threshold")?,
        window_secs: strict_optional_u64_field(object, "windowSecs")?,
        ban_minutes: strict_optional_u64_field(object, "banMinutes")?,
        exempt_loopback: strict_optional_bool_field(object, "exemptLoopback")?,
    })
}

/// Merge a validated patch onto the current policy and run the backend
/// normalizer so out-of-range values are a 400 before any approval dialog.
fn resolve_ip_ban_policy(
    current: &GatewayBruteForceConfig,
    patch: &IpBanPolicyPatch,
) -> ApiResult<GatewayBruteForceConfig> {
    normalize_gateway_brute_force_config(&patch.apply(current))
        .map_err(ApiError::bad_request)
}

fn ip_ban_policy_summary(config: &GatewayBruteForceConfig) -> String {
    format!(
        "Update gateway IP ban policy (enabled={}, threshold={}, windowSecs={}, banMinutes={}, exemptLoopback={})",
        config.enabled,
        config.threshold,
        config.window_secs,
        config.ban_minutes,
        config.exempt_loopback
    )
}

/// Parsed manual ban request: the command input plus the canonical IP used in
/// the approval summary and response.
#[derive(Debug)]
struct ManualIpBanRequest {
    input: AddManualIpBanInput,
    normalized_ip: String,
}

fn parse_manual_ip_ban_body(body: &Value) -> ApiResult<ManualIpBanRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &IP_BAN_CREATE_FIELDS, "IP ban")?;
    let raw_ip = match object.get("ip") {
        Some(Value::String(value)) => value.trim(),
        Some(_) => return Err(ApiError::bad_request("'ip' must be a string")),
        None => return Err(ApiError::bad_request("'ip' is required")),
    };
    if raw_ip.is_empty() {
        return Err(ApiError::bad_request("'ip' is required"));
    }
    let normalized = parse_ip_address(raw_ip)?;
    if is_loopback_ip(normalized) {
        return Err(ApiError::bad_request(
            "Loopback addresses cannot be manually banned.",
        ));
    }
    let duration_minutes = optional_non_negative_u64_field(object, "durationMinutes")?;
    let reason = match object.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(_) => return Err(ApiError::bad_request("'reason' must be a string")),
    };
    let normalized_ip = normalized.to_string();
    Ok(ManualIpBanRequest {
        input: AddManualIpBanInput {
            ip: normalized_ip.clone(),
            duration_minutes,
            reason,
        },
        normalized_ip,
    })
}

fn manual_ip_ban_summary(request: &ManualIpBanRequest) -> String {
    match request.input.duration_minutes {
        Some(minutes) if minutes > 0 => format!(
            "Manually ban IP '{}' for {minutes} minute(s)",
            request.normalized_ip
        ),
        _ => format!("Manually ban IP '{}' permanently", request.normalized_ip),
    }
}

/// `DELETE /v1/plugins/api-keys/ip-bans` body: exactly one of `ip` or `all`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum IpBanRemovalRequest {
    Unban { normalized_ip: String },
    Clear,
}

fn parse_ip_ban_removal_body(body: &Value) -> ApiResult<IpBanRemovalRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["ip", "all"], "IP ban removal")?;
    match (object.contains_key("ip"), object.contains_key("all")) {
        (true, true) => Err(ApiError::bad_request(
            "Provide either 'ip' or 'all', not both",
        )),
        (false, false) => Err(ApiError::bad_request("Provide 'ip' or 'all'")),
        (true, false) => {
            let raw_ip = match object.get("ip") {
                Some(Value::String(value)) => value.trim(),
                Some(_) => return Err(ApiError::bad_request("'ip' must be a string")),
                None => return Err(ApiError::bad_request("'ip' is required")),
            };
            if raw_ip.is_empty() {
                return Err(ApiError::bad_request("'ip' is required"));
            }
            let normalized_ip = parse_ip_address(raw_ip)?.to_string();
            Ok(IpBanRemovalRequest::Unban { normalized_ip })
        }
        (false, true) => match object.get("all") {
            Some(Value::Bool(true)) => Ok(IpBanRemovalRequest::Clear),
            Some(Value::Bool(false)) => Err(ApiError::bad_request("'all' must be true")),
            _ => Err(ApiError::bad_request("'all' must be a boolean")),
        },
    }
}

/// Parse an IP string and unwrap IPv4-mapped IPv6 addresses, matching the
/// canonical form the plugin runtime stores.
fn parse_ip_address(raw: &str) -> ApiResult<IpAddr> {
    raw.trim()
        .parse::<IpAddr>()
        .map(unmap_ip)
        .map_err(|_| ApiError::bad_request(format!("Invalid IP address: '{}'", raw.trim())))
}

/// Strict boolean field: absent -> None; `null` or any other type -> 400.
fn strict_optional_bool_field(object: &Map<String, Value>, key: &str) -> ApiResult<Option<bool>> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ApiError::bad_request(format!("'{key}' must be a boolean"))),
    }
}

/// Strict non-negative integer field within u32 range; `null`, floats,
/// negative numbers and strings are rejected.
fn strict_optional_u32_field(object: &Map<String, Value>, key: &str) -> ApiResult<Option<u32>> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Number(value)) => match value.as_u64() {
            Some(raw) => u32::try_from(raw).map(Some).map_err(|_| {
                ApiError::bad_request(format!("'{key}' must be between 0 and {}", u32::MAX))
            }),
            None => Err(ApiError::bad_request(format!(
                "'{key}' must be a non-negative integer"
            ))),
        },
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be a non-negative integer"
        ))),
    }
}

/// Strict non-negative integer field (u64); `null`, floats, negative numbers
/// and strings are rejected.
fn strict_optional_u64_field(object: &Map<String, Value>, key: &str) -> ApiResult<Option<u64>> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Number(value)) => value.as_u64().map(Some).ok_or_else(|| {
            ApiError::bad_request(format!("'{key}' must be a non-negative integer"))
        }),
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be a non-negative integer"
        ))),
    }
}

/// Optional non-negative integer where omitted or `null` means "not set".
fn optional_non_negative_u64_field(
    object: &Map<String, Value>,
    key: &str,
) -> ApiResult<Option<u64>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value.as_u64().map(Some).ok_or_else(|| {
            ApiError::bad_request(format!("'{key}' must be a non-negative integer"))
        }),
        Some(_) => Err(ApiError::bad_request(format!(
            "'{key}' must be a non-negative integer"
        ))),
    }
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

/// `rateLimit`: `null`/omitted keeps the stored config on update and means
/// "unconfigured" on create. An object is parsed against the key-scoped
/// whitelist (no `scope`, `rps` or `modelRules`) and normalized before the
/// approval dialog. `{}` and all-zero objects normalize to an empty config so
/// an update clears the stored rate limit (`None` would mean "keep").
fn parse_api_key_rate_limit_field(
    object: &Map<String, Value>,
) -> ApiResult<Option<ApiKeyRateLimitConfig>> {
    match object.get("rateLimit") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(config)) => parse_api_key_rate_limit_object(config).map(Some),
        Some(_) => Err(ApiError::bad_request(
            "'rateLimit' must be a JSON object or null",
        )),
    }
}

fn parse_api_key_rate_limit_object(
    object: &Map<String, Value>,
) -> ApiResult<ApiKeyRateLimitConfig> {
    reject_unknown_fields(object, &API_KEY_RATE_LIMIT_FIELDS, "plugin API key rate limit")?;
    let config = ApiKeyRateLimitConfig {
        window_mode: parse_window_mode_field(object.get("windowMode"), "windowMode")?,
        rpm: parse_optional_u64(object, "rpm")?,
        rph: parse_optional_u64(object, "rph")?,
        rpd: parse_optional_u64(object, "rpd")?,
        tpm: parse_optional_u64(object, "tpm")?,
        max_concurrent: parse_optional_u32(object, "maxConcurrent")?,
        queue_size: parse_optional_u32(object, "queueSize")?,
        queue_timeout_ms: parse_optional_u64(object, "queueTimeoutMs")?,
    };
    let normalized =
        normalize_api_key_rate_limit_config(Some(config)).map_err(ApiError::bad_request)?;
    Ok(normalized.unwrap_or_default())
}

/// `maxTotalCostUsd`: `null`/omitted keeps the stored quota; a non-negative
/// decimal string or JSON number is normalized before approval. Blank, `0`
/// and `"0"` all normalize to `""`, which clears the stored quota on update
/// and stays unconfigured on create.
fn parse_max_total_cost_usd_field(object: &Map<String, Value>) -> ApiResult<Option<String>> {
    let raw = match object.get("maxTotalCostUsd") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => {
            if let Some(integer) = value.as_u64() {
                integer.to_string()
            } else if let Some(integer) = value.as_i64() {
                integer.to_string()
            } else if let Some(float) = value.as_f64() {
                if !float.is_finite() {
                    return Err(ApiError::bad_request(
                        "'maxTotalCostUsd' must be a finite number",
                    ));
                }
                float.to_string()
            } else {
                return Err(ApiError::bad_request(
                    "'maxTotalCostUsd' must be a non-negative number",
                ));
            }
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'maxTotalCostUsd' must be a string, number or null",
            ))
        }
    };
    let normalized =
        normalize_max_total_cost_usd(Some(raw.as_str())).map_err(ApiError::bad_request)?;
    Ok(Some(normalized.unwrap_or_default()))
}

/// `maxTotalRequests`: `null`/omitted keeps the stored quota; only a
/// non-negative JSON integer is accepted. `0` is passed through so an update
/// clears the stored quota in the store.
fn parse_max_total_requests_field(object: &Map<String, Value>) -> ApiResult<Option<u64>> {
    match object.get("maxTotalRequests") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value.as_u64().map(Some).ok_or_else(|| {
            ApiError::bad_request("'maxTotalRequests' must be a non-negative integer")
        }),
        Some(_) => Err(ApiError::bad_request(
            "'maxTotalRequests' must be a non-negative integer",
        )),
    }
}

/// `expiresAt`: a string or `null`. On create, omitted/null/blank means no
/// expiration. On update, omitted keeps the stored value while `null` or a
/// blank string clears it (`Some("")`); a non-blank string must be valid
/// RFC3339 and is normalized to UTC before approval.
fn parse_expires_at_field(
    object: &Map<String, Value>,
    clear_on_null: bool,
) -> ApiResult<Option<String>> {
    match object.get("expiresAt") {
        None => Ok(None),
        Some(Value::Null) => Ok(clear_on_null.then(|| String::new())),
        Some(Value::String(raw)) => {
            let normalized = normalize_expires_at(Some(raw)).map_err(ApiError::bad_request)?;
            Ok(match normalized {
                Some(value) => Some(value),
                None if clear_on_null => Some(String::new()),
                None => None,
            })
        }
        Some(_) => Err(ApiError::bad_request(
            "'expiresAt' must be an RFC3339 timestamp string or null",
        )),
    }
}

/// `allowedModels`: a string array; `null`/omitted keeps the stored list on
/// update. Entries are trimmed, lowercased and de-duplicated before approval.
/// An empty array clears the allowlist.
fn parse_allowed_models_field(object: &Map<String, Value>) -> ApiResult<Option<Vec<String>>> {
    parse_optional_string_list(object, "allowedModels")
        .map(|models| models.map(|list| normalize_allowed_models(&list)))
}

/// `POST .../rate-limit/reset` accepts only an empty body, `null` or `{}`.
fn parse_reset_rate_limit_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(object) => {
            reject_unknown_fields(object, &[], "plugin API key rate limit reset")
        }
        _ => Err(ApiError::bad_request(
            "Request body must be empty, null or a JSON object",
        )),
    }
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
            | ["plugins", "api-keys", "ip-bans"]
            | ["plugins", "api-keys", "ip-bans", "policy"]
            | ["plugins", "api-keys", _]
            | ["plugins", "api-keys", _, "enabled"]
            | ["plugins", "api-keys", _, "rotate"]
            | ["plugins", "api-keys", _, "usage"]
            | ["plugins", "api-keys", _, "rate-limit"]
            | ["plugins", "api-keys", _, "rate-limit", "reset"]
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
    use crate::plugins::channel_rate_limit::RateLimitWindowMode;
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
            rate_limit: None,
            max_total_cost_usd: None,
            max_total_requests: None,
            expires_at: None,
            allowed_models: Vec::new(),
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
            vec!["plugins", "api-keys", "key-1", "rate-limit"],
            vec!["plugins", "api-keys", "key-1", "rate-limit", "reset"],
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
            vec!["plugins", "api-keys", "key-1", "rate-limit"],
            vec!["plugins", "api-keys", "key-1", "rate-limit", "reset"],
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
            api_key_route_error(
                &method,
                &segments(&["plugins", "api-keys", "key-1", "rate-limit", "extra"])
            )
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
        assert!(input.rate_limit.is_none());
        assert!(input.max_total_cost_usd.is_none());
        assert!(input.max_total_requests.is_none());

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
                "enabled": null,
                "rateLimit": null,
                "maxTotalCostUsd": null,
                "maxTotalRequests": null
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
        assert!(input.rate_limit.is_none());
        assert!(input.max_total_cost_usd.is_none());
        assert!(input.max_total_requests.is_none());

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
            by_tool: Vec::new(),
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

    #[test]
    fn route_resolution_handles_rate_limit_sub_paths_and_rejects_bad_shapes() {
        assert!(matches!(
            resolve_api_key_route(
                &Method::GET,
                &segments(&["plugins", "api-keys", "key-1", "rate-limit"])
            )
            .unwrap(),
            ApiKeyRoute::LimitStatus("key-1")
        ));
        assert!(matches!(
            resolve_api_key_route(
                &Method::POST,
                &segments(&["plugins", "api-keys", "key-1", "rate-limit", "reset"])
            )
            .unwrap(),
            ApiKeyRoute::ResetRateLimit("key-1")
        ));

        // Existing routes still resolve through the same table.
        for (method, parts, expected) in [
            (Method::GET, vec!["plugins", "api-keys"], "list"),
            (Method::POST, vec!["plugins", "api-keys"], "create"),
            (Method::PUT, vec!["plugins", "api-keys", "auth"], "set_auth"),
            (Method::PUT, vec!["plugins", "api-keys", "network"], "set_network"),
            (Method::GET, vec!["plugins", "api-keys", "key-1"], "get"),
            (Method::PUT, vec!["plugins", "api-keys", "key-1"], "update"),
            (Method::DELETE, vec!["plugins", "api-keys", "key-1"], "delete"),
            (
                Method::PUT,
                vec!["plugins", "api-keys", "key-1", "enabled"],
                "set_enabled",
            ),
            (
                Method::POST,
                vec!["plugins", "api-keys", "key-1", "rotate"],
                "rotate",
            ),
            (
                Method::GET,
                vec!["plugins", "api-keys", "key-1", "usage"],
                "usage",
            ),
        ] {
            let parts = segments(&parts);
            let route = resolve_api_key_route(&method, &parts).unwrap();
            let actual = match route {
                ApiKeyRoute::List => "list".to_string(),
                ApiKeyRoute::Create => "create".to_string(),
                ApiKeyRoute::SetAuth => "set_auth".to_string(),
                ApiKeyRoute::SetNetwork => "set_network".to_string(),
                ApiKeyRoute::Get(id) => format!("get:{id}"),
                ApiKeyRoute::Update(id) => format!("update:{id}"),
                ApiKeyRoute::Delete(id) => format!("delete:{id}"),
                ApiKeyRoute::SetEnabled(id) => format!("set_enabled:{id}"),
                ApiKeyRoute::Rotate(id) => format!("rotate:{id}"),
                ApiKeyRoute::Usage(id) => format!("usage:{id}"),
                ApiKeyRoute::LimitStatus(id) => format!("limit_status:{id}"),
                ApiKeyRoute::ResetRateLimit(id) => format!("reset_rate_limit:{id}"),
                ApiKeyRoute::ListIpBans => "list_ip_bans".to_string(),
                ApiKeyRoute::SetIpBanPolicy => "set_ip_ban_policy".to_string(),
                ApiKeyRoute::BanIp => "ban_ip".to_string(),
                ApiKeyRoute::RemoveIpBan => "remove_ip_ban".to_string(),
            };
            assert!(
                actual.starts_with(expected),
                "{method} {parts:?}: expected {expected}, got {actual}"
            );
        }

        for (method, parts) in [
            (
                Method::POST,
                vec!["plugins", "api-keys", "key-1", "rate-limit"],
            ),
            (
                Method::DELETE,
                vec!["plugins", "api-keys", "key-1", "rate-limit"],
            ),
            (
                Method::GET,
                vec!["plugins", "api-keys", "key-1", "rate-limit", "reset"],
            ),
            (
                Method::PUT,
                vec!["plugins", "api-keys", "key-1", "rate-limit", "reset"],
            ),
            (Method::PATCH, vec!["plugins", "api-keys", "auth"]),
            (Method::PATCH, vec!["plugins", "api-keys", "network"]),
        ] {
            let error = resolve_api_key_route(&method, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 405, "{method} {parts:?}");
            assert_eq!(error.code, "method_not_allowed");
        }

        for parts in [
            vec!["plugins", "api-keys", "key-1", "rate-limit", "extra"],
            vec!["plugins", "api-keys", "key-1", "rate-limit", "reset", "extra"],
            vec!["plugins", "api-keys", "key-1", "rate-limitx"],
        ] {
            let error = resolve_api_key_route(&Method::GET, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 404, "{parts:?}");
            assert_eq!(error.code, "not_found");
        }
    }

    #[test]
    fn rate_limit_field_is_strictly_validated_before_approval() {
        let config = parse_create_input(&json!({
            "name": "Limited",
            "rateLimit": {
                "windowMode": " sliding ",
                "rpm": 60,
                "rph": 1000,
                "rpd": 10000,
                "tpm": 200000,
                "maxConcurrent": 4,
                "queueSize": 8,
                "queueTimeoutMs": 30000,
            },
        }))
        .unwrap()
        .rate_limit
        .expect("rate limit");
        assert_eq!(config.window_mode, RateLimitWindowMode::Sliding);
        assert_eq!(config.rpm, Some(60));
        assert_eq!(config.rph, Some(1000));
        assert_eq!(config.rpd, Some(10000));
        assert_eq!(config.tpm, Some(200000));
        assert_eq!(config.max_concurrent, Some(4));
        assert_eq!(config.queue_size, Some(8));
        assert_eq!(config.queue_timeout_ms, Some(30000));

        // Omitted windowMode defaults to fixed; zero dimensions normalize away.
        let config = parse_create_input(&json!({
            "name": "Limited",
            "rateLimit": {"rpm": 10, "maxConcurrent": 2, "queueSize": 0},
        }))
        .unwrap()
        .rate_limit
        .expect("rate limit");
        assert_eq!(config.window_mode, RateLimitWindowMode::Fixed);
        assert_eq!(config.rpm, Some(10));
        assert_eq!(config.max_concurrent, Some(2));
        assert_eq!(config.queue_size, None);

        // `{}` and all-zero objects normalize to the empty config so an update
        // clears the stored rate limit (`None` would mean "keep").
        for body in [
            json!({"name": "x", "rateLimit": {}}),
            json!({"name": "x", "rateLimit": {"rpm": 0, "maxConcurrent": 0}}),
            json!({"name": "x", "rateLimit": {"rpm": null, "windowMode": "fixed"}}),
        ] {
            let input = parse_create_input(&body).unwrap();
            assert_eq!(
                input.rate_limit,
                Some(ApiKeyRateLimitConfig::default()),
                "{body}"
            );
            let update = parse_update_input(&body, "key-1").unwrap();
            assert_eq!(
                update.rate_limit,
                Some(ApiKeyRateLimitConfig::default()),
                "{body}"
            );
        }

        // `null` and omission keep the stored value on update.
        for body in [
            json!({"name": "x", "rateLimit": null}),
            json!({"name": "x"}),
        ] {
            assert_eq!(parse_create_input(&body).unwrap().rate_limit, None, "{body}");
            assert_eq!(
                parse_update_input(&body, "key-1").unwrap().rate_limit,
                None,
                "{body}"
            );
        }

        for body in [
            json!({"name": "x", "rateLimit": []}),
            json!({"name": "x", "rateLimit": "rpm=10"}),
            json!({"name": "x", "rateLimit": 10}),
            json!({"name": "x", "rateLimit": true}),
            json!({"name": "x", "rateLimit": {"rps": 5}}),
            json!({"name": "x", "rateLimit": {"scope": "channel", "rpm": 5}}),
            json!({"name": "x", "rateLimit": {"modelRules": [], "rpm": 5}}),
            json!({"name": "x", "rateLimit": {"unknown": 1}}),
            json!({"name": "x", "rateLimit": {"windowMode": "rolling"}}),
            json!({"name": "x", "rateLimit": {"windowMode": null}}),
            json!({"name": "x", "rateLimit": {"windowMode": 1}}),
            json!({"name": "x", "rateLimit": {"rpm": -1}}),
            json!({"name": "x", "rateLimit": {"rpm": 1.5}}),
            json!({"name": "x", "rateLimit": {"rpm": "10"}}),
            json!({"name": "x", "rateLimit": {"rpm": true}}),
            json!({"name": "x", "rateLimit": {"rph": -5}}),
            json!({"name": "x", "rateLimit": {"rpd": 2.0}}),
            json!({"name": "x", "rateLimit": {"tpm": "100"}}),
            json!({"name": "x", "rateLimit": {"maxConcurrent": -1}}),
            json!({"name": "x", "rateLimit": {"maxConcurrent": 1.5}}),
            json!({"name": "x", "rateLimit": {"maxConcurrent": 4294967296_u64}}),
            json!({"name": "x", "rateLimit": {"queueSize": -1}}),
            json!({"name": "x", "rateLimit": {"queueTimeoutMs": 1.5}}),
            json!({"name": "x", "rateLimit": {"queueSize": 5}}),
            json!({"name": "x", "rateLimit": {"queueTimeoutMs": 5000}}),
            json!({"name": "x", "rateLimit": {"maxConcurrent": 0, "queueSize": 5}}),
            json!({"name": "x", "rateLimit": {"rpm": 10, "rps": 5}}),
        ] {
            let error = parse_create_input(&body).unwrap_err();
            assert_eq!(error.status, 400, "create {body}");
            let error = parse_update_input(&body, "key-1").unwrap_err();
            assert_eq!(error.status, 400, "update {body}");
        }
    }

    #[test]
    fn quota_fields_accept_strings_numbers_and_clearing_values() {
        let create = |body: Value| parse_create_input(&body).unwrap();
        let update = |body: Value| parse_update_input(&body, "key-1").unwrap();

        for (raw, expected) in [
            (json!("10.00"), Some("10")),
            (json!(" 2.50 "), Some("2.5")),
            (json!("0.0500"), Some("0.05")),
            (json!(10), Some("10")),
            (json!(2.5), Some("2.5")),
            (json!(0), Some("")),
            (json!(0.0), Some("")),
            (json!("0"), Some("")),
            (json!(""), Some("")),
            (json!("   "), Some("")),
        ] {
            let input = create(json!({"name": "x", "maxTotalCostUsd": raw}));
            assert_eq!(
                input.max_total_cost_usd.as_deref(),
                expected,
                "create {raw}"
            );
            let input = update(json!({"maxTotalCostUsd": raw}));
            assert_eq!(
                input.max_total_cost_usd.as_deref(),
                expected,
                "update {raw}"
            );
        }
        for body in [
            json!({"name": "x", "maxTotalCostUsd": null}),
            json!({"name": "x"}),
        ] {
            assert_eq!(create(body.clone()).max_total_cost_usd, None, "{body}");
            assert_eq!(update(body.clone()).max_total_cost_usd, None, "{body}");
        }
        for raw in [
            json!("abc"),
            json!("NaN"),
            json!("Infinity"),
            json!("1e5"),
            json!("-1"),
            json!("-0.01"),
            json!(-1),
            json!(-0.5),
            json!(true),
            json!([]),
            json!({}),
        ] {
            let create_body = json!({"name": "x", "maxTotalCostUsd": raw});
            assert_eq!(
                parse_create_input(&create_body).unwrap_err().status,
                400,
                "create {create_body}"
            );
            let update_body = json!({"maxTotalCostUsd": raw});
            assert_eq!(
                parse_update_input(&update_body, "key-1")
                    .unwrap_err()
                    .status,
                400,
                "update {update_body}"
            );
        }

        for (raw, expected) in [
            (json!(100), Some(100)),
            (json!(1), Some(1)),
            (json!(0), Some(0)),
        ] {
            assert_eq!(
                create(json!({"name": "x", "maxTotalRequests": raw})).max_total_requests,
                expected,
                "create {raw}"
            );
            assert_eq!(
                update(json!({"maxTotalRequests": raw})).max_total_requests,
                expected,
                "update {raw}"
            );
        }
        for body in [
            json!({"name": "x", "maxTotalRequests": null}),
            json!({"name": "x"}),
        ] {
            assert_eq!(create(body.clone()).max_total_requests, None, "{body}");
            assert_eq!(update(body.clone()).max_total_requests, None, "{body}");
        }
        for raw in [
            json!(-1),
            json!(1.5),
            json!("10"),
            json!(true),
            json!([]),
            json!({}),
        ] {
            let create_body = json!({"name": "x", "maxTotalRequests": raw});
            assert_eq!(
                parse_create_input(&create_body).unwrap_err().status,
                400,
                "create {create_body}"
            );
            let update_body = json!({"maxTotalRequests": raw});
            assert_eq!(
                parse_update_input(&update_body, "key-1")
                    .unwrap_err()
                    .status,
                400,
                "update {update_body}"
            );
        }

        // All limit fields can be updated together; the empty-object error
        // names the new fields.
        let input = update(json!({
            "name": "Renamed",
            "rateLimit": {"rpm": 5},
            "maxTotalCostUsd": "3.00",
            "maxTotalRequests": 20,
        }));
        assert_eq!(input.name.as_deref(), Some("Renamed"));
        assert_eq!(
            input.rate_limit.as_ref().and_then(|config| config.rpm),
            Some(5)
        );
        assert_eq!(input.max_total_cost_usd.as_deref(), Some("3"));
        assert_eq!(input.max_total_requests, Some(20));

        let error = parse_update_input(&json!({}), "key-1").unwrap_err();
        assert_eq!(error.status, 400);
        for field in ["rateLimit", "maxTotalCostUsd", "maxTotalRequests"] {
            assert!(error.message.contains(field), "{field}: {}", error.message);
        }
    }

    #[test]
    fn reset_rate_limit_body_accepts_empty_null_and_empty_object_only() {
        assert!(parse_reset_rate_limit_body(&Value::Null).is_ok());
        assert!(parse_reset_rate_limit_body(&json!({})).is_ok());
        for body in [
            json!([]),
            json!("reset"),
            json!(1),
            json!(true),
            json!({"unknown": true}),
            json!({"subjectKey": "acct:demo"}),
        ] {
            let error = parse_reset_rate_limit_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn expires_at_and_allowed_models_parse_and_validate() {
        let input = parse_create_input(&json!({
            "name": "Trial",
            "expiresAt": " 2026-12-31T08:00:00+08:00 ",
            "allowedModels": [" GPT-4o ", "gpt-4o", "Claude-*"],
        }))
        .unwrap();
        assert_eq!(input.expires_at.as_deref(), Some("2026-12-31T00:00:00Z"));
        assert_eq!(
            input.allowed_models,
            Some(vec!["gpt-4o".to_string(), "claude-*".to_string()])
        );

        // Create: omitted/null/blank all mean no expiration and no allowlist.
        for body in [
            json!({ "name": "x" }),
            json!({ "name": "x", "expiresAt": null }),
            json!({ "name": "x", "expiresAt": "  ", "allowedModels": null }),
            json!({ "name": "x", "allowedModels": [] }),
        ] {
            let input = parse_create_input(&body).unwrap();
            assert_eq!(input.expires_at, None, "{body}");
        }

        // Update: omitted keeps; null or blank clears (`Some("")`).
        let kept = parse_update_input(&json!({ "remark": "note" }), "key-1").unwrap();
        assert_eq!(kept.expires_at, None);
        assert_eq!(kept.allowed_models, None);
        let cleared = parse_update_input(
            &json!({ "expiresAt": null, "allowedModels": [] }),
            "key-1",
        )
        .unwrap();
        assert_eq!(cleared.expires_at, Some(String::new()));
        assert_eq!(cleared.allowed_models, Some(Vec::new()));
        let cleared_blank =
            parse_update_input(&json!({ "expiresAt": "   " }), "key-1").unwrap();
        assert_eq!(cleared_blank.expires_at, Some(String::new()));
        let updated = parse_update_input(
            &json!({
                "expiresAt": "2027-01-01T00:00:00Z",
                "allowedModels": ["gpt-4o*"],
            }),
            "key-1",
        )
        .unwrap();
        assert_eq!(updated.expires_at.as_deref(), Some("2027-01-01T00:00:00Z"));
        assert_eq!(updated.allowed_models, Some(vec!["gpt-4o*".to_string()]));

        for raw in [
            json!("tomorrow"),
            json!("2026-13-40T00:00:00Z"),
            json!(1700000000),
            json!(true),
            json!([]),
        ] {
            let create_body = json!({ "name": "x", "expiresAt": raw });
            assert_eq!(
                parse_create_input(&create_body).unwrap_err().status,
                400,
                "create {create_body}"
            );
            let update_body = json!({ "expiresAt": raw });
            assert_eq!(
                parse_update_input(&update_body, "key-1")
                    .unwrap_err()
                    .status,
                400,
                "update {update_body}"
            );
        }
        for raw in [json!("gpt-4o"), json!([42]), json!([""])] {
            let create_body = json!({ "name": "x", "allowedModels": raw });
            assert_eq!(
                parse_create_input(&create_body).unwrap_err().status,
                400,
                "create {create_body}"
            );
            let update_body = json!({ "allowedModels": raw });
            assert_eq!(
                parse_update_input(&update_body, "key-1")
                    .unwrap_err()
                    .status,
                400,
                "update {update_body}"
            );
        }
    }

    // ---- IP bans (`/v1/plugins/api-keys/ip-bans*`) -------------------------

    #[test]
    fn ip_bans_is_a_fixed_sub_path_not_a_key_id() {
        assert_eq!(
            fixed_collection_sub_path(&segments(&["plugins", "api-keys", "ip-bans"])),
            Some("ip-bans")
        );
        assert_eq!(
            fixed_collection_sub_path(&segments(&["plugins", "api-keys", "ip-bans", "policy"])),
            Some("ip-bans")
        );
        assert!(is_api_key_route(&segments(&[
            "plugins",
            "api-keys",
            "ip-bans"
        ])));
        assert!(is_api_key_route(&segments(&[
            "plugins",
            "api-keys",
            "ip-bans",
            "policy"
        ])));

        assert!(matches!(
            resolve_api_key_route(&Method::GET, &segments(&["plugins", "api-keys", "ip-bans"]))
                .unwrap(),
            ApiKeyRoute::ListIpBans
        ));
        assert!(matches!(
            resolve_api_key_route(&Method::POST, &segments(&["plugins", "api-keys", "ip-bans"]))
                .unwrap(),
            ApiKeyRoute::BanIp
        ));
        assert!(matches!(
            resolve_api_key_route(
                &Method::DELETE,
                &segments(&["plugins", "api-keys", "ip-bans"])
            )
            .unwrap(),
            ApiKeyRoute::RemoveIpBan
        ));
        assert!(matches!(
            resolve_api_key_route(
                &Method::PUT,
                &segments(&["plugins", "api-keys", "ip-bans", "policy"])
            )
            .unwrap(),
            ApiKeyRoute::SetIpBanPolicy
        ));

        // The reserved literal never resolves as a key id.
        let key_segments = segments(&["plugins", "api-keys", "key-1"]);
        let route = resolve_api_key_route(&Method::GET, &key_segments);
        assert!(matches!(route.unwrap(), ApiKeyRoute::Get("key-1")));

        // Known ip-bans paths answer 405 on wrong methods; unknown shapes 404.
        for (method, parts) in [
            (Method::PATCH, vec!["plugins", "api-keys", "ip-bans"]),
            (Method::PUT, vec!["plugins", "api-keys", "ip-bans"]),
            (Method::GET, vec!["plugins", "api-keys", "ip-bans", "policy"]),
            (Method::POST, vec!["plugins", "api-keys", "ip-bans", "policy"]),
            (Method::DELETE, vec!["plugins", "api-keys", "ip-bans", "policy"]),
        ] {
            let error = resolve_api_key_route(&method, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 405, "{method} {parts:?}");
            assert_eq!(error.code, "method_not_allowed");
        }
        for (method, parts) in [
            (Method::GET, vec!["plugins", "api-keys", "ip-bans", "extra"]),
            (
                Method::GET,
                vec!["plugins", "api-keys", "ip-bans", "policy", "extra"],
            ),
        ] {
            let error = resolve_api_key_route(&method, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 404, "{method} {parts:?}");
            assert_eq!(error.code, "not_found");
        }
    }

    #[test]
    fn ip_ban_policy_body_is_strict_and_merges_with_the_current_policy() {
        let current = GatewayBruteForceConfig::default();

        let patch = parse_ip_ban_policy_patch(&json!({
            "enabled": false,
            "threshold": 5,
            "windowSecs": 120,
            "banMinutes": 30,
            "exemptLoopback": false,
        }))
        .unwrap();
        let merged = resolve_ip_ban_policy(&current, &patch).unwrap();
        assert_eq!(
            merged,
            GatewayBruteForceConfig {
                enabled: false,
                threshold: 5,
                window_secs: 120,
                ban_minutes: 30,
                exempt_loopback: false,
            }
        );

        // A partial patch keeps omitted fields from the current policy.
        let patch = parse_ip_ban_policy_patch(&json!({ "threshold": 8 })).unwrap();
        let merged = resolve_ip_ban_policy(&current, &patch).unwrap();
        assert_eq!(merged.threshold, 8);
        assert_eq!(merged.window_secs, current.window_secs);
        assert_eq!(merged.ban_minutes, current.ban_minutes);
        assert!(merged.enabled);
        assert!(merged.exempt_loopback);

        // Out-of-range values are rejected by the backend normalizer before approval.
        for body in [
            json!({ "threshold": 0 }),
            json!({ "threshold": 10_001 }),
            json!({ "windowSecs": 9 }),
            json!({ "windowSecs": 86_401 }),
            json!({ "banMinutes": 0 }),
            json!({ "banMinutes": 43_201 }),
        ] {
            let patch = parse_ip_ban_policy_patch(&body).unwrap();
            let error = resolve_ip_ban_policy(&current, &patch).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        // Wrong shapes, types and unknown keys are 400 during parsing.
        for body in [
            json!({}),
            json!([]),
            json!(null),
            json!({ "unknown": true }),
            json!({ "enabled": "true" }),
            json!({ "enabled": null }),
            json!({ "exemptLoopback": 1 }),
            json!({ "threshold": "5" }),
            json!({ "threshold": null }),
            json!({ "threshold": -1 }),
            json!({ "threshold": 1.5 }),
            json!({ "threshold": 4_294_967_296_u64 }),
            json!({ "windowSecs": -1 }),
            json!({ "windowSecs": 1.0 }),
            json!({ "banMinutes": "60" }),
            json!({ "threshold": 5, "extra": true }),
        ] {
            let error = parse_ip_ban_policy_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn manual_ip_ban_body_validates_ip_duration_and_loopback() {
        let request = parse_manual_ip_ban_body(&json!({
            "ip": " 203.0.113.5 ",
            "durationMinutes": 30,
            "reason": "  scanner  ",
        }))
        .unwrap();
        assert_eq!(request.normalized_ip, "203.0.113.5");
        assert_eq!(request.input.ip, "203.0.113.5");
        assert_eq!(request.input.duration_minutes, Some(30));
        assert_eq!(request.input.reason.as_deref(), Some("scanner"));
        assert_eq!(
            manual_ip_ban_summary(&request),
            "Manually ban IP '203.0.113.5' for 30 minute(s)"
        );

        // IPv4-mapped IPv6 is canonicalized; null/0 duration means permanent.
        for (body, expected_ip, expected_duration, expected_summary) in [
            (
                json!({ "ip": "::ffff:203.0.113.9" }),
                "203.0.113.9",
                None,
                "Manually ban IP '203.0.113.9' permanently",
            ),
            (
                json!({ "ip": "2001:db8::1", "durationMinutes": null }),
                "2001:db8::1",
                None,
                "Manually ban IP '2001:db8::1' permanently",
            ),
            (
                json!({ "ip": "198.51.100.7", "durationMinutes": 0 }),
                "198.51.100.7",
                Some(0),
                "Manually ban IP '198.51.100.7' permanently",
            ),
        ] {
            let request = parse_manual_ip_ban_body(&body).unwrap();
            assert_eq!(request.normalized_ip, expected_ip, "{body}");
            assert_eq!(
                request.input.duration_minutes, expected_duration,
                "{body}"
            );
            assert_eq!(manual_ip_ban_summary(&request), expected_summary, "{body}");
        }

        // Empty or whitespace reasons are normalized away.
        let request =
            parse_manual_ip_ban_body(&json!({ "ip": "203.0.113.5", "reason": "   " })).unwrap();
        assert!(request.input.reason.is_none());

        for body in [
            json!({}),
            json!([]),
            json!({ "ip": "" }),
            json!({ "ip": "   " }),
            json!({ "ip": 42 }),
            json!({ "ip": "not-an-ip" }),
            json!({ "ip": "127.0.0.1" }),
            json!({ "ip": "::1" }),
            json!({ "ip": "::ffff:127.0.0.1" }),
            json!({ "ip": "203.0.113.5", "durationMinutes": -1 }),
            json!({ "ip": "203.0.113.5", "durationMinutes": 1.5 }),
            json!({ "ip": "203.0.113.5", "durationMinutes": "30" }),
            json!({ "ip": "203.0.113.5", "durationMinutes": true }),
            json!({ "ip": "203.0.113.5", "reason": 42 }),
            json!({ "ip": "203.0.113.5", "unknown": true }),
        ] {
            let error = parse_manual_ip_ban_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn ip_ban_removal_body_accepts_exactly_one_of_ip_or_all() {
        assert_eq!(
            parse_ip_ban_removal_body(&json!({ "ip": " 203.0.113.5 " })).unwrap(),
            IpBanRemovalRequest::Unban {
                normalized_ip: "203.0.113.5".to_string()
            }
        );
        assert_eq!(
            parse_ip_ban_removal_body(&json!({ "ip": "::ffff:203.0.113.9" })).unwrap(),
            IpBanRemovalRequest::Unban {
                normalized_ip: "203.0.113.9".to_string()
            }
        );
        assert_eq!(
            parse_ip_ban_removal_body(&json!({ "all": true })).unwrap(),
            IpBanRemovalRequest::Clear
        );

        for body in [
            json!({}),
            json!([]),
            json!(null),
            json!({ "ip": "203.0.113.5", "all": true }),
            json!({ "ip": "203.0.113.5", "all": false }),
            json!({ "all": false }),
            json!({ "all": "true" }),
            json!({ "all": 1 }),
            json!({ "ip": "" }),
            json!({ "ip": "   " }),
            json!({ "ip": 42 }),
            json!({ "ip": "not-an-ip" }),
            json!({ "ip": "203.0.113.5", "unknown": true }),
        ] {
            let error = parse_ip_ban_removal_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[cfg(feature = "desktop")]
    #[tokio::test]
    async fn ip_ban_management_roundtrips_through_plugin_api_key_commands() {
        use crate::db::SqliteDbState;
        use crate::plugins::api_keys::brute_force::IP_BAN_SCOPE_GATEWAY;
        use crate::plugins::{PluginManager, PluginManagerState};

        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("app-data"));
        let app = tauri::test::mock_app();
        app.manage(manager.clone());

        assert_eq!(
            api_key_commands::plugins_get_ip_ban_policy(app.state::<PluginManagerState>())
                .unwrap(),
            GatewayBruteForceConfig::default()
        );
        assert!(api_key_commands::plugins_list_ip_bans(app.state::<PluginManagerState>())
            .unwrap()
            .is_empty());

        // Policy: parse patch -> merge/validate -> persist -> GET reads it back.
        let patch =
            parse_ip_ban_policy_patch(&json!({ "threshold": 5, "windowSecs": 120 })).unwrap();
        let current =
            api_key_commands::plugins_get_ip_ban_policy(app.state::<PluginManagerState>())
                .unwrap();
        let merged = resolve_ip_ban_policy(&current, &patch).unwrap();
        let saved = manager.api_keys().save_ip_ban_policy(&db, merged).unwrap();
        assert_eq!(saved.threshold, 5);
        assert_eq!(saved.window_secs, 120);
        assert_eq!(saved.ban_minutes, GatewayBruteForceConfig::default().ban_minutes);
        let listed_policy =
            api_key_commands::plugins_get_ip_ban_policy(app.state::<PluginManagerState>())
                .unwrap();
        assert_eq!(listed_policy, saved);

        // Manual ban: parse -> runtime add -> persist -> list command returns it.
        let request = parse_manual_ip_ban_body(&json!({
            "ip": "::ffff:203.0.113.9",
            "durationMinutes": 30,
            "reason": " scanner ",
        }))
        .unwrap();
        let entry = manager.api_keys().add_manual_ip_ban(
            request.normalized_ip.parse().unwrap(),
            request.input.duration_minutes,
            request.input.reason.clone(),
            IP_BAN_SCOPE_GATEWAY,
        );
        assert_eq!(entry.ip, "203.0.113.9");
        assert_eq!(entry.source, "manual");
        assert_eq!(entry.reason.as_deref(), Some("scanner"));
        assert!(!entry.permanent);
        manager.api_keys().persist_ip_bans(&db).unwrap();
        let entries =
            api_key_commands::plugins_list_ip_bans(app.state::<PluginManagerState>()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].ip, "203.0.113.9");

        // Unban removes the ban and clears its failure window.
        assert!(manager
            .api_keys()
            .unban_ip(&request.normalized_ip)
            .unwrap());
        manager.api_keys().persist_ip_bans(&db).unwrap();
        assert!(api_key_commands::plugins_list_ip_bans(app.state::<PluginManagerState>())
            .unwrap()
            .is_empty());

        // Clear reports the number of active bans removed.
        manager.api_keys().add_manual_ip_ban(
            "198.51.100.7".parse().unwrap(),
            Some(0),
            None,
            IP_BAN_SCOPE_GATEWAY,
        );
        manager.api_keys().persist_ip_bans(&db).unwrap();
        assert_eq!(manager.api_keys().clear_ip_bans(), 1);
        manager.api_keys().persist_ip_bans(&db).unwrap();
        assert!(api_key_commands::plugins_list_ip_bans(app.state::<PluginManagerState>())
            .unwrap()
            .is_empty());

        // Response boundary keeps policy and ban metadata readable.
        let list = redacted(json!({
            "policy": saved,
            "items": [entry],
        }));
        assert_eq!(list["policy"]["threshold"], 5);
        assert_eq!(list["policy"]["windowSecs"], 120);
        assert_eq!(list["items"][0]["ip"], "203.0.113.9");
        assert_eq!(list["items"][0]["source"], "manual");
        assert_eq!(list["items"][0]["scope"], "gateway");
        assert!(!list.to_string().contains("***"));
    }
}
