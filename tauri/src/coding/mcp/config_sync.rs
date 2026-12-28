//! MCP Configuration File Synchronization
//!
//! Handles reading/writing MCP server configurations to various tool config files.
//! Supports JSON/JSONC (unified with json5) and TOML formats.
//! Also handles format conversion for tools like OpenCode that use different schemas.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::command_normalize;
use super::format_configs::{get_format_config, ANTIGRAVITY_FORMAT};
use super::types::{now_ms, McpServer, McpSyncDetail};
use crate::coding::{
    expand_local_path, runtime_location,
    tools::{
        resolve_mcp_config_path_with_db, resolve_mcp_config_path_with_db_async, McpFormatConfig,
        RuntimeTool,
    },
};

const OMP_MCP_SCHEMA_URL: &str = "https://raw.githubusercontent.com/can1357/oh-my-pi/main/packages/coding-agent/src/config/mcp-schema.json";

/// Whether this sync target is an OpenCode config currently stored in the V2
/// shape (`mcp.servers.<name>` instead of the V1 `mcp.<name>`).
///
/// The live shape is owned by the OpenCode page's migration switch, which is the
/// presence of the `openvode_v1.<ext>` backup next to the config file. Reading it
/// here keeps file sync from writing V1-shaped servers into a V2 file, where
/// OpenCode 2.x (`config/plugin/mcp.ts` reads `mcp?.servers`) would never load
/// them. Both directions reuse `open_code::v2_migration` so this sync cannot
/// drift from the page's own boundary conversion.
fn target_is_opencode_v2(tool_key: &str, config_path: &Path) -> bool {
    tool_key == "opencode" && crate::coding::open_code::v2_migration::is_active(config_path)
}

/// Read a parsed OpenCode config as the V1 shape the sync logic below edits.
fn opencode_config_to_v1_view(
    tool_key: &str,
    config_path: &Path,
    config: Value,
) -> Result<Value, String> {
    if target_is_opencode_v2(tool_key, config_path) {
        crate::coding::open_code::v2_migration::v2_to_v1_value(config)
    } else {
        Ok(config)
    }
}

/// Render the edited V1-shape config back into the shape the live file uses.
fn opencode_config_to_live_shape(
    tool_key: &str,
    config_path: &Path,
    config: Value,
) -> Result<Value, String> {
    if target_is_opencode_v2(tool_key, config_path) {
        crate::coding::open_code::v2_migration::v1_to_v2_value(config)
    } else {
        Ok(config)
    }
}

/// Sync an MCP server to a specific tool's config file
pub fn sync_server_to_tool(
    db: &crate::db::SqliteDbState,
    server: &McpServer,
    tool: &RuntimeTool,
) -> Result<McpSyncDetail, String> {
    sync_server_to_tool_with_enabled(db, server, tool, true)
}

pub async fn sync_server_to_tool_async(
    db: &crate::db::SqliteDbState,
    server: &McpServer,
    tool: &RuntimeTool,
) -> Result<McpSyncDetail, String> {
    sync_server_to_tool_with_enabled_async(db, server, tool, true).await
}

/// Sync an MCP server to a specific tool's config file with explicit enabled state
pub fn sync_server_to_tool_with_enabled(
    db: &crate::db::SqliteDbState,
    server: &McpServer,
    tool: &RuntimeTool,
    enabled: bool,
) -> Result<McpSyncDetail, String> {
    let config_path = resolve_mcp_config_path_with_db(db, tool)
        .ok_or_else(|| format!("Tool {} does not support MCP", tool.key))?;
    sync_server_to_path(tool, &config_path, server, enabled)
}

pub async fn sync_server_to_tool_with_enabled_async(
    db: &crate::db::SqliteDbState,
    server: &McpServer,
    tool: &RuntimeTool,
    enabled: bool,
) -> Result<McpSyncDetail, String> {
    let config_path = resolve_mcp_config_path_with_db_async(db, tool)
        .await
        .ok_or_else(|| format!("Tool {} does not support MCP", tool.key))?;
    sync_server_to_path(tool, &config_path, server, enabled)
}

/// Remove an MCP server from a specific tool's config file
pub fn remove_server_from_tool(
    db: &crate::db::SqliteDbState,
    server_name: &str,
    tool: &RuntimeTool,
) -> Result<(), String> {
    let config_path = resolve_mcp_config_path_with_db(db, tool)
        .ok_or_else(|| format!("Tool {} does not support MCP", tool.key))?;
    remove_server_from_path(tool, &config_path, server_name)
}

pub async fn remove_server_from_tool_async(
    db: &crate::db::SqliteDbState,
    server_name: &str,
    tool: &RuntimeTool,
) -> Result<(), String> {
    let config_path = resolve_mcp_config_path_with_db_async(db, tool)
        .await
        .ok_or_else(|| format!("Tool {} does not support MCP", tool.key))?;
    remove_server_from_path(tool, &config_path, server_name)
}

/// Clone the server and apply `cmd /c` wrapping to its `server_config` when
/// `should_wrap` is true and the server is stdio. Non-stdio servers are returned
/// unchanged. Used by the yaml/cordis arms which don't thread `should_wrap_cmd`
/// through their adapter signatures.
fn wrap_server_for_target(server: &McpServer, should_wrap: bool) -> McpServer {
    if !should_wrap || server.server_type != "stdio" {
        return server.clone();
    }
    let mut wrapped = server.clone();
    wrapped.server_config = command_normalize::wrap_cmd_c_for_target(&wrapped.server_config, true);
    wrapped
}

/// Clone the server and expand `~/`, `$HOME`, `%APPDATA%`, etc. in its stdio
/// `command` and each `args` entry to absolute host paths via `expand_local_path`.
///
/// Non-stdio servers are returned unchanged. Pure-flag args (e.g. `-y`, `npx`)
/// are untouched — `expand_local_path` only substitutes when the value starts
/// with `~/` or contains a known env-var pattern.
fn expand_stdio_paths(server: &McpServer) -> McpServer {
    if server.server_type != "stdio" {
        return server.clone();
    }

    let mut expanded = server.clone();
    let Some(config) = expanded.server_config.as_object_mut() else {
        return expanded;
    };

    if let Some(cmd) = config.get("command").and_then(Value::as_str) {
        if let Ok(resolved) = expand_local_path(cmd) {
            config.insert("command".to_string(), Value::String(resolved));
        }
    }

    if let Some(args) = config.get("args").and_then(Value::as_array) {
        let new_args: Vec<Value> = args
            .iter()
            .map(|v| {
                v.as_str()
                    .and_then(|s| expand_local_path(s).ok())
                    .map(Value::String)
                    .unwrap_or_else(|| v.clone())
            })
            .collect();
        config.insert("args".to_string(), Value::Array(new_args));
    }

    expanded
}

/// Earlier ai-toolbox versions synced Kimi MCP servers into the
/// `[mcp_servers]` table of config.toml, but Kimi Code CLI only reads
/// `<root>/mcp.json`. Remove the dead table whenever we touch kimi's MCP
/// config so stale entries do not linger. Best-effort hygiene: the delete is
/// idempotent, and a concurrent Kimi projection write (which preserves unknown
/// tables) would simply re-add it for the next sync to clean up.
fn remove_legacy_kimi_toml_mcp_table(mcp_config_path: &Path) {
    let Some(parent) = mcp_config_path.parent() else {
        return;
    };
    let config_toml_path = parent.join("config.toml");
    if !config_toml_path.exists() {
        return;
    }

    let cleanup = || -> Result<bool, String> {
        let content = std::fs::read_to_string(&config_toml_path)
            .map_err(|e| format!("Failed to read config file: {}", e))?;
        let mut doc = content
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| format!("Failed to parse TOML config: {}", e))?;
        if doc
            .get("mcp_servers")
            .and_then(|item| item.as_table())
            .is_none()
        {
            return Ok(false);
        }
        doc.remove("mcp_servers");
        std::fs::write(&config_toml_path, doc.to_string())
            .map_err(|e| format!("Failed to write config file: {}", e))?;
        Ok(true)
    };

    match cleanup() {
        Ok(true) => log::info!(
            "Removed legacy [mcp_servers] table from {}",
            config_toml_path.display()
        ),
        Ok(false) => {}
        Err(e) => log::warn!(
            "Failed to remove legacy [mcp_servers] table from {}: {}",
            config_toml_path.display(),
            e
        ),
    }
}

fn sync_server_to_path(
    tool: &RuntimeTool,
    config_path: &PathBuf,
    server: &McpServer,
    enabled: bool,
) -> Result<McpSyncDetail, String> {
    let format = tool.mcp_config_format.as_deref().unwrap_or("json");
    let field = tool.mcp_field.as_deref().unwrap_or("mcpServers");
    let format_config = get_format_config(&tool.key);
    let should_wrap_cmd = should_wrap_cmd_for_config_path(config_path);

    // Pi's built-in MCP (0.99+) rejects the legacy SSE transport, while
    // pi-mcp-adapter supports it. Both read the same `mcp.json`, so only report
    // the mismatch when the built-in implementation is the one loading it.
    if tool.key == "pi" && server.server_type == "sse" && !pi_adapter_active(config_path) {
        return Err(
            "Pi's built-in MCP does not support SSE transports. Use a streamable HTTP URL, \
             or install pi-mcp-adapter if the server only offers SSE."
                .to_string(),
        );
    }

    if tool.key == "kimi" {
        remove_legacy_kimi_toml_mcp_table(config_path);
    }

    // Expand `~/`, `$HOME`, `%APPDATA%`, etc. in stdio command/args to absolute
    // paths before writing to the local tool config file. CLI runners (Claude Code,
    // Codex, ...) generally do not expand these themselves, so we resolve them on
    // the host at write time. DB keeps the raw portable form. WSL sync is handled
    // separately and does not go through this path.
    let expanded = expand_stdio_paths(server);
    let server = &expanded;

    match format {
        // json5 handles both standard JSON and JSONC (with comments, trailing commas)
        "json" | "jsonc" => sync_server_to_json(
            config_path,
            server,
            field,
            format_config,
            enabled,
            &tool.key,
            should_wrap_cmd,
        ),
        "toml" => sync_server_to_toml(
            config_path,
            server,
            field,
            enabled,
            &tool.key,
            should_wrap_cmd,
        ),
        "yaml" => match tool.key.as_str() {
            "hermes" => {
                let wrapped = wrap_server_for_target(server, should_wrap_cmd);
                super::hermes_mcp::sync_server_to_hermes(config_path, &wrapped, enabled)
            }
            _ => Err(format!(
                "yaml format only supported for hermes, got tool {}",
                tool.key
            )),
        },
        "cordis" => match tool.key.as_str() {
            "dsh" => {
                let wrapped = wrap_server_for_target(server, should_wrap_cmd);
                super::cordis_patch::sync_server_to_cordis(config_path, &wrapped)
            }
            _ => Err(format!(
                "cordis format only supported for dsh, got tool {}",
                tool.key
            )),
        },
        _ => Err(format!("Unsupported config format: {}", format)),
    }
    .map(|_| McpSyncDetail {
        tool: tool.key.clone(),
        status: "ok".to_string(),
        synced_at: Some(now_ms()),
        error_message: None,
    })
    .map_err(|e| e.to_string())
}

fn should_wrap_cmd_for_config_path(config_path: &Path) -> bool {
    cfg!(windows) && should_wrap_cmd_for_windows_config_path(config_path)
}

/// `pi-mcp-adapter` 是否正在 Pi 里生效。
///
/// Pi 0.99+ 的内置 MCP 与 adapter 共用 `<root>/mcp.json`，但只有 adapter 支持 SSE。
/// adapter 只在以包形式安装且**未被禁用**时替换内置实现：本页的禁用开关把条目
/// 写成四类 `[]`，条目仍留在 `packages` 里却不再加载，所以不能只看它出现过。
/// 读不到或解析失败一律按「内置实现生效」处理：宁可报一个可见错误，也不要写出
/// 一条会被静默跳过的配置。
fn pi_adapter_active(config_path: &Path) -> bool {
    let Some(root) = config_path.parent() else {
        return false;
    };
    let Ok(raw) = std::fs::read_to_string(root.join("settings.json")) else {
        return false;
    };
    let Ok(settings) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    settings
        .get("packages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            entry
                .as_str()
                .or_else(|| entry.get("source").and_then(Value::as_str))
        })
        .filter(|source| source.contains("pi-mcp-adapter"))
        .any(|source| {
            crate::coding::cli_extensions::package_source_is_active(
                &crate::coding::pi::extensions::PI_EXTENSION_SPEC,
                &settings,
                source,
            )
        })
}

fn should_wrap_cmd_for_windows_config_path(config_path: &Path) -> bool {
    config_path
        .to_str()
        .map(|path| !runtime_location::is_wsl_unc_path(path))
        .unwrap_or(true)
}

fn remove_server_from_path(
    tool: &RuntimeTool,
    config_path: &PathBuf,
    server_name: &str,
) -> Result<(), String> {
    let format = tool.mcp_config_format.as_deref().unwrap_or("json");
    let field = tool.mcp_field.as_deref().unwrap_or("mcpServers");

    if tool.key == "kimi" {
        remove_legacy_kimi_toml_mcp_table(config_path);
    }

    match format {
        // json5 handles both standard JSON and JSONC (with comments, trailing commas)
        "json" | "jsonc" => remove_server_from_json(config_path, server_name, field, &tool.key),
        "toml" => remove_server_from_toml(config_path, server_name, field),
        "yaml" => match tool.key.as_str() {
            "hermes" => super::hermes_mcp::remove_server_from_hermes(config_path, server_name),
            _ => Ok(()),
        },
        "cordis" => match tool.key.as_str() {
            "dsh" => super::cordis_patch::remove_server_from_cordis(config_path, server_name),
            _ => Ok(()),
        },
        _ => Err(format!("Unsupported config format: {}", format)),
    }
}

/// Oh My Pi 的 mcp.json 顶层允许 `$schema`/`mcpServers`/`disabledServers`/`enabledServers`。
/// AI Toolbox 首次创建文件时写入官方 `$schema`,不覆盖已有顶层字段。
fn ensure_omp_mcp_schema(config: &mut Value, tool_key: &str) -> Result<(), String> {
    if tool_key != "oh_my_pi" {
        return Ok(());
    }
    config
        .as_object_mut()
        .ok_or_else(|| "OMP MCP config root must be a JSON object".to_string())?
        .entry("$schema".to_string())
        .or_insert_with(|| Value::String(OMP_MCP_SCHEMA_URL.to_string()));
    Ok(())
}

/// Sync server to JSON/JSONC config file (using json5 for parsing)
/// json5 is a superset of JSON that supports comments, trailing commas, etc.
fn sync_server_to_json(
    config_path: &PathBuf,
    server: &McpServer,
    field: &str,
    format_config: Option<&McpFormatConfig>,
    enabled: bool,
    tool_key: &str,
    should_wrap_cmd: bool,
) -> Result<(), String> {
    // Read existing config or create new (json5 handles both JSON and JSONC),
    // then edit it in the V1 shape the shared helpers below understand.
    let existing: Value = if config_path.exists() {
        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("Failed to read config file: {}", e))?;
        let content = content.trim();
        if content.is_empty() {
            serde_json::json!({})
        } else {
            json5::from_str(content).map_err(|e| format!("Failed to parse config file: {}", e))?
        }
    } else {
        serde_json::json!({})
    };
    let mut config = opencode_config_to_v1_view(tool_key, config_path, existing)?;

    // Ensure parent directory exists
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config directory: {}", e))?;
    }

    // Get or create the MCP servers field, supporting nested paths like `mcp.servers`.
    let mcp_servers = ensure_json_object_path(&mut config, field)?;

    // Build server config based on type and format config
    let server_config =
        build_json_server_config(server, format_config, enabled, tool_key, should_wrap_cmd)?;

    // Add/update server
    mcp_servers
        .as_object_mut()
        .ok_or(format!("{} is not a JSON object", field))?
        .insert(server.name.clone(), server_config);

    ensure_omp_mcp_schema(&mut config, tool_key)?;

    // Write back to file with pretty formatting
    // Note: json5 crate doesn't have serialization, so we write standard JSON
    // which is valid JSON5 (JSON is a subset of JSON5)
    let config = opencode_config_to_live_shape(tool_key, config_path, config)?;
    let content = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;
    std::fs::write(config_path, content)
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(())
}

/// Remove server from JSON/JSONC config file (using json5 for parsing)
fn remove_server_from_json(
    config_path: &PathBuf,
    server_name: &str,
    field: &str,
    tool_key: &str,
) -> Result<(), String> {
    if !config_path.exists() {
        return Ok(()); // Nothing to remove
    }

    let content = std::fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;
    let content = content.trim();
    if content.is_empty() {
        return Ok(()); // Empty file, nothing to remove
    }
    let parsed: Value =
        json5::from_str(content).map_err(|e| format!("Failed to parse config file: {}", e))?;
    let mut config = opencode_config_to_v1_view(tool_key, config_path, parsed)?;

    // Get the MCP servers field, supporting nested paths like `mcp.servers`.
    if let Some(mcp_servers) = get_json_value_by_path_mut(&mut config, field) {
        if let Some(servers_obj) = mcp_servers.as_object_mut() {
            servers_obj.remove(server_name);
        }
    }

    // Write back to file
    let config = opencode_config_to_live_shape(tool_key, config_path, config)?;
    let content = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;
    std::fs::write(config_path, content)
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(())
}

/// Sync server to TOML config file (using toml_edit for precise formatting)
fn sync_server_to_toml(
    config_path: &PathBuf,
    server: &McpServer,
    field: &str,
    enabled: bool,
    tool_key: &str,
    should_wrap_cmd: bool,
) -> Result<(), String> {
    use toml_edit::Item;

    if field.contains('.') {
        return Err(format!(
            "Nested TOML MCP field paths are not supported: {}",
            field
        ));
    }

    // Ensure parent directory exists
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create config directory: {}", e))?;
    }

    // Read existing config or create new document
    let mut doc = if config_path.exists() {
        let content = std::fs::read_to_string(config_path)
            .map_err(|e| format!("Failed to read config file: {}", e))?;
        if content.trim().is_empty() {
            toml_edit::DocumentMut::new()
        } else {
            content
                .parse::<toml_edit::DocumentMut>()
                .map_err(|e| format!("Failed to parse TOML config: {}", e))?
        }
    } else {
        toml_edit::DocumentMut::new()
    };

    // Ensure the servers field exists
    if !doc.contains_key(field) {
        doc[field] = toml_edit::table();
    }

    // Build server config using toml_edit
    let server_table = if tool_key == "grok" {
        build_grok_toml_server_config(server, enabled)?
    } else {
        build_toml_edit_server_config(server, should_wrap_cmd)?
    };

    // Add/update server
    doc[field][&server.name] = Item::Table(server_table);

    // Write back to file
    let content = doc.to_string();
    std::fs::write(config_path, content)
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(())
}

/// Remove server from TOML config file (using toml_edit)
fn remove_server_from_toml(
    config_path: &PathBuf,
    server_name: &str,
    field: &str,
) -> Result<(), String> {
    if field.contains('.') {
        return Err(format!(
            "Nested TOML MCP field paths are not supported: {}",
            field
        ));
    }

    if !config_path.exists() {
        return Ok(()); // Nothing to remove
    }

    let content = std::fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;

    let mut doc = match content.parse::<toml_edit::DocumentMut>() {
        Ok(doc) => doc,
        Err(_) => return Ok(()), // Can't parse, nothing to remove
    };

    // Get the MCP servers field and remove the server
    if let Some(servers) = doc.get_mut(field).and_then(|s| s.as_table_mut()) {
        servers.remove(server_name);
    }

    // Write back to file
    let content = doc.to_string();
    std::fs::write(config_path, content)
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(())
}

/// Build TOML server configuration using toml_edit
fn build_toml_edit_server_config(
    server: &McpServer,
    should_wrap_cmd: bool,
) -> Result<toml_edit::Table, String> {
    use toml_edit::{Array, Item, Table};

    let mut t = Table::new();

    match server.server_type.as_str() {
        "stdio" => {
            let command = server
                .server_config
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or("stdio server requires 'command' field")?;

            let args: Vec<String> = server
                .server_config
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();

            let (final_command, final_args) = if should_wrap_cmd {
                use super::command_normalize;
                let temp_config = serde_json::json!({
                    "type": "stdio",
                    "command": command,
                    "args": args
                });
                let wrapped =
                    command_normalize::wrap_cmd_c_for_target(&temp_config, should_wrap_cmd);
                let cmd = wrapped
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or(command)
                    .to_string();
                let a: Vec<String> = wrapped
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or(args.clone());
                (cmd, a)
            } else {
                (command.to_string(), args)
            };

            // Codex/Kimi TOML schemas have no `type` key: Codex infers the
            // transport from `command`/`url` (RawMcpServerConfig), and Kimi
            // Code CLI discriminates on `transport` instead. Writing `type`
            // makes Codex report an unrecognized-setting warning.
            t["command"] = toml_edit::value(&final_command);

            // Build args array (inline format)
            if !final_args.is_empty() {
                let mut arr = Array::default();
                for a in &final_args {
                    arr.push(a.as_str());
                }
                t["args"] = Item::Value(toml_edit::Value::Array(arr));
            }

            // Build env as sub-table
            if let Some(env) = server.server_config.get("env").and_then(|v| v.as_object()) {
                let mut env_tbl = Table::new();
                for (k, v) in env.iter() {
                    if let Some(s) = v.as_str() {
                        env_tbl[&k[..]] = toml_edit::value(s);
                    }
                }
                if !env_tbl.is_empty() {
                    t["env"] = Item::Table(env_tbl);
                }
            }
        }
        "http" | "sse" => {
            let url = server
                .server_config
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or(format!(
                    "{} server requires 'url' field",
                    server.server_type
                ))?;

            // See the stdio branch: no `type` key. Codex only has a
            // streamable_http transport inferred from `url` (no `sse`);
            // Kimi discriminates on `transport` and auto-detects `http`.
            t["url"] = toml_edit::value(url);

            // Build http_headers as sub-table (Codex uses http_headers, not headers)
            if let Some(headers) = server
                .server_config
                .get("headers")
                .and_then(|v| v.as_object())
            {
                let mut h_tbl = Table::new();
                for (k, v) in headers.iter() {
                    if let Some(s) = v.as_str() {
                        h_tbl[&k[..]] = toml_edit::value(s);
                    }
                }
                if !h_tbl.is_empty() {
                    t["http_headers"] = Item::Table(h_tbl);
                }
            }
        }
        _ => return Err(format!("Unknown server type: {}", server.server_type)),
    }

    // Codex supports the same second-based timeout keys as Grok.
    // Leave unset so Codex keeps its own defaults (startup 10s / tool 60s).
    copy_optional_toml_fields(
        &mut t,
        &server.server_config,
        &["startup_timeout_sec", "tool_timeout_sec"],
    )?;

    // Codex does not recognize `toolCallTimeoutMs` (it warns and ignores it).
    // Convert a positive millisecond timeout to Codex's native seconds field
    // unless the stored config already sets `tool_timeout_sec`; keep fractional
    // seconds (e.g. 250ms -> 0.25) and never mutate the shared stored config.
    if !t.contains_key("tool_timeout_sec") {
        if let Some(milliseconds) = server
            .server_config
            .get("toolCallTimeoutMs")
            .and_then(Value::as_f64)
            .filter(|milliseconds| *milliseconds > 0.0)
        {
            t["tool_timeout_sec"] = toml_edit::value(milliseconds / 1000.0);
        }
    }

    Ok(t)
}

/// Build the official Grok MCP schema. Grok does not use Codex's `type` or
/// `http_headers` fields and must keep npm commands unwrapped on every target.
fn build_grok_toml_server_config(
    server: &McpServer,
    enabled: bool,
) -> Result<toml_edit::Table, String> {
    use toml_edit::{Array, Item, Table};

    let mut table = Table::new();
    match server.server_type.as_str() {
        "stdio" => {
            let command = server
                .server_config
                .get("command")
                .and_then(Value::as_str)
                .ok_or("stdio server requires 'command' field")?;
            table["command"] = toml_edit::value(command);

            if let Some(args) = server.server_config.get("args").and_then(Value::as_array) {
                let mut array = Array::new();
                for argument in args.iter().filter_map(Value::as_str) {
                    array.push(argument);
                }
                table["args"] = Item::Value(toml_edit::Value::Array(array));
            }
            if let Some(env) = server.server_config.get("env").and_then(Value::as_object) {
                let mut env_table = Table::new();
                for (key, value) in env {
                    if let Some(value) = value.as_str() {
                        env_table[key] = toml_edit::value(value);
                    }
                }
                table["env"] = Item::Table(env_table);
            }
            copy_optional_toml_fields(
                &mut table,
                &server.server_config,
                &[
                    "cwd",
                    "startup_timeout_sec",
                    "tool_timeout_sec",
                    "tool_timeouts",
                ],
            )?;
        }
        "http" | "sse" => {
            let url = server
                .server_config
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{} server requires 'url' field", server.server_type))?;
            table["url"] = toml_edit::value(url);
            if let Some(headers) = server
                .server_config
                .get("headers")
                .and_then(Value::as_object)
            {
                let mut headers_table = Table::new();
                for (key, value) in headers {
                    if let Some(value) = value.as_str() {
                        headers_table[key] = toml_edit::value(value);
                    }
                }
                table["headers"] = Item::Table(headers_table);
            }
            copy_optional_toml_fields(
                &mut table,
                &server.server_config,
                &["bearer_token_env_var"],
            )?;
        }
        _ => return Err(format!("Unknown server type: {}", server.server_type)),
    }
    table["enabled"] = toml_edit::value(enabled);
    Ok(table)
}

fn copy_optional_toml_fields(
    table: &mut toml_edit::Table,
    config: &Value,
    field_names: &[&str],
) -> Result<(), String> {
    for field_name in field_names {
        if let Some(value) = config.get(*field_name).filter(|value| !value.is_null()) {
            table[field_name] = json_to_toml_item(value)?;
        }
    }
    Ok(())
}

fn json_to_toml_item(value: &Value) -> Result<toml_edit::Item, String> {
    let serialized = toml::to_string(&serde_json::json!({ "holder": value }))
        .map_err(|error| format!("Failed to serialize MCP TOML field: {error}"))?;
    let mut document = serialized
        .parse::<toml_edit::DocumentMut>()
        .map_err(|error| format!("Failed to build MCP TOML field: {error}"))?;
    document
        .remove("holder")
        .ok_or_else(|| "Failed to build MCP TOML field".to_string())
}

/// Build JSON server configuration from McpServer
/// Applies format conversion if format_config is provided
fn build_json_server_config(
    server: &McpServer,
    format_config: Option<&McpFormatConfig>,
    enabled: bool,
    tool_key: &str,
    should_wrap_cmd: bool,
) -> Result<Value, String> {
    match server.server_type.as_str() {
        "stdio" => build_stdio_config(server, format_config, enabled, tool_key, should_wrap_cmd),
        "http" | "sse" => build_http_config(server, format_config, enabled, tool_key),
        _ => Err(format!("Unknown server type: {}", server.server_type)),
    }
}

fn detect_server_type_with_format_config(
    server_config: &Value,
    format_config: &McpFormatConfig,
) -> String {
    if let Some(tool_type) = server_config.get("type").and_then(|v| v.as_str()) {
        return format_config.map_type_from_tool(tool_type);
    }

    if server_config.get("command").is_some() {
        return "stdio".to_string();
    }

    if format_config.infer_remote_type_from_url_fields_when_type_missing {
        if let Some(server_type) = format_config.infer_remote_type_from_url_fields(server_config) {
            if server_type == "sse" {
                // When the tool omits `type`, treat a plain `url` as the generic HTTP fallback.
                return "http".to_string();
            }
            return server_type;
        }
        if ["httpUrl", "serverUrl", "url"]
            .iter()
            .any(|field| server_config.get(*field).is_some())
        {
            return "http".to_string();
        }
    }

    format_config.map_type_from_tool(format_config.default_tool_type)
}

fn extract_remote_url_with_format_config<'a>(
    server_config: &'a Value,
    format_config: &McpFormatConfig,
    server_type: &str,
) -> Option<&'a str> {
    let preferred_field = format_config.remote_url_field_for_type(server_type);

    if let Some(url) = server_config.get(preferred_field).and_then(|v| v.as_str()) {
        return Some(url);
    }

    if matches!(server_type, "http" | "sse") && preferred_field != "url" {
        for fallback_field in ["httpUrl", "serverUrl", "url"] {
            if fallback_field == preferred_field {
                continue;
            }
            if let Some(url) = server_config.get(fallback_field).and_then(|v| v.as_str()) {
                return Some(url);
            }
        }
    }

    None
}

/// Fields the central MCP model owns, or that spell the same fact differently
/// in another tool's schema. Everything else on an OmO entry is passed through
/// verbatim so a scan → edit → sync round trip does not drop `lifecycle`,
/// `idleTimeoutMin`, `includeTools`, and the rest of OmO's server options.
/// `enabled` is excluded too: the sync target list decides whether the entry is
/// written at all, and a stale `false` imported from Kimi must not disable the
/// server in OmO.
const OMO_NON_PASSTHROUGH_FIELDS: [&str; 18] = [
    "name",
    "id",
    "type",
    "command",
    "args",
    "env",
    "environment",
    "url",
    "httpUrl",
    "serverUrl",
    "headers",
    "http_headers",
    "transport",
    "startup_timeout_sec",
    "tool_timeout_sec",
    "bearer_token_env_var",
    "bearerTokenEnvVar",
    "enabled",
];

/// Writes an OmO server entry: the standard fields are already in `result`;
/// this adds the tool-specific ones. The two millisecond timeouts are the only
/// values the UI owns, so they are validated (positive integers) and omitted
/// otherwise, letting the engine apply its defaults (`connectTimeoutMs` 15000,
/// `requestTimeoutMs` 30000).
fn apply_omo_server_fields(result: &mut Value, server_config: &Value) {
    let Some(result_object) = result.as_object_mut() else {
        return;
    };
    let Some(config_object) = server_config.as_object() else {
        return;
    };

    for (key, value) in config_object {
        if value.is_null()
            || OMO_NON_PASSTHROUGH_FIELDS.contains(&key.as_str())
            || key == "connectTimeoutMs"
            || key == "requestTimeoutMs"
        {
            continue;
        }
        // `cwd` is a host-local path. WSL/SSH post-processing rewrites only
        // `command`, so a Windows path would point the remote OmO at a
        // directory that does not exist there.
        if key == "cwd" {
            continue;
        }
        result_object.insert(key.clone(), value.clone());
    }

    for field in ["connectTimeoutMs", "requestTimeoutMs"] {
        if let Some(millis) = server_config
            .get(field)
            .and_then(Value::as_u64)
            .filter(|millis| *millis > 0)
        {
            result_object.insert(field.to_string(), Value::from(millis));
        }
    }
}

/// Build stdio server configuration
fn build_stdio_config(
    server: &McpServer,
    format_config: Option<&McpFormatConfig>,
    enabled: bool,
    tool_key: &str,
    should_wrap_cmd: bool,
) -> Result<Value, String> {
    let command = server
        .server_config
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or("stdio server requires 'command' field")?;

    let args: Vec<String> = server
        .server_config
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let env = server.server_config.get("env").cloned();

    if tool_key == "openclaw" {
        let mut result = server
            .server_config
            .as_object()
            .cloned()
            .unwrap_or_default();

        result.insert("type".to_string(), Value::String("stdio".to_string()));
        result.insert("command".to_string(), Value::String(command.to_string()));
        result.insert(
            "args".to_string(),
            Value::Array(args.into_iter().map(Value::String).collect()),
        );

        if let Some(env_val) = env {
            if env_val.is_object() && !env_val.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                result.insert("env".to_string(), env_val);
            } else {
                result.remove("env");
            }
        } else {
            result.remove("env");
        }

        // A server can be enabled for both OmO and OpenClaw. These keys are
        // OmO-only; OpenClaw's full-config passthrough would otherwise copy
        // them into openclaw.json.
        result.remove("connectTimeoutMs");
        result.remove("requestTimeoutMs");

        return Ok(Value::Object(result));
    }

    if tool_key == "kimi" {
        return build_kimi_stdio_config(server, command, args, env, enabled, should_wrap_cmd);
    }

    // Apply format conversion if config is provided
    if let Some(config) = format_config {
        let mut result = serde_json::Map::new();

        // Map server type
        let mapped_type = config.map_type_to_tool("stdio");
        result.insert("type".to_string(), Value::String(mapped_type.to_string()));

        // Merge command and args if needed
        if config.merge_command_args {
            let mut command_array = vec![Value::String(command.to_string())];
            command_array.extend(args.into_iter().map(Value::String));

            let command_array = command_normalize::wrap_cmd_c_opencode_array_for_target(
                &command_array,
                should_wrap_cmd,
            );
            result.insert("command".to_string(), Value::Array(command_array));
        } else {
            // Standard command + args format with format_config
            // Build result first, then wrap for Windows
            let temp_result = serde_json::json!({
                "type": "stdio",
                "command": command,
                "args": args,
            });
            let temp_result =
                command_normalize::wrap_cmd_c_for_target(&temp_result, should_wrap_cmd);

            // Extract wrapped command and args
            let final_command = temp_result
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or(command);
            let final_args = temp_result
                .get("args")
                .cloned()
                .unwrap_or(Value::Array(vec![]));

            result.insert(
                "command".to_string(),
                Value::String(final_command.to_string()),
            );
            result.insert("args".to_string(), final_args);
        }

        // Add environment variables with the correct field name
        if let Some(env_val) = env {
            if env_val.is_object() && !env_val.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                result.insert(config.env_field.to_string(), env_val);
            }
        }

        // Add enabled field if required
        if config.requires_enabled {
            result.insert("enabled".to_string(), Value::Bool(enabled));
        }

        // Add timeout field if supported
        if config.supports_timeout {
            if let Some(timeout) = server.timeout {
                result.insert(
                    config.timeout_field.to_string(),
                    Value::Number(timeout.into()),
                );
            }
        }

        Ok(Value::Object(result))
    } else {
        // Standard format (Claude Code, Gemini CLI, etc.)
        let mut result = serde_json::json!({
            "type": "stdio",
            "command": command,
            "args": args,
        });

        if let Some(env_val) = env {
            if env_val.is_object() && !env_val.as_object().map(|o| o.is_empty()).unwrap_or(true) {
                result["env"] = env_val;
            }
        }

        let mut result = command_normalize::wrap_cmd_c_for_target(&result, should_wrap_cmd);

        if tool_key == "omo_native" {
            apply_omo_server_fields(&mut result, &server.server_config);
        }

        Ok(result)
    }
}

/// Build HTTP/SSE server configuration
fn build_http_config(
    server: &McpServer,
    format_config: Option<&McpFormatConfig>,
    enabled: bool,
    tool_key: &str,
) -> Result<Value, String> {
    let url = server
        .server_config
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or(format!(
            "{} server requires 'url' field",
            server.server_type
        ))?;

    let headers = server.server_config.get("headers").cloned();

    if tool_key == "openclaw" {
        let mut result = server
            .server_config
            .as_object()
            .cloned()
            .unwrap_or_default();

        result.insert(
            "type".to_string(),
            Value::String(server.server_type.clone()),
        );
        result.insert("url".to_string(), Value::String(url.to_string()));

        if let Some(headers_val) = headers {
            if headers_val.is_object()
                && !headers_val
                    .as_object()
                    .map(|o| o.is_empty())
                    .unwrap_or(true)
            {
                result.insert("headers".to_string(), headers_val);
            } else {
                result.remove("headers");
            }
        } else {
            result.remove("headers");
        }

        // OmO-only keys must not ride along into OpenClaw's config.
        result.remove("connectTimeoutMs");
        result.remove("requestTimeoutMs");

        return Ok(Value::Object(result));
    }

    if tool_key == "kimi" {
        return build_kimi_http_config(server, url, headers, enabled);
    }

    // Apply format conversion if config is provided
    if let Some(config) = format_config {
        let mut result = serde_json::Map::new();

        // Map server type
        let mapped_type = config.map_type_to_tool(&server.server_type);
        result.insert("type".to_string(), Value::String(mapped_type.to_string()));
        let url_field = config.remote_url_field_for_type(&server.server_type);
        result.insert(url_field.to_string(), Value::String(url.to_string()));

        if let Some(headers_val) = headers {
            if headers_val.is_object()
                && !headers_val
                    .as_object()
                    .map(|o| o.is_empty())
                    .unwrap_or(true)
            {
                result.insert("headers".to_string(), headers_val);
            }
        }

        // Add enabled field if required
        if config.requires_enabled {
            result.insert("enabled".to_string(), Value::Bool(enabled));
        }

        // Add timeout field if supported
        if config.supports_timeout {
            if let Some(timeout) = server.timeout {
                result.insert(
                    config.timeout_field.to_string(),
                    Value::Number(timeout.into()),
                );
            }
        }

        Ok(Value::Object(result))
    } else {
        // Standard format (Claude Code, Gemini CLI, etc.)
        let mut result = serde_json::json!({
            "type": &server.server_type,
            "url": url,
        });

        if let Some(headers_val) = headers {
            if headers_val.is_object()
                && !headers_val
                    .as_object()
                    .map(|o| o.is_empty())
                    .unwrap_or(true)
            {
                result["headers"] = headers_val;
            }
        }

        if tool_key == "omo_native" {
            apply_omo_server_fields(&mut result, &server.server_config);
        }

        Ok(result)
    }
}

/// Kimi Code CLI uses millisecond timeout fields (`startupTimeoutMs` /
/// `toolTimeoutMs`, clamped to 1..=2147483647); the central store keeps the
/// Codex/Grok-style second-based `startup_timeout_sec` / `tool_timeout_sec`.
const KIMI_MAX_TIMEOUT_MS: i64 = 2_147_483_647;

fn kimi_timeout_ms_value_from_seconds(config: &Value, field: &str) -> Option<Value> {
    let seconds = config.get(field)?.as_f64()?;
    let millis = (seconds * 1000.0).round() as i64;
    if !(1..=KIMI_MAX_TIMEOUT_MS).contains(&millis) {
        return None;
    }
    Some(Value::Number(millis.into()))
}

/// Inverse of [`kimi_timeout_ms_value_from_seconds`]: convert a Kimi
/// millisecond value back into the central second-based field. Whole seconds
/// stay integers so round trips keep the stored shape stable.
fn kimi_seconds_value_from_ms(ms: f64) -> Value {
    if ms % 1000.0 == 0.0 {
        Value::from((ms / 1000.0) as i64)
    } else {
        Value::from(ms / 1000.0)
    }
}

/// Build a Kimi Code CLI stdio entry for `<root>/mcp.json`.
///
/// Kimi's schema infers `transport: "stdio"` from the `command` field, so the
/// discriminator is omitted. `enabled` and the millisecond timeouts are written
/// explicitly; `cwd` is passed through when the central config carries one.
fn build_kimi_stdio_config(
    server: &McpServer,
    command: &str,
    args: Vec<String>,
    env: Option<Value>,
    enabled: bool,
    should_wrap_cmd: bool,
) -> Result<Value, String> {
    let temp_result = serde_json::json!({
        "command": command,
        "args": args,
    });
    let wrapped = command_normalize::wrap_cmd_c_for_target(&temp_result, should_wrap_cmd);

    let mut result = serde_json::Map::new();
    result.insert(
        "command".to_string(),
        wrapped
            .get("command")
            .cloned()
            .unwrap_or(Value::String(command.to_string())),
    );
    result.insert(
        "args".to_string(),
        wrapped
            .get("args")
            .cloned()
            .unwrap_or_else(|| Value::Array(vec![])),
    );

    if let Some(env_val) = env {
        if env_val.is_object() && !env_val.as_object().is_some_and(|o| o.is_empty()) {
            result.insert("env".to_string(), env_val);
        }
    }

    if let Some(cwd) = server
        .server_config
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty())
    {
        result.insert("cwd".to_string(), Value::String(cwd.to_string()));
    }

    result.insert("enabled".to_string(), Value::Bool(enabled));
    for (target, source) in [
        ("startupTimeoutMs", "startup_timeout_sec"),
        ("toolTimeoutMs", "tool_timeout_sec"),
    ] {
        if let Some(ms) = kimi_timeout_ms_value_from_seconds(&server.server_config, source) {
            result.insert(target.to_string(), ms);
        }
    }

    Ok(Value::Object(result))
}

/// Build a Kimi Code CLI HTTP/SSE entry for `<root>/mcp.json`.
///
/// Kimi infers `transport: "http"` from `url`, but has no `url` -> `sse`
/// inference, so SSE entries must carry the explicit discriminator.
fn build_kimi_http_config(
    server: &McpServer,
    url: &str,
    headers: Option<Value>,
    enabled: bool,
) -> Result<Value, String> {
    let mut result = serde_json::Map::new();
    if server.server_type == "sse" {
        result.insert("transport".to_string(), Value::String("sse".to_string()));
    }
    result.insert("url".to_string(), Value::String(url.to_string()));

    if let Some(headers_val) = headers {
        if headers_val.is_object() && !headers_val.as_object().is_some_and(|o| o.is_empty()) {
            result.insert("headers".to_string(), headers_val);
        }
    }

    if let Some(bearer_env) = server
        .server_config
        .get("bearer_token_env_var")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    {
        result.insert(
            "bearerTokenEnvVar".to_string(),
            Value::String(bearer_env.to_string()),
        );
    }

    result.insert("enabled".to_string(), Value::Bool(enabled));
    for (target, source) in [
        ("startupTimeoutMs", "startup_timeout_sec"),
        ("toolTimeoutMs", "tool_timeout_sec"),
    ] {
        if let Some(ms) = kimi_timeout_ms_value_from_seconds(&server.server_config, source) {
            result.insert(target.to_string(), ms);
        }
    }

    Ok(Value::Object(result))
}

/// Import MCP servers from a tool's config file
pub fn import_servers_from_tool(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Result<Vec<McpServer>, String> {
    let config_path = resolve_mcp_config_path_with_db(db, tool)
        .ok_or_else(|| format!("Tool {} does not support MCP", tool.key))?;
    import_servers_from_path(tool, &config_path)
}

pub async fn import_servers_from_tool_async(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Result<Vec<McpServer>, String> {
    let config_path = resolve_mcp_config_path_with_db_async(db, tool)
        .await
        .ok_or_else(|| format!("Tool {} does not support MCP", tool.key))?;
    import_servers_from_path(tool, &config_path)
}

pub(crate) fn import_servers_from_path(
    tool: &RuntimeTool,
    config_path: &PathBuf,
) -> Result<Vec<McpServer>, String> {
    if !config_path.exists() {
        return Ok(vec![]);
    }

    let format = tool.mcp_config_format.as_deref().unwrap_or("json");
    let field = tool.mcp_field.as_deref().unwrap_or("mcpServers");
    let format_config = get_format_config(&tool.key);

    match format {
        // json5 handles both standard JSON and JSONC (with comments, trailing commas)
        "json" | "jsonc" if tool.key == "kimi" => import_servers_from_kimi(config_path),
        "json" | "jsonc" => import_servers_from_json(config_path, field, format_config, &tool.key),
        "toml" => import_servers_from_toml(config_path, field, &tool.key),
        "yaml" => match tool.key.as_str() {
            "hermes" => super::hermes_mcp::import_servers_from_hermes(config_path),
            _ => Ok(vec![]),
        },
        "cordis" => match tool.key.as_str() {
            "dsh" => super::cordis_patch::import_servers_from_cordis(config_path),
            _ => Ok(vec![]),
        },
        _ => Err(format!("Unsupported config format: {}", format)),
    }
}

/// Import MCP servers from Kimi Code CLI's `<root>/mcp.json`.
///
/// Differences from the standard Claude-style parser:
/// - the transport discriminator is `transport` (with `command`/`url` fallback
///   inference), not `type`;
/// - millisecond timeouts (`startupTimeoutMs`/`toolTimeoutMs`) convert back to
///   the central second-based fields;
/// - `enabled`, `cwd`, and `bearerTokenEnvVar` are kept in `server_config` so
///   re-syncing does not drop them.
fn import_servers_from_kimi(config_path: &PathBuf) -> Result<Vec<McpServer>, String> {
    let content = std::fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;
    let content = content.trim();
    if content.is_empty() {
        return Ok(vec![]);
    }
    let config: Value =
        json5::from_str(content).map_err(|e| format!("Failed to parse config file: {}", e))?;

    let Some(servers_obj) = config.get("mcpServers").and_then(Value::as_object) else {
        return Ok(vec![]);
    };

    let now = now_ms();
    let mut servers = Vec::new();

    for (name, entry) in servers_obj {
        let Some(server) = parse_kimi_server_config(name, entry, now) else {
            continue;
        };
        servers.push(server);
    }

    Ok(servers)
}

fn kimi_transport_to_server_type(entry: &Value) -> Option<String> {
    if let Some(transport) = entry.get("transport").and_then(Value::as_str) {
        return match transport {
            "stdio" | "http" | "sse" => Some(transport.to_string()),
            _ => None,
        };
    }
    if entry.get("command").is_some() {
        return Some("stdio".to_string());
    }
    if entry.get("url").is_some() {
        return Some("http".to_string());
    }
    None
}

fn kimi_copy_seconds_timeouts(entry: &Value, unified: &mut serde_json::Map<String, Value>) {
    for (target, source) in [
        ("startup_timeout_sec", "startupTimeoutMs"),
        ("tool_timeout_sec", "toolTimeoutMs"),
    ] {
        if let Some(ms) = entry.get(source).and_then(Value::as_f64) {
            unified.insert(target.to_string(), kimi_seconds_value_from_ms(ms));
        }
    }
}

fn parse_kimi_server_config(name: &str, entry: &Value, now: i64) -> Option<McpServer> {
    let server_type = kimi_transport_to_server_type(entry)?;

    let mut unified_config = serde_json::Map::new();
    match server_type.as_str() {
        "stdio" => {
            let command = entry.get("command").and_then(Value::as_str)?;
            unified_config.insert("command".to_string(), Value::String(command.to_string()));
            if let Some(args) = entry.get("args").and_then(Value::as_array) {
                if !args.is_empty() {
                    unified_config.insert("args".to_string(), Value::Array(args.clone()));
                }
            }
            if let Some(env_val) = entry.get("env") {
                if env_val.as_object().is_some_and(|o| !o.is_empty()) {
                    unified_config.insert("env".to_string(), env_val.clone());
                }
            }
            if let Some(cwd) = entry.get("cwd").and_then(Value::as_str) {
                if !cwd.is_empty() {
                    unified_config.insert("cwd".to_string(), Value::String(cwd.to_string()));
                }
            }
            // Normalize for database storage (strip any cmd /c wrapper).
            let Value::Object(unwrapped) =
                command_normalize::unwrap_cmd_c(&Value::Object(unified_config))
            else {
                return None;
            };
            unified_config = unwrapped;
        }
        "http" | "sse" => {
            let url = entry.get("url").and_then(Value::as_str)?;
            unified_config.insert("url".to_string(), Value::String(url.to_string()));
            if let Some(headers_val) = entry.get("headers") {
                if headers_val.as_object().is_some_and(|o| !o.is_empty()) {
                    unified_config.insert("headers".to_string(), headers_val.clone());
                }
            }
            if let Some(bearer_env) = entry.get("bearerTokenEnvVar").and_then(Value::as_str) {
                if !bearer_env.is_empty() {
                    unified_config.insert(
                        "bearer_token_env_var".to_string(),
                        Value::String(bearer_env.to_string()),
                    );
                }
            }
        }
        _ => return None,
    }

    if let Some(enabled) = entry.get("enabled").and_then(Value::as_bool) {
        unified_config.insert("enabled".to_string(), Value::Bool(enabled));
    }
    kimi_copy_seconds_timeouts(entry, &mut unified_config);

    Some(McpServer {
        id: String::new(),
        name: name.to_string(),
        server_type,
        server_config: Value::Object(unified_config),
        enabled_tools: vec![],
        sync_details: None,
        description: None,
        user_group: None,
        user_note: None,
        tags: vec![],
        timeout: None,
        sort_index: 0,
        management_enabled: true,
        disabled_previous_tools: Vec::new(),
        created_at: now,
        updated_at: now,
    })
}

/// Import servers from JSON/JSONC config file (using json5 for parsing)
fn import_servers_from_json(
    config_path: &PathBuf,
    field: &str,
    format_config: Option<&McpFormatConfig>,
    tool_key: &str,
) -> Result<Vec<McpServer>, String> {
    let content = std::fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;
    let content = content.trim();
    if content.is_empty() {
        return Ok(vec![]);
    }
    let parsed: Value =
        json5::from_str(content).map_err(|e| format!("Failed to parse config file: {}", e))?;
    // A V2 OpenCode file keeps its servers under `mcp.servers`; parse the V1 view
    // so the shared field-based reader sees them.
    let config = opencode_config_to_v1_view(tool_key, config_path, parsed)?;

    parse_mcp_servers_from_value(&config, field, format_config)
}

/// Parse MCP servers from a JSON Value
fn parse_mcp_servers_from_value(
    config: &Value,
    field: &str,
    format_config: Option<&McpFormatConfig>,
) -> Result<Vec<McpServer>, String> {
    let Some(mcp_servers) = get_json_value_by_path(config, field) else {
        return Ok(vec![]);
    };

    let Some(servers_obj) = mcp_servers.as_object() else {
        return Ok(vec![]);
    };

    let now = now_ms();
    let mut servers = Vec::new();

    for (name, server_config) in servers_obj {
        // Parse the server with format conversion if needed
        if let Some(server) = parse_server_config(name, server_config, format_config, now) {
            servers.push(server);
        }
    }

    Ok(servers)
}

/// Parse a single server config, applying format conversion if needed
fn parse_server_config(
    name: &str,
    server_config: &Value,
    format_config: Option<&McpFormatConfig>,
    now: i64,
) -> Option<McpServer> {
    if let Some(config) = format_config {
        // Tool-specific format - convert to unified format
        parse_server_with_format_config(name, server_config, config, now)
    } else {
        // Standard format
        parse_standard_server_config(name, server_config, now)
    }
}

/// Parse server config with format conversion
fn parse_server_with_format_config(
    name: &str,
    server_config: &Value,
    format_config: &McpFormatConfig,
    now: i64,
) -> Option<McpServer> {
    // Get the tool-specific type and convert to unified type
    let server_type = detect_server_type_with_format_config(server_config, format_config);

    // Build unified server_config
    let unified_config = if server_type == "stdio" {
        // Handle command array -> command + args conversion
        let command_val = server_config.get("command")?;

        let (command, args) = if format_config.merge_command_args {
            // Command is an array: ["npx", "-y", "pkg"] or ["cmd", "/c", "npx", "-y", "pkg"]
            if let Some(arr) = command_val.as_array() {
                if arr.is_empty() {
                    return None;
                }
                // Unwrap cmd /c if present (for OpenCode array format)
                let unwrapped = command_normalize::unwrap_cmd_c_opencode_array(arr);
                let cmd = unwrapped.first()?.as_str()?.to_string();
                let args: Vec<Value> = unwrapped[1..].iter().cloned().collect();
                (cmd, args)
            } else if let Some(cmd) = command_val.as_str() {
                // Fallback: command is a string
                (cmd.to_string(), vec![])
            } else {
                return None;
            }
        } else {
            // Standard format: command is string, args is separate
            let cmd = command_val.as_str()?.to_string();
            let args = server_config
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| arr.clone())
                .unwrap_or_default();
            (cmd, args)
        };

        // Get environment variables with the correct field name
        let env = server_config.get(format_config.env_field).cloned();

        let mut result = serde_json::json!({
            "command": command,
            "args": args,
        });
        if let Some(env_val) = env {
            if !env_val.is_null() {
                result["env"] = env_val;
            }
        }

        // Unwrap cmd /c for import (normalize for database storage)
        command_normalize::unwrap_cmd_c(&result)
    } else {
        // HTTP/SSE type
        let url =
            extract_remote_url_with_format_config(server_config, format_config, &server_type)?;
        // ZCode accepts `http_headers` as an alias and its own desktop app
        // writes that spelling, so read both or the headers would be dropped
        // on every import.
        let headers = server_config
            .get("headers")
            .or_else(|| server_config.get("http_headers"))
            .cloned();

        let mut result = serde_json::json!({
            "url": url,
        });
        if let Some(headers_val) = headers {
            if !headers_val.is_null() {
                result["headers"] = headers_val;
            }
        }
        result
    };

    Some(McpServer {
        id: String::new(),
        name: name.to_string(),
        server_type: server_type.to_string(),
        server_config: unified_config,
        enabled_tools: vec![],
        sync_details: None,
        description: None,
        user_group: None,
        user_note: None,
        tags: vec![],
        // Without reading the timeout back, re-importing a server that was
        // exported from this app would silently reset it to the default.
        timeout: read_server_timeout(server_config, format_config),
        sort_index: 0,
        management_enabled: true,
        disabled_previous_tools: Vec::new(),
        created_at: now,
        updated_at: now,
    })
}

/// Reads a server's timeout back from its format-specific field.
fn read_server_timeout(
    server_config: &Value,
    format_config: &McpFormatConfig,
) -> Option<i64> {
    if !format_config.supports_timeout {
        return None;
    }
    server_config.get(format_config.timeout_field)?.as_i64()
}

/// Parse standard server config (no format conversion needed)
/// Used by Claude Code, Gemini CLI, etc.
fn parse_standard_server_config(name: &str, server_config: &Value, now: i64) -> Option<McpServer> {
    // Detect server type: check explicit "type" field first, fall back to field presence
    let server_type = server_config
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| {
            if server_config.get("command").is_some() {
                "stdio"
            } else if server_config.get("url").is_some() {
                "http"
            } else {
                "stdio" // Default to stdio
            }
        });

    // Unwrap cmd /c for import (normalize for database storage)
    let normalized_config = if server_type == "stdio" {
        command_normalize::unwrap_cmd_c(server_config)
    } else {
        server_config.clone()
    };

    Some(McpServer {
        id: String::new(),
        name: name.to_string(),
        server_type: server_type.to_string(),
        server_config: normalized_config,
        enabled_tools: vec![],
        sync_details: None,
        description: None,
        user_group: None,
        user_note: None,
        tags: vec![],
        timeout: None,
        sort_index: 0,
        management_enabled: true,
        disabled_previous_tools: Vec::new(),
        created_at: now,
        updated_at: now,
    })
}

/// Import MCP servers from a Claude Code plugin's `.mcp.json` file.
///
/// Plugin `.mcp.json` uses a flat format: `{ "server-name": { "type": "http", "url": "..." } }`
/// i.e. the root object IS the mcpServers map (no wrapper field).
pub fn import_servers_from_plugin_mcp_json(
    path: &std::path::Path,
) -> Result<Vec<McpServer>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }

    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read plugin .mcp.json: {}", e))?;
    let content = content.trim();
    if content.is_empty() {
        return Ok(vec![]);
    }

    let root: serde_json::Value =
        json5::from_str(content).map_err(|e| format!("Failed to parse plugin .mcp.json: {}", e))?;

    let Some(obj) = root.as_object() else {
        return Ok(vec![]);
    };

    let now = now_ms();
    let mut servers = Vec::new();

    for (name, server_config) in obj {
        // Reuse the standard parser (same format as Claude Code mcpServers entries)
        if let Some(server) = parse_standard_server_config(name, server_config, now) {
            servers.push(server);
        }
    }

    Ok(servers)
}

/// Import MCP servers from an Antigravity plugin's `mcp_config.json` (or the
/// shared Antigravity user MCP config).
///
/// The standard shape is `{ "mcpServers": { ... } }`. Some early plugin
/// bundles wrote the server map flat at the top level, so keep a defensive
/// fallback limited to entries that actually look like MCP server definitions.
pub fn import_servers_from_antigravity_plugin_mcp_json(
    path: &std::path::Path,
) -> Result<Vec<McpServer>, String> {
    if !path.exists() {
        return Ok(vec![]);
    }

    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read Antigravity plugin mcp_config.json: {}", e))?;
    let content = content.trim();
    if content.is_empty() {
        return Ok(vec![]);
    }

    let root: Value = json5::from_str(content)
        .map_err(|e| format!("Failed to parse Antigravity plugin mcp_config.json: {}", e))?;

    if root.get("mcpServers").is_some() {
        return parse_mcp_servers_from_value(&root, "mcpServers", Some(&ANTIGRAVITY_FORMAT));
    }

    let Some(object) = root.as_object() else {
        return Ok(vec![]);
    };
    let now = now_ms();
    let mut servers = Vec::new();
    for (name, server_config) in object {
        let Some(entry) = server_config.as_object() else {
            continue;
        };
        let looks_like_server = ["command", "url", "serverUrl", "httpUrl"]
            .iter()
            .any(|field| entry.contains_key(*field));
        if !looks_like_server {
            continue;
        }
        if let Some(server) =
            parse_server_config(name, server_config, Some(&ANTIGRAVITY_FORMAT), now)
        {
            servers.push(server);
        }
    }

    Ok(servers)
}

/// Import servers from TOML config file
fn import_servers_from_toml(
    config_path: &PathBuf,
    field: &str,
    tool_key: &str,
) -> Result<Vec<McpServer>, String> {
    if field.contains('.') {
        return Err(format!(
            "Nested TOML MCP field paths are not supported: {}",
            field
        ));
    }

    let content = std::fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;
    let content_trimmed = content.trim();
    if content_trimmed.is_empty() {
        return Ok(vec![]);
    }
    let config: toml::Table = content_trimmed
        .parse()
        .map_err(|e| format!("Failed to parse TOML config: {}", e))?;

    let Some(toml::Value::Table(servers_table)) = config.get(field) else {
        return Ok(vec![]);
    };

    let now = now_ms();
    let mut servers = Vec::new();

    for (name, server_config) in servers_table {
        let toml::Value::Table(config_table) = server_config else {
            continue;
        };

        // Grok intentionally omits `type`; command/url is the authoritative discriminator.
        let server_type = config_table
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| {
                if config_table.get("command").is_some() {
                    "stdio"
                } else if config_table.get("url").is_some() {
                    "http"
                } else {
                    "stdio"
                }
            });

        // Convert TOML to JSON for unified storage
        let mut json_config = serde_json::Map::new();

        match server_type {
            "stdio" => {
                if let Some(cmd) = config_table.get("command").and_then(|v| v.as_str()) {
                    json_config.insert("command".into(), Value::String(cmd.to_string()));
                }
                if let Some(args) = config_table.get("args").and_then(|v| v.as_array()) {
                    let arr: Vec<Value> = args
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| Value::String(s.to_string())))
                        .collect();
                    if !arr.is_empty() {
                        json_config.insert("args".into(), Value::Array(arr));
                    }
                }
                if let Some(toml::Value::Table(env_tbl)) = config_table.get("env") {
                    let mut env_json = serde_json::Map::new();
                    for (k, v) in env_tbl {
                        if let Some(s) = v.as_str() {
                            env_json.insert(k.clone(), Value::String(s.to_string()));
                        }
                    }
                    if !env_json.is_empty() {
                        json_config.insert("env".into(), Value::Object(env_json));
                    }
                }
                if tool_key == "grok" {
                    copy_optional_import_fields(
                        config_table,
                        &mut json_config,
                        &[
                            "cwd",
                            "enabled",
                            "startup_timeout_sec",
                            "tool_timeout_sec",
                            "tool_timeouts",
                        ],
                    );
                }
            }
            "http" | "sse" => {
                if let Some(url) = config_table.get("url").and_then(|v| v.as_str()) {
                    json_config.insert("url".into(), Value::String(url.to_string()));
                }
                let headers_tbl = if tool_key == "grok" {
                    config_table.get("headers").and_then(|v| v.as_table())
                } else {
                    config_table
                        .get("http_headers")
                        .and_then(|v| v.as_table())
                        .or_else(|| config_table.get("headers").and_then(|v| v.as_table()))
                };
                if let Some(h_tbl) = headers_tbl {
                    let mut headers_json = serde_json::Map::new();
                    for (k, v) in h_tbl {
                        if let Some(s) = v.as_str() {
                            headers_json.insert(k.clone(), Value::String(s.to_string()));
                        }
                    }
                    if !headers_json.is_empty() {
                        json_config.insert("headers".into(), Value::Object(headers_json));
                    }
                }
                if tool_key == "grok" {
                    copy_optional_import_fields(
                        config_table,
                        &mut json_config,
                        &["bearer_token_env_var", "enabled"],
                    );
                }
            }
            _ => continue,
        }

        // Codex keeps second-based timeouts in server_config so re-sync does not drop them.
        if tool_key == "codex" {
            copy_optional_import_fields(
                config_table,
                &mut json_config,
                &["startup_timeout_sec", "tool_timeout_sec"],
            );
        }

        // Unwrap cmd /c for import (normalize for database storage)
        let normalized_config = if server_type == "stdio" {
            command_normalize::unwrap_cmd_c(&Value::Object(json_config))
        } else {
            Value::Object(json_config)
        };

        servers.push(McpServer {
            id: String::new(),
            name: name.clone(),
            server_type: server_type.to_string(),
            server_config: normalized_config,
            enabled_tools: vec![],
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: vec![],
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: Vec::new(),
            created_at: now,
            updated_at: now,
        });
    }

    Ok(servers)
}

fn copy_optional_import_fields(
    source: &toml::Table,
    target: &mut serde_json::Map<String, Value>,
    field_names: &[&str],
) {
    for field_name in field_names {
        if let Some(value) = source.get(*field_name) {
            if let Ok(value) = serde_json::to_value(value) {
                target.insert((*field_name).to_string(), value);
            }
        }
    }
}

fn split_field_path(field: &str) -> Vec<&str> {
    field
        .split('.')
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .collect()
}

fn get_json_value_by_path<'a>(value: &'a Value, field: &str) -> Option<&'a Value> {
    let path = split_field_path(field);
    if path.is_empty() {
        return Some(value);
    }

    let mut current = value;
    for segment in path {
        current = current.get(segment)?;
    }
    Some(current)
}

fn get_json_value_by_path_mut<'a>(value: &'a mut Value, field: &str) -> Option<&'a mut Value> {
    let path = split_field_path(field);
    if path.is_empty() {
        return Some(value);
    }

    let mut current = value;
    for segment in path {
        current = current.get_mut(segment)?;
    }
    Some(current)
}

fn ensure_json_object_path<'a>(value: &'a mut Value, field: &str) -> Result<&'a mut Value, String> {
    let path = split_field_path(field);
    if path.is_empty() {
        return Ok(value);
    }

    let mut current = value;
    for segment in path {
        let object = current
            .as_object_mut()
            .ok_or_else(|| format!("{} is not a JSON object", segment))?;
        current = object
            .entry(segment.to_string())
            .or_insert_with(|| serde_json::json!({}));
    }

    if !current.is_object() {
        return Err(format!("{} is not a JSON object", field));
    }

    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coding::mcp::format_configs::get_format_config;
    use serde_json::json;

    fn build_openclaw_stdio_server() -> McpServer {
        McpServer {
            id: String::new(),
            name: "gemini".to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({
                "command": "node",
                "args": ["server.js"],
            }),
            enabled_tools: vec![],
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: vec![],
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: vec![],
            created_at: 0,
            updated_at: 0,
        }
    }

    fn build_http_server() -> McpServer {
        McpServer {
            id: String::new(),
            name: "remote".to_string(),
            server_type: "http".to_string(),
            server_config: json!({
                "url": "https://example.com/mcp",
                "headers": {
                    "Authorization": "Bearer token"
                }
            }),
            enabled_tools: vec![],
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: vec![],
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: vec![],
            created_at: 0,
            updated_at: 0,
        }
    }

    fn build_npx_stdio_server() -> McpServer {
        McpServer {
            id: String::new(),
            name: "fast-context".to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({
                "command": "npx",
                "args": ["-y", "--prefer-online", "@sammysnake/fast-context-mcp"],
            }),
            enabled_tools: vec![],
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: vec![],
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: vec![],
            created_at: 0,
            updated_at: 0,
        }
    }

    /// Mark `dir/opencode.json` as an OpenCode V2 target: the V2-shaped content
    /// plus the `openvode_v1.<ext>` backup that `v2_migration::is_active` reads.
    fn write_opencode_v2_config(dir: &Path) -> PathBuf {
        let config_path = dir.join("opencode.json");
        let content = json!({
            "providers": {
                "relay": {
                    "name": "Relay",
                    "package": "@ai-sdk/openai-compatible",
                    "settings": { "baseURL": "https://relay.example.com" }
                }
            },
            "mcp": { "servers": {} }
        });
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&content).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("openvode_v1.json"), "{}\n").unwrap();
        config_path
    }

    #[test]
    fn opencode_v2_target_writes_and_reads_servers_under_mcp_servers() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = write_opencode_v2_config(dir.path());
        let server = build_openclaw_stdio_server();

        sync_server_to_json(&config_path, &server, "mcp", None, true, "opencode", false).unwrap();

        let written: Value =
            json5::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        // OpenCode 2.x only reads `mcp.servers`; the V1 location must stay unused.
        assert_eq!(written["mcp"]["servers"]["gemini"]["command"], "node");
        assert_eq!(
            written["mcp"]["servers"]["gemini"]["args"],
            json!(["server.js"])
        );
        assert!(
            written["mcp"]["gemini"].is_null(),
            "V1-shaped entry leaked into a V2 file: {written}"
        );
        assert_eq!(
            written["providers"]["relay"]["package"], "aisdk:@ai-sdk/openai-compatible",
            "the rest of the V2 file must survive the boundary conversion: {written}"
        );

        let imported = import_servers_from_json(
            &config_path,
            "mcp",
            get_format_config("opencode"),
            "opencode",
        )
        .unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].name, "gemini");

        remove_server_from_json(&config_path, "gemini", "mcp", "opencode").unwrap();
        let after: Value =
            json5::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        // An emptied map may be omitted entirely by the V2 writer.
        let remaining = after["mcp"]["servers"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        assert!(remaining.is_empty(), "server survived removal: {after}");
        assert!(
            after["mcp"]["gemini"].is_null(),
            "removal wrote a V1 entry: {after}"
        );
    }

    #[test]
    fn opencode_v1_target_keeps_servers_at_the_top_level_mcp_object() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("opencode.json");
        std::fs::write(&config_path, "{\n  \"provider\": {}\n}\n").unwrap();
        let server = build_openclaw_stdio_server();

        sync_server_to_json(&config_path, &server, "mcp", None, true, "opencode", false).unwrap();

        let written: Value =
            json5::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
        assert_eq!(written["mcp"]["gemini"]["command"], "node");
        assert_eq!(written["mcp"]["gemini"]["args"], json!(["server.js"]));
        assert!(written["mcp"]["servers"].is_null());
    }

    #[test]
    fn build_openclaw_stdio_config_keeps_type_field() {
        let server = build_openclaw_stdio_server();

        let config = build_json_server_config(&server, None, true, "openclaw", false).unwrap();

        assert_eq!(config["type"], "stdio");
        assert_eq!(config["command"], "node");
        assert_eq!(config["args"], json!(["server.js"]));
    }

    #[test]
    fn windows_config_path_wrap_check_excludes_wsl_unc_paths() {
        assert!(!should_wrap_cmd_for_windows_config_path(Path::new(
            r"\\wsl.localhost\Arch\home\tester\.codex\config.toml"
        )));
        assert!(!should_wrap_cmd_for_windows_config_path(Path::new(
            r"\\wsl$\Ubuntu\home\tester\.claude.json"
        )));
        assert!(should_wrap_cmd_for_windows_config_path(Path::new(
            r"C:\Users\tester\.codex\config.toml"
        )));
    }

    #[test]
    fn codex_toml_config_skips_cmd_wrapper_for_wsl_target() {
        let server = build_npx_stdio_server();

        let table = build_toml_edit_server_config(&server, false).unwrap();

        assert_eq!(table["command"].as_str(), Some("npx"));
        assert_eq!(
            table["args"].as_array().map(|args| args
                .iter()
                .filter_map(|item| item.as_str())
                .collect::<Vec<_>>()),
            Some(vec![
                "-y",
                "--prefer-online",
                "@sammysnake/fast-context-mcp",
            ])
        );
    }

    #[test]
    fn codex_toml_config_wraps_cmd_for_windows_target() {
        let server = build_npx_stdio_server();

        let table = build_toml_edit_server_config(&server, true).unwrap();

        assert_eq!(table["command"].as_str(), Some("cmd"));
        assert_eq!(
            table["args"].as_array().map(|args| args
                .iter()
                .filter_map(|item| item.as_str())
                .collect::<Vec<_>>()),
            Some(vec![
                "/c",
                "npx",
                "-y",
                "--prefer-online",
                "@sammysnake/fast-context-mcp",
            ])
        );
    }

    #[test]
    fn codex_toml_config_writes_timeout_fields() {
        let mut server = build_npx_stdio_server();
        server.server_config["startup_timeout_sec"] = json!(120);
        server.server_config["tool_timeout_sec"] = json!(300);

        let table = build_toml_edit_server_config(&server, false).expect("build Codex MCP");

        assert!(table.get("type").is_none());
        assert_eq!(table["command"].as_str(), Some("npx"));
        assert_eq!(table["startup_timeout_sec"].as_integer(), Some(120));
        assert_eq!(table["tool_timeout_sec"].as_integer(), Some(300));
    }

    #[test]
    fn codex_toml_config_converts_tool_call_timeout_ms_to_seconds() {
        for (milliseconds, seconds) in [
            (60_000, 60.0),
            (300_000, 300.0),
            (600_000, 600.0),
            (250, 0.25),
        ] {
            let mut server = build_npx_stdio_server();
            server.server_config["toolCallTimeoutMs"] = json!(milliseconds);

            let table = build_toml_edit_server_config(&server, false).expect("build Codex MCP");
            assert!(table.get("toolCallTimeoutMs").is_none());
            assert_eq!(table["tool_timeout_sec"].as_float(), Some(seconds));

            let mut remote = build_http_server();
            remote.server_config["toolCallTimeoutMs"] = json!(milliseconds);
            let remote_table =
                build_toml_edit_server_config(&remote, false).expect("build Codex HTTP MCP");
            assert_eq!(remote_table["tool_timeout_sec"].as_float(), Some(seconds));

            // The shared stored config and other tools' builders stay untouched.
            assert_eq!(server.server_config["toolCallTimeoutMs"], json!(milliseconds));
            let grok_table =
                build_grok_toml_server_config(&server, false).expect("build Grok MCP");
            assert!(grok_table.get("toolCallTimeoutMs").is_none());
            assert!(grok_table.get("tool_timeout_sec").is_none());
            let json_config = build_json_server_config(&server, None, true, "claude_code", false)
                .expect("build Claude Code MCP");
            assert!(json_config.get("tool_timeout_sec").is_none());
        }
    }

    #[test]
    fn codex_toml_config_prefers_native_timeout_over_milliseconds() {
        let mut server = build_npx_stdio_server();
        server.server_config["toolCallTimeoutMs"] = json!(60_000);
        server.server_config["tool_timeout_sec"] = json!(120);

        let table = build_toml_edit_server_config(&server, false).expect("build Codex MCP");
        assert_eq!(table["tool_timeout_sec"].as_integer(), Some(120));
    }

    #[test]
    fn codex_toml_config_drops_invalid_tool_call_timeout_ms() {
        for invalid in [json!(0), json!(-1), json!("invalid")] {
            let mut server = build_npx_stdio_server();
            server.server_config["toolCallTimeoutMs"] = invalid;

            let table = build_toml_edit_server_config(&server, false).expect("build Codex MCP");
            assert!(table.get("toolCallTimeoutMs").is_none());
            assert!(table.get("tool_timeout_sec").is_none());
        }
    }

    #[test]
    fn codex_toml_config_omits_timeout_fields_when_unset() {
        let server = build_npx_stdio_server();

        let table = build_toml_edit_server_config(&server, false).expect("build Codex MCP");

        assert!(table.get("startup_timeout_sec").is_none());
        assert!(table.get("tool_timeout_sec").is_none());
    }

    #[test]
    fn codex_toml_import_preserves_timeout_fields() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_path = temp_dir.path().join("config.toml");
        std::fs::write(
            &config_path,
            r#"
[mcp_servers.local]
type = "stdio"
command = "npx"
args = ["-y", "pkg"]
startup_timeout_sec = 120
tool_timeout_sec = 300

[mcp_servers.remote]
type = "http"
url = "https://example.com/mcp"
startup_timeout_sec = 25
tool_timeout_sec = 1800

[mcp_servers.remote.http_headers]
X-Test = "yes"
"#,
        )
        .expect("write fixture");

        let servers = import_servers_from_toml(&config_path, "mcp_servers", "codex")
            .expect("import Codex MCP");
        let local = servers
            .iter()
            .find(|server| server.name == "local")
            .expect("local server");
        assert_eq!(local.server_config["command"], "npx");
        assert_eq!(local.server_config["startup_timeout_sec"], 120);
        assert_eq!(local.server_config["tool_timeout_sec"], 300);
        let remote = servers
            .iter()
            .find(|server| server.name == "remote")
            .expect("remote server");
        assert_eq!(remote.server_config["url"], "https://example.com/mcp");
        assert_eq!(remote.server_config["headers"]["X-Test"], "yes");
        assert_eq!(remote.server_config["startup_timeout_sec"], 25);
        assert_eq!(remote.server_config["tool_timeout_sec"], 1800);
    }

    #[test]
    fn kimi_json_config_writes_official_fields_without_type() {
        let mut server = build_npx_stdio_server();
        server.server_config["env"] = json!({ "API_KEY": "k-123" });
        server.server_config["cwd"] = json!("/workspace");
        server.server_config["startup_timeout_sec"] = json!(120);
        server.server_config["tool_timeout_sec"] = json!(0.5);

        let config =
            build_json_server_config(&server, None, false, "kimi", false).expect("build Kimi MCP");

        // Kimi's schema has no `type` key and infers stdio from `command`.
        assert!(config.get("type").is_none());
        assert!(config.get("transport").is_none());
        assert_eq!(config["command"], "npx");
        assert_eq!(
            config["args"],
            json!(["-y", "--prefer-online", "@sammysnake/fast-context-mcp"])
        );
        assert_eq!(config["env"], json!({ "API_KEY": "k-123" }));
        assert_eq!(config["cwd"], "/workspace");
        assert_eq!(config["enabled"], false);
        // Central second-based timeouts convert to Kimi's millisecond fields.
        assert_eq!(config["startupTimeoutMs"], 120_000);
        assert_eq!(config["toolTimeoutMs"], 500);
    }

    #[test]
    fn kimi_json_http_omits_transport_but_sse_keeps_it() {
        let mut http = build_http_server();
        http.server_config["startup_timeout_sec"] = json!(30);

        let http_config =
            build_json_server_config(&http, None, true, "kimi", false).expect("build Kimi HTTP");

        // `url` alone already implies `transport: "http"`.
        assert!(http_config.get("transport").is_none());
        assert_eq!(http_config["url"], "https://example.com/mcp");
        assert_eq!(http_config["enabled"], true);
        assert_eq!(http_config["startupTimeoutMs"], 30_000);

        let mut sse = build_http_server();
        sse.server_type = "sse".to_string();
        let sse_config =
            build_json_server_config(&sse, None, true, "kimi", false).expect("build Kimi SSE");

        // Kimi has no url -> sse inference; the discriminator is required.
        assert_eq!(sse_config["transport"], "sse");
        assert_eq!(sse_config["url"], "https://example.com/mcp");
    }

    #[test]
    fn omo_json_config_passes_millisecond_timeouts_through() {
        let mut stdio = build_npx_stdio_server();
        stdio.server_config["connectTimeoutMs"] = json!(45_000);
        stdio.server_config["requestTimeoutMs"] = json!(120_000);
        stdio.server_config["lifecycle"] = json!("lazy");
        stdio.server_config["idleTimeoutMin"] = json!(10);
        stdio.server_config["startup_timeout_sec"] = json!(30);

        let stdio_config = build_json_server_config(&stdio, None, true, "omo_native", false)
            .expect("build OmO stdio MCP");

        assert_eq!(stdio_config["connectTimeoutMs"], 45_000);
        assert_eq!(stdio_config["requestTimeoutMs"], 120_000);
        // OmO-specific fields the form does not model survive a re-sync.
        assert_eq!(stdio_config["lifecycle"], "lazy");
        assert_eq!(stdio_config["idleTimeoutMin"], 10);
        // Another tool's spelling of the same concept must not leak in.
        assert!(stdio_config.get("startup_timeout_sec").is_none());

        let mut http = build_http_server();
        http.server_config["connectTimeoutMs"] = json!(20_000);
        http.server_config["requestTimeoutMs"] = json!(0);

        let http_config = build_json_server_config(&http, None, true, "omo_native", false)
            .expect("build OmO HTTP MCP");

        assert_eq!(http_config["connectTimeoutMs"], 20_000);
        assert!(http_config.get("requestTimeoutMs").is_none());
    }

    #[test]
    fn omo_timeouts_stay_out_of_other_tools_files() {
        let mut server = build_npx_stdio_server();
        server.server_config["connectTimeoutMs"] = json!(45_000);
        server.server_config["requestTimeoutMs"] = json!(120_000);

        let config = build_json_server_config(&server, None, true, "claude_code", false)
            .expect("build Claude Code MCP");

        assert!(config.get("connectTimeoutMs").is_none());
        assert!(config.get("requestTimeoutMs").is_none());

        // OpenClaw clones the whole stored config; its branch must still strip
        // the two OmO-only keys.
        let openclaw = build_json_server_config(&server, None, true, "openclaw", false)
            .expect("build OpenClaw MCP");

        assert!(openclaw.get("connectTimeoutMs").is_none());
        assert!(openclaw.get("requestTimeoutMs").is_none());
    }

    #[test]
    fn kimi_json_import_converts_transport_and_ms_timeouts() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_path = temp_dir.path().join("mcp.json");
        std::fs::write(
            &config_path,
            r#"
{
  "mcpServers": {
    "local": {
      "command": "cmd",
      "args": ["/c", "npx", "-y", "pkg"],
      "env": { "API_KEY": "k-123" },
      "cwd": "/workspace",
      "enabled": false,
      "startupTimeoutMs": 120000,
      "toolTimeoutMs": 12500
    },
    "remote": {
      "transport": "sse",
      "url": "https://example.com/mcp",
      "headers": { "X-Test": "yes" },
      "bearerTokenEnvVar": "MY_TOKEN_VAR"
    }
  }
}
"#,
        )
        .expect("write fixture");

        let servers = import_servers_from_kimi(&config_path).expect("import Kimi MCP");
        let local = servers
            .iter()
            .find(|server| server.name == "local")
            .expect("local server");
        assert_eq!(local.server_type, "stdio");
        assert_eq!(local.server_config["command"], "npx");
        assert_eq!(local.server_config["env"], json!({ "API_KEY": "k-123" }));
        assert_eq!(local.server_config["cwd"], "/workspace");
        assert_eq!(local.server_config["enabled"], false);
        assert_eq!(local.server_config["startup_timeout_sec"], 120);
        assert_eq!(local.server_config["tool_timeout_sec"], 12.5);

        let remote = servers
            .iter()
            .find(|server| server.name == "remote")
            .expect("remote server");
        assert_eq!(remote.server_type, "sse");
        assert_eq!(remote.server_config["url"], "https://example.com/mcp");
        assert_eq!(remote.server_config["headers"], json!({ "X-Test": "yes" }));
        assert_eq!(remote.server_config["bearer_token_env_var"], "MY_TOKEN_VAR");
    }

    #[test]
    fn kimi_cleanup_removes_legacy_toml_mcp_table() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mcp_path = temp_dir.path().join("mcp.json");
        let config_toml_path = temp_dir.path().join("config.toml");
        std::fs::write(
            &config_toml_path,
            r#"
model = "kimi-for-coding"

[mcp_servers.old-server]
command = "npx"
args = ["-y", "pkg"]

[providers.official]
api_key = "sk-test"
"#,
        )
        .expect("write fixture");

        remove_legacy_kimi_toml_mcp_table(&mcp_path);

        let cleaned = std::fs::read_to_string(&config_toml_path).expect("read cleaned config");
        assert!(!cleaned.contains("mcp_servers"));
        assert!(cleaned.contains("[providers.official]"));
        assert!(cleaned.contains("model = \"kimi-for-coding\""));
        // Idempotent: second run is a no-op.
        remove_legacy_kimi_toml_mcp_table(&mcp_path);
        assert_eq!(
            std::fs::read_to_string(&config_toml_path).expect("read cleaned config"),
            cleaned
        );
    }

    #[test]
    fn grok_toml_config_uses_official_fields_without_cmd_wrapper() {
        let mut server = build_npx_stdio_server();
        server.server_config["cwd"] = json!("/workspace");
        server.server_config["startup_timeout_sec"] = json!(30);
        server.server_config["tool_timeout_sec"] = json!(6000);
        server.server_config["tool_timeouts"] = json!({ "search": 45 });

        let table = build_grok_toml_server_config(&server, false).expect("build Grok MCP");

        assert!(table.get("type").is_none());
        assert_eq!(table["command"].as_str(), Some("npx"));
        assert_eq!(table["cwd"].as_str(), Some("/workspace"));
        assert_eq!(table["enabled"].as_bool(), Some(false));
        assert_eq!(table["startup_timeout_sec"].as_integer(), Some(30));
        assert_eq!(table["tool_timeout_sec"].as_integer(), Some(6000));
        assert_eq!(table["tool_timeouts"]["search"].as_integer(), Some(45));
    }

    #[test]
    fn grok_toml_import_preserves_remote_and_timeout_fields() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_path = temp_dir.path().join("config.toml");
        std::fs::write(
            &config_path,
            r#"
[mcp_servers.local]
command = "npx"
args = ["-y", "pkg"]
cwd = "/workspace"
enabled = false
startup_timeout_sec = 30
tool_timeout_sec = 6000

[mcp_servers.local.tool_timeouts]
search = 45

[mcp_servers.remote]
url = "https://example.com/mcp"
enabled = true
bearer_token_env_var = "MCP_TOKEN"

[mcp_servers.remote.headers]
X-Test = "yes"
"#,
        )
        .expect("write fixture");

        let servers =
            import_servers_from_toml(&config_path, "mcp_servers", "grok").expect("import Grok MCP");
        let local = servers
            .iter()
            .find(|server| server.name == "local")
            .expect("local server");
        assert_eq!(local.server_config["command"], "npx");
        assert_eq!(local.server_config["cwd"], "/workspace");
        assert_eq!(local.server_config["enabled"], false);
        assert_eq!(local.server_config["tool_timeouts"]["search"], 45);
        let remote = servers
            .iter()
            .find(|server| server.name == "remote")
            .expect("remote server");
        assert_eq!(remote.server_config["headers"]["X-Test"], "yes");
        assert_eq!(remote.server_config["bearer_token_env_var"], "MCP_TOKEN");
    }

    #[test]
    fn standard_json_config_skips_cmd_wrapper_for_wsl_target() {
        let server = build_npx_stdio_server();

        let config = build_json_server_config(&server, None, true, "claude_code", false).unwrap();

        assert_eq!(config["command"], "npx");
        assert_eq!(
            config["args"],
            json!(["-y", "--prefer-online", "@sammysnake/fast-context-mcp"])
        );
    }

    #[test]
    fn standard_json_config_wraps_cmd_for_windows_target() {
        let server = build_npx_stdio_server();

        let config = build_json_server_config(&server, None, true, "claude_code", true).unwrap();

        assert_eq!(config["command"], "cmd");
        assert_eq!(
            config["args"],
            json!([
                "/c",
                "npx",
                "-y",
                "--prefer-online",
                "@sammysnake/fast-context-mcp"
            ])
        );
    }

    #[test]
    fn pi_sse_sync_reports_error_without_writing_when_adapter_is_absent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mcp.json");
        let tool = RuntimeTool::from(crate::coding::tools::builtin_tool_by_key("pi").unwrap());
        let mut server = build_http_server();
        server.server_type = "sse".to_string();

        let error = sync_server_to_path(&tool, &path, &server, true).unwrap_err();
        assert!(error.contains("does not support SSE"));
        assert!(!path.exists());

        server.server_type = "http".to_string();
        sync_server_to_path(&tool, &path, &server, true).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["remote"]["type"], "http");
    }

    #[test]
    fn pi_sse_sync_still_writes_when_pi_mcp_adapter_is_active() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("mcp.json");
        std::fs::write(
            directory.path().join("settings.json"),
            json!({ "packages": ["npm:pi-mcp-adapter"] }).to_string(),
        )
        .unwrap();
        let tool = RuntimeTool::from(crate::coding::tools::builtin_tool_by_key("pi").unwrap());
        let mut server = build_http_server();
        server.server_type = "sse".to_string();

        sync_server_to_path(&tool, &path, &server, true).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["remote"]["type"], "sse");
    }

    #[test]
    fn pi_adapter_detection_only_counts_an_active_package() {
        let directory = tempfile::tempdir().unwrap();
        let settings_path = directory.path().join("settings.json");
        let config_path = directory.path().join("mcp.json");

        assert!(!pi_adapter_active(&config_path));

        // 只在 extensions 一类上加了 `[]`：其它三类仍按默认加载，包是生效的。
        std::fs::write(
            &settings_path,
            json!({ "packages": [{ "source": "npm:pi-mcp-adapter", "extensions": [] }] })
                .to_string(),
        )
        .unwrap();
        assert!(pi_adapter_active(&config_path));

        // 四类全空 = 本页的「禁用」形态，内置实现接管。
        std::fs::write(
            &settings_path,
            json!({ "packages": [{
                "source": "npm:pi-mcp-adapter",
                "extensions": [], "skills": [], "prompts": [], "themes": []
            }] })
            .to_string(),
        )
        .unwrap();
        assert!(!pi_adapter_active(&config_path));
    }

    #[test]
    fn opencode_array_config_skips_cmd_wrapper_for_wsl_target() {
        let server = build_npx_stdio_server();
        let format = get_format_config("opencode").expect("opencode format should exist");

        let config =
            build_json_server_config(&server, Some(format), true, "opencode", false).unwrap();

        assert_eq!(
            config["command"],
            json!([
                "npx",
                "-y",
                "--prefer-online",
                "@sammysnake/fast-context-mcp"
            ])
        );
    }

    #[test]
    fn opencode_array_config_wraps_cmd_for_windows_target() {
        let server = build_npx_stdio_server();
        let format = get_format_config("opencode").expect("opencode format should exist");

        let config =
            build_json_server_config(&server, Some(format), true, "opencode", true).unwrap();

        assert_eq!(
            config["command"],
            json!([
                "cmd",
                "/c",
                "npx",
                "-y",
                "--prefer-online",
                "@sammysnake/fast-context-mcp"
            ])
        );
    }

    #[test]
    fn parse_nested_openclaw_mcp_servers() {
        let config = json!({
            "mcp": {
                "servers": {
                    "gemini": {
                        "type": "stdio",
                        "command": "node",
                        "args": ["server.js"]
                    }
                }
            }
        });

        let servers = parse_mcp_servers_from_value(&config, "mcp.servers", None).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "gemini");
        assert_eq!(servers[0].server_type, "stdio");
        assert_eq!(servers[0].server_config["command"], "node");
        assert_eq!(servers[0].server_config["args"], json!(["server.js"]));
    }

    #[test]
    fn build_gemini_like_http_config_uses_http_url() {
        let server = build_http_server();
        let format = get_format_config("gemini_cli").expect("gemini_cli format should exist");

        let config =
            build_json_server_config(&server, Some(format), true, "gemini_cli", false).unwrap();

        assert_eq!(config["type"], "http");
        assert_eq!(config["httpUrl"], "https://example.com/mcp");
        assert!(config.get("url").is_none());
        assert_eq!(config["headers"]["Authorization"], "Bearer token");
    }

    #[test]
    fn build_antigravity_http_config_uses_server_url() {
        let server = build_http_server();
        let format = get_format_config("antigravity").expect("antigravity format should exist");

        let config =
            build_json_server_config(&server, Some(format), true, "antigravity", false).unwrap();

        assert_eq!(config["type"], "http");
        assert_eq!(config["serverUrl"], "https://example.com/mcp");
        assert!(config.get("httpUrl").is_none());
        assert!(config.get("url").is_none());
        assert_eq!(config["headers"]["Authorization"], "Bearer token");
    }

    #[test]
    fn antigravity_remote_servers_round_trip_through_runtime_files() {
        for tool_key in ["antigravity", "antigravity_cli"] {
            for server_type in ["http", "sse"] {
                let directory = tempfile::tempdir().unwrap();
                let path = directory.path().join("mcp_config.json");
                let original = json!({
                    "customSetting": true,
                    "mcpServers": { "untouched": { "command": "example", "args": [] } }
                });
                std::fs::write(&path, original.to_string()).unwrap();
                let tool =
                    RuntimeTool::from(crate::coding::tools::builtin_tool_by_key(tool_key).unwrap());
                let format = get_format_config(tool_key).unwrap();
                let mut server = build_http_server();
                server.server_type = server_type.to_string();

                for url in ["https://example.com/mcp", "https://updated.example.com/mcp"] {
                    server.server_config["url"] = json!(url);
                    sync_server_to_path(&tool, &path, &server, true).unwrap();
                    let written: Value =
                        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    assert_eq!(written["mcpServers"]["remote"]["serverUrl"], url);
                    assert!(written["mcpServers"]["remote"].get("url").is_none());
                    let imported =
                        parse_mcp_servers_from_value(&written, "mcpServers", Some(format)).unwrap();
                    let remote = imported.iter().find(|item| item.name == "remote").unwrap();
                    assert_eq!(remote.server_type, server_type);
                    assert_eq!(remote.server_config, server.server_config);
                }

                remove_server_from_path(&tool, &path, "remote").unwrap();
                let remaining: Value =
                    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                assert_eq!(remaining, original);
            }
        }
    }

    #[test]
    fn antigravity_cli_imports_legacy_remote_url_fields() {
        let format = get_format_config("antigravity_cli").unwrap();
        for server_type in ["http", "sse"] {
            for field in ["url", "httpUrl", "serverUrl"] {
                let config = json!({ "mcpServers": { "remote": {
                    "type": server_type, (field): "https://example.com/mcp"
                } } });
                let imported =
                    parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();
                assert_eq!(imported.len(), 1);
                assert_eq!(imported[0].server_type, server_type);
                assert_eq!(imported[0].server_config["url"], "https://example.com/mcp");
            }
        }
    }

    #[test]
    fn build_standard_http_config_keeps_url_for_non_gemini_tools() {
        let server = build_http_server();

        let config = build_json_server_config(&server, None, true, "claude_code", false).unwrap();

        assert_eq!(config["type"], "http");
        assert_eq!(config["url"], "https://example.com/mcp");
        assert!(config.get("httpUrl").is_none());
    }

    #[test]
    fn parse_gemini_like_http_prefers_http_url() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "type": "http",
                    "httpUrl": "https://example.com/mcp",
                    "url": "https://legacy.example.com/mcp",
                    "headers": {
                        "Authorization": "Bearer token"
                    }
                }
            }
        });
        let format = get_format_config("qwen_code").expect("qwen_code format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "http");
        assert_eq!(servers[0].server_config["url"], "https://example.com/mcp");
        assert_eq!(
            servers[0].server_config["headers"]["Authorization"],
            "Bearer token"
        );
    }

    #[test]
    fn parse_gemini_like_http_falls_back_to_url() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "type": "http",
                    "url": "https://legacy.example.com/mcp"
                }
            }
        });
        let format = get_format_config("antigravity").expect("antigravity format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "http");
        assert_eq!(
            servers[0].server_config["url"],
            "https://legacy.example.com/mcp"
        );
    }

    #[test]
    fn parse_antigravity_http_prefers_server_url() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "type": "http",
                    "serverUrl": "https://example.com/mcp",
                    "httpUrl": "https://legacy.example.com/mcp",
                    "headers": {
                        "Authorization": "Bearer token"
                    }
                }
            }
        });
        let format = get_format_config("antigravity").expect("antigravity format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "http");
        assert_eq!(servers[0].server_config["url"], "https://example.com/mcp");
        assert_eq!(
            servers[0].server_config["headers"]["Authorization"],
            "Bearer token"
        );
    }

    #[test]
    fn parse_antigravity_http_falls_back_to_legacy_http_url() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "type": "http",
                    "httpUrl": "https://legacy.example.com/mcp"
                }
            }
        });
        let format = get_format_config("antigravity").expect("antigravity format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "http");
        assert_eq!(
            servers[0].server_config["url"],
            "https://legacy.example.com/mcp"
        );
    }

    #[test]
    fn parse_gemini_like_http_url_without_type_infers_http() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "httpUrl": "https://example.com/mcp"
                }
            }
        });
        let format = get_format_config("gemini_cli").expect("gemini_cli format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "http");
        assert_eq!(servers[0].server_config["url"], "https://example.com/mcp");
    }

    #[test]
    fn parse_gemini_like_url_without_type_falls_back_to_http() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "url": "https://example.com/sse"
                }
            }
        });
        let format = get_format_config("gemini_cli").expect("gemini_cli format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "http");
        assert_eq!(servers[0].server_config["url"], "https://example.com/sse");
    }

    #[test]
    fn parse_gemini_like_explicit_sse_type_keeps_sse() {
        let config = json!({
            "mcpServers": {
                "remote": {
                    "type": "sse",
                    "url": "https://example.com/sse"
                }
            }
        });
        let format = get_format_config("gemini_cli").expect("gemini_cli format should exist");

        let servers = parse_mcp_servers_from_value(&config, "mcpServers", Some(format)).unwrap();

        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].server_type, "sse");
        assert_eq!(servers[0].server_config["url"], "https://example.com/sse");
    }

    /// Build a stdio McpServer with the given command and args (helper for
    /// path-expansion tests).
    fn build_stdio_server_with(command: &str, args: &[&str]) -> McpServer {
        McpServer {
            id: String::new(),
            name: "pathy".to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({
                "command": command,
                "args": args,
            }),
            enabled_tools: vec![],
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: vec![],
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: vec![],
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn expand_stdio_paths_expands_tilde_command_and_arg() {
        let server =
            build_stdio_server_with("~/.fastctx/bin/fastctx.exe", &["-c", "~/config/mcp.json"]);

        let expanded = expand_stdio_paths(&server);

        let expected_cmd = expand_local_path("~/.fastctx/bin/fastctx.exe").unwrap();
        assert_eq!(expanded.server_config["command"], json!(expected_cmd));
        assert_eq!(
            expanded.server_config["args"][0],
            json!("-c"),
            "pure flag args must not be touched"
        );
        let expected_arg = expand_local_path("~/config/mcp.json").unwrap();
        assert_eq!(expanded.server_config["args"][1], json!(expected_arg));
    }

    #[test]
    fn expand_stdio_paths_expands_appdata_placeholder() {
        // %APPDATA% only exists on Windows; on other platforms the literal is
        // preserved (env var unset), so assert conditionally.
        let server = build_stdio_server_with("%APPDATA%/mcp/server.exe", &[]);
        let expanded = expand_stdio_paths(&server);
        if let Ok(appdata) = std::env::var("APPDATA") {
            assert_eq!(
                expanded.server_config["command"],
                json!(format!("{appdata}/mcp/server.exe"))
            );
        } else {
            assert_eq!(
                expanded.server_config["command"],
                json!("%APPDATA%/mcp/server.exe")
            );
        }
    }

    #[test]
    fn expand_stdio_paths_leaves_absolute_command_unchanged() {
        let abs = if cfg!(windows) {
            r"C:\Users\someone\fastctx.exe"
        } else {
            "/usr/local/bin/fastctx"
        };
        let server = build_stdio_server_with(abs, &["-y"]);
        let expanded = expand_stdio_paths(&server);
        assert_eq!(expanded.server_config["command"], json!(abs));
        assert_eq!(expanded.server_config["args"], json!(["-y"]));
    }

    #[test]
    fn expand_stdio_paths_skips_non_stdio() {
        let server = build_http_server();
        let expanded = expand_stdio_paths(&server);
        assert_eq!(expanded.server_type, "http");
        assert_eq!(expanded.server_config["url"], "https://example.com/mcp");
    }

    #[test]
    fn expand_stdio_paths_leaves_pure_flags_untouched() {
        let server = build_stdio_server_with(
            "npx",
            &["-y", "--prefer-online", "@sammysnake/fast-context-mcp"],
        );
        let expanded = expand_stdio_paths(&server);
        assert_eq!(expanded.server_config["command"], json!("npx"));
        assert_eq!(
            expanded.server_config["args"],
            json!(["-y", "--prefer-online", "@sammysnake/fast-context-mcp"])
        );
    }

    /// ZCode reads its timeout as `timeoutMs`. Writing the generic `timeout` key
    /// silently drops the value, because ZCode only accepts an integer
    /// `timeoutMs` and ignores unknown fields.
    #[test]
    fn zcode_writes_timeout_as_timeout_ms() {
        let config = get_format_config("zcode").expect("zcode format config");
        let mut server = build_http_server();
        server.timeout = Some(90);

        let built = build_json_server_config(
            &server,
            Some(config),
            true,
            "zcode",
            false,
        )
        .expect("build");

        assert_eq!(built["timeoutMs"], json!(90));
        assert!(built.get("timeout").is_none(), "must not emit `timeout`");
        assert_eq!(built["url"], json!("https://example.com/mcp"));
        // ZCode reads `headers ?? http_headers`, so the standard key round-trips.
        assert_eq!(built["headers"]["Authorization"], json!("Bearer token"));
    }

    /// A server exported by this app and re-imported must come back unchanged.
    /// The importer previously dropped both the timeout and ZCode's
    /// `http_headers` spelling, so a round trip silently reset them.
    #[test]
    fn zcode_import_reads_back_timeout_and_http_headers_alias() {
        let config = get_format_config("zcode").expect("zcode format config");
        let parsed = parse_server_config(
            "srv",
            &json!({
                "type": "http",
                "url": "https://example.com/mcp",
                "timeoutMs": 90,
                "http_headers": { "Authorization": "Bearer token" }
            }),
            Some(config),
            0,
        )
        .expect("parse");

        assert_eq!(parsed.timeout, Some(90));
        assert_eq!(
            parsed.server_config["headers"]["Authorization"],
            json!("Bearer token")
        );
    }

    /// Every other tool that supports a timeout keeps the generic field name.
    #[test]
    fn opencode_still_writes_generic_timeout() {
        let config = get_format_config("opencode").expect("opencode format config");
        let mut server = build_http_server();
        server.timeout = Some(90);

        let built = build_json_server_config(
            &server,
            Some(config),
            true,
            "opencode",
            false,
        )
        .expect("build");

        assert_eq!(built["timeout"], json!(90));
        assert!(built.get("timeoutMs").is_none());
    }

    #[test]
    fn antigravity_plugin_mcp_json_parses_stdio_and_remote_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp_config.json");
        std::fs::write(
            &path,
            json!({
                "mcpServers": {
                    "colab-mcp": {
                        "command": "uvx",
                        "args": ["git+https://github.com/googlecolab/colab-mcp"]
                    },
                    "remote-server-url": {
                        "serverUrl": "https://example.com/mcp",
                        "headers": { "Authorization": "Bearer token" }
                    },
                    "remote-url": { "url": "https://legacy.example.com/mcp" },
                    "remote-http-url": { "httpUrl": "https://http.example.com/mcp" },
                    "sse-server": {
                        "type": "sse",
                        "serverUrl": "https://sse.example.com/sse"
                    }
                }
            })
            .to_string(),
        )
        .unwrap();

        let servers = import_servers_from_antigravity_plugin_mcp_json(&path).unwrap();
        assert_eq!(servers.len(), 5);

        let colab = servers.iter().find(|s| s.name == "colab-mcp").unwrap();
        assert_eq!(colab.server_type, "stdio");
        assert_eq!(colab.server_config["command"], "uvx");
        assert_eq!(
            colab.server_config["args"],
            json!(["git+https://github.com/googlecolab/colab-mcp"])
        );

        let remote = servers
            .iter()
            .find(|s| s.name == "remote-server-url")
            .unwrap();
        assert_eq!(remote.server_type, "http");
        assert_eq!(remote.server_config["url"], "https://example.com/mcp");
        assert_eq!(
            remote.server_config["headers"]["Authorization"],
            "Bearer token"
        );

        for (name, expected_url) in [
            ("remote-url", "https://legacy.example.com/mcp"),
            ("remote-http-url", "https://http.example.com/mcp"),
        ] {
            let server = servers.iter().find(|s| s.name == name).unwrap();
            assert_eq!(server.server_type, "http");
            assert_eq!(server.server_config["url"], expected_url);
        }

        let sse = servers.iter().find(|s| s.name == "sse-server").unwrap();
        assert_eq!(sse.server_type, "sse");
        assert_eq!(sse.server_config["url"], "https://sse.example.com/sse");
    }

    #[test]
    fn antigravity_plugin_mcp_json_supports_flat_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp_config.json");
        std::fs::write(
            &path,
            json!({
                "colab": { "command": "uvx", "args": ["colab-mcp"] },
                "remote": { "serverUrl": "https://example.com/mcp" },
                "metadata": { "version": 1 }
            })
            .to_string(),
        )
        .unwrap();

        let servers = import_servers_from_antigravity_plugin_mcp_json(&path).unwrap();
        let names: Vec<&str> = servers.iter().map(|server| server.name.as_str()).collect();
        assert_eq!(names, vec!["colab", "remote"]);
        assert_eq!(servers[0].server_type, "stdio");
        assert_eq!(servers[1].server_type, "http");
        assert_eq!(servers[1].server_config["url"], "https://example.com/mcp");
    }

    #[test]
    fn antigravity_plugin_mcp_json_handles_missing_and_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.json");
        assert!(import_servers_from_antigravity_plugin_mcp_json(&missing)
            .unwrap()
            .is_empty());

        let empty = dir.path().join("empty.json");
        std::fs::write(&empty, "   \n").unwrap();
        assert!(import_servers_from_antigravity_plugin_mcp_json(&empty)
            .unwrap()
            .is_empty());
    }
}
