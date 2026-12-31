//! Streamable HTTP MCP server for the tools that provider plugins export.
//!
//! A plugin's `tool` hook (OpenCode's `{ tool: { name: tool({ description,
//! args, execute }) } }`) is offered to every agent through this server, so a
//! CLI that only speaks MCP can call it too. The gateway serves it at
//! [`MCP_PATH`] (and the Magpie-compatible alias [`MCP_ALIAS_PATH`]).
//!
//! The server speaks the subset of MCP the gateway needs: `initialize`,
//! `ping`, `tools/list`, `tools/call`, and notifications answered with 202.
//! Every tool call runs in the Bun host through its `tool` RPC; a tool error
//! is reported inside a normal result with `isError: true`, as MCP expects.

use std::collections::HashSet;

use serde_json::{json, Value};

use super::api_keys::runtime::AuthenticatedApiKey;
use super::api_keys::types::ApiKeyAccessScope;
use super::bun_host::PluginToolSet;
use super::search_hub::budget::{cap_fetch_response, cap_search_response, serialized_chars};
use super::search_hub::router::{
    execute_fetch, execute_search, SearchBackend, MAX_FETCH_URLS,
};
use super::search_hub::types::{
    PluginSearchConfig, PluginWebFetchRequest, PluginWebFetchResponse, PluginWebSearchRequest,
    PluginWebSearchResponse, SearchSource, MODE_FAST, SEARCH_MODES,
};
use super::search_hub::{validate_fetch_url, QueryCache};
use super::{store, PluginManagerState};

/// Where the plugin tools MCP server is served.
pub const MCP_PATH: &str = "/mcp/plugins";
/// Magpie's spelling of the same server.
pub const MCP_ALIAS_PATH: &str = "/mcp/magpie/tools";

/// The longest body the server takes: a tool's arguments may carry a file.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const PROTOCOL_VERSION: &str = "2025-03-26";
const SERVER_NAME: &str = "ai-toolbox-plugin-tools";
/// Tool calls run in the host; the MCP call waits a little longer than the
/// host's own tool deadline so the host's error wins. Ten minutes, the
/// deadline Magpie gives plugin tools.
const TOOL_TIMEOUT_MS: u64 = 600_000;
const MAX_TOOL_NAME_BYTES: usize = 64;
const MAX_PREFIX_BYTES: usize = 24;

/// One named tool: `<plugin>_<tool>` plus where it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct NamedTool {
    pub spec: String,
    /// The tool's own name as the plugin exported it.
    pub tool_name: String,
    pub description: String,
    pub parameters: Value,
    /// The MCP name clients see and call.
    pub mcp_name: String,
}

/// A package spec's own name: no scope, no version, no git ref.
fn package_name(spec: &str) -> &str {
    let bare = spec.rsplit(['/', '\\']).next().unwrap_or(spec);
    let bare = bare.split('#').next().unwrap_or(bare);
    match bare.rfind('@') {
        // The leading `@` of a scope is never a version separator.
        Some(index) if index > 0 => &bare[..index],
        _ => bare,
    }
}

/// The plugin's part of its tools' names: its short name in the characters
/// MCP clients take, at most 24 bytes.
pub fn tool_prefix(spec: &str) -> String {
    let mut name = package_name(spec);
    for kind in ["middleware-", "opencode-", "tools-", "page-", "agent-"] {
        if let Some(rest) = name.strip_prefix(kind) {
            if !rest.is_empty() {
                name = rest;
            }
            break;
        }
    }
    let name = name.strip_suffix("-auth").unwrap_or(name);

    let mut prefix = String::new();
    let mut after_separator = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            prefix.push(character);
            after_separator = false;
        } else if !after_separator {
            prefix.push('-');
            after_separator = true;
        }
    }
    let prefix = prefix.trim_matches(|character| character == '-' || character == '_');
    if prefix.is_empty() {
        "plugin".to_string()
    } else {
        // The sanitized prefix is ASCII, so slicing at 24 bytes is safe.
        prefix.chars().take(MAX_PREFIX_BYTES).collect()
    }
}

/// The tool's own name in the characters MCP clients take. Illegal runs
/// collapse to one dash, the edges are trimmed, and a name with nothing usable
/// falls back to `tool` so the MCP name always stays valid.
fn sanitize_tool_name(name: &str) -> String {
    let mut sanitized = String::new();
    let mut after_separator = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
            sanitized.push(character);
            after_separator = false;
        } else if !after_separator {
            sanitized.push('-');
            after_separator = true;
        }
    }
    let sanitized = sanitized.trim_matches(|character| character == '-' || character == '_');
    if sanitized.is_empty() {
        "tool".to_string()
    } else {
        sanitized.to_string()
    }
}

/// `text` cut to at most `max_bytes` where a character begins.
fn cut_name(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Name every tool `<plugin>_<tool>`, at most 64 bytes, with a numeric
/// suffix when two would collide.
pub fn named_tools(sets: &[PluginToolSet]) -> Vec<NamedTool> {
    let mut named = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for set in sets {
        let prefix = tool_prefix(&set.spec);
        for tool in &set.tools {
            let base = format!("{prefix}_{}", sanitize_tool_name(&tool.name));
            let mut name = cut_name(&base, MAX_TOOL_NAME_BYTES);
            let mut counter = 2;
            while seen.contains(&name) {
                let suffix = format!("_{counter}");
                name = format!(
                    "{}{}",
                    cut_name(&base, MAX_TOOL_NAME_BYTES - suffix.len()),
                    suffix
                );
                counter += 1;
            }
            seen.insert(name.clone());
            named.push(NamedTool {
                spec: set.spec.clone(),
                tool_name: tool.name.clone(),
                description: tool.description.clone(),
                parameters: tool.parameters.clone(),
                mcp_name: name,
            });
        }
    }
    named
}

fn json_headers() -> Vec<(String, String)> {
    vec![("Content-Type".to_string(), "application/json".to_string())]
}

fn json_response(status: u16, value: Value) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let body = serde_json::to_vec(&value).unwrap_or_default();
    (status, json_headers(), body)
}

fn jsonrpc_result(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn jsonrpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

/// The caller agent the `x-magpie-caller-agent` header names, if any.
fn caller_agent(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-magpie-caller-agent"))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

/// Answer one Streamable HTTP MCP request. Returns the status, headers and
/// body the gateway should relay; provider routing and token accounting never
/// run for these paths.
pub async fn handle_mcp_http_request(
    manager: &PluginManagerState,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    handle_mcp_http_request_with_key(manager, method, headers, body, None).await
}

/// Answer one Streamable HTTP MCP request for an optional authenticated API
/// key. When a key is present its tool scope limits `tools/list` and gates
/// `tools/call` before any plugin or search work runs.
pub async fn handle_mcp_http_request_with_key(
    manager: &PluginManagerState,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
    auth_key: Option<&AuthenticatedApiKey>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    if body.len() > MAX_BODY_BYTES {
        return json_response(
            413,
            jsonrpc_error(
                &Value::Null,
                -32700,
                "the request body is longer than this server takes",
            ),
        );
    }
    match method {
        "DELETE" => return (204, Vec::new(), Vec::new()),
        "POST" => {}
        _ => {
            let mut headers = json_headers();
            headers.push(("Allow".to_string(), "POST, DELETE".to_string()));
            let body = serde_json::to_vec(&jsonrpc_error(
                &Value::Null,
                -32600,
                "POST JSON-RPC messages here (MCP Streamable HTTP)",
            ))
            .unwrap_or_default();
            return (405, headers, body);
        }
    }

    let message: Value = match serde_json::from_slice(body) {
        Ok(message) => message,
        Err(_) => {
            return json_response(
                400,
                jsonrpc_error(
                    &Value::Null,
                    -32700,
                    "parse error: the body isn't a JSON-RPC message",
                ),
            )
        }
    };
    let Some(object) = message.as_object() else {
        return json_response(
            400,
            jsonrpc_error(
                &Value::Null,
                -32700,
                "parse error: the body isn't a JSON-RPC message",
            ),
        );
    };
    // A message without an id is a notification: answer it with 202 and no
    // body, as Streamable HTTP requires.
    if object.get("id").is_none_or(Value::is_null) {
        return (202, Vec::new(), Vec::new());
    }
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let Some(method_name) = object.get("method").and_then(Value::as_str) else {
        return json_response(
            200,
            jsonrpc_error(&id, -32600, "invalid request: no method"),
        );
    };
    let params = object.get("params").cloned().unwrap_or(Value::Null);

    match method_name {
        "initialize" => json_response(
            200,
            jsonrpc_result(
                &id,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }),
            ),
        ),
        "ping" => json_response(200, jsonrpc_result(&id, json!({}))),
        "tools/list" => match load_mcp_tools(manager, auth_key).await {
            Ok(tools) => json_response(
                200,
                jsonrpc_result(&id, json!({ "tools": filter_tools_for_key(tools, auth_key) })),
            ),
            Err(error) => json_response(
                200,
                jsonrpc_error(
                    &id,
                    -32603,
                    &format!("AI Toolbox couldn't load its plugins: {error}"),
                ),
            ),
        },
        "tools/call" => {
            json_response(
                200,
                handle_tools_call(manager, &id, &params, headers, auth_key).await,
            )
        }
        _ => json_response(
            200,
            jsonrpc_error(&id, -32601, &format!("method not found: {method_name}")),
        ),
    }
}

fn is_builtin_search_tool(name: &str) -> bool {
    name == "web_search" || name == "web_fetch"
}

/// A selected tool scope that names only the built-in search tools never
/// needs the Bun host to resolve plugin tool names. A plugin tool with the
/// same name still wins at call time, and both names are allowed by the key.
fn key_only_allows_builtin_search_tools(key: &AuthenticatedApiKey) -> bool {
    key.tool_scope == ApiKeyAccessScope::Selected
        && key
            .allowed_tool_names
            .iter()
            .all(|name| is_builtin_search_tool(name))
}

fn filter_tools_for_key(
    tools: Vec<Value>,
    auth_key: Option<&AuthenticatedApiKey>,
) -> Vec<Value> {
    let Some(key) = auth_key else {
        return tools;
    };
    tools
        .into_iter()
        .filter(|tool| {
            tool.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| key.allows_tool(name))
        })
        .collect()
}

/// Every tool `/mcp/plugins` currently exposes: the plugin `tool` hooks first,
/// followed by the built-in `web_search` / `web_fetch` aggregation tools when
/// at least one enabled plugin search source backs them.
async fn load_mcp_tools(
    manager: &PluginManagerState,
    auth_key: Option<&AuthenticatedApiKey>,
) -> Result<Vec<Value>, String> {
    let sets = if auth_key.is_some_and(key_only_allows_builtin_search_tools) {
        Vec::new()
    } else {
        manager.host().list_tools().await?
    };
    let existing_names: HashSet<String> = named_tools(&sets)
        .into_iter()
        .map(|tool| tool.mcp_name)
        .collect();
    let config = store::get_search_config(manager.db())?;
    let sources = super::search_hub::discover_sources(manager, &config).await?;
    let builtin = build_builtin_search_tools(&config, &sources, &existing_names);
    Ok(build_tools_list(&sets, builtin))
}

fn build_tools_list(sets: &[PluginToolSet], builtin: Vec<Value>) -> Vec<Value> {
    let mut tools: Vec<Value> = named_tools(sets)
        .into_iter()
        .map(|tool| {
            json!({
                "name": tool.mcp_name,
                "description": tool.description,
                "inputSchema": tool.parameters,
            })
        })
        .collect();
    tools.extend(builtin);
    tools
}

fn web_search_tool_definition(max_queries: usize) -> Value {
    json!({
        "name": "web_search",
        "description": format!(
            "Search the web through the enabled plugin search sources (1-{max_queries} queries per call; split larger searches into multiple calls). Modes: fast (serial fallback in source order, capped at the fast limit), balanced (default: enabled sources in parallel), full (every enabled source in parallel). Pass 'channels' (a source key like pluginId:searchId or a search id) to override the mode and use only the listed sources. Results are snippet-sized; use web_fetch for full page content."
        ),
        "inputSchema": {
            "type": "object",
            "properties": {
                "queries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": max_queries,
                    "description": format!("1-{max_queries} search queries per call.")
                },
                "mode": { "type": "string", "enum": ["fast", "balanced", "full"] },
                "channels": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional source override: a search source key (pluginId:searchId) or a search id."
                },
                "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                "no_cache": {
                    "type": "boolean",
                    "description": "Skip the query cache and force a fresh search."
                }
            },
            "required": ["queries"]
        }
    })
}

fn web_fetch_tool_definition() -> Value {
    json!({
        "name": "web_fetch",
        "description": "Fetch and extract readable content from 1-10 public http/https URLs in parallel through the enabled plugin sources that support reading pages. Specialized priority readers (such as GitHub) are tried first by default and automatically fall back to the configured fetch order when they do not handle a URL; the next source is tried when extraction fails or the content is too short.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "urls": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 10 },
                "channels": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional source order: a search source key (pluginId:searchId) or search id."
                }
            },
            "required": ["urls"]
        }
    })
}

/// Built-in tools appended after the plugin tools. A plugin tool that already
/// holds the same MCP name wins, so the server never lists a duplicate name.
fn build_builtin_search_tools(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    existing_names: &HashSet<String>,
) -> Vec<Value> {
    let mut tools = Vec::new();
    let has_search = sources
        .iter()
        .any(|source| source.enabled && source.searches);
    let has_fetch = sources.iter().any(|source| source.enabled && source.reads);
    let max_queries = config.mcp_max_queries.max(1);
    if has_search && !existing_names.contains("web_search") {
        tools.push(web_search_tool_definition(max_queries));
    }
    if has_fetch && !existing_names.contains("web_fetch") {
        tools.push(web_fetch_tool_definition());
    }
    tools
}

fn parse_mcp_queries(arguments: &Value, max_queries: usize) -> Result<Vec<String>, String> {
    let Some(raw_queries) = arguments.get("queries").and_then(Value::as_array) else {
        return Err("queries is required and must be an array of strings".to_string());
    };
    let mut queries = Vec::with_capacity(raw_queries.len());
    for item in raw_queries {
        let Some(query) = item.as_str() else {
            return Err("Every item in queries must be a string".to_string());
        };
        queries.push(query.to_string());
    }
    let max_queries = max_queries.max(1);
    if queries.is_empty() || queries.len() > max_queries {
        return Err(format!("queries must contain 1-{max_queries} items"));
    }
    if queries.iter().any(|query| query.trim().is_empty()) {
        return Err("Queries must not be blank".to_string());
    }
    if queries.iter().any(|query| query.chars().count() > 4_000) {
        return Err("A query must be at most 4000 characters".to_string());
    }
    Ok(queries)
}

fn parse_mcp_channels(arguments: &Value) -> Option<Vec<String>> {
    let items = arguments.get("channels")?.as_array()?;
    let names: Vec<String> = items
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

fn error_tool_result(id: &Value, message: &str) -> Value {
    jsonrpc_result(id, tool_result(message, true))
}

async fn handle_search_tool_call(
    manager: &PluginManagerState,
    id: &Value,
    name: &str,
    arguments: &Value,
) -> Value {
    let config = match store::get_search_config(manager.db()) {
        Ok(config) => config,
        Err(error) => {
            return error_tool_result(id, &format!("Couldn't load the web search config: {error}"))
        }
    };
    let sources = match super::search_hub::discover_sources(manager, &config).await {
        Ok(sources) => sources,
        Err(error) => return error_tool_result(id, &error),
    };
    let backend = super::search_hub::HostSearchBackend::new(manager.clone());
    let cache = manager.search_hub().cache();
    let result: Result<String, String> = if name == "web_search" {
        if !sources
            .iter()
            .any(|source| source.enabled && source.searches)
        {
            return jsonrpc_error(
                id,
                -32602,
                "unknown tool web_search: no enabled plugin search source gives it",
            );
        }
        run_web_search_tool(&config, &sources, &backend, cache, arguments)
            .await
            .map(|response| serde_json::to_string(&response).unwrap_or_default())
    } else {
        if !sources
            .iter()
            .any(|source| source.enabled && source.reads)
        {
            return jsonrpc_error(
                id,
                -32602,
                "unknown tool web_fetch: no enabled plugin search source reads pages",
            );
        }
        run_web_fetch_tool(&config, &sources, &backend, arguments)
            .await
            .map(|response| serde_json::to_string(&response).unwrap_or_default())
    };
    match result {
        Ok(payload) => jsonrpc_result(id, tool_result(&payload, false)),
        Err(error) => error_tool_result(id, &error),
    }
}

/// Validate `tools/call` arguments and run `web_search` with the MCP output
/// budget applied. Shared by the HTTP handler and unit tests.
async fn run_web_search_tool(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    backend: &dyn SearchBackend,
    cache: &QueryCache,
    arguments: &Value,
) -> Result<PluginWebSearchResponse, String> {
    let queries = parse_mcp_queries(arguments, config.mcp_max_queries)?;
    let requested_mode = match arguments.get("mode") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let mode = raw.trim().to_ascii_lowercase();
            if !SEARCH_MODES.contains(&mode.as_str()) {
                return Err(format!(
                    "Invalid mode '{raw}': expected fast, balanced or full"
                ));
            }
            Some(mode)
        }
        Some(_) => return Err("mode must be a string".to_string()),
    };
    let effective_mode = requested_mode
        .clone()
        .unwrap_or_else(|| config.default_mode.trim().to_ascii_lowercase());
    let channels = parse_mcp_channels(arguments);
    let requested_limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|limit| limit as usize);
    let fast_serial = effective_mode == MODE_FAST && channels.is_none();
    let effective_limit = match requested_limit {
        Some(limit) if fast_serial => limit.clamp(1, 100).min(config.fast_limit.max(1)),
        Some(limit) => limit.clamp(1, 100),
        None if fast_serial => config.fast_limit.max(1),
        None => config.mcp_default_limit.clamp(1, 100),
    };
    let no_cache = arguments
        .get("no_cache")
        .and_then(Value::as_bool)
        .or_else(|| arguments.get("noCache").and_then(Value::as_bool));
    let request = PluginWebSearchRequest {
        queries,
        mode: requested_mode,
        channels,
        limit: Some(effective_limit),
        no_cache,
    };
    let mut response = execute_search(config, sources, backend, cache, request).await?;
    cap_search_response(
        &mut response,
        config.mcp_max_response_chars,
        config.mcp_max_content_chars,
    );
    if serialized_chars(&response) > config.mcp_max_response_chars {
        return Err(
            "Search results exceed the MCP output budget; reduce queries or limit".to_string(),
        );
    }
    Ok(response)
}

/// Validate `tools/call` arguments and run `web_fetch` with the MCP output
/// budget applied. Shared by the HTTP handler and unit tests.
async fn run_web_fetch_tool(
    config: &PluginSearchConfig,
    sources: &[SearchSource],
    backend: &dyn SearchBackend,
    arguments: &Value,
) -> Result<PluginWebFetchResponse, String> {
    let Some(raw_urls) = arguments.get("urls").and_then(Value::as_array) else {
        return Err("urls is required and must be an array of strings".to_string());
    };
    let mut urls = Vec::with_capacity(raw_urls.len());
    for item in raw_urls {
        let Some(url) = item.as_str() else {
            return Err("Every item in urls must be a string".to_string());
        };
        urls.push(url.trim().to_string());
    }
    if urls.is_empty() || urls.len() > MAX_FETCH_URLS {
        return Err(format!("urls must contain 1-{MAX_FETCH_URLS} items"));
    }
    for url in &urls {
        validate_fetch_url(url)?;
    }
    let channels = parse_mcp_channels(arguments);
    let request = PluginWebFetchRequest { urls, channels };
    let mut response = execute_fetch(config, sources, backend, request).await?;
    cap_fetch_response(
        &mut response,
        config.mcp_max_response_chars,
        config.mcp_max_fetch_content_chars,
    );
    if serialized_chars(&response) > config.mcp_max_response_chars {
        return Err("Fetched pages exceed the MCP output budget; request fewer URLs".to_string());
    }
    Ok(response)
}

async fn handle_tools_call(
    manager: &PluginManagerState,
    id: &Value,
    params: &Value,
    headers: &[(String, String)],
    auth_key: Option<&AuthenticatedApiKey>,
) -> Value {
    let Some(name) = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
    else {
        return jsonrpc_error(id, -32602, "invalid params: tools/call needs a tool name");
    };
    if let Some(key) = auth_key {
        if !key.allows_tool(name) {
            return jsonrpc_error(
                id,
                -32602,
                &format!("tool '{name}' is not allowed for this API key"),
            );
        }
    }
    let arguments = params
        .get("arguments")
        .filter(|arguments| arguments.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let sets = match manager.host().list_tools().await {
        Ok(sets) => sets,
        Err(error) => {
            return jsonrpc_result(
                id,
                tool_result(
                    &format!("AI Toolbox couldn't load its plugins: {error}"),
                    true,
                ),
            )
        }
    };
    if let Some(tool) = named_tools(&sets)
        .into_iter()
        .find(|tool| tool.mcp_name == name)
    {
        return match manager
            .host()
            .run_tool(
                &tool.spec,
                &tool.tool_name,
                arguments,
                TOOL_TIMEOUT_MS,
                caller_agent(headers),
            )
            .await
        {
            Ok(value) => jsonrpc_result(id, tool_result_from_value(&value, false)),
            Err(error) => jsonrpc_result(id, tool_result(&error, true)),
        };
    }
    if name == "web_search" || name == "web_fetch" {
        return handle_search_tool_call(manager, id, name, &arguments).await;
    }
    jsonrpc_error(
        id,
        -32602,
        &format!("unknown tool {name}: no enabled plugin gives it"),
    )
}

/// `host.js::runTool` answers `{ text, content? }`: `content` carries the
/// multimodal MCP blocks the plugin returned (text, image, audio, resource,
/// resource_link). Older hosts and plain string results only give `text`;
/// anything else is serialized so a surprising shape still reaches the agent.
fn tool_text(value: &Value) -> String {
    if let Some(text) = value.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(text) = value.as_str() {
        return text.to_string();
    }
    value.to_string()
}

fn tool_result_from_value(value: &Value, is_error: bool) -> Value {
    if let Some(content) = value
        .get("content")
        .and_then(Value::as_array)
        .filter(|content| !content.is_empty())
    {
        return json!({
            "content": content,
            "isError": is_error,
        });
    }
    tool_result(&tool_text(value), is_error)
}

fn tool_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::bun_host::PluginToolDef;
    use crate::plugins::PluginManager;

    fn tool_set(spec: &str, names: &[&str]) -> PluginToolSet {
        PluginToolSet {
            spec: spec.to_string(),
            tools: names
                .iter()
                .map(|name| PluginToolDef {
                    name: name.to_string(),
                    description: format!("{name} tool"),
                    parameters: json!({ "type": "object", "properties": {} }),
                })
                .collect(),
            reads_skills: false,
        }
    }

    fn test_manager() -> (tempfile::TempDir, PluginManagerState) {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, root.path().to_path_buf());
        (root, manager)
    }

    #[test]
    fn tool_names_use_the_plugins_short_name() {
        assert_eq!(tool_prefix("@scope/weather"), "weather");
        assert_eq!(tool_prefix("@scope/weather@1.2.3"), "weather");
        assert_eq!(tool_prefix("weather@1.2.3"), "weather");
        assert_eq!(tool_prefix("github:owner/weather#main"), "weather");
        assert_eq!(tool_prefix("opencode-weather-tools"), "weather-tools");
        assert_eq!(tool_prefix("tools-page-agent-auth"), "page-agent");
        assert_eq!(tool_prefix("C:\\plugins\\demo\\pkg"), "pkg");
        // Every illegal run becomes one dash, and the edges are trimmed.
        assert_eq!(tool_prefix("weird!!  plugin"), "weird-plugin");
        assert_eq!(tool_prefix("@!@"), "plugin");
        assert_eq!(tool_prefix(""), "plugin");
        assert!(tool_prefix(&"a".repeat(40)).len() <= MAX_PREFIX_BYTES);

        let named = named_tools(&[tool_set("opencode-weather-tools", &["forecast"])]);
        assert_eq!(named[0].mcp_name, "weather-tools_forecast");
        assert_eq!(named[0].tool_name, "forecast");
    }

    #[test]
    fn tool_names_are_cut_to_64_bytes_at_a_character_boundary() {
        let long_tool = "a".repeat(60);
        let named = named_tools(&[tool_set("demo", &[&long_tool])]);
        assert_eq!(named[0].mcp_name.len(), MAX_TOOL_NAME_BYTES);

        // Multi-byte characters must never be split by the byte cap.
        let unicode_name = "工具名称".repeat(20);
        let cut = cut_name(&unicode_name, MAX_TOOL_NAME_BYTES);
        assert!(cut.len() <= MAX_TOOL_NAME_BYTES);
        assert!(cut.is_char_boundary(cut.len()));

        // A name with no ASCII-safe characters still yields a valid MCP name.
        let named = named_tools(&[tool_set("demo", &[&unicode_name])]);
        assert_eq!(named[0].mcp_name, "demo_tool");
        assert_eq!(named[0].tool_name, unicode_name);
    }

    #[test]
    fn unsafe_tool_names_are_sanitized_into_mcp_names() {
        let named = named_tools(&[tool_set("demo", &["read file", "path/to", "!!!"])]);
        assert_eq!(
            named
                .iter()
                .map(|tool| tool.mcp_name.as_str())
                .collect::<Vec<_>>(),
            vec!["demo_read-file", "demo_path-to", "demo_tool"]
        );
        // The original names stay untouched for the host-side tool call.
        assert_eq!(named[0].tool_name, "read file");
        assert_eq!(named[1].tool_name, "path/to");
    }

    #[test]
    fn duplicate_tool_names_get_a_numeric_suffix() {
        let named = named_tools(&[
            tool_set("demo", &["run"]),
            tool_set("demo", &["run", "run"]),
        ]);
        assert_eq!(
            named
                .iter()
                .map(|tool| tool.mcp_name.as_str())
                .collect::<Vec<_>>(),
            vec!["demo_run", "demo_run_2", "demo_run_3"]
        );
    }

    #[test]
    fn tool_results_keep_multimodal_content_and_fall_back_to_text() {
        assert_eq!(TOOL_TIMEOUT_MS, 600_000);

        let multimodal = json!({
            "text": "caption",
            "content": [
                { "type": "text", "text": "caption" },
                { "type": "image", "data": "aGVsbG8=", "mimeType": "image/png" }
            ]
        });
        let result = tool_result_from_value(&multimodal, false);
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"].as_array().unwrap().len(), 2);
        assert_eq!(result["content"][1]["type"], "image");
        assert_eq!(result["content"][1]["mimeType"], "image/png");

        let plain = json!({ "text": "hello" });
        assert_eq!(
            tool_result_from_value(&plain, false),
            json!({ "content": [{ "type": "text", "text": "hello" }], "isError": false })
        );
        assert_eq!(
            tool_result_from_value(&json!("raw string"), true),
            json!({ "content": [{ "type": "text", "text": "raw string" }], "isError": true })
        );
        // An empty content list falls back to the text field.
        let empty_content = json!({ "text": "only text", "content": [] });
        assert_eq!(
            tool_result_from_value(&empty_content, false)["content"][0]["text"],
            "only text"
        );
    }

    #[tokio::test]
    async fn initialize_and_ping_follow_the_mcp_contract() {
        let (_root, manager) = test_manager();
        let (status, headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert!(headers
            .iter()
            .any(|(name, value)| name == "Content-Type" && value == "application/json"));
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["id"], 1);
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(reply["result"]["capabilities"]["tools"], json!({}));
        assert_eq!(reply["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(
            reply["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );

        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"], json!({}));
    }

    #[tokio::test]
    async fn notifications_are_accepted_with_no_body() {
        let (_root, manager) = test_manager();
        let (status, headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await;
        assert_eq!(status, 202);
        assert!(headers.is_empty());
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn tools_lists_no_tools_without_a_provider_plugin() {
        let (_root, manager) = test_manager();
        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"]["tools"], json!([]));
    }

    #[tokio::test]
    async fn calling_an_unknown_tool_is_invalid_params() {
        let (_root, manager) = test_manager();
        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"missing","arguments":{}}}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing"));

        // A call without a name is refused the same way.
        let (_status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"arguments":{}}}"#,
        )
        .await;
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn unknown_methods_and_bad_bodies_are_jsonrpc_errors() {
        let (_root, manager) = test_manager();
        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":6,"method":"bogus"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32601);

        let (status, _headers, body) =
            handle_mcp_http_request(&manager, "POST", &[], b"not json").await;
        assert_eq!(status, 400);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32700);
    }

    #[tokio::test]
    async fn http_method_and_size_limits_are_enforced() {
        let (_root, manager) = test_manager();

        let (status, headers, _body) = handle_mcp_http_request(&manager, "DELETE", &[], b"").await;
        assert_eq!(status, 204);
        assert!(headers.is_empty());

        let (status, headers, body) = handle_mcp_http_request(&manager, "GET", &[], b"").await;
        assert_eq!(status, 405);
        assert!(headers
            .iter()
            .any(|(name, value)| name == "Allow" && value == "POST, DELETE"));
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32600);

        let oversized = vec![b'a'; MAX_BODY_BYTES + 1];
        let (status, _headers, body) =
            handle_mcp_http_request(&manager, "POST", &[], &oversized).await;
        assert_eq!(status, 413);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32700);
    }

    #[tokio::test]
    async fn listing_tools_never_starts_bun_without_a_provider_plugin() {
        let (_root, manager) = test_manager();
        assert!(manager.host().list_tools().await.unwrap().is_empty());
        assert!(!manager.host().status().await.running);
    }

    // ---- built-in web_search / web_fetch MCP tools --------------------------

    use std::net::IpAddr;
    use std::sync::Mutex;
    use std::time::Duration;

    use crate::plugins::search_hub::budget::serialized_chars;
    use crate::plugins::search_hub::types::{all_search_modes, ReadPage, SearchPage};

    fn public_test_ip() -> IpAddr {
        IpAddr::from([93, 184, 216, 34])
    }

    struct StubBackend {
        pages: Vec<SearchPage>,
        read_content: String,
        resolved_ips: Vec<IpAddr>,
        search_calls: Mutex<Vec<(String, usize)>>,
        read_calls: Mutex<Vec<String>>,
    }

    impl StubBackend {
        fn search(pages: Vec<SearchPage>) -> Self {
            Self {
                pages,
                read_content: "x".repeat(500),
                resolved_ips: vec![public_test_ip()],
                search_calls: Mutex::new(Vec::new()),
                read_calls: Mutex::new(Vec::new()),
            }
        }

        fn reader(content: &str) -> Self {
            Self {
                pages: Vec::new(),
                read_content: content.to_string(),
                resolved_ips: vec![public_test_ip()],
                search_calls: Mutex::new(Vec::new()),
                read_calls: Mutex::new(Vec::new()),
            }
        }

        fn with_resolved_ips(mut self, ips: Vec<IpAddr>) -> Self {
            self.resolved_ips = ips;
            self
        }

        fn search_calls(&self) -> Vec<(String, usize)> {
            self.search_calls.lock().unwrap().clone()
        }

        fn read_calls(&self) -> Vec<String> {
            self.read_calls.lock().unwrap().clone()
        }
    }

    impl SearchBackend for StubBackend {
        fn search<'a>(
            &'a self,
            _source: &'a SearchSource,
            query: &'a str,
            limit: usize,
            _timeout: Duration,
        ) -> crate::plugins::search_hub::SearchBackendFuture<
            'a,
            Result<Vec<SearchPage>, String>,
        > {
            Box::pin(async move {
                self.search_calls
                    .lock()
                    .unwrap()
                    .push((query.to_string(), limit));
                Ok(self.pages.clone())
            })
        }

        fn read<'a>(
            &'a self,
            _source: &'a SearchSource,
            url: &'a str,
            _timeout: Duration,
        ) -> crate::plugins::search_hub::SearchBackendFuture<
            'a,
            Result<ReadPage, String>,
        > {
            Box::pin(async move {
                self.read_calls.lock().unwrap().push(url.to_string());
                Ok(ReadPage {
                    title: "Stub".to_string(),
                    url: url.to_string(),
                    content: self.read_content.clone(),
                })
            })
        }

        fn resolve_host<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> crate::plugins::search_hub::SearchBackendFuture<'a, Result<Vec<IpAddr>, String>> {
            let resolved_ips = self.resolved_ips.clone();
            Box::pin(async move { Ok(resolved_ips) })
        }
    }

    fn search_source(key: &str, reads: bool) -> SearchSource {
        let (plugin_id, search_id) = key.split_once(':').unwrap();
        SearchSource {
            plugin_spec: format!("pkg-{plugin_id}"),
            plugin_id: plugin_id.to_string(),
            plugin_name: plugin_id.to_string(),
            search_id: search_id.to_string(),
            name: search_id.to_string(),
            description: String::new(),
            reads,
            searches: true,
            read_priority: false,
            key_optional: false,
            no_key: false,
            need_url: false,
            keys_url: String::new(),
            provider_id: String::new(),
            source_key: key.to_string(),
            enabled: true,
            fallback_only: false,
            order: 0,
            timeout_secs: 15,
            modes: all_search_modes(),
        }
    }

    fn test_page(index: usize, content: String) -> SearchPage {
        SearchPage {
            title: format!("title {index}"),
            url: format!("https://example.com/{index}"),
            content,
            published_at: None,
        }
    }

    #[test]
    fn builtin_search_tools_follow_enabled_sources_and_avoid_name_conflicts() {
        let config = PluginSearchConfig {
            mcp_max_queries: 5,
            ..PluginSearchConfig::default()
        };
        let existing = HashSet::new();

        let search_only = vec![search_source("demo:web", false)];
        let tools = build_builtin_search_tools(&config, &search_only, &existing);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "web_search");
        let description = tools[0]["description"].as_str().unwrap();
        assert!(description.contains("1-5 queries per call"));
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["queries"]["maxItems"],
            5
        );
        assert!(tools[0]["inputSchema"]["properties"]["queries"]["description"]
            .as_str()
            .unwrap()
            .contains("1-5"));

        let search_and_reader = vec![search_source("demo:web", true)];
        let tools = build_builtin_search_tools(&config, &search_and_reader, &existing);
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["web_search", "web_fetch"]
        );
        assert_eq!(
            tools[1]["inputSchema"]["properties"]["urls"]["maxItems"],
            10
        );
        let fetch_description = tools[1]["description"].as_str().unwrap();
        assert!(fetch_description.contains("priority readers"));
        assert!(fetch_description.contains("fetch order"));

        // A disabled source exposes neither tool.
        let mut disabled = search_source("demo:web", true);
        disabled.enabled = false;
        assert!(build_builtin_search_tools(&config, &[disabled], &existing).is_empty());

        // A read-only source (no execute hook) exposes only web_fetch.
        let mut read_only = search_source("demo:reader", true);
        read_only.searches = false;
        let tools = build_builtin_search_tools(&config, &[read_only], &existing);
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["web_fetch"]
        );

        // A plugin tool already named web_search wins; only web_fetch is added.
        let mut existing = HashSet::new();
        existing.insert("web_search".to_string());
        let tools = build_builtin_search_tools(&config, &search_and_reader, &existing);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "web_fetch");

        let mut existing = HashSet::new();
        existing.insert("web_search".to_string());
        existing.insert("web_fetch".to_string());
        assert!(build_builtin_search_tools(&config, &search_and_reader, &existing).is_empty());
    }

    #[test]
    fn tools_list_appends_builtin_tools_after_plugin_tools() {
        let sets = vec![tool_set("demo", &["search"])];
        let builtin = vec![json!({ "name": "web_search", "description": "d", "inputSchema": {} })];
        let tools = build_tools_list(&sets, builtin);
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["demo_search", "web_search"]);
    }

    #[tokio::test]
    async fn web_search_tool_applies_mcp_defaults_and_fast_limits() {
        let mut config = PluginSearchConfig {
            mcp_max_queries: 2,
            mcp_default_limit: 8,
            fast_limit: 10,
            default_mode: "balanced".to_string(),
            ..PluginSearchConfig::default()
        };
        config.cache_enabled = false;
        let sources = vec![search_source("demo:web", false)];
        let backend = StubBackend::search(vec![test_page(0, "body".to_string())]);
        let cache = QueryCache::new();

        run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"] }),
        )
        .await
        .unwrap();
        assert_eq!(backend.search_calls()[0].1, 8, "balanced uses mcpDefaultLimit");

        run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"], "mode": "fast" }),
        )
        .await
        .unwrap();
        assert_eq!(
            backend.search_calls()[1].1,
            10,
            "fast serial defaults to router fastLimit"
        );

        run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"], "mode": "fast", "limit": 50 }),
        )
        .await
        .unwrap();
        assert_eq!(backend.search_calls()[2].1, 10, "fast serial caps limit");

        run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({
                "queries": ["rust"],
                "mode": "fast",
                "limit": 50,
                "channels": ["demo:web"]
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            backend.search_calls()[3].1,
            50,
            "explicit channels override the fast serial cap"
        );
    }

    #[tokio::test]
    async fn web_search_tool_rejects_bad_arguments() {
        let config = PluginSearchConfig {
            mcp_max_queries: 2,
            ..PluginSearchConfig::default()
        };
        let sources = vec![search_source("demo:web", false)];
        let backend = StubBackend::search(Vec::new());
        let cache = QueryCache::new();

        let missing = run_web_search_tool(&config, &sources, &backend, &cache, &json!({}))
            .await
            .unwrap_err();
        assert!(missing.contains("queries is required"));

        let non_string = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["ok", 123] }),
        )
        .await
        .unwrap_err();
        assert!(non_string.contains("must be a string"));

        let too_many = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["a", "b", "c"] }),
        )
        .await
        .unwrap_err();
        assert!(too_many.contains("1-2"));

        let empty = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": [] }),
        )
        .await
        .unwrap_err();
        assert!(empty.contains("1-2"));

        let blank = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["   "] }),
        )
        .await
        .unwrap_err();
        assert!(blank.contains("blank"));

        let too_long = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["q".repeat(4_001)] }),
        )
        .await
        .unwrap_err();
        assert!(too_long.contains("4000"));

        let bad_mode = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"], "mode": "turbo" }),
        )
        .await
        .unwrap_err();
        assert!(bad_mode.contains("Invalid mode"));

        let non_string_mode = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"], "mode": 1 }),
        )
        .await
        .unwrap_err();
        assert!(non_string_mode.contains("mode must be a string"));

        assert!(backend.search_calls().is_empty());
    }

    #[tokio::test]
    async fn web_search_tool_applies_budget_and_utf8_safe_truncation() {
        let config = PluginSearchConfig {
            mcp_max_response_chars: 1_000,
            mcp_max_content_chars: 100,
            ..PluginSearchConfig::default()
        };
        let sources = vec![search_source("demo:web", false)];
        let pages: Vec<SearchPage> = (0..8)
            .map(|index| test_page(index, "中".repeat(500)))
            .collect();
        let backend = StubBackend::search(pages);
        let cache = QueryCache::new();

        let response = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"] }),
        )
        .await
        .unwrap();
        let query = &response.queries[0];
        assert!(query.truncated);
        assert!(query.omitted_results > 0);
        assert!(serialized_chars(&response) <= config.mcp_max_response_chars);
        assert_eq!(query.results[0].content.chars().count(), 100);
        assert!(query
            .results
            .iter()
            .all(|hit| hit.content.chars().count() <= 100));
        let value = serde_json::to_value(&response).unwrap();
        assert_eq!(value["queries"][0]["truncated"], true);
        assert!(value["queries"][0]["omittedResults"].as_u64().unwrap() >= 1);

        // A budget smaller than the response skeleton cannot be satisfied.
        let tiny = PluginSearchConfig {
            mcp_max_response_chars: 10,
            ..config.clone()
        };
        let error = run_web_search_tool(
            &tiny,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"] }),
        )
        .await
        .unwrap_err();
        assert!(error.contains("exceed the MCP output budget"));
    }

    #[tokio::test]
    async fn web_search_tool_shares_the_query_cache_and_honors_no_cache() {
        let config = PluginSearchConfig {
            mcp_max_response_chars: 50_000,
            ..PluginSearchConfig::default()
        };
        let sources = vec![search_source("demo:web", false)];
        let backend = StubBackend::search(vec![test_page(0, "body".to_string())]);
        let cache = QueryCache::new();
        let arguments = json!({ "queries": ["rust"] });

        let first = run_web_search_tool(&config, &sources, &backend, &cache, &arguments)
            .await
            .unwrap();
        assert!(!first.queries[0].cached);
        let second = run_web_search_tool(&config, &sources, &backend, &cache, &arguments)
            .await
            .unwrap();
        assert!(second.queries[0].cached);
        assert_eq!(backend.search_calls().len(), 1);

        let forced = run_web_search_tool(
            &config,
            &sources,
            &backend,
            &cache,
            &json!({ "queries": ["rust"], "no_cache": true }),
        )
        .await
        .unwrap();
        assert!(!forced.queries[0].cached);
        assert_eq!(backend.search_calls().len(), 2);
        assert_eq!(cache.len(), 1);
    }

    #[tokio::test]
    async fn web_fetch_tool_validates_urls_and_applies_the_shared_budget() {
        let config = PluginSearchConfig {
            mcp_max_response_chars: 50_000,
            mcp_max_fetch_content_chars: 10_000,
            ..PluginSearchConfig::default()
        };
        let sources = vec![search_source("demo:reader", true)];

        let backend = StubBackend::reader(&"页".repeat(20_000));
        for bad in [
            json!({}),
            json!({ "urls": [] }),
            json!({ "urls": ["ftp://example.com/a"] }),
            json!({ "urls": ["https://ok.example.com", 5] }),
            json!({ "urls": (0..11).map(|i| format!("https://example.com/{i}")).collect::<Vec<_>>() }),
        ] {
            assert!(run_web_fetch_tool(&config, &sources, &backend, &bad)
                .await
                .is_err());
        }

        // Two pages: each keeps the full 10_000 char per-page cap.
        let response = run_web_fetch_tool(
            &config,
            &sources,
            &backend,
            &json!({ "urls": ["https://example.com/a", "https://example.com/b"] }),
        )
        .await
        .unwrap();
        assert_eq!(response.pages.len(), 2);
        assert!(response.truncated);
        assert_eq!(response.omitted_pages, 0);
        assert!(response.pages.iter().all(|page| {
            page.truncated && page.content.chars().count() == 10_000 && page.error.is_none()
        }));
        assert!(serialized_chars(&response) <= config.mcp_max_response_chars);
        assert_eq!(backend.read_calls().len(), 2);

        // Ten pages split the budget fair-share style (4700 chars each); all
        // ten still fit inside the 50K character total.
        let ten_urls: Vec<String> = (0..10)
            .map(|index| format!("https://example.com/{index}"))
            .collect();
        let response = run_web_fetch_tool(
            &config,
            &sources,
            &backend,
            &json!({ "urls": ten_urls }),
        )
        .await
        .unwrap();
        assert!(response.truncated);
        assert_eq!(response.omitted_pages, 0);
        assert_eq!(response.pages.len(), 10);
        assert!(response
            .pages
            .iter()
            .all(|page| page.content.chars().count() == 4_700 && page.truncated));
        assert!(serialized_chars(&response) <= config.mcp_max_response_chars);

        // A tighter total budget drops trailing pages and counts them.
        let tight = PluginSearchConfig {
            mcp_max_response_chars: 10_000,
            mcp_max_fetch_content_chars: 10_000,
            ..PluginSearchConfig::default()
        };
        let response = run_web_fetch_tool(
            &tight,
            &sources,
            &backend,
            &json!({ "urls": ten_urls }),
        )
        .await
        .unwrap();
        assert!(response.truncated);
        assert!(response.omitted_pages > 0);
        assert!(response.pages.len() < 10);
        assert_eq!(response.pages.len() + response.omitted_pages, 10);
        assert!(response
            .pages
            .iter()
            .all(|page| page.content.chars().count() <= 2_000));
        assert!(serialized_chars(&response) <= tight.mcp_max_response_chars);
        let value = serde_json::to_value(&response).unwrap();
        assert!(value["omittedPages"].as_u64().unwrap() >= 1);
    }

    #[tokio::test]
    async fn web_fetch_tool_returns_untruncated_pages_when_they_fit() {
        let config = PluginSearchConfig {
            mcp_max_response_chars: 50_000,
            mcp_max_fetch_content_chars: 10_000,
            ..PluginSearchConfig::default()
        };
        let sources = vec![search_source("demo:reader", true)];
        let backend = StubBackend::reader(&"ok".repeat(200));
        let response = run_web_fetch_tool(
            &config,
            &sources,
            &backend,
            &json!({ "urls": ["https://example.com/a"] }),
        )
        .await
        .unwrap();
        assert_eq!(response.pages[0].channel, "demo:reader");
        assert!(!response.pages[0].truncated);
        assert!(response.pages[0].error.is_none());
        assert!(!response.truncated);
    }

    #[tokio::test]
    async fn web_search_is_unknown_without_enabled_search_sources() {
        let (_root, manager) = test_manager();
        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"web_search","arguments":{"queries":["rust"]}}}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert!(reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("web_search"));
        assert!(manager.host().status().await.running == false);

        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":10,"method":"tools/list"}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"]["tools"], json!([]));
        assert!(!manager.host().status().await.running);
    }

    #[tokio::test]
    async fn web_fetch_tool_reads_through_reader_sources_and_uses_channels() {
        let config = PluginSearchConfig::default();
        let reader_source = search_source("demo:reader", true);
        let search_only = search_source("demo:web", false);
        let backend = StubBackend::reader(&"content ".repeat(50));
        let response = run_web_fetch_tool(
            &config,
            &[search_only, reader_source],
            &backend,
            &json!({ "urls": ["https://example.com/a"], "channels": ["demo:reader"] }),
        )
        .await
        .unwrap();
        assert_eq!(response.pages.len(), 1);
        assert_eq!(response.pages[0].channel, "demo:reader");
        assert_eq!(backend.read_calls(), vec!["https://example.com/a"]);
    }

    #[tokio::test]
    async fn web_fetch_tool_rejects_private_and_dns_blocked_urls_without_reading() {
        let config = PluginSearchConfig::default();
        let sources = vec![search_source("demo:reader", true)];

        let backend = StubBackend::reader(&"ok".repeat(200));
        for url in [
            "http://127.0.0.1/secret",
            "http://10.0.0.1/secret",
            "http://169.254.169.254/latest/meta-data/",
            "http://localhost/secret",
            "http://service.internal/secret",
            "https://user:pass@example.com/secret",
            "http://[::1]/secret",
            "http://[64:ff9b::127.0.0.1]/secret",
        ] {
            let error = run_web_fetch_tool(&config, &sources, &backend, &json!({ "urls": [url] }))
                .await
                .unwrap_err();
            assert!(!error.is_empty(), "{url} should be rejected");
        }
        assert!(backend.read_calls().is_empty());

        // A public-looking hostname that resolves to a private address is
        // blocked by the asynchronous DNS guard before any reader hook runs.
        let private_dns = StubBackend::reader(&"ok".repeat(200))
            .with_resolved_ips(vec![IpAddr::from([10, 0, 0, 8])]);
        let error = run_web_fetch_tool(
            &config,
            &sources,
            &private_dns,
            &json!({ "urls": ["https://intranet.example.com/page"] }),
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("non-public") || error.contains("Blocked"),
            "{error}"
        );
        assert!(private_dns.read_calls().is_empty());
    }

    // ---- API key tool scope enforcement ------------------------------------

    fn test_auth_key(scope: ApiKeyAccessScope, tools: &[&str]) -> AuthenticatedApiKey {
        AuthenticatedApiKey {
            id: "key-1".to_string(),
            name: "Scoped".to_string(),
            enabled: true,
            channel_scope: ApiKeyAccessScope::All,
            allowed_channel_ids: HashSet::new(),
            tool_scope: scope,
            allowed_tool_names: tools.iter().map(|name| name.to_string()).collect(),
            allowed_ips: crate::plugins::api_keys::IpAllowlist::default(),
            rate_limit: None,
            max_total_cost_usd: None,
            max_total_requests: None,
            expires_at: None,
            allowed_models: Vec::new(),
        }
    }

    #[test]
    fn filter_tools_for_key_respects_all_selected_and_none_scopes() {
        let tools = vec![
            json!({ "name": "demo_secret", "description": "d", "inputSchema": {} }),
            json!({ "name": "web_search", "description": "s", "inputSchema": {} }),
            json!({ "name": "web_fetch", "description": "f", "inputSchema": {} }),
        ];
        let names = |tools: Vec<Value>| -> Vec<String> {
            tools
                .iter()
                .map(|tool| tool["name"].as_str().unwrap().to_string())
                .collect()
        };

        assert_eq!(
            names(filter_tools_for_key(tools.clone(), None)),
            vec!["demo_secret", "web_search", "web_fetch"]
        );
        let all = test_auth_key(ApiKeyAccessScope::All, &[]);
        assert_eq!(
            names(filter_tools_for_key(tools.clone(), Some(&all))),
            vec!["demo_secret", "web_search", "web_fetch"]
        );
        let selected = test_auth_key(ApiKeyAccessScope::Selected, &["web_search", "web_fetch"]);
        assert_eq!(
            names(filter_tools_for_key(tools.clone(), Some(&selected))),
            vec!["web_search", "web_fetch"]
        );
        let none = test_auth_key(ApiKeyAccessScope::None, &["web_search"]);
        assert!(filter_tools_for_key(tools, Some(&none)).is_empty());
    }

    #[tokio::test]
    async fn search_only_key_lists_tools_without_starting_bun() {
        let (_root, manager) = test_manager();
        let key = test_auth_key(ApiKeyAccessScope::Selected, &["web_search", "web_fetch"]);
        let (status, _headers, body) = handle_mcp_http_request_with_key(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":11,"method":"tools/list"}"#,
            Some(&key),
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        // No enabled search sources exist in this test manager, so the
        // filtered built-in list is empty and the Bun host stays stopped.
        assert_eq!(reply["result"]["tools"], json!([]));
        assert!(!manager.host().status().await.running);
    }

    #[tokio::test]
    async fn tools_call_checks_tool_scope_before_touching_the_host() {
        let (_root, manager) = test_manager();
        let key = test_auth_key(ApiKeyAccessScope::Selected, &["web_search"]);

        let (status, _headers, body) = handle_mcp_http_request_with_key(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"demo_secret","arguments":{}}}"#,
            Some(&key),
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert_eq!(
            reply["error"]["message"],
            "tool 'demo_secret' is not allowed for this API key"
        );
        assert!(
            !manager.host().status().await.running,
            "an unauthorized tool call must never start Bun"
        );

        // The allowed built-in tool passes the scope gate; without enabled
        // search sources it reaches the normal unknown-tool path instead.
        let (status, _headers, body) = handle_mcp_http_request_with_key(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"web_search","arguments":{"queries":["rust"]}}}"#,
            Some(&key),
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32602);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("no enabled plugin search source"),
            "{reply}"
        );
        assert!(!manager.host().status().await.running);
    }
}
