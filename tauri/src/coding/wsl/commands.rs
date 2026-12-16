use super::types::{
    FileMapping, SyncProgress, SyncResult, WSLDetectResult, WSLErrorResult, WSLStatusResult,
    WSLSyncConfig, CODEX_PLUGIN_APPSERVER_DIR,
};
use super::{adapter, sync};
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
use crate::coding::proxy_gateway::{
    cli_proxy, paths::ProxyGatewayPaths, settings as proxy_gateway_settings,
    types::ProxyGatewaySettings,
};
use crate::coding::runtime_location;
use crate::coding::zcode;
use crate::db::helpers::{db_delete, db_delete_all, db_get, db_list, db_patch_fields, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, SyncEntityKind};
use crate::db::SqliteDbState;
use chrono::Local;
use std::path::Path;
use crate::host::Emitter;

// ============================================================================
// WSL Detection Commands
// ============================================================================

/// Detect WSL availability and get distro list
#[ai_toolbox_rpc_macros::command]
pub fn wsl_detect() -> WSLDetectResult {
    sync::detect_wsl()
}

/// Check if a specific WSL distro is available
#[ai_toolbox_rpc_macros::command]
pub fn wsl_check_distro(distro: String) -> WSLErrorResult {
    match sync::get_effective_distro(&distro) {
        Ok(_) => WSLErrorResult {
            available: true,
            error: None,
        },
        Err(e) => WSLErrorResult {
            available: false,
            error: Some(e),
        },
    }
}

/// Get running state of a specific WSL distro
#[ai_toolbox_rpc_macros::command]
pub fn wsl_get_distro_state(distro: String) -> String {
    match sync::get_effective_distro(&distro) {
        Ok(effective_distro) => sync::get_wsl_distro_state(&effective_distro),
        Err(_) => "Unknown".to_string(),
    }
}

// ============================================================================
// WSL Config Commands
// ============================================================================

fn wsl_mapping_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_text("module", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

fn load_wsl_config(state: &SqliteDbState) -> Result<WSLSyncConfig, String> {
    state.with_conn(|conn| {
        Ok(db_get(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config")?
            .map(|record| adapter::config_from_db_value(record, vec![]))
            .unwrap_or_default())
    })
}

fn patch_wsl_config_record(
    state: &SqliteDbState,
    fields: &[(&str, serde_json::Value)],
) -> Result<(), String> {
    // Keep the complete read/modify/write under one connection lock. Settings,
    // file sync status, and Skills warnings can be updated independently.
    state.with_conn(|conn| {
        if db_get(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config")?.is_none() {
            db_put(
                conn,
                DbTable::SyncEntity(SyncEntityKind::WslConfig),
                "config",
                &adapter::config_to_db_value(&WSLSyncConfig::default()),
            )?;
        }
        db_patch_fields(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config", fields)?;
        Ok(())
    })
}

fn save_wsl_config_record(state: &SqliteDbState, config: &WSLSyncConfig) -> Result<(), String> {
    patch_wsl_config_record(
        state,
        &[
            ("enabled", serde_json::json!(config.enabled)),
            ("distro", serde_json::json!(config.distro)),
        ],
    )
}

fn load_wsl_file_mappings(state: &SqliteDbState) -> Result<Vec<FileMapping>, String> {
    let order = wsl_mapping_order()?;
    state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), Some(&order))?
            .into_iter()
            .map(adapter::mapping_from_db_value)
            .collect())
    })
}

/// Get WSL sync configuration
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_get_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<WSLSyncConfig, String> {
    let db = state.db();

    let config = load_wsl_config(db).unwrap_or_default();
    let file_mappings = load_wsl_file_mappings(db).unwrap_or_default();

    // Auto-insert missing default mappings for upgrading users
    let file_mappings = backfill_default_mappings(db, file_mappings).await;
    let module_statuses = runtime_location::get_wsl_direct_status_map_async(db).await?;

    Ok(WSLSyncConfig {
        file_mappings,
        module_statuses,
        ..config
    })
}

/// Save WSL sync configuration
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_save_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config: WSLSyncConfig,
) -> Result<(), String> {
    // Check if WSL sync is being enabled (was disabled, now enabled)
    let was_enabled = {
        let db = state.db();
        load_wsl_config(db)?.enabled
    };

    let is_being_enabled = !was_enabled && config.enabled;

    for mapping in config.file_mappings.iter() {
        validate_file_mapping_cleanup_paths(mapping)?;
    }

    {
        save_wsl_config_record(&state, &config)?;

        // Update file mappings - follow open_code/free_models pattern: use backtick format table:`id`
        for mapping in config.file_mappings.iter() {
            let mapping_data = adapter::mapping_to_db_value(mapping);
            state.with_conn(|conn| {
                db_put(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), &mapping.id, &mapping_data)
            })?;
        }
    }

    // Emit event to refresh UI
    let _ = app.emit("wsl-config-changed", ());

    // If WSL sync was just enabled, trigger a full sync
    if is_being_enabled {
        log::info!("WSL sync enabled, triggering full sync...");

        // Persists its own status under the sync lock; do not write it again.
        let result = do_full_sync(&state, &app, &config, None, None).await;

        if !result.errors.is_empty() {
            log::warn!("WSL full sync errors: {:?}", result.errors);
        }

        // Emit sync completed event
        let _ = app.emit("wsl-sync-completed", result);
    }

    Ok(())
}

/// Patch the Skills sync filter fields without rewriting the rest of the WSL
/// config or touching `last_sync_warnings` / `last_sync_status`.
fn update_wsl_skills_sync_filter_record(
    state: &SqliteDbState,
    enabled: bool,
    mode: &str,
    skill_ids: &[String],
) -> Result<(), String> {
    let normalized_mode =
        crate::coding::skills::sync_filter::validate_skills_sync_mode(mode)?;
    let normalized_skill_ids =
        crate::coding::skills::sync_filter::normalize_skills_sync_ids(skill_ids);
    patch_wsl_config_record(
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

/// Patch the Skills sync filter preferences without saving the whole WSL sync
/// config and without triggering a sync. Toggling or editing selection
/// mid-way must not immediately sync (and potentially delete) WSL Skills.
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_set_skills_sync_filter(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    enabled: bool,
    mode: String,
    skill_ids: Vec<String>,
) -> Result<(), String> {
    update_wsl_skills_sync_filter_record(&state, enabled, &mode, &skill_ids)?;
    let _ = app.emit("wsl-config-changed", ());
    Ok(())
}

/// Patch the MCP sync filter fields without rewriting the rest of the WSL
/// config (`skills_sync_*`, file mappings, or `last_sync_warnings` /
/// `last_sync_status`). The shared scope switch is `skills_sync_filter_enabled`.
fn update_wsl_mcp_sync_filter_record(
    state: &SqliteDbState,
    mode: &str,
    server_ids: &[String],
) -> Result<(), String> {
    let normalized_mode = crate::coding::skills::sync_filter::validate_skills_sync_mode(mode)?;
    let normalized_server_ids =
        crate::coding::skills::sync_filter::normalize_skills_sync_ids(server_ids);
    patch_wsl_config_record(
        state,
        &[
            ("mcp_sync_mode", serde_json::json!(normalized_mode)),
            ("mcp_sync_ids", serde_json::json!(normalized_server_ids)),
        ],
    )
}

/// Patch the MCP sync filter preferences without saving the whole WSL sync
/// config and without triggering a sync. Editing the selection mid-way must
/// not immediately push (or prune) WSL MCP configs.
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_set_mcp_sync_filter(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mode: String,
    server_ids: Vec<String>,
) -> Result<(), String> {
    update_wsl_mcp_sync_filter_record(&state, &mode, &server_ids)?;
    let _ = app.emit("wsl-config-changed", ());
    Ok(())
}

// ============================================================================
// File Mapping Commands
// ============================================================================

fn validate_file_mapping_cleanup_paths(mapping: &FileMapping) -> Result<(), String> {
    config_cleanup::cleanup_paths_for_mapping(
        mapping.is_directory,
        mapping.is_pattern,
        &mapping.wsl_path,
        &mapping.windows_path,
        &mapping.cleanup_paths,
    )
    .map(|_| ())
}

/// Add a new file mapping
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_add_file_mapping(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mapping: FileMapping,
) -> Result<(), String> {
    validate_file_mapping_cleanup_paths(&mapping)?;
    let mapping_data = adapter::mapping_to_db_value(&mapping);
    state.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), &mapping.id, &mapping_data))?;

    let _ = app.emit("wsl-config-changed", ());

    Ok(())
}

/// Update an existing file mapping
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_update_file_mapping(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mapping: FileMapping,
) -> Result<(), String> {
    validate_file_mapping_cleanup_paths(&mapping)?;
    let mapping_data = adapter::mapping_to_db_value(&mapping);
    state.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), &mapping.id, &mapping_data))?;

    let _ = app.emit("wsl-config-changed", ());

    Ok(())
}

/// Delete a file mapping
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_delete_file_mapping(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    state.with_conn(|conn| db_delete(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), &id).map(|_| ()))?;

    let _ = app.emit("wsl-config-changed", ());

    Ok(())
}

/// Delete all file mappings (reset)
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_reset_file_mappings(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
) -> Result<(), String> {
    state.with_conn(|conn| db_delete_all(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping)).map(|_| ()))?;

    let _ = app.emit("wsl-config-changed", ());

    Ok(())
}

// ============================================================================
// Sync Commands
// ============================================================================

/// Internal full sync implementation (reusable).
///
/// Takes the process-wide sync lock: several entry points (manual sync, every
/// `wsl-sync-request-*` listener, startup and post-restore sync) can fire at
/// once, and each one rewrites the same set of WSL config files. Runs are
/// serialized so a later write never lands on top of an earlier read.
pub(super) async fn do_full_sync(
    state: &SqliteDbState,
    app: &crate::host::AppHandle,
    config: &WSLSyncConfig,
    module: Option<&str>,
    skip_modules: Option<&[String]>,
) -> SyncResult {
    let _sync_guard = super::sync_lock::acquire().await;

    // In particular, enabling sync receives a frontend config snapshot that
    // may predate a root-directory change. Resolve Direct status on the backend.
    let direct_modules = match runtime_location::get_wsl_direct_modules_async(state.db()).await {
        Ok(modules) => modules,
        Err(error) => {
            return SyncResult {
                success: false,
                synced_files: vec![],
                skipped_files: vec![],
                errors: vec![error],
                warnings: vec![],
            };
        }
    };
    let merged_skip_modules = merge_skip_modules(skip_modules, &direct_modules);

    // Get effective distro (auto-resolve if configured one doesn't exist)
    let distro = match sync::get_effective_distro(&config.distro) {
        Ok(d) => d,
        Err(e) => {
            log::warn!("WSL full sync skipped: {}", e);
            return SyncResult {
                success: false,
                synced_files: vec![],
                skipped_files: vec![],
                errors: vec![e],
                warnings: vec![],
            };
        }
    };

    // Emit initial progress for file mappings
    let enabled_mappings: Vec<_> = config.file_mappings.iter().filter(|m| m.enabled).collect();
    let total_files = enabled_mappings.len() as u32;
    let _ = app.emit(
        "wsl-sync-progress",
        SyncProgress {
            phase: "files".to_string(),
            current_item: "准备中...".to_string(),
            current: 0,
            total: total_files,
            message: format!("文件同步: 0/{}", total_files),
            current_file: None,
        },
    );

    // Resolve effective local/WSL paths based on current runtime locations.
    let db = state.db();
    let file_mappings = resolve_dynamic_paths_with_db(&db, config.file_mappings.clone()).await;
    let gateway_wsl_rewrite_context = build_gateway_wsl_rewrite_context(&db, app);

    // Sync file mappings with progress
    let mut result = sync_mappings_with_progress(
        &file_mappings,
        &distro,
        module,
        Some(merged_skip_modules.as_slice()),
        app,
        gateway_wsl_rewrite_context.as_ref(),
    );

    let skip_claude = merged_skip_modules.iter().any(|m| m == "claude");
    if !skip_claude && (module.is_none() || module == Some("claude")) {
        if let Err(error) = rewrite_claude_plugin_metadata_in_wsl(&db, &distro).await {
            // Best-effort by design: the plugin directory itself synced already.
            // It belongs on the warning channel — pushing it into `errors` while
            // leaving `success` true makes the modal show a green check next to
            // a red error banner for the same run.
            log::warn!("Claude plugin metadata WSL rewrite failed: {}", error);
            result
                .warnings
                .push(format!("Claude plugins metadata rewrite: {}", error));
        }
    }

    // Also sync MCP and Skills to WSL (full sync).
    //
    // The standalone MCP/Skills entry points gate themselves on `enabled`; the
    // passes they share do not, so the enclosing run has to keep that gate here.
    // "Sync Now" stays clickable while sync is off, and it must not start
    // writing MCP configs the standalone path would have skipped.
    if config.enabled && config.sync_mcp {
        match super::mcp_sync::run_mcp_sync_pass(state, app, &distro).await {
            Ok(pass) => {
                // Judge this pass on its own errors: `result.errors` already
                // holds the file-mapping phase's, and testing it here would mark
                // a clean MCP run as failed because of an unrelated earlier one.
                if !pass.errors.is_empty() {
                    result.success = false;
                }
                result.errors.extend(pass.errors);
                result.warnings.extend(pass.warnings);
            }
            Err(e) => {
                log::warn!("MCP WSL sync failed: {}", e);
                result.errors.push(format!("MCP sync: {}", e));
                result.success = false;
            }
        }
    }
    if config.enabled && config.sync_skills {
        let mut skills_warnings = Vec::new();
        let skills_result = super::skills_sync::sync_skills_to_wsl_with_warnings(
            state,
            app.clone(),
            &mut skills_warnings,
        )
        .await;
        result.warnings.extend(skills_warnings);
        if let Err(e) = skills_result {
            log::warn!("Skills WSL sync failed: {}", e);
            result.errors.push(format!("Skills sync: {}", e));
            result.success = false;
        }
    }

    // Sync Claude Code onboarding status from Windows to WSL.
    //
    // This is an extra step that no file mapping owns: it touches the WSL
    // `~/.claude.json`, which is a file the user never maps. A failure here is
    // reported as a warning, not as a failed sync — the files, MCP servers and
    // skills above may all have been written successfully, and turning the
    // whole run red tells the user the opposite of what happened.
    //
    // Gated on `enabled` like the MCP/Skills steps: "Sync Now" is clickable
    // with sync off, and nothing here should reach WSL in that state.
    if config.enabled && !skip_claude && (module.is_none() || module == Some("claude")) {
        if let Err(e) = sync_onboarding_to_wsl(state, &distro).await {
            log::warn!("Onboarding WSL sync failed: {}", e);
            result.warnings.push(format!("Onboarding sync: {}", e));
        }
    }

    // Ensure OpenClaw config exists in WSL (create empty {} if missing)
    let skip_openclaw = merged_skip_modules.iter().any(|m| m == "openclaw");
    if !skip_openclaw && (module.is_none() || module == Some("openclaw")) {
        if let Err(e) = ensure_openclaw_config_in_wsl(state, &distro).await {
            log::warn!("OpenClaw WSL config init failed: {}", e);
        }
    }

    // Mirror the applied model lists into the WSL Paseo config. This is a side
    // copy like onboarding: a failure must not fail the file/MCP/Skills sync.
    if config.enabled {
        if module.is_none() || module == Some("claude") {
            if let Err(error) = sync_paseo_models_to_wsl(
                db,
                &distro,
                crate::coding::paseo::PaseoProvider::Claude,
            )
            .await
            {
                log::warn!("Paseo Claude model sync to WSL failed: {}", error);
                result
                    .warnings
                    .push(format!("Paseo Claude model sync: {}", error));
            }
        }
        if module.is_none() || module == Some("codex") {
            if let Err(error) = sync_paseo_models_to_wsl(
                db,
                &distro,
                crate::coding::paseo::PaseoProvider::Codex,
            )
            .await
            {
                log::warn!("Paseo Codex model sync to WSL failed: {}", error);
                result
                    .warnings
                    .push(format!("Paseo Codex model sync: {}", error));
            }
        }
    }

    // Persist the outcome while still holding the lock.
    //
    // This run collected the warnings of every sub-step it owns (files, MCP,
    // skills, onboarding), so it also owns the persisted snapshot. Sub-runs no
    // longer write it themselves; otherwise the last one to finish would erase
    // the others' diagnostics.
    //
    // Status goes here too: writing it after the lock is released lets an
    // already-queued run finish first and then be overwritten by the older
    // result, so the modal would show the outcome of whichever run happened to
    // save last rather than the one that actually ran last.
    //
    // Warnings are only persisted when sync is enabled: with it off the
    // warning-producing steps do not run, and the empty list would erase the
    // last real diagnostics.
    let _ = update_sync_status(state, &result).await;
    if config.enabled {
        if let Err(e) = update_sync_warnings(state, &result.warnings).await {
            log::warn!("Failed to persist WSL sync warnings: {}", e);
        }
    }

    result
}

async fn sync_paseo_models_to_wsl(
    db: &SqliteDbState,
    distro: &str,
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
    let existing = sync::read_wsl_file(distro, config_path)?;
    if existing.trim().is_empty() {
        return Ok(());
    }
    let updated = crate::coding::paseo::patch_paseo_config_text(&existing, provider, &models)?;
    sync::write_wsl_file(distro, config_path, &updated)?;

    if let Err(error) = sync::reload_paseo_daemon(distro) {
        log::warn!("Paseo daemon reload failed after WSL model sync: {}", error);
    }
    Ok(())
}

async fn rewrite_claude_plugin_metadata_in_wsl(
    db: &SqliteDbState,
    distro: &str,
) -> Result<(), String> {
    let source_plugins_root = runtime_location::get_claude_plugins_dir_async(db)
        .await?
        .to_string_lossy()
        .to_string();
    let target_plugins_root_raw =
        runtime_location::get_claude_wsl_target_path_async(db, "plugins").await;

    // Claude CLI 2.1.126+ validates marketplace `installLocation` / `installPath`
    // as a literal Linux path and does NOT expand `~`. The WSL read/write helpers
    // expand `~` via bash `$HOME`, so file paths still work — but the same `~` must
    // not survive into the JSON values we write back. Resolve the real Linux home
    // once and substitute it before handing the string to the rewrite helper.
    let target_plugins_root = expand_tilde_with_wsl_home(distro, &target_plugins_root_raw)?;

    for file_name in ["known_marketplaces.json", "installed_plugins.json"] {
        let target_file_path = format!(
            "{}/{}",
            target_plugins_root_raw.trim_end_matches('/'),
            file_name
        );
        let existing_content = sync::read_wsl_file(distro, &target_file_path)?;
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

        sync::write_wsl_file(distro, &target_file_path, &rewritten_content)?;
    }

    Ok(())
}

fn expand_tilde_with_wsl_home(distro: &str, path: &str) -> Result<String, String> {
    if !path.starts_with('~') {
        return Ok(path.to_string());
    }
    let home = sync::get_wsl_user_home(distro)?;
    Ok(runtime_location::expand_home_from_user_root(
        Some(&home),
        path,
    ))
}

#[derive(Debug, Clone)]
struct GatewayWslRewriteContext {
    paths: ProxyGatewayPaths,
    settings: ProxyGatewaySettings,
}

fn build_gateway_wsl_rewrite_context(
    db: &SqliteDbState,
    _app: &crate::host::AppHandle,
) -> Option<GatewayWslRewriteContext> {
    let settings = match proxy_gateway_settings::load_settings_from_sqlite_state(db) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!("Gateway WSL endpoint rewrite skipped: {}", error);
            return None;
        }
    };
    if settings.wsl_host.trim().is_empty() {
        return None;
    }

    let app_data_dir = crate::app_paths::resolved_data_dir();

    Some(GatewayWslRewriteContext {
        paths: ProxyGatewayPaths::new(app_data_dir),
        settings,
    })
}

/// Sync file mappings with progress events
fn sync_mappings_with_progress(
    mappings: &[FileMapping],
    distro: &str,
    module_filter: Option<&str>,
    skip_modules: Option<&[String]>,
    app: &crate::host::AppHandle,
    gateway_wsl_rewrite_context: Option<&GatewayWslRewriteContext>,
) -> SyncResult {
    let mut synced_files = vec![];
    let mut skipped_files = vec![];
    let mut errors = vec![];

    let filtered_mappings: Vec<_> = mappings
        .iter()
        .filter(|m| m.enabled)
        .filter(|m| module_filter.is_none() || Some(m.module.as_str()) == module_filter)
        .filter(|m| skip_modules.map_or(true, |skip| !skip.iter().any(|s| s == &m.module)))
        .collect();

    let total = filtered_mappings.len() as u32;

    for (idx, mapping) in filtered_mappings.iter().enumerate() {
        let current = (idx + 1) as u32;

        // Emit progress
        let _ = app.emit(
            "wsl-sync-progress",
            SyncProgress {
                phase: "files".to_string(),
                current_item: mapping.name.clone(),
                current,
                total,
                message: format!("文件同步: {}/{} - {}", current, total, mapping.name),
                current_file: None,
            },
        );

        let host_local_values = match prepare_host_local_values_in_wsl(mapping, distro) {
            Ok(values) => values,
            Err(error) => {
                log::warn!(
                    "WSL sync mapping skipped to protect host-local fields: id={}, name={}, wsl_path={}, error={}",
                    mapping.id,
                    mapping.name,
                    mapping.wsl_path,
                    error
                );
                errors.push(format!("{}: {}", mapping.name, error));
                continue;
            }
        };

        match sync::sync_file_mapping(mapping, distro) {
            Ok(None) => {
                skipped_files.push(mapping.name.clone());
                continue;
            }
            Ok(Some(mut files)) => {
                if !files.is_empty() {
                    match rewrite_gateway_managed_wsl_copy(
                        mapping,
                        distro,
                        gateway_wsl_rewrite_context,
                    ) {
                        Ok(Some(rewritten_file)) => files.push(rewritten_file),
                        Ok(None) => {}
                        Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                    }

                    match post_process_synced_file_in_wsl(mapping, distro, host_local_values.as_ref()) {
                        Ok(Some(cleaned_file)) => files.push(cleaned_file),
                        Ok(None) => {}
                        Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                    }
                }

                match reconcile_codex_prompt_files_in_wsl(mapping, distro) {
                    Ok(prompt_files) => files.extend(prompt_files),
                    Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                }
                match sync_codex_model_catalog_in_wsl(mapping, distro) {
                    Ok(catalog_files) => files.extend(catalog_files),
                    Err(error) => errors.push(format!("{}: {}", mapping.name, error)),
                }
                if files.is_empty() {
                    skipped_files.push(mapping.name.clone());
                    continue;
                }
                synced_files.extend(files);
            }
            Err(e) => {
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

fn rewrite_gateway_managed_wsl_copy(
    mapping: &FileMapping,
    distro: &str,
    context: Option<&GatewayWslRewriteContext>,
) -> Result<Option<String>, String> {
    if mapping.is_directory || mapping.is_pattern {
        return Ok(None);
    }
    let Some(context) = context else {
        return Ok(None);
    };
    let Some((cli_key, target_kind)) =
        cli_proxy::wsl_synced_gateway_target_for_mapping(&mapping.id)
    else {
        return Ok(None);
    };

    let content = sync::read_wsl_file(distro, &mapping.wsl_path)?;
    let Some(rewritten_content) = cli_proxy::rewrite_wsl_synced_gateway_target_content(
        &context.paths,
        &context.settings,
        cli_key,
        target_kind,
        &content,
    )?
    else {
        return Ok(None);
    };

    sync::write_wsl_file(distro, &mapping.wsl_path, &rewritten_content)?;
    Ok(Some(format!(
        "Gateway WSL endpoint rewrite: {}",
        mapping.wsl_path
    )))
}

struct WslHostLocalPreservation {
    spec: &'static HostLocalSpec,
    target_values: Vec<Option<HostLocalValue>>,
}

/// Read the WSL target before the upload so its host-local fields survive the
/// whole-file overwrite. A target that exists but cannot be parsed aborts this
/// mapping instead of being partially merged.
fn prepare_host_local_values_in_wsl(
    mapping: &FileMapping,
    distro: &str,
) -> Result<Option<WslHostLocalPreservation>, String> {
    let Some(spec) = host_local_config::spec_for_sync_mapping(
        &mapping.module,
        &mapping.id,
        mapping.is_directory,
        mapping.is_pattern,
        &mapping.windows_path,
        &mapping.wsl_path,
    ) else {
        return Ok(None);
    };

    let target_content = sync::read_wsl_file(distro, &mapping.wsl_path)?;
    let target_values =
        host_local_config::extract_target_values(&target_content, spec, PlatformClass::Unix)
            .map_err(|error| {
                format!(
                    "WSL 文件 {} 无法解析（{}），已跳过同步以保护其中的本机字段",
                    mapping.wsl_path, error
                )
            })?;

    Ok(Some(WslHostLocalPreservation {
        spec,
        target_values,
    }))
}

fn post_process_synced_file_in_wsl(
    mapping: &FileMapping,
    distro: &str,
    host_local_values: Option<&WslHostLocalPreservation>,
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
        &mapping.wsl_path,
        &mapping.windows_path,
        &cleanup_paths,
    )?;
    if cleanup_paths.is_empty() && host_local_values.is_none() {
        return Ok(None);
    }

    let format = if let Some(preservation) = host_local_values {
        match preservation.spec.format {
            host_local_config::ConfigFormat::Json => config_cleanup::CleanupFileFormat::Json,
            host_local_config::ConfigFormat::Toml => config_cleanup::CleanupFileFormat::Toml,
        }
    } else {
        config_cleanup::cleanup_file_format_for_mapping_paths(
            &mapping.wsl_path,
            &mapping.windows_path,
        )
        .ok_or_else(|| "字段清理路径仅支持 JSON/TOML 单文件映射".to_string())?
    };

    let content = sync::read_wsl_file(distro, &mapping.wsl_path)?;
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
        if let Some(cleaned_content) = config_cleanup::apply_cleanup_paths_to_content(
            &updated_content,
            format,
            &cleanup_paths,
        )? {
            updated_content = cleaned_content;
            applied_actions.push("Field cleanup");
        }
    }

    if applied_actions.is_empty() {
        return Ok(None);
    }

    sync::write_wsl_file(distro, &mapping.wsl_path, &updated_content)?;
    Ok(Some(format!(
        "{}: {}",
        applied_actions.join(" + "),
        mapping.wsl_path
    )))
}

/// Sync one mapping and then re-apply the target's host-local fields.
///
/// The MCP sync stage must use this instead of a plain whole-file sync: the
/// latter uploads the config file again and would discard the merge done by
/// the file stage (and by an earlier MCP-only sync).
pub(super) fn sync_file_mapping_preserving_host_local(
    mapping: &FileMapping,
    distro: &str,
) -> Result<Option<Vec<String>>, String> {
    let host_local_values = prepare_host_local_values_in_wsl(mapping, distro)?;
    let Some(mut synced_files) = sync::sync_file_mapping(mapping, distro)? else {
        return Ok(None);
    };
    if let Some(marker) =
        post_process_synced_file_in_wsl(mapping, distro, host_local_values.as_ref())?
    {
        synced_files.push(marker);
    }
    Ok(Some(synced_files))
}

fn reconcile_codex_prompt_files_in_wsl(
    mapping: &FileMapping,
    distro: &str,
) -> Result<Vec<String>, String> {
    if mapping.id != "codex-prompt" || mapping.is_directory || mapping.is_pattern {
        return Ok(vec![]);
    }

    if runtime_location::parse_wsl_unc_path(&mapping.windows_path).is_some() {
        return Ok(vec![]);
    }

    let mut synced_files = Vec::new();
    for file_name in runtime_location::CODEX_PROMPT_FILE_NAMES {
        let windows_path =
            runtime_location::replace_path_file_name(&mapping.windows_path, file_name);
        let wsl_path = runtime_location::replace_path_file_name(&mapping.wsl_path, file_name);
        let expanded_windows_path = sync::expand_env_vars(&windows_path)?;

        if Path::new(&expanded_windows_path).exists() {
            if windows_path == mapping.windows_path && wsl_path == mapping.wsl_path {
                continue;
            }
            synced_files.extend(sync::sync_single_file(
                &expanded_windows_path,
                &wsl_path,
                distro,
            )?);
        } else {
            sync::remove_wsl_path(distro, &wsl_path)?;
            synced_files.push(format!("removed stale Codex prompt: {}", wsl_path));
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

fn sync_codex_model_catalog_in_wsl(
    mapping: &FileMapping,
    distro: &str,
) -> Result<Vec<String>, String> {
    if mapping.id != "codex-config" || mapping.is_directory || mapping.is_pattern {
        return Ok(vec![]);
    }

    if runtime_location::parse_wsl_unc_path(&mapping.windows_path).is_some() {
        return Ok(vec![]);
    }

    let expanded_config_path = sync::expand_env_vars(&mapping.windows_path)?;
    if !Path::new(&expanded_config_path).exists() {
        return Ok(vec![]);
    }

    let config_toml = std::fs::read_to_string(&expanded_config_path)
        .map_err(|error| format!("Failed to read Codex config.toml: {}", error))?;
    if !codex_config_uses_ai_toolbox_model_catalog(&config_toml) {
        return Ok(vec![]);
    }

    let windows_catalog_path = runtime_location::replace_path_file_name(
        &mapping.windows_path,
        AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME,
    );
    let wsl_catalog_path = runtime_location::replace_path_file_name(
        &mapping.wsl_path,
        AI_TOOLBOX_CODEX_MODEL_CATALOG_FILENAME,
    );
    let expanded_catalog_path = sync::expand_env_vars(&windows_catalog_path)?;

    if Path::new(&expanded_catalog_path).exists() {
        sync::sync_single_file(&expanded_catalog_path, &wsl_catalog_path, distro)
    } else {
        sync::remove_wsl_path(distro, &wsl_catalog_path)?;
        Ok(vec![format!(
            "removed stale Codex model catalog: {}",
            wsl_catalog_path
        )])
    }
}

/// Sync all files or specific module to WSL
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_sync(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    module: Option<String>,
    skip_modules: Option<Vec<String>>,
) -> Result<SyncResult, String> {
    let config = wsl_get_config(state.clone()).await?;

    // Persists its own status while holding the sync lock, so this must not
    // write it again afterwards.
    let result = do_full_sync(
        &state,
        &app,
        &config,
        module.as_deref(),
        skip_modules.as_deref(),
    )
    .await;

    // Emit event to update UI
    let _ = app.emit("wsl-sync-completed", result.clone());

    Ok(result)
}

/// Whether WSL automatic sync triggers are enabled.
///
/// Automatic triggers include startup sync and event-driven sync from
/// model/MCP/skills changes. Manual sync is intentionally not gated by this.
pub async fn is_wsl_auto_sync_enabled(state: &SqliteDbState) -> bool {
    state
        .with_conn(|conn| db_get(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config"))
        .ok()
        .flatten()
        .and_then(|record| record.get("enabled").and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// Remove the WSL target for an enabled file mapping when automatic sync is on.
///
/// Normal file sync intentionally skips missing local sources. Delete-style tool
/// actions must call this helper before clearing local state, otherwise the WSL
/// target keeps the stale runtime file.
pub async fn remove_auto_synced_wsl_mapping_target(
    state: &SqliteDbState,
    mapping_id: &str,
) -> Result<bool, String> {
    let db = state.db();

    let config = load_wsl_config(db).unwrap_or_default();

    if !config.enabled {
        return Ok(false);
    }

    let file_mappings = load_wsl_file_mappings(db).unwrap_or_default();

    let file_mappings = backfill_default_mappings(db, file_mappings).await;
    let file_mappings = resolve_dynamic_paths_with_db(db, file_mappings).await;
    let Some(mapping) = file_mappings
        .into_iter()
        .find(|mapping| mapping.id == mapping_id)
    else {
        return Ok(false);
    };

    if !mapping.enabled {
        return Ok(false);
    }

    if mapping.is_directory || mapping.is_pattern {
        return Err(format!(
            "Refusing to remove non-file WSL mapping target '{}'",
            mapping.id
        ));
    }

    if runtime_location::parse_wsl_unc_path(&mapping.windows_path).is_some() {
        return Ok(false);
    }

    let distro = sync::get_effective_distro(&config.distro)?;
    sync::remove_wsl_path(&distro, &mapping.wsl_path)?;

    Ok(true)
}

/// Get current WSL sync status
#[ai_toolbox_rpc_macros::command]
pub async fn wsl_get_status(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<WSLStatusResult, String> {
    let config = wsl_get_config(state).await?;

    let wsl_available = if config.enabled {
        sync::get_effective_distro(&config.distro).is_ok()
    } else {
        false
    };

    Ok(WSLStatusResult {
        wsl_available,
        last_sync_time: config.last_sync_time,
        last_sync_status: config.last_sync_status,
        last_sync_error: config.last_sync_error,
        last_sync_warnings: config.last_sync_warnings,
        module_statuses: config.module_statuses,
    })
}

/// Test if a Windows path exists and can be accessed
#[ai_toolbox_rpc_macros::command]
pub fn wsl_test_path(windows_path: String) -> Result<bool, String> {
    let expanded = sync::expand_env_vars(&windows_path)?;
    Ok(std::path::Path::new(&expanded).exists())
}

/// Get default file mappings
#[ai_toolbox_rpc_macros::command]
pub fn wsl_get_default_mappings() -> Vec<FileMapping> {
    default_file_mappings()
}

// ============================================================================
// WSL UI Commands
// ============================================================================

/// Open WSL terminal for a specific distro
#[ai_toolbox_rpc_macros::command]
#[cfg(target_os = "windows")]
pub fn wsl_open_terminal(distro: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let effective_distro = sync::get_effective_distro(&distro)?;

    std::process::Command::new("cmd")
        .args(["/c", "start", "wsl", "-d", &effective_distro, "--cd", "~"])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to open WSL terminal: {}", e))?;

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
#[cfg(not(target_os = "windows"))]
pub fn wsl_open_terminal(_distro: String) -> Result<(), String> {
    Err("WSL is only available on Windows".to_string())
}

/// Open Windows Explorer to WSL user's home directory
#[ai_toolbox_rpc_macros::command]
#[cfg(target_os = "windows")]
pub fn wsl_open_folder(distro: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    let effective_distro = sync::get_effective_distro(&distro)?;

    // Get actual home directory from WSL (handles root user whose home is /root, not /home/root)
    let output = std::process::Command::new("wsl")
        .args([
            "-d",
            &effective_distro,
            "--exec",
            "bash",
            "-c",
            "echo $HOME",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to get WSL home directory: {}", e))?;

    let home_dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if home_dir.is_empty() {
        return Err("Failed to get WSL home directory".to_string());
    }

    // Convert WSL path (e.g. /root or /home/user) to UNC path: \\wsl$\<distro>\root or \\wsl$\<distro>\home\user
    let home_unix = home_dir.replace('/', "\\");
    let wsl_path = format!(r"\\wsl$\{}{}", effective_distro, home_unix);
    std::process::Command::new("explorer.exe")
        .arg(&wsl_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to open WSL folder: {}", e))?;

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
#[cfg(not(target_os = "windows"))]
pub fn wsl_open_folder(_distro: String) -> Result<(), String> {
    Err("WSL is only available on Windows".to_string())
}

// ============================================================================
// Internal Functions
// ============================================================================

/// Auto-insert newly added default mappings.
///
/// Uses a version guard (`wsl_defaults_version`) so the migration runs only once
/// per schema bump. If the user deletes a backfilled mapping afterwards, it will
/// NOT be re-added.
async fn backfill_default_mappings(
    db: &SqliteDbState,
    mut file_mappings: Vec<FileMapping>,
) -> Vec<FileMapping> {
    // Bump this number whenever new default mappings are added.
    const CURRENT_DEFAULTS_VERSION: u64 = 23;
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
    const DEFAULT_MAPPING_IDS_ADDED_IN_V12: &[&str] = &["hermes-config", "hermes-prompt"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V13: &[&str] =
        &["dsh-config", "dsh-credentials", "dsh-prompt"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V14: &[&str] = &["dsh-mcp"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V16: &[&str] = &[
        "kimi-config",
        "kimi-prompt",
        "kimi-credentials",
        "kimi-plugins",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V17: &[&str] = &["omp-agents-dir"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V18: &[&str] = &["kimi-mcp"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V20: &[&str] = &[
        "omo-native-config",
        "omo-native-models",
        "omo-native-mcp",
        "omo-native-auth",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V21: &[&str] = &[
        "zcode-provider-config",
        "zcode-prompt",
        "zcode-cli-config",
        "zcode-skills",
    ];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V22: &[&str] = &["omo-native-prompt"];
    const DEFAULT_MAPPING_IDS_ADDED_IN_V23: &[&str] = &["dsh-profile-patch"];

    // Read stored version
    let stored_version: u64 = db
        .with_conn(|conn| {
            db_get(
                conn,
                DbTable::SyncEntity(SyncEntityKind::WslDefaultsVersion),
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
                18,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V18,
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
            ) || should_backfill_versioned_mapping(
                stored_version,
                23,
                &default_mapping.id,
                DEFAULT_MAPPING_IDS_ADDED_IN_V23,
            ))
        {
            let mapping_data = adapter::mapping_to_db_value(&default_mapping);
            if let Err(e) = db.with_conn(|conn| {
                db_put(
                    conn,
                    DbTable::SyncEntity(SyncEntityKind::WslFileMapping),
                    &default_mapping.id,
                    &mapping_data,
                )
            }) {
                log::warn!(
                    "Failed to backfill WSL mapping '{}': {}",
                    default_mapping.id,
                    e
                );
                continue;
            }
            log::info!("Backfilled default WSL mapping: {}", default_mapping.id);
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
                && (mapping.windows_path == OLD_OMO_MAPPING_PATH
                    || mapping.wsl_path == OLD_OMO_MAPPING_PATH)
            {
                let mapping_id = mapping.id.clone();
                mapping.windows_path = NEW_OMO_MAPPING_PATH.to_string();
                mapping.wsl_path = NEW_OMO_MAPPING_PATH.to_string();
                let data = adapter::mapping_to_db_value(mapping);
                if let Err(e) =
                    db.with_conn(|conn| db_put(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), &mapping_id, &data))
                {
                    log::warn!("Failed to migrate WSL mapping '{}': {}", mapping_id, e);
                } else {
                    log::info!(
                        "Migrated WSL mapping '{}' to {}",
                        mapping_id,
                        NEW_OMO_MAPPING_PATH
                    );
                }
            }
        }
    }

    // v15: drop the Claude Desktop default mapping. Claude Desktop is a Windows
    // GUI app that cannot run inside WSL, so syncing its config there was
    // meaningless (the mapping was disabled-by-default anyway). Remove any
    // persisted row so the generic sync_mappings loop stops touching it, even
    // if a user had manually enabled it.
    if stored_version < 15 {
        if let Err(e) =
            db.with_conn(|conn| db_delete(conn, DbTable::SyncEntity(SyncEntityKind::WslFileMapping), "claude-desktop-config"))
        {
            log::warn!("Failed to drop legacy claude-desktop-config mapping: {}", e);
        }
    }

    // Mark migration as done
    let version_data = serde_json::json!({ "version": CURRENT_DEFAULTS_VERSION });
    let _ = db.with_conn(|conn| {
        db_put(
            conn,
            DbTable::SyncEntity(SyncEntityKind::WslDefaultsVersion),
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
/// This ensures we sync the actual config file format (.jsonc or .json) being used
pub(super) fn resolve_dynamic_paths(mappings: Vec<FileMapping>) -> Vec<FileMapping> {
    // Keep a minimal fallback for paths that do not require DB.
    mappings
        .into_iter()
        .map(|mapping| {
            match mapping.id.as_str() {
                "opencode-prompt" => {
                    // prompt path is resolved by the async wrapper
                }
                _ => {}
            }
            mapping
        })
        .collect()
}

pub(super) async fn resolve_dynamic_paths_with_db(
    db: &SqliteDbState,
    mappings: Vec<FileMapping>,
) -> Vec<FileMapping> {
    let mut resolved = Vec::with_capacity(mappings.len());
    let legacy_omo_config = runtime_location::uses_legacy_omo_config_async(db).await;
    for mut mapping in resolve_dynamic_paths(mappings) {
        match mapping.id.as_str() {
            "opencode-main" => {
                if let Ok(location) =
                    runtime_location::get_opencode_runtime_location_async(db).await
                {
                    mapping.windows_path = location.host_path.to_string_lossy().to_string();
                    mapping.wsl_path = match location.wsl {
                        Some(wsl) => wsl.linux_path,
                        None => runtime_location::get_opencode_wsl_target_path_async(db).await,
                    };
                }
            }
            "opencode-oh-my" => {
                if let Ok(path) = runtime_location::get_omo_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = path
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
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = path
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
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = if let Some(wsl) =
                        path.to_str().and_then(runtime_location::parse_wsl_unc_path)
                    {
                        wsl.linux_path
                    } else {
                        runtime_location::get_opencode_prompt_wsl_target_path_async(db).await
                    };
                }
            }
            "claude-settings" => {
                if let Ok(path) = runtime_location::get_claude_settings_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "settings.json")
                            .await;
                }
            }
            "claude-config" => {
                if let Ok(path) = runtime_location::get_claude_plugin_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "config.json").await;
                }
            }
            "claude-prompt" => {
                if let Ok(path) = runtime_location::get_claude_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "CLAUDE.md").await;
                }
            }
            "claude-plugins" => {
                if let Ok(path) = runtime_location::get_claude_plugins_dir_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_claude_wsl_target_path_async(db, "plugins").await;
                }
            }
            "codex-auth" => {
                if let Ok(path) = runtime_location::get_codex_auth_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_codex_wsl_target_path_async(db, "auth.json").await;
                }
            }
            "codex-config" => {
                if let Ok(path) = runtime_location::get_codex_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_codex_wsl_target_path_async(db, "config.toml").await;
                }
            }
            "codex-prompt" => {
                if let Ok(path) = runtime_location::get_codex_prompt_path_async(db).await {
                    let file_name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(runtime_location::CODEX_DEFAULT_PROMPT_FILE_NAME);
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_codex_wsl_target_path_async(db, file_name).await;
                }
            }
            "codex-plugins" => {
                if let Ok(location) = runtime_location::get_codex_runtime_location_async(db).await {
                    mapping.windows_path = location
                        .host_path
                        .join("plugins")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = location
                        .wsl
                        .map(|wsl| format!("{}/plugins", wsl.linux_path.trim_end_matches('/')))
                        .unwrap_or_else(|| "~/.codex/plugins".to_string());
                }
            }
            "grok-auth" => {
                if let Ok(path) = runtime_location::get_grok_auth_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_grok_wsl_target_path_async(db, "auth.json").await;
                }
            }
            "grok-config" => {
                if let Ok(path) = runtime_location::get_grok_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_grok_wsl_target_path_async(db, "config.toml").await;
                }
            }
            "grok-prompt" => {
                if let Ok(path) = runtime_location::get_grok_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_grok_wsl_target_path_async(db, "AGENTS.md").await;
                }
            }
            "grok-plugins" => {
                if let Ok(location) = runtime_location::get_grok_runtime_location_async(db).await {
                    mapping.windows_path = location
                        .host_path
                        .join("plugins")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = location
                        .wsl
                        .map(|wsl| format!("{}/plugins", wsl.linux_path.trim_end_matches('/')))
                        .unwrap_or_else(|| "~/.grok/plugins".to_string());
                }
            }
            "kimi-config" => {
                if let Ok(path) = runtime_location::get_kimi_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_kimi_wsl_target_path_async(db, "config.toml").await;
                }
            }
            "kimi-mcp" => {
                if let Ok(path) = runtime_location::get_kimi_mcp_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_kimi_wsl_target_path_async(db, "mcp.json").await;
                }
            }
            "kimi-prompt" => {
                if let Ok(path) = runtime_location::get_kimi_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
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
                    mapping.windows_path = location
                        .host_path
                        .join(dir_name)
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = location
                        .wsl
                        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), dir_name))
                        .unwrap_or_else(|| format!("~/.kimi-code/{dir_name}"));
                }
            }
            "openclaw-config" => {
                if let Ok(location) =
                    runtime_location::get_openclaw_runtime_location_async(db).await
                {
                    mapping.windows_path = location.host_path.to_string_lossy().to_string();
                    mapping.wsl_path = match location.wsl {
                        Some(wsl) => wsl.linux_path,
                        None => runtime_location::get_openclaw_wsl_target_path_async(db).await,
                    };
                }
            }
            "geminicli-env" => {
                if let Ok(path) = runtime_location::get_gemini_cli_env_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_gemini_cli_wsl_target_path_async(db, ".env").await;
                }
            }
            "geminicli-settings" => {
                if let Ok(path) = runtime_location::get_gemini_cli_settings_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_gemini_cli_wsl_target_path_async(db, "settings.json")
                            .await;
                }
            }
            "geminicli-prompt" => {
                if let Ok(path) = runtime_location::get_gemini_cli_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path =
                        runtime_location::get_gemini_cli_prompt_wsl_target_path_async(db).await;
                }
            }
            "geminicli-oauth" => {
                if let Ok(path) = runtime_location::get_gemini_cli_oauth_creds_path_async(db).await
                {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = runtime_location::get_gemini_cli_wsl_target_path_async(
                        db,
                        "oauth_creds.json",
                    )
                    .await;
                }
            }
            "zcode-provider-config" => {
                if let Ok(path) = runtime_location::get_zcode_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = runtime_location::get_zcode_wsl_target_path_async(
                        db,
                        zcode::constants::ZCODE_PROVIDER_CONFIG_RELATIVE_PATH,
                    )
                    .await;
                }
            }
            "zcode-prompt" => {
                if let Ok(path) = runtime_location::get_zcode_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = runtime_location::get_zcode_wsl_target_path_async(
                        db,
                        zcode::constants::ZCODE_PROMPT_FILE_NAME,
                    )
                    .await;
                }
            }
            "zcode-cli-config" => {
                if let Ok(path) = runtime_location::get_zcode_mcp_config_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = runtime_location::get_zcode_wsl_target_path_async(
                        db,
                        zcode::constants::ZCODE_CLI_CONFIG_RELATIVE_PATH,
                    )
                    .await;
                }
            }
            "zcode-skills" => {
                if let Ok(location) = runtime_location::get_zcode_runtime_location_async(db).await {
                    mapping.windows_path = location
                        .host_path
                        .join(zcode::constants::ZCODE_SKILLS_DIR_NAME)
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = runtime_location::get_zcode_wsl_target_path_async(
                        db,
                        zcode::constants::ZCODE_SKILLS_DIR_NAME,
                    )
                    .await;
                }
            }
            "pi-settings" => {
                if let Ok(path) = crate::coding::pi::get_pi_settings_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = pi_wsl_target_path(db, PI_SETTINGS_FILE).await;
                }
            }
            "pi-auth" => {
                if let Ok(path) = crate::coding::pi::get_pi_auth_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = pi_wsl_target_path(db, PI_AUTH_FILE).await;
                }
            }
            "pi-models" => {
                if let Ok(path) = crate::coding::pi::get_pi_models_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = pi_wsl_target_path(db, PI_MODELS_FILE).await;
                }
            }
            "pi-mcp" => {
                if let Ok(path) = crate::coding::pi::get_pi_mcp_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = pi_wsl_target_path(db, PI_MCP_FILE).await;
                }
            }
            "pi-prompt" => {
                if let Ok(path) = crate::coding::pi::get_pi_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = pi_wsl_target_path(db, PI_PROMPT_FILE).await;
                }
            }
            "pi-system" => {
                if let Ok(location) = runtime_location::get_pi_runtime_location_async(db).await {
                    mapping.windows_path = location
                        .host_path
                        .join("SYSTEM.md")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = pi_wsl_target_path_from_location(&location, "SYSTEM.md");
                }
            }
            "pi-append-system" => {
                if let Ok(location) = runtime_location::get_pi_runtime_location_async(db).await {
                    mapping.windows_path = location
                        .host_path
                        .join("APPEND_SYSTEM.md")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path =
                        pi_wsl_target_path_from_location(&location, "APPEND_SYSTEM.md");
                }
            }
            "pi-trust" => {
                if let Ok(location) = runtime_location::get_pi_runtime_location_async(db).await {
                    mapping.windows_path = location
                        .host_path
                        .join("trust.json")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = pi_wsl_target_path_from_location(&location, "trust.json");
                }
            }
            "omp-config" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_config_path_async(db).await {
                    let file_name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().to_string())
                        .unwrap_or_else(|| OMP_CONFIG_FILE.to_string());
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = omp_wsl_target_path(db, &file_name).await;
                }
            }
            "omp-models" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_models_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = omp_wsl_target_path(db, OMP_MODELS_FILE).await;
                }
            }
            "omp-mcp" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_mcp_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = omp_wsl_target_path(db, OMP_MCP_FILE).await;
                }
            }
            "omp-agents" => {
                if let Ok(path) = crate::coding::oh_my_pi::get_omp_prompt_path_async(db).await {
                    mapping.windows_path = path.to_string_lossy().to_string();
                    mapping.wsl_path = omp_wsl_target_path(db, OMP_PROMPT_FILE).await;
                }
            }
            "omp-rules" => {
                if let Ok(location) =
                    runtime_location::get_oh_my_pi_runtime_location_async(db).await
                {
                    mapping.windows_path = location
                        .host_path
                        .join("RULES.md")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = omp_wsl_target_path_from_location(&location, "RULES.md");
                }
            }
            "omp-agents-dir" => {
                if let Ok(location) =
                    runtime_location::get_oh_my_pi_runtime_location_async(db).await
                {
                    mapping.windows_path = location
                        .host_path
                        .join("agents")
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path = omp_wsl_target_path_from_location(&location, "agents");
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
                    mapping.windows_path = location
                        .host_path
                        .join(file_name)
                        .to_string_lossy()
                        .to_string();
                    mapping.wsl_path =
                        omo_native_wsl_target_path_from_location(&location, file_name);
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
                    mapping.windows_path = config_dir.join(file_name).to_string_lossy().to_string();
                    mapping.wsl_path = format!("~/.hermes/{file_name}");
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
                    mapping.windows_path = config_dir.join(file_name).to_string_lossy().to_string();
                    mapping.wsl_path = format!("~/.dsh/{file_name}");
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
                    mapping.windows_path = config_dir.join(&relative).to_string_lossy().to_string();
                    mapping.wsl_path = format!("~/.dsh/{relative}");
                }
            }
            _ => {}
        }
        resolved.push(mapping);
    }
    resolved
}

fn omo_native_wsl_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    file_name: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), file_name))
        .unwrap_or_else(|| format!("~/.omo/agent/{file_name}"))
}

fn omp_wsl_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    file_name: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), file_name))
        .unwrap_or_else(|| format!("~/.omp/agent/{file_name}"))
}

async fn omp_wsl_target_path(db: &SqliteDbState, file_name: &str) -> String {
    runtime_location::get_oh_my_pi_runtime_location_async(db)
        .await
        .map(|location| omp_wsl_target_path_from_location(&location, file_name))
        .unwrap_or_else(|_| format!("~/.omp/agent/{file_name}"))
}

fn pi_wsl_target_path_from_location(
    location: &runtime_location::RuntimeLocationInfo,
    file_name: &str,
) -> String {
    location
        .wsl
        .as_ref()
        .map(|wsl| format!("{}/{}", wsl.linux_path.trim_end_matches('/'), file_name))
        .unwrap_or_else(|| format!("~/.pi/agent/{file_name}"))
}

async fn pi_wsl_target_path(db: &SqliteDbState, file_name: &str) -> String {
    runtime_location::get_pi_runtime_location_async(db)
        .await
        .map(|location| pi_wsl_target_path_from_location(&location, file_name))
        .unwrap_or_else(|_| format!("~/.pi/agent/{file_name}"))
}

/// Update sync status in database
pub(super) async fn update_sync_status(
    state: &SqliteDbState,
    result: &SyncResult,
) -> Result<(), String> {
    let (status, error) = if result.success {
        ("success".to_string(), None)
    } else {
        let error_msg = result.errors.join("; ");
        ("error".to_string(), Some(error_msg))
    };

    let now = Local::now().to_rfc3339();

    patch_wsl_config_record(
        state,
        &[
            ("last_sync_time", serde_json::json!(now)),
            ("last_sync_status", serde_json::json!(status)),
            ("last_sync_error", serde_json::json!(error)),
        ],
    )
}

/// Replace the persisted sync warnings.
///
/// Called by the entry points that own a whole run — full sync and the
/// standalone skills/MCP syncs — with the warnings that run collected. Sub-runs
/// must not call it: a nested pass that writes here erases its siblings'
/// diagnostics with whatever it happened to collect.
///
/// A standalone MCP or Skills run is a *partial* run: it only knows about its
/// own diagnostics, so writing an empty list would wipe the other chain's
/// warnings that the user is still looking at. Those runs merge into the
/// existing snapshot instead. Full sync owns every chain and replaces it.
pub(super) async fn update_sync_warnings(
    state: &SqliteDbState,
    warnings: &[String],
) -> Result<(), String> {
    patch_wsl_config_record(
        state,
        &[("last_sync_warnings", serde_json::json!(warnings))],
    )
}

/// Persist a partial run's warnings without discarding the other chain's.
///
/// Used by the standalone `mcp-changed` / `skills-changed` syncs. Their warnings
/// are appended to the current snapshot; an empty result leaves it untouched so
/// a clean MCP run does not erase the Skills diagnostics shown in the modal.
pub(super) async fn merge_sync_warnings(
    state: &SqliteDbState,
    warnings: &[String],
) -> Result<(), String> {
    if warnings.is_empty() {
        return Ok(());
    }

    let existing = state
        .with_conn(|conn| db_get(conn, DbTable::SyncEntity(SyncEntityKind::WslConfig), "config"))?
        .map(|record| adapter::config_from_db_value(record, vec![]))
        .map(|config| config.last_sync_warnings)
        .unwrap_or_default();

    let mut merged: Vec<String> = existing;
    for warning in warnings {
        if !merged.iter().any(|item| item == warning) {
            merged.push(warning.clone());
        }
    }

    update_sync_warnings(state, &merged).await
}

/// Get default file mappings
pub fn default_file_mappings() -> Vec<FileMapping> {
    vec![
        // OpenCode
        FileMapping {
            id: "opencode-main".to_string(),
            name: "OpenCode 主配置".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.config/opencode/opencode.jsonc".to_string(),
            wsl_path: "~/.config/opencode/opencode.jsonc".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "opencode-oh-my".to_string(),
            name: "Oh My OpenAgent 配置".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.omo/omo.jsonc".to_string(),
            wsl_path: "~/.omo/omo.jsonc".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "opencode-oh-my-slim".to_string(),
            name: "Oh My OpenCode Slim 配置".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.config/opencode/oh-my-opencode-slim.json".to_string(),
            wsl_path: "~/.config/opencode/oh-my-opencode-slim.json".to_string(),
            enabled: false, // Disabled by default: this file is optional and not present on all systems
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "opencode-auth".to_string(),
            name: "OpenCode 认证信息".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.local/share/opencode/auth.json".to_string(),
            wsl_path: "~/.local/share/opencode/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "opencode-plugins".to_string(),
            name: "OpenCode 插件文件".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.config/opencode/*.mjs".to_string(),
            wsl_path: "~/.config/opencode/".to_string(),
            enabled: true,
            is_pattern: true,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "opencode-prompt".to_string(),
            name: "OpenCode 全局提示词".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.config/opencode/AGENTS.md".to_string(),
            wsl_path: "~/.config/opencode/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "opencode-agents".to_string(),
            name: "OpenCode Agent 配置（agents）".to_string(),
            module: "opencode".to_string(),
            windows_path: "~/.config/opencode/agents".to_string(),
            wsl_path: "~/.config/opencode/agents".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // ClaudeCode
        FileMapping {
            id: "claude-settings".to_string(),
            name: "Claude Code 设置".to_string(),
            module: "claude".to_string(),
            windows_path: "~/.claude/settings.json".to_string(),
            wsl_path: "~/.claude/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "claude-config".to_string(),
            name: "Claude Code 配置".to_string(),
            module: "claude".to_string(),
            windows_path: "~/.claude/config.json".to_string(),
            wsl_path: "~/.claude/config.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "claude-prompt".to_string(),
            name: "Claude Code 全局提示词".to_string(),
            module: "claude".to_string(),
            windows_path: "~/.claude/CLAUDE.md".to_string(),
            wsl_path: "~/.claude/CLAUDE.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "claude-plugins".to_string(),
            name: "Claude Code 插件目录".to_string(),
            module: "claude".to_string(),
            windows_path: "~/.claude/plugins".to_string(),
            wsl_path: "~/.claude/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Codex
        FileMapping {
            id: "codex-auth".to_string(),
            name: "Codex 认证".to_string(),
            module: "codex".to_string(),
            windows_path: "~/.codex/auth.json".to_string(),
            wsl_path: "~/.codex/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "codex-config".to_string(),
            name: "Codex 配置".to_string(),
            module: "codex".to_string(),
            windows_path: "~/.codex/config.toml".to_string(),
            wsl_path: "~/.codex/config.toml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "codex-prompt".to_string(),
            name: "Codex 全局提示词".to_string(),
            module: "codex".to_string(),
            windows_path: "~/.codex/AGENTS.md".to_string(),
            wsl_path: "~/.codex/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "codex-plugins".to_string(),
            name: "Codex 插件目录".to_string(),
            module: "codex".to_string(),
            windows_path: "~/.codex/plugins".to_string(),
            wsl_path: "~/.codex/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![CODEX_PLUGIN_APPSERVER_DIR.to_string()],
            cleanup_paths: vec![],
        },
        // Grok
        FileMapping {
            id: "grok-auth".to_string(),
            name: "Grok 认证".to_string(),
            module: "grok".to_string(),
            windows_path: "~/.grok/auth.json".to_string(),
            wsl_path: "~/.grok/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "grok-config".to_string(),
            name: "Grok 配置".to_string(),
            module: "grok".to_string(),
            windows_path: "~/.grok/config.toml".to_string(),
            wsl_path: "~/.grok/config.toml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "grok-prompt".to_string(),
            name: "Grok 全局提示词".to_string(),
            module: "grok".to_string(),
            windows_path: "~/.grok/AGENTS.md".to_string(),
            wsl_path: "~/.grok/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "grok-plugins".to_string(),
            name: "Grok 插件目录".to_string(),
            module: "grok".to_string(),
            windows_path: "~/.grok/plugins".to_string(),
            wsl_path: "~/.grok/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // OpenClaw
        FileMapping {
            id: "openclaw-config".to_string(),
            name: "OpenClaw 配置".to_string(),
            module: "openclaw".to_string(),
            windows_path: "~/.openclaw/openclaw.json".to_string(),
            wsl_path: "~/.openclaw/openclaw.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Gemini CLI
        FileMapping {
            id: "geminicli-env".to_string(),
            name: "Gemini CLI 环境变量".to_string(),
            module: "geminicli".to_string(),
            windows_path: "~/.gemini/.env".to_string(),
            wsl_path: "~/.gemini/.env".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "geminicli-settings".to_string(),
            name: "Gemini CLI 设置".to_string(),
            module: "geminicli".to_string(),
            windows_path: "~/.gemini/settings.json".to_string(),
            wsl_path: "~/.gemini/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "geminicli-prompt".to_string(),
            name: "Gemini CLI 全局提示词".to_string(),
            module: "geminicli".to_string(),
            windows_path: "~/.gemini/GEMINI.md".to_string(),
            wsl_path: "~/.gemini/GEMINI.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "geminicli-oauth".to_string(),
            name: "Gemini CLI OAuth 凭证".to_string(),
            module: "geminicli".to_string(),
            windows_path: "~/.gemini/oauth_creds.json".to_string(),
            wsl_path: "~/.gemini/oauth_creds.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Pi
        FileMapping {
            id: "pi-settings".to_string(),
            name: "Pi 设置".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/settings.json".to_string(),
            wsl_path: "~/.pi/agent/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-auth".to_string(),
            name: "Pi 认证信息".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/auth.json".to_string(),
            wsl_path: "~/.pi/agent/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-models".to_string(),
            name: "Pi 模型供应商".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/models.json".to_string(),
            wsl_path: "~/.pi/agent/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-mcp".to_string(),
            name: "Pi MCP 配置".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/mcp.json".to_string(),
            wsl_path: "~/.pi/agent/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-prompt".to_string(),
            name: "Pi 全局提示词".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/AGENTS.md".to_string(),
            wsl_path: "~/.pi/agent/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-system".to_string(),
            name: "Pi System Prompt".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/SYSTEM.md".to_string(),
            wsl_path: "~/.pi/agent/SYSTEM.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-append-system".to_string(),
            name: "Pi 追加 System Prompt".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/APPEND_SYSTEM.md".to_string(),
            wsl_path: "~/.pi/agent/APPEND_SYSTEM.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "pi-trust".to_string(),
            name: "Pi 信任记录".to_string(),
            module: "pi".to_string(),
            windows_path: "~/.pi/agent/trust.json".to_string(),
            wsl_path: "~/.pi/agent/trust.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omp-config".to_string(),
            name: "Oh My Pi 配置".to_string(),
            module: "oh_my_pi".to_string(),
            windows_path: "~/.omp/agent/config.yml".to_string(),
            wsl_path: "~/.omp/agent/config.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omp-models".to_string(),
            name: "Oh My Pi 模型供应商".to_string(),
            module: "oh_my_pi".to_string(),
            windows_path: "~/.omp/agent/models.yml".to_string(),
            wsl_path: "~/.omp/agent/models.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omp-mcp".to_string(),
            name: "Oh My Pi MCP 配置".to_string(),
            module: "oh_my_pi".to_string(),
            windows_path: "~/.omp/agent/mcp.json".to_string(),
            wsl_path: "~/.omp/agent/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omp-agents".to_string(),
            name: "Oh My Pi 全局提示词".to_string(),
            module: "oh_my_pi".to_string(),
            windows_path: "~/.omp/agent/AGENTS.md".to_string(),
            wsl_path: "~/.omp/agent/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omp-rules".to_string(),
            name: "Oh My Pi 规则".to_string(),
            module: "oh_my_pi".to_string(),
            windows_path: "~/.omp/agent/RULES.md".to_string(),
            wsl_path: "~/.omp/agent/RULES.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            // Subagents 集中配置渲染出的 `agents/*.md`(`<agentDir>/agents`,与
            // OMP 用户级 agent 发现路径一致)。目录映射是**整体镜像**:apply 后同步
            // 会把新文件推过去,clear applied 后本机目录为空,同步同样会清掉 WSL
            // 侧残留——删除语义因此不依赖"本机文件不存在就跳过"的单文件链路。
            id: "omp-agents-dir".to_string(),
            name: "Oh My Pi Subagents 目录（agents）".to_string(),
            module: "oh_my_pi".to_string(),
            windows_path: "~/.omp/agent/agents".to_string(),
            wsl_path: "~/.omp/agent/agents".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // OmO - the `omo` binary's engine state under `~/.omo/agent`.
        // The unified `~/.omo/omo.jsonc` above is owned by the opencode module
        // (`opencode-oh-my`), so only the Native-owned engine files are listed
        // here; listing omo.jsonc twice would let the two modules fight over it.
        FileMapping {
            id: "omo-native-config".to_string(),
            name: "OmO 设置".to_string(),
            module: "omo_native".to_string(),
            windows_path: "~/.omo/agent/settings.json".to_string(),
            wsl_path: "~/.omo/agent/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omo-native-models".to_string(),
            name: "OmO 模型供应商".to_string(),
            module: "omo_native".to_string(),
            windows_path: "~/.omo/agent/models.json".to_string(),
            wsl_path: "~/.omo/agent/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omo-native-mcp".to_string(),
            name: "OmO MCP 配置".to_string(),
            module: "omo_native".to_string(),
            windows_path: "~/.omo/agent/mcp.json".to_string(),
            wsl_path: "~/.omo/agent/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omo-native-auth".to_string(),
            name: "OmO 密钥".to_string(),
            module: "omo_native".to_string(),
            windows_path: "~/.omo/agent/auth.json".to_string(),
            wsl_path: "~/.omo/agent/auth.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "omo-native-prompt".to_string(),
            name: "OmO 全局提示词".to_string(),
            module: "omo_native".to_string(),
            windows_path: "~/.omo/agent/AGENTS.md".to_string(),
            wsl_path: "~/.omo/agent/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Hermes - runtime config.yaml + authored global prompt.
        FileMapping {
            id: "hermes-config".to_string(),
            name: "Hermes 配置".to_string(),
            module: "hermes".to_string(),
            windows_path: "~/.hermes/config.yaml".to_string(),
            wsl_path: "~/.hermes/config.yaml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "hermes-prompt".to_string(),
            name: "Hermes 全局提示词".to_string(),
            module: "hermes".to_string(),
            windows_path: "~/.hermes/SOUL.md".to_string(),
            wsl_path: "~/.hermes/SOUL.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // dsh - runtime settings.yaml + separate credentials file + authored prompt.
        FileMapping {
            id: "dsh-config".to_string(),
            name: "DeepSeek Harness 配置".to_string(),
            module: "dsh".to_string(),
            windows_path: "~/.dsh/settings.yaml".to_string(),
            wsl_path: "~/.dsh/settings.yaml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "dsh-credentials".to_string(),
            name: "DeepSeek Harness 凭据".to_string(),
            module: "dsh".to_string(),
            windows_path: "~/.dsh/.credentials.yaml".to_string(),
            wsl_path: "~/.dsh/.credentials.yaml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "dsh-prompt".to_string(),
            name: "DeepSeek Harness 全局提示词".to_string(),
            module: "dsh".to_string(),
            windows_path: "~/.dsh/AGENTS.md".to_string(),
            wsl_path: "~/.dsh/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "dsh-mcp".to_string(),
            name: "DeepSeek Harness MCP 配置".to_string(),
            module: "dsh".to_string(),
            windows_path: "~/.dsh/cordis.patch.yml".to_string(),
            wsl_path: "~/.dsh/cordis.patch.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // dsh >= 0.1.7 moved live configuration into the active profile's
        // patch layer, so this is where providers/default model now live.
        // The path is resolved dynamically per profile (see
        // `resolve_dynamic_paths_with_db`); the literal `~/.dsh/profiles/desktop/...`
        // mirrors what the desktop app boots and is only a fallback.
        FileMapping {
            id: "dsh-profile-patch".to_string(),
            name: "DeepSeek Harness Profile 配置".to_string(),
            module: "dsh".to_string(),
            windows_path: "~/.dsh/profiles/desktop/cordis.patch.yml".to_string(),
            wsl_path: "~/.dsh/profiles/desktop/cordis.patch.yml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // WorkBuddy desktop - `models.json` is the only store of custom
        // channels, so it is the mapping that matters; the desktop app owns
        // `mcp.json` the same way.
        FileMapping {
            id: "workbuddy-models".to_string(),
            name: "WorkBuddy 自定义模型".to_string(),
            module: "workbuddy".to_string(),
            windows_path: "~/.workbuddy/models.json".to_string(),
            wsl_path: "~/.workbuddy/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "workbuddy-mcp".to_string(),
            name: "WorkBuddy MCP 配置".to_string(),
            module: "workbuddy".to_string(),
            windows_path: "~/.workbuddy/mcp.json".to_string(),
            wsl_path: "~/.workbuddy/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // CodeBuddy Code CLI - same `models.json`, plus its own settings,
        // prompt and higher-priority `.mcp.json`.
        FileMapping {
            id: "codebuddy-models".to_string(),
            name: "CodeBuddy 自定义模型".to_string(),
            module: "codebuddy".to_string(),
            windows_path: "~/.codebuddy/models.json".to_string(),
            wsl_path: "~/.codebuddy/models.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "codebuddy-settings".to_string(),
            name: "CodeBuddy 设置".to_string(),
            module: "codebuddy".to_string(),
            windows_path: "~/.codebuddy/settings.json".to_string(),
            wsl_path: "~/.codebuddy/settings.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "codebuddy-prompt".to_string(),
            name: "CodeBuddy 全局提示词".to_string(),
            module: "codebuddy".to_string(),
            windows_path: "~/.codebuddy/CODEBUDDY.md".to_string(),
            wsl_path: "~/.codebuddy/CODEBUDDY.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "codebuddy-mcp".to_string(),
            name: "CodeBuddy MCP 配置".to_string(),
            module: "codebuddy".to_string(),
            windows_path: "~/.codebuddy/.mcp.json".to_string(),
            wsl_path: "~/.codebuddy/.mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Kimi Code CLI - runtime config.toml + authored prompt + credentials + plugins.
        FileMapping {
            id: "kimi-config".to_string(),
            name: "Kimi Code CLI 配置".to_string(),
            module: "kimi".to_string(),
            windows_path: "~/.kimi-code/config.toml".to_string(),
            wsl_path: "~/.kimi-code/config.toml".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // Kimi MCP servers live in <root>/mcp.json (not config.toml).
        FileMapping {
            id: "kimi-mcp".to_string(),
            name: "Kimi Code CLI MCP 配置".to_string(),
            module: "kimi".to_string(),
            windows_path: "~/.kimi-code/mcp.json".to_string(),
            wsl_path: "~/.kimi-code/mcp.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "kimi-prompt".to_string(),
            name: "Kimi Code CLI 全局提示词".to_string(),
            module: "kimi".to_string(),
            windows_path: "~/.kimi-code/AGENTS.md".to_string(),
            wsl_path: "~/.kimi-code/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "kimi-credentials".to_string(),
            name: "Kimi Code CLI 凭据".to_string(),
            module: "kimi".to_string(),
            windows_path: "~/.kimi-code/credentials".to_string(),
            wsl_path: "~/.kimi-code/credentials".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "kimi-plugins".to_string(),
            name: "Kimi Code CLI 插件目录".to_string(),
            module: "kimi".to_string(),
            windows_path: "~/.kimi-code/plugins".to_string(),
            wsl_path: "~/.kimi-code/plugins".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        // ZCode.
        //
        // `credentials.json` is deliberately excluded: its AES-GCM key is
        // derived from the platform, home directory, and username, so a copy
        // synced to another machine cannot be decrypted.
        FileMapping {
            id: "zcode-provider-config".to_string(),
            name: "ZCode 供应商配置".to_string(),
            module: "zcode".to_string(),
            windows_path: "~/.zcode/v2/provider_config.json".to_string(),
            wsl_path: "~/.zcode/v2/provider_config.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "zcode-prompt".to_string(),
            name: "ZCode 全局提示词".to_string(),
            module: "zcode".to_string(),
            windows_path: "~/.zcode/AGENTS.md".to_string(),
            wsl_path: "~/.zcode/AGENTS.md".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "zcode-cli-config".to_string(),
            name: "ZCode CLI 配置".to_string(),
            module: "zcode".to_string(),
            windows_path: "~/.zcode/cli/config.json".to_string(),
            wsl_path: "~/.zcode/cli/config.json".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: false,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
        FileMapping {
            id: "zcode-skills".to_string(),
            name: "ZCode Skills 目录".to_string(),
            module: "zcode".to_string(),
            windows_path: "~/.zcode/skills".to_string(),
            wsl_path: "~/.zcode/skills".to_string(),
            enabled: true,
            is_pattern: false,
            is_directory: true,
            directory_excludes: vec![],
            cleanup_paths: vec![],
        },
    ]
}

// ============================================================================
// Onboarding Sync
// ============================================================================

/// Sync Claude Code onboarding status (hasCompletedOnboarding) from Windows to WSL.
///
/// Reads the Windows-side ~/.claude.json status and mirrors it to WSL's ~/.claude.json,
/// preserving all other fields in the WSL file.
///
/// This is an extra step that no file mapping owns: the WSL `~/.claude.json` is
/// touched even though the user never mapped it.
///
/// The Windows side is three-valued on purpose. "No file" and "no
/// `hasCompletedOnboarding` field" both mean *no opinion* — a user who only runs
/// Claude Code inside WSL is the normal case, and treating their missing Windows
/// file as an explicit `false` used to delete the WSL field and re-trigger the
/// CLI's onboarding. Only an explicit `false` written by the reset action clears
/// the WSL side.
async fn sync_onboarding_to_wsl(state: &SqliteDbState, distro: &str) -> Result<(), String> {
    // 1. Read Windows-side onboarding status
    let db = state.db();
    let windows_config_path = runtime_location::get_claude_mcp_config_path_async(&db).await?;
    let windows_status = read_claude_onboarding_status_from_path(&windows_config_path)?;
    let Some(windows_status) = windows_status else {
        log::info!(
            "Onboarding sync skipped: Windows claude.json has no onboarding status ({})",
            windows_config_path.display()
        );
        return Ok(());
    };

    // 2. Read existing WSL ~/.claude.json
    let wsl_config_path = runtime_location::get_claude_wsl_claude_json_path_async(&db).await;
    let existing_content = sync::read_wsl_file(distro, wsl_config_path.as_str())
        .map_err(|e| format!("{} (distro '{}', {})", e, distro, wsl_config_path))?;

    // 3. Parse, compare and decide. A parse failure returns before any write,
    // so a file the CLI cannot read is never replaced by a half-understood one.
    let action = plan_onboarding_sync(windows_status, &existing_content, distro, &wsl_config_path)?;

    let OnboardingSyncAction::Write(content) = action else {
        return Ok(());
    };

    // 4. Write back to WSL
    sync::write_wsl_file(distro, wsl_config_path.as_str(), &content)?;

    log::info!(
        "Synced onboarding status to WSL: hasCompletedOnboarding={}",
        windows_status
    );

    Ok(())
}

/// Ensure OpenClaw config file exists in WSL.
///
/// Checks if `~/.openclaw/openclaw.json` exists in the target WSL distro.
/// If the file is missing, creates it with an empty JSON object `{}`.
async fn ensure_openclaw_config_in_wsl(state: &SqliteDbState, distro: &str) -> Result<(), String> {
    let db = state.db();
    let config_path = runtime_location::get_openclaw_wsl_target_path_async(&db).await;
    let content = sync::read_wsl_file(distro, config_path.as_str());

    match content {
        Ok(c) if !c.trim().is_empty() => {
            // File exists and has content, nothing to do
            Ok(())
        }
        _ => {
            // File missing or empty – write_wsl_file already does mkdir -p
            sync::write_wsl_file(distro, config_path.as_str(), "{}")?;
            log::info!("Created default OpenClaw config in WSL: {}", config_path);
            Ok(())
        }
    }
}

fn merge_skip_modules(
    skip_modules: Option<&[String]>,
    direct_modules: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut merged = skip_modules.map(|items| items.to_vec()).unwrap_or_default();
    for module in direct_modules {
        if !merged.iter().any(|item| item == module) {
            merged.push(module.clone());
        }
    }
    merged
}

/// Read the Windows-side onboarding status.
///
/// `None` means "this machine has no opinion" — either the file is absent or the
/// field is missing. Callers must not translate that into `false`: the reset
/// action writes an explicit `false`, and that is the only value that should
/// clear the WSL side.
fn read_claude_onboarding_status_from_path(path: &std::path::Path) -> Result<Option<bool>, String> {
    if !path.exists() {
        return Ok(None);
    }

    let content = std::fs::read_to_string(path).map_err(|e| {
        format!(
            "Failed to read Windows claude.json ({}): {}",
            path.display(),
            e
        )
    })?;

    let value: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
        format!(
            "Failed to parse Windows claude.json ({}): {}",
            path.display(),
            e
        )
    })?;

    Ok(value
        .get("hasCompletedOnboarding")
        .and_then(|v| v.as_bool()))
}

/// What an onboarding sync should do to the WSL file.
#[derive(Debug, PartialEq, Eq)]
enum OnboardingSyncAction {
    /// Already consistent, or nothing to do without guessing.
    None,
    /// Replace the WSL file with this serialized content.
    Write(String),
}

/// Decide what to do with the WSL `claude.json` for a known Windows status.
///
/// Kept pure so the semantics can be tested without a WSL distro.
///
/// Only `true` is ever propagated. Windows `false` deliberately does nothing to
/// the WSL side: `false` is a *persisted* state, not a one-shot instruction, so
/// acting on it would delete a WSL onboarding the user completed inside WSL on
/// every single sync (issue #449). The same file feeds `mcpServers`, so a file
/// that cannot be parsed must also never be rewritten.
fn plan_onboarding_sync(
    windows_status: bool,
    existing_content: &str,
    distro: &str,
    wsl_path: &str,
) -> Result<OnboardingSyncAction, String> {
    if !windows_status {
        return Ok(OnboardingSyncAction::None);
    }

    let mut config: serde_json::Value = if existing_content.trim().is_empty() {
        serde_json::json!({})
    } else {
        json5::from_str(existing_content).map_err(|e| {
            format!(
                "Failed to parse WSL claude.json (distro '{}', {}): {}. The file was left untouched.",
                distro, wsl_path, e
            )
        })?
    };

    let obj = config.as_object_mut().ok_or_else(|| {
        format!(
            "WSL claude.json is not a JSON object (distro '{}', {}). The file was left untouched.",
            distro, wsl_path
        )
    })?;

    let wsl_status = obj
        .get("hasCompletedOnboarding")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if wsl_status {
        return Ok(OnboardingSyncAction::None);
    }

    obj.insert(
        "hasCompletedOnboarding".to_string(),
        serde_json::Value::Bool(true),
    );

    let content = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("Failed to serialize config: {}", e))?;
    Ok(OnboardingSyncAction::Write(content))
}

#[cfg(test)]
mod tests {
    use super::{
        codex_config_uses_ai_toolbox_model_catalog, default_file_mappings,
        should_backfill_default_mapping, should_backfill_versioned_mapping,
    };

    #[tokio::test]
    async fn saving_sync_preferences_preserves_latest_skills_warnings() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_wsl_config_record(&state, &super::WSLSyncConfig::default()).unwrap();
        let mut stale_config = super::load_wsl_config(&state).unwrap();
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
        let synced_config = super::load_wsl_config(&state).unwrap();
        stale_config.distro = "Debian".to_string();
        super::save_wsl_config_record(&state, &stale_config).unwrap();

        let reloaded = super::load_wsl_config(&state).unwrap();
        assert_eq!(reloaded.distro, "Debian");
        assert_eq!(reloaded.last_sync_warnings, warnings);
        assert_eq!(reloaded.last_sync_time, synced_config.last_sync_time);
        assert_eq!(reloaded.last_sync_status, "error");
        assert_eq!(
            reloaded.last_sync_error.as_deref(),
            Some("File sync failed")
        );

        // Only a later Skills run can replace or clear its diagnostic snapshot.
        super::update_sync_warnings(&state, &[]).await.unwrap();
        let cleared = super::load_wsl_config(&state).unwrap();
        assert!(cleared.last_sync_warnings.is_empty());
        assert_eq!(cleared.last_sync_status, "error");
        assert_eq!(cleared.distro, "Debian");
    }

    #[test]
    fn patching_skills_sync_filter_roundtrips_and_preserves_diagnostics() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_wsl_config_record(
            &state,
            &[
                ("enabled", serde_json::json!(true)),
                ("distro", serde_json::json!("Ubuntu-22.04")),
                ("last_sync_status", serde_json::json!("success")),
                ("last_sync_warnings", serde_json::json!(["kept warning"])),
            ],
        )
        .unwrap();

        super::update_wsl_skills_sync_filter_record(
            &state,
            true,
            " exclude ",
            &[
                " builtin:ai-toolbox ".to_string(),
                "".to_string(),
                "skill-a".to_string(),
                "skill-a".to_string(),
            ],
        )
        .unwrap();

        let config = super::load_wsl_config(&state).unwrap();
        assert!(config.enabled);
        assert_eq!(config.distro, "Ubuntu-22.04");
        assert_eq!(config.last_sync_status, "success");
        assert_eq!(
            config.last_sync_warnings,
            vec!["kept warning".to_string()]
        );
        assert!(config.skills_sync_filter_enabled);
        assert_eq!(config.skills_sync_mode, "exclude");
        assert_eq!(
            config.skills_sync_ids,
            vec!["builtin:ai-toolbox".to_string(), "skill-a".to_string()]
        );
    }

    #[test]
    fn invalid_skills_sync_filter_mode_is_rejected_without_mutating_record() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_wsl_config_record(
            &state,
            &[
                ("skills_sync_filter_enabled", serde_json::json!(true)),
                ("skills_sync_mode", serde_json::json!("include")),
                ("skills_sync_ids", serde_json::json!(["skill-a"])),
            ],
        )
        .unwrap();

        let error = super::update_wsl_skills_sync_filter_record(
            &state,
            false,
            "bogus",
            &["skill-b".to_string()],
        )
        .expect_err("invalid mode must be rejected");
        assert!(error.contains("bogus"));

        let config = super::load_wsl_config(&state).unwrap();
        assert!(config.skills_sync_filter_enabled);
        assert_eq!(config.skills_sync_mode, "include");
        assert_eq!(config.skills_sync_ids, vec!["skill-a".to_string()]);
    }

    #[test]
    fn saving_wsl_config_does_not_overwrite_skills_sync_filter() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_wsl_config_record(&state, &super::WSLSyncConfig::default()).unwrap();
        super::update_wsl_skills_sync_filter_record(
            &state,
            true,
            "exclude",
            &["builtin:ai-toolbox".to_string()],
        )
        .unwrap();

        let stale_config = super::WSLSyncConfig {
            enabled: true,
            distro: "Debian".to_string(),
            skills_sync_filter_enabled: false,
            skills_sync_mode: "all".to_string(),
            skills_sync_ids: vec![],
            ..super::WSLSyncConfig::default()
        };
        super::save_wsl_config_record(&state, &stale_config).unwrap();

        let config = super::load_wsl_config(&state).unwrap();
        assert!(config.enabled);
        assert_eq!(config.distro, "Debian");
        assert!(config.skills_sync_filter_enabled);
        assert_eq!(config.skills_sync_mode, "exclude");
        assert_eq!(
            config.skills_sync_ids,
            vec!["builtin:ai-toolbox".to_string()]
        );
    }

    #[test]
    fn patching_mcp_sync_filter_roundtrips_and_preserves_diagnostics_and_skills_filter() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_wsl_config_record(
            &state,
            &[
                ("enabled", serde_json::json!(true)),
                ("distro", serde_json::json!("Ubuntu-22.04")),
                ("last_sync_status", serde_json::json!("success")),
                ("last_sync_warnings", serde_json::json!(["kept warning"])),
                ("skills_sync_filter_enabled", serde_json::json!(true)),
                ("skills_sync_mode", serde_json::json!("exclude")),
                ("skills_sync_ids", serde_json::json!(["skill-a"])),
            ],
        )
        .unwrap();

        super::update_wsl_mcp_sync_filter_record(
            &state,
            " exclude ",
            &[
                " server-a ".to_string(),
                "".to_string(),
                "server-b".to_string(),
                "server-b".to_string(),
            ],
        )
        .unwrap();

        let config = super::load_wsl_config(&state).unwrap();
        assert!(config.enabled);
        assert_eq!(config.distro, "Ubuntu-22.04");
        assert_eq!(config.last_sync_status, "success");
        assert_eq!(
            config.last_sync_warnings,
            vec!["kept warning".to_string()]
        );
        assert!(config.skills_sync_filter_enabled);
        assert_eq!(config.skills_sync_mode, "exclude");
        assert_eq!(config.skills_sync_ids, vec!["skill-a".to_string()]);
        assert_eq!(config.mcp_sync_mode, "exclude");
        assert_eq!(
            config.mcp_sync_ids,
            vec!["server-a".to_string(), "server-b".to_string()]
        );
    }

    #[test]
    fn invalid_mcp_sync_filter_mode_is_rejected_without_mutating_record() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::patch_wsl_config_record(
            &state,
            &[
                ("mcp_sync_mode", serde_json::json!("include")),
                ("mcp_sync_ids", serde_json::json!(["server-a"])),
            ],
        )
        .unwrap();

        let error = super::update_wsl_mcp_sync_filter_record(
            &state,
            "bogus",
            &["server-b".to_string()],
        )
        .expect_err("invalid mode must be rejected");
        assert!(error.contains("bogus"));

        let config = super::load_wsl_config(&state).unwrap();
        assert_eq!(config.mcp_sync_mode, "include");
        assert_eq!(config.mcp_sync_ids, vec!["server-a".to_string()]);
    }

    #[test]
    fn saving_wsl_config_does_not_overwrite_mcp_sync_filter() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_wsl_config_record(&state, &super::WSLSyncConfig::default()).unwrap();
        super::update_wsl_mcp_sync_filter_record(
            &state,
            "exclude",
            &["server-a".to_string()],
        )
        .unwrap();

        let stale_config = super::WSLSyncConfig {
            enabled: true,
            distro: "Debian".to_string(),
            mcp_sync_mode: "all".to_string(),
            mcp_sync_ids: vec![],
            ..super::WSLSyncConfig::default()
        };
        super::save_wsl_config_record(&state, &stale_config).unwrap();

        let config = super::load_wsl_config(&state).unwrap();
        assert!(config.enabled);
        assert_eq!(config.distro, "Debian");
        assert_eq!(config.mcp_sync_mode, "exclude");
        assert_eq!(config.mcp_sync_ids, vec!["server-a".to_string()]);
    }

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
        let config = super::load_wsl_config(&state).unwrap();
        assert_eq!(config.last_sync_warnings, ["warning-31"]);
        assert_eq!(config.last_sync_error.as_deref(), Some("error-31"));
    }

    #[test]
    fn pi_mcp_default_mapping_is_regular_file() {
        let mapping = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "pi-mcp")
            .expect("pi-mcp default mapping exists");

        assert_eq!(mapping.module, "pi");
        assert_eq!(mapping.windows_path, "~/.pi/agent/mcp.json");
        assert_eq!(mapping.wsl_path, "~/.pi/agent/mcp.json");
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
        assert_eq!(mapping.windows_path, "~/.omp/agent/agents");
        assert_eq!(mapping.wsl_path, "~/.omp/agent/agents");
    }

    #[test]
    fn omp_agents_dir_mapping_does_not_shadow_the_prompt_mapping() {
        // `omp-agents` 是 AGENTS.md(全局提示词),和 agents 目录是两条不同映射。
        let prompt = default_file_mappings()
            .into_iter()
            .find(|mapping| mapping.id == "omp-agents")
            .expect("omp-agents default mapping exists");
        assert!(!prompt.is_directory);
        assert_eq!(prompt.windows_path, "~/.omp/agent/AGENTS.md");
    }

    #[test]
    fn defaults_backfill_v17_only_adds_omp_agents_dir_for_existing_v16_users() {
        let ids = ["omp-agents-dir"];
        assert!(should_backfill_versioned_mapping(
            16,
            17,
            "omp-agents-dir",
            &ids
        ));
        assert!(!should_backfill_versioned_mapping(
            16,
            17,
            "omp-config",
            &ids
        ));
        assert!(!should_backfill_versioned_mapping(
            17,
            17,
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
    fn defaults_backfill_v16_only_adds_kimi_mappings_for_existing_v15_users() {
        let kimi_ids = [
            "kimi-config",
            "kimi-prompt",
            "kimi-credentials",
            "kimi-plugins",
        ];
        for mapping_id in kimi_ids {
            assert!(should_backfill_versioned_mapping(
                15, 16, mapping_id, &kimi_ids,
            ));
        }
        assert!(!should_backfill_versioned_mapping(
            15,
            16,
            "grok-config",
            &kimi_ids,
        ));
        assert!(!should_backfill_versioned_mapping(
            16,
            16,
            "kimi-config",
            &kimi_ids,
        ));
    }

    #[test]
    fn defaults_backfill_v20_only_adds_omo_native_mappings_for_existing_v19_users() {
        let omo_native_ids = [
            "omo-native-config",
            "omo-native-models",
            "omo-native-mcp",
            "omo-native-auth",
        ];
        for mapping_id in omo_native_ids {
            assert!(should_backfill_versioned_mapping(
                19,
                20,
                mapping_id,
                &omo_native_ids,
            ));
        }
        // The unified omo.jsonc is owned by the opencode module; the Native
        // module must not also claim it, or the two would overwrite each other.
        assert!(!should_backfill_versioned_mapping(
            19,
            20,
            "opencode-oh-my",
            &omo_native_ids,
        ));
        assert!(!should_backfill_versioned_mapping(
            20,
            20,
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
                .all(|mapping| !mapping.windows_path.contains("omo.jsonc")),
            "the shared ~/.omo/omo.jsonc belongs to the opencode module"
        );
        let settings = mappings
            .iter()
            .find(|mapping| mapping.id == "omo-native-config")
            .expect("OmO settings mapping exists");
        assert_eq!(settings.module, "omo_native");
        assert_eq!(settings.windows_path, "~/.omo/agent/settings.json");
        assert_eq!(settings.wsl_path, "~/.omo/agent/settings.json");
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
        assert_eq!(mapping.windows_path, "~/.config/opencode/agents");
        assert_eq!(mapping.wsl_path, "~/.config/opencode/agents");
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

    // ------------------------------------------------------------------
    // Onboarding sync semantics (issue #449)
    // ------------------------------------------------------------------

    #[test]
    fn missing_windows_claude_json_means_no_opinion_not_false() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let missing = dir.path().join(".claude.json");

        assert_eq!(
            super::read_claude_onboarding_status_from_path(&missing).unwrap(),
            None
        );
    }

    #[test]
    fn missing_onboarding_field_means_no_opinion_not_false() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join(".claude.json");
        std::fs::write(&path, r#"{"numStartups": 3}"#).expect("write windows claude.json");

        assert_eq!(
            super::read_claude_onboarding_status_from_path(&path).unwrap(),
            None
        );
    }

    #[test]
    fn explicit_false_is_read_as_a_reset_request() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join(".claude.json");
        std::fs::write(&path, r#"{"hasCompletedOnboarding": false}"#)
            .expect("write windows claude.json");

        assert_eq!(
            super::read_claude_onboarding_status_from_path(&path).unwrap(),
            Some(false)
        );
    }

    #[test]
    fn identical_onboarding_state_does_not_rewrite_the_wsl_file() {
        for (windows_status, wsl_field) in [
            (true, "\"hasCompletedOnboarding\": true"),
            (false, "\"numStartups\": 1"),
        ] {
            let existing = format!("{{ {} }}", wsl_field);
            assert_eq!(
                super::plan_onboarding_sync(windows_status, &existing, "Ubuntu", "~/.claude.json")
                    .unwrap(),
                super::OnboardingSyncAction::None
            );
        }
    }

    #[test]
    fn syncing_true_adds_only_the_onboarding_field() {
        let action = super::plan_onboarding_sync(
            true,
            r#"{"numStartups": 4, "projects": {"/home/u": {}}}"#,
            "Ubuntu",
            "~/.claude.json",
        )
        .unwrap();

        let super::OnboardingSyncAction::Write(content) = action else {
            panic!("expected a write");
        };
        let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["hasCompletedOnboarding"], serde_json::json!(true));
        // Runtime-owned fields survive the rewrite.
        assert_eq!(parsed["numStartups"], serde_json::json!(4));
        assert!(parsed["projects"]["/home/u"].is_object());
    }

    #[tokio::test]
    async fn partial_runs_merge_warnings_instead_of_clearing_each_other() {
        let state = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        super::save_wsl_config_record(&state, &super::WSLSyncConfig::default()).unwrap();

        // A full run reports both chains.
        super::update_sync_warnings(
            &state,
            &["skills warning".to_string(), "mcp warning".to_string()],
        )
        .await
        .unwrap();
        assert_eq!(
            super::load_wsl_config(&state).unwrap().last_sync_warnings,
            vec!["skills warning".to_string(), "mcp warning".to_string()]
        );

        // A clean skills-only run must not erase the MCP diagnostic.
        super::merge_sync_warnings(&state, &[]).await.unwrap();
        assert_eq!(
            super::load_wsl_config(&state).unwrap().last_sync_warnings,
            vec!["skills warning".to_string(), "mcp warning".to_string()]
        );

        // A skills-only run adds its own without dropping the other chain's.
        super::merge_sync_warnings(&state, &["new skills warning".to_string()])
            .await
            .unwrap();
        assert_eq!(
            super::load_wsl_config(&state).unwrap().last_sync_warnings,
            vec![
                "skills warning".to_string(),
                "mcp warning".to_string(),
                "new skills warning".to_string()
            ]
        );

        // Repeating the same warning does not duplicate it.
        super::merge_sync_warnings(&state, &["mcp warning".to_string()])
            .await
            .unwrap();
        assert_eq!(
            super::load_wsl_config(&state).unwrap().last_sync_warnings.len(),
            3
        );
    }

    #[test]
    fn windows_false_never_touches_the_wsl_side() {
        // Issue #449 regression: `false` is a persisted Windows state, so acting
        // on it would delete a WSL onboarding the user completed inside WSL on
        // every sync. Only `true` is mirrored.
        for existing in [
            r#"{"hasCompletedOnboarding": true, "numStartups": 4}"#,
            r#"{"numStartups": 4}"#,
            "",
        ] {
            assert_eq!(
                super::plan_onboarding_sync(false, existing, "Ubuntu", "~/.claude.json").unwrap(),
                super::OnboardingSyncAction::None,
                "windows=false must not rewrite the WSL file (existing: {existing})"
            );
        }
    }

    #[test]
    fn windows_false_does_not_even_read_a_corrupted_file() {
        // Nothing to do means no parse at all, so a broken WSL file cannot turn
        // a reset into a sync warning either.
        assert_eq!(
            super::plan_onboarding_sync(false, "{ not json", "Ubuntu", "~/.claude.json").unwrap(),
            super::OnboardingSyncAction::None
        );
    }

    #[test]
    fn trailing_garbage_fails_with_distro_and_path_and_writes_nothing() {
        // The shape from issue #449: a valid object followed by leftover bytes.
        let corrupted = "{\n  \"numStartups\": 1\n}\n2, {\"partial\": true}\n";
        let error = super::plan_onboarding_sync(true, corrupted, "Ubuntu-24.04", "~/.claude.json")
            .expect_err("corrupted claude.json must not be repaired silently");

        assert!(error.contains("Ubuntu-24.04"), "error: {error}");
        assert!(error.contains("~/.claude.json"), "error: {error}");
        assert!(error.contains("left untouched"), "error: {error}");
    }

    #[test]
    fn non_object_top_level_is_reported_without_a_write() {
        let error = super::plan_onboarding_sync(true, "[1, 2, 3]", "Debian", "~/.claude.json")
            .expect_err("array top level must not be rewritten");

        assert!(error.contains("not a JSON object"), "error: {error}");
        assert!(error.contains("Debian"), "error: {error}");
    }

    /// The sync lock must actually serialize overlapping runs: without it two
    /// `do_full_sync` calls rewrite the same WSL configs and the later one drops
    /// the earlier one's update.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn sync_lock_serializes_overlapping_runs() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        // Local state, so another test in this binary cannot reset the counters.
        let concurrent = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let concurrent = Arc::clone(&concurrent);
                let max_concurrent = Arc::clone(&max_concurrent);
                tokio::spawn(async move {
                    let _guard = super::super::sync_lock::acquire().await;
                    let now = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
                    max_concurrent.fetch_max(now, Ordering::SeqCst);
                    // Yield and sleep while holding the guard: if the lock did
                    // not serialize, the other tasks would enter here and the
                    // recorded maximum would climb above one.
                    tokio::task::yield_now().await;
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    concurrent.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();

        for handle in handles {
            handle.await.expect("sync task must not panic or deadlock");
        }

        assert_eq!(
            max_concurrent.load(Ordering::SeqCst),
            1,
            "sync runs overlapped; the process-wide lock is not serializing them"
        );
    }
}
