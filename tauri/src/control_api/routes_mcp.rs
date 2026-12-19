//! `/v1/mcp/*` routes for managing MCP servers and syncing them to tools.
//!
//! Every write route reuses the existing `coding::mcp::commands` entry points,
//! so validation, sync bookkeeping, tool-config writes and `mcp-changed` events
//! stay identical to the desktop MCP page. Requests are validated strictly
//! before `approve_write` so a malformed call never opens a desktop dialog;
//! `PATCH` merges masked values onto the latest raw row only after approval.

use std::collections::HashSet;

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::{decide, ApprovalDecision, RiskLevel};
use super::error::{ApiError, ApiResult};
use super::redact::{
    contains_redacted, is_secret_header_name, merge_patch_preserving_secrets, redact_value,
    REDACTED,
};
use super::routes::approve_write;
use super::settings::ControlApiSettings;
use super::ServerContext;
use crate::coding::mcp::commands as mcp_commands;
use crate::coding::mcp::mcp_store;
use crate::coding::mcp::types::{
    CreateMcpServerInput, McpServer, McpSyncResultDto, UpdateMcpServerInput,
};
use crate::coding::tools::{custom_store, get_mcp_runtime_tools, CustomTool};
use crate::db::SqliteDbState;

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: Value,
) -> ApiResult<Value> {
    match resolve_mcp_route(method, segments)? {
        McpRoute::ListServers => list_servers(context).await,
        McpRoute::GetServer { id } => get_server(context, id).await,
        McpRoute::CreateServer => create_server(context, &body).await,
        McpRoute::UpdateServer { id } => update_server(context, id, &body).await,
        McpRoute::DeleteServer { id } => delete_server(context, id, &body).await,
        McpRoute::SetTool { id, tool } => set_tool(context, id, tool, &body).await,
        McpRoute::EnableServer { id } => enable_server(context, id, &body).await,
        McpRoute::DisableServer { id } => disable_server(context, id, &body).await,
        McpRoute::ListTools => list_tools(context).await,
        McpRoute::Sync => sync_servers(context, &body).await,
        McpRoute::Scan => scan_servers(context).await,
        McpRoute::Import => import_servers(context, &body).await,
    }
}

#[derive(Debug)]
enum McpRoute<'a> {
    ListServers,
    GetServer { id: &'a str },
    CreateServer,
    UpdateServer { id: &'a str },
    DeleteServer { id: &'a str },
    SetTool { id: &'a str, tool: &'a str },
    EnableServer { id: &'a str },
    DisableServer { id: &'a str },
    ListTools,
    Sync,
    Scan,
    Import,
}

fn resolve_mcp_route<'a>(method: &Method, segments: &'a [String]) -> ApiResult<McpRoute<'a>> {
    let parts: Vec<&'a str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        ["mcp", "servers"] if method == Method::GET => Ok(McpRoute::ListServers),
        ["mcp", "servers"] if method == Method::POST => Ok(McpRoute::CreateServer),
        ["mcp", "servers"] => Err(method_not_allowed(method, "/v1/mcp/servers")),
        ["mcp", "servers", id] if method == Method::GET => Ok(McpRoute::GetServer { id }),
        ["mcp", "servers", id] if method == Method::PATCH => Ok(McpRoute::UpdateServer { id }),
        ["mcp", "servers", id] if method == Method::DELETE => Ok(McpRoute::DeleteServer { id }),
        ["mcp", "servers", _] => Err(method_not_allowed(method, "/v1/mcp/servers/:id")),
        ["mcp", "servers", id, "tools", tool] if method == Method::PUT => {
            Ok(McpRoute::SetTool { id, tool })
        }
        ["mcp", "servers", _, "tools", _] => {
            Err(method_not_allowed(method, "/v1/mcp/servers/:id/tools/:tool"))
        }
        ["mcp", "servers", id, "enable"] if method == Method::POST => {
            Ok(McpRoute::EnableServer { id })
        }
        ["mcp", "servers", _, "enable"] => {
            Err(method_not_allowed(method, "/v1/mcp/servers/:id/enable"))
        }
        ["mcp", "servers", id, "disable"] if method == Method::POST => {
            Ok(McpRoute::DisableServer { id })
        }
        ["mcp", "servers", _, "disable"] => {
            Err(method_not_allowed(method, "/v1/mcp/servers/:id/disable"))
        }
        ["mcp", "tools"] if method == Method::GET => Ok(McpRoute::ListTools),
        ["mcp", "tools"] => Err(method_not_allowed(method, "/v1/mcp/tools")),
        ["mcp", "sync"] if method == Method::POST => Ok(McpRoute::Sync),
        ["mcp", "sync"] => Err(method_not_allowed(method, "/v1/mcp/sync")),
        ["mcp", "scan"] if method == Method::GET => Ok(McpRoute::Scan),
        ["mcp", "scan"] => Err(method_not_allowed(method, "/v1/mcp/scan")),
        ["mcp", "import"] if method == Method::POST => Ok(McpRoute::Import),
        ["mcp", "import"] => Err(method_not_allowed(method, "/v1/mcp/import")),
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

// ==================== Read handlers ====================

async fn list_servers(context: &ServerContext) -> ApiResult<Value> {
    let servers = mcp_commands::mcp_list_servers(context.app.state::<SqliteDbState>())
        .await
        .map_err(ApiError::from)?;
    let mut value = serde_json::to_value(servers)?;
    if let Some(items) = value.as_array_mut() {
        for item in items {
            redact_mcp_server_value(item);
        }
    }
    Ok(value)
}

async fn get_server(context: &ServerContext, id: &str) -> ApiResult<Value> {
    ensure_non_empty_id(id, "MCP server ID")?;
    let server = load_server(context, id).await?;
    server_dto_value(server)
}

async fn list_tools(context: &ServerContext) -> ApiResult<Value> {
    let tools = mcp_commands::mcp_get_tools(context.app.state::<SqliteDbState>())
        .await
        .map_err(ApiError::from)?;
    Ok(super::routes::redacted(serde_json::to_value(tools)?))
}

async fn scan_servers(context: &ServerContext) -> ApiResult<Value> {
    let scan = mcp_commands::mcp_scan_servers(context.app.state::<SqliteDbState>())
        .await
        .map_err(ApiError::from)?;
    let mut value = serde_json::to_value(scan)?;
    if let Some(servers) = value.get_mut("servers").and_then(Value::as_array_mut) {
        for server in servers {
            if let Some(config) = server.get_mut("server_config") {
                redact_mcp_server_config(config);
            }
        }
    }
    // The same boundary redaction as every other control-plane read catches
    // secrets the MCP-specific header pass does not know about.
    Ok(super::routes::redacted(value))
}

// ==================== Write handlers ====================

async fn create_server(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let custom_tools = load_custom_tools(context).await;
    let input = parse_create_body(body, &custom_tools)?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.server.create",
        create_approval_summary(&input),
        None,
        false,
    )
    .await?;

    let created = mcp_commands::mcp_create_server(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
        input,
    )
    .await
    .map_err(ApiError::from)?;
    let mut value = serde_json::to_value(created)?;
    redact_mcp_server_value(&mut value);
    Ok(value)
}

async fn update_server(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    ensure_non_empty_id(id, "MCP server ID")?;
    let custom_tools = load_custom_tools(context).await;
    let patch = parse_update_body(body, &custom_tools)?;
    let latest = load_server(context, id).await?;
    // Trial merge against the current raw row: an invalid patch is a 400
    // before any desktop approval dialog appears.
    let trial = resolve_update_against(&latest, &patch)?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    let effective_name = patch.name.clone().unwrap_or_else(|| latest.name.clone());
    let effective_tools = patch
        .enabled_tools
        .clone()
        .unwrap_or_else(|| latest.enabled_tools.clone());
    let summary = update_approval_summary(&effective_name, &trial.server_type, &effective_tools);
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.server.update",
        summary,
        Some(id.to_string()),
        false,
    )
    .await?;

    // The approval dialog can stay open for a while; merge onto the latest raw
    // row so concurrent edits survive and masked secrets keep their stored value.
    let latest_after = load_server(context, id).await?;
    let resolved = resolve_update_against(&latest_after, &patch)?;
    let input = UpdateMcpServerInput {
        name: patch.name.clone(),
        server_type: patch.server_type.clone(),
        server_config: patch
            .server_config
            .as_ref()
            .map(|_| resolved.server_config.clone()),
        enabled_tools: patch.enabled_tools.clone(),
        description: patch.description.clone(),
        tags: patch.tags.clone(),
        // `mcp_update_server` always assigns `server.timeout = input.timeout`;
        // resolve_update_against carries the stored value when the key was omitted.
        timeout: resolved.timeout,
    };
    let updated = mcp_commands::mcp_update_server(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
        id.to_string(),
        input,
    )
    .await
    .map_err(ApiError::from)?;
    let mut value = serde_json::to_value(updated)?;
    redact_mcp_server_value(&mut value);
    Ok(value)
}

async fn delete_server(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    ensure_non_empty_id(id, "MCP server ID")?;
    parse_empty_body(body, "MCP server delete request")?;
    let server = load_server(context, id).await?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L2)?;
    approve_write(
        context,
        RiskLevel::L2,
        "mcp.server.delete",
        format!(
            "Delete MCP server '{}' ({})",
            server.name, server.server_type
        ),
        Some(id.to_string()),
        false,
    )
    .await?;

    // Re-check after approval: the server may have been deleted meanwhile.
    load_server(context, id).await?;
    mcp_commands::mcp_delete_server(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
        id.to_string(),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(json!({ "ok": true, "id": id }))
}

async fn set_tool(
    context: &ServerContext,
    id: &str,
    tool: &str,
    body: &Value,
) -> ApiResult<Value> {
    ensure_non_empty_id(id, "MCP server ID")?;
    if tool.trim().is_empty() {
        return Err(ApiError::bad_request("MCP tool key cannot be empty"));
    }
    let enabled = parse_tool_enabled_body(body)?;
    let custom_tools = load_custom_tools(context).await;
    let server = load_server(context, id).await?;
    ensure_tool_binding_allowed(&server, tool, &custom_tools)?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    let action = if enabled { "Enable" } else { "Disable" };
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.server.set_tool",
        format!(
            "{action} MCP tool '{tool}' for server '{}' ({})",
            server.name, server.server_type
        ),
        Some(id.to_string()),
        false,
    )
    .await?;

    // Re-check after approval before mutating anything.
    let latest = load_server(context, id).await?;
    let latest_custom_tools = load_custom_tools(context).await;
    ensure_tool_binding_allowed(&latest, tool, &latest_custom_tools)?;
    let currently_enabled = latest.enabled_tools.iter().any(|entry| entry == tool);
    if currently_enabled != enabled {
        mcp_commands::mcp_toggle_tool(
            context.app.clone(),
            context.app.state::<SqliteDbState>(),
            id.to_string(),
            tool.to_string(),
        )
        .await
        .map_err(ApiError::from)?;
    }
    let updated = load_server(context, id).await?;
    server_dto_value(updated)
}

async fn enable_server(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    ensure_non_empty_id(id, "MCP server ID")?;
    let custom_tools = load_custom_tools(context).await;
    let request = parse_enable_body(body, &custom_tools)?;
    let server = load_server(context, id).await?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.server.enable",
        enable_approval_summary(&server, &request),
        Some(id.to_string()),
        false,
    )
    .await?;

    load_server(context, id).await?;
    let previous_tools = mcp_commands::mcp_set_management_enabled(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
        id.to_string(),
        true,
    )
    .await
    .map_err(ApiError::from)?;
    let restore_tools = match &request.tools {
        Some(explicit) => explicit.clone(),
        None if request.restore_previous => previous_tools.clone(),
        None => Vec::new(),
    };
    let sync_results = if restore_tools.is_empty() {
        Vec::new()
    } else {
        mcp_commands::mcp_restore_tools(
            context.app.clone(),
            context.app.state::<SqliteDbState>(),
            id.to_string(),
            restore_tools,
        )
        .await
        .map_err(ApiError::from)?
    };

    let server_after = load_server(context, id).await?;
    let server_name = server_after.name.clone();
    let server_value = server_dto_value(server_after)?;
    let payload = super::routes::redacted(json!({
        "server": server_value,
        "previousTools": previous_tools,
        "syncResults": serde_json::to_value(&sync_results)?,
    }));
    enable_result_response(&server_name, payload, &sync_results)
}

async fn disable_server(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    ensure_non_empty_id(id, "MCP server ID")?;
    parse_empty_body(body, "MCP server disable request")?;
    let server = load_server(context, id).await?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.server.disable",
        format!(
            "Disable MCP server '{}' ({})",
            server.name, server.server_type
        ),
        Some(id.to_string()),
        false,
    )
    .await?;

    load_server(context, id).await?;
    mcp_commands::mcp_set_management_enabled(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
        id.to_string(),
        false,
    )
    .await
    .map_err(ApiError::from)?;
    let updated = load_server(context, id).await?;
    server_dto_value(updated)
}

async fn sync_servers(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_sync_body(body)?;
    if let Some(tool) = &request.tool {
        let custom_tools = load_custom_tools(context).await;
        ensure_mcp_sync_tool_allowed(tool, &custom_tools)?;
    }
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    let summary = match &request.tool {
        Some(tool) => format!("Sync MCP servers to tool '{tool}'"),
        None => "Sync all MCP servers to enabled tools".to_string(),
    };
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.sync",
        summary,
        request.tool.clone(),
        false,
    )
    .await?;

    let results = match &request.tool {
        Some(tool) => mcp_commands::mcp_sync_to_tool(
            context.app.clone(),
            context.app.state::<SqliteDbState>(),
            tool.clone(),
        )
        .await
        .map_err(ApiError::from)?,
        None => mcp_commands::mcp_sync_all(
            context.app.clone(),
            context.app.state::<SqliteDbState>(),
        )
        .await
        .map_err(ApiError::from)?,
    };
    sync_result_response(request.tool, &results)
}

async fn import_servers(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let custom_tools = load_custom_tools(context).await;
    let request = parse_import_body(body, &custom_tools)?;
    ensure_mcp_write_allowed(&context.settings(), RiskLevel::L1)?;
    approve_write(
        context,
        RiskLevel::L1,
        "mcp.import",
        import_approval_summary(&request),
        Some(request.tool_key.clone()),
        false,
    )
    .await?;

    let imported = mcp_commands::mcp_import_from_tool(
        context.app.clone(),
        context.app.state::<SqliteDbState>(),
        request.tool_key.clone(),
        request.enabled_tools.clone(),
        request.follow_cc_switch_marks,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(super::routes::redacted(serde_json::to_value(imported)?))
}

// ==================== Shared helpers ====================

async fn load_server(context: &ServerContext, id: &str) -> ApiResult<McpServer> {
    mcp_store::get_mcp_server_by_id(&context.db, id)
        .await
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("MCP server not found: {id}")))
}

async fn load_custom_tools(context: &ServerContext) -> Vec<CustomTool> {
    custom_store::get_custom_tools(&context.db)
        .await
        .unwrap_or_default()
}

fn server_dto_value(server: McpServer) -> ApiResult<Value> {
    let dto = mcp_commands::mcp_server_to_dto(server);
    let mut value = serde_json::to_value(dto)?;
    redact_mcp_server_value(&mut value);
    Ok(value)
}

fn ensure_non_empty_id(id: &str, what: &str) -> ApiResult<()> {
    if id.trim().is_empty() {
        Err(ApiError::bad_request(format!("{what} cannot be empty")))
    } else {
        Ok(())
    }
}

fn ensure_tool_binding_allowed(
    server: &McpServer,
    tool: &str,
    custom_tools: &[CustomTool],
) -> ApiResult<()> {
    if !server.management_enabled {
        return Err(ApiError::bad_request(format!(
            "MCP server '{}' is disabled; enable it before changing tool bindings",
            server.name
        )));
    }
    ensure_mcp_sync_tool_allowed(tool, custom_tools)
}

/// MCP routes only accept tools that actually support MCP (`get_mcp_runtime_tools`).
/// `runtime_tool_by_key` also resolves skills-only built-ins (`shared_agents`,
/// `trae`, `amp`, ...), which would pass pre-approval validation and then fail in
/// the backend after opening a desktop approval dialog.
fn ensure_mcp_sync_tool_allowed(tool: &str, custom_tools: &[CustomTool]) -> ApiResult<()> {
    if mcp_tool_keys(custom_tools).contains(tool) {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!(
            "Unknown MCP tool key '{tool}'"
        )))
    }
}

/// Early read-only rejection sharing the same policy table as `approve_write`.
/// `approve_write` still runs the authoritative check for every non-read-only
/// mode; this gate keeps the 403 `read_only` path pure and testable without a
/// desktop app handle.
fn ensure_mcp_write_allowed(settings: &ControlApiSettings, risk: RiskLevel) -> ApiResult<()> {
    match decide(
        settings.approval_mode,
        risk,
        settings.auto_approve_local_plugin_reload,
        false,
    ) {
        ApprovalDecision::Deny => Err(ApiError::read_only(
            "The control API is in read-only mode; enable writes in Settings > Agent Integration",
        )),
        ApprovalDecision::Allow | ApprovalDecision::Ask => Ok(()),
    }
}

/// Redacts an MCP server DTO at the response boundary.
///
/// `redact_value` covers credential-shaped keys anywhere in the tree; the
/// second pass masks every non-empty header whose name `is_secret_header_name`
/// recognizes (`Authorization`, `X-API-Key`, `X-Key`, `Proxy-Authorization`,
/// ...) even when the short value does not trip the generic key heuristic.
fn redact_mcp_server_value(value: &mut Value) {
    redact_value(value);
    if let Some(config) = value.get_mut("server_config") {
        redact_mcp_server_config(config);
    }
}

/// Redacts one MCP `server_config` object in place (used by both server reads
/// and `GET /v1/mcp/scan`, whose discovered configs are not inside a server DTO).
fn redact_mcp_server_config(config: &mut Value) {
    redact_value(config);
    let Some(object) = config.as_object_mut() else {
        return;
    };
    for field in ["headers", "http_headers"] {
        let Some(Value::Object(headers)) = object.get_mut(field) else {
            continue;
        };
        for (name, value) in headers.iter_mut() {
            if !is_secret_header_name(name) {
                continue;
            }
            let non_empty = match value {
                Value::Null => false,
                Value::String(text) => !text.trim().is_empty(),
                _ => true,
            };
            if non_empty {
                *value = Value::String(REDACTED.to_string());
            }
        }
    }
}

const MCP_SERVER_TYPES: &[&str] = &["stdio", "http", "sse"];
const MCP_SERVER_BODY_FIELDS: &[&str] = &[
    "name",
    "server_type",
    "serverType",
    "server_config",
    "serverConfig",
    "enabled_tools",
    "enabledTools",
    "description",
    "tags",
    "timeout",
];
const MCP_IMPORT_BODY_FIELDS: &[&str] = &[
    "toolKey",
    "tool_key",
    "enabledTools",
    "enabled_tools",
    "followCcSwitchMarks",
    "follow_cc_switch_marks",
];

fn normalize_server_type(raw: &str) -> ApiResult<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if MCP_SERVER_TYPES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(ApiError::bad_request(format!(
            "Unsupported MCP server type '{raw}'; expected stdio, http or sse"
        )))
    }
}

fn reject_unknown_fields(
    map: &Map<String, Value>,
    allowed: &[&str],
    what: &str,
) -> ApiResult<()> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ApiError::bad_request(format!(
                "Unknown {what} field '{key}'"
            )));
        }
    }
    Ok(())
}

fn alias_value<'a>(
    map: &'a Map<String, Value>,
    snake: &str,
    camel: &str,
    field: &str,
) -> ApiResult<Option<&'a Value>> {
    match (map.get(snake), map.get(camel)) {
        (Some(_), Some(_)) => Err(ApiError::bad_request(format!(
            "Provide only one of '{snake}' and '{camel}' for '{field}'"
        ))),
        (Some(value), None) => Ok(Some(value)),
        (None, Some(value)) => Ok(Some(value)),
        (None, None) => Ok(None),
    }
}

fn mcp_tool_keys(custom_tools: &[CustomTool]) -> HashSet<String> {
    get_mcp_runtime_tools(custom_tools)
        .into_iter()
        .map(|tool| tool.key)
        .collect()
}

/// Trims, dedupes (preserving order) and validates MCP tool keys against the
/// runtime tools that actually support MCP.
fn parse_tool_list(
    value: &Value,
    field: &str,
    custom_tools: &[CustomTool],
) -> ApiResult<Vec<String>> {
    let items = value.as_array().ok_or_else(|| {
        ApiError::bad_request(format!("'{field}' must be an array of strings"))
    })?;
    let allowed = mcp_tool_keys(custom_tools);
    let mut tools: Vec<String> = Vec::new();
    for item in items {
        let raw = item.as_str().ok_or_else(|| {
            ApiError::bad_request(format!("'{field}' must contain only strings"))
        })?;
        let tool = raw.trim().to_string();
        if !allowed.contains(&tool) {
            return Err(ApiError::bad_request(format!(
                "Unknown MCP tool key '{tool}' in '{field}'"
            )));
        }
        if !tools.contains(&tool) {
            tools.push(tool);
        }
    }
    Ok(tools)
}

fn parse_tag_list(value: &Value, field: &str) -> ApiResult<Vec<String>> {
    let items = value.as_array().ok_or_else(|| {
        ApiError::bad_request(format!("'{field}' must be an array of strings"))
    })?;
    let mut tags: Vec<String> = Vec::new();
    for item in items {
        let raw = item.as_str().ok_or_else(|| {
            ApiError::bad_request(format!("'{field}' must contain only strings"))
        })?;
        let tag = raw.trim();
        if tag.is_empty() || tags.iter().any(|existing| existing == tag) {
            continue;
        }
        tags.push(tag.to_string());
    }
    Ok(tags)
}

fn parse_positive_timeout(value: &Value) -> ApiResult<i64> {
    let number = value.as_i64().ok_or_else(|| {
        ApiError::bad_request("'timeout' must be a positive integer or null")
    })?;
    if number <= 0 {
        return Err(ApiError::bad_request("'timeout' must be a positive integer"));
    }
    Ok(number)
}

/// Tri-state `timeout` for PATCH: absent keeps the stored value (`None`),
/// explicit `null` clears it (`Some(None)`), a positive integer sets it.
fn parse_update_timeout(value: Option<&Value>) -> ApiResult<Option<Option<i64>>> {
    match value {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(raw) => Ok(Some(Some(parse_positive_timeout(raw)?))),
    }
}

fn parse_create_timeout(value: Option<&Value>) -> ApiResult<Option<i64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(raw) => Ok(Some(parse_positive_timeout(raw)?)),
    }
}

fn validate_server_config(server_type: &str, config: &Value) -> ApiResult<()> {
    let object = config
        .as_object()
        .ok_or_else(|| ApiError::bad_request("MCP server_config must be a JSON object"))?;
    let (field, message) = match server_type {
        "stdio" => ("command", "stdio MCP servers require a non-empty 'command'"),
        "http" | "sse" => ("url", "http/sse MCP servers require a non-empty 'url'"),
        other => {
            return Err(ApiError::bad_request(format!(
                "Unsupported MCP server type '{other}'"
            )))
        }
    };
    let valid = object
        .get(field)
        .and_then(Value::as_str)
        .map(|text| !text.trim().is_empty())
        .unwrap_or(false);
    if valid {
        Ok(())
    } else {
        Err(ApiError::bad_request(message))
    }
}

fn parse_create_body(
    body: &Value,
    custom_tools: &[CustomTool],
) -> ApiResult<CreateMcpServerInput> {
    let map = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(map, MCP_SERVER_BODY_FIELDS, "MCP server")?;

    let name = match map.get("name") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'name' cannot be empty")),
        Some(_) => return Err(ApiError::bad_request("'name' must be a string")),
        None => return Err(ApiError::bad_request("'name' is required")),
    };
    let server_type = match alias_value(map, "server_type", "serverType", "server_type")? {
        Some(Value::String(text)) => normalize_server_type(text)?,
        Some(_) => return Err(ApiError::bad_request("'server_type' must be a string")),
        None => return Err(ApiError::bad_request("'server_type' is required")),
    };
    let server_config = match alias_value(map, "server_config", "serverConfig", "server_config")? {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        Some(_) => {
            return Err(ApiError::bad_request(
                "'server_config' must be a JSON object",
            ))
        }
        None => return Err(ApiError::bad_request("'server_config' is required")),
    };
    if contains_redacted(&server_config) {
        return Err(ApiError::bad_request(
            "MCP server_config must not contain redacted values (***); provide the real configuration",
        ));
    }
    validate_server_config(&server_type, &server_config)?;
    let enabled_tools = match alias_value(map, "enabled_tools", "enabledTools", "enabled_tools")? {
        Some(value) => parse_tool_list(value, "enabled_tools", custom_tools)?,
        None => Vec::new(),
    };
    let description = match map.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(ApiError::bad_request("'description' must be a string")),
    };
    let tags = match map.get("tags") {
        None => Vec::new(),
        Some(value) => parse_tag_list(value, "tags")?,
    };
    let timeout = parse_create_timeout(map.get("timeout"))?;

    Ok(CreateMcpServerInput {
        name,
        server_type,
        server_config,
        enabled_tools,
        description,
        tags,
        timeout,
    })
}

#[derive(Debug, Clone)]
struct McpServerPatch {
    name: Option<String>,
    server_type: Option<String>,
    server_config: Option<Value>,
    enabled_tools: Option<Vec<String>>,
    description: Option<String>,
    tags: Option<Vec<String>>,
    timeout: Option<Option<i64>>,
}

fn parse_update_body(
    body: &Value,
    custom_tools: &[CustomTool],
) -> ApiResult<McpServerPatch> {
    let map = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(map, MCP_SERVER_BODY_FIELDS, "MCP server")?;
    if map.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one MCP server field to update",
        ));
    }

    let name = match map.get("name") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'name' cannot be empty")),
        Some(_) => return Err(ApiError::bad_request("'name' must be a string")),
    };
    let server_type = match alias_value(map, "server_type", "serverType", "server_type")? {
        None => None,
        Some(Value::String(text)) => Some(normalize_server_type(text)?),
        Some(_) => return Err(ApiError::bad_request("'server_type' must be a string")),
    };
    let server_config = match alias_value(map, "server_config", "serverConfig", "server_config")? {
        None => None,
        Some(Value::Object(object)) => Some(Value::Object(object.clone())),
        Some(_) => {
            return Err(ApiError::bad_request(
                "'server_config' must be a JSON object",
            ))
        }
    };
    let enabled_tools = match alias_value(map, "enabled_tools", "enabledTools", "enabled_tools")? {
        None => None,
        Some(value) => Some(parse_tool_list(value, "enabled_tools", custom_tools)?),
    };
    let description = match map.get("description") {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => {
            return Err(ApiError::bad_request(
                "'description' must be a string (use an empty string to clear it)",
            ))
        }
    };
    let tags = match map.get("tags") {
        None => None,
        Some(value) => Some(parse_tag_list(value, "tags")?),
    };
    let timeout = parse_update_timeout(map.get("timeout"))?;

    Ok(McpServerPatch {
        name,
        server_type,
        server_config,
        enabled_tools,
        description,
        tags,
        timeout,
    })
}

#[derive(Debug)]
struct ResolvedUpdate {
    server_type: String,
    server_config: Value,
    timeout: Option<i64>,
}

/// Runs the secret-preserving merge against a raw stored row and validates the
/// merged result. Used both before approval (trial on the current row) and
/// after approval (on the freshly re-read row).
fn resolve_update_against(latest: &McpServer, patch: &McpServerPatch) -> ApiResult<ResolvedUpdate> {
    let server_type = match &patch.server_type {
        Some(server_type) => server_type.clone(),
        None => normalize_server_type(&latest.server_type)?,
    };
    let mut server_config = latest.server_config.clone();
    if let Some(patch_config) = &patch.server_config {
        merge_patch_preserving_secrets(&mut server_config, patch_config.clone());
    }
    validate_server_config(&server_type, &server_config)?;
    let timeout = match patch.timeout {
        Some(explicit) => explicit,
        None => latest.timeout,
    };
    Ok(ResolvedUpdate {
        server_type,
        server_config,
        timeout,
    })
}

fn parse_empty_body(body: &Value, what: &str) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(map) => {
            let field = map.keys().next().map(String::as_str).unwrap_or_default();
            Err(ApiError::bad_request(format!(
                "Unknown {what} field '{field}'"
            )))
        }
        _ => Err(ApiError::bad_request(format!(
            "{what} body must be an empty JSON object"
        ))),
    }
}

fn parse_tool_enabled_body(body: &Value) -> ApiResult<bool> {
    let map = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(map, &["enabled"], "MCP tool")?;
    match map.get("enabled") {
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(ApiError::bad_request("'enabled' must be true or false")),
        None => Err(ApiError::bad_request("'enabled' is required")),
    }
}

#[derive(Debug)]
struct EnableRequest {
    restore_previous: bool,
    tools: Option<Vec<String>>,
}

fn parse_enable_body(body: &Value, custom_tools: &[CustomTool]) -> ApiResult<EnableRequest> {
    let map = match body {
        Value::Null => return Ok(EnableRequest {
            restore_previous: false,
            tools: None,
        }),
        Value::Object(map) => map,
        _ => {
            return Err(ApiError::bad_request("Request body must be a JSON object"));
        }
    };
    reject_unknown_fields(map, &["restorePrevious", "tools"], "MCP enable")?;
    let restore_previous = match map.get("restorePrevious") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err(ApiError::bad_request(
                "'restorePrevious' must be true or false",
            ))
        }
    };
    let tools = match map.get("tools") {
        None => None,
        Some(value) => Some(parse_tool_list(value, "tools", custom_tools)?),
    };
    if restore_previous && tools.as_ref().is_some_and(|list| !list.is_empty()) {
        return Err(ApiError::bad_request(
            "'restorePrevious' cannot be combined with a non-empty 'tools' list",
        ));
    }
    Ok(EnableRequest {
        restore_previous,
        tools,
    })
}

#[derive(Debug)]
struct SyncRequest {
    tool: Option<String>,
}

fn parse_sync_body(body: &Value) -> ApiResult<SyncRequest> {
    let map = match body {
        Value::Null => return Ok(SyncRequest { tool: None }),
        Value::Object(map) => map,
        _ => {
            return Err(ApiError::bad_request("Request body must be a JSON object"));
        }
    };
    reject_unknown_fields(map, &["tool"], "MCP sync")?;
    let tool = match map.get("tool") {
        None => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request("'tool' cannot be empty"));
            }
            Some(trimmed.to_string())
        }
        Some(_) => return Err(ApiError::bad_request("'tool' must be a string")),
    };
    Ok(SyncRequest { tool })
}

#[derive(Debug)]
struct ImportRequest {
    tool_key: String,
    enabled_tools: Option<Vec<String>>,
    follow_cc_switch_marks: Option<bool>,
}

fn is_synthetic_import_source(tool_key: &str) -> bool {
    tool_key == "cc_switch"
        || tool_key.starts_with("plugin::")
        || tool_key.starts_with("antigravity_plugin::")
        || tool_key.starts_with("antigravity_wsl_mcp::")
}

fn parse_import_body(body: &Value, custom_tools: &[CustomTool]) -> ApiResult<ImportRequest> {
    let map = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    reject_unknown_fields(map, MCP_IMPORT_BODY_FIELDS, "MCP import")?;
    let tool_key = match alias_value(map, "tool_key", "toolKey", "toolKey")? {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'toolKey' cannot be empty")),
        Some(_) => return Err(ApiError::bad_request("'toolKey' must be a string")),
        None => return Err(ApiError::bad_request("'toolKey' is required")),
    };
    let enabled_tools =
        match alias_value(map, "enabled_tools", "enabledTools", "enabledTools")? {
            None => None,
            Some(value) => Some(parse_tool_list(value, "enabledTools", custom_tools)?),
        };
    let follow_cc_switch_marks = match alias_value(
        map,
        "follow_cc_switch_marks",
        "followCcSwitchMarks",
        "followCcSwitchMarks",
    )? {
        None => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => {
            return Err(ApiError::bad_request(
                "'followCcSwitchMarks' must be true or false",
            ))
        }
    };
    if !is_synthetic_import_source(&tool_key)
        && !mcp_tool_keys(custom_tools).contains(&tool_key)
    {
        return Err(ApiError::bad_request(format!(
            "Unknown tool key '{tool_key}'"
        )));
    }
    Ok(ImportRequest {
        tool_key,
        enabled_tools,
        follow_cc_switch_marks,
    })
}

// ==================== Approval summaries & response mapping ====================

fn tools_summary(tools: &[String]) -> String {
    if tools.is_empty() {
        "-".to_string()
    } else {
        tools.join(",")
    }
}

fn create_approval_summary(input: &CreateMcpServerInput) -> String {
    format!(
        "Create MCP server '{}' ({})  tools={}",
        input.name,
        input.server_type,
        tools_summary(&input.enabled_tools)
    )
}

fn update_approval_summary(name: &str, server_type: &str, tools: &[String]) -> String {
    format!(
        "Update MCP server '{name}' ({server_type})  tools={}",
        tools_summary(tools)
    )
}

fn enable_approval_summary(server: &McpServer, request: &EnableRequest) -> String {
    let restore = match &request.tools {
        Some(tools) => format!("tools={}", tools_summary(tools)),
        None if request.restore_previous => "restorePrevious".to_string(),
        None => "tools=-".to_string(),
    };
    format!(
        "Enable MCP server '{}' ({})  {restore}",
        server.name, server.server_type
    )
}

fn import_approval_summary(request: &ImportRequest) -> String {
    let mut summary = format!("Import MCP servers from '{}'", request.tool_key);
    if let Some(tools) = &request.enabled_tools {
        summary.push_str(&format!("  tools={}", tools_summary(tools)));
    }
    if request.follow_cc_switch_marks == Some(false) {
        summary.push_str("  followCcSwitchMarks=false");
    }
    summary
}

/// Maps a `mcp sync` result list to the HTTP contract: any failed result is a
/// 500 `mcp_sync_failed` whose details carry the redacted full payload.
fn sync_result_response(
    tool: Option<String>,
    results: &[McpSyncResultDto],
) -> ApiResult<Value> {
    let payload = super::routes::redacted(json!({
        "tool": tool,
        "results": serde_json::to_value(results)?,
    }));
    let failures: Vec<&McpSyncResultDto> =
        results.iter().filter(|result| !result.success).collect();
    if failures.is_empty() {
        return Ok(payload);
    }
    let failure_text = failures
        .iter()
        .map(|result| {
            let target = match result.server_name.as_deref() {
                Some(server_name) if !server_name.trim().is_empty() => {
                    format!("{server_name}/{}", result.tool)
                }
                _ => result.tool.clone(),
            };
            format!(
                "{target}: {}",
                result.error_message.as_deref().unwrap_or("unknown error")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(ApiError::new(
        500,
        "mcp_sync_failed",
        format!(
            "MCP sync failed for {} of {} result(s): {failure_text}",
            failures.len(),
            results.len()
        ),
    )
    .with_details(payload))
}

/// Maps an `enable` restore outcome to the HTTP contract: a failed restore
/// sync is a 500 `mcp_sync_failed`; `payload` is already redacted.
fn enable_result_response(
    server_name: &str,
    payload: Value,
    results: &[McpSyncResultDto],
) -> ApiResult<Value> {
    let failures: Vec<&McpSyncResultDto> =
        results.iter().filter(|result| !result.success).collect();
    if failures.is_empty() {
        return Ok(payload);
    }
    let failure_text = failures
        .iter()
        .map(|result| {
            format!(
                "{}: {}",
                result.tool,
                result.error_message.as_deref().unwrap_or("unknown error")
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(ApiError::new(
        500,
        "mcp_sync_failed",
        format!(
            "MCP server '{server_name}' was enabled, but restoring {} tool(s) failed: {failure_text}",
            failures.len()
        ),
    )
    .with_details(payload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_api::settings::ControlApiApprovalMode;
    use crate::coding::tools::types::CustomTool;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn custom_mcp_tool(key: &str, display_name: &str) -> CustomTool {
        CustomTool {
            key: key.to_string(),
            display_name: display_name.to_string(),
            relative_skills_dir: None,
            relative_detect_dir: None,
            force_copy: false,
            icon_url: None,
            mcp_config_path: Some(format!("/tmp/{key}/mcp.json")),
            mcp_config_format: Some("json".to_string()),
            mcp_field: Some("mcpServers".to_string()),
            created_at: 0,
        }
    }

    fn sample_server(id: &str) -> McpServer {
        McpServer {
            id: id.to_string(),
            name: "Demo".to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({
                "command": "npx",
                "args": ["-y", "demo"],
                "env": {"DEMO_TOKEN": "sk-stored-secret"},
                "headers": {"Authorization": "Bearer stored", "X-Trace": "keep"},
            }),
            enabled_tools: vec!["codex".to_string()],
            sync_details: None,
            description: Some("desc".to_string()),
            user_group: None,
            user_note: None,
            tags: vec!["tag".to_string()],
            timeout: Some(30),
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: Vec::new(),
            created_at: 1,
            updated_at: 2,
        }
    }

    fn sync_result(
        tool: &str,
        success: bool,
        error_message: Option<&str>,
        server: Option<(&str, &str)>,
    ) -> McpSyncResultDto {
        McpSyncResultDto {
            tool: tool.to_string(),
            success,
            error_message: error_message.map(str::to_string),
            server_id: server.map(|(id, _)| id.to_string()),
            server_name: server.map(|(_, name)| name.to_string()),
        }
    }

    #[test]
    fn route_resolution_handles_methods_and_unknown_paths() {
        let cases: Vec<(&Method, Vec<&str>, bool)> = vec![
            (&Method::GET, vec!["mcp", "servers"], true),
            (&Method::POST, vec!["mcp", "servers"], true),
            (&Method::PUT, vec!["mcp", "servers"], false),
            (&Method::GET, vec!["mcp", "servers", "srv-1"], true),
            (&Method::PATCH, vec!["mcp", "servers", "srv-1"], true),
            (&Method::DELETE, vec!["mcp", "servers", "srv-1"], true),
            (&Method::POST, vec!["mcp", "servers", "srv-1"], false),
            (&Method::PUT, vec!["mcp", "servers", "srv-1", "tools", "codex"], true),
            (&Method::POST, vec!["mcp", "servers", "srv-1", "tools", "codex"], false),
            (&Method::POST, vec!["mcp", "servers", "srv-1", "enable"], true),
            (&Method::GET, vec!["mcp", "servers", "srv-1", "enable"], false),
            (&Method::POST, vec!["mcp", "servers", "srv-1", "disable"], true),
            (&Method::DELETE, vec!["mcp", "servers", "srv-1", "disable"], false),
            (&Method::GET, vec!["mcp", "tools"], true),
            (&Method::POST, vec!["mcp", "tools"], false),
            (&Method::POST, vec!["mcp", "sync"], true),
            (&Method::GET, vec!["mcp", "sync"], false),
            (&Method::GET, vec!["mcp", "scan"], true),
            (&Method::POST, vec!["mcp", "scan"], false),
            (&Method::POST, vec!["mcp", "import"], true),
            (&Method::DELETE, vec!["mcp", "import"], false),
        ];
        for (method, parts, ok) in cases {
            let path_segments = segments(&parts);
            let resolved = resolve_mcp_route(method, &path_segments);
            if ok {
                assert!(resolved.is_ok(), "{method} {parts:?} should resolve");
            } else {
                let error = resolved.unwrap_err();
                assert_eq!(error.status, 405, "{method} {parts:?}");
                assert_eq!(error.code, "method_not_allowed", "{method} {parts:?}");
            }
        }

        for parts in [
            vec!["mcp"],
            vec!["mcp", "unknown"],
            vec!["mcp", "servers", "srv-1", "extra"],
            vec!["mcp", "servers", "srv-1", "tools"],
            vec!["mcp", "servers", "srv-1", "tools", "codex", "extra"],
            vec!["mcp", "sync", "extra"],
            vec!["mcp", "servers", "srv-1", "enable", "extra"],
        ] {
            let error = resolve_mcp_route(&Method::GET, &segments(&parts)).unwrap_err();
            assert_eq!(error.status, 404, "{parts:?}");
            assert_eq!(error.code, "not_found", "{parts:?}");
        }
    }

    #[test]
    fn create_body_accepts_snake_and_camel_case() {
        let input = parse_create_body(
            &json!({
                "name": "  Demo  ",
                "serverType": "HTTP",
                "serverConfig": {
                    "url": "https://example.test/mcp",
                    "headers": {"Authorization": "Bearer real-token"}
                },
                "enabledTools": ["codex", " codex ", "claude_code"],
                "description": "hello",
                "tags": ["a", " ", "a", "b"],
                "timeout": 15
            }),
            &[],
        )
        .unwrap();
        assert_eq!(input.name, "Demo");
        assert_eq!(input.server_type, "http");
        assert_eq!(input.server_config["url"], "https://example.test/mcp");
        assert_eq!(input.enabled_tools, vec!["codex", "claude_code"]);
        assert_eq!(input.description.as_deref(), Some("hello"));
        assert_eq!(input.tags, vec!["a", "b"]);
        assert_eq!(input.timeout, Some(15));
    }

    #[test]
    fn create_body_rejects_unknown_fields_invalid_values_and_masks() {
        let valid = json!({
            "name": "Demo",
            "server_type": "stdio",
            "server_config": {"command": "npx", "args": ["-y", "demo"]}
        });
        assert!(parse_create_body(&valid, &[]).is_ok());

        let unknown = parse_create_body(
            &json!({
                "name": "Demo",
                "server_type": "stdio",
                "server_config": {"command": "npx"},
                "extra": true
            }),
            &[],
        )
        .unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("extra"), "{}", unknown.message);

        let duplicate_alias = parse_create_body(
            &json!({
                "name": "Demo",
                "server_type": "stdio",
                "serverType": "stdio",
                "server_config": {"command": "npx"}
            }),
            &[],
        )
        .unwrap_err();
        assert_eq!(duplicate_alias.status, 400);

        for (body, needle) in [
            (json!({"server_type": "stdio", "server_config": {"command": "npx"}}), "name"),
            (json!({"name": "Demo", "server_config": {"command": "npx"}}), "server_type"),
            (json!({"name": "Demo", "server_type": "ws", "server_config": {"command": "npx"}}), "server type"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"command": "  "}}), "command"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"url": "https://x"}}), "command"),
            (json!({"name": "Demo", "server_type": "http", "server_config": {"command": "npx"}}), "url"),
            (json!({"name": "Demo", "server_type": "sse", "server_config": {"url": ""}}), "url"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": []}), "server_config"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"command": "npx"}, "timeout": 0}), "timeout"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"command": "npx"}, "timeout": 1.5}), "timeout"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"command": "npx"}, "description": 1}), "description"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"command": "npx"}, "tags": "a"}), "tags"),
            (json!({"name": "Demo", "server_type": "stdio", "server_config": {"command": "npx"}, "enabled_tools": ["nope"]}), "nope"),
        ] {
            let error = parse_create_body(&body, &[]).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
            assert!(error.message.contains(needle), "body={body} message={}", error.message);
        }

        let masked = parse_create_body(
            &json!({
                "name": "Demo",
                "server_type": "http",
                "server_config": {
                    "url": "https://example.test/mcp",
                    "headers": {"Authorization": "Bearer ***"}
                }
            }),
            &[],
        )
        .unwrap_err();
        assert_eq!(masked.status, 400);
        assert!(masked.message.contains("***"), "{}", masked.message);

        let masked_env = parse_create_body(
            &json!({
                "name": "Demo",
                "server_type": "stdio",
                "server_config": {"command": "npx", "env": {"API_KEY": "***"}}
            }),
            &[],
        )
        .unwrap_err();
        assert_eq!(masked_env.status, 400);

        let empty_tools = parse_create_body(
            &json!({
                "name": "Demo",
                "server_type": "stdio",
                "server_config": {"command": "npx"},
                "enabled_tools": [""]
            }),
            &[custom_mcp_tool("my_tool", "My Tool")],
        )
        .unwrap_err();
        assert_eq!(empty_tools.status, 400);

        let custom = parse_create_body(
            &json!({
                "name": "Demo",
                "server_type": "stdio",
                "server_config": {"command": "npx"},
                "enabled_tools": ["my_tool"]
            }),
            &[custom_mcp_tool("my_tool", "My Tool")],
        )
        .unwrap();
        assert_eq!(custom.enabled_tools, vec!["my_tool"]);
    }

    #[test]
    fn update_body_validates_fields_and_unknown_keys() {
        assert_eq!(
            parse_update_body(&json!({}), &[]).unwrap_err().status,
            400
        );
        assert_eq!(
            parse_update_body(&json!({"bogus": 1}), &[]).unwrap_err().status,
            400
        );
        assert!(parse_update_body(&json!({"serverConfig": {"url": "https://x"}}), &[]).is_ok());
        assert!(parse_update_body(&json!({"server_config": {"url": "https://x"}}), &[]).is_ok());

        let description_null = parse_update_body(&json!({"description": null}), &[]).unwrap_err();
        assert_eq!(description_null.status, 400);
        let empty_description = parse_update_body(&json!({"description": ""}), &[]).unwrap();
        assert_eq!(empty_description.description.as_deref(), Some(""));

        let bad_timeout = parse_update_body(&json!({"timeout": 0}), &[]).unwrap_err();
        assert_eq!(bad_timeout.status, 400);
        let bad_timeout_type = parse_update_body(&json!({"timeout": "30"}), &[]).unwrap_err();
        assert_eq!(bad_timeout_type.status, 400);

        let clear_timeout = parse_update_body(&json!({"timeout": null}), &[]).unwrap();
        assert_eq!(clear_timeout.timeout, Some(None));
        let keep_timeout = parse_update_body(&json!({"name": "New"}), &[]).unwrap();
        assert_eq!(keep_timeout.timeout, None);
        let set_timeout = parse_update_body(&json!({"timeout": 45}), &[]).unwrap();
        assert_eq!(set_timeout.timeout, Some(Some(45)));

        let bad_tools = parse_update_body(&json!({"enabledTools": ["unknown"]}), &[]).unwrap_err();
        assert_eq!(bad_tools.status, 400);
        let duplicate_alias = parse_update_body(
            &json!({"enabled_tools": [], "enabledTools": []}),
            &[],
        )
        .unwrap_err();
        assert_eq!(duplicate_alias.status, 400);
    }

    #[test]
    fn update_merge_preserves_secrets_and_timeout() {
        let latest = sample_server("srv-1");
        let patch = parse_update_body(
            &json!({
                "name": "Renamed",
                "server_config": {
                    "env": {"DEMO_TOKEN": "***", "NEW_FLAG": "1"},
                    "headers": {"Authorization": "***", "X-Trace": "changed"}
                }
            }),
            &[],
        )
        .unwrap();
        let resolved = resolve_update_against(&latest, &patch).unwrap();
        assert_eq!(resolved.server_config["env"]["DEMO_TOKEN"], "sk-stored-secret");
        assert_eq!(resolved.server_config["env"]["NEW_FLAG"], "1");
        assert_eq!(
            resolved.server_config["headers"]["Authorization"],
            "Bearer stored"
        );
        assert_eq!(resolved.server_config["headers"]["X-Trace"], "changed");
        assert_eq!(resolved.server_config["command"], "npx");
        // Omitted timeout keeps the stored value.
        assert_eq!(resolved.timeout, Some(30));

        let clear_patch = parse_update_body(&json!({"timeout": null}), &[]).unwrap();
        assert_eq!(resolve_update_against(&latest, &clear_patch).unwrap().timeout, None);

        let set_patch = parse_update_body(
            &json!({"timeout": 12, "serverConfig": {"env": {"DEMO_TOKEN": ""}}}),
            &[],
        )
        .unwrap();
        let resolved = resolve_update_against(&latest, &set_patch).unwrap();
        assert_eq!(resolved.timeout, Some(12));
        assert_eq!(resolved.server_config["env"]["DEMO_TOKEN"], "");

        // Invalid merged config is rejected before approval.
        let invalid = parse_update_body(
            &json!({"server_config": {"command": ""}}),
            &[],
        )
        .unwrap();
        let error = resolve_update_against(&latest, &invalid).unwrap_err();
        assert_eq!(error.status, 400);

        // Switching type requires the merged config to satisfy the new shape.
        let switch = parse_update_body(
            &json!({"server_type": "http", "server_config": {"url": "https://x.test/mcp"}}),
            &[],
        )
        .unwrap();
        let resolved = resolve_update_against(&latest, &switch).unwrap();
        assert_eq!(resolved.server_type, "http");
        assert_eq!(resolved.server_config["url"], "https://x.test/mcp");
    }

    #[test]
    fn set_tool_body_only_accepts_enabled_boolean() {
        assert_eq!(parse_tool_enabled_body(&json!({"enabled": true})).unwrap(), true);
        assert_eq!(parse_tool_enabled_body(&json!({"enabled": false})).unwrap(), false);
        for body in [
            json!({}),
            json!({"enabled": "true"}),
            json!({"enabled": true, "extra": 1}),
            json!(null),
            json!([]),
        ] {
            let error = parse_tool_enabled_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
        }
    }

    #[test]
    fn enable_body_validates_flags_tools_and_exclusivity() {
        assert!(parse_enable_body(&Value::Null, &[]).unwrap().tools.is_none());
        assert!(parse_enable_body(&json!({}), &[]).unwrap().tools.is_none());

        let restored = parse_enable_body(&json!({"restorePrevious": true}), &[]).unwrap();
        assert!(restored.restore_previous);
        assert!(restored.tools.is_none());

        let explicit = parse_enable_body(
            &json!({"tools": ["codex", " codex ", "claude_code"]}),
            &[],
        )
        .unwrap();
        assert_eq!(explicit.tools, Some(vec!["codex".to_string(), "claude_code".to_string()]));

        let empty_explicit = parse_enable_body(
            &json!({"restorePrevious": true, "tools": []}),
            &[],
        )
        .unwrap();
        assert!(empty_explicit.restore_previous);
        assert_eq!(empty_explicit.tools, Some(Vec::new()));

        for body in [
            json!({"restorePrevious": true, "tools": ["codex"]}),
            json!({"restorePrevious": "yes"}),
            json!({"tools": "codex"}),
            json!({"tools": ["nope"]}),
            json!({"restorePrevious": true, "extra": true}),
            json!({"restore_previous": true}),
            json!([]),
        ] {
            let error = parse_enable_body(&body, &[]).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
        }
    }

    #[test]
    fn sync_body_accepts_only_optional_non_empty_tool() {
        assert!(parse_sync_body(&Value::Null).unwrap().tool.is_none());
        assert!(parse_sync_body(&json!({})).unwrap().tool.is_none());
        assert_eq!(
            parse_sync_body(&json!({"tool": " codex "})).unwrap().tool.as_deref(),
            Some("codex")
        );
        for body in [
            json!({"tool": ""}),
            json!({"tool": "   "}),
            json!({"tool": null}),
            json!({"tool": 1}),
            json!({"extra": true}),
            json!({"tool": "codex", "extra": true}),
            json!([]),
        ] {
            let error = parse_sync_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
        }
    }

    #[test]
    fn import_body_validates_aliases_sources_and_tools() {
        let request = parse_import_body(&json!({"toolKey": "codex"}), &[]).unwrap();
        assert_eq!(request.tool_key, "codex");
        assert!(request.enabled_tools.is_none());
        assert!(request.follow_cc_switch_marks.is_none());

        let snake = parse_import_body(
            &json!({
                "tool_key": "codex",
                "enabled_tools": ["codex", " codex "],
                "follow_cc_switch_marks": false
            }),
            &[],
        )
        .unwrap();
        assert_eq!(snake.enabled_tools, Some(vec!["codex".to_string()]));
        assert_eq!(snake.follow_cc_switch_marks, Some(false));

        let camel = parse_import_body(
            &json!({
                "toolKey": "codex",
                "enabledTools": ["claude_code"],
                "followCcSwitchMarks": true
            }),
            &[],
        )
        .unwrap();
        assert_eq!(camel.enabled_tools, Some(vec!["claude_code".to_string()]));
        assert_eq!(camel.follow_cc_switch_marks, Some(true));

        for synthetic in [
            "cc_switch",
            "plugin::demo",
            "antigravity_plugin::demo",
            "antigravity_wsl_mcp::Ubuntu",
        ] {
            assert!(
                parse_import_body(&json!({"toolKey": synthetic}), &[]).is_ok(),
                "{synthetic}"
            );
        }

        let custom = parse_import_body(
            &json!({"toolKey": "my_tool", "enabledTools": ["my_tool"]}),
            &[custom_mcp_tool("my_tool", "My Tool")],
        )
        .unwrap();
        assert_eq!(custom.tool_key, "my_tool");

        for body in [
            json!({}),
            json!({"toolKey": ""}),
            json!({"toolKey": "  "}),
            json!({"toolKey": 1}),
            json!({"toolKey": "codex", "tool_key": "codex"}),
            json!({"toolKey": "unknown_tool"}),
            json!({"toolKey": "codex", "enabledTools": ["nope"]}),
            json!({"toolKey": "codex", "enabledTools": "codex"}),
            json!({"toolKey": "codex", "enabled_tools": ["codex"], "enabledTools": ["codex"]}),
            json!({"toolKey": "codex", "followCcSwitchMarks": "true"}),
            json!({"toolKey": "codex", "extra": true}),
            json!(null),
            json!([]),
        ] {
            let error = parse_import_body(&body, &[]).unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
            assert_eq!(error.code, "bad_request", "body={body}");
        }
    }

    #[test]
    fn server_and_scan_configs_use_double_layer_redaction() {
        let mut value = json!({
            "id": "srv-1",
            "name": "Demo",
            "server_type": "http",
            "enabled_tools": ["codex"],
            "server_config": {
                "url": "https://user:pass@example.test/mcp",
                "bearer_token_env_var": "MY_TOKEN",
                "headers": {
                    "Authorization": "Bearer live-token",
                    "X-API-Key": "short-key",
                    "X-Key": "short-x-key",
                    "Proxy-Authorization": "Basic abc",
                    "X-Trace": "visible"
                },
                "http_headers": {
                    "X-API-Key": "another-key",
                    "X-Request-Id": "trace-1",
                    "Api-Key": "short"
                }
            }
        });
        redact_mcp_server_value(&mut value);
        let config = &value["server_config"];
        assert_eq!(config["headers"]["Authorization"], REDACTED);
        assert_eq!(config["headers"]["X-API-Key"], REDACTED);
        assert_eq!(config["headers"]["X-Key"], REDACTED);
        assert_eq!(config["headers"]["Proxy-Authorization"], REDACTED);
        assert_eq!(config["headers"]["X-Trace"], "visible");
        assert_eq!(config["http_headers"]["X-API-Key"], REDACTED);
        assert_eq!(config["http_headers"]["Api-Key"], REDACTED);
        assert_eq!(config["http_headers"]["X-Request-Id"], "trace-1");
        assert_eq!(config["bearer_token_env_var"], "MY_TOKEN");
        assert_eq!(config["url"], "https://***@example.test/mcp");
        let serialized = value.to_string();
        for secret in ["live-token", "short-key", "short-x-key", "another-key", "user:pass"] {
            assert!(!serialized.contains(secret), "'{secret}' leaked in {serialized}");
        }

        // Scan results redact each discovered `servers[].server_config`.
        let mut scan = json!({
            "total_tools_scanned": 1,
            "total_servers_found": 1,
            "servers": [{
                "name": "Discovered",
                "tool_key": "codex",
                "tool_name": "Codex",
                "server_type": "http",
                "server_config": {
                    "url": "https://example.test/mcp",
                    "headers": {"X-API-Key": "scan-secret", "X-Trace": "keep"}
                }
            }]
        });
        if let Some(servers) = scan.get_mut("servers").and_then(Value::as_array_mut) {
            for server in servers {
                if let Some(config) = server.get_mut("server_config") {
                    redact_mcp_server_config(config);
                }
            }
        }
        let scan = super::super::routes::redacted(scan);
        assert_eq!(scan["servers"][0]["server_config"]["headers"]["X-API-Key"], REDACTED);
        assert_eq!(scan["servers"][0]["server_config"]["headers"]["X-Trace"], "keep");
        assert!(!scan.to_string().contains("scan-secret"));
    }

    #[test]
    fn approval_summaries_never_include_server_config() {
        let input = CreateMcpServerInput {
            name: "Demo".to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({
                "command": "npx",
                "env": {"SECRET_TOKEN": "sk-super-secret"}
            }),
            enabled_tools: vec!["codex".to_string()],
            description: None,
            tags: vec![],
            timeout: None,
        };
        let summary = create_approval_summary(&input);
        assert!(summary.contains("Demo"));
        assert!(summary.contains("stdio"));
        assert!(summary.contains("codex"));
        assert!(!summary.contains("sk-super-secret"));
        assert!(!summary.contains("npx"));

        let server = sample_server("srv-1");
        let request = EnableRequest {
            restore_previous: true,
            tools: None,
        };
        let summary = enable_approval_summary(&server, &request);
        assert!(summary.contains("Demo"));
        assert!(!summary.contains("sk-stored-secret"));
    }

    #[test]
    fn read_only_mode_rejects_mcp_writes_with_403_read_only() {
        let read_only = ControlApiSettings {
            approval_mode: ControlApiApprovalMode::ReadOnly,
            ..ControlApiSettings::default()
        };
        for risk in [RiskLevel::L1, RiskLevel::L2] {
            let error = ensure_mcp_write_allowed(&read_only, risk).unwrap_err();
            assert_eq!(error.status, 403);
            assert_eq!(error.code, "read_only");
        }
        let defaults = ControlApiSettings::default();
        assert!(ensure_mcp_write_allowed(&defaults, RiskLevel::L1).is_ok());
        assert!(ensure_mcp_write_allowed(&defaults, RiskLevel::L2).is_ok());
        let auto = ControlApiSettings {
            approval_mode: ControlApiApprovalMode::AutoApprove,
            ..ControlApiSettings::default()
        };
        assert!(ensure_mcp_write_allowed(&auto, RiskLevel::L2).is_ok());
    }

    #[test]
    fn sync_failures_map_to_500_with_redacted_details() {
        let results = vec![
            sync_result(
                "codex",
                false,
                Some("api_key = \"sk-live-secret\""),
                Some(("srv-1", "Demo")),
            ),
            sync_result("claude_code", true, None, Some(("srv-2", "Other"))),
        ];
        let error = sync_result_response(Some("codex".to_string()), &results).unwrap_err();
        assert_eq!(error.status, 500);
        assert_eq!(error.code, "mcp_sync_failed");
        assert!(error.message.contains("Demo/codex"), "{}", error.message);

        let body = error.body();
        let serialized = body.to_string();
        assert!(!serialized.contains("sk-live-secret"), "leaked: {serialized}");
        let details = &body["error"]["details"];
        assert_eq!(details["tool"], "codex");
        assert_eq!(details["results"][0]["tool"], "codex");
        assert_eq!(details["results"][0]["server_id"], "srv-1");
        assert_eq!(details["results"][0]["server_name"], "Demo");
        assert_eq!(details["results"][0]["success"], false);
        assert_eq!(details["results"][1]["success"], true);

        let success = sync_result_response(
            None,
            &[sync_result("codex", true, None, Some(("srv-1", "Demo")))],
        )
        .unwrap();
        assert_eq!(success["tool"], Value::Null);
        assert_eq!(success["results"][0]["server_name"], "Demo");
        assert_eq!(success["results"][0]["server_id"], "srv-1");
        // Optional server fields disappear when absent (backwards compatible).
        let legacy = sync_result_response(None, &[sync_result("codex", true, None, None)]).unwrap();
        assert!(!legacy["results"][0].as_object().unwrap().contains_key("server_id"));
        assert!(!legacy["results"][0].as_object().unwrap().contains_key("server_name"));
    }

    #[test]
    fn enable_failures_map_to_500_with_redacted_details() {
        let mut server_value = json!({
            "id": "srv-1",
            "name": "Demo",
            "server_type": "http",
            "enabled_tools": ["codex"],
            "server_config": {
                "url": "https://example.test/mcp",
                "headers": {"X-API-Key": "short-hidden"}
            }
        });
        redact_mcp_server_value(&mut server_value);
        let results = vec![sync_result(
            "codex",
            false,
            Some("token: tok-secret-123456"),
            Some(("srv-1", "Demo")),
        )];
        let payload = super::super::routes::redacted(json!({
            "server": server_value,
            "previousTools": ["codex"],
            "syncResults": serde_json::to_value(&results).unwrap(),
        }));
        let error = enable_result_response("Demo", payload, &results).unwrap_err();
        assert_eq!(error.status, 500);
        assert_eq!(error.code, "mcp_sync_failed");
        assert!(error.message.contains("codex"), "{}", error.message);
        let body = error.body();
        let serialized = body.to_string();
        assert!(!serialized.contains("short-hidden"), "leaked: {serialized}");
        assert!(!serialized.contains("tok-secret-123456"), "leaked: {serialized}");
        assert_eq!(body["error"]["details"]["previousTools"][0], "codex");
        assert_eq!(body["error"]["details"]["syncResults"][0]["success"], false);

        let ok_payload = json!({
            "server": server_value,
            "previousTools": ["codex"],
            "syncResults": serde_json::to_value(&[sync_result(
                "codex",
                true,
                None,
                Some(("srv-1", "Demo")),
            )])
            .unwrap(),
        });
        let ok = enable_result_response(
            "Demo",
            ok_payload,
            &[sync_result("codex", true, None, Some(("srv-1", "Demo")))],
        )
        .unwrap();
        assert_eq!(ok["previousTools"][0], "codex");
        assert_eq!(ok["syncResults"][0]["success"], true);
    }

    #[test]
    fn empty_body_routes_accept_only_null_or_empty_object() {
        assert!(parse_empty_body(&Value::Null, "MCP server delete request").is_ok());
        assert!(parse_empty_body(&json!({}), "MCP server delete request").is_ok());
        for body in [json!({"force": true}), json!([]), json!("delete"), json!(1)] {
            let error = parse_empty_body(&body, "MCP server delete request").unwrap_err();
            assert_eq!(error.status, 400, "body={body}");
            assert_eq!(error.code, "bad_request", "body={body}");
        }
        let error = parse_empty_body(&json!({"force": true}), "MCP server delete request")
            .unwrap_err();
        assert!(error.message.contains("force"), "{}", error.message);
    }

    #[test]
    fn tool_binding_requires_enabled_server_and_known_mcp_tool() {
        let custom_tools = vec![custom_mcp_tool("my_tool", "My Tool")];
        let mut server = sample_server("srv-1");
        assert!(ensure_tool_binding_allowed(&server, "my_tool", &custom_tools).is_ok());

        let unknown = ensure_tool_binding_allowed(&server, "missing_tool", &custom_tools)
            .unwrap_err();
        assert_eq!(unknown.status, 400);
        assert!(unknown.message.contains("missing_tool"));

        server.management_enabled = false;
        let disabled = ensure_tool_binding_allowed(&server, "my_tool", &custom_tools)
            .unwrap_err();
        assert_eq!(disabled.status, 400);
        assert!(disabled.message.contains("disabled"), "{}", disabled.message);
    }

    #[test]
    fn skills_only_tools_are_rejected_before_approval() {
        // These built-ins exist in `runtime_tool_by_key` (skills-only) but are not
        // in `get_mcp_runtime_tools`; every MCP write route must reject them before
        // any desktop approval dialog opens.
        let custom_tools = vec![CustomTool {
            key: "skills_only_custom".to_string(),
            display_name: "Skills Only Custom".to_string(),
            relative_skills_dir: Some("/tmp/skills-only".to_string()),
            relative_detect_dir: None,
            force_copy: false,
            icon_url: None,
            mcp_config_path: None,
            mcp_config_format: None,
            mcp_field: None,
            created_at: 0,
        }];
        let server = sample_server("srv-1");
        for key in [
            "shared_agents",
            "trae",
            "trae_cn",
            "qclaw",
            "antigravity_global",
            "skills_only_custom",
        ] {
            let binding = ensure_tool_binding_allowed(&server, key, &custom_tools)
                .expect_err("skills-only tool must not bind to an MCP server");
            assert_eq!(binding.status, 400, "tool={key}");
            assert!(binding.message.contains(key), "tool={key}: {}", binding.message);

            let sync = ensure_mcp_sync_tool_allowed(key, &custom_tools)
                .expect_err("sync must reject skills-only tool before approval");
            assert_eq!(sync.status, 400, "tool={key}");
            assert!(sync.message.contains(key), "tool={key}: {}", sync.message);

            let import = parse_import_body(&json!({"toolKey": key}), &custom_tools)
                .expect_err("import must reject skills-only tool before approval");
            assert_eq!(import.status, 400, "tool={key}");
            assert!(import.message.contains(key), "tool={key}: {}", import.message);
        }

        // Tools that do support MCP (built-in or custom) still pass all three checks.
        // `amp` is dual-purpose (Skills + MCP), so it belongs here, not with the
        // skills-only built-ins above.
        let mcp_custom = custom_mcp_tool("custom_mcp_tool", "Custom MCP Tool");
        let mcp_tools = vec![mcp_custom];
        for key in ["codex", "claude_code", "amp", "custom_mcp_tool"] {
            assert!(ensure_tool_binding_allowed(&server, key, &mcp_tools).is_ok(), "{key}");
            assert!(ensure_mcp_sync_tool_allowed(key, &mcp_tools).is_ok(), "{key}");
            assert!(parse_import_body(&json!({"toolKey": key}), &mcp_tools).is_ok(), "{key}");
        }

        // Synthetic import sources stay accepted without a runtime tool row.
        for synthetic in [
            "cc_switch",
            "plugin::demo",
            "antigravity_plugin::demo",
            "antigravity_wsl_mcp::Ubuntu",
        ] {
            assert!(parse_import_body(&json!({"toolKey": synthetic}), &custom_tools).is_ok());
        }
    }

    #[test]
    fn empty_id_checks_cover_all_id_routes() {
        for id in ["", "   ", "\t"] {
            let error = ensure_non_empty_id(id, "MCP server ID").unwrap_err();
            assert_eq!(error.status, 400, "id={id:?}");
            assert!(error.message.contains("MCP server ID"));
        }
    }
}
