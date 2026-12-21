use chrono::Local;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

use super::adapter;
use super::plugin_cli;
use super::plugin_state;
use super::plugin_types::{
    ClaudeMarketplaceAddInput, ClaudeMarketplaceAutoUpdateInput, ClaudeMarketplaceRemoveInput,
    ClaudeMarketplaceUpdateInput, ClaudePluginActionInput, ClaudePluginBulkActionInput,
    ClaudePluginBulkActionResult,
};
use super::settings_merge;
use super::settings_merge::KNOWN_ENV_FIELDS;
use super::types::*;
use crate::coding::all_api_hub;
use crate::coding::db_id::db_new_id;
use crate::coding::prompt_file::{read_prompt_content_file, write_prompt_content_file};
use crate::coding::proxy_gateway::{
    cli_proxy, paths::ProxyGatewayPaths, provider_protocol, self_loop, types::GatewayCliKey,
};
use crate::coding::runtime_location;
use crate::coding::skills::commands::resync_all_skills_if_tool_path_changed;
use crate::db::helpers::{
    db_delete, db_get, db_list, db_max_i64, db_put, db_update_applied_status,
};
use crate::db::schema::{Cli, CliConfigKind, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec};
use crate::db::SqliteDbState;
use crate::host::Emitter;

fn claude_gateway_takeover_active<R: crate::host::Runtime>(_app: &crate::host::AppHandle<R>) -> bool {
    let paths = ProxyGatewayPaths::new(crate::app_paths::resolved_data_dir());
    cli_proxy::provider_switch_locked_by_manifest(&paths, GatewayCliKey::Claude)
}

fn ensure_claude_gateway_direct<R: crate::host::Runtime>(
    app: &crate::host::AppHandle<R>,
) -> Result<(), String> {
    if claude_gateway_takeover_active(app) {
        return Err(
            "当前 Claude Code 已由网关接管，请通过网关代理切换入口切换渠道，或先恢复直连"
                .to_string(),
        );
    }
    Ok(())
}

fn ensure_claude_provider_native_for_direct<R: crate::host::Runtime>(
    db: &SqliteDbState,
    app: Option<&crate::host::AppHandle<R>>,
    provider_id: &str,
) -> Result<(), String> {
    let Some(provider) = get_claude_provider_from_sqlite(db, provider_id)? else {
        return Ok(());
    };
    let gateway_addrs = self_loop::configured_and_active_gateway_addrs(db, app);
    if provider_protocol::provider_needs_gateway_proxy_with_addrs(
        GatewayCliKey::Claude,
        &provider.category,
        provider.meta.as_ref(),
        &provider.settings_config,
        &gateway_addrs,
    ) {
        return Err(
            "该渠道协议不是 Claude Code 原生协议，请先开启网关后使用“应用并代理”".to_string(),
        );
    }
    Ok(())
}

fn get_home_dir() -> Result<PathBuf, String> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .map_err(|_| "Failed to get home directory".to_string())
}

pub fn get_claude_default_root_dir() -> Result<PathBuf, String> {
    Ok(get_home_dir()?.join(".claude"))
}

/// Claude Code's root directory when no database is available.
///
/// The resolution order (env → shell config → default) lives in
/// `runtime_location::resolve_claude_root_dir_without_db`; this is the
/// `Result`-shaped alias the backup restore path and the plugin helpers call.
pub(crate) fn get_claude_root_dir_without_db() -> Result<PathBuf, String> {
    Ok(runtime_location::resolve_claude_root_dir_without_db())
}

async fn get_claude_custom_root_dir_async(db: &crate::db::SqliteDbState) -> Option<PathBuf> {
    if let Ok(Some(config)) = get_claude_common_from_sqlite(db) {
        return config
            .root_dir
            .filter(|dir| !dir.trim().is_empty())
            .map(PathBuf::from);
    }
    None
}

pub fn get_claude_root_dir_from_db(db: &crate::db::SqliteDbState) -> Result<PathBuf, String> {
    Ok(runtime_location::get_claude_runtime_location_sync(db)?.host_path)
}

async fn get_claude_root_dir_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<PathBuf, String> {
    Ok(runtime_location::get_claude_runtime_location_async(db)
        .await?
        .host_path)
}

fn resolve_local_provider_meta(
    provider_input: Option<&ClaudeCodeProviderInput>,
    base_meta: Option<Value>,
) -> Option<Value> {
    provider_input
        .and_then(|provider| provider.meta.clone())
        .or(base_meta)
}

pub fn get_claude_root_path_info_from_db(
    db: &crate::db::SqliteDbState,
) -> Result<ConfigPathInfo, String> {
    let location = runtime_location::get_claude_runtime_location_sync(db)?;
    Ok(ConfigPathInfo {
        path: location.host_path.to_string_lossy().to_string(),
        source: location.source,
    })
}

async fn get_claude_root_path_info_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<ConfigPathInfo, String> {
    let location = runtime_location::get_claude_runtime_location_async(db).await?;
    Ok(ConfigPathInfo {
        path: location.host_path.to_string_lossy().to_string(),
        source: location.source,
    })
}

fn get_claude_prompt_file_path_from_root(root_dir: &Path) -> PathBuf {
    root_dir.join("CLAUDE.md")
}

fn get_claude_prompt_file_path() -> Result<std::path::PathBuf, String> {
    let root_dir = get_claude_root_dir_without_db()?;
    Ok(get_claude_prompt_file_path_from_root(&root_dir))
}

async fn get_claude_prompt_file_path_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<std::path::PathBuf, String> {
    let root_dir = get_claude_root_dir_from_db_async(db).await?;
    Ok(get_claude_prompt_file_path_from_root(&root_dir))
}

/// `settings.json` under the resolved root.
///
/// The path comes from `runtime_location::get_claude_settings_path_async` — the
/// same derivation `runtime_location` uses for every other Claude Code file.
/// This wrapper only exists to keep the `*_from_db_async` naming the callers use.
async fn get_claude_settings_path_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<PathBuf, String> {
    runtime_location::get_claude_settings_path_async(db).await
}

async fn get_claude_plugin_config_path_from_db_async(
    db: &crate::db::SqliteDbState,
) -> Result<PathBuf, String> {
    runtime_location::get_claude_plugin_config_path_async(db).await
}

async fn read_current_claude_settings_value_async(
    db: &crate::db::SqliteDbState,
) -> Result<Option<Value>, String> {
    let settings_path = get_claude_settings_path_from_db_async(db).await?;
    if !settings_path.exists() {
        return Ok(None);
    }

    let raw_content = fs::read_to_string(&settings_path)
        .map_err(|error| format!("Failed to read settings file: {}", error))?;
    let parsed_value = serde_json::from_str::<Value>(&raw_content)
        .map_err(|error| format!("Failed to parse settings file: {}", error))?;
    Ok(Some(parsed_value))
}

/// Timed read of settings.json for disk-backed common-config fallbacks
/// (extract, get-when-DB-empty, save-local base_common). WSL UNC can block forever without this.
async fn read_current_claude_settings_value_with_timeout(
    db: &crate::db::SqliteDbState,
) -> Result<Option<Value>, String> {
    let settings_path = get_claude_settings_path_from_db_async(db).await?;
    let Some(raw_content) = crate::coding::file_io::read_optional_text_file_with_timeout(
        settings_path,
        "Claude settings.json",
    )
    .await?
    else {
        return Ok(None);
    };
    let parsed_value = serde_json::from_str::<Value>(&raw_content)
        .map_err(|error| format!("Failed to parse settings file: {}", error))?;
    Ok(Some(parsed_value))
}

async fn write_claude_settings_value_async(
    db: &crate::db::SqliteDbState,
    settings_value: &Value,
) -> Result<(), String> {
    let settings_path = get_claude_settings_path_from_db_async(db).await?;
    if let Some(parent_dir) = settings_path.parent() {
        if !parent_dir.exists() {
            fs::create_dir_all(parent_dir)
                .map_err(|error| format!("Failed to create Claude config directory: {}", error))?;
        }
    }

    let serialized = serde_json::to_string_pretty(settings_value)
        .map_err(|error| format!("Failed to serialize settings: {}", error))?;
    fs::write(&settings_path, format!("{serialized}\n"))
        .map_err(|error| format!("Failed to write settings file: {}", error))
}

async fn load_temp_provider_from_file_with_db(
    db: &crate::db::SqliteDbState,
) -> Result<ClaudeCodeProvider, String> {
    let settings_value = read_current_claude_settings_value_async(db)
        .await?
        .ok_or_else(|| "No settings file found".to_string())?;
    let stored_common_config = load_stored_claude_common_config_value(db).await?;
    let provider_settings = settings_merge::extract_provider_settings_for_storage(
        &settings_value,
        stored_common_config.as_ref(),
        &KNOWN_ENV_FIELDS,
    )?;

    let env_object = provider_settings
        .as_object()
        .and_then(|object| object.get("env"))
        .and_then(|value| value.as_object())
        .cloned()
        .unwrap_or_default();
    if env_object.is_empty() {
        return Err("No provider env section in settings".to_string());
    }

    let inferred_category = infer_claude_provider_category_from_settings(&provider_settings);
    if !is_third_party_claude_provider_settings(&provider_settings) {
        return Err("No third-party local config found".to_string());
    }

    let now = Local::now().to_rfc3339();
    Ok(ClaudeCodeProvider {
        id: crate::coding::local_bridge::LOCAL_CONFIG_ID.to_string(),
        name: "default".to_string(),
        category: inferred_category,
        settings_config: serde_json::to_string(&provider_settings)
            .map_err(|error| format!("Failed to serialize provider settings: {}", error))?,
        extra_settings_config: "{}".to_string(),
        extra_settings_merge_strategy: ClaudeSettingsMergeStrategy::default(),
        source_provider_id: None,
        website_url: None,
        notes: None,
        icon: None,
        icon_color: None,
        sort_index: Some(0),
        meta: None,
        is_applied: true,
        is_disabled: false,
        created_at: now.clone(),
        updated_at: now,
    })
}

fn infer_claude_provider_category_from_settings(provider_settings: &Value) -> String {
    let provider_env = provider_settings
        .as_object()
        .and_then(|object| object.get("env"))
        .and_then(|value| value.as_object());

    let has_base_url = provider_env
        .and_then(|env| env.get("ANTHROPIC_BASE_URL"))
        .and_then(|value| value.as_str())
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);

    let has_managed_auth = provider_env
        .map(|env| {
            ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
                .iter()
                .any(|field_key| {
                    env.get(*field_key)
                        .and_then(|value| value.as_str())
                        .map(|value| !value.trim().is_empty())
                        .unwrap_or(false)
                })
        })
        .unwrap_or(false);

    if !has_base_url && !has_managed_auth {
        "official".to_string()
    } else {
        "custom".to_string()
    }
}

fn is_third_party_claude_provider_settings(provider_settings: &Value) -> bool {
    infer_claude_provider_category_from_settings(provider_settings) != "official"
}

async fn load_temp_common_config_from_file_with_db(
    db: &crate::db::SqliteDbState,
) -> Result<ClaudeCommonConfig, String> {
    let settings_value = read_current_claude_settings_value_with_timeout(db)
        .await?
        .ok_or_else(|| "No settings file found".to_string())?;

    let (_, common_settings) = settings_merge::split_settings_into_provider_and_common(
        &settings_value,
        &KNOWN_ENV_FIELDS,
    )?;
    let now = Local::now().to_rfc3339();
    Ok(ClaudeCommonConfig {
        config: serde_json::to_string(&common_settings)
            .map_err(|error| format!("Failed to serialize common config: {}", error))?,
        root_dir: get_claude_custom_root_dir_async(db)
            .await
            .map(|path| path.to_string_lossy().to_string()),
        updated_at: now,
    })
}

async fn load_stored_claude_common_config_value(
    db: &crate::db::SqliteDbState,
) -> Result<Option<Value>, String> {
    get_claude_common_from_sqlite(db)?
        .map(|config| {
            serde_json::from_str::<Value>(&config.config)
                .map_err(|e| format!("Failed to parse common config: {}", e))
        })
        .transpose()
}

fn parse_optional_common_config_value(
    raw_common_config: Option<&str>,
) -> Result<Option<Value>, String> {
    match raw_common_config {
        Some(raw_config) => {
            let parsed = serde_json::from_str::<Value>(raw_config)
                .map_err(|e| format!("Failed to parse common config: {}", e))?;
            Ok(Some(parsed))
        }
        None => Ok(None),
    }
}

fn normalize_extra_settings_config_for_storage(
    category: &str,
    raw_extra_settings_config: Option<&str>,
) -> Result<String, String> {
    if category == "official" {
        return Ok("{}".to_string());
    }

    let raw_config = raw_extra_settings_config.unwrap_or("{}");
    let parsed = settings_merge::parse_json_object(raw_config).map(Value::Object)?;
    serde_json::to_string(&parsed)
        .map_err(|e| format!("Failed to serialize extra settings config: {}", e))
}

fn normalize_extra_settings_merge_strategy_for_storage(
    category: &str,
    strategy: Option<ClaudeSettingsMergeStrategy>,
) -> ClaudeSettingsMergeStrategy {
    if category == "official" {
        ClaudeSettingsMergeStrategy::default()
    } else {
        strategy.unwrap_or_default()
    }
}

fn parse_extra_settings_config_value(provider: &ClaudeCodeProvider) -> Result<Value, String> {
    if provider.category == "official" {
        return Ok(Value::Object(serde_json::Map::new()));
    }

    Ok(Value::Object(settings_merge::parse_json_object(
        &provider.extra_settings_config,
    )?))
}

#[derive(Debug, Clone)]
struct AppliedProviderMergeContext {
    extra_settings_config: Value,
    merge_strategy: ClaudeSettingsMergeStrategy,
}

async fn load_applied_provider_merge_context(
    db: &crate::db::SqliteDbState,
) -> Result<Option<AppliedProviderMergeContext>, String> {
    let applied = list_claude_providers_from_sqlite(db)?
        .into_iter()
        .find(|provider| provider.is_applied);
    applied
        .map(|provider| {
            Ok(AppliedProviderMergeContext {
                extra_settings_config: parse_extra_settings_config_value(&provider)?,
                merge_strategy: provider.extra_settings_merge_strategy,
            })
        })
        .transpose()
}

async fn normalize_provider_settings_for_storage(
    db: &crate::db::SqliteDbState,
    raw_settings_config: &str,
    common_config_override: Option<&Value>,
) -> Result<String, String> {
    let parsed_settings = serde_json::from_str::<Value>(raw_settings_config)
        .map_err(|e| format!("Failed to parse provider config: {}", e))?;

    let effective_common_config = match common_config_override {
        Some(value) => Some(value.clone()),
        None => load_stored_claude_common_config_value(db).await?,
    };

    let normalized_settings = settings_merge::extract_provider_settings_for_storage(
        &parsed_settings,
        effective_common_config.as_ref(),
        &KNOWN_ENV_FIELDS,
    )?;

    serde_json::to_string(&normalized_settings)
        .map_err(|e| format!("Failed to serialize normalized provider config: {}", e))
}

async fn get_local_prompt_config(
    db: Option<&crate::db::SqliteDbState>,
) -> Result<Option<ClaudePromptConfig>, String> {
    let prompt_path = if let Some(db) = db {
        get_claude_prompt_file_path_from_db_async(db).await?
    } else {
        get_claude_prompt_file_path()?
    };
    let Some(prompt_content) = read_prompt_content_file(&prompt_path, "Claude Code")? else {
        return Ok(None);
    };

    let now = Local::now().to_rfc3339();
    Ok(Some(ClaudePromptConfig {
        id: crate::coding::local_bridge::LOCAL_CONFIG_ID.to_string(),
        name: "default".to_string(),
        content: prompt_content,
        is_applied: true,
        sort_index: None,
        created_at: Some(now.clone()),
        updated_at: Some(now),
    }))
}

async fn write_prompt_content_to_file(
    db: Option<&crate::db::SqliteDbState>,
    prompt_content: Option<&str>,
) -> Result<(), String> {
    let prompt_path = if let Some(db) = db {
        get_claude_prompt_file_path_from_db_async(db).await?
    } else {
        get_claude_prompt_file_path()?
    };
    write_prompt_content_file(&prompt_path, prompt_content, "Claude Code")
}

fn emit_prompt_sync_requests<R: crate::host::Runtime>(_app: &crate::host::AppHandle<R>) {
    #[cfg(target_os = "windows")]
    let _ = _app.emit("wsl-sync-request-claude", ());
}

fn claude_provider_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::single(OrderField::json_integer(
        "sort_index",
        OrderDirection::Asc,
    )?))
}

fn claude_prompt_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

pub(crate) fn list_claude_providers_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Vec<ClaudeCodeProvider>, String> {
    let order = claude_provider_order()?;
    sqlite_state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::CliProvider(Cli::Claude), Some(&order))?
            .into_iter()
            .map(adapter::from_db_value_provider)
            .collect())
    })
}

pub(crate) fn get_claude_provider_from_sqlite(
    sqlite_state: &SqliteDbState,
    provider_id: &str,
) -> Result<Option<ClaudeCodeProvider>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(
            db_get(conn, DbTable::CliProvider(Cli::Claude), provider_id)?
                .map(adapter::from_db_value_provider),
        )
    })
}

fn put_claude_provider_to_sqlite(
    sqlite_state: &SqliteDbState,
    provider_id: &str,
    content: &ClaudeCodeProviderContent,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliProvider(Cli::Claude),
            provider_id,
            &adapter::to_db_value_provider(content),
        )
    })
}

fn delete_claude_provider_from_sqlite(
    sqlite_state: &SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| db_delete(conn, DbTable::CliProvider(Cli::Claude), provider_id).map(|_| ()))
}

fn list_claude_prompts_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Vec<ClaudePromptConfig>, String> {
    let order = claude_prompt_order()?;
    sqlite_state.with_conn(|conn| {
        Ok(db_list(conn, DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt), Some(&order))?
            .into_iter()
            .map(adapter::from_db_value_prompt)
            .collect())
    })
}

fn get_claude_prompt_from_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
) -> Result<Option<ClaudePromptConfig>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(
            db_get(conn, DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt), config_id)?
                .map(adapter::from_db_value_prompt),
        )
    })
}

fn put_claude_prompt_to_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
    content: &ClaudePromptConfigContent,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt),
            config_id,
            &adapter::to_db_value_prompt(content),
        )
    })
}

fn delete_claude_prompt_from_sqlite(
    sqlite_state: &SqliteDbState,
    config_id: &str,
) -> Result<(), String> {
    sqlite_state
        .with_conn(|conn| db_delete(conn, DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt), config_id).map(|_| ()))
}

fn get_claude_common_from_sqlite(
    sqlite_state: &SqliteDbState,
) -> Result<Option<ClaudeCommonConfig>, String> {
    sqlite_state.with_conn(|conn| {
        Ok(db_get(conn, DbTable::CliConfig(Cli::Claude, CliConfigKind::Common), "common")?.map(adapter::from_db_value_common))
    })
}

fn put_claude_common_to_sqlite(
    sqlite_state: &SqliteDbState,
    config: &str,
    root_dir: Option<&str>,
) -> Result<(), String> {
    sqlite_state.with_conn(|conn| {
        db_put(
            conn,
            DbTable::CliConfig(Cli::Claude, CliConfigKind::Common),
            "common",
            &adapter::to_db_value_common(config, root_dir),
        )
    })
}

// ============================================================================
// Claude Code Provider Commands
// ============================================================================

/// List all Claude Code providers ordered by sort_index
#[ai_toolbox_rpc_macros::command]
pub async fn list_claude_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<ClaudeCodeProvider>, String> {
    let db = state.db();
    let records = list_claude_providers_from_sqlite(db)?;
    if records.is_empty() {
        if let Ok(temp_provider) = load_temp_provider_from_file_with_db(db).await {
            return Ok(vec![temp_provider]);
        }
    }
    Ok(records)
}

/// Load a temporary provider from settings.json without writing to database
/// This is used when the database is empty and we want to show the local config
/// Create a new Claude Code provider
#[ai_toolbox_rpc_macros::command]
pub async fn create_claude_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider: ClaudeCodeProviderInput,
) -> Result<ClaudeCodeProvider, String> {
    create_claude_provider_inner(&state, &app, provider).await
}

/// Pure async core of `create_claude_provider`, callable in-process (e.g. from
/// the deep-link import path) without a `crate::host::State` wrapper.
pub async fn create_claude_provider_inner<R: crate::host::Runtime>(
    state: &SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider: ClaudeCodeProviderInput,
) -> Result<ClaudeCodeProvider, String> {
    let db = state.db();
    let normalized_settings_config =
        normalize_provider_settings_for_storage(&db, &provider.settings_config, None).await?;
    crate::coding::proxy_gateway::self_loop::ensure_cli_provider_not_gateway_self_loop(
        state,
        Some(app),
        crate::coding::proxy_gateway::types::GatewayCliKey::Claude,
        &provider.category,
        &normalized_settings_config,
        provider.meta.as_ref(),
    )?;
    let extra_settings_config = normalize_extra_settings_config_for_storage(
        &provider.category,
        provider.extra_settings_config.as_deref(),
    )?;
    let extra_settings_merge_strategy = normalize_extra_settings_merge_strategy_for_storage(
        &provider.category,
        provider.extra_settings_merge_strategy,
    );

    let now = Local::now().to_rfc3339();
    let content = ClaudeCodeProviderContent {
        name: provider.name,
        category: provider.category,
        settings_config: normalized_settings_config,
        extra_settings_config,
        extra_settings_merge_strategy,
        source_provider_id: provider.source_provider_id,
        website_url: provider.website_url,
        notes: provider.notes,
        icon: provider.icon,
        icon_color: provider.icon_color,
        sort_index: provider.sort_index,
        meta: provider.meta,
        is_applied: false,
        is_disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    let json_data = adapter::to_db_value_provider(&content);

    let provider_id = db_new_id();
    put_claude_provider_to_sqlite(db, &provider_id, &content)?;

    // Notify to refresh tray menu
    let _ = app.emit("config-changed", "window");

    Ok(adapter::from_db_value_provider({
        let mut value = json_data;
        if let Some(object) = value.as_object_mut() {
            object.insert("id".to_string(), Value::String(provider_id));
        }
        value
    }))
}

/// Update an existing Claude Code provider
#[ai_toolbox_rpc_macros::command]
pub async fn update_claude_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider: ClaudeCodeProvider,
) -> Result<ClaudeCodeProvider, String> {
    let db = state.db();
    let normalized_settings_config =
        normalize_provider_settings_for_storage(&db, &provider.settings_config, None).await?;
    crate::coding::proxy_gateway::self_loop::ensure_cli_provider_not_gateway_self_loop(
        &state,
        Some(&app),
        crate::coding::proxy_gateway::types::GatewayCliKey::Claude,
        &provider.category,
        &normalized_settings_config,
        provider.meta.as_ref(),
    )?;
    let extra_settings_config = normalize_extra_settings_config_for_storage(
        &provider.category,
        Some(&provider.extra_settings_config),
    )?;
    let extra_settings_merge_strategy = normalize_extra_settings_merge_strategy_for_storage(
        &provider.category,
        Some(provider.extra_settings_merge_strategy),
    );

    // Use the id from frontend (pure string id without table prefix)
    let id = provider.id.clone();
    let now = Local::now().to_rfc3339();

    // Get existing record to preserve created_at
    let existing_provider = get_claude_provider_from_sqlite(db, &id)?;
    let existing_provider = existing_provider
        .ok_or_else(|| format!("Claude Code provider with ID '{}' not found", id))?;

    // Get created_at and is_disabled from existing record
    let previous_provider_merge_context = Some(AppliedProviderMergeContext {
        extra_settings_config: parse_extra_settings_config_value(&existing_provider)?,
        merge_strategy: existing_provider.extra_settings_merge_strategy,
    });

    let (created_at, existing_is_disabled) = if !provider.created_at.trim().is_empty() {
        (provider.created_at.clone(), existing_provider.is_disabled)
    } else {
        (
            if existing_provider.created_at.trim().is_empty() {
                now.clone()
            } else {
                existing_provider.created_at.clone()
            },
            existing_provider.is_disabled,
        )
    };

    let content = ClaudeCodeProviderContent {
        name: provider.name,
        category: provider.category,
        settings_config: normalized_settings_config,
        extra_settings_config,
        extra_settings_merge_strategy,
        source_provider_id: provider.source_provider_id,
        website_url: provider.website_url,
        notes: provider.notes,
        icon: provider.icon,
        icon_color: provider.icon_color,
        sort_index: provider.sort_index,
        meta: provider.meta,
        is_applied: provider.is_applied,
        is_disabled: existing_is_disabled,
        created_at,
        updated_at: now,
    };

    put_claude_provider_to_sqlite(db, &id, &content)?;

    // 如果该配置当前是应用状态，立即重新写入到配置文件
    if content.is_applied {
        match apply_config_to_file_with_context(&db, &id, None, previous_provider_merge_context)
            .await
        {
            Ok(()) => {
                // Model edits on the applied provider must reach Paseo too; this
                // update path rewrites the live config without going through
                // `apply_config_internal_with_events`.
                sync_paseo_models_after_apply(&db, &id).await;
            }
            Err(e) => {
                eprintln!("Failed to auto-apply updated config: {}", e);
                // 不中断更新流程，只记录错误
            }
        }
    }

    // Notify frontend and tray to refresh
    let _ = app.emit("config-changed", "window");

    Ok(ClaudeCodeProvider {
        id,
        name: content.name,
        category: content.category,
        settings_config: content.settings_config,
        extra_settings_config: content.extra_settings_config,
        extra_settings_merge_strategy: content.extra_settings_merge_strategy,
        source_provider_id: content.source_provider_id,
        website_url: content.website_url,
        notes: content.notes,
        icon: content.icon,
        icon_color: content.icon_color,
        sort_index: content.sort_index,
        meta: content.meta,
        is_applied: content.is_applied,
        is_disabled: content.is_disabled,
        created_at: content.created_at,
        updated_at: content.updated_at,
    })
}

/// Delete a Claude Code provider
#[ai_toolbox_rpc_macros::command]
pub async fn delete_claude_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    let db = state.db();
    delete_claude_provider_from_sqlite(db, &id)?;

    // Notify to refresh tray menu
    let _ = app.emit("config-changed", "window");

    Ok(())
}

/// Reorder Claude Code providers
#[ai_toolbox_rpc_macros::command]
pub async fn reorder_claude_providers(
    state: crate::host::State<'_, SqliteDbState>,
    ids: Vec<String>,
) -> Result<(), String> {
    let db = state.db();
    let now = Local::now().to_rfc3339();

    for (index, id) in ids.iter().enumerate() {
        if let Some(mut provider) = get_claude_provider_from_sqlite(db, id)? {
            provider.sort_index = Some(index as i32);
            provider.updated_at = now.clone();
            let content = ClaudeCodeProviderContent {
                name: provider.name,
                category: provider.category,
                settings_config: provider.settings_config,
                extra_settings_config: provider.extra_settings_config,
                extra_settings_merge_strategy: provider.extra_settings_merge_strategy,
                source_provider_id: provider.source_provider_id,
                website_url: provider.website_url,
                notes: provider.notes,
                icon: provider.icon,
                icon_color: provider.icon_color,
                sort_index: provider.sort_index,
                meta: provider.meta,
                is_applied: provider.is_applied,
                is_disabled: provider.is_disabled,
                created_at: provider.created_at,
                updated_at: provider.updated_at,
            };
            put_claude_provider_to_sqlite(db, id, &content)?;
        }
    }

    Ok(())
}

/// Select a Claude Code provider (mark as applied in database, but not write to file)
/// This sets the provider as "current" using is_applied field
#[ai_toolbox_rpc_macros::command]
pub async fn select_claude_provider(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    ensure_claude_gateway_direct(&app)?;
    let db = state.db();

    let now = Local::now().to_rfc3339();

    for mut provider in list_claude_providers_from_sqlite(db)? {
        let should_be_applied = provider.id == id;
        if provider.is_applied == should_be_applied {
            continue;
        }
        provider.is_applied = should_be_applied;
        provider.updated_at = now.clone();
        let provider_id = provider.id.clone();
        let content = ClaudeCodeProviderContent {
            name: provider.name,
            category: provider.category,
            settings_config: provider.settings_config,
            extra_settings_config: provider.extra_settings_config,
            extra_settings_merge_strategy: provider.extra_settings_merge_strategy,
            source_provider_id: provider.source_provider_id,
            website_url: provider.website_url,
            notes: provider.notes,
            icon: provider.icon,
            icon_color: provider.icon_color,
            sort_index: provider.sort_index,
            meta: provider.meta,
            is_applied: provider.is_applied,
            is_disabled: provider.is_disabled,
            created_at: provider.created_at,
            updated_at: provider.updated_at,
        };
        put_claude_provider_to_sqlite(db, &provider_id, &content)?;
    }

    // Notify frontend to refresh
    let _ = app.emit("config-changed", "window");

    Ok(())
}

// ============================================================================
// Claude Config File Commands
// ============================================================================

/// Get Claude config file path (~/.claude/settings.json)
#[ai_toolbox_rpc_macros::command]
pub async fn get_claude_config_path(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<String, String> {
    let db = state.db();
    let config_path = get_claude_settings_path_from_db_async(&db).await?;
    Ok(config_path.to_string_lossy().to_string())
}

#[ai_toolbox_rpc_macros::command]
pub async fn get_claude_root_path_info(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ConfigPathInfo, String> {
    let db = state.db();
    get_claude_root_path_info_from_db_async(&db).await
}

/// Reveal Claude config folder in file explorer
#[ai_toolbox_rpc_macros::command]
pub async fn reveal_claude_config_folder(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<(), String> {
    let db = state.db();
    let config_dir = get_claude_root_dir_from_db_async(&db).await?;

    // Ensure directory exists
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)
            .map_err(|e| format!("Failed to create .claude directory: {}", e))?;
    }

    // Open in file explorer (platform-specific)
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(config_dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(config_dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(config_dir)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    Ok(())
}

/// Launch Claude Code CLI with a temporary provider settings file.
/// Does not rewrite the applied settings.json and does not change is_applied.
#[ai_toolbox_rpc_macros::command]
pub async fn launch_claude_provider_cli(
    state: crate::host::State<'_, SqliteDbState>,
    provider_id: String,
    full_access: Option<bool>,
    cwd: Option<String>,
    terminal: Option<String>,
) -> Result<(), String> {
    let db = state.db();
    let provider = get_claude_provider_from_sqlite(&db, &provider_id)?
        .ok_or_else(|| format!("Provider not found: {provider_id}"))?;

    if provider.is_disabled {
        return Err(format!(
            "Provider '{}' is disabled and cannot launch CLI",
            provider.name
        ));
    }

    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    let full_access = full_access.unwrap_or(false);
    let resolved_cwd = super::cli_launch::resolve_launch_cwd(cwd)?;

    super::cli_launch::launch_claude_provider_cli_session(
        &runtime_location,
        &provider.id,
        &provider.settings_config,
        full_access,
        resolved_cwd.as_deref(),
        terminal.as_deref(),
    )
}

/// Read Claude settings.json file
#[ai_toolbox_rpc_macros::command]
pub async fn read_claude_settings(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ClaudeSettings, String> {
    let db = state.db();
    let config_path = get_claude_settings_path_from_db_async(&db).await?;

    if !config_path.exists() {
        // Return empty settings if file doesn't exist
        return Ok(ClaudeSettings {
            env: None,
            other: serde_json::Map::new(),
        });
    }

    let content = fs::read_to_string(config_path)
        .map_err(|e| format!("Failed to read settings file: {}", e))?;

    let settings: ClaudeSettings = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse settings file: {}", e))?;

    Ok(settings)
}

/// 内部函数：将指定 provider 的配置应用到 settings.json（不改变数据库中的 is_applied 状态）
async fn apply_config_to_file(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    apply_config_to_file_with_previous_common_config(db, provider_id, None).await
}

async fn apply_config_to_file_with_previous_common_config(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
    previous_common_config: Option<Value>,
) -> Result<(), String> {
    apply_config_to_file_with_context(db, provider_id, previous_common_config, None).await
}

async fn apply_config_to_file_with_context(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
    previous_common_config: Option<Value>,
    previous_provider_merge_context: Option<AppliedProviderMergeContext>,
) -> Result<(), String> {
    // Get the provider
    let provider = get_claude_provider_from_sqlite(db, provider_id)?
        .ok_or_else(|| "Provider not found".to_string())?;

    // Check if provider is disabled
    if provider.is_disabled {
        return Err(format!(
            "Provider '{}' is disabled and cannot be applied",
            provider_id
        ));
    }

    // Parse provider settings_config
    let provider_config: serde_json::Value = serde_json::from_str(&provider.settings_config)
        .map_err(|e| format!("Failed to parse provider config: {}", e))?;
    let extra_settings_config = parse_extra_settings_config_value(&provider)?;
    let previous_provider_merge_context = match previous_provider_merge_context {
        Some(context) => Some(context),
        None => load_applied_provider_merge_context(db).await?,
    };

    // Get common config
    let common_config: serde_json::Value = if let Some(config) = get_claude_common_from_sqlite(db)?
    {
        serde_json::from_str(&config.config)
            .map_err(|e| format!("Failed to parse common config: {}", e))?
    } else {
        serde_json::json!({})
    };

    let current_settings = read_current_claude_settings_value_async(db).await?;
    let merged_settings = settings_merge::merge_claude_settings_for_provider_with_strategy(
        current_settings.as_ref(),
        previous_common_config.as_ref(),
        &common_config,
        previous_provider_merge_context
            .as_ref()
            .map(|context| &context.extra_settings_config),
        previous_provider_merge_context
            .as_ref()
            .map(|context| context.merge_strategy),
        Some(&extra_settings_config),
        provider.extra_settings_merge_strategy,
        &provider_config,
        &KNOWN_ENV_FIELDS,
    )?;
    write_claude_settings_value_async(db, &merged_settings).await
}

/// Public version of apply_config_to_file for tray module
pub async fn apply_config_to_file_public(
    db: &crate::db::SqliteDbState,
    provider_id: &str,
) -> Result<(), String> {
    apply_config_to_file_with_previous_common_config(db, provider_id, None).await
}
/// Toggle is_disabled status for a provider
#[ai_toolbox_rpc_macros::command]
pub async fn toggle_claude_code_provider_disabled(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
    is_disabled: bool,
) -> Result<(), String> {
    let db = state.db();

    // Update is_disabled field in database
    let now = Local::now().to_rfc3339();
    let is_applied = if let Some(mut provider) = get_claude_provider_from_sqlite(db, &provider_id)?
    {
        provider.is_disabled = is_disabled;
        provider.updated_at = now;
        let is_applied = provider.is_applied;
        let content = ClaudeCodeProviderContent {
            name: provider.name,
            category: provider.category,
            settings_config: provider.settings_config,
            extra_settings_config: provider.extra_settings_config,
            extra_settings_merge_strategy: provider.extra_settings_merge_strategy,
            source_provider_id: provider.source_provider_id,
            website_url: provider.website_url,
            notes: provider.notes,
            icon: provider.icon,
            icon_color: provider.icon_color,
            sort_index: provider.sort_index,
            meta: provider.meta,
            is_applied: provider.is_applied,
            is_disabled: provider.is_disabled,
            created_at: provider.created_at,
            updated_at: provider.updated_at,
        };
        put_claude_provider_to_sqlite(db, &provider_id, &content)?;
        is_applied
    } else {
        false
    };

    if is_applied {
        // Re-apply config to update files (will check is_disabled internally)
        apply_config_internal(&db, &app, &provider_id, false).await?;
    }

    Ok(())
}

/// Apply Claude Code provider configuration to settings.json
#[ai_toolbox_rpc_macros::command]
pub async fn apply_claude_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    provider_id: String,
) -> Result<(), String> {
    ensure_claude_gateway_direct(&app)?;
    let db = state.db();
    ensure_claude_provider_native_for_direct(db, Some(&app), &provider_id)?;
    apply_config_internal(&db, &app, &provider_id, false).await
}

/// Internal function to apply config: writes to file and updates database
/// This is the single source of truth for applying a Claude Code provider config
pub async fn apply_config_internal<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
    from_tray: bool,
) -> Result<(), String> {
    apply_config_internal_with_sync(db, app, provider_id, from_tray, true).await
}

pub async fn apply_config_internal_with_sync<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
    from_tray: bool,
    emit_sync_request: bool,
) -> Result<(), String> {
    apply_config_internal_with_events(db, app, provider_id, from_tray, true, emit_sync_request)
        .await
}

pub async fn apply_config_internal_without_events<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
) -> Result<(), String> {
    apply_config_internal_with_events(db, app, provider_id, false, false, false).await
}

async fn apply_config_internal_with_events<R: crate::host::Runtime>(
    db: &crate::db::SqliteDbState,
    app: &crate::host::AppHandle<R>,
    provider_id: &str,
    from_tray: bool,
    emit_config_changed: bool,
    emit_sync_request: bool,
) -> Result<(), String> {
    // 应用配置到文件
    apply_config_to_file(db, provider_id).await?;

    // Best-effort mirror into Paseo. A failure here must never fail the
    // provider apply itself; the setting only controls the side copy.
    sync_paseo_models_after_apply(db, provider_id).await;

    // Update provider's is_applied status
    let now = Local::now().to_rfc3339();

    for mut provider in list_claude_providers_from_sqlite(db)? {
        let should_be_applied = provider.id == provider_id;
        if provider.is_applied == should_be_applied {
            continue;
        }
        let current_id = provider.id.clone();
        provider.is_applied = should_be_applied;
        provider.updated_at = now.clone();
        let content = ClaudeCodeProviderContent {
            name: provider.name,
            category: provider.category,
            settings_config: provider.settings_config,
            extra_settings_config: provider.extra_settings_config,
            extra_settings_merge_strategy: provider.extra_settings_merge_strategy,
            source_provider_id: provider.source_provider_id,
            website_url: provider.website_url,
            notes: provider.notes,
            icon: provider.icon,
            icon_color: provider.icon_color,
            sort_index: provider.sort_index,
            meta: provider.meta,
            is_applied: provider.is_applied,
            is_disabled: provider.is_disabled,
            created_at: provider.created_at,
            updated_at: provider.updated_at,
        };
        put_claude_provider_to_sqlite(db, &current_id, &content)?;
    }

    if emit_config_changed {
        let payload = if from_tray { "tray" } else { "window" };
        let _ = app.emit("config-changed", payload);
    }

    // Trigger WSL sync via event (Windows only)
    if emit_sync_request {
        #[cfg(target_os = "windows")]
        let _ = app.emit("wsl-sync-request-claude", ());
    }

    record_provider_last_used_best_effort(db, "claudecode", provider_id);

    Ok(())
}

/// Mirror the applied provider's Claude model list into Paseo when the user
/// enabled the setting. Best-effort: the provider apply already succeeded.
async fn sync_paseo_models_after_apply(db: &crate::db::SqliteDbState, provider_id: &str) {
    let settings = match crate::settings::store::load_settings_from_sqlite_state(db) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!("Failed to read settings for Paseo model sync: {error}");
            return;
        }
    };
    if !settings.sync_claude_models_to_paseo {
        return;
    }

    let provider = match get_claude_provider_from_sqlite(db, provider_id) {
        Ok(Some(provider)) => provider,
        Ok(None) => return,
        Err(error) => {
            log::warn!("Failed to load Claude provider for Paseo model sync: {error}");
            return;
        }
    };

    match crate::coding::paseo::sync_local_models(
        crate::coding::paseo::PaseoProvider::Claude,
        &provider.settings_config,
    )
    .await
    {
        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::Synced) => {
            log::info!("Synced Claude model list to Paseo");
        }
        Ok(outcome) => {
            log::debug!("Paseo Claude model sync skipped: {outcome:?}");
        }
        Err(error) => {
            log::warn!("Paseo Claude model sync failed: {error}");
        }
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePaseoModelSyncToggleInput {
    pub enabled: bool,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudePaseoModelSyncToggleResult {
    pub enabled: bool,
    /// Stable warning code when the setting was saved but the immediate local
    /// sync could not run. `None` means the sync succeeded or was not needed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_warning: Option<String>,
}

/// Persist the "sync Claude models to Paseo" switch and, when switching on,
/// immediately mirror the currently applied provider into the local Paseo
/// config. WSL/SSH copies follow on their next sync.
#[ai_toolbox_rpc_macros::command]
pub async fn set_claude_paseo_model_sync_enabled(
    state: crate::host::State<'_, SqliteDbState>,
    input: ClaudePaseoModelSyncToggleInput,
) -> Result<ClaudePaseoModelSyncToggleResult, String> {
    let db = state.db();
    let mut settings = crate::settings::store::load_settings_from_sqlite_state(&db)?;
    if settings.sync_claude_models_to_paseo != input.enabled {
        settings.sync_claude_models_to_paseo = input.enabled;
        crate::settings::store::save_settings_to_sqlite_state(&db, &settings)?;
    }

    let mut sync_warning = None;
    if input.enabled {
        match list_claude_providers_from_sqlite(&db) {
            Ok(providers) => match providers.into_iter().find(|provider| provider.is_applied) {
                Some(provider) => {
                    match crate::coding::paseo::sync_local_models(
                        crate::coding::paseo::PaseoProvider::Claude,
                        &provider.settings_config,
                    )
                    .await
                    {
                        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::Synced) => {}
                        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::ConfigMissing) => {
                            sync_warning = Some("paseo_config_missing".to_string());
                        }
                        Ok(crate::coding::paseo::PaseoLocalSyncOutcome::NoModels) => {
                            sync_warning = Some("no_models".to_string());
                        }
                        Err(error) => {
                            log::warn!("Immediate Paseo Claude model sync failed: {error}");
                            sync_warning = Some("sync_failed".to_string());
                        }
                    }
                }
                None => sync_warning = Some("no_applied_provider".to_string()),
            },
            Err(error) => {
                log::warn!("Failed to list Claude providers for Paseo sync: {error}");
                sync_warning = Some("sync_failed".to_string());
            }
        }
    }

    Ok(ClaudePaseoModelSyncToggleResult {
        enabled: input.enabled,
        sync_warning,
    })
}

/// Best-effort "recently used" marker for provider list sorting. Failures must
/// never break the provider apply flow itself.
fn record_provider_last_used_best_effort(
    db: &crate::db::SqliteDbState,
    module: &str,
    provider_id: &str,
) {
    if let Err(error) =
        crate::settings::provider_list_state::record_provider_last_used_in_sqlite_state(
            db,
            module,
            provider_id,
        )
    {
        log::warn!("Failed to record provider last-used for {module}:{provider_id}: {error}");
    }
}

// ============================================================================
// Claude Prompt Config Commands
// ============================================================================

#[ai_toolbox_rpc_macros::command]
pub async fn list_claude_prompt_configs(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<ClaudePromptConfig>, String> {
    let db = state.db();
    let records = list_claude_prompts_from_sqlite(db)?;
    if records.is_empty() {
        if let Some(local_config) = get_local_prompt_config(Some(db)).await? {
            return Ok(vec![local_config]);
        }
    }
    Ok(records)
}

#[ai_toolbox_rpc_macros::command]
pub async fn create_claude_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePromptConfigInput,
) -> Result<ClaudePromptConfig, String> {
    let db = state.db();
    let now = Local::now().to_rfc3339();

    let next_sort_index = db
        .with_conn(|conn| {
            db_max_i64(
                conn,
                DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt),
                &JsonFieldPath::new("sort_index")?,
            )
        })?
        .map(|value| value as i32 + 1)
        .unwrap_or(0);

    let content = ClaudePromptConfigContent {
        name: input.name,
        content: input.content,
        is_applied: false,
        sort_index: Some(next_sort_index),
        created_at: now.clone(),
        updated_at: now,
    };

    let json_data = adapter::to_db_value_prompt(&content);
    let prompt_id = db_new_id();

    put_claude_prompt_to_sqlite(db, &prompt_id, &content)?;

    let created_config = adapter::from_db_value_prompt({
        let mut value = json_data;
        if let Some(object) = value.as_object_mut() {
            object.insert("id".to_string(), Value::String(prompt_id));
        }
        value
    });

    let _ = app.emit("config-changed", "window");

    Ok(created_config)
}

#[ai_toolbox_rpc_macros::command]
pub async fn update_claude_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePromptConfigInput,
) -> Result<ClaudePromptConfig, String> {
    let config_id = input
        .id
        .ok_or_else(|| "ID is required for update".to_string())?;
    let db = state.db();
    let existing_prompt = get_claude_prompt_from_sqlite(db, &config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let created_at = existing_prompt
        .created_at
        .clone()
        .unwrap_or_else(|| Local::now().to_rfc3339());
    let is_applied = existing_prompt.is_applied;
    let sort_index = existing_prompt.sort_index;

    let now = Local::now().to_rfc3339();
    let content = ClaudePromptConfigContent {
        name: input.name,
        content: input.content.clone(),
        is_applied,
        sort_index,
        created_at,
        updated_at: now.clone(),
    };
    put_claude_prompt_to_sqlite(db, &config_id, &content)?;

    if is_applied {
        write_prompt_content_to_file(Some(&db), Some(input.content.as_str())).await?;
        emit_prompt_sync_requests(&app);
    }

    let _ = app.emit("config-changed", "window");

    Ok(ClaudePromptConfig {
        id: config_id,
        name: content.name,
        content: content.content,
        is_applied,
        sort_index,
        created_at: Some(content.created_at),
        updated_at: Some(now),
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn delete_claude_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    let db = state.db();
    delete_claude_prompt_from_sqlite(db, &id)?;

    let _ = db;
    let _ = app.emit("config-changed", "window");
    Ok(())
}

pub async fn apply_prompt_config_internal<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config_id: &str,
    from_tray: bool,
) -> Result<(), String> {
    apply_prompt_config_internal_with_events(state, app, config_id, from_tray, true).await
}

pub async fn apply_prompt_config_internal_without_events<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config_id: &str,
) -> Result<(), String> {
    apply_prompt_config_internal_with_events(state, app, config_id, false, false).await
}

async fn apply_prompt_config_internal_with_events<R: crate::host::Runtime>(
    state: crate::host::State<'_, SqliteDbState>,
    app: &crate::host::AppHandle<R>,
    config_id: &str,
    from_tray: bool,
    emit_events: bool,
) -> Result<(), String> {
    if config_id == crate::coding::local_bridge::LOCAL_CONFIG_ID {
        let db = state.db();
        let local_prompt = get_local_prompt_config(Some(&db))
            .await?
            .ok_or_else(|| "Local default prompt not found".to_string())?;
        write_prompt_content_to_file(Some(&db), Some(local_prompt.content.as_str())).await?;

        if emit_events {
            let payload = if from_tray { "tray" } else { "window" };
            let _ = app.emit("config-changed", payload);
            emit_prompt_sync_requests(app);
        }

        return Ok(());
    }

    let db = state.db();
    let prompt_config = get_claude_prompt_from_sqlite(db, config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let now = Local::now().to_rfc3339();

    for mut prompt in list_claude_prompts_from_sqlite(db)? {
        let should_be_applied = prompt.id == config_id;
        if prompt.is_applied == should_be_applied {
            continue;
        }
        let prompt_id = prompt.id.clone();
        prompt.is_applied = should_be_applied;
        let content = ClaudePromptConfigContent {
            name: prompt.name,
            content: prompt.content,
            is_applied: prompt.is_applied,
            sort_index: prompt.sort_index,
            created_at: prompt.created_at.unwrap_or_else(|| now.clone()),
            updated_at: now.clone(),
        };
        put_claude_prompt_to_sqlite(db, &prompt_id, &content)?;
    }

    write_prompt_content_to_file(Some(&db), Some(prompt_config.content.as_str())).await?;

    if emit_events {
        let payload = if from_tray { "tray" } else { "window" };
        let _ = app.emit("config-changed", payload);
        emit_prompt_sync_requests(app);
    }

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn apply_claude_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config_id: String,
) -> Result<(), String> {
    apply_prompt_config_internal(state, &app, &config_id, false).await
}

/// Disable the applied Claude Code prompt: clear every applied flag and empty
/// `CLAUDE.md`, while keeping the DB record so it can be re-applied later.
#[ai_toolbox_rpc_macros::command]
pub async fn disable_claude_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    config_id: String,
) -> Result<(), String> {
    let db = state.db();
    get_claude_prompt_from_sqlite(db, &config_id)?
        .ok_or_else(|| format!("Prompt config '{}' not found", config_id))?;

    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt), None, &now)
    })?;
    write_prompt_content_to_file(Some(&db), Some("")).await?;

    let _ = app.emit("config-changed", "window");
    emit_prompt_sync_requests(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn reorder_claude_prompt_configs(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    ids: Vec<String>,
) -> Result<(), String> {
    let db = state.db();

    let now = Local::now().to_rfc3339();
    for (index, id) in ids.iter().enumerate() {
        if let Some(prompt) = get_claude_prompt_from_sqlite(db, id)? {
            let content = ClaudePromptConfigContent {
                name: prompt.name,
                content: prompt.content,
                is_applied: prompt.is_applied,
                sort_index: Some(index as i32),
                created_at: prompt.created_at.unwrap_or_else(|| now.clone()),
                updated_at: prompt.updated_at.unwrap_or_else(|| now.clone()),
            };
            put_claude_prompt_to_sqlite(db, id, &content)?;
        }
    }

    let _ = db;
    let _ = app.emit("config-changed", "window");

    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn save_claude_local_prompt_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePromptConfigInput,
) -> Result<ClaudePromptConfig, String> {
    let prompt_content = if input.content.trim().is_empty() {
        let db = state.db();
        get_local_prompt_config(Some(&db))
            .await?
            .map(|config| config.content)
            .unwrap_or_default()
    } else {
        input.content
    };

    let created = create_claude_prompt_config(
        state.clone(),
        app.clone(),
        ClaudePromptConfigInput {
            id: None,
            name: input.name,
            content: prompt_content,
        },
    )
    .await?;

    apply_prompt_config_internal(state.clone(), &app, &created.id, false).await?;

    let db = state.db();
    Ok(get_claude_prompt_from_sqlite(db, &created.id)?.unwrap_or(created))
}

// ============================================================================
// Claude Common Config Commands
// ============================================================================

/// Get Claude common config
#[ai_toolbox_rpc_macros::command]
pub async fn get_claude_common_config(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Option<ClaudeCommonConfig>, String> {
    let db = state.db();
    if let Some(config) = get_claude_common_from_sqlite(db)? {
        return Ok(Some(config));
    }
    if let Ok(temp_common) = load_temp_common_config_from_file_with_db(db).await {
        return Ok(Some(temp_common));
    }
    Ok(None)
}

#[ai_toolbox_rpc_macros::command]
pub async fn extract_claude_common_config_from_current_file(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ClaudeCommonConfig, String> {
    let db = state.db();
    load_temp_common_config_from_file_with_db(&db).await
}

/// Load a temporary common config from settings.json without writing to database
/// This extracts non-env fields and unknown env fields from settings.json
/// Save Claude common config
#[ai_toolbox_rpc_macros::command]
pub async fn save_claude_common_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudeCommonConfigInput,
) -> Result<(), String> {
    let db = state.db();
    let previous_skills_path =
        runtime_location::get_tool_skills_path_async(&db, "claude_code").await;

    // Validate JSON
    let _: serde_json::Value =
        serde_json::from_str(&input.config).map_err(|e| format!("Invalid JSON: {}", e))?;

    let existing_common = get_claude_common_config(state.clone()).await?;
    let previous_common_config_value = existing_common
        .as_ref()
        .map(|config| settings_merge::parse_json_object(&config.config).map(Value::Object))
        .transpose()?;
    let root_dir = if input.clear_root_dir {
        None
    } else {
        input
            .root_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_string)
            .or_else(|| existing_common.and_then(|config| config.root_dir))
    };
    put_claude_common_to_sqlite(db, &input.config, root_dir.as_deref())?;
    runtime_location::refresh_runtime_location_cache_for_module_async(&db, "claude").await?;

    // 查找当前应用的 provider，如果存在则重新应用到文件
    let applied_provider = list_claude_providers_from_sqlite(db)?
        .into_iter()
        .find(|provider| provider.is_applied);

    if let Some(applied_provider) = applied_provider {
        // 重新应用配置到文件（不改变数据库中的 is_applied 状态）
        if let Err(e) = apply_config_to_file_with_previous_common_config(
            &db,
            &applied_provider.id,
            previous_common_config_value.clone(),
        )
        .await
        {
            eprintln!(
                "Failed to auto-apply config after common config update: {}",
                e
            );
            // 不中断保存流程，只记录错误
        } else {
            #[cfg(target_os = "windows")]
            let _ = app.emit("wsl-sync-request-claude", ());
        }
    }

    resync_all_skills_if_tool_path_changed(
        app.clone(),
        state.inner(),
        "claude_code",
        previous_skills_path,
    )
    .await;

    // Notify frontend to refresh
    let _ = app.emit("config-changed", "window");

    Ok(())
}

/// Save local config (provider and/or common) into database
/// Input can include provider and/or commonConfig; missing parts will be loaded from settings.json
#[ai_toolbox_rpc_macros::command]
pub async fn save_claude_local_config(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudeLocalConfigInput,
) -> Result<(), String> {
    let db = state.db();
    let previous_skills_path =
        runtime_location::get_tool_skills_path_async(&db, "claude_code").await;

    // Load base provider/common from local settings
    let base_provider = load_temp_provider_from_file_with_db(&db).await?;
    let base_common = load_temp_common_config_from_file_with_db(&db).await.ok();

    let provider_input = input.provider;
    let provider_name = provider_input
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or(base_provider.name);
    let provider_category = provider_input
        .as_ref()
        .map(|p| p.category.clone())
        .unwrap_or(base_provider.category);
    let provider_settings_config = provider_input
        .as_ref()
        .map(|p| p.settings_config.clone())
        .unwrap_or(base_provider.settings_config);
    let provider_extra_settings_config = provider_input
        .as_ref()
        .and_then(|p| p.extra_settings_config.clone())
        .unwrap_or(base_provider.extra_settings_config);
    let provider_source_id = provider_input
        .as_ref()
        .and_then(|p| p.source_provider_id.clone());
    let provider_notes = provider_input
        .as_ref()
        .and_then(|p| p.notes.clone())
        .or(base_provider.notes);
    let provider_sort_index = provider_input
        .as_ref()
        .and_then(|p| p.sort_index)
        .or(base_provider.sort_index);

    let common_config = if let Some(config) = input.common_config {
        // Validate JSON
        let _: serde_json::Value =
            serde_json::from_str(&config).map_err(|e| format!("Invalid JSON: {}", e))?;
        config
    } else if let Some(common) = base_common.as_ref() {
        common.config.clone()
    } else {
        "{}".to_string()
    };
    let previous_common_config_value = base_common
        .as_ref()
        .map(|config| settings_merge::parse_json_object(&config.config).map(Value::Object))
        .transpose()?;
    let next_common_config_value = parse_optional_common_config_value(Some(&common_config))?;

    let now = Local::now().to_rfc3339();
    let normalized_provider_settings_config = normalize_provider_settings_for_storage(
        &db,
        &provider_settings_config,
        next_common_config_value.as_ref(),
    )
    .await?;
    let normalized_extra_settings_config = normalize_extra_settings_config_for_storage(
        &provider_category,
        Some(&provider_extra_settings_config),
    )?;
    let extra_settings_merge_strategy = normalize_extra_settings_merge_strategy_for_storage(
        &provider_category,
        provider_input
            .as_ref()
            .and_then(|input| input.extra_settings_merge_strategy),
    );
    let provider_content = ClaudeCodeProviderContent {
        name: provider_name,
        category: provider_category,
        settings_config: normalized_provider_settings_config,
        extra_settings_config: normalized_extra_settings_config,
        extra_settings_merge_strategy,
        source_provider_id: provider_source_id,
        website_url: None,
        notes: provider_notes,
        icon: None,
        icon_color: None,
        sort_index: provider_sort_index,
        meta: resolve_local_provider_meta(provider_input.as_ref(), base_provider.meta),
        is_applied: true,
        is_disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    let provider_id = db_new_id();
    put_claude_provider_to_sqlite(db, &provider_id, &provider_content)?;

    let root_dir = if input.clear_root_dir {
        None
    } else {
        let trimmed_root_dir = input
            .root_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_string);
        if trimmed_root_dir.is_some() {
            trimmed_root_dir
        } else {
            get_claude_custom_root_dir_async(&db)
                .await
                .map(|path| path.to_string_lossy().to_string())
        }
    };
    put_claude_common_to_sqlite(db, &common_config, root_dir.as_deref())?;
    runtime_location::refresh_runtime_location_cache_for_module_async(&db, "claude").await?;

    // Re-apply config to file using the newly created provider
    if let Err(e) = apply_config_to_file_with_previous_common_config(
        &db,
        &provider_id,
        previous_common_config_value.clone(),
    )
    .await
    {
        eprintln!("Failed to apply config after local save: {}", e);
    } else {
        #[cfg(target_os = "windows")]
        let _ = app.emit("wsl-sync-request-claude", ());
    }

    resync_all_skills_if_tool_path_changed(
        app.clone(),
        state.inner(),
        "claude_code",
        previous_skills_path,
    )
    .await;

    let _ = app.emit("config-changed", "window");
    Ok(())
}

// ============================================================================
// Claude Plugin Integration Commands
// ============================================================================

/// Check if plugin config has primaryApiKey = "any"
fn is_plugin_config_enabled(content: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(value) => value
            .get("primaryApiKey")
            .and_then(|v| v.as_str())
            .map(|val| val == "any")
            .unwrap_or(false),
        Err(_) => false,
    }
}

fn emit_claude_plugin_config_changed<R: crate::host::Runtime>(app: &crate::host::AppHandle<R>) {
    let _ = app.emit("config-changed", "window");
    let _ = app.emit("mcp-changed", "window");
    let _ = app.emit("skills-changed", "window");

    #[cfg(target_os = "windows")]
    let _ = app.emit("wsl-sync-request-claude", ());
}

/// Get Claude plugin integration status
#[ai_toolbox_rpc_macros::command]
pub async fn get_claude_plugin_status(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ClaudePluginStatus, String> {
    let db = state.db();
    let config_path = get_claude_plugin_config_path_from_db_async(&db).await?;
    let has_config_file = config_path.exists();

    if !has_config_file {
        return Ok(ClaudePluginStatus {
            enabled: false,
            has_config_file: false,
        });
    }

    let content = fs::read_to_string(&config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;

    let enabled = is_plugin_config_enabled(&content);

    Ok(ClaudePluginStatus {
        enabled,
        has_config_file: true,
    })
}

/// Apply Claude plugin configuration
#[ai_toolbox_rpc_macros::command]
pub async fn apply_claude_plugin_config(
    state: crate::host::State<'_, SqliteDbState>,
    enabled: bool,
) -> Result<bool, String> {
    let db = state.db();
    let config_path = get_claude_plugin_config_path_from_db_async(&db).await?;

    // Ensure directory exists
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create .claude directory: {}", e))?;
        }
    }

    // Read existing config or create empty
    let mut obj: serde_json::Map<String, serde_json::Value> = if config_path.exists() {
        let content = fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config file: {}", e))?;

        match serde_json::from_str::<serde_json::Value>(&content) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    if enabled {
        // Set primaryApiKey = "any"
        let current = obj
            .get("primaryApiKey")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if current != "any" {
            obj.insert(
                "primaryApiKey".to_string(),
                serde_json::Value::String("any".to_string()),
            );
        }
    } else {
        // Remove primaryApiKey field
        obj.remove("primaryApiKey");
    }

    // Write back to file
    let serialized = serde_json::to_string_pretty(&serde_json::Value::Object(obj))
        .map_err(|e| format!("Failed to serialize config: {}", e))?;

    fs::write(&config_path, format!("{serialized}\n"))
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(true)
}

// ============================================================================
// Claude Plugins Marketplace Commands
// ============================================================================

#[ai_toolbox_rpc_macros::command]
pub async fn get_claude_plugin_runtime_status(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<super::plugin_types::ClaudePluginRuntimeStatus, String> {
    let db = state.db();
    plugin_state::get_claude_plugin_runtime_status(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_claude_installed_plugins(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<super::plugin_types::ClaudeInstalledPlugin>, String> {
    let db = state.db();
    plugin_state::list_claude_installed_plugins(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_claude_known_marketplaces(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<super::plugin_types::ClaudeKnownMarketplace>, String> {
    let db = state.db();
    plugin_state::list_claude_known_marketplaces(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_claude_marketplace_plugins(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<super::plugin_types::ClaudeMarketplacePlugin>, String> {
    let db = state.db();
    plugin_state::list_claude_marketplace_plugins(&db).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn add_claude_marketplace(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudeMarketplaceAddInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_state::run_claude_marketplace_command_preserving_auto_update(
        &db,
        move |runtime_location| async move {
            plugin_cli::run_claude_plugin_command(
                &runtime_location,
                &["plugin", "marketplace", "add", &input.source],
            )
            .await
        },
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn update_claude_marketplace(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudeMarketplaceUpdateInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_state::run_claude_marketplace_command_preserving_auto_update(
        &db,
        move |runtime_location| async move {
            let mut args = vec!["plugin", "marketplace", "update"];
            if let Some(marketplace_name) = input.marketplace_name.as_deref() {
                args.push(marketplace_name);
            }
            plugin_cli::run_claude_plugin_command(&runtime_location, &args).await
        },
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn set_claude_marketplace_auto_update(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudeMarketplaceAutoUpdateInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_state::set_claude_marketplace_auto_update_enabled(
        &db,
        &input.marketplace_name,
        input.auto_update_enabled,
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn remove_claude_marketplace(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudeMarketplaceRemoveInput,
) -> Result<(), String> {
    let db = state.db();
    plugin_state::run_claude_marketplace_command_preserving_auto_update(
        &db,
        move |runtime_location| async move {
            plugin_cli::run_claude_plugin_command(
                &runtime_location,
                &["plugin", "marketplace", "remove", &input.marketplace_name],
            )
            .await
        },
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn install_claude_plugin_user_scope(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    plugin_cli::run_claude_plugin_command(
        &runtime_location,
        &["plugin", "install", &input.plugin_id, "--scope", "user"],
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn enable_claude_plugin_user_scope(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    plugin_cli::run_claude_plugin_command(
        &runtime_location,
        &["plugin", "enable", &input.plugin_id, "--scope", "user"],
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn disable_claude_plugin_user_scope(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    plugin_cli::run_claude_plugin_command(
        &runtime_location,
        &["plugin", "disable", &input.plugin_id, "--scope", "user"],
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn set_claude_plugins_user_scope_enabled(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePluginBulkActionInput,
) -> Result<ClaudePluginBulkActionResult, String> {
    let db = state.db();
    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    let installed_plugins = plugin_state::list_claude_installed_plugins(&db).await?;
    let target_plugin_ids: Vec<String> = installed_plugins
        .into_iter()
        .filter(|plugin| plugin.user_scope_installed)
        .filter(|plugin| plugin.user_scope_enabled != input.enabled)
        .map(|plugin| plugin.plugin_id)
        .collect();
    let command_name = if input.enabled { "enable" } else { "disable" };

    for plugin_id in &target_plugin_ids {
        plugin_cli::run_claude_plugin_command(
            &runtime_location,
            &[
                "plugin",
                command_name,
                plugin_id.as_str(),
                "--scope",
                "user",
            ],
        )
        .await?;
    }

    emit_claude_plugin_config_changed(&app);
    Ok(ClaudePluginBulkActionResult {
        updated_count: target_plugin_ids.len(),
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn update_claude_plugin_user_scope(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    plugin_cli::run_claude_plugin_command(
        &runtime_location,
        &["plugin", "update", &input.plugin_id, "--scope", "user"],
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn uninstall_claude_plugin_user_scope(
    state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    input: ClaudePluginActionInput,
) -> Result<(), String> {
    let db = state.db();
    let runtime_location = runtime_location::get_claude_runtime_location_async(&db).await?;
    plugin_cli::run_claude_plugin_command(
        &runtime_location,
        &["plugin", "uninstall", &input.plugin_id, "--scope", "user"],
    )
    .await?;
    emit_claude_plugin_config_changed(&app);
    Ok(())
}

// ============================================================================
// Claude Code Initialization Commands
// ============================================================================

/// Known fields in provider settings config (env section)

/// Initialize Claude provider from settings.json if database is empty
/// This function reads the settings.json file and imports its configuration
/// as a default provider if no providers exist in the database.
pub async fn init_claude_provider_from_settings(
    db: &crate::db::SqliteDbState,
) -> Result<(), String> {
    if !list_claude_providers_from_sqlite(db)?.is_empty() {
        // Already have providers, skip initialization
        return Ok(());
    }

    // Read settings.json
    let settings_value = read_current_claude_settings_value_async(db).await?;
    let Some(settings_value) = settings_value else {
        // No settings file, nothing to import
        return Ok(());
    };

    // Check if settings has env section with ANTHROPIC fields
    let settings_obj = match settings_value.as_object() {
        Some(obj) => obj,
        None => return Ok(()), // Not a valid object, skip
    };

    let env_obj = match settings_obj.get("env").and_then(|v| v.as_object()) {
        Some(env) => env,
        None => return Ok(()), // No env section, skip
    };

    // Check if there are any ANTHROPIC fields
    let has_anthropic_config = env_obj.keys().any(|k| k.starts_with("ANTHROPIC_"));
    if !has_anthropic_config {
        return Ok(()); // No ANTHROPIC config, skip
    }

    let (provider_settings, common_config) =
        settings_merge::split_settings_into_provider_and_common(
            &settings_value,
            &KNOWN_ENV_FIELDS,
        )?;
    if !is_third_party_claude_provider_settings(&provider_settings) {
        return Ok(());
    }
    let provider_category = infer_claude_provider_category_from_settings(&provider_settings);

    // Save common config if not empty
    if common_config
        .as_object()
        .map(|config| !config.is_empty())
        .unwrap_or(false)
    {
        let common_json = serde_json::to_string(&common_config)
            .map_err(|e| format!("Failed to serialize common config: {}", e))?;

        put_claude_common_to_sqlite(db, &common_json, None)?;
    }

    // Create default provider
    let now = Local::now().to_rfc3339();
    let provider_name = "默认配置";

    let content = ClaudeCodeProviderContent {
        name: provider_name.to_string(),
        category: provider_category,
        settings_config: serde_json::to_string(&provider_settings)
            .map_err(|e| format!("Failed to serialize provider settings: {}", e))?,
        extra_settings_config: "{}".to_string(),
        extra_settings_merge_strategy: ClaudeSettingsMergeStrategy::default(),
        source_provider_id: None,
        website_url: None,
        notes: Some("从 settings.json 自动导入".to_string()),
        icon: None,
        icon_color: None,
        sort_index: Some(0),
        meta: None,
        is_applied: true,
        is_disabled: false,
        created_at: now.clone(),
        updated_at: now,
    };

    let provider_id = db_new_id();
    put_claude_provider_to_sqlite(db, &provider_id, &content)?;

    println!("✅ Imported Claude Code settings from settings.json as default provider");

    Ok(())
}

// ============================================================================
// Claude Code Onboarding Commands
// ============================================================================

async fn get_claude_mcp_config_path(
    db: &crate::db::SqliteDbState,
) -> Result<std::path::PathBuf, String> {
    runtime_location::get_claude_mcp_config_path_async(db).await
}

/// Get Claude onboarding status
/// Returns true if hasCompletedOnboarding is set to true in ~/.claude.json
#[ai_toolbox_rpc_macros::command]
pub async fn get_claude_onboarding_status(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<bool, String> {
    let db = state.db();
    let config_path = get_claude_mcp_config_path(&db).await?;

    if !config_path.exists() {
        return Ok(false);
    }

    let content = fs::read_to_string(&config_path)
        .map_err(|e| format!("Failed to read config file: {}", e))?;

    let value: serde_json::Value = serde_json::from_str(&content)
        .map_err(|e| format!("Failed to parse config file: {}", e))?;

    let status = value
        .get("hasCompletedOnboarding")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Ok(status)
}

/// Skip Claude Code initial setup confirmation
/// Writes hasCompletedOnboarding=true to ~/.claude.json
#[ai_toolbox_rpc_macros::command]
pub async fn apply_claude_onboarding_skip(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<bool, String> {
    let db = state.db();
    let config_path = get_claude_mcp_config_path(&db).await?;

    // Ensure directory exists
    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create directory: {}", e))?;
        }
    }

    // Read existing config or create empty object
    let mut obj: serde_json::Map<String, serde_json::Value> = if config_path.exists() {
        let content = fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config file: {}", e))?;

        match serde_json::from_str::<serde_json::Value>(&content) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    // Check if already set
    let already = obj
        .get("hasCompletedOnboarding")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if already {
        return Ok(false);
    }

    // Set hasCompletedOnboarding = true
    obj.insert(
        "hasCompletedOnboarding".to_string(),
        serde_json::Value::Bool(true),
    );

    // Write back to file
    let serialized = serde_json::to_string_pretty(&serde_json::Value::Object(obj))
        .map_err(|e| format!("Failed to serialize config: {}", e))?;

    fs::write(&config_path, format!("{serialized}\n"))
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(true)
}

/// Restore Claude Code initial setup confirmation
///
/// Writes an explicit `hasCompletedOnboarding: false` instead of removing the
/// field. Removing it would make "the user asked to reset" indistinguishable
/// from "this machine never had the status", and the Windows -> WSL onboarding
/// sync deliberately leaves the WSL side alone in the latter case.
#[ai_toolbox_rpc_macros::command]
pub async fn clear_claude_onboarding_skip(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<bool, String> {
    let db = state.db();
    let config_path = get_claude_mcp_config_path(&db).await?;

    let mut obj: serde_json::Map<String, serde_json::Value> = if config_path.exists() {
        let content = fs::read_to_string(&config_path)
            .map_err(|e| format!("Failed to read config file: {}", e))?;
        match serde_json::from_str::<serde_json::Value>(&content) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        }
    } else {
        serde_json::Map::new()
    };

    // Nothing to do when the runtime does not currently skip onboarding.
    let already_completed = obj
        .get("hasCompletedOnboarding")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if !already_completed {
        return Ok(false);
    }

    obj.insert(
        "hasCompletedOnboarding".to_string(),
        serde_json::Value::Bool(false),
    );

    if let Some(parent) = config_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create directory: {}", e))?;
        }
    }

    let serialized = serde_json::to_string_pretty(&serde_json::Value::Object(obj))
        .map_err(|e| format!("Failed to serialize config: {}", e))?;

    fs::write(&config_path, format!("{serialized}\n"))
        .map_err(|e| format!("Failed to write config file: {}", e))?;

    Ok(true)
}

#[ai_toolbox_rpc_macros::command]
pub async fn list_claude_all_api_hub_providers(
    state: crate::host::State<'_, SqliteDbState>,
) -> Result<ClaudeAllApiHubProvidersResult, String> {
    let _ = state;
    let discovery = all_api_hub::list_provider_candidates()?;

    let providers = discovery
        .providers
        .iter()
        .map(|candidate| ClaudeAllApiHubProvider {
            provider_id: candidate.provider_id.clone(),
            name: candidate.name.clone(),
            npm: Some(candidate.npm.clone()),
            base_url: candidate.base_url.clone(),
            requires_browser_open: candidate
                .auth_type
                .as_deref()
                .map(|value| value.trim().eq_ignore_ascii_case("cookie"))
                .unwrap_or(false),
            is_disabled: candidate.is_disabled,
            has_api_key: candidate
                .api_key
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            api_key_preview: candidate
                .api_key
                .as_ref()
                .map(|value| all_api_hub::mask_api_key_preview(value)),
            balance_usd: candidate.balance_usd,
            balance_cny: candidate.balance_cny,
            site_name: candidate.site_name.clone(),
            site_type: candidate.site_type.clone(),
            account_label: candidate.account_label.clone(),
            source_profile_name: candidate.source_profile_name.clone(),
            source_extension_id: candidate.source_extension_id.clone(),
            provider_config: serde_json::to_value(all_api_hub::candidate_to_opencode_provider(
                candidate,
            ))
            .unwrap_or_else(|_| serde_json::json!({})),
        })
        .collect();

    Ok(ClaudeAllApiHubProvidersResult {
        found: discovery.found,
        profiles: discovery.profiles,
        providers,
        message: discovery.message,
    })
}

#[ai_toolbox_rpc_macros::command]
pub async fn resolve_claude_all_api_hub_providers(
    state: crate::host::State<'_, SqliteDbState>,
    request: ResolveClaudeAllApiHubProvidersRequest,
) -> Result<Vec<ClaudeAllApiHubProvider>, String> {
    let providers =
        all_api_hub::resolve_provider_candidates_with_keys(&state, &request.provider_ids).await?;

    Ok(providers
        .iter()
        .map(|candidate| ClaudeAllApiHubProvider {
            provider_id: candidate.provider_id.clone(),
            name: candidate.name.clone(),
            npm: Some(candidate.npm.clone()),
            base_url: candidate.base_url.clone(),
            requires_browser_open: candidate
                .auth_type
                .as_deref()
                .map(|value| value.trim().eq_ignore_ascii_case("cookie"))
                .unwrap_or(false),
            is_disabled: candidate.is_disabled,
            has_api_key: candidate
                .api_key
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            api_key_preview: candidate
                .api_key
                .as_ref()
                .map(|value| all_api_hub::mask_api_key_preview(value)),
            balance_usd: candidate.balance_usd,
            balance_cny: candidate.balance_cny,
            site_name: candidate.site_name.clone(),
            site_type: candidate.site_type.clone(),
            account_label: candidate.account_label.clone(),
            source_profile_name: candidate.source_profile_name.clone(),
            source_extension_id: candidate.source_extension_id.clone(),
            provider_config: serde_json::to_value(all_api_hub::candidate_to_opencode_provider(
                candidate,
            ))
            .unwrap_or_else(|_| serde_json::json!({})),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{is_third_party_claude_provider_settings, resolve_local_provider_meta};
    use crate::coding::claude_code::types::ClaudeCodeProviderInput;
    use serde_json::json;

    #[test]
    fn local_official_model_only_settings_are_not_third_party_provider_config() {
        let settings = json!({
            "env": {
                "ANTHROPIC_MODEL": "claude-opus-4-5"
            }
        });

        assert!(!is_third_party_claude_provider_settings(&settings));
    }

    #[test]
    fn local_api_key_or_base_url_settings_are_third_party_provider_config() {
        let api_key_settings = json!({
            "env": {
                "ANTHROPIC_API_KEY": "sk-ant-test",
                "ANTHROPIC_MODEL": "claude-sonnet-4-5"
            }
        });
        let base_url_settings = json!({
            "env": {
                "ANTHROPIC_BASE_URL": "https://example.invalid/v1",
                "ANTHROPIC_MODEL": "claude-sonnet-4-5"
            }
        });

        assert!(is_third_party_claude_provider_settings(&api_key_settings));
        assert!(is_third_party_claude_provider_settings(&base_url_settings));
    }

    #[test]
    fn local_provider_meta_prefers_submitted_billing_meta() {
        let provider_input = ClaudeCodeProviderInput {
            id: None,
            name: "Claude Gateway".to_string(),
            category: "custom".to_string(),
            settings_config: "{}".to_string(),
            extra_settings_config: None,
            extra_settings_merge_strategy: None,
            source_provider_id: None,
            website_url: None,
            notes: None,
            icon: None,
            icon_color: None,
            sort_index: None,
            meta: Some(json!({
                "costMultiplier": "1.25",
                "pricingModelSource": "requested"
            })),
        };
        let base_meta = Some(json!({
            "costMultiplier": "0.75"
        }));

        assert_eq!(
            resolve_local_provider_meta(Some(&provider_input), base_meta),
            Some(json!({
                "costMultiplier": "1.25",
                "pricingModelSource": "requested"
            }))
        );
    }

    #[test]
    fn local_provider_meta_falls_back_to_base_meta() {
        let provider_input = ClaudeCodeProviderInput {
            id: None,
            name: "Claude Gateway".to_string(),
            category: "custom".to_string(),
            settings_config: "{}".to_string(),
            extra_settings_config: None,
            extra_settings_merge_strategy: None,
            source_provider_id: None,
            website_url: None,
            notes: None,
            icon: None,
            icon_color: None,
            sort_index: None,
            meta: None,
        };
        let base_meta = Some(json!({
            "costMultiplier": "0.75",
            "pricingModelSource": "upstream"
        }));

        assert_eq!(
            resolve_local_provider_meta(Some(&provider_input), base_meta.clone()),
            base_meta
        );
    }
}
