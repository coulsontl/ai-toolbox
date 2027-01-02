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
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::api_keys::runtime::AuthenticatedApiKey;
use super::api_keys::types::ApiKeyAccessScope;
use super::bun_host::PluginToolSet;
use super::paths::PluginPaths;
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
/// Maximum number of MCP tool call summaries kept on disk per tool.
pub const MAX_TOOL_CALL_LOGS_PER_TOOL: usize = 100;
/// Default number of log entries returned by a query.
pub const DEFAULT_TOOL_CALL_LOG_QUERY_LIMIT: usize = 500;
/// Upper bound accepted for a log query's `limit`.
pub const MAX_TOOL_CALL_LOG_QUERY_LIMIT: usize = 1_000;
const MAX_TOOL_CALL_SUMMARY_CHARS: usize = 240;
const MAX_TOOL_CALL_ERROR_CHARS: usize = 300;
const MAX_ARGUMENT_VALUE_CHARS: usize = 60;

/// One recorded MCP `tools/call` summary. Entries are persisted as JSONL lines
/// under `<app_data>/logs/tool-call-logs/`, one file per tool, so nothing
/// stays resident in memory and the newest 100 calls survive a restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolCallLogEntry {
    /// Cross-restart unique, lexicographically ordered id
    /// (`{unix_ms:013}-{seq:06}`).
    pub id: String,
    /// UTC RFC3339 timestamp.
    pub at: String,
    pub tool_name: String,
    /// `"success"` or `"error"`.
    pub outcome: String,
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

static TOOL_CALL_LOG_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static TOOL_LOG_TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// Serializes tool-log file writes, trims and clears. No log data is cached
/// in memory; this lock only guards the read-modify-replace cycle.
static TOOL_CALL_LOG_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn next_tool_call_log_id() -> String {
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let sequence = TOOL_CALL_LOG_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{unix_ms:013}-{sequence:06}")
}

fn lock_tool_call_logs() -> std::sync::MutexGuard<'static, ()> {
    TOOL_CALL_LOG_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Valid, non-empty lines currently stored in `path`; a missing file is empty
/// and a single corrupted line is skipped instead of failing the whole read.
fn read_valid_tool_log_lines(path: &Path) -> Result<Vec<String>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Failed to read {}: {error}", path.display())),
    };
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| serde_json::from_str::<PluginToolCallLogEntry>(line).is_ok())
        .map(str::to_string)
        .collect())
}

/// Replace `target` with the fully written `temporary` file.
fn replace_tool_log_file(temporary: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(temporary, target) {
        Ok(()) => Ok(()),
        Err(error) => {
            // Windows refuses to replace a file another handle has open
            // (sharing violation 32); retry briefly before falling back.
            if cfg!(windows) && error.raw_os_error() == Some(32) {
                for _ in 0..2 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    if fs::rename(temporary, target).is_ok() {
                        return Ok(());
                    }
                }
            }
            // Some Windows filesystems refuse to rename over an existing
            // target; remove it first and retry the rename.
            if target.exists() {
                fs::remove_file(target)?;
                fs::rename(temporary, target)
            } else {
                Err(error)
            }
        }
    }
}

fn write_tool_log_atomic(path: &Path, contents: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("'{}' has no parent folder", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    let sequence = TOOL_LOG_TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".tool-log-{}-{sequence}.tmp", std::process::id()));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temporary);
        return Err(format!("Failed to write {}: {error}", temporary.display()));
    }
    if let Err(error) = replace_tool_log_file(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(format!("Failed to replace {}: {error}", path.display()));
    }
    Ok(())
}

/// Append one MCP tool call summary to its per-tool JSONL file, keeping only
/// the newest [`MAX_TOOL_CALL_LOGS_PER_TOOL`] valid lines on disk.
pub fn append_tool_call_log(
    paths: &PluginPaths,
    mut entry: PluginToolCallLogEntry,
) -> Result<(), String> {
    let tool_name = entry.tool_name.trim().to_string();
    if tool_name.is_empty() {
        return Ok(());
    }
    entry.tool_name = tool_name;
    if entry.id.trim().is_empty() {
        entry.id = next_tool_call_log_id();
    }

    let _guard = lock_tool_call_logs();
    let dir = paths.tool_call_logs_dir();
    fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create {}: {error}", dir.display()))?;
    let path = paths.tool_call_log_path(&entry.tool_name);
    let mut lines = read_valid_tool_log_lines(&path)?;
    let line = serde_json::to_string(&entry)
        .map_err(|error| format!("Failed to encode a tool call log: {error}"))?;
    lines.push(line);
    if lines.len() > MAX_TOOL_CALL_LOGS_PER_TOOL {
        let excess = lines.len() - MAX_TOOL_CALL_LOGS_PER_TOOL;
        lines.drain(..excess);
    }
    let mut contents = lines.join("\n");
    contents.push('\n');
    write_tool_log_atomic(&path, &contents)
}

fn tool_call_log_jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("jsonl"))
        .collect()
}

fn read_tool_call_log_file(path: &Path, output: &mut Vec<PluginToolCallLogEntry>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            log::warn!("Failed to read tool call log {}: {error}", path.display());
            return;
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<PluginToolCallLogEntry>(line) {
            output.push(entry);
        }
    }
}

/// Read persisted MCP tool call summaries newest-first, optionally restricted
/// to one tool. `limit == 0` returns nothing; larger limits are capped at
/// [`MAX_TOOL_CALL_LOG_QUERY_LIMIT`].
pub fn list_tool_call_logs(
    paths: &PluginPaths,
    limit: usize,
    tool_name: Option<&str>,
) -> Result<Vec<PluginToolCallLogEntry>, String> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let limit = limit.min(MAX_TOOL_CALL_LOG_QUERY_LIMIT);
    let mut entries = Vec::new();
    let tool_name = tool_name.map(str::trim).filter(|name| !name.is_empty());
    match tool_name {
        Some(name) => read_tool_call_log_file(&paths.tool_call_log_path(name), &mut entries),
        None => {
            for path in tool_call_log_jsonl_files(&paths.tool_call_logs_dir()) {
                read_tool_call_log_file(&path, &mut entries);
            }
        }
    }
    entries.sort_by(|left, right| right.at.cmp(&left.at).then_with(|| right.id.cmp(&left.id)));
    entries.truncate(limit);
    Ok(entries)
}

/// Delete persisted MCP tool call logs: one tool's file, or every `.jsonl`
/// and leftover `.tmp` file in the log directory.
pub fn clear_tool_call_logs(paths: &PluginPaths, tool_name: Option<&str>) -> Result<(), String> {
    let _guard = lock_tool_call_logs();
    let tool_name = tool_name.map(str::trim).filter(|name| !name.is_empty());
    if let Some(name) = tool_name {
        let path = paths.tool_call_log_path(name);
        return match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Failed to remove {}: {error}", path.display())),
        };
    }
    let dir = paths.tool_call_logs_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Failed to read {}: {error}", dir.display())),
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let extension = path.extension().and_then(|value| value.to_str());
        if !matches!(extension, Some("jsonl") | Some("tmp")) {
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Failed to remove {}: {error}", path.display())),
        }
    }
    Ok(())
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut truncated: String = text.chars().take(max_chars - 1).collect();
    truncated.push('…');
    truncated
}

fn redact_and_collapse(text: &str, max_chars: usize) -> String {
    let redacted = super::bun_host::redact_secrets(text);
    let collapsed = collapse_whitespace(&redacted);
    truncate_chars(&collapsed, max_chars)
}

fn is_sensitive_query_key(key: &str) -> bool {
    let normalized = key
        .chars()
        .filter(|ch| !matches!(ch, '_' | '-' | ' ' | '.'))
        .collect::<String>()
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    matches!(
        normalized.as_str(),
        "authorization" | "proxyauthorization" | "cookie" | "setcookie" | "auth"
    ) || (normalized.ends_with("key") && normalized != "idempotencykey")
        || normalized.ends_with("token")
        || normalized.ends_with("secret")
        || normalized.ends_with("password")
        || normalized.ends_with("signature")
}

/// Mask URL userinfo and sensitive query parameters before a URL lands in a
/// tool call summary.
fn redact_url_for_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(mut parsed) = url::Url::parse(trimmed) else {
        return trimmed.to_string();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("***");
        let _ = parsed.set_password(None);
    }
    let has_sensitive = parsed
        .query_pairs()
        .any(|(key, _)| is_sensitive_query_key(&key));
    if has_sensitive {
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(key, value)| {
                if is_sensitive_query_key(&key) {
                    (key.into_owned(), "***".to_string())
                } else {
                    (key.into_owned(), value.into_owned())
                }
            })
            .collect();
        parsed.query_pairs_mut().clear().extend_pairs(pairs);
    }
    parsed.to_string()
}

fn summarize_channel_list(arguments: &Value) -> Option<String> {
    let items = arguments.get("channels")?.as_array()?;
    let channels: Vec<&str> = items
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    (!channels.is_empty()).then(|| channels.join(", "))
}

fn summarize_web_search_arguments(arguments: &Value) -> String {
    let mut parts = Vec::new();
    let queries: Vec<&str> = arguments
        .get("queries")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|query| !query.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !queries.is_empty() {
        parts.push(format!("queries: {}", queries.join(" | ")));
    }
    if let Some(mode) = arguments
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
    {
        parts.push(format!("mode: {mode}"));
    }
    if let Some(channels) = summarize_channel_list(arguments) {
        parts.push(format!("channels: {channels}"));
    }
    parts.join(" · ")
}

fn summarize_web_fetch_arguments(arguments: &Value) -> String {
    let mut parts = Vec::new();
    let urls: Vec<String> = arguments
        .get("urls")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(redact_url_for_summary)
                .filter(|url| !url.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if !urls.is_empty() {
        parts.push(format!("urls: {}", urls.join(" | ")));
    }
    if let Some(channels) = summarize_channel_list(arguments) {
        parts.push(format!("channels: {channels}"));
    }
    parts.join(" · ")
}

fn summarize_generic_arguments(arguments: &Value) -> String {
    let Some(object) = arguments.as_object() else {
        return String::new();
    };
    object
        .iter()
        .map(|(key, value)| {
            if is_sensitive_query_key(key) {
                return format!("{key}: ***");
            }
            match value {
                Value::String(text) => {
                    let trimmed = text.trim();
                    let safe = if trimmed.starts_with("http://") || trimmed.starts_with("https://")
                    {
                        redact_url_for_summary(trimmed)
                    } else {
                        collapse_whitespace(text)
                    };
                    if safe.is_empty() {
                        format!("{key}: \"\"")
                    } else {
                        format!("{key}: {}", truncate_chars(&safe, MAX_ARGUMENT_VALUE_CHARS))
                    }
                }
                Value::Number(number) => format!("{key}: {number}"),
                Value::Bool(flag) => format!("{key}: {flag}"),
                Value::Null => format!("{key}: null"),
                Value::Array(items) => format!("{key}: [{} items]", items.len()),
                Value::Object(map) => format!("{key}: {{{} keys}}", map.len()),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_tool_call_summary(raw: &str) -> Option<String> {
    let summary = redact_and_collapse(raw, MAX_TOOL_CALL_SUMMARY_CHARS);
    (!summary.is_empty()).then_some(summary)
}

fn extract_tool_error_message(reply: &Value) -> Option<String> {
    let raw = reply
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| {
            reply
                .pointer("/result/content/0/text")
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let message = redact_and_collapse(raw, MAX_TOOL_CALL_ERROR_CHARS);
    (!message.is_empty()).then_some(message)
}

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

/// Run one built-in search tool call. The boolean is `true` when the tool was
/// actually registered (an enabled source backs it) and therefore should be
/// counted and logged; `false` means it fell through to the unknown-tool path.
async fn handle_search_tool_call(
    manager: &PluginManagerState,
    id: &Value,
    name: &str,
    arguments: &Value,
) -> (Value, bool) {
    let config = match store::get_search_config(manager.db()) {
        Ok(config) => config,
        Err(error) => {
            return (
                error_tool_result(id, &format!("Couldn't load the web search config: {error}")),
                true,
            )
        }
    };
    let sources = match super::search_hub::discover_sources(manager, &config).await {
        Ok(sources) => sources,
        Err(error) => return (error_tool_result(id, &error), true),
    };
    let backend = super::search_hub::HostSearchBackend::new(manager.clone());
    let cache = manager.search_hub().cache();
    let result: Result<String, String> = if name == "web_search" {
        if !sources
            .iter()
            .any(|source| source.enabled && source.searches)
        {
            return (
                jsonrpc_error(
                    id,
                    -32602,
                    "unknown tool web_search: no enabled plugin search source gives it",
                ),
                false,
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
            return (
                jsonrpc_error(
                    id,
                    -32602,
                    "unknown tool web_fetch: no enabled plugin search source reads pages",
                ),
                false,
            );
        }
        run_web_fetch_tool(&config, &sources, &backend, arguments)
            .await
            .map(|response| serde_json::to_string(&response).unwrap_or_default())
    };
    match result {
        Ok(payload) => (jsonrpc_result(id, tool_result(&payload, false)), true),
        Err(error) => (error_tool_result(id, &error), true),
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
        let started = Instant::now();
        let reply = match manager
            .host()
            .run_tool(
                &tool.spec,
                &tool.tool_name,
                arguments.clone(),
                TOOL_TIMEOUT_MS,
                caller_agent(headers),
            )
            .await
        {
            Ok(value) => jsonrpc_result(id, tool_result_from_value(&value, false)),
            Err(error) => jsonrpc_result(id, tool_result(&error, true)),
        };
        record_tool_call(
            manager,
            name,
            &reply,
            started.elapsed(),
            headers,
            auth_key,
            summarize_generic_arguments(&arguments),
        );
        return reply;
    }
    if name == "web_search" || name == "web_fetch" {
        let started = Instant::now();
        let (reply, executed) = handle_search_tool_call(manager, id, name, &arguments).await;
        if executed {
            let raw_summary = if name == "web_search" {
                summarize_web_search_arguments(&arguments)
            } else {
                summarize_web_fetch_arguments(&arguments)
            };
            record_tool_call(
                manager,
                name,
                &reply,
                started.elapsed(),
                headers,
                auth_key,
                raw_summary,
            );
        }
        return reply;
    }
    jsonrpc_error(
        id,
        -32602,
        &format!("unknown tool {name}: no enabled plugin gives it"),
    )
}

/// Record one executed `tools/call` in the per-tool on-disk log and, when the
/// call carried an authenticated API key, in the per-key daily tool counters.
/// Counting is best-effort and never changes the MCP reply.
fn record_tool_call(
    manager: &PluginManagerState,
    tool_name: &str,
    reply: &Value,
    duration: std::time::Duration,
    headers: &[(String, String)],
    auth_key: Option<&AuthenticatedApiKey>,
    raw_summary: String,
) {
    let success = reply.get("error").is_none()
        && reply.pointer("/result/isError").and_then(Value::as_bool) != Some(true);
    let duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    let entry = PluginToolCallLogEntry {
        id: String::new(),
        // Fixed-width milliseconds keep lexical `at` ordering identical to
        // chronological ordering for the newest-first query sort.
        at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        tool_name: tool_name.to_string(),
        outcome: if success { "success" } else { "error" }.to_string(),
        duration_ms,
        api_key_id: auth_key.map(|key| key.id.clone()),
        api_key_name: auth_key.map(|key| key.name.clone()),
        caller_agent: caller_agent(headers).map(str::to_string),
        summary: build_tool_call_summary(&raw_summary),
        error_message: if success {
            None
        } else {
            extract_tool_error_message(reply)
        },
    };
    if let Err(error) = append_tool_call_log(manager.paths(), entry) {
        log::warn!("Failed to record MCP tool call log: {error}");
    }
    if let Some(key) = auth_key {
        if let Err(error) = super::api_keys::usage::record_api_key_tool_call(
            manager.db(),
            &key.id,
            tool_name,
            success,
        ) {
            log::warn!(
                "Failed to record MCP tool usage for API key '{}': {error}",
                key.id
            );
        }
    }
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

    // ---- tool call usage counters + on-disk per-tool call log ----------------

    use crate::plugins::api_keys::usage;

    fn tool_usage_row_count(db: &SqliteDbState) -> i64 {
        db.with_conn(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM plugin_entity WHERE kind = 'tool_usage_daily'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())
        })
        .unwrap()
    }

    fn tool_log_entry(tool_name: &str, index: u64) -> PluginToolCallLogEntry {
        PluginToolCallLogEntry {
            id: String::new(),
            at: format!("2026-01-02T00:00:00.{index:06}Z"),
            tool_name: tool_name.to_string(),
            outcome: "success".to_string(),
            duration_ms: index,
            api_key_id: None,
            api_key_name: None,
            caller_agent: None,
            summary: Some(format!("call {index}")),
            error_message: None,
        }
    }

    #[test]
    fn tool_call_logs_keep_latest_100_per_tool_on_disk() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        for index in 1..=115 {
            append_tool_call_log(&paths, tool_log_entry("demo_echo", index)).unwrap();
        }

        let file = paths.tool_call_log_path("demo_echo");
        let disk_lines: Vec<String> = fs::read_to_string(&file)
            .unwrap()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_string)
            .collect();
        assert_eq!(disk_lines.len(), MAX_TOOL_CALL_LOGS_PER_TOOL);
        let last_line: PluginToolCallLogEntry =
            serde_json::from_str(disk_lines.last().unwrap()).unwrap();
        assert_eq!(last_line.duration_ms, 115);

        let entries = list_tool_call_logs(&paths, MAX_TOOL_CALL_LOG_QUERY_LIMIT, None).unwrap();
        assert_eq!(entries.len(), MAX_TOOL_CALL_LOGS_PER_TOOL);
        assert_eq!(entries[0].duration_ms, 115);
        assert_eq!(entries[99].duration_ms, 16);
        assert!(entries
            .windows(2)
            .all(|pair| pair[0].duration_ms > pair[1].duration_ms));
        assert!(entries.windows(2).all(|pair| pair[0].id > pair[1].id));
        assert!(entries.iter().all(|entry| entry.tool_name == "demo_echo"));

        let latest = list_tool_call_logs(&paths, 3, Some("demo_echo")).unwrap();
        assert_eq!(
            latest
                .iter()
                .map(|entry| entry.duration_ms)
                .collect::<Vec<_>>(),
            vec![115, 114, 113]
        );
        assert!(list_tool_call_logs(&paths, 0, None).unwrap().is_empty());
    }

    #[test]
    fn tool_call_logs_are_partitioned_per_tool() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        for index in 1..=105 {
            append_tool_call_log(&paths, tool_log_entry("tool_a", index)).unwrap();
            append_tool_call_log(&paths, tool_log_entry("tool_b", index)).unwrap();
        }
        assert_ne!(
            paths.tool_call_log_path("tool_a"),
            paths.tool_call_log_path("tool_b")
        );

        let all = list_tool_call_logs(&paths, MAX_TOOL_CALL_LOG_QUERY_LIMIT, None).unwrap();
        assert_eq!(all.len(), 2 * MAX_TOOL_CALL_LOGS_PER_TOOL);
        for tool_name in ["tool_a", "tool_b"] {
            let file = paths.tool_call_log_path(tool_name);
            let line_count = fs::read_to_string(&file).unwrap().lines().count();
            assert_eq!(line_count, MAX_TOOL_CALL_LOGS_PER_TOOL);
            let entries = list_tool_call_logs(&paths, MAX_TOOL_CALL_LOG_QUERY_LIMIT, Some(tool_name))
                .unwrap();
            assert_eq!(entries.len(), MAX_TOOL_CALL_LOGS_PER_TOOL);
            assert!(entries.iter().all(|entry| entry.tool_name == tool_name));
            assert_eq!(entries[0].duration_ms, 105);
            assert_eq!(entries[99].duration_ms, 6);
        }
    }

    #[test]
    fn tool_call_logs_survive_a_restart() {
        let root = tempfile::tempdir().unwrap();
        {
            let db = SqliteDbState::in_memory_for_test().unwrap();
            let manager = PluginManager::new(db, root.path().to_path_buf());
            append_tool_call_log(manager.paths(), tool_log_entry("demo_echo", 1)).unwrap();
            append_tool_call_log(manager.paths(), tool_log_entry("demo_echo", 2)).unwrap();
            let entries =
                list_tool_call_logs(manager.paths(), DEFAULT_TOOL_CALL_LOG_QUERY_LIMIT, None)
                    .unwrap();
            assert_eq!(entries.len(), 2);
        }

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let restarted = PluginManager::new(db, root.path().to_path_buf());
        let entries =
            list_tool_call_logs(restarted.paths(), DEFAULT_TOOL_CALL_LOG_QUERY_LIMIT, None)
                .unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].tool_name, "demo_echo");
        assert_eq!(entries[0].duration_ms, 2);
        assert_eq!(entries[1].duration_ms, 1);
        assert!(entries.iter().all(|entry| !entry.id.is_empty()));
        assert!(entries[0].id > entries[1].id);
    }

    #[test]
    fn tool_call_logs_skip_corrupted_lines() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        for index in 1..=3 {
            append_tool_call_log(&paths, tool_log_entry("demo_echo", index)).unwrap();
        }
        let file = paths.tool_call_log_path("demo_echo");
        {
            use std::io::Write as _;
            let mut handle = fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(handle, "{{not valid json").unwrap();
            writeln!(handle).unwrap();
            writeln!(handle, "{{\"id\":\"broken\"}}").unwrap();
        }

        let entries = list_tool_call_logs(&paths, 100, Some("demo_echo")).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.duration_ms)
                .collect::<Vec<_>>(),
            vec![3, 2, 1]
        );

        // The next append rewrites the file from valid lines only, dropping
        // the corrupted entries instead of letting them accumulate.
        append_tool_call_log(&paths, tool_log_entry("demo_echo", 4)).unwrap();
        let entries = list_tool_call_logs(&paths, 100, None).unwrap();
        assert_eq!(entries.len(), 4);
        let contents = fs::read_to_string(&file).unwrap();
        assert!(!contents.contains("not valid json"), "{contents}");
        assert!(!contents.contains("broken"), "{contents}");
    }

    #[test]
    fn tool_call_logs_clear_single_tool_and_all() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        append_tool_call_log(&paths, tool_log_entry("tool_a", 1)).unwrap();
        append_tool_call_log(&paths, tool_log_entry("tool_b", 1)).unwrap();
        append_tool_call_log(&paths, tool_log_entry("tool_b", 2)).unwrap();

        clear_tool_call_logs(&paths, Some("tool_a")).unwrap();
        assert!(!paths.tool_call_log_path("tool_a").exists());
        assert!(paths.tool_call_log_path("tool_b").exists());
        assert!(list_tool_call_logs(&paths, 100, Some("tool_a"))
            .unwrap()
            .is_empty());
        assert_eq!(
            list_tool_call_logs(&paths, 100, Some("tool_b"))
                .unwrap()
                .len(),
            2
        );
        // Clearing a tool with no log file is a no-op.
        clear_tool_call_logs(&paths, Some("tool_a")).unwrap();

        let leftover_temp = paths.tool_call_logs_dir().join(".tool-log-999-0.tmp");
        fs::write(&leftover_temp, "partial").unwrap();
        clear_tool_call_logs(&paths, None).unwrap();
        assert!(!paths.tool_call_log_path("tool_b").exists());
        assert!(!leftover_temp.exists());
        assert!(list_tool_call_logs(&paths, 100, None).unwrap().is_empty());

        // Clearing a directory that never existed still succeeds.
        let empty = tempfile::tempdir().unwrap();
        let empty_paths = PluginPaths::new(empty.path());
        clear_tool_call_logs(&empty_paths, None).unwrap();
        clear_tool_call_logs(&empty_paths, Some("demo")).unwrap();
        assert!(list_tool_call_logs(&empty_paths, 100, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn tool_call_log_ids_are_unique_ordered_and_blank_tools_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        append_tool_call_log(&paths, tool_log_entry("   ", 1)).unwrap();
        assert!(!paths.tool_call_logs_dir().exists());

        append_tool_call_log(&paths, tool_log_entry("demo_echo", 1)).unwrap();
        append_tool_call_log(&paths, tool_log_entry("demo_echo", 2)).unwrap();
        let mut explicit = tool_log_entry("demo_echo", 3);
        explicit.id = "0000000000001-000001".to_string();
        append_tool_call_log(&paths, explicit).unwrap();

        let entries = list_tool_call_logs(&paths, 10, Some("demo_echo")).unwrap();
        assert_eq!(entries.len(), 3);
        let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        assert!(ids.iter().all(|id| !id.is_empty()));
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), 3);
        for id in ids.iter().filter(|id| **id != "0000000000001-000001") {
            assert_eq!(id.len(), 20, "{id}");
            assert_eq!(id.as_bytes()[13], b'-', "{id}");
        }
        // Newest `at` first: the explicit-id entry carries index 3.
        assert_eq!(entries[0].id, "0000000000001-000001");
        assert_eq!(entries[0].duration_ms, 3);
        // Generated ids are lexicographically ordered across the sequence.
        assert!(entries[1].id > entries[2].id);

        // Equal timestamps fall back to descending id order.
        let mut tie = tool_log_entry("demo_echo", 2);
        tie.id = "0000000000000-999999".to_string();
        append_tool_call_log(&paths, tie).unwrap();
        let entries = list_tool_call_logs(&paths, 10, Some("demo_echo")).unwrap();
        assert_eq!(entries.len(), 4);
        let same_at: Vec<&str> = entries
            .iter()
            .filter(|entry| entry.at == "2026-01-02T00:00:00.000002Z")
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(same_at.len(), 2);
        assert!(same_at[0] > same_at[1]);
    }

    #[test]
    fn tool_call_summaries_redact_collapse_and_truncate() {
        assert_eq!(
            summarize_web_search_arguments(&json!({
                "queries": ["rust", " tokio "],
                "mode": "balanced",
                "channels": ["demo:web", "x:y"]
            })),
            "queries: rust | tokio · mode: balanced · channels: demo:web, x:y"
        );
        assert_eq!(
            summarize_web_search_arguments(&json!({ "queries": ["rust"] })),
            "queries: rust"
        );

        let fetch_summary = build_tool_call_summary(&summarize_web_fetch_arguments(&json!({
            "urls": [
                "https://example.com/page?token=secret123&q=rust",
                "https://user:pass@example.com/private"
            ],
            "channels": ["demo:reader"]
        })))
        .expect("fetch summary");
        assert!(fetch_summary.contains("token=***"), "{fetch_summary}");
        assert!(fetch_summary.contains("q=rust"), "{fetch_summary}");
        assert!(
            fetch_summary.contains("channels: demo:reader"),
            "{fetch_summary}"
        );
        assert!(!fetch_summary.contains("secret123"), "{fetch_summary}");
        assert!(!fetch_summary.contains("pass"), "{fetch_summary}");
        assert!(
            fetch_summary.contains("example.com/private"),
            "{fetch_summary}"
        );

        let generic = build_tool_call_summary(&summarize_generic_arguments(&json!({
            "query": "hello   world",
            "limit": 5,
            "flag": true,
            "items": [1, 2],
            "nested": { "a": 1 },
            "secret": "sk-1234567890abcdef",
            "token": "plain_custom_token_value",
            "url": "https://example.com/private?token=url_secret_xyz&ok=1"
        })))
        .expect("generic summary");
        assert!(generic.contains("query: hello world"), "{generic}");
        assert!(generic.contains("limit: 5"), "{generic}");
        assert!(generic.contains("token: ***"), "{generic}");
        assert!(!generic.contains("plain_custom_token_value"), "{generic}");
        assert!(!generic.contains("url_secret_xyz"), "{generic}");
        assert!(generic.contains("token=***"), "{generic}");
        assert!(generic.contains("flag: true"), "{generic}");
        assert!(generic.contains("items: [2 items]"), "{generic}");
        assert!(generic.contains("nested: {1 keys}"), "{generic}");
        assert!(!generic.contains("sk-1234567890abcdef"), "{generic}");
        assert!(generic.contains("secret=***"), "{generic}");

        let long = "a".repeat(400);
        let truncated = build_tool_call_summary(&long).expect("truncated summary");
        assert_eq!(truncated.chars().count(), MAX_TOOL_CALL_SUMMARY_CHARS);
        assert!(truncated.ends_with('…'));

        let collapsed = build_tool_call_summary("first\n\tsecond   third").unwrap();
        assert_eq!(collapsed, "first second third");

        assert_eq!(
            extract_tool_error_message(&json!({
                "error": { "code": -32602, "message": "boom api_key=top-secret" }
            })),
            Some("boom api_key=***".to_string())
        );
        assert_eq!(
            extract_tool_error_message(&json!({
                "result": {
                    "content": [{ "type": "text", "text": "tool failed\n  badly" }],
                    "isError": true
                }
            })),
            Some("tool failed badly".to_string())
        );
        let long_error = "e".repeat(400);
        let truncated_error =
            extract_tool_error_message(&json!({ "error": { "message": long_error } })).unwrap();
        assert_eq!(truncated_error.chars().count(), MAX_TOOL_CALL_ERROR_CHARS);
        assert!(truncated_error.ends_with('…'));
    }

    #[tokio::test]
    async fn mcp_http_records_only_executed_tool_calls() {
        let (_root, manager) = test_manager();
        let db = manager.db().clone();
        let key = test_auth_key(ApiKeyAccessScope::All, &[]);
        let restricted = test_auth_key(ApiKeyAccessScope::Selected, &["web_search"]);

        // initialize / tools/list / unknown tool / unregistered built-in write
        // neither a log entry nor a usage counter.
        for body in [
            br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.as_slice(),
            br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.as_slice(),
            br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"missing","arguments":{}}}"#.as_slice(),
            br#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"web_search","arguments":{"queries":["rust"]}}}"#.as_slice(),
        ] {
            let _ = handle_mcp_http_request_with_key(&manager, "POST", &[], body, Some(&key)).await;
        }
        // An unauthorized tool call is rejected before any execution.
        let (status, _headers, body) = handle_mcp_http_request_with_key(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"demo_echo","arguments":{}}}"#,
            Some(&restricted),
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["error"]["code"], -32602);

        assert!(list_tool_call_logs(manager.paths(), MAX_TOOL_CALL_LOG_QUERY_LIMIT, None)
            .unwrap()
            .is_empty());
        assert_eq!(tool_usage_row_count(&db), 0);
        assert_eq!(
            usage::api_key_usage_summary(&db, &key.id)
                .unwrap()
                .request_count,
            0
        );

        // Successful plugin tool call.
        manager
            .host()
            .set_test_tools(vec![tool_set("demo", &["echo"])], Ok(json!({ "text": "ok" })));
        let headers = vec![(
            "x-magpie-caller-agent".to_string(),
            "claude-code".to_string(),
        )];
        let (status, _headers, body) = handle_mcp_http_request_with_key(
            &manager,
            "POST",
            &headers,
            br#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"demo_echo","arguments":{"query":"rust","api_key":"sk-secret-1234567890"}}}"#,
            Some(&key),
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"]["isError"], false);

        let logs = list_tool_call_logs(manager.paths(), MAX_TOOL_CALL_LOG_QUERY_LIMIT, None)
            .unwrap();
        assert_eq!(logs.len(), 1);
        assert!(!logs[0].id.is_empty());
        assert_eq!(logs[0].tool_name, "demo_echo");
        assert_eq!(logs[0].outcome, "success");
        assert_eq!(logs[0].api_key_id.as_deref(), Some("key-1"));
        assert_eq!(logs[0].api_key_name.as_deref(), Some("Scoped"));
        assert_eq!(logs[0].caller_agent.as_deref(), Some("claude-code"));
        assert_eq!(logs[0].error_message, None);
        let summary = logs[0].summary.as_deref().expect("summary");
        assert!(summary.contains("query: rust"), "{summary}");
        assert!(summary.contains("api_key=***"), "{summary}");
        assert!(!summary.contains("sk-secret-1234567890"), "{summary}");

        // Failing plugin tool call.
        manager.host().set_test_tools(
            vec![tool_set("demo", &["echo"])],
            Err("upstream exploded".to_string()),
        );
        let (status, _headers, body) = handle_mcp_http_request_with_key(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"demo_echo","arguments":{"query":"boom"}}}"#,
            Some(&key),
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"]["isError"], true);

        let logs = list_tool_call_logs(manager.paths(), MAX_TOOL_CALL_LOG_QUERY_LIMIT, None)
            .unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].tool_name, "demo_echo");
        assert_eq!(logs[0].outcome, "error");
        assert_eq!(logs[0].error_message.as_deref(), Some("upstream exploded"));
        assert_eq!(logs[1].outcome, "success");
        assert!(logs[0].id > logs[1].id);

        let detail = usage::api_key_usage_detail(&db, "key-1", Some("today")).expect("detail");
        assert_eq!(detail.summary.request_count, 2);
        assert_eq!(detail.summary.success_count, 1);
        assert_eq!(detail.by_tool.len(), 1);
        assert_eq!(detail.by_tool[0].tool_name, "demo_echo");
        assert_eq!(detail.by_tool[0].request_count, 2);
        assert_eq!(detail.by_tool[0].success_count, 1);
        assert!(detail.by_tool[0].last_used_at.is_some());

        // Calls without an API key are still logged on disk but never counted.
        manager
            .host()
            .set_test_tools(vec![tool_set("demo", &["echo"])], Ok(json!({ "text": "ok" })));
        let (status, _headers, body) = handle_mcp_http_request(
            &manager,
            "POST",
            &[],
            br#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"demo_echo","arguments":{"query":"anon"}}}"#,
        )
        .await;
        assert_eq!(status, 200);
        let reply: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reply["result"]["isError"], false);
        let logs = list_tool_call_logs(manager.paths(), MAX_TOOL_CALL_LOG_QUERY_LIMIT, None)
            .unwrap();
        assert_eq!(logs.len(), 3);
        assert_eq!(logs[0].api_key_id, None);
        assert_eq!(
            usage::api_key_usage_summary(&db, "key-1")
                .unwrap()
                .request_count,
            2
        );
        manager.host().clear_test_tools();
    }
}
