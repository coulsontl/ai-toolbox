use super::key_file;
use super::types::{
    SSHConnection, SSHConnectionResult, SSHFileMapping, SSHStatusResult, SSHSyncConfig,
    SyncProgress, SyncResult,
};
use super::{adapter, session::SshSession, session::SshSessionState, sync};
use crate::coding::claude_code::plugin_metadata_sync;
use crate::coding::codex::constants::AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME;
use crate::coding::config_cleanup;
use crate::coding::dsh::constants::{
    DSH_CREDENTIALS_FILE, DSH_MCP_FILE, DSH_PROMPT_FILE, DSH_SETTINGS_FILE,
};
use crate::coding::dsh::profile_patch;
use crate::coding::host_local_config::{
    self, HostLocalSpec, HostLocalValue, PlatformClass,
};
use crate::coding::oh_my_pi::constants::{
    OMP_CONFIG_FILE, OMP_MCP_FILE, OMP_MODELS_FILE, OMP_PROMPT_FILE,
};
use crate::coding::pi::constants::{
    PI_AUTH_FILE, PI_MCP_FILE, PI_MODELS_FILE, PI_PROMPT_FILE, PI_SETTINGS_FILE,
};
use crate::coding::runtime_location;
use crate::db::helpers::{db_delete, db_delete_all, db_get, db_list, db_patch_fields, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, SyncEntityKind};
use crate::db::SqliteDbState;
use chrono::Local;
use std::path::Path;
use crate::host::Emitter;

// ============================================================================
// 内部共享函数
// ============================================================================

/// Normalise the private key fields on an SSHConnection.
///
/// If the user pasted key content into `private_key_path` (detected by `-----BEGIN`),
/// move it to `private_key_content` and clear `private_key_path`.
fn normalise_key_fields(conn: &mut SSHConnection) {
    // If privateKeyPath actually contains key content, move it
    if key_file::is_private_key_content(&conn.private_key_path) {
        conn.private_key_content = conn.private_key_path.clone();
        conn.private_key_path.clear();
    }
}

fn ssh_connection_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_order", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

fn ssh_mapping_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_text("module", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

fn load_ssh_config_record(state: &SqliteDbState) -> Result<Option<serde_json::Value>, String> {
    state.with_conn(|conn| db_get(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config"))
}

fn patch_ssh_config_record(
    state: &SqliteDbState,
    fields: &[(&str, serde_json::Value)],
) -> Result<(), String> {
    state.with_conn(|conn| {
        if db_get(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config")?.is_none() {
            db_put(
                conn,
                DbTable::SyncEntity(SyncEntityKind::SshConfig),
                "config",
                &adapter::config_to_db_value(&SSHSyncConfig::default()),
            )?;
        }
        db_patch_fields(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config", fields)?;
        Ok(())
    })
}

fn save_ssh_config_record(state: &SqliteDbState, config: &SSHSyncConfig) -> Result<(), String> {
    patch_ssh_config_record(
        state,
        &[
            ("enabled", serde_json::json!(config.enabled)),
            (
                "active_connection_id",
                serde_json::json!(config.active_connection_id),
            ),
            (
                "claude_root_permission_fix",
                serde_json::json!(config.claude_root_permission_fix),
            ),
        ],
    )
}

fn load_ssh_connections(state: &SqliteDbState) -> Result<Vec<SSHConnection>, String> {
    let order = ssh_connection_order()?;
    state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::SyncEntity(SyncEntityKind::SshConnection), Some(&order))?
            .into_iter()
            .map(adapter::connection_from_db_value)
            .collect())
    })
}

fn load_ssh_file_mappings(state: &SqliteDbState) -> Result<Vec<SSHFileMapping>, String> {
    let order = ssh_mapping_order()?;
    state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), Some(&order))?
            .into_iter()
            .map(adapter::mapping_from_db_value)
            .collect())
    })
}

/// 内部共享函数：从数据库读取完整 SSH 配置
/// 参数 include_file_mappings 控制是否加载 file_mappings（mcp_sync/skills_sync 不需要）
pub async fn get_ssh_config_internal(
    db: &SqliteDbState,
    include_file_mappings: bool,
) -> Result<SSHSyncConfig, String> {
    let file_mappings = if include_file_mappings {
        let file_mappings = load_ssh_file_mappings(db)?;
        backfill_default_file_mappings(db, file_mappings).await
    } else {
        vec![]
    };
    let config_record = load_ssh_config_record(db)?;
    let connections = load_ssh_connections(db)?;
    let module_statuses = runtime_location::get_wsl_direct_status_map_async(db).await?;

    match config_record {
        Some(record) => {
            let mut config = adapter::config_from_db_value(record, file_mappings, connections);
            config.module_statuses = module_statuses;
            Ok(config)
        }
        _ => Ok(SSHSyncConfig {
            file_mappings,
            connections,
            module_statuses,
            ..SSHSyncConfig::default()
        }),
    }
}

fn get_active_connection<'a>(config: &'a SSHSyncConfig) -> Result<&'a SSHConnection, String> {
    config
        .connections
        .iter()
        .find(|connection| connection.id == config.active_connection_id)
        .ok_or_else(|| format!("当前 SSH 活跃连接不存在: {}", config.active_connection_id))
}

async fn ensure_session_matches_active_connection(
    session: &mut SshSession,
    config: &SSHSyncConfig,
) -> Result<(), String> {
    let active_connection = get_active_connection(config)?;
    let current_connection_id = session.conn().map(|connection| connection.id.as_str());

    if current_connection_id != Some(config.active_connection_id.as_str()) {
        log::info!(
            "SSH session active connection mismatch, reconnecting: session_connection_id={:?}, target_connection_id={}, target_connection_name={}",
            current_connection_id,
            config.active_connection_id,
            active_connection.name
        );
        session.connect(active_connection).await?;
    }

    session.ensure_connected().await
}

pub async fn restore_ssh_session_from_saved_config(
    db: &SqliteDbState,
    session_state: &SshSessionState,
) -> Result<(), String> {
    let config = get_ssh_config_internal(db, false).await?;
    if !config.enabled || config.active_connection_id.is_empty() {
        return Ok(());
    }

    let mut session = session_state.0.lock().await;
    ensure_session_matches_active_connection(&mut session, &config)
        .await
        .map_err(|error| format!("恢复 SSH 会话失败: {}", error))
}

// ============================================================================
// SSH Config Commands
// ============================================================================

/// Get SSH sync configuration (config + connections + file file_mappings)
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_get_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<SSHSyncConfig, String> {
    let db = state.db();
    get_ssh_config_internal(db, true).await
}

/// Save SSH sync configuration (enabled, active_connection_id, etc.)
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_save_config(
    state: crate::host::State<'_, SqliteDbState>,
    session_state: crate::host::State<'_, SshSessionState>,
    app: crate::host::AppHandle,
    config: SSHSyncConfig,
) -> Result<(), String> {
    for mapping in config.file_mappings.iter() {
        validate_file_mapping_cleanup_paths(mapping)?;
    }

    {
        save_ssh_config_record(&state, &config)?;

        // Update file file_mappings
        for mapping in config.file_mappings.iter() {
            let mapping_data = adapter::mapping_to_db_value(mapping);
            state.with_conn(|conn| {
                db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), &mapping.id, &mapping_data)
            })?;
        }
    }

    // 连接生命周期管理
    let mut session = session_state.0.lock().await;
    if config.enabled && !config.active_connection_id.is_empty() {
        // 找到目标连接并建立/切换主连接
        if let Some(conn) = config
            .connections
            .iter()
            .find(|c| c.id == config.active_connection_id)
        {
            let _ = session.connect(conn).await;
        }
    } else if !config.enabled {
        // 禁用时断开主连接
        session.disconnect().await;

        // 清除同步状态，避免残留错误信息
        patch_ssh_config_record(
            &state,
            &[
                ("last_sync_status", serde_json::Value::Null),
                ("last_sync_error", serde_json::Value::Null),
            ],
        )?;
    }

    // Emit event to refresh UI
    let _ = app.emit("ssh-config-changed", ());

    Ok(())
}

/// Patch the Claude root permission fix preference without saving the whole
/// SSH sync config. A full save would also rewrite the current file mappings
/// and may reconnect the session just to toggle a preference.
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_set_claude_root_permission_fix(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    patch_ssh_config_record(
        &state,
        &[("claude_root_permission_fix", serde_json::json!(enabled))],
    )?;
    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Patch the Skills sync filter fields without rewriting the rest of the SSH
/// config (file mappings, session, or sync diagnostics). Does not touch
/// `last_sync_warnings` / `last_sync_status`.
fn update_ssh_skills_sync_filter_record(
    state: &SqliteDbState,
    enabled: bool,
    mode: &str,
    skill_ids: &[String],
) -> Result<(), String> {
    let normalized_mode =
        crate::coding::skills::sync_filter::validate_skills_sync_mode(mode)?;
    let normalized_skill_ids =
        crate::coding::skills::sync_filter::normalize_skills_sync_ids(skill_ids);
    patch_ssh_config_record(
        state,
        &[
            (
                "skills_sync_filter_enabled",
                serde_json::json!(enabled),
            ),
            ("skills_sync_mode", serde_json::json!(normalized_mode)),
            ("skills_sync_ids", serde_json::json!(normalized_skill_ids)),
        ],
    )
}

/// Patch the Skills sync filter preferences without saving the whole SSH sync
/// config or reconnecting the session.
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_set_skills_sync_filter(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    enabled: bool,
    mode: String,
    skill_ids: Vec<String>,
) -> Result<(), String> {
    update_ssh_skills_sync_filter_record(&state, enabled, &mode, &skill_ids)?;
    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Patch the MCP sync filter fields without rewriting the rest of the SSH
/// config (`skills_sync_*`, file mappings, session, or sync diagnostics). The
/// shared scope switch is `skills_sync_filter_enabled`.
fn update_ssh_mcp_sync_filter_record(
    state: &SqliteDbState,
    mode: &str,
    server_ids: &[String],
) -> Result<(), String> {
    let normalized_mode = crate::coding::skills::sync_filter::validate_skills_sync_mode(mode)?;
    let normalized_server_ids =
        crate::coding::skills::sync_filter::normalize_skills_sync_ids(server_ids);
    patch_ssh_config_record(
        state,
        &[
            ("mcp_sync_mode", serde_json::json!(normalized_mode)),
            ("mcp_sync_ids", serde_json::json!(normalized_server_ids)),
        ],
    )
}

/// Patch the MCP sync filter preferences without saving the whole SSH sync
/// config, touching Skills filter fields, or reconnecting the session.
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_set_mcp_sync_filter(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mode: String,
    server_ids: Vec<String>,
) -> Result<(), String> {
    update_ssh_mcp_sync_filter_record(&state, &mode, &server_ids)?;
    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

// ============================================================================
// SSH Connection Commands
// ============================================================================

/// List all SSH connection presets
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_list_connections(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<SSHConnection>, String> {
    load_ssh_connections(state.db())
}

/// Create a new SSH connection preset
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_create_connection(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mut connection: SSHConnection,
) -> Result<(), String> {
    normalise_key_fields(&mut connection);

    let conn_data = adapter::connection_to_db_value(&connection);
    state.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshConnection), &connection.id, &conn_data))?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Update an existing SSH connection preset
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_update_connection(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mut connection: SSHConnection,
) -> Result<(), String> {
    normalise_key_fields(&mut connection);

    let conn_data = adapter::connection_to_db_value(&connection);
    state.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshConnection), &connection.id, &conn_data))?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Delete an SSH connection preset
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_delete_connection(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    state.with_conn(|conn| {
        db_delete(conn, DbTable::SyncEntity(SyncEntityKind::SshConnection), &id)?;
        if let Some(mut config_data) = db_get(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config")? {
            if config_data
                .get("active_connection_id")
                .and_then(|value| value.as_str())
                == Some(id.as_str())
            {
                if let Some(payload) = config_data.as_object_mut() {
                    payload.insert(
                        "active_connection_id".to_string(),
                        serde_json::Value::String(String::new()),
                    );
                }
                db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config", &config_data)?;
            }
        }
        Ok(())
    })?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Set active connection (and optionally trigger sync)
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_set_active_connection(
    state: crate::host::State<'_, SqliteDbState>,
    session_state: crate::host::State<'_, SshSessionState>,
    app: crate::host::AppHandle,
    connection_id: String,
) -> Result<(), String> {
    {
        state.with_conn(|conn| {
            let mut config_data = db_get(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config")?
                .unwrap_or_else(|| adapter::config_to_db_value(&SSHSyncConfig::default()));
            if let Some(payload) = config_data.as_object_mut() {
                payload.insert(
                    "active_connection_id".to_string(),
                    serde_json::Value::String(connection_id.clone()),
                );
            }
            db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshConfig), "config", &config_data)
        })?;
    }

    // 切换连接：找到目标连接并建立主连接
    let config = ssh_get_config(state.clone()).await?;
    if config.enabled {
        if let Some(conn) = config.connections.iter().find(|c| c.id == connection_id) {
            let mut session = session_state.0.lock().await;
            if session.connect(conn).await.is_ok() && session.try_acquire_sync_lock() {
                let result = do_full_sync(&state, &app, &session, &config, None, None).await;
                session.release_sync_lock();
                let _ = update_sync_status(state.inner(), &result).await;
                let _ = app.emit("ssh-sync-completed", result);
            }
        }
    }

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Test an SSH connection (async, non-blocking)
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_test_connection(mut connection: SSHConnection) -> SSHConnectionResult {
    normalise_key_fields(&mut connection);

    sync::test_connection(&connection).await
}

// ============================================================================
// File Mapping Commands
// ============================================================================

fn validate_file_mapping_cleanup_paths(mapping: &SSHFileMapping) -> Result<(), String> {
    config_cleanup::cleanup_paths_for_mapping(
        mapping.is_directory,
        mapping.is_pattern,
        &mapping.remote_path,
        &mapping.local_path,
        &mapping.cleanup_paths,
    )
    .map(|_| ())
}

/// Add a new SSH file mapping
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_add_file_mapping(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mapping: SSHFileMapping,
) -> Result<(), String> {
    validate_file_mapping_cleanup_paths(&mapping)?;
    let mapping_data = adapter::mapping_to_db_value(&mapping);
    state.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), &mapping.id, &mapping_data))?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Update an existing SSH file mapping
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_update_file_mapping(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mapping: SSHFileMapping,
) -> Result<(), String> {
    validate_file_mapping_cleanup_paths(&mapping)?;
    let mapping_data = adapter::mapping_to_db_value(&mapping);
    state.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), &mapping.id, &mapping_data))?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Delete an SSH file mapping
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_delete_file_mapping(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    state.with_conn(|conn| db_delete(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), &id).map(|_| ()))?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

/// Reset all SSH file file_mappings
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_reset_file_mappings(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
) -> Result<(), String> {
    state.with_conn(|conn| db_delete_all(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping)).map(|_| ()))?;

    let _ = app.emit("ssh-config-changed", ());
    Ok(())
}

// ============================================================================
// Sync Commands
// ============================================================================

/// Internal full sync implementation
pub async fn do_full_sync(
    state: &SqliteDbState,
    app: &crate::host::AppHandle,
    session: &SshSession,
    config: &SSHSyncConfig,
    module: Option<&str>,
    skip_modules: Option<&[String]>,
) -> SyncResult {
    // The sync pipeline is POSIX-only. Probe before touching the remote so a
    // Windows host fails once with an actionable message instead of failing
    // every mapping with a mojibake shell error.
    let shell_kind = session.detect_shell_kind().await;
    if !shell_kind.is_posix() {
        let message = format!(
            "远端 Shell 不是 POSIX（{}），当前版本仅支持 Linux/macOS 远端，已停止同步",
            shell_kind.display_name()
        );
        log::warn!("SSH full sync blocked: {}", message);
        return SyncResult {
            success: false,
            synced_files: vec![],
            skipped_files: vec![],
            errors: vec![message],
            warnings: vec![],
        };
    }

    let claude_root_permission_fix = if config.claude_root_permission_fix {
        match session.exec_command("id -u").await {
            Ok(output) => {
                let is_root = output.trim().parse::<u32>().ok() == Some(0);
                log::info!(
                    "SSH remote root check for Claude permission fix: is_root={}",
                    is_root
                );
                is_root
            }
            Err(error) => {
                log::warn!(
                    "SSH remote root check failed, skipping Claude permission fix: {}",
                    error
                );
                false
            }
        }
    } else {
        false
    };

    let total_mapping_count = config.file_mappings.len();
    let enabled_mapping_count = config.file_mappings.iter().filter(|m| m.enabled).count();
    let disabled_mapping_count = total_mapping_count.saturating_sub(enabled_mapping_count);
    log::info!(
        "SSH full sync start: module={:?}, skip_modules={:?}, file_mappings_total={}, file_mappings_enabled={}, file_mappings_disabled={}, sync_mcp={}, sync_skills={}",
        module,
        skip_modules,
        total_mapping_count,
        enabled_mapping_count,
        disabled_mapping_count,
        config.sync_mcp,
        config.sync_skills
    );

    // Emit initial progress
    let enabled_file_mappings: Vec<_> = config.file_mappings.iter().filter(|m| m.enabled).collect();
    let total_files = enabled_file_mappings.len() as u32;
    let _ = app.emit(
        "ssh-sync-progress",
        SyncProgress {
            phase: "files".to_string(),
            current_item: "准备中...".to_string(),
            current: 0,
            total: total_files,
            message: format!("文件同步: 0/{}", total_files),
            current_file: None,
        },
    );

    // Resolve dynamic config paths
    let db = state.db();
    let file_mappings = resolve_dynamic_paths_with_db(&db, config.file_mappings.clone()).await;
    log::info!(
        "SSH full sync resolved dynamic file_mappings: resolved_count={}",
        file_mappings.len()
    );

    // Sync file file_mappings with progress
    let mut result = sync_file_mappings_with_progress(
        &file_mappings,
        session,
        module,
        skip_modules,
        app,
        claude_root_permission_fix,
    )
    .await;
    log::info!(
        "SSH full sync file stage completed: synced_files={}, skipped_files={}, errors={}",
        result.synced_files.len(),
        result.skipped_files.len(),
        result.errors.len()
    );
    if result.errors.is_empty() && result.synced_files.is_empty() {
        log::warn!(
            "SSH full sync file stage uploaded zero files: skipped_files={}, module={:?}, skip_modules={:?}",
            result.skipped_files.len(),
            module,
            skip_modules
        );
    }

    let skip_claude = skip_modules
        .map(|modules| modules.iter().any(|m| m == "claude"))
        .unwrap_or(false);
    if !skip_claude && (module.is_none() || module == Some("claude")) {
        if let Err(error) = rewrite_claude_plugin_metadata_on_remote(&db, session).await {
            log::warn!("Claude plugin metadata SSH rewrite failed: {}", error);
            result
                .errors
                .push(format!("Claude plugins metadata rewrite: {}", error));
        }
    }

    // Also sync MCP and Skills
    if config.sync_mcp {
        log::info!("SSH full sync entering MCP sync stage");
        if let Err(e) = super::mcp_sync::sync_mcp_to_ssh(state, session, app.clone()).await {
            log::warn!("MCP SSH sync failed: {}", e);
            result.errors.push(format!("MCP sync: {}", e));
            result.success = false;
        }
    } else {
        log::info!("SSH full sync skipped MCP sync stage because sync_mcp=false");
    }
    if config.sync_skills {
        log::info!("SSH full sync entering Skills sync stage");
        let mut skills_warnings = Vec::new();
        let skills_result = super::skills_sync::sync_skills_to_ssh_with_warnings(
            state,
            session,
            app.clone(),
            &mut skills_warnings,
        )
        .await;
        result.warnings.extend(skills_warnings);
        if let Err(e) = skills_result {
            log::warn!("Skills SSH sync failed: {}", e);
            result.errors.push(format!("Skills sync: {}", e));
            result.success = false;
        }
    } else {
        log::info!("SSH full sync skipped Skills sync stage because sync_skills=false");
    }

    // Ensure OpenClaw config exists on remote (create empty {} if missing)
    let skip_openclaw = skip_modules
        .map(|modules| modules.iter().any(|m| m == "openclaw"))
        .unwrap_or(false);
    if !skip_openclaw && (module.is_none() || module == Some("openclaw")) {
        log::info!("SSH full sync ensuring OpenClaw remote config exists");
        if let Err(e) = ensure_openclaw_config_on_remote(state, session).await {
            log::warn!("OpenClaw SSH config init failed: {}", e);
        }
    } else {
        log::info!(
            "SSH full sync skipped OpenClaw remote config init: module={:?}, skip_openclaw={}",
            module,
            skip_openclaw
        );
    }

    // Mirror the applied model lists into the remote Paseo config. This is a
    // side copy like the Claude plugin metadata rewrite: a failure must not
    // fail the file/MCP/Skills sync.
    if config.enabled {
        if module.is_none() || module == Some("claude") {
            if let Err(error) = sync_paseo_models_to_ssh(
                db,
                session,
                crate::coding::paseo::PaseoProvider::Claude,
            )
            .await
            {
                log::warn!("Paseo Claude model sync to SSH failed: {}", error);
                result
                    .warnings
                    .push(format!("Paseo Claude model sync: {}", error));
            }
        }
        if module.is_none() || module == Some("codex") {
            if let Err(error) = sync_paseo_models_to_ssh(
                db,
                session,
                crate::coding::paseo::PaseoProvider::Codex,
            )
            .await
            {
                log::warn!("Paseo Codex model sync to SSH failed: {}", error);
                result
                    .warnings
                    .push(format!("Paseo Codex model sync: {}", error));
            }
        }
    }

    log::info!(
        "SSH full sync completed: success={}, synced_files={}, skipped_files={}, errors={}",
        result.success,
        result.synced_files.len(),
        result.skipped_files.len(),
        result.errors.len()
    );
    result
}

async fn sync_paseo_models_to_ssh(
    db: &SqliteDbState,
    session: &SshSession,
    provider: crate::coding::paseo::PaseoProvider,
) -> Result<(), String> {
    let settings = crate::settings::store::load_settings_from_sqlite_state(db)?;
    let enabled = match provider {
        crate::coding::paseo::PaseoProvider::Claude => settings.sync_claude_models_to_paseo,
        crate::coding::paseo::PaseoProvider::Codex => settings.sync_codex_models_to_paseo,
    };
    if !enabled {
        return Ok(());
    }

    let settings_config = match provider {
        crate::coding::paseo::PaseoProvider::Claude => {
            crate::coding::claude_code::list_claude_providers_from_sqlite(db)?
                .into_iter()
                .find(|provider| provider.is_applied)
                .map(|provider| provider.settings_config)
        }
        crate::coding::paseo::PaseoProvider::Codex => {
            crate::coding::codex::list_codex_providers_from_sqlite(db)?
                .into_iter()
                .find(|provider| provider.is_applied)
                .map(|provider| provider.settings_config)
        }
    };
    let Some(settings_config) = settings_config else {
        return Ok(());
    };

    let models = crate::coding::paseo::build_models_for_provider(provider, &settings_config)?;
    if models.is_empty() {
        return Ok(());
    }

    let config_path = "~/.paseo/config.json";
    let existing = sync::read_remote_file(session, config_path).await?;
    if existing.trim().is_empty() {
        return Ok(());
    }
    let updated = crate::coding::paseo::patch_paseo_config_text(&existing, provider, &models)?;
    sync::write_remote_file_atomic(session, config_path, &updated).await?;

    if let Err(error) = session
        .exec_command("bash -lc 'paseo daemon reload --json'")
        .await
    {
        log::warn!("Paseo daemon reload failed after SSH model sync: {}", error);
    }
    Ok(())
}

async fn rewrite_claude_plugin_metadata_on_remote(
    db: &SqliteDbState,
    session: &SshSession,
) -> Result<(), String> {
    let source_plugins_root = runtime_location::get_claude_plugins_dir_async(db)
        .await?
        .to_string_lossy()
        .to_string();
    let target_plugins_root_raw =
        runtime_location::get_claude_wsl_target_path_async(db, "plugins").await;

    // Claude CLI 2.1.126+ does not expand `~` inside `installLocation` /
    // `installPath`. Resolve the remote `$HOME` once so the values we write back
    // are absolute Linux paths, while the read/write helpers still consume the
    // original `~`-prefixed path through shell expansion.
    let target_plugins_root =
        expand_tilde_with_remote_home(session, &target_plugins_root_raw).await?;

    for file_name in ["known_marketplaces.json", "installed_plugins.json"] {
        let target_file_path = format!(
            "{}/{}",
            target_plugins_root_raw.trim_end_matches('/'),
            file_name
        );
        let existing_content = sync::read_remote_file(session, &target_file_path).await?;
        if existing_content.trim().is_empty() {
            continue;
        }

        let Some(rewritten_content) =
            plugin_metadata_sync::rewrite_claude_plugin_metadata_if_needed(
                file_name,
                &existing_content,
                &source_plugins_root,
                &target_plugins_root,
            )?
        else {
            continue;
        };

        sync::write_remote_file(session, &target_file_path, &rewritten_content).await?;
    }

    Ok(())
}

async fn expand_tilde_with_remote_home(session: &SshSession, path: &str) -> Result<String, String> {
    if !path.starts_with('~') {
        return Ok(path.to_string());
    }
    let home = sync::get_remote_user_home(session).await?;
    Ok(runtime_location::expand_home_from_user_root(
        Some(&home),
        path,
    ))
}

/// Sync file file_mappings with progress events
async fn sync_file_mappings_with_progress(
    file_mappings: &[SSHFileMapping],
    session: &SshSession,
    module_filter: Option<&str>,
    skip_modules: Option<&[String]>,
    app: &crate::host::AppHandle,
    claude_root_permission_fix: bool,
) -> SyncResult {
    let mut synced_files = vec![];
    let mut skipped_files = vec![];
    let mut errors = vec![];
    let mut filtered_file_mappings = Vec::new();
    let mut disabled_mapping_count = 0usize;
    let mut filtered_by_module_count = 0usize;
    let mut filtered_by_skip_modules_count = 0usize;

    for mapping in file_mappings {
        if !mapping.enabled {
            disabled_mapping_count += 1;
            log::trace!(
                "SSH sync mapping skipped: id={}, name={}, module={}, reason=disabled",
                mapping.id,
                mapping.name,
                mapping.module
            );
            continue;
        }
        if module_filter.is_some() && Some(mapping.module.as_str()) != module_filter {
            filtered_by_module_count += 1;
            log::trace!(
                "SSH sync mapping skipped: id={}, name={}, module={}, reason=module_filter_mismatch, module_filter={:?}",
                mapping.id,
                mapping.name,
                mapping.module,
                module_filter
            );
            continue;
        }
        if skip_modules
            .map(|skip| {
                skip.iter()
                    .any(|module_name| module_name == &mapping.module)
            })
            .unwrap_or(false)
        {
            filtered_by_skip_modules_count += 1;
            log::trace!(
                "SSH sync mapping skipped: id={}, name={}, module={}, reason=skip_modules, skip_modules={:?}",
                mapping.id,
                mapping.name,
                mapping.module,
                skip_modules
            );
            continue;
        }
        filtered_file_mappings.push(mapping);
    }

    let total = filtered_file_mappings.len() as u32;
    log::info!(
        "SSH sync mapping filter summary: total_file_mappings={}, selected_file_mappings={}, disabled_file_mappings={}, filtered_by_module={}, filtered_by_skip_modules={}, module_filter={:?}, skip_modules={:?}",
        file_mappings.len(),
        filtered_file_mappings.len(),
        disabled_mapping_count,
        filtered_by_module_count,
        filtered_by_skip_modules_count,
        module_filter,
        skip_modules
    );

    for (idx, mapping) in filtered_file_mappings.iter().enumerate() {
        let current = (idx + 1) as u32;

        let _ = app.emit(
            "ssh-sync-progress",
            SyncProgress {
                phase: "files".to_string(),
                current_item: mapping.name.clone(),
                current,
                total,
                message: format!("文件同步: {}/{} - {}", current, total, mapping.name),
                current_file: None,
            },
        );

        let report_current_file = |current_file: String| {
            let _ = app.emit(
                "ssh-sync-progress",
                SyncProgress {
                    phase: "files".to_string(),
                    current_item: mapping.name.clone(),
                    current,
                    total,
                    message: format!("文件同步: {}/{} - {}", current, total, mapping.name),
                    current_file: Some(current_file),
                },
            );
        };

        let host_local_values = match prepare_host_local_values_on_ssh(mapping, session).await {
            Ok(values) => values,
            Err(error) => {
                log::warn!(
                    "SSH sync mapping skipped to protect host-local fields: id={}, name={}, remote_path={}, error={}",
                    mapping.id,
                    mapping.name,
                    mapping.remote_path,
                    error
                );
                errors.push(format!("{}: {}", mapping.name, error));
                continue;
            }
        };

        match sync::sync_file_mapping_with_progress(mapping, session, Some(&report_current_file))
            .await
        {
            Ok(None) => {
                skipped_files.push(mapping.name.clone());
                continue;
            }
            Ok(Some(mut files)) => {
                if !files.is_empty() {
                    match post_process_synced_file_on_ssh(
                        mapping,
                        session,
                        claude_root_permission_fix,
                        host_local_values.as_ref(),
                    )
                    .await
                    {
                        Ok(Some(processed_file)) => files.push(processed_file),
                        Ok(None) => {}
                        Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                    }
                }

                match reconcile_codex_prompt_files_on_ssh(
                    mapping,
                    session,
                    Some(&report_current_file),
                )
                .await
                {
                    Ok(prompt_files) => files.extend(prompt_files),
                    Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                }
                match sync_codex_model_catalog_on_ssh(mapping, session, Some(&report_current_file))
                    .await
                {
                    Ok(catalog_files) => files.extend(catalog_files),
                    Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                }
                if files.is_empty() {
                    log::warn!(
                        "SSH sync mapping produced no uploaded files: id={}, name={}, module={}, local_path={}, remote_path={}",
                        mapping.id,
                        mapping.name,
                        mapping.module,
                        mapping.local_path,
                        mapping.remote_path
                    );
                    skipped_files.push(mapping.name.clone());
                    continue;
                }
                log::trace!(
                    "SSH sync mapping uploaded files: id={}, name={}, module={}, uploaded_count={}, remote_path={}",
                    mapping.id,
                    mapping.name,
                    mapping.module,
                    files.len(),
                    mapping.remote_path
                );
                synced_files.extend(files);
            }
            Err(e) => {
                log::warn!(
                    "SSH sync mapping failed: id={}, name={}, module={}, local_path={}, remote_path={}, error={}",
                    mapping.id,
                    mapping.name,
                    mapping.module,
                    mapping.local_path,
                    mapping.remote_path,
                    e
                );
                errors.push(format!("{}: {}", mapping.name, e));
            }
        }
    }

    SyncResult {
        success: errors.is_empty(),
        synced_files,
        skipped_files,
        errors,
        warnings: vec![],
    }
}

fn is_claude_settings_json_mapping(mapping: &SSHFileMapping) -> bool {
    if mapping.module != "claude" || mapping.is_directory || mapping.is_pattern {
        return false;
    }

    let file_name = mapping
        .remote_path
        .trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("");

    matches!(file_name, "settings.json" | "settings.local.json")
}

struct SshHostLocalPreservation {
    spec: &'static HostLocalSpec,
    target_values: Vec<Option<HostLocalValue>>,
}

/// Read the target file before uploading so its host-local fields survive the
/// whole-file overwrite. A target file that exists but cannot be parsed aborts
/// this mapping: downloading a partial merge would be worse than skipping it.
async fn prepare_host_local_values_on_ssh(
    mapping: &SSHFileMapping,
    session: &SshSession,
) -> Result<Option<SshHostLocalPreservation>, String> {
    let Some(spec) = host_local_config::spec_for_sync_mapping(
        &mapping.module,
        &mapping.id,
        mapping.is_directory,
        mapping.is_pattern,
        &mapping.local_path,
        &mapping.remote_path,
    ) else {
        return Ok(None);
    };

    let target_content = sync::read_remote_file(session, &mapping.remote_path).await?;
    let target_values =
        host_local_config::extract_target_values(&target_content, spec, PlatformClass::Unix)
            .map_err(|error| {
                format!(
                    "远端文件 {} 无法解析（{}），已跳过同步以保护其中的本机字段",
                    mapping.remote_path, error
                )
            })?;

    Ok(Some(SshHostLocalPreservation {
        spec,
        target_values,
    }))
}

async fn post_process_synced_file_on_ssh(
    mapping: &SSHFileMapping,
    session: &SshSession,
    claude_root_permission_fix: bool,
    host_local_values: Option<&SshHostLocalPreservation>,
) -> Result<Option<String>, String> {
    let mut cleanup_paths = Vec::new();
    if mapping.id == "claude-settings" {
        cleanup_paths.extend(
            config_cleanup::CLAUDE_NON_WINDOWS_TARGET_CLEANUP_PATHS
                .iter()
                .map(|path| (*path).to_string()),
        );
    }
    cleanup_paths.extend(mapping.cleanup_paths.iter().cloned());

    let cleanup_paths = config_cleanup::cleanup_paths_for_mapping(
        mapping.is_directory,
        mapping.is_pattern,
        &mapping.remote_path,
        &mapping.local_path,
        &cleanup_paths,
    )?;

    let needs_permission_fix =
        claude_root_permission_fix && is_claude_settings_json_mapping(mapping);
    if cleanup_paths.is_empty() && !needs_permission_fix && host_local_values.is_none() {
        return Ok(None);
    }

    let content = sync::read_remote_file(session, &mapping.remote_path).await?;
    let mut updated_content = content;
    let mut applied_actions = Vec::new();

    if let Some(preservation) = host_local_values {
        let fill_missing = PlatformClass::current() == PlatformClass::Unix;
        if let Some(merged_content) = host_local_config::apply_values(
            &updated_content,
            preservation.spec,
            &preservation.target_values,
            fill_missing,
            PlatformClass::Unix,
        )? {
            updated_content = merged_content;
            applied_actions.push("Host-local fields");
        }
    }

    if !cleanup_paths.is_empty() {
        let format = match host_local_values {
            Some(preservation) => match preservation.spec.format {
                host_local_config::ConfigFormat::Json => config_cleanup::CleanupFileFormat::Json,
                host_local_config::ConfigFormat::Toml => config_cleanup::CleanupFileFormat::Toml,
            },
            None => config_cleanup::cleanup_file_format_for_mapping_paths(
                &mapping.remote_path,
                &mapping.local_path,
            )
            .ok_or_else(|| "字段清理路径仅支持 JSON/TOML 单文件映射".to_string())?,
        };
        if let Some(cleaned_content) = config_cleanup::apply_cleanup_paths_to_content(
            &updated_content,
            format,
            &cleanup_paths,
        )? {
            updated_content = cleaned_content;
            applied_actions.push("Field cleanup");
        }
    }

    if needs_permission_fix {
        if let Some(fixed_content) =
            config_cleanup::sanitize_claude_settings_content_for_root_user(&updated_content)?
        {
            updated_content = fixed_content;
            applied_actions.push("Root permission fix");
        }
    }

    if applied_actions.is_empty() {
        return Ok(None);
    }

    sync::write_remote_file(session, &mapping.remote_path, &updated_content).await?;
    Ok(Some(format!(
        "{}: {}",
        applied_actions.join(" + "),
        mapping.remote_path
    )))
}

/// Sync one mapping and then re-apply the target's host-local fields.
///
/// The MCP sync stage must use this instead of a plain whole-file sync: the
/// latter uploads the config file again and would discard the merge done by
/// the file stage (and by an earlier MCP-only sync).
pub(super) async fn sync_file_mapping_preserving_host_local(
    mapping: &SSHFileMapping,
    session: &SshSession,
) -> Result<Option<Vec<String>>, String> {
    let host_local_values = prepare_host_local_values_on_ssh(mapping, session).await?;
    let Some(mut synced_files) = sync::sync_file_mapping(mapping, session).await? else {
        return Ok(None);
    };
    if let Some(marker) =
        post_process_synced_file_on_ssh(mapping, session, false, host_local_values.as_ref()).await?
    {
        synced_files.push(marker);
    }
    Ok(Some(synced_files))
}

async fn reconcile_codex_prompt_files_on_ssh(
    mapping: &SSHFileMapping,
    session: &SshSession,
    current_file_reporter: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Result<Vec<String>, String> {
    if mapping.id != "codex-prompt" || mapping.is_directory || mapping.is_pattern {
        return Ok(vec![]);
    }

    let mut synced_files = Vec::new();
    for file_name in runtime_location::CODEX_PROMPT_FILE_NAMES {
        let local_path = runtime_location::replace_path_file_name(&mapping.local_path, file_name);
        let remote_path = runtime_location::replace_path_file_name(&mapping.remote_path, file_name);
        let expanded_local_path = sync::expand_local_path(&local_path)?;

        if Path::new(&expanded_local_path).exists() {
            if local_path == mapping.local_path && remote_path == mapping.remote_path {
                continue;
            }
            synced_files.extend(
                sync::sync_single_file_with_progress(
                    &expanded_local_path,
                    &remote_path,
                    session,
                    current_file_reporter,
                )
                .await?,
            );
        } else {
            sync::remove_remote_path(session, &remote_path).await?;
            synced_files.push(format!("removed stale Codex prompt: {}", remote_path));
        }
    }

    Ok(synced_files)
}

fn codex_config_uses_ai_toolbox_model_catalog(config_toml: &str) -> bool {
    let Ok(document) = config_toml.parse::<toml_edit::DocumentMut>() else {
        return false;
    };

    document
        .get("model_catalog_json")
        .and_then(|item| item.as_str())
        == Some(AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME)
}

async fn sync_codex_model_catalog_on_ssh(
    mapping: &SSHFileMapping,
    session: &SshSession,
    current_file_reporter: Option<&(dyn Fn(String) + Send + Sync)>,
) -> Result<Vec<String>, String> {
    if mapping.id != "codex-config" || mapping.is_directory || mapping.is_pattern {
        return Ok(vec![]);
    }

    let expanded_config_path = sync::expand_local_path(&mapping.local_path)?;
    if !Path::new(&expanded_config_path).exists() {
        return Ok(vec![]);
    }

    let config_toml = std::fs::read_to_string(&expanded_config_path)
        .map_err(|error| format!("Failed to read Codex config.toml: {}", error))?;
    if !codex_config_uses_ai_toolbox_model_catalog(&config_toml) {
        return Ok(vec![]);
    }

    let local_catalog_path = runtime_location::replace_path_file_name(
        &mapping.local_path,
        AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME,
    );
    let remote_catalog_path = runtime_location::replace_path_file_name(
        &mapping.remote_path,
        AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME,
    );
    let expanded_catalog_path = sync::expand_local_path(&local_catalog_path)?;

    if Path::new(&expanded_catalog_path).exists() {
        sync::sync_single_file_with_progress(
            &expanded_catalog_path,
            &remote_catalog_path,
            session,
            current_file_reporter,
        )
        .await
    } else {
        sync::remove_remote_path(session, &remote_catalog_path).await?;
        Ok(vec![format!(
            "removed stale Codex model catalog: {}",
            remote_catalog_path
        )])
    }
}

/// Execute SSH sync
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_sync(
    state: crate::host::State<'_, SqliteDbState>,
    session_state: crate::host::State<'_, SshSessionState>,
    app: crate::host::AppHandle,
    module: Option<String>,
    skip_modules: Option<Vec<String>>,
) -> Result<SyncResult, String> {
    let config = ssh_get_config(state.clone()).await?;
    let active_connection = config
        .connections
        .iter()
        .find(|connection| connection.id == config.active_connection_id);
    let enabled_mapping_count = config
        .file_mappings
        .iter()
        .filter(|mapping| mapping.enabled)
        .count();
    log::info!(
        "SSH sync requested: module={:?}, skip_modules={:?}, enabled={}, active_connection_id={}, active_connection_name={:?}, file_mappings_total={}, file_mappings_enabled={}",
        module,
        skip_modules,
        config.enabled,
        config.active_connection_id,
        active_connection.map(|connection| connection.name.as_str()),
        config.file_mappings.len(),
        enabled_mapping_count
    );

    if !config.enabled || config.active_connection_id.is_empty() {
        log::warn!(
            "SSH sync request rejected: enabled={}, active_connection_id='{}'",
            config.enabled,
            config.active_connection_id
        );
        return Ok(SyncResult {
            success: false,
            synced_files: vec![],
            skipped_files: vec![],
            errors: vec!["SSH 同步未启用".to_string()],
            warnings: vec![],
        });
    }

    let mut session = session_state.0.lock().await;

    // 并发控制：如果正在同步，直接返回
    if !session.try_acquire_sync_lock() {
        log::warn!(
            "SSH sync request ignored because another sync is already running: module={:?}, skip_modules={:?}",
            module,
            skip_modules
        );
        return Ok(SyncResult {
            success: false,
            synced_files: vec![],
            skipped_files: vec![],
            errors: vec!["另一个同步操作正在进行中".to_string()],
            warnings: vec![],
        });
    }

    // 确保会话绑定到当前 active connection，并在需要时自动重连
    if let Err(e) = ensure_session_matches_active_connection(&mut session, &config).await {
        session.release_sync_lock();
        log::warn!(
            "SSH sync connection check failed: connection_id={}, error={}",
            config.active_connection_id,
            e
        );
        return Ok(SyncResult {
            success: false,
            synced_files: vec![],
            skipped_files: vec![],
            errors: vec![format!("SSH 连接失败: {}", e)],
            warnings: vec![],
        });
    }

    let result = do_full_sync(
        &state,
        &app,
        &session,
        &config,
        module.as_deref(),
        skip_modules.as_deref(),
    )
    .await;

    session.release_sync_lock();

    update_sync_status(state.inner(), &result).await?;
    let _ = app.emit("ssh-sync-completed", result.clone());
    log::info!(
        "SSH sync finished: success={}, synced_files={}, skipped_files={}, errors={}, module={:?}, skip_modules={:?}",
        result.success,
        result.synced_files.len(),
        result.skipped_files.len(),
        result.errors.len(),
        module,
        skip_modules
    );
    if result.success && result.synced_files.is_empty() {
        log::warn!(
            "SSH sync finished without uploading main file file_mappings: skipped_files={}, module={:?}, skip_modules={:?}",
            result.skipped_files.len(),
            module,
            skip_modules
        );
    }

    Ok(result)
}

/// Get SSH sync status
#[ai_toolbox_rpc_macros::command]
pub async fn ssh_get_status(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<SSHStatusResult, String> {
    let config = ssh_get_config(state).await?;

    let active_connection_name = if config.enabled && !config.active_connection_id.is_empty() {
        config
            .connections
            .iter()
            .find(|c| c.id == config.active_connection_id)
            .map(|c| c.name.clone())
    } else {
        None
    };

    Ok(SSHStatusResult {
        ssh_available: config.enabled && active_connection_name.is_some(),
        active_connection_name,
        last_sync_time: config.last_sync_time,
        last_sync_status: config.last_sync_status,
        last_sync_error: config.last_sync_error,
        last_sync_warnings: config.last_sync_warnings,
    })
}

/// Test if a local path exists
#[ai_toolbox_rpc_macros::command]
pub fn ssh_test_local_path(local_path: String) -> Result<bool, String> {
    let expanded = sync::expand_local_path(&local_path)?;
    Ok(std::path::Path::new(&expanded).exists())
}

/// Get default file mappings for SSH
#[ai_toolbox_rpc_macros::command]
pub fn ssh_get_default_mappings() -> Vec<SSHFileMapping> {
    default_file_mappings()
}

// ============================================================================
// Internal Functions
// ============================================================================

/// Auto-insert newly added default file_mappings.
///
/// Uses a version guard (`ssh_defaults_version`) so the migration runs only once
/// per schema bump. If the user deletes a backfilled mapping afterwards, it will
/// NOT be re-added.
async fn backfill_default_file_mappings(
    db: &SqliteDbState,
    mut file_mappings: Vec<SSHFileMapping>,
) -> Vec<SSHFileMapping> {
    // Bump this number whenever new default file_mappings are added.
    const CURRENT_DEFAULTS_VERSION: u64 = 22;
    const DEFAULTS_VERSION_BEFORE_AGENT_DIRECTORIES: u64 = 7;
    const DEFAULT_MAPPING_IDS_ADDED_IN_V8: &[&str] = &["opencode-agents"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V9: &[&str] =
        &["grok-auth", "grok-config", "grok-prompt", "grok-plugins"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V11: &[&str] = &[
        "omp-config",
        "omp-models",
        "omp-mcp",
        "omp-agents",
        "omp-rules",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V12: &[&str] =
        &["hermes-config", "hermes-prompt", "claude-desktop-config"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V13: &[&str] =
        &["dsh-config", "dsh-credentials", "dsh-prompt"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V14: &[&str] = &["dsh-mcp"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V15: &[&str] = &[
        "kimi-config",
        "kimi-prompt",
        "kimi-credentials",
        "kimi-plugins",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V16: &[&str] = &["omp-agents-dir"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V17: &[&str] = &["kimi-mcp"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V19: &[&str] = &[
        "omo-native-config",
        "omo-native-models",
        "omo-native-mcp",
        "omo-native-auth",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V20: &[&str] = &[
        "zcode-provider-config",
        "zcode-prompt",
        "zcode-cli-config",
        "zcode-skills",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V21: &[&str] = &["omo-native-prompt"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V22: &[&str] = &["dsh-profile-patch"];

    // Read stored version
    let stored_version: u64 = db
        .with_conn(|conn| {
            db_get(
                conn,
                DbTable::SyncEntity(SyncEntityKind::SshDefaultsVersion),
                "defaults_version",
            )
        })
        .ok()
        .flatten()
        .and_then(|value| value.get("version").and_then(|value| value.as_u64()))
        .unwrap_or(0);

    if stored_version >= CURRENT_DEFAULTS_VERSION {
        return file_mappings;
    }

    let existing_mapping_count = file_mappings.len();
    let existing_ids: std::collections::HashSet<String> =
        file_mappings.iter().map(|m| m.id.clone()).collect();

    for default_mapping in default_file_mappings() {
        if !existing_ids.contains(&default_mapping.id)
            && (should_backfill_default_mapping(
                stored_version,
                existing_mapping_count,
                &default_mapping.id,
                DEFAULTS_VERSION_BEFORE_AGENT_DIRECTORIES,
                DEFAULT_MAPPING_IDS_ADDED_IN_V8,
            ) || should_backfill_versioned_mapping(
                stored_version,
                9,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V9,
            ) || should_backfill_versioned_mapping(
                stored_version,
                11,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V11,
            ) || should_backfill_versioned_mapping(
                stored_version,
                12,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V12,
            ) || should_backfill_versioned_mapping(
                stored_version,
                13,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V13,
            ) || should_backfill_versioned_mapping(
                stored_version,
                14,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V14,
            ) || should_backfill_versioned_mapping(
                stored_version,
                15,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V15,
            ) || should_backfill_versioned_mapping(
                stored_version,
                16,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V16,
            ) || should_backfill_versioned_mapping(
                stored_version,
                17,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V17,
            ) || should_backfill_versioned_mapping(
                stored_version,
                19,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V19,
            ) || should_backfill_versioned_mapping(
                stored_version,
                20,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V20,
            ) || should_backfill_versioned_mapping(
                stored_version,
                21,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V21,
            ) || should_backfill_versioned_mapping(
                stored_version,
                22,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V22,
            ))
        {
            let mapping_data = adapter::mapping_to_db_value(&default_mapping);
            if let Err(e) = db.with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::SyncEntity(SyncEntityKind::SshFileMapping),
                    &default_mapping.id,
                    &mapping_data,
                )
            }) {
                log::warn!(
                    "Failed to backfill SSH mapping '{}': {}",
                    default_mapping.id,
                    e
                );
                continue;
            }
            log::info!("Backfilled default SSH mapping: {}", default_mapping.id);
            file_mappings.push(default_mapping);
        }
    }

    // v10: migrate the persisted Oh My OpenAgent mapping from the legacy default
    // (~/.config/opencode/oh-my-openagent.jsonc) to the unified ~/.omo/omo.jsonc,
    // so the WSL/SSH settings page shows the path that dynamic sync actually uses.
    if stored_version < 10 {
        const OLD_OMO_MAPPING_PATH: &str = "~/.config/opencode/oh-my-openagent.jsonc";
        const NEW_OMO_MAPPING_PATH: &str = "~/.omo/omo.jsonc";
        for mapping in file_mappings.iter_mut() {
            if mapping.id == "opencode-oh-my"
                && (mapping.local_path == OLD_OMO_MAPPING_PATH
                    || mapping.remote_path == OLD_OMO_MAPPING_PATH)
            {
                let mapping_id = mapping.id.clone();
                mapping.local_path = NEW_OMO_MAPPING_PATH.to_string();
                mapping.remote_path = NEW_OMO_MAPPING_PATH.to_string();
                let data = adapter::mapping_to_db_value(mapping);
                if let Err(e) =
                    db.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::SshFileMapping), &mapping_id, &data))
                {
                    log::warn!("Failed to migrate SSH mapping '{}': {}", mapping_id, e);
                } else {
                    log::info!(
                        "Migrated SSH mapping '{}' to {}",
                        mapping_id,
                        NEW_OMO_MAPPING_PATH
                    );
                }
            }
        }
    }

    // Mark migration as done
    let version_data = serde_json::json!({ "version": CURRENT_DEFAULTS_VERSION });
    let _ = db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::SyncEntity(SyncEntityKind::SshDefaultsVersion),
            "defaults_version",
            &version_data,
        )
    });

    file_mappings
}

fn should_backfill_versioned_mapping(
    stored_version: u64,
    introduced_version: u64,
    mapping_id: &str,
    introduced_mapping_ids: &[&str],
) -> bool {
    stored_version < introduced_version && introduced_mapping_ids.contains(&mapping_id)
}

fn should_backfill_default_mapping(
    stored_version: u64,
    existing_mapping_count: usize,
    mapping_id: &str,
    previous_defaults_version: u64,
    new_mapping_ids: &[&str],
) -> bool {
    if stored_version == 0 && existing_mapping_count == 0 {
        return true;
    }
    if stored_version < previous_defaults_version {
        return true;
    }
    new_mapping_ids.contains(&mapping_id)
}

/// Dynamically resolve config file paths for OpenCode and Oh My OpenAgent.
pub fn resolve_dynamic_paths(file_mappings: Vec<SSHFileMapping>) -> Vec<SSHFileMapping> {
    file_mappings
        .into_iter()
        .map(|mapping| {
            match mapping.id.as_str() {
                _ => {}
            }
            mapping
        })
        .collect()
}

pub async fn resolve_dynamic_paths_with_db(
    db: &SqliteDbState,
    file_mappings: Vec<SSHFileMapping>,
) -> Vec<SSHFileMapping> {
    let mut resolved = Vec::with_capacity(file_mappings.len());
    let legacy_omo_config = runtime_location::uses_legacy_omo_config_async(db).await;
    for mut mapping in resolve_dynamic_paths(file_mappings) {
        match mapping.id.as_str() {
            "opencode-main" => {
                if let Ok(location) =
                    runtime_location::get_opencode_runtime_location_async(db).await
                {
                    mapping.local_path = location.host_path.to_string_lossy().to_string();
                    mapping.remote_path = location
                        .wsl
                        .map(|wsl| wsl.linux_path)
                        .unwrap_or_else(|| "~/.config/opencode/opencode.jsonc".to_string());
                }
            }
            "opencode-oh-my" => {
                if let Ok(path) = runtime_location::get_omo_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = path
                        .to_str()
                        .and_then(runtime_location::parse_wsl_unc_path)
                        .map(|wsl| wsl.linux_path)
                        .unwrap_or_else(|| {
                            if !legacy_omo_config {
                                "~/.omo/omo.jsonc".to_string()
                            } else {
                                path.file_name()
                                    .map(|name| {
                                        format!("~/.config/opencode/{}", name.to_string_lossy())
                                    })
                                    .unwrap_or_else(|| {
                                        "~/.config/opencode/oh-my-openagent.jsonc".to_string()
                                    })
                            }
                        });
                }
            }
            "opencode-oh-my-slim" => {
                if let Ok(path) = runtime_location::get_omos_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = path
                        .to_str()
                        .and_then(runtime_location::parse_wsl_unc_path)
                        .map(|wsl| wsl.linux_path)
                        .unwrap_or_else(|| {
                            "~/.config/opencode/oh-my-opencode-slim.json".to_string()
                        });
                }
            }
            "opencode-prompt" => {
                if let Ok(path) = runtime_location::get_opencode_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = path
                        .to_str()
                        .and_then(runtime_location::parse_wsl_unc_path)
                        .map(|wsl| wsl.linux_path)
                        .unwrap_or_else(|| "~/.config/opencode/AGENTS.md".to_string());
                }
            }
            "claude-settings" => {
                if let Ok(path) = runtime_location::get_claude_settings_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "settings.json")
                            .await;
                }
            }
            "claude-config" => {
                if let Ok(path) = runtime_location::get_claude_plugin_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "config.json").await;
                }
            }
            "claude-prompt" => {
                if let Ok(path) = runtime_location::get_claude_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "CLAUDE.md").await;
                }
            }
            "claude-plugins" => {
                if let Ok(path) = runtime_location::get_claude_plugins_dir_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "plugins").await;
                }
            }
            "codex-auth" => {
                if let Ok(path) = runtime_location::get_codex_auth_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_codex_wsl_target_path_async(db, "auth.json").await;
                }
            }
            "codex-config" => {
                if let Ok(path) = runtime_location::get_codex_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_codex_wsl_target_path_async(db, "config.toml").await;
                }
            }
            "codex-prompt" => {
                if let Ok(path) = runtime_location::get_codex_prompt_path_async(db).await {
                    let file_name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(runtime_location::CODEX_DEFAULT_PROMPT_FILE_NAME);
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_codex_wsl_target_path_async(db, file_name).await;
                }
            }
            "grok-auth" => {
                if let Ok(path) = runtime_location::get_grok_auth_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                }
            }
            "grok-config" => {
                if let Ok(path) = runtime_location::get_grok_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                }
            }
            "grok-prompt" => {
                if let Ok(path) = runtime_location::get_grok_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                }
            }
            "grok-plugins" => {
                if let Ok(location) = runtime_location::get_grok_runtime_location_async(db).await {
                    mapping.local_path = location
                        .host_path
                        .join("plugins")
                        .to_string_lossy()
                        .to_string();
                }
            }
            "codex-plugins" => {
                if let Ok(location) = runtime_location::get_codex_runtime_location_async(db).await {
                    mapping.local_path = location
                        .host_path
                        .join("plugins")
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path = location
                        .wsl
                        .map(|wsl| format!("{}/plugins", wsl.linux_path.trim_end_matches('/')))
                        .unwrap_or_else(|| "~/.codex/plugins".to_string());
                }
            }
            "openclaw-config" => {
                if let Ok(location) =
                    runtime_location::get_openclaw_runtime_location_async(db).await
                {
                    mapping.local_path = location.host_path.to_string_lossy().to_string();
                    mapping.remote_path = location
                        .wsl
                        .map(|wsl| wsl.linux_path)
                        .unwrap_or_else(|| "~/.openclaw/openclaw.json".to_string());
                }
            }
            "geminicli-env" => {
                if let Ok(path) = runtime_location::get_gemini_cli_env_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_gemini_cli_wsl_target_path_async(db, ".env").await;
                }
            }
            "geminicli-settings" => {
                if let Ok(path) = runtime_location::get_gemini_cli_settings_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_gemini_cli_wsl_target_path_async(db, "settings.json")
                            .await;
                }
            }
            "geminicli-prompt" => {
                if let Ok(path) = runtime_location::get_gemini_cli_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_gemini_cli_prompt_wsl_target_path_async(db).await;
                }
            }
            "geminicli-oauth" => {
                if let Ok(path) = runtime_location::get_gemini_cli_oauth_creds_path_async(db).await
                {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = runtime_location::get_gemini_cli_wsl_target_path_async(
                        db,
                        "oauth_creds.json",
                    )
                    .await;
                }
            }
            "kimi-config" => {
                if let Ok(path) = runtime_location::get_kimi_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_kimi_wsl_target_path_async(db, "config.toml").await;
                }
            }
            "kimi-mcp" => {
                if let Ok(path) = runtime_location::get_kimi_mcp_config_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_kimi_wsl_target_path_async(db, "mcp.json").await;
                }
            }
            "kimi-prompt" => {
                if let Ok(path) = runtime_location::get_kimi_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path =
                        runtime_location::get_kimi_wsl_target_path_async(db, "AGENTS.md").await;
                }
            }
            "kimi-credentials" | "kimi-plugins" => {
                if let Ok(location) = runtime_location::get_kimi_runtime_location_async(db).await {
                    let dir_name = if mapping.id == "kimi-credentials" {
                        crate::coding::kimi::constants::KIMI_CREDENTIALS_DIR
                    } else {
                        crate::coding::kimi::constants::KIMI_PLUGINS_DIR
                    };
                    mapping.local_path = location
                        .host_path
                        .join(dir_name)
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path = location
                        .wsl
                        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), dir_name))
                        .unwrap_or_else(|| format!("~/.kimi-code/{dir_name}"));
                }
            }
            "pi-settings" => {
                if let Ok(path) = crate::coding::pi::get_pi_settings_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = pi_remote_target_path(db, PI_SETTINGS_FILE).await;
                }
            }
            "pi-auth" => {
                if let Ok(path) = crate::coding::pi::get_pi_auth_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = pi_remote_target_path(db, PI_AUTH_FILE).await;
                }
            }
            "pi-models" => {
                if let Ok(path) = crate::coding::pi::get_pi_models_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = pi_remote_target_path(db, PI_MODELS_FILE).await;
                }
            }
            "pi-mcp" => {
                if let Ok(path) = crate::coding::pi::get_pi_mcp_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = pi_remote_target_path(db, PI_MCP_FILE).await;
                }
            }
            "pi-prompt" => {
                if let Ok(path) = crate::coding::pi::get_pi_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = pi_remote_target_path(db, PI_PROMPT_FILE).await;
                }
            }
            "pi-system" => {
                if let Ok(location) = runtime_location::get_pi_runtime_location_async(db).await {
                    mapping.local_path = location
                        .host_path
                        .join("SYSTEM.md")
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path =
                        pi_remote_target_path_from_location(&location, "SYSTEM.md");
                }
            }
            "pi-append-system" => {
                if let Ok(location) = runtime_location::get_pi_runtime_location_async(db).await {
                    mapping.local_path = location
                        .host_path
                        .join("APPEND_SYSTEM.md")
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path =
                        pi_remote_target_path_from_location(&location, "APPEND_SYSTEM.md");
                }
            }
            "pi-trust" => {
                if let Ok(location) = runtime_location::get_pi_runtime_location_async(db).await {
                    mapping.local_path = location
                        .host_path
                        .join("trust.json")
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path =
                        pi_remote_target_path_from_location(&location, "trust.json");
                }
            }
            "omp-config" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_config_path_async(db).await {
                    let file_name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| OMP_CONFIG_FILE.to_string());
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = omp_remote_target_path(db, &file_name).await;
                }
            }
            "omp-models" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_models_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = omp_remote_target_path(db, OMP_MODELS_FILE).await;
                }
            }
            "omp-mcp" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_mcp_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = omp_remote_target_path(db, OMP_MCP_FILE).await;
                }
            }
            "omp-agents" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_prompt_path_async(db).await {
                    mapping.local_path = path.to_string_lossy().to_string();
                    mapping.remote_path = omp_remote_target_path(db, OMP_PROMPT_FILE).await;
                }
            }
            "omp-rules" => {
                if let Ok(location) =
                    runtime_location::get_oh_my_pi_runtime_location_async(db).await
                {
                    mapping.local_path = location
                        .host_path
                        .join("RULES.md")
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path =
                        omp_remote_target_path_from_location(&location, "RULES.md");
                }
            }
            "omp-agents-dir" => {
                if let Ok(location) =
                    runtime_location::get_oh_my_pi_runtime_location_async(db).await
                {
                    mapping.local_path = location
                        .host_path
                        .join("agents")
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path = omp_remote_target_path_from_location(&location, "agents");
                }
            }
            "omo-native-config" | "omo-native-models" | "omo-native-mcp" | "omo-native-auth"
            | "omo-native-prompt" => {
                if let Ok(location) =
                    runtime_location::get_omo_native_runtime_location_async(db).await
                {
                    let file_name = match mapping.id.as_str() {
                        "omo-native-models" => {
                            crate::coding::omo_native::constants::OMO_NATIVE_MODELS_FILE
                        }
                        "omo-native-mcp" => {
                            crate::coding::omo_native::constants::OMO_NATIVE_MCP_FILE
                        }
                        "omo-native-auth" => {
                            crate::coding::omo_native::constants::OMO_NATIVE_AUTH_FILE
                        }
                        "omo-native-prompt" => {
                            crate::coding::omo_native::constants::OMO_NATIVE_PROMPT_FILE
                        }
                        _ => crate::coding::omo_native::providers::resolve_omo_native_settings_file_name(
                            &location.host_path,
                        ),
                    };
                    mapping.local_path = location
                        .host_path
                        .join(file_name)
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path =
                        omo_native_remote_target_path_from_location(&location, file_name);
                }
            }
            "hermes-config" | "hermes-prompt" => {
                if let Ok((config_dir, _)) =
                    crate::coding::hermes::get_hermes_config_dir_from_db_async(db).await
                {
                    let file_name = if mapping.id == "hermes-config" {
                        crate::coding::hermes::constants::HERMES_CONFIG_FILE
                    } else {
                        crate::coding::hermes::constants::HERMES_PROMPT_FILE
                    };
                    mapping.local_path = config_dir.join(file_name).to_string_lossy().to_string();
                    mapping.remote_path = format!("~/.hermes/{file_name}");
                }
            }
            "dsh-config" | "dsh-credentials" | "dsh-prompt" | "dsh-mcp" => {
                if let Ok((config_dir, _)) =
                    crate::coding::dsh::get_dsh_config_dir_from_db_async(db).await
                {
                    let file_name = match mapping.id.as_str() {
                        "dsh-credentials" => DSH_CREDENTIALS_FILE,
                        "dsh-prompt" => DSH_PROMPT_FILE,
                        "dsh-mcp" => DSH_MCP_FILE,
                        _ => DSH_SETTINGS_FILE,
                    };
                    mapping.local_path = config_dir.join(file_name).to_string_lossy().to_string();
                    mapping.remote_path = format!("~/.dsh/{file_name}");
                }
            }
            "dsh-profile-patch" => {
                if let Ok((config_dir, _)) =
                    crate::coding::dsh::get_dsh_config_dir_from_db_async(db).await
                {
                    let profile = crate::coding::dsh::resolve_active_profile_async(db)
                        .await
                        .unwrap_or_else(|| profile_patch::DSH_DESKTOP_PROFILE.to_string());
                    let relative = format!("profiles/{profile}/{}", DSH_MCP_FILE);
                    mapping.local_path = config_dir.join(&relative).to_string_lossy().to_string();
                    mapping.remote_path = format!("~/.dsh/{relative}");
                }
            }
            "claude-desktop-config" => {
                if let Ok(paths) =
                    crate::coding::claude_desktop::config_writer::current_platform_paths()
                {
                    mapping.local_path = paths.normal_config_path.to_string_lossy().to_string();
                    mapping.remote_path =
                        "~/.claude/desktop/claude_desktop_config.json".to_string();
                }
            }
            "zcode-provider-config" | "zcode-prompt" | "zcode-cli-config" | "zcode-skills" => {
                let relative = match mapping.id.as_str() {
                    "zcode-provider-config" => {
                        crate::coding::zcode::constants::ZCODE_PROVIDER_CONFIG_RELATIVE_PATH
                    }
                    "zcode-cli-config" => {
                        crate::coding::zcode::constants::ZCODE_CLI_CONFIG_RELATIVE_PATH
                    }
                    "zcode-skills" => crate::coding::zcode::constants::ZCODE_SKILLS_DIR_NAME,
                    _ => crate::coding::zcode::constants::ZCODE_PROMPT_FILE_NAME,
                };
                if let Ok(location) = runtime_location::get_zcode_runtime_location_async(db).await {
                    mapping.local_path = location
                        .host_path
                        .join(relative)
                        .to_string_lossy()
                        .to_string();
                    mapping.remote_path =
                        zcode_remote_target_path_from_location(&location, relative);
                }
            }
            _ => {}
        }
        resolved.push(mapping);
    }
    resolved
}

fn zcode_remote_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    relative_path: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), relative_path))
        .unwrap_or_else(|| format!("~/.zcode/{relative_path}"))
}

fn omo_native_remote_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    file_name: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), file_name))
        .unwrap_or_else(|| format!("~/.omo/agent/{file_name}"))
}

fn omp_remote_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    file_name: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), file_name))
        .unwrap_or_else(|| format!("~/.omp/agent/{file_name}"))
}

async fn omp_remote_target_path(db: &SqliteDbState, file_name: &str) -> String {
    runtime_location::get_oh_my_pi_runtime_location_async(db)
        .await
        .map(|location| omp_remote_target_path_from_location(&location, file_name))
        .unwrap_or_else(|_| format!("~/.omp/agent/{file_name}"))
}

fn pi_remote_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    file_name: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), file_name))
        .unwrap_or_else(|| format!("~/.pi/agent/{file_name}"))
}

async fn pi_remote_target_path(db: &SqliteDbState, file_name: &str) -> String {
    runtime_location::get_pi_runtime_location_async(db)
        .await
        .map(|location| pi_remote_target_path_from_location(&location, file_name))
        .unwrap_or_else(|_| format!("~/.pi/agent/{file_name}"))
}

/// Update sync status in database
pub async fn update_sync_status(state: &SqliteDbState, result: &SyncResult) -> Result<(), String> {
    let (status, error) = if result.success {
        ("success".to_string(), None)
    } else {
        let error_msg = result.errors.join("; ");
        ("error".to_string(), Some(error_msg))
    };

    let now = Local::now().to_rfc3339();

    patch_ssh_config_record(
        state,
        &[
            ("last_sync_time", serde_json::json!(now)),
            ("last_sync_status", serde_json::json!(status)),
            ("last_sync_error", serde_json::json!(error)),
        ],
    )
}

/// Replace the persisted Skills sync warnings. Only the Skills sync chain
/// calls this so that unrelated silent chains cannot clear or mix warnings
/// from a different sub-run.
pub(super) async fn update_sync_warnings(
    state: &SqliteDbState,
    warnings: &[String],
) -> Result<(), String> {
    patch_ssh_config_record(
        state,
        &[("last_sync_warnings", serde_json::json!(warnings))],
    )
}

/// Get default file file_mappings for SSH sync
pub fn default_file_mappings() -> Vec<SSHFileMapping> {
    vec![
        // OpenCode
        SSHFileMapping {
            id: "opencode-main".to_string(),
            name: "OpenCode 主配置".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.config/opencode/opencode.jsonc".to_string(),
            remote_path: "~/.config/opencode/opencode.jsonc".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "opencode-oh-my".to_string(),
            name: "Oh My OpenAgent 配置".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.omo/omo.jsonc".to_string(),
            remote_path: "~/.omo/omo.jsonc".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "opencode-oh-my-slim".to_string(),
            name: "Oh My OpenCode Slim 配置".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.config/opencode/oh-my-opencode-slim.json".to_string(),
            remote_path: "~/.config/opencode/oh-my-opencode-slim.json".to_string(),
            enabled: false,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "opencode-auth".to_string(),
            name: "OpenCode 认证信息".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.local/share/opencode/auth.json".to_string(),
            remote_path: "~/.local/share/opencode/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "opencode-plugins".to_string(),
            name: "OpenCode 插件文件".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.config/opencode/*.mjs".to_string(),
            remote_path: "~/.config/opencode/".to_string(),
            enabled: true,
            is_pattern: true,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "opencode-prompt".to_string(),
            name: "OpenCode 全局提示词".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.config/opencode/AGENTS.md".to_string(),
            remote_path: "~/.config/opencode/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "opencode-agents".to_string(),
            name: "OpenCode Agent 配置（agents）".to_string(),
            module: "opencode".to_string(),
            local_path: "~/.config/opencode/agents".to_string(),
            remote_path: "~/.config/opencode/agents".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Claude Code
        SSHFileMapping {
            id: "claude-settings".to_string(),
            name: "Claude Code 设置".to_string(),
            module: "claude".to_string(),
            local_path: "~/.claude/settings.json".to_string(),
            remote_path: "~/.claude/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "claude-config".to_string(),
            name: "Claude Code 配置".to_string(),
            module: "claude".to_string(),
            local_path: "~/.claude/config.json".to_string(),
            remote_path: "~/.claude/config.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "claude-prompt".to_string(),
            name: "Claude Code 全局提示词".to_string(),
            module: "claude".to_string(),
            local_path: "~/.claude/CLAUDE.md".to_string(),
            remote_path: "~/.claude/CLAUDE.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "claude-plugins".to_string(),
            name: "Claude Code 插件目录".to_string(),
            module: "claude".to_string(),
            local_path: "~/.claude/plugins".to_string(),
            remote_path: "~/.claude/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: super::types::default_directory_excludes_for_mapping(
                super::types::CLAUDE_PLUGINS_MAPPING_ID,
            ),
            cleanup_paths: vec![],
        },
        // Codex
        SSHFileMapping {
            id: "codex-auth".to_string(),
            name: "Codex 认证".to_string(),
            module: "codex".to_string(),
            local_path: "~/.codex/auth.json".to_string(),
            remote_path: "~/.codex/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "codex-config".to_string(),
            name: "Codex 配置".to_string(),
            module: "codex".to_string(),
            local_path: "~/.codex/config.toml".to_string(),
            remote_path: "~/.codex/config.toml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "codex-prompt".to_string(),
            name: "Codex 全局提示词".to_string(),
            module: "codex".to_string(),
            local_path: "~/.codex/AGENTS.md".to_string(),
            remote_path: "~/.codex/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "codex-plugins".to_string(),
            name: "Codex 插件目录".to_string(),
            module: "codex".to_string(),
            local_path: "~/.codex/plugins".to_string(),
            remote_path: "~/.codex/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: super::types::default_directory_excludes_for_mapping(
                super::types::CODEX_PLUGINS_MAPPING_ID,
            ),
            cleanup_paths: vec![],
        },
        // Grok
        SSHFileMapping {
            id: "grok-auth".to_string(),
            name: "Grok 认证".to_string(),
            module: "grok".to_string(),
            local_path: "~/.grok/auth.json".to_string(),
            remote_path: "~/.grok/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "grok-config".to_string(),
            name: "Grok 配置".to_string(),
            module: "grok".to_string(),
            local_path: "~/.grok/config.toml".to_string(),
            remote_path: "~/.grok/config.toml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "grok-prompt".to_string(),
            name: "Grok 全局提示词".to_string(),
            module: "grok".to_string(),
            local_path: "~/.grok/AGENTS.md".to_string(),
            remote_path: "~/.grok/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "grok-plugins".to_string(),
            name: "Grok 插件目录".to_string(),
            module: "grok".to_string(),
            local_path: "~/.grok/plugins".to_string(),
            remote_path: "~/.grok/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: super::types::default_directory_excludes(),
            cleanup_paths: vec![],
        },
        // OpenClaw
        SSHFileMapping {
            id: "openclaw-config".to_string(),
            name: "OpenClaw 配置".to_string(),
            module: "openclaw".to_string(),
            local_path: "~/.openclaw/openclaw.json".to_string(),
            remote_path: "~/.openclaw/openclaw.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Gemini CLI
        SSHFileMapping {
            id: "geminicli-env".to_string(),
            name: "Gemini CLI 环境变量".to_string(),
            module: "geminicli".to_string(),
            local_path: "~/.gemini/.env".to_string(),
            remote_path: "~/.gemini/.env".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "geminicli-settings".to_string(),
            name: "Gemini CLI 设置".to_string(),
            module: "geminicli".to_string(),
            local_path: "~/.gemini/settings.json".to_string(),
            remote_path: "~/.gemini/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "geminicli-prompt".to_string(),
            name: "Gemini CLI 全局提示词".to_string(),
            module: "geminicli".to_string(),
            local_path: "~/.gemini/GEMINI.md".to_string(),
            remote_path: "~/.gemini/GEMINI.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "geminicli-oauth".to_string(),
            name: "Gemini CLI OAuth 凭证".to_string(),
            module: "geminicli".to_string(),
            local_path: "~/.gemini/oauth_creds.json".to_string(),
            remote_path: "~/.gemini/oauth_creds.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Pi
        SSHFileMapping {
            id: "pi-settings".to_string(),
            name: "Pi 设置".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/settings.json".to_string(),
            remote_path: "~/.pi/agent/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-auth".to_string(),
            name: "Pi 认证信息".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/auth.json".to_string(),
            remote_path: "~/.pi/agent/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-models".to_string(),
            name: "Pi 模型供应商".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/models.json".to_string(),
            remote_path: "~/.pi/agent/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-mcp".to_string(),
            name: "Pi MCP 配置".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/mcp.json".to_string(),
            remote_path: "~/.pi/agent/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-prompt".to_string(),
            name: "Pi 全局提示词".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/AGENTS.md".to_string(),
            remote_path: "~/.pi/agent/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-system".to_string(),
            name: "Pi System Prompt".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/SYSTEM.md".to_string(),
            remote_path: "~/.pi/agent/SYSTEM.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-append-system".to_string(),
            name: "Pi 追加 System Prompt".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/APPEND_SYSTEM.md".to_string(),
            remote_path: "~/.pi/agent/APPEND_SYSTEM.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "pi-trust".to_string(),
            name: "Pi 信任记录".to_string(),
            module: "pi".to_string(),
            local_path: "~/.pi/agent/trust.json".to_string(),
            remote_path: "~/.pi/agent/trust.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omp-config".to_string(),
            name: "Oh My Pi 配置".to_string(),
            module: "oh_my_pi".to_string(),
            local_path: "~/.omp/agent/config.yml".to_string(),
            remote_path: "~/.omp/agent/config.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omp-models".to_string(),
            name: "Oh My Pi 模型供应商".to_string(),
            module: "oh_my_pi".to_string(),
            local_path: "~/.omp/agent/models.yml".to_string(),
            remote_path: "~/.omp/agent/models.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omp-mcp".to_string(),
            name: "Oh My Pi MCP 配置".to_string(),
            module: "oh_my_pi".to_string(),
            local_path: "~/.omp/agent/mcp.json".to_string(),
            remote_path: "~/.omp/agent/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omp-agents".to_string(),
            name: "Oh My Pi 全局提示词".to_string(),
            module: "oh_my_pi".to_string(),
            local_path: "~/.omp/agent/AGENTS.md".to_string(),
            remote_path: "~/.omp/agent/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omp-rules".to_string(),
            name: "Oh My Pi 规则".to_string(),
            module: "oh_my_pi".to_string(),
            local_path: "~/.omp/agent/RULES.md".to_string(),
            remote_path: "~/.omp/agent/RULES.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            // Subagents 集中配置渲染出的 `agents/*.md`(`<agentDir>/agents`)。
            // 目录映射整体镜像,apply/clear applied 都会如实反映到远端。
            id: "omp-agents-dir".to_string(),
            name: "Oh My Pi Subagents 目录（agents）".to_string(),
            module: "oh_my_pi".to_string(),
            local_path: "~/.omp/agent/agents".to_string(),
            remote_path: "~/.omp/agent/agents".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // OmO - the `omo` binary's engine state under `~/.omo/agent`.
        // The unified `~/.omo/omo.jsonc` is owned by the opencode module, so
        // only the Native-owned engine files are listed here.
        SSHFileMapping {
            id: "omo-native-config".to_string(),
            name: "OmO 设置".to_string(),
            module: "omo_native".to_string(),
            local_path: "~/.omo/agent/settings.json".to_string(),
            remote_path: "~/.omo/agent/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omo-native-models".to_string(),
            name: "OmO 模型供应商".to_string(),
            module: "omo_native".to_string(),
            local_path: "~/.omo/agent/models.json".to_string(),
            remote_path: "~/.omo/agent/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omo-native-mcp".to_string(),
            name: "OmO MCP 配置".to_string(),
            module: "omo_native".to_string(),
            local_path: "~/.omo/agent/mcp.json".to_string(),
            remote_path: "~/.omo/agent/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omo-native-auth".to_string(),
            name: "OmO 密钥".to_string(),
            module: "omo_native".to_string(),
            local_path: "~/.omo/agent/auth.json".to_string(),
            remote_path: "~/.omo/agent/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "omo-native-prompt".to_string(),
            name: "OmO 全局提示词".to_string(),
            module: "omo_native".to_string(),
            local_path: "~/.omo/agent/AGENTS.md".to_string(),
            remote_path: "~/.omo/agent/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Hermes - runtime config.yaml + authored global prompt.
        SSHFileMapping {
            id: "hermes-config".to_string(),
            name: "Hermes 配置".to_string(),
            module: "hermes".to_string(),
            local_path: "~/.hermes/config.yaml".to_string(),
            remote_path: "~/.hermes/config.yaml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "hermes-prompt".to_string(),
            name: "Hermes 全局提示词".to_string(),
            module: "hermes".to_string(),
            local_path: "~/.hermes/SOUL.md".to_string(),
            remote_path: "~/.hermes/SOUL.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // dsh - runtime settings.yaml + separate credentials file + authored prompt.
        SSHFileMapping {
            id: "dsh-config".to_string(),
            name: "DeepSeek Harness 配置".to_string(),
            module: "dsh".to_string(),
            local_path: "~/.dsh/settings.yaml".to_string(),
            remote_path: "~/.dsh/settings.yaml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "dsh-credentials".to_string(),
            name: "DeepSeek Harness 凭据".to_string(),
            module: "dsh".to_string(),
            local_path: "~/.dsh/.credentials.yaml".to_string(),
            remote_path: "~/.dsh/.credentials.yaml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "dsh-prompt".to_string(),
            name: "DeepSeek Harness 全局提示词".to_string(),
            module: "dsh".to_string(),
            local_path: "~/.dsh/AGENTS.md".to_string(),
            remote_path: "~/.dsh/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "dsh-mcp".to_string(),
            name: "DeepSeek Harness MCP 配置".to_string(),
            module: "dsh".to_string(),
            local_path: "~/.dsh/cordis.patch.yml".to_string(),
            remote_path: "~/.dsh/cordis.patch.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // dsh >= 0.1.7 keeps providers/default model in the active profile's
        // patch; the path is resolved per profile by `resolve_dynamic_paths_with_db`.
        SSHFileMapping {
            id: "dsh-profile-patch".to_string(),
            name: "DeepSeek Harness Profile 配置".to_string(),
            module: "dsh".to_string(),
            local_path: "~/.dsh/profiles/desktop/cordis.patch.yml".to_string(),
            remote_path: "~/.dsh/profiles/desktop/cordis.patch.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // WorkBuddy desktop - `models.json` is the only store of custom channels.
        SSHFileMapping {
            id: "workbuddy-models".to_string(),
            name: "WorkBuddy 自定义模型".to_string(),
            module: "workbuddy".to_string(),
            local_path: "~/.workbuddy/models.json".to_string(),
            remote_path: "~/.workbuddy/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "workbuddy-mcp".to_string(),
            name: "WorkBuddy MCP 配置".to_string(),
            module: "workbuddy".to_string(),
            local_path: "~/.workbuddy/mcp.json".to_string(),
            remote_path: "~/.workbuddy/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // CodeBuddy Code CLI - same `models.json`, plus settings, prompt and
        // its higher-priority `.mcp.json`.
        SSHFileMapping {
            id: "codebuddy-models".to_string(),
            name: "CodeBuddy 自定义模型".to_string(),
            module: "codebuddy".to_string(),
            local_path: "~/.codebuddy/models.json".to_string(),
            remote_path: "~/.codebuddy/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "codebuddy-settings".to_string(),
            name: "CodeBuddy 设置".to_string(),
            module: "codebuddy".to_string(),
            local_path: "~/.codebuddy/settings.json".to_string(),
            remote_path: "~/.codebuddy/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "codebuddy-prompt".to_string(),
            name: "CodeBuddy 全局提示词".to_string(),
            module: "codebuddy".to_string(),
            local_path: "~/.codebuddy/CODEBUDDY.md".to_string(),
            remote_path: "~/.codebuddy/CODEBUDDY.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "codebuddy-mcp".to_string(),
            name: "CodeBuddy MCP 配置".to_string(),
            module: "codebuddy".to_string(),
            local_path: "~/.codebuddy/.mcp.json".to_string(),
            remote_path: "~/.codebuddy/.mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Kimi Code CLI - runtime config.toml + authored prompt + credentials + plugins.
        SSHFileMapping {
            id: "kimi-config".to_string(),
            name: "Kimi Code CLI 配置".to_string(),
            module: "kimi".to_string(),
            local_path: "~/.kimi-code/config.toml".to_string(),
            remote_path: "~/.kimi-code/config.toml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Kimi MCP servers live in <root>/mcp.json (not config.toml).
        SSHFileMapping {
            id: "kimi-mcp".to_string(),
            name: "Kimi Code CLI MCP 配置".to_string(),
            module: "kimi".to_string(),
            local_path: "~/.kimi-code/mcp.json".to_string(),
            remote_path: "~/.kimi-code/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "kimi-prompt".to_string(),
            name: "Kimi Code CLI 全局提示词".to_string(),
            module: "kimi".to_string(),
            local_path: "~/.kimi-code/AGENTS.md".to_string(),
            remote_path: "~/.kimi-code/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "kimi-credentials".to_string(),
            name: "Kimi Code CLI 凭据".to_string(),
            module: "kimi".to_string(),
            local_path: "~/.kimi-code/credentials".to_string(),
            remote_path: "~/.kimi-code/credentials".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "kimi-plugins".to_string(),
            name: "Kimi Code CLI 插件目录".to_string(),
            module: "kimi".to_string(),
            local_path: "~/.kimi-code/plugins".to_string(),
            remote_path: "~/.kimi-code/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Claude Desktop - config-file module. GUI remote sync is best-effort and
        // disabled by default.
        SSHFileMapping {
            id: "claude-desktop-config".to_string(),
            name: "Claude Desktop 配置".to_string(),
            module: "claude_desktop".to_string(),
            local_path: "%APPDATA%/Claude/claude_desktop_config.json".to_string(),
            remote_path: "~/.claude/desktop/claude_desktop_config.json".to_string(),
            enabled: false,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // ZCode.
        //
        // `credentials.json` is deliberately excluded: its AES-GCM key is
        // derived from the platform, home directory, and username, so a copy
        // synced to another machine cannot be decrypted.
        SSHFileMapping {
            id: "zcode-provider-config".to_string(),
            name: "ZCode 供应商配置".to_string(),
            module: "zcode".to_string(),
            local_path: "~/.zcode/v2/provider_config.json".to_string(),
            remote_path: "~/.zcode/v2/provider_config.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "zcode-prompt".to_string(),
            name: "ZCode 全局提示词".to_string(),
            module: "zcode".to_string(),
            local_path: "~/.zcode/AGENTS.md".to_string(),
            remote_path: "~/.zcode/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "zcode-cli-config".to_string(),
            name: "ZCode CLI 配置".to_string(),
            module: "zcode".to_string(),
            local_path: "~/.zcode/cli/config.json".to_string(),
            remote_path: "~/.zcode/cli/config.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        SSHFileMapping {
            id: "zcode-skills".to_string(),
            name: "ZCode Skills 目录".to_string(),
            module: "zcode".to_string(),
            local_path: "~/.zcode/skills".to_string(),
            remote_path: "~/.zcode/skills".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
    ]
}

/// Ensure OpenClaw config file exists on the remote SSH host.
///
/// Checks if `~/.openclaw/openclaw.json` exists on the remote.
/// If the file is missing, creates it with an empty JSON object `{}`.
async fn ensure_openclaw_config_on_remote(
    state: &SqliteDbState,
    session: &SshSession,
) -> Result<(), String> {
    let remote_path = runtime_location::get_openclaw_wsl_target_path_async(&state.db()).await;
    let shell_remote_path = shell_path_literal(&remote_path);
    let check_cmd = format!(
        "test -f {} && echo EXISTS || echo MISSING",
        shell_remote_path
    );
    let output = session.exec_command(&check_cmd).await?;

    if output.trim() == "EXISTS" {
        return Ok(());
    }

    // Create directory and write default config
    let parent_path = remote_path
        .rsplit_once('/')
        .map(|(parent, _)| {
            if parent.is_empty() {
                "/".to_string()
            } else {
                parent.to_string()
            }
        })
        .unwrap_or_else(|| ".".to_string());
    let shell_parent_path = shell_path_literal(&parent_path);
    let create_cmd = format!(
        "mkdir -p {} && printf '{{}}' > {}",
        shell_parent_path, shell_remote_path
    );
    session.exec_command(&create_cmd).await?;
    log::info!("Created default OpenClaw config on remote: {}", remote_path);

    Ok(())
}

fn shell_path_literal(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("~/'{}'", rest.replace('\'', "'\\''"));
    }

    if path == "~" {
        return "~".to_string();
    }

    format!("'{}'", path.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn concurrent_sync_status_and_warnings_preserve_both_snapshots() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for write_warnings in [true, false] {
                let state = &state;
                let barrier = &barrier;
                scope.spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .build()
                        .unwrap();
                    for index in 0..32 {
                        barrier.wait();
                        if write_warnings {
                            runtime
                                .block_on(super::update_sync_warnings(
                                    state,
                                    &[format!("warning-{index}")],
                                ))
                                .unwrap();
                        } else {
                            runtime
                                .block_on(super::update_sync_status(
                                    state,
                                    &super::SyncResult {
                                        success: false,
                                        synced_files: vec![],
                                        skipped_files: vec![],
                                        errors: vec![format!("error-{index}")],
                                        warnings: vec![],
                                    },
                                ))
                                .unwrap();
                        }
                        barrier.wait();
                    }
                });
            }
        });
        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(
            record["last_sync_warnings"],
            serde_json::json!(["warning-31"])
        );
        assert_eq!(record["last_sync_error"], "error-31");
    }

    #[tokio::test]
    async fn saving_sync_preferences_preserves_latest_skills_warnings() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_ssh_config_record(&state, &super::SSHSyncConfig::default()).unwrap();
        let mut stale_config = super::adapter::config_from_db_value(
            super::load_ssh_config_record(&state).unwrap().unwrap(),
            vec![],
            vec![],
        );
        let warnings = vec!["Keep external skill directory".to_string()];
        super::update_sync_warnings(&state, &warnings)
            .await
            .unwrap();
        let file_result = super::SyncResult {
            success: false,
            synced_files: vec![],
            skipped_files: vec![],
            errors: vec!["File sync failed".to_string()],
            warnings: vec![],
        };
        super::update_sync_status(&state, &file_result)
            .await
            .unwrap();
        let synced_record = super::load_ssh_config_record(&state).unwrap().unwrap();
        stale_config.active_connection_id = "connection-2".to_string();
        stale_config.claude_root_permission_fix = true;
        super::save_ssh_config_record(&state, &stale_config).unwrap();

        let reloaded = super::adapter::config_from_db_value(
            super::load_ssh_config_record(&state).unwrap().unwrap(),
            vec![],
            vec![],
        );
        assert_eq!(reloaded.active_connection_id, "connection-2");
        assert!(reloaded.claude_root_permission_fix);
        assert_eq!(reloaded.last_sync_warnings, warnings);
        assert_eq!(
            reloaded.last_sync_time.as_deref(),
            synced_record["last_sync_time"].as_str(),
        );
        assert_eq!(reloaded.last_sync_status, "error");
        assert_eq!(
            reloaded.last_sync_error.as_deref(),
            Some("File sync failed")
        );

        super::update_sync_warnings(&state, &[]).await.unwrap();
        let cleared = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(cleared["last_sync_warnings"], serde_json::json!([]));
        assert_eq!(cleared["last_sync_status"], "error");
        assert_eq!(cleared["active_connection_id"], "connection-2");
        assert_eq!(cleared["claude_root_permission_fix"], true);
    }

    #[test]
    fn patching_claude_root_permission_fix_preserves_other_config_fields() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_ssh_config_record(
            &state,
            &[
                ("enabled", serde_json::json!(true)),
                ("active_connection_id", serde_json::json!("connection-1")),
            ],
        )
        .unwrap();

        super::patch_ssh_config_record(
            &state,
            &[("claude_root_permission_fix", serde_json::json!(true))],
        )
        .unwrap();

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["enabled"], true);
        assert_eq!(record["active_connection_id"], "connection-1");
        assert_eq!(record["claude_root_permission_fix"], true);
    }

    #[test]
    fn patching_skills_sync_filter_roundtrips_and_preserves_diagnostics() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_ssh_config_record(
            &state,
            &[
                ("enabled", serde_json::json!(true)),
                ("active_connection_id", serde_json::json!("connection-1")),
                ("last_sync_status", serde_json::json!("success")),
                ("last_sync_warnings", serde_json::json!(["kept warning"])),
            ],
        )
        .unwrap();

        super::update_ssh_skills_sync_filter_record(
            &state,
            true,
            " include ",
            &[
                " builtin:ai-toolbox ".to_string(),
                "".to_string(),
                "skill-a".to_string(),
                "skill-a".to_string(),
            ],
        )
        .unwrap();

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["enabled"], true);
        assert_eq!(record["active_connection_id"], "connection-1");
        assert_eq!(record["last_sync_status"], "success");
        assert_eq!(record["last_sync_warnings"], serde_json::json!(["kept warning"]));
        assert_eq!(record["skills_sync_filter_enabled"], true);
        assert_eq!(record["skills_sync_mode"], "include");
        assert_eq!(
            record["skills_sync_ids"],
            serde_json::json!(["builtin:ai-toolbox", "skill-a"])
        );

        let reloaded = super::adapter::config_from_db_value(record, vec![], vec![]);
        assert!(reloaded.skills_sync_filter_enabled);
        assert_eq!(reloaded.skills_sync_mode, "include");
        assert_eq!(
            reloaded.skills_sync_ids,
            vec!["builtin:ai-toolbox".to_string(), "skill-a".to_string()]
        );
        assert_eq!(reloaded.last_sync_warnings, vec!["kept warning".to_string()]);
        assert_eq!(reloaded.last_sync_status, "success");
    }

    #[test]
    fn invalid_skills_sync_filter_mode_is_rejected_without_mutating_record() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_ssh_config_record(
            &state,
            &[
                ("skills_sync_filter_enabled", serde_json::json!(true)),
                ("skills_sync_mode", serde_json::json!("include")),
                ("skills_sync_ids", serde_json::json!(["skill-a"])),
            ],
        )
        .unwrap();

        let error = super::update_ssh_skills_sync_filter_record(
            &state,
            false,
            "bogus",
            &["skill-b".to_string()],
        )
        .expect_err("invalid mode must be rejected");
        assert!(error.contains("bogus"));

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["skills_sync_filter_enabled"], true);
        assert_eq!(record["skills_sync_mode"], "include");
        assert_eq!(record["skills_sync_ids"], serde_json::json!(["skill-a"]));
    }

    #[test]
    fn saving_ssh_config_does_not_overwrite_skills_sync_filter() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_ssh_config_record(&state, &super::SSHSyncConfig::default()).unwrap();
        super::update_ssh_skills_sync_filter_record(
            &state,
            true,
            "exclude",
            &["builtin:ai-toolbox".to_string()],
        )
        .unwrap();

        let stale_config = super::SSHSyncConfig {
            enabled: true,
            active_connection_id: "connection-2".to_string(),
            skills_sync_filter_enabled: false,
            skills_sync_mode: "all".to_string(),
            skills_sync_ids: vec![],
            ..super::SSHSyncConfig::default()
        };
        super::save_ssh_config_record(&state, &stale_config).unwrap();

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["enabled"], true);
        assert_eq!(record["active_connection_id"], "connection-2");
        assert_eq!(record["skills_sync_filter_enabled"], true);
        assert_eq!(record["skills_sync_mode"], "exclude");
        assert_eq!(
            record["skills_sync_ids"],
            serde_json::json!(["builtin:ai-toolbox"])
        );
    }

    #[test]
    fn patching_mcp_sync_filter_roundtrips_and_preserves_diagnostics_and_skills_filter() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_ssh_config_record(
            &state,
            &[
                ("enabled", serde_json::json!(true)),
                ("active_connection_id", serde_json::json!("connection-1")),
                ("last_sync_status", serde_json::json!("success")),
                ("last_sync_warnings", serde_json::json!(["kept warning"])),
                ("skills_sync_filter_enabled", serde_json::json!(true)),
                ("skills_sync_mode", serde_json::json!("exclude")),
                ("skills_sync_ids", serde_json::json!(["skill-a"])),
            ],
        )
        .unwrap();

        super::update_ssh_mcp_sync_filter_record(
            &state,
            " include ",
            &[
                " server-a ".to_string(),
                "".to_string(),
                "server-b".to_string(),
                "server-b".to_string(),
            ],
        )
        .unwrap();

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["enabled"], true);
        assert_eq!(record["active_connection_id"], "connection-1");
        assert_eq!(record["last_sync_status"], "success");
        assert_eq!(
            record["last_sync_warnings"],
            serde_json::json!(["kept warning"])
        );
        assert_eq!(record["skills_sync_filter_enabled"], true);
        assert_eq!(record["skills_sync_mode"], "exclude");
        assert_eq!(record["skills_sync_ids"], serde_json::json!(["skill-a"]));
        assert_eq!(record["mcp_sync_mode"], "include");
        assert_eq!(
            record["mcp_sync_ids"],
            serde_json::json!(["server-a", "server-b"])
        );

        let reloaded = super::adapter::config_from_db_value(record, vec![], vec![]);
        assert_eq!(reloaded.mcp_sync_mode, "include");
        assert_eq!(
            reloaded.mcp_sync_ids,
            vec!["server-a".to_string(), "server-b".to_string()]
        );
        assert_eq!(reloaded.last_sync_warnings, vec!["kept warning".to_string()]);
        assert_eq!(reloaded.last_sync_status, "success");
        assert_eq!(reloaded.skills_sync_mode, "exclude");
    }

    #[test]
    fn invalid_mcp_sync_filter_mode_is_rejected_without_mutating_record() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_ssh_config_record(
            &state,
            &[
                ("mcp_sync_mode", serde_json::json!("include")),
                ("mcp_sync_ids", serde_json::json!(["server-a"])),
            ],
        )
        .unwrap();

        let error = super::update_ssh_mcp_sync_filter_record(
            &state,
            "bogus",
            &["server-b".to_string()],
        )
        .expect_err("invalid mode must be rejected");
        assert!(error.contains("bogus"));

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["mcp_sync_mode"], "include");
        assert_eq!(record["mcp_sync_ids"], serde_json::json!(["server-a"]));
    }

    #[test]
    fn saving_ssh_config_does_not_overwrite_mcp_sync_filter() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_ssh_config_record(&state, &super::SSHSyncConfig::default()).unwrap();
        super::update_ssh_mcp_sync_filter_record(
            &state,
            "exclude",
            &["server-a".to_string()],
        )
        .unwrap();

        let stale_config = super::SSHSyncConfig {
            enabled: true,
            active_connection_id: "connection-2".to_string(),
            mcp_sync_mode: "all".to_string(),
            mcp_sync_ids: vec![],
            ..super::SSHSyncConfig::default()
        };
        super::save_ssh_config_record(&state, &stale_config).unwrap();

        let record = super::load_ssh_config_record(&state).unwrap().unwrap();
        assert_eq!(record["enabled"], true);
        assert_eq!(record["active_connection_id"], "connection-2");
        assert_eq!(record["mcp_sync_mode"], "exclude");
        assert_eq!(record["mcp_sync_ids"], serde_json::json!(["server-a"]));
    }

    fn build_mapping(
        module: &str,
        remote_path: &str,
        is_directory: bool,
        is_pattern: bool,
    ) -> crate::coding::ssh::types::SSHFileMapping {
        crate::coding::ssh::types::SSHFileMapping {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            module: module.to_string(),
            local_path: remote_path.to_string(),
            remote_path: remote_path.to_string(),
            enabled: true,
            is_pattern,
            is_directory,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        }
    }

    #[test]
    fn claude_settings_mapping_matches_settings_and_local_settings_json() {
        assert!(super::is_claude_settings_json_mapping(&build_mapping(
            "claude",
            "~/.claude/settings.json",
            false,
            false,
        )));
        assert!(super::is_claude_settings_json_mapping(&build_mapping(
            "claude",
            "~/.claude/settings.local.json",
            false,
            false,
        )));
        assert!(super::is_claude_settings_json_mapping(&build_mapping(
            "claude",
            "/srv/project/.claude/settings.json",
            false,
            false,
        )));
    }

    #[test]
    fn claude_settings_mapping_rejects_other_files_and_modes() {
        assert!(!super::is_claude_settings_json_mapping(&build_mapping(
            "claude",
            "~/.claude/config.json",
            false,
            false,
        )));
        assert!(!super::is_claude_settings_json_mapping(&build_mapping(
            "codex",
            "~/.claude/settings.json",
            false,
            false,
        )));
        assert!(!super::is_claude_settings_json_mapping(&build_mapping(
            "claude",
            "~/.claude/settings.json",
            true,
            false,
        )));
        assert!(!super::is_claude_settings_json_mapping(&build_mapping(
            "claude",
            "~/.claude/*.json",
            false,
            true,
        )));
    }

    use super::{
        codex_config_uses_ai_toolbox_model_catalog, default_file_mappings,
        should_backfill_default_mapping, should_backfill_versioned_mapping,
    };

    #[test]
    fn defaults_backfill_v19_only_adds_omo_native_mappings_for_existing_v18_users() {
        let omo_native_ids = [
            "omo-native-config",
            "omo-native-models",
            "omo-native-mcp",
            "omo-native-auth",
        ];
        for mapping_id in omo_native_ids {
            assert!(should_backfill_versioned_mapping(
                18,
                19,
                mapping_id,
                &omo_native_ids,
            ));
        }
        assert!(!should_backfill_versioned_mapping(
            18,
            19,
            "opencode-oh-my",
            &omo_native_ids,
        ));
        assert!(!should_backfill_versioned_mapping(
            19,
            19,
            "omo-native-config",
            &omo_native_ids,
        ));
    }

    #[test]
    fn omo_native_default_mappings_do_not_claim_the_shared_omo_jsonc() {
        let mappings = default_file_mappings();
        assert!(
            mappings
                .iter()
                .filter(|mapping| mapping.module == "omo_native")
                .all(|mapping| !mapping.local_path.contains("omo.jsonc")),
            "the shared ~/.omo/omo.jsonc belongs to the opencode module"
        );
        let settings = mappings
            .iter()
            .find(|mapping| mapping.id == "omo-native-config")
            .expect("OmO settings mapping exists");
        assert_eq!(settings.module, "omo_native");
        assert_eq!(settings.local_path, "~/.omo/agent/settings.json");
        assert_eq!(settings.remote_path, "~/.omo/agent/settings.json");
    }

    #[test]
    fn claude_plugins_default_mapping_keeps_plugin_cache_available() {
        let mapping = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "claude-plugins")
            .expect("claude-plugins default mapping exists");

        assert!(mapping.directory_excludes.contains(&".venv".to_string()));
        assert!(mapping
            .directory_excludes
            .contains(&"node_modules".to_string()));
        assert!(!mapping.directory_excludes.contains(&"cache".to_string()));
    }

    #[test]
    fn codex_plugins_default_mapping_excludes_windows_only_appserver() {
        let mapping = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "codex-plugins")
            .expect("codex-plugins default mapping exists");

        assert!(mapping.directory_excludes.contains(&"cache".to_string()));
        assert!(mapping
            .directory_excludes
            .contains(&".plugin-appserver".to_string()));
    }

    #[test]
    fn claude_desktop_default_mapping_uses_roaming_app_data() {
        let mapping = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "claude-desktop-config")
            .expect("Claude Desktop default mapping exists");

        assert_eq!(
            mapping.local_path,
            "%APPDATA%/Claude/claude_desktop_config.json"
        );
        assert!(!mapping.enabled);
    }

    #[test]
    fn pi_mcp_default_mapping_is_regular_file() {
        let mapping = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "pi-mcp")
            .expect("pi-mcp default mapping exists");

        assert_eq!(mapping.module, "pi");
        assert_eq!(mapping.local_path, "~/.pi/agent/mcp.json");
        assert_eq!(mapping.remote_path, "~/.pi/agent/mcp.json");
        assert!(!mapping.is_directory);
    }

    #[test]
    fn omp_agents_dir_default_mapping_is_a_directory() {
        let mapping = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "omp-agents-dir")
            .expect("omp-agents-dir default mapping exists");

        assert_eq!(mapping.module, "oh_my_pi");
        assert!(mapping.is_directory);
        assert_eq!(mapping.local_path, "~/.omp/agent/agents");
        assert_eq!(mapping.remote_path, "~/.omp/agent/agents");
    }

    #[test]
    fn defaults_backfill_v16_only_adds_omp_agents_dir_for_existing_v15_users() {
        let ids = ["omp-agents-dir"];
        assert!(should_backfill_versioned_mapping(
            15,
            16,
            "omp-agents-dir",
            &ids
        ));
        assert!(!should_backfill_versioned_mapping(
            15,
            16,
            "kimi-config",
            &ids
        ));
        assert!(!should_backfill_versioned_mapping(
            16,
            16,
            "omp-agents-dir",
            &ids
        ));
    }

    #[test]
    fn defaults_backfill_v7_only_adds_pi_mcp_for_existing_v6_users() {
        assert!(should_backfill_default_mapping(
            6,
            4,
            "pi-mcp",
            6,
            &["pi-mcp"],
        ));
        assert!(!should_backfill_default_mapping(
            6,
            4,
            "codex-config",
            6,
            &["pi-mcp"],
        ));
    }

    #[test]
    fn defaults_backfill_v8_only_adds_opencode_agents_directory_for_existing_v7_users() {
        assert!(should_backfill_default_mapping(
            7,
            4,
            "opencode-agents",
            7,
            &["opencode-agents"],
        ));
        assert!(!should_backfill_default_mapping(
            7,
            4,
            "opencode-prompt",
            7,
            &["opencode-agents"],
        ));
    }

    #[test]
    fn defaults_backfill_v9_only_adds_grok_mappings_for_existing_v8_users() {
        for mapping_id in ["grok-auth", "grok-config", "grok-prompt", "grok-plugins"] {
            assert!(should_backfill_versioned_mapping(
                8,
                9,
                mapping_id,
                &["grok-auth", "grok-config", "grok-prompt", "grok-plugins"],
            ));
        }
        assert!(!should_backfill_versioned_mapping(
            8,
            9,
            "codex-config",
            &["grok-auth", "grok-config", "grok-prompt", "grok-plugins"],
        ));
        assert!(!should_backfill_versioned_mapping(
            9,
            9,
            "grok-config",
            &["grok-auth", "grok-config", "grok-prompt", "grok-plugins"],
        ));
    }

    #[test]
    fn defaults_backfill_v15_only_adds_kimi_mappings_for_existing_v14_users() {
        let kimi_ids = [
            "kimi-config",
            "kimi-prompt",
            "kimi-credentials",
            "kimi-plugins",
        ];
        for mapping_id in kimi_ids {
            assert!(should_backfill_versioned_mapping(
                14, 15, mapping_id, &kimi_ids,
            ));
        }
        assert!(!should_backfill_versioned_mapping(
            14,
            15,
            "grok-config",
            &kimi_ids,
        ));
        assert!(!should_backfill_versioned_mapping(
            15,
            15,
            "kimi-config",
            &kimi_ids,
        ));
    }

    #[test]
    fn opencode_agents_default_mapping_is_the_only_agent_directory() {
        let mappings = default_file_mappings();
        // OpenCode's canonical Markdown Agent directory is the plural `agents/`;
        // the singular `agent/` is only a legacy alias and is no longer shipped.
        assert!(mappings.iter().all(|m| m.id != "opencode-agent"));
        let mapping = mappings
            .iter()
            .find(|mapping| mapping.id == "opencode-agents")
            .expect("OpenCode agents mapping exists");
        assert!(mapping.is_directory);
        assert_eq!(mapping.local_path, "~/.config/opencode/agents");
        assert_eq!(mapping.remote_path, "~/.config/opencode/agents");
    }

    #[test]
    fn defaults_backfill_keeps_new_install_full_defaults() {
        assert!(should_backfill_default_mapping(
            0,
            0,
            "codex-config",
            6,
            &["pi-mcp"],
        ));
    }

    #[test]
    fn detects_ai_toolbox_codex_model_catalog_pointer() {
        assert!(codex_config_uses_ai_toolbox_model_catalog(
            r#"model_catalog_json = "ai-toolbox-codex-model-catalog.json""#
        ));
    }

    #[test]
    fn ignores_external_codex_model_catalog_pointer() {
        assert!(!codex_config_uses_ai_toolbox_model_catalog(
            r#"model_catalog_json = "external-catalog.json""#
        ));
        assert!(!codex_config_uses_ai_toolbox_model_catalog(
            r#"model_catalog_json = "subdir/ai-toolbox-codex-model-catalog.json""#
        ));
        assert!(!codex_config_uses_ai_toolbox_model_catalog(
            "model_catalog_json = ["
        ));
    }
}
