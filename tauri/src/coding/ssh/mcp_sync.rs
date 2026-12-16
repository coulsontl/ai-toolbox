//! MCP configuration sync to SSH remote
//!
//! Syncs MCP server configurations to remote Linux server for all MCP-enabled tools:
//! - Claude Code: directly edit ~/.claude.json mcpServers field
//! - OpenCode/Codex/Gemini CLI/Kimi/Pi: sync config files via file mappings

use log::info;
use serde_json::Value;
use crate::host::{AppHandle, Emitter};

use super::commands::{resolve_dynamic_paths_with_db, sync_file_mapping_preserving_host_local};
use super::session::SshSession;
use super::sync::{read_remote_file, write_remote_file};
use super::types::{SSHFileMapping, SyncProgress};
use crate::coding::mcp::command_normalize;
use crate::coding::mcp::mcp_store;
use crate::coding::mcp::sync_filter::{
    excluded_mcp_server_names_for_remote_sync, filter_mcp_servers_for_remote_sync,
    normalize_skills_sync_mode, McpSyncFilter,
};
use crate::coding::runtime_location;
use crate::db::helpers::db_list;
use crate::db::schema::{DbTable, SyncEntityKind};
use crate::SqliteDbState;

/// Get file mappings from database
async fn get_file_mappings(state: &SqliteDbState) -> Result<Vec<SSHFileMapping>, String> {
    let db = state.db();
    let mut records = db.with_conn(|conn| db_list(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), None))?;
    records.sort_by(|a, b| {
        let module_a = a.get("module").and_then(Value::as_str).unwrap_or_default();
        let module_b = b.get("module").and_then(Value::as_str).unwrap_or_default();
        let name_a = a.get("name").and_then(Value::as_str).unwrap_or_default();
        let name_b = b.get("name").and_then(Value::as_str).unwrap_or_default();
        module_a.cmp(module_b).then_with(|| name_a.cmp(name_b))
    });
    Ok(records
        .into_iter()
        .map(super::adapter::mapping_from_db_value)
        .collect())
}

/// Sync MCP configuration to SSH remote (called on mcp-changed event)
pub async fn sync_mcp_to_ssh(
    state: &SqliteDbState,
    session: &SshSession,
    app: AppHandle,
) -> Result<(), String> {
    let db = state.db();
    let config = super::commands::get_ssh_config_internal(&db, false).await?;
    let _ = db;

    if !config.enabled {
        info!("MCP SSH sync skipped because SSH sync is disabled");
        return Ok(());
    }

    info!(
        "MCP SSH sync start: sync_mcp={}, sync_skills={}, active_connection_id={}",
        config.sync_mcp, config.sync_skills, config.active_connection_id
    );

    let mcp_filter = McpSyncFilter {
        enabled: config.skills_sync_filter_enabled,
        mode: config.mcp_sync_mode.clone(),
        server_ids: config.mcp_sync_ids.clone(),
    };

    // 收集所有错误
    let mut all_errors: Vec<String> = vec![];

    // Emit progress
    let _ = app.emit(
        "ssh-sync-progress",
        SyncProgress {
            phase: "mcp".to_string(),
            current_item: "Claude Code MCP".to_string(),
            current: 1,
            total: 2,
            message: "MCP 同步: Claude Code...".to_string(),
            current_file: None,
        },
    );

    // 1. Claude Code: directly modify remote ~/.claude.json
    let all_servers = mcp_store::get_mcp_servers(state).await?;
    let selected_servers = filter_mcp_servers_for_remote_sync(&all_servers, &mcp_filter);
    let selected_server_count = selected_servers.len();
    let claude_servers: Vec<_> = selected_servers
        .into_iter()
        .filter(|s| s.enabled_tools.contains(&"claude_code".to_string()))
        .collect();
    info!(
        "MCP SSH sync server summary: total_servers={}, selected_servers={}, claude_servers={}, filter_enabled={}, filter_mode={}",
        all_servers.len(),
        selected_server_count,
        claude_servers.len(),
        mcp_filter.enabled,
        normalize_skills_sync_mode(Some(&mcp_filter.mode))
    );

    if let Err(e) = sync_mcp_to_ssh_claude(state, session, &claude_servers).await {
        log::warn!("Skipped claude.json MCP sync: {}", e);
        all_errors.push(format!("Claude Code: {}", e));
        let _ = app.emit(
            "ssh-sync-warning",
            format!(
                "SSH ~/.claude.json 同步已跳过：文件解析失败，请检查该文件格式是否正确。({})",
                e
            ),
        );
    }

    // Emit progress for OpenCode/Codex/Gemini CLI
    let _ = app.emit(
        "ssh-sync-progress",
        SyncProgress {
            phase: "mcp".to_string(),
            current_item: "OpenCode/Codex/Gemini CLI/Kimi MCP".to_string(),
            current: 2,
            total: 2,
            message: "MCP 同步: OpenCode/Codex/Gemini CLI/Kimi...".to_string(),
            current_file: None,
        },
    );

    // 2. OpenCode/Codex/Gemini CLI: sync config files via file mappings
    let excluded_names = excluded_mcp_server_names_for_remote_sync(&all_servers, &mcp_filter);
    match get_file_mappings(state).await {
        Ok(file_mappings) => {
            let mcp_mappings: Vec<_> = file_mappings
                .into_iter()
                .filter(|m| m.enabled && is_mapped_mcp_config_file(&m.id))
                .collect();
            info!(
                "MCP SSH sync file mapping summary: eligible_mappings={}, excluded_servers={}",
                mcp_mappings.len(),
                excluded_names.len()
            );

            if !mcp_mappings.is_empty() {
                let resolved = resolve_dynamic_paths_with_db(&state.db(), mcp_mappings).await;
                for mapping in &resolved {
                    log::trace!(
                        "MCP SSH sync mapping resolved: id={}, name={}, module={}, local_path={}, remote_path={}",
                        mapping.id,
                        mapping.name,
                        mapping.module,
                        mapping.local_path,
                        mapping.remote_path
                    );
                }
                // Use the host-local-aware wrapper: the plain sync path would
                // upload the whole config file again and drop target-owned
                // notify/hooks/projects/statusLine fields.
                let mut synced_files = Vec::new();
                let mut skipped_files = Vec::new();
                let mut errors = Vec::new();
                for mapping in &resolved {
                    match sync_file_mapping_preserving_host_local(mapping, session).await {
                        Ok(None) => skipped_files.push(mapping.name.clone()),
                        Ok(Some(files)) if files.is_empty() => {
                            skipped_files.push(mapping.name.clone())
                        }
                        Ok(Some(files)) => synced_files.extend(files),
                        Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                    }
                }
                info!(
                    "MCP SSH sync file mapping result: synced_files={}, skipped_files={}, errors={}",
                    synced_files.len(),
                    skipped_files.len(),
                    errors.len()
                );
                if !errors.is_empty() {
                    let msg = errors.join("; ");
                    log::warn!("MCP file mapping sync errors: {}", msg);
                    all_errors.push(format!("OpenCode/Codex/Gemini CLI: {}", msg));
                    let _ = app.emit(
                        "ssh-sync-warning",
                        format!("OpenCode/Codex/Gemini CLI 配置同步部分失败：{}", msg),
                    );
                }

                // Post-process: prune excluded MCP servers and strip cmd /c
                // from synced remote MCP config copies.
                let synced_paths: std::collections::HashSet<String> = synced_files
                    .iter()
                    .filter_map(|s| s.split(" -> ").nth(1).map(|p| p.to_string()))
                    .collect();
                for mapping in &resolved {
                    if mapping.enabled
                        && is_mapped_mcp_config_file(&mapping.id)
                        && synced_paths.contains(&mapping.remote_path)
                    {
                        if let Err(e) = post_process_remote_mcp_file(
                            session,
                            &mapping.remote_path,
                            &mapping.module,
                            &excluded_names,
                        )
                        .await
                        {
                            log::warn!(
                                "Failed to post-process {}: {}",
                                mapping.remote_path,
                                e
                            );
                        }
                    }
                }
            } else {
                info!(
                    "MCP SSH sync found no enabled OpenCode/Codex/Gemini CLI file mappings to sync"
                );
            }
        }
        Err(e) => {
            log::warn!("Skipped OpenCode/Codex/Gemini CLI/Kimi MCP sync: {}", e);
            all_errors.push(format!("OpenCode/Codex/Gemini CLI: {}", e));
            let _ = app.emit(
                "ssh-sync-warning",
                format!("OpenCode/Codex/Gemini CLI/Kimi MCP 同步已跳过：{}", e),
            );
        }
    }

    info!(
        "MCP SSH sync completed: claude_servers={}, errors={}",
        claude_servers.len(),
        all_errors.len()
    );

    if !all_errors.is_empty() {
        return Err(all_errors.join("; "));
    }

    let _ = app.emit("ssh-mcp-sync-completed", ());

    Ok(())
}

/// Sync MCP servers to remote Claude Code ~/.claude.json
async fn sync_mcp_to_ssh_claude(
    state: &SqliteDbState,
    session: &SshSession,
    servers: &[&crate::coding::mcp::types::McpServer],
) -> Result<(), String> {
    let db = state.db();
    let config_path = runtime_location::get_claude_wsl_claude_json_path_async(&db).await;
    log::trace!(
        "MCP SSH sync writing Claude remote config: path={}, server_count={}",
        config_path,
        servers.len()
    );

    // Read existing remote config
    let existing_content = read_remote_file(session, config_path.as_str()).await?;
    log::trace!(
        "MCP SSH sync read Claude remote config: path={}, existing_bytes={}",
        config_path,
        existing_content.len()
    );

    // Parse JSON, update mcpServers field
    let mut config: Value = if existing_content.trim().is_empty() {
        serde_json::json!({})
    } else {
        json5::from_str(&existing_content)
            .map_err(|e| format!("Failed to parse remote claude.json: {}", e))?
    };

    // Build mcpServers object
    let mut mcp_servers = serde_json::Map::new();
    for server in servers {
        let server_config = build_standard_server_config(server);
        mcp_servers.insert(server.name.clone(), server_config);
    }

    // Update only mcpServers field
    config
        .as_object_mut()
        .ok_or("Remote claude.json is not a JSON object")?
        .insert("mcpServers".to_string(), Value::Object(mcp_servers));

    // Write back
    let content = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;
    write_remote_file(session, config_path.as_str(), &content).await?;
    log::trace!(
        "MCP SSH sync wrote Claude remote config successfully: path={}, written_bytes={}, server_count={}",
        config_path,
        content.len(),
        servers.len()
    );

    Ok(())
}

/// Build standard JSON server config for Claude Code format
fn build_standard_server_config(server: &crate::coding::mcp::types::McpServer) -> Value {
    match server.server_type.as_str() {
        "stdio" => {
            let command = server
                .server_config
                .get("command")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let args: Vec<Value> = server
                .server_config
                .get("args")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            let env = server.server_config.get("env").cloned();

            let mut result = serde_json::json!({
                "type": "stdio",
                "command": command,
                "args": args,
            });

            if let Some(env_val) = env {
                if env_val.is_object() && !env_val.as_object().map(|o| o.is_empty()).unwrap_or(true)
                {
                    result["env"] = env_val;
                }
            }

            // Ensure no cmd /c for remote Linux
            command_normalize::unwrap_cmd_c(&result)
        }
        "http" | "sse" => {
            let url = server
                .server_config
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let headers = server.server_config.get("headers").cloned();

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

            result
        }
        _ => server.server_config.clone(),
    }
}

/// Check whether a file mapping is part of the MCP-specific sync path.
/// Claude Code is handled by direct ~/.claude.json writes, not file mappings.
fn is_mapped_mcp_config_file(mapping_id: &str) -> bool {
    matches!(
        mapping_id,
        "opencode-main"
            | "opencode-oh-my"
            | "codex-config"
            | "grok-config"
            | "geminicli-settings"
            | "pi-mcp"
            | "omp-mcp"
            | "kimi-mcp"
            | "hermes-config"
            | "dsh-mcp"
            | "dsh-profile-patch"
            | "claude-desktop-config"
            | "zcode-cli-config"
            | "omo-native-mcp"
            | "workbuddy-mcp"
            | "codebuddy-mcp"
    )
}

/// Post-process a synced remote MCP config copy: prune excluded server entries
/// first (the shared filter applies to file-mapping targets too), then strip
/// Windows-only `cmd /c` wrappers. One remote read, at most one write.
async fn post_process_remote_mcp_file(
    session: &SshSession,
    remote_path: &str,
    module: &str,
    excluded_names: &std::collections::HashSet<String>,
) -> Result<(), String> {
    let content = read_remote_file(session, remote_path).await?;
    if content.trim().is_empty() {
        return Ok(());
    }

    let pruned = command_normalize::prune_excluded_mcp_servers(
        &content,
        module,
        remote_path,
        excluded_names,
    )?;

    // SSH target is an independent Linux box (no /mnt, no Windows exes), so
    // commands are left unchanged — only the cmd /c wrapper is stripped.
    let identity = |s: &str| s.to_string();

    let processed = match module {
        "opencode" => command_normalize::process_opencode_json(&pruned, false, &identity)?,
        "codex" => {
            if remote_path.ends_with(".toml") {
                command_normalize::process_codex_toml(&pruned, false, &identity)?
            } else {
                pruned.clone()
            }
        }
        // OmO Native keeps MCP servers in `~/.omo/agent/mcp.json` under
        // `mcpServers` — the same Claude-shaped stdio config as Pi.
        "geminicli" | "pi" | "oh_my_pi" | "claude_desktop" | "omo_native" => {
            command_normalize::process_claude_json(&pruned, false, &identity)?
        }
        // Kimi / WorkBuddy / CodeBuddy carry MCP servers in standard
        // `mcpServers` JSON.
        "kimi" | "workbuddy" | "codebuddy" => {
            command_normalize::process_claude_json(&pruned, false, &identity)?
        }
        // Hermes mcp_servers lives in YAML; dsh uses the cordis patch DSL
        // (also YAML). Both carry `cmd /c` on Windows and need it stripped
        // for the Linux SSH target.
        "hermes" => command_normalize::process_hermes_yaml_mcp_servers(&pruned, &identity)?,
        "dsh" => command_normalize::process_cordis_patch_yaml(&pruned, &identity)?,
        // ZCode keeps Claude-shaped stdio servers under `mcp.servers`.
        "zcode" => command_normalize::process_zcode_json(&pruned, false, &identity)?,
        // Grok has no cmd /c wrapper, but its pruned content still must be
        // written back when a server was removed.
        "grok" => pruned.clone(),
        _ => pruned.clone(),
    };

    if processed != content {
        write_remote_file(session, remote_path, &processed).await?;
        info!("Post-processed remote MCP config: {}", remote_path);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_mapped_mcp_config_file;

    #[test]
    fn recognizes_gemini_cli_settings_as_mcp_config_file() {
        assert!(is_mapped_mcp_config_file("geminicli-settings"));
    }

    #[test]
    fn recognizes_pi_mcp_as_mcp_config_file() {
        assert!(is_mapped_mcp_config_file("pi-mcp"));
    }

    #[test]
    fn excludes_gemini_cli_non_mcp_file_mappings() {
        assert!(!is_mapped_mcp_config_file("geminicli-env"));
        assert!(!is_mapped_mcp_config_file("geminicli-prompt"));
        assert!(!is_mapped_mcp_config_file("geminicli-oauth"));
    }

    #[test]
    fn excludes_pi_non_mcp_file_mappings() {
        assert!(!is_mapped_mcp_config_file("pi-settings"));
        assert!(!is_mapped_mcp_config_file("pi-auth"));
        assert!(!is_mapped_mcp_config_file("pi-prompt"));
    }

    /// OmO Native 的 `mcp.json` 必须参与 SSH 同步（同 WSL 侧的理由）。
    #[test]
    fn recognizes_omo_native_mcp_as_mcp_config_file() {
        assert!(is_mapped_mcp_config_file("omo-native-mcp"));
        assert!(!is_mapped_mcp_config_file("omo-native-config"));
        assert!(!is_mapped_mcp_config_file("omo-native-models"));
        assert!(!is_mapped_mcp_config_file("omo-native-auth"));
        assert!(!is_mapped_mcp_config_file("omo-native-prompt"));
    }

    #[test]
    fn recognizes_workbuddy_and_codebuddy_mcp_config_files() {
        assert!(is_mapped_mcp_config_file("workbuddy-mcp"));
        assert!(is_mapped_mcp_config_file("codebuddy-mcp"));
        assert!(!is_mapped_mcp_config_file("workbuddy-models"));
        assert!(!is_mapped_mcp_config_file("codebuddy-models"));
        assert!(!is_mapped_mcp_config_file("codebuddy-settings"));
        assert!(!is_mapped_mcp_config_file("codebuddy-prompt"));
    }
}
