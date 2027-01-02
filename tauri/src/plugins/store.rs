//! SQLite CRUD for every `plugin_entity` kind.
//!
//! All rows go through the shared `db_*` helpers: the table is `(kind, id)`
//! keyed, so `DbTable::PluginEntity(kind)` scopes every statement and one kind
//! can never read another's rows.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomHeaderOverride, CustomTransformOptions,
};
use crate::db::helpers::{db_delete, db_get, db_list, db_patch_fields, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind};
use crate::db::SqliteDbState;
use crate::settings::proxy_pool::{normalize_proxy_selection, ProxySelection};

use super::market::{
    is_builtin_market_id, BUILTIN_MARKET_ID, BUILTIN_MARKET_NAME, BUILTIN_MARKET_URL,
    GITHUB_DISCOVER_MARKET_ID, GITHUB_DISCOVER_MARKET_NAME, GITHUB_DISCOVER_MARKET_URL,
};
use super::channel_rate_limit::{
    bump_rate_limit_config_generation, normalize_rate_limit_config, ChannelRateLimitConfig,
};
use super::custom_channels::{
    normalize_body_overrides, normalize_header_overrides, normalize_transform_options,
};
use super::paths::PluginPaths;
use super::search_hub::types::{normalize_search_config, PluginSearchConfig};
use super::types::{
    normalize_channel_tags, normalize_channel_tags_lenient, normalize_host_idle_sleep_minutes,
    normalize_list_sort_mode, normalize_order_ids, normalize_reader_idle_timeout_secs,
    normalize_reader_job_timeout_secs, normalize_reader_max_file_size_mb, InstalledPluginRecord,
    MarketSourceRecord, PluginAccountMetaRecord, PluginListSortState, PluginProviderOptionValue,
    PluginProviderOverrides, PluginProviderRequestOverlays, PluginSettings,
};

const SETTINGS_RECORD_ID: &str = "settings";
const AUTH_LOCK_STALE: Duration = Duration::from_secs(10);
const AUTH_LOCK_TIMEOUT: Duration = Duration::from_secs(20);

fn table(kind: PluginEntityKind) -> DbTable {
    DbTable::PluginEntity(kind)
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

fn record_to_value<T: Serialize>(record: &T) -> Result<Value, String> {
    let mut value = serde_json::to_value(record)
        .map_err(|error| format!("Failed to serialize plugin record: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        // The row columns own these; a payload copy would either be stale or
        // overwrite the helper-managed timestamps on write.
        object.remove("id");
        object.remove("created_at");
        object.remove("updated_at");
    }
    Ok(value)
}

fn parse_value<T: DeserializeOwned>(value: Value, context: &str) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("Failed to decode {context} plugin record: {error}"))
}

fn insert_record<T: Serialize>(
    db: &SqliteDbState,
    kind: PluginEntityKind,
    id: &str,
    record: &T,
) -> Result<(), String> {
    let value = record_to_value(record)?;
    db.with_conn(|conn| db_put(conn, table(kind), id, &value))
}

// ---- installed plugins -----------------------------------------------------

pub fn list_installed_plugins(db: &SqliteDbState) -> Result<Vec<InstalledPluginRecord>, String> {
    let order = OrderSpec::single(OrderField::created_at(OrderDirection::Asc));
    let values =
        db.with_conn(|conn| db_list(conn, table(PluginEntityKind::InstalledPlugin), Some(&order)))?;
    let mut records: Vec<InstalledPluginRecord> = values
        .into_iter()
        .map(|value| parse_value(value, "installed plugin"))
        .collect::<Result<_, _>>()?;
    // Explicit `sortOrder` first, ascending; plugins the user never ordered
    // keep their install (`created_at`) order behind them. `sort_by` is
    // stable, so equal or missing values keep the query's order.
    records.sort_by_key(|record| {
        (
            record.sort_order.is_none(),
            record.sort_order.unwrap_or(i64::MAX),
        )
    });
    Ok(records)
}

/// Persist the user's middleware order.
///
/// `plugin_ids` is the display order the user chose; duplicates are ignored
/// and ids that are not installed are dropped. Installed plugins missing from
/// the list keep a stable position after the listed ones, in their current
/// order. Returns the freshly sorted list.
pub fn reorder_installed_plugins(
    db: &SqliteDbState,
    plugin_ids: &[String],
) -> Result<Vec<InstalledPluginRecord>, String> {
    let records = list_installed_plugins(db)?;
    let installed: HashSet<&str> = records.iter().map(|record| record.id.as_str()).collect();
    let mut ordered: Vec<String> = Vec::with_capacity(records.len());
    let mut seen: HashSet<String> = HashSet::new();
    for id in plugin_ids {
        let id = id.trim();
        if id.is_empty() || !installed.contains(id) || !seen.insert(id.to_string()) {
            continue;
        }
        ordered.push(id.to_string());
    }
    for record in &records {
        if !seen.contains(&record.id) {
            seen.insert(record.id.clone());
            ordered.push(record.id.clone());
        }
    }

    let now = now_rfc3339();
    for (index, id) in ordered.iter().enumerate() {
        db.with_conn(|conn| {
            db_patch_fields(
                conn,
                table(PluginEntityKind::InstalledPlugin),
                id,
                &[
                    ("sortOrder", Value::from(index as i64)),
                    ("updatedAt", Value::String(now.clone())),
                ],
            )
        })?;
    }
    super::gateway_bridge::bump_installed_plugins_generation();
    list_installed_plugins(db)
}

pub fn get_installed_plugin(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<InstalledPluginRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(PluginEntityKind::InstalledPlugin), id))?;
    value
        .map(|value| parse_value(value, "installed plugin"))
        .transpose()
}

pub fn upsert_installed_plugin(
    db: &SqliteDbState,
    record: &InstalledPluginRecord,
) -> Result<InstalledPluginRecord, String> {
    if record.id.trim().is_empty() {
        return Err("Installed plugin id cannot be empty".to_string());
    }
    let mut record = record.clone();
    let now = now_rfc3339();
    if record.installed_at.trim().is_empty() {
        record.installed_at = now.clone();
    }
    record.updated_at = now;
    insert_record(db, PluginEntityKind::InstalledPlugin, &record.id, &record)?;
    let saved = get_installed_plugin(db, &record.id)?
        .ok_or_else(|| format!("Installed plugin '{}' disappeared after write", record.id))?;
    super::gateway_bridge::bump_installed_plugins_generation();
    Ok(saved)
}

pub fn delete_installed_plugin(db: &SqliteDbState, id: &str) -> Result<bool, String> {
    let deleted =
        db.with_conn(|conn| db_delete(conn, table(PluginEntityKind::InstalledPlugin), id))?;
    if deleted {
        super::gateway_bridge::bump_installed_plugins_generation();
    }
    Ok(deleted)
}

pub fn set_plugin_enabled(
    db: &SqliteDbState,
    id: &str,
    enabled: bool,
) -> Result<InstalledPluginRecord, String> {
    let value = db.with_conn(|conn| {
        db_patch_fields(
            conn,
            table(PluginEntityKind::InstalledPlugin),
            id,
            &[
                ("enabled", Value::Bool(enabled)),
                ("updatedAt", Value::String(now_rfc3339())),
            ],
        )
    })?;
    let record = value
        .map(|value| parse_value(value, "installed plugin"))
        .transpose()?
        .ok_or_else(|| format!("Plugin '{id}' is not installed"))?;
    super::gateway_bridge::bump_installed_plugins_generation();
    Ok(record)
}

pub fn set_plugin_options(
    db: &SqliteDbState,
    id: &str,
    options: &Value,
) -> Result<InstalledPluginRecord, String> {
    if !options.is_object() {
        return Err("Plugin options must be a JSON object".to_string());
    }
    let value = db.with_conn(|conn| {
        db_patch_fields(
            conn,
            table(PluginEntityKind::InstalledPlugin),
            id,
            &[
                ("options", options.clone()),
                ("updatedAt", Value::String(now_rfc3339())),
            ],
        )
    })?;
    value
        .map(|value| parse_value(value, "installed plugin"))
        .transpose()?
        .ok_or_else(|| format!("Plugin '{id}' is not installed"))
}

// ---- market sources ---------------------------------------------------------

fn default_builtin_market_source() -> MarketSourceRecord {
    MarketSourceRecord {
        id: BUILTIN_MARKET_ID.to_string(),
        name: BUILTIN_MARKET_NAME.to_string(),
        url: BUILTIN_MARKET_URL.to_string(),
        enabled: true,
        builtin: true,
        plugin_count: 0,
        last_synced_at: None,
        last_error: None,
    }
}

fn default_github_discover_market_source() -> MarketSourceRecord {
    MarketSourceRecord {
        id: GITHUB_DISCOVER_MARKET_ID.to_string(),
        name: GITHUB_DISCOVER_MARKET_NAME.to_string(),
        url: GITHUB_DISCOVER_MARKET_URL.to_string(),
        enabled: true,
        builtin: true,
        plugin_count: 0,
        last_synced_at: None,
        last_error: None,
    }
}

/// Make sure the seeded row exists. v38 seeds it, but a database restored from
/// a partial backup may still lack it; the built-in fallback must always have
/// an owner the UI can show and disable.
pub fn ensure_builtin_market_source(db: &SqliteDbState) -> Result<MarketSourceRecord, String> {
    if let Some(existing) = get_market_source(db, BUILTIN_MARKET_ID)? {
        return Ok(existing);
    }
    upsert_market_source(db, &default_builtin_market_source())
}

/// Make sure both built-in market sources exist: the seeded curated registry
/// and the GitHub community discovery catalog (which has no schema migration
/// and is materialized on first use in the same idempotent way).
pub fn ensure_builtin_market_sources(db: &SqliteDbState) -> Result<(), String> {
    ensure_builtin_market_source(db)?;
    if get_market_source(db, GITHUB_DISCOVER_MARKET_ID)?.is_none() {
        upsert_market_source(db, &default_github_discover_market_source())?;
    }
    Ok(())
}

fn builtin_market_rank(id: &str) -> u8 {
    if id == BUILTIN_MARKET_ID {
        0
    } else if id == GITHUB_DISCOVER_MARKET_ID {
        1
    } else {
        2
    }
}

pub fn list_market_sources(db: &SqliteDbState) -> Result<Vec<MarketSourceRecord>, String> {
    ensure_builtin_market_sources(db)?;
    let order = OrderSpec::single(OrderField::created_at(OrderDirection::Asc));
    let values =
        db.with_conn(|conn| db_list(conn, table(PluginEntityKind::MarketSource), Some(&order)))?;
    let mut records: Vec<MarketSourceRecord> = values
        .into_iter()
        .map(|value| parse_value(value, "market source"))
        .collect::<Result<_, _>>()?;
    // Fixed built-in order: `magpie-community`, then `magpie-github-discover`,
    // then custom sources sorted by display name.
    records.sort_by(|left, right| {
        builtin_market_rank(&left.id)
            .cmp(&builtin_market_rank(&right.id))
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(records)
}

pub fn get_market_source(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<MarketSourceRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(PluginEntityKind::MarketSource), id))?;
    value
        .map(|value| parse_value(value, "market source"))
        .transpose()
}

pub fn upsert_market_source(
    db: &SqliteDbState,
    source: &MarketSourceRecord,
) -> Result<MarketSourceRecord, String> {
    if source.id.trim().is_empty() {
        return Err("Market source id cannot be empty".to_string());
    }
    if source.name.trim().is_empty() {
        return Err("Market source name cannot be empty".to_string());
    }
    if source.url.trim().is_empty() {
        return Err("Market source URL cannot be empty".to_string());
    }
    let mut source = source.clone();
    if is_builtin_market_id(&source.id) {
        source.builtin = true;
    }
    insert_record(db, PluginEntityKind::MarketSource, &source.id, &source)?;
    get_market_source(db, &source.id)?
        .ok_or_else(|| format!("Market source '{}' disappeared after write", source.id))
}

/// Delete a custom market source. The built-in one may be disabled but never
/// removed: its fallback snapshot is the only offline catalog the UI has.
pub fn delete_market_source(db: &SqliteDbState, id: &str) -> Result<bool, String> {
    let Some(source) = get_market_source(db, id)? else {
        return Ok(false);
    };
    if source.builtin || is_builtin_market_id(id) {
        return Err(format!(
            "The built-in market source '{id}' cannot be deleted; disable it instead"
        ));
    }
    db.with_conn(|conn| db_delete(conn, table(PluginEntityKind::MarketSource), id))
}

// ---- settings ---------------------------------------------------------------

/// Read settings through an already-locked connection.
///
/// `SqliteDbState::with_conn` is not re-entrant, so this helper must only be
/// called from inside a `with_conn` closure. It never acquires the lock itself.
fn read_plugin_settings_from_conn(conn: &Connection) -> Result<PluginSettings, String> {
    let value = db_get(conn, table(PluginEntityKind::Settings), SETTINGS_RECORD_ID)?;
    match value {
        None => Ok(PluginSettings::default()),
        Some(value) => parse_value(value, "plugin settings"),
    }
}

pub fn get_plugin_settings(db: &SqliteDbState) -> Result<PluginSettings, String> {
    db.with_conn(|conn| read_plugin_settings_from_conn(conn))
}

pub fn save_plugin_settings(
    db: &SqliteDbState,
    settings: &PluginSettings,
) -> Result<PluginSettings, String> {
    db.with_conn(|conn| {
        let existing = read_plugin_settings_from_conn(conn)?;
        let mut next = settings.clone();
        // The runtime settings form owns the Bun path, registry and proxy switch.
        // Channel check-in switches are written by `set_provider_auto_checkin`;
        // preserving them here keeps an unrelated save from silently erasing them.
        next.provider_auto_checkin = existing.provider_auto_checkin;
        // Channel account scheduling is written by its own command for the
        // same reason: a full settings save must never reset it.
        next.provider_account_strategy = existing.provider_account_strategy;
        // Channel tags are managed by their own commands; a full settings save
        // must never clear the stored tag map.
        next.provider_tags = existing.provider_tags;
        // Channel proxies are written by `set_provider_proxy`; a full settings
        // save must never clear the stored proxy map.
        next.provider_proxies = existing.provider_proxies;
        // Channel rate limits are written by `set_provider_rate_limit`; a full
        // settings save must never clear the stored map.
        next.provider_rate_limits = existing.provider_rate_limits;
        // Channel request overlays are written by `set_provider_overrides` /
        // `set_provider_transform_options`; a full settings save must never
        // clear the stored maps.
        next.provider_header_overrides = existing.provider_header_overrides;
        next.provider_body_overrides = existing.provider_body_overrides;
        next.provider_transform_options = existing.provider_transform_options;
        // The update timestamp is backend-owned. Preserve it even when the caller
        // sends a stale value, so a full save can never roll back a fresher check.
        next.last_auto_update_check_at = existing.last_auto_update_check_at;
        // The model router policy is written by its own commands. The runtime
        // settings form must never reset it back to serde defaults.
        next.model_router_load_balancer_strategy = existing.model_router_load_balancer_strategy;
        next.model_router_sticky_mode = existing.model_router_sticky_mode;
        next.model_router_sticky_ttl_secs = existing.model_router_sticky_ttl_secs.clamp(60, 86400);
        next.model_router_root_compat = existing.model_router_root_compat;
        // Plugin API key authentication and the network policy are written by
        // their own commands. The runtime settings form must never toggle
        // them back with a stale save.
        next.api_key_auth_enabled = existing.api_key_auth_enabled;
        next.api_key_allow_remote = existing.api_key_allow_remote;
        next.api_key_allowed_ips = existing.api_key_allowed_ips;
        // The search hub config is owned by `save_search_config`; the generic
        // settings form must never wipe it with a stale snapshot.
        next.search_config = existing.search_config;
        // Channel, page and task list sort state is written by the dedicated
        // `set_*_sort` writers; a generic save must never roll it back.
        next.channel_sort_mode = existing.channel_sort_mode;
        next.channel_order = existing.channel_order;
        next.page_sort_mode = existing.page_sort_mode;
        next.page_order = existing.page_order;
        next.task_sort_mode = existing.task_sort_mode;
        next.task_order = existing.task_order;
        next.task_template_sort_mode = existing.task_template_sort_mode;
        next.task_template_order = existing.task_template_order;
        // Manifest task dismissals are written by the task deletion/creation
        // helpers; a generic settings save must never revive them.
        next.dismissed_manifest_tasks = existing.dismissed_manifest_tasks;
        next.auto_update_interval_hours = next.auto_update_interval_hours.clamp(1, 720);
        // Reader limits are part of the runtime settings form. Normalize them
        // here so every writer (desktop, Control API, import) persists the same
        // documented ranges; `0` keeps its "unlimited" meaning.
        next.reader_max_file_size_mb =
            normalize_reader_max_file_size_mb(next.reader_max_file_size_mb);
        next.reader_job_timeout_secs =
            normalize_reader_job_timeout_secs(next.reader_job_timeout_secs);
        next.reader_idle_timeout_secs =
            normalize_reader_idle_timeout_secs(next.reader_idle_timeout_secs);
        // Host idle sleep is part of the runtime settings form; clamp the
        // minutes here so every writer persists the documented range.
        next.host_idle_sleep_minutes =
            normalize_host_idle_sleep_minutes(next.host_idle_sleep_minutes);
        // Reader runtime overrides are owned by the runtime settings form;
        // normalize them so stale or misspelled keys never reach the worker
        // launcher.
        next.reader_runtimes = normalize_reader_runtimes(&next.reader_runtimes);
        let value = record_to_value(&next)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
        Ok(next)
    })
}

/// Persist the plugin channel list sort mode and/or custom order.
///
/// This is the only writer of `PluginSettings.channel_sort_mode` and
/// `PluginSettings.channel_order`; the generic settings save preserves
/// whatever is stored here. `None` keeps the current value, while `Some`
/// values are normalized before they are stored.
pub fn set_channel_sort(
    db: &SqliteDbState,
    sort_mode: Option<&str>,
    order: Option<&[String]>,
) -> Result<PluginListSortState, String> {
    set_list_sort(db, sort_mode, order, ListSortTarget::Channel)
}

/// Persist the plugin page list sort mode and/or custom order.
///
/// This is the only writer of `PluginSettings.page_sort_mode` and
/// `PluginSettings.page_order`; the generic settings save preserves whatever
/// is stored here. `None` keeps the current value, while `Some` values are
/// normalized before they are stored.
pub fn set_page_sort(
    db: &SqliteDbState,
    sort_mode: Option<&str>,
    order: Option<&[String]>,
) -> Result<PluginListSortState, String> {
    set_list_sort(db, sort_mode, order, ListSortTarget::Page)
}

/// Persist the scheduled-task instance list sort mode and/or custom order.
///
/// This is the only writer of `PluginSettings.task_sort_mode` and
/// `PluginSettings.task_order`; the generic settings save preserves whatever
/// is stored here. `None` keeps the current value, while `Some` values are
/// normalized before they are stored.
pub fn set_task_sort(
    db: &SqliteDbState,
    sort_mode: Option<&str>,
    order: Option<&[String]>,
) -> Result<PluginListSortState, String> {
    set_list_sort(db, sort_mode, order, ListSortTarget::Task)
}

/// Persist the task template & script list sort mode and/or custom order.
///
/// This is the only writer of `PluginSettings.task_template_sort_mode` and
/// `PluginSettings.task_template_order`; the generic settings save preserves
/// whatever is stored here. `None` keeps the current value, while `Some`
/// values are normalized before they are stored.
pub fn set_task_template_sort(
    db: &SqliteDbState,
    sort_mode: Option<&str>,
    order: Option<&[String]>,
) -> Result<PluginListSortState, String> {
    set_list_sort(db, sort_mode, order, ListSortTarget::TaskTemplate)
}

fn manifest_task_dismissal_key(plugin_id: &str, plugin_task_id: &str) -> String {
    format!("{}:{}", plugin_id.trim(), plugin_task_id.trim())
}

/// Remember that the user deleted the last instance of a manifest task, so
/// manifest sync keeps that template at zero instances instead of recreating
/// it.
pub fn mark_manifest_task_dismissed(
    db: &SqliteDbState,
    plugin_id: &str,
    plugin_task_id: &str,
) -> Result<(), String> {
    let plugin_id = plugin_id.trim();
    let plugin_task_id = plugin_task_id.trim();
    if plugin_id.is_empty() || plugin_task_id.is_empty() {
        return Ok(());
    }
    let key = manifest_task_dismissal_key(plugin_id, plugin_task_id);
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        if settings.dismissed_manifest_tasks.iter().any(|item| item == &key) {
            return Ok(());
        }
        settings.dismissed_manifest_tasks.push(key);
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })
}

/// Clear one manifest task's dismissal, e.g. after the user manually creates a
/// new instance from the task template.
pub fn clear_manifest_task_dismissed(
    db: &SqliteDbState,
    plugin_id: &str,
    plugin_task_id: &str,
) -> Result<(), String> {
    let key = manifest_task_dismissal_key(plugin_id, plugin_task_id);
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        let before = settings.dismissed_manifest_tasks.len();
        settings
            .dismissed_manifest_tasks
            .retain(|item| item != &key);
        if settings.dismissed_manifest_tasks.len() == before {
            return Ok(());
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })
}

/// Clear every manifest task dismissal owned by one plugin (uninstall).
pub fn clear_dismissed_manifest_tasks_for_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<(), String> {
    let plugin_id = plugin_id.trim();
    if plugin_id.is_empty() {
        return Ok(());
    }
    let prefix = format!("{plugin_id}:");
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        let before = settings.dismissed_manifest_tasks.len();
        settings
            .dismissed_manifest_tasks
            .retain(|item| !item.starts_with(&prefix));
        if settings.dismissed_manifest_tasks.len() == before {
            return Ok(());
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })
}

/// Which plugin list pair of settings fields a sort write targets.
enum ListSortTarget {
    Channel,
    Page,
    Task,
    TaskTemplate,
}

fn set_list_sort(
    db: &SqliteDbState,
    sort_mode: Option<&str>,
    order: Option<&[String]>,
    target: ListSortTarget,
) -> Result<PluginListSortState, String> {
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        let (current_mode, current_order) = match target {
            ListSortTarget::Channel => (
                settings.channel_sort_mode.clone(),
                settings.channel_order.clone(),
            ),
            ListSortTarget::Page => (
                settings.page_sort_mode.clone(),
                settings.page_order.clone(),
            ),
            ListSortTarget::Task => (
                settings.task_sort_mode.clone(),
                settings.task_order.clone(),
            ),
            ListSortTarget::TaskTemplate => (
                settings.task_template_sort_mode.clone(),
                settings.task_template_order.clone(),
            ),
        };
        let state = PluginListSortState {
            sort_mode: normalize_list_sort_mode(sort_mode.unwrap_or(&current_mode)),
            order: normalize_order_ids(order.unwrap_or(current_order.as_slice())),
        };
        match target {
            ListSortTarget::Channel => {
                settings.channel_sort_mode = state.sort_mode.clone();
                settings.channel_order = state.order.clone();
            }
            ListSortTarget::Page => {
                settings.page_sort_mode = state.sort_mode.clone();
                settings.page_order = state.order.clone();
            }
            ListSortTarget::Task => {
                settings.task_sort_mode = state.sort_mode.clone();
                settings.task_order = state.order.clone();
            }
            ListSortTarget::TaskTemplate => {
                settings.task_template_sort_mode = state.sort_mode.clone();
                settings.task_template_order = state.order.clone();
            }
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
        Ok(state)
    })
}

/// The persisted search hub config, or defaults when none was saved yet.
pub fn get_search_config(db: &SqliteDbState) -> Result<PluginSearchConfig, String> {
    Ok(get_plugin_settings(db)?
        .search_config
        .unwrap_or_default())
}

/// Persist the search hub config.
///
/// This is the only writer of `PluginSettings.search_config`; the generic
/// settings save preserves whatever is stored here. The config is validated
/// and normalized before it replaces the stored record.
pub fn save_search_config(
    db: &SqliteDbState,
    config: &PluginSearchConfig,
) -> Result<PluginSearchConfig, String> {
    let normalized = normalize_search_config(config)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        settings.search_config = Some(normalized.clone());
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
        Ok(normalized)
    })
}

/// Persist when the last full update check completed.
///
/// This is the only writer of `lastAutoUpdateCheckAt`. The read/patch/insert
/// happens under one lock, so a concurrent settings save cannot roll it back.
pub fn set_last_auto_update_check_at(
    db: &SqliteDbState,
    timestamp: &str,
) -> Result<(), String> {
    db.with_conn(|conn| {
        let patched = db_patch_fields(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &[("lastAutoUpdateCheckAt", Value::String(timestamp.to_string()))],
        )?;
        if patched.is_some() {
            return Ok(());
        }
        let mut settings = PluginSettings::default();
        settings.last_auto_update_check_at = Some(timestamp.to_string());
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })
}

/// Persist the model router policy.
///
/// This is the only writer of the `model_router_*` settings fields; the
/// generic settings save preserves whatever is stored here.
pub fn set_model_router_settings(
    db: &SqliteDbState,
    load_balancer_strategy: &str,
    sticky_mode: &str,
    sticky_ttl_secs: u64,
) -> Result<PluginSettings, String> {
    set_model_router_settings_with_root_compat(
        db,
        load_balancer_strategy,
        sticky_mode,
        sticky_ttl_secs,
        None,
    )
}

/// Persist the model router policy, optionally updating the root-compat switch.
///
/// `root_compat_enabled = None` keeps the stored switch unchanged.
pub fn set_model_router_settings_with_root_compat(
    db: &SqliteDbState,
    load_balancer_strategy: &str,
    sticky_mode: &str,
    sticky_ttl_secs: u64,
    root_compat_enabled: Option<bool>,
) -> Result<PluginSettings, String> {
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        settings.model_router_load_balancer_strategy = load_balancer_strategy.to_string();
        settings.model_router_sticky_mode = sticky_mode.to_string();
        settings.model_router_sticky_ttl_secs = sticky_ttl_secs.clamp(60, 86400);
        if let Some(enabled) = root_compat_enabled {
            settings.model_router_root_compat = enabled;
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
        Ok(settings)
    })
}

/// Read the model router root-compat switch; a failed read falls back to off.
pub fn get_model_router_root_compat(db: &SqliteDbState) -> bool {
    match get_plugin_settings(db) {
        Ok(settings) => settings.model_router_root_compat,
        Err(error) => {
            log::warn!("Failed to read model router root compatibility setting: {error}");
            false
        }
    }
}

/// Persist the global plugin API key authentication switch.
///
/// This is the only writer of `PluginSettings.api_key_auth_enabled`; the
/// generic settings save preserves whatever is stored here. Disabling
/// authentication also disables non-local access: an open gateway must never
/// stay reachable from the LAN.
pub fn set_api_key_auth_enabled(
    db: &SqliteDbState,
    enabled: bool,
) -> Result<PluginSettings, String> {
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        settings.api_key_auth_enabled = enabled;
        if !enabled {
            settings.api_key_allow_remote = false;
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
        Ok(settings)
    })
}

/// Persist the remote-access switch and its global source allowlist.
///
/// This is the only writer of `PluginSettings.api_key_allow_remote` and
/// `PluginSettings.api_key_allowed_ips`. Every entry is validated and
/// canonicalized before it is stored; a write with an invalid entry changes
/// nothing.
pub fn set_api_key_network_access(
    db: &SqliteDbState,
    allow_remote: bool,
    allowed_ips: Vec<String>,
) -> Result<PluginSettings, String> {
    let allowed_ips =
        crate::plugins::api_keys::ip_filter::normalize_and_validate_allowed_ips(&allowed_ips)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        settings.api_key_allow_remote = allow_remote;
        settings.api_key_allowed_ips = allowed_ips;
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
        Ok(settings)
    })
}

/// Persist one channel-level auto check-in switch.
///
/// Writes are bidirectional with the check-in schedule: turning a channel on
/// ensures it belongs to an enabled plan, turning it off removes it from every
/// plan. The plan update runs first so its own settings sync (which calls
/// [`update_provider_auto_checkin_switches`]) never deadlocks on the
/// connection mutex.
pub fn set_provider_auto_checkin(
    db: &SqliteDbState,
    provider_id: &str,
    enabled: bool,
) -> Result<bool, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    super::checkin::store::apply_provider_switch_to_plans(db, provider_id, enabled)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        settings
            .provider_auto_checkin
            .insert(provider_id.to_string(), enabled);
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })?;
    Ok(enabled)
}

/// Merge channel-level auto check-in switches written by schedule syncing
/// into the stored settings record without touching any other field.
pub fn update_provider_auto_checkin_switches(
    db: &SqliteDbState,
    updates: &std::collections::HashMap<String, bool>,
) -> Result<(), String> {
    let entries: Vec<(String, bool)> = updates
        .iter()
        .filter_map(|(provider_id, enabled)| {
            let trimmed = provider_id.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some((trimmed.to_string(), *enabled))
            }
        })
        .collect();
    if entries.is_empty() {
        return Ok(());
    }
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        for (provider_id, enabled) in entries {
            settings.provider_auto_checkin.insert(provider_id, enabled);
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })
}

/// Persist one channel-level account scheduling strategy.
///
/// This is the only writer of `PluginSettings.provider_account_strategy`
/// entries; `save_plugin_settings` preserves whatever is stored here.
pub fn set_provider_account_strategy(
    db: &SqliteDbState,
    provider_id: &str,
    strategy: &str,
) -> Result<String, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let strategy = super::credential_schedule::normalize_schedule_strategy(strategy)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        settings
            .provider_account_strategy
            .insert(provider_id.to_string(), strategy.clone());
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })?;
    Ok(strategy)
}

/// Persist one channel-level proxy selection for a plugin provider.
///
/// This is the only writer of `PluginSettings.provider_proxies` entries;
/// `save_plugin_settings` preserves whatever is stored here. `None` or an
/// `inherit` selection removes the entry so the provider follows the global
/// app proxy.
pub fn set_provider_proxy(
    db: &SqliteDbState,
    provider_id: &str,
    proxy: Option<ProxySelection>,
) -> Result<(), String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let normalized = normalize_proxy_selection(proxy)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        match normalized {
            Some(selection) => {
                settings
                    .provider_proxies
                    .insert(provider_id.to_string(), selection);
            }
            None => {
                settings.provider_proxies.remove(provider_id);
            }
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })
}

/// Persist one plugin provider's rate limit configuration and return the
/// normalized value. `None` (or a configuration with no active limit) removes
/// the entry.
///
/// This is the only writer of `PluginSettings.provider_rate_limits` entries;
/// `save_plugin_settings` preserves whatever is stored here.
pub fn set_provider_rate_limit(
    db: &SqliteDbState,
    provider_id: &str,
    rate_limit: Option<ChannelRateLimitConfig>,
) -> Result<Option<ChannelRateLimitConfig>, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let normalized = normalize_rate_limit_config(rate_limit)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        match normalized.as_ref() {
            Some(config) => {
                settings
                    .provider_rate_limits
                    .insert(provider_id.to_string(), config.clone());
            }
            None => {
                settings.provider_rate_limits.remove(provider_id);
            }
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })?;
    bump_rate_limit_config_generation();
    Ok(normalized)
}

/// Read one plugin provider's stored rate limit configuration.
pub fn get_provider_rate_limit(
    db: &SqliteDbState,
    provider_id: &str,
) -> Result<Option<ChannelRateLimitConfig>, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Ok(None);
    }
    let settings = get_plugin_settings(db)?;
    Ok(settings.provider_rate_limits.get(provider_id).cloned())
}

/// Persist one account-level proxy selection override.
///
/// `None` or an `inherit` selection clears the account override so it follows
/// the channel/global proxy. The metadata row is created when the account never
/// had one.
pub fn set_account_proxy(
    db: &SqliteDbState,
    provider_id: &str,
    account: &str,
    proxy: Option<ProxySelection>,
) -> Result<(), String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let account = account.trim();
    if account.is_empty() {
        return Err("Account key cannot be empty".to_string());
    }
    let normalized = normalize_proxy_selection(proxy)?;
    let mut record = super::background_tasks::find_account_meta(db, account, provider_id)?;
    record.provider_id = provider_id.to_string();
    record.proxy = normalized;
    upsert_account_meta(db, &record)?;
    Ok(())
}

/// Persist one plugin provider's tags and return the normalized list.
///
/// An empty normalized list removes the provider entry so the stored map never
/// carries dead keys. This is the only writer of single-provider tag entries;
/// `save_plugin_settings` preserves whatever is stored here.
pub fn set_provider_tags(
    db: &SqliteDbState,
    provider_id: &str,
    tags: &[String],
) -> Result<Vec<String>, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let normalized = normalize_channel_tags(tags)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        if normalized.is_empty() {
            settings.provider_tags.remove(provider_id);
        } else {
            settings
                .provider_tags
                .insert(provider_id.to_string(), normalized.clone());
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })?;
    Ok(normalized)
}

/// Persist one plugin provider channel's request header/body overrides and
/// return the normalized pair.
///
/// Empty normalized lists remove the corresponding provider entries so the
/// stored maps never carry dead keys. This is the only writer of
/// `PluginSettings.provider_header_overrides` /
/// `PluginSettings.provider_body_overrides`; `save_plugin_settings` preserves
/// whatever is stored here.
pub fn set_provider_overrides(
    db: &SqliteDbState,
    provider_id: &str,
    header_overrides: Vec<CustomHeaderOverride>,
    body_overrides: Vec<CustomBodyOverride>,
) -> Result<PluginProviderOverrides, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let header_overrides = normalize_header_overrides(header_overrides);
    let body_overrides = normalize_body_overrides(body_overrides)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        if header_overrides.is_empty() {
            settings.provider_header_overrides.remove(provider_id);
        } else {
            settings
                .provider_header_overrides
                .insert(provider_id.to_string(), header_overrides.clone());
        }
        if body_overrides.is_empty() {
            settings.provider_body_overrides.remove(provider_id);
        } else {
            settings
                .provider_body_overrides
                .insert(provider_id.to_string(), body_overrides.clone());
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })?;
    Ok(PluginProviderOverrides {
        header_overrides,
        body_overrides,
    })
}

/// Persist one plugin provider channel's request-shape transform options and
/// return the normalized value.
///
/// A no-op (`CustomTransformOptions::is_empty`) removes the provider entry.
/// This is the only writer of `PluginSettings.provider_transform_options`;
/// `save_plugin_settings` preserves whatever is stored here.
pub fn set_provider_transform_options(
    db: &SqliteDbState,
    provider_id: &str,
    transform_options: CustomTransformOptions,
) -> Result<CustomTransformOptions, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let normalized = normalize_transform_options(transform_options)?;
    db.with_conn(|conn| {
        let mut settings = read_plugin_settings_from_conn(conn)?;
        if normalized.is_empty() {
            settings.provider_transform_options.remove(provider_id);
        } else {
            settings
                .provider_transform_options
                .insert(provider_id.to_string(), normalized.clone());
        }
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )
    })?;
    Ok(normalized)
}

/// Read the request overlays stored for one plugin provider channel. Unknown
/// providers yield empty defaults.
pub fn get_provider_request_overlays(
    db: &SqliteDbState,
    provider_id: &str,
) -> Result<PluginProviderRequestOverlays, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Ok(PluginProviderRequestOverlays::default());
    }
    let settings = get_plugin_settings(db)?;
    Ok(PluginProviderRequestOverlays {
        header_overrides: settings
            .provider_header_overrides
            .get(provider_id)
            .cloned()
            .unwrap_or_default(),
        body_overrides: settings
            .provider_body_overrides
            .get(provider_id)
            .cloned()
            .unwrap_or_default(),
        transform_options: settings
            .provider_transform_options
            .get(provider_id)
            .cloned()
            .unwrap_or_default(),
    })
}

/// Add and/or remove tags on several plugin providers through an
/// already-locked connection, without committing. Every target is validated
/// before the settings row is written; the caller owns the enclosing
/// transaction so a failure in another store can roll these writes back
/// together.
pub(crate) fn bulk_manage_provider_tags_in_conn(
    conn: &Connection,
    provider_ids: &[String],
    add_tags: &[String],
    remove_tags: &[String],
) -> Result<HashMap<String, Vec<String>>, String> {
    let add_tags = normalize_channel_tags(add_tags)?;
    let remove_tags = normalize_channel_tags(remove_tags)?;
    let mut seen_ids: HashSet<String> = HashSet::new();
    let provider_ids: Vec<String> = provider_ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .filter(|id| seen_ids.insert(id.to_string()))
        .map(str::to_string)
        .collect();
    let mut updated: HashMap<String, Vec<String>> = HashMap::new();
    if provider_ids.is_empty() {
        return Ok(updated);
    }
    let mut settings = read_plugin_settings_from_conn(conn)?;
    let mut changed = false;
    for provider_id in &provider_ids {
        let existing = normalize_channel_tags_lenient(
            settings
                .provider_tags
                .get(provider_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        );
        let mut final_tags: Vec<String> = existing
            .into_iter()
            .filter(|tag| !remove_tags.contains(tag))
            .collect();
        for tag in &add_tags {
            if !final_tags.contains(tag) {
                final_tags.push(tag.clone());
            }
        }
        let final_tags = normalize_channel_tags(&final_tags)?;
        let stored = settings.provider_tags.get(provider_id).cloned();
        if final_tags.is_empty() {
            if stored.is_some() && settings.provider_tags.remove(provider_id).is_some() {
                changed = true;
            }
        } else if stored.as_ref() != Some(&final_tags) {
            settings
                .provider_tags
                .insert(provider_id.clone(), final_tags.clone());
            changed = true;
        }
        updated.insert(provider_id.clone(), final_tags);
    }
    if changed {
        let value = record_to_value(&settings)?;
        db_put(
            conn,
            table(PluginEntityKind::Settings),
            SETTINGS_RECORD_ID,
            &value,
        )?;
    }
    Ok(updated)
}

/// Add and/or remove tags on several plugin providers.
///
/// For each supplied provider id, tags in `remove_tags` are removed first and
/// tags in `add_tags` that are not already present are appended; the result is
/// then validated through `normalize_channel_tags` so the limit cannot be
/// exceeded. Every supplied provider id appears in the returned map, including
/// providers whose final tag list is empty, so callers can overwrite cached
/// rows directly.
pub fn bulk_manage_provider_tags(
    db: &SqliteDbState,
    provider_ids: &[String],
    add_tags: &[String],
    remove_tags: &[String],
) -> Result<HashMap<String, Vec<String>>, String> {
    db.with_conn(|conn| {
        bulk_manage_provider_tags_in_conn(conn, provider_ids, add_tags, remove_tags)
    })
}

/// The effective account scheduling strategy of one plugin provider.
pub fn resolve_provider_account_strategy(
    db: &SqliteDbState,
    provider_id: &str,
) -> Result<String, String> {
    let settings = get_plugin_settings(db)?;
    Ok(super::credential_schedule::schedule_strategy_or_default(
        settings
            .provider_account_strategy
            .get(provider_id.trim())
            .map(String::as_str)
            .unwrap_or_default(),
    )
    .to_string())
}

/// The provider id an account metadata row belongs to. Older rows may only
/// carry the account key, whose prefix before `#` is the provider id.
pub fn provider_id_for_meta(meta: &PluginAccountMetaRecord) -> &str {
    let provider = meta.provider_id.trim();
    if !provider.is_empty() {
        return provider;
    }
    meta.id.split('#').next().unwrap_or_default()
}

/// Effective channel-level auto check-in switches.
///
/// An explicit switch always wins. A provider that was never toggled inherits
/// `true` when any of its accounts still carries the legacy account-level
/// flag, so upgrading the app keeps existing daily check-ins running.
pub fn resolve_provider_auto_checkin(db: &SqliteDbState) -> Result<HashMap<String, bool>, String> {
    let mut resolved = get_plugin_settings(db)?.provider_auto_checkin;
    for meta in list_account_metas(db)? {
        if !meta.auto_checkin {
            continue;
        }
        let provider = provider_id_for_meta(&meta);
        if !provider.is_empty() {
            resolved.entry(provider.to_string()).or_insert(true);
        }
    }
    Ok(resolved)
}

/// Normalize manual reader runtime overrides.
///
/// Keys are trimmed and lower-cased, only `node` / `bun` / `binary` survive,
/// values are trimmed, and empty values remove the entry.
fn normalize_reader_runtimes(
    runtimes: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut normalized = HashMap::new();
    let mut entries = runtimes.iter().collect::<Vec<_>>();
    // A stable order makes duplicate case variants deterministic.
    entries.sort_by(|left, right| left.0.cmp(right.0));
    for (runtime, path) in entries {
        let runtime = runtime.trim().to_ascii_lowercase();
        if !matches!(runtime.as_str(), "node" | "bun" | "binary") {
            continue;
        }
        let path = path.trim();
        if path.is_empty() {
            continue;
        }
        normalized.insert(runtime, path.to_string());
    }
    normalized
}

// ---- provider options -------------------------------------------------------

pub fn list_provider_options(db: &SqliteDbState) -> Result<Vec<PluginProviderOptionValue>, String> {
    let order = OrderSpec::single(OrderField::json_text("providerId", OrderDirection::Asc)?);
    let values =
        db.with_conn(|conn| db_list(conn, table(PluginEntityKind::ProviderOption), Some(&order)))?;
    values
        .into_iter()
        .map(|value| parse_value(value, "provider option"))
        .collect()
}

pub fn set_provider_option(
    db: &SqliteDbState,
    provider_id: &str,
    options: &Value,
) -> Result<PluginProviderOptionValue, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    if !options.is_object() {
        return Err("Provider options must be a JSON object".to_string());
    }
    let record = PluginProviderOptionValue {
        provider_id: provider_id.to_string(),
        options: options.clone(),
        updated_at: now_rfc3339(),
    };
    insert_record(db, PluginEntityKind::ProviderOption, provider_id, &record)?;
    let value =
        db.with_conn(|conn| db_get(conn, table(PluginEntityKind::ProviderOption), provider_id))?;
    value
        .map(|value| parse_value(value, "provider option"))
        .transpose()?
        .ok_or_else(|| format!("Provider option '{provider_id}' disappeared after write"))
}

// ---- account metadata -------------------------------------------------------

pub fn list_account_metas(db: &SqliteDbState) -> Result<Vec<PluginAccountMetaRecord>, String> {
    let order = OrderSpec::single(OrderField::json_integer("sortIndex", OrderDirection::Asc)?);
    let values =
        db.with_conn(|conn| db_list(conn, table(PluginEntityKind::AccountMeta), Some(&order)))?;
    values
        .into_iter()
        .map(|value| parse_value(value, "plugin account meta"))
        .collect()
}

pub fn upsert_account_meta(
    db: &SqliteDbState,
    record: &PluginAccountMetaRecord,
) -> Result<PluginAccountMetaRecord, String> {
    if record.id.trim().is_empty() {
        return Err("Plugin account meta id cannot be empty".to_string());
    }
    if record.plugin_id.trim().is_empty() {
        return Err("Plugin account meta must name its plugin".to_string());
    }
    let mut record = record.clone();
    record.updated_at = now_rfc3339();
    insert_record(db, PluginEntityKind::AccountMeta, &record.id, &record)?;
    let value =
        db.with_conn(|conn| db_get(conn, table(PluginEntityKind::AccountMeta), &record.id))?;
    value
        .map(|value| parse_value(value, "plugin account meta"))
        .transpose()?
        .ok_or_else(|| {
            format!(
                "Plugin account meta '{}' disappeared after write",
                record.id
            )
        })
}

pub fn delete_account_meta(db: &SqliteDbState, id: &str) -> Result<bool, String> {
    db.with_conn(|conn| db_delete(conn, table(PluginEntityKind::AccountMeta), id))
}

// ---- auth file lock ---------------------------------------------------------

/// Guard for the cross-process `plugin-auth.json` lock. Dropping it removes the
/// lock file; Rust and the Bun host both take the same path.
pub struct AuthFileLock {
    path: PathBuf,
}

impl Drop for AuthFileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Take `plugin-auth.json.lock` exclusively.
///
/// A lock left behind by a host that died is removed once it is older than
/// [`AUTH_LOCK_STALE`]; acquisition gives up after [`AUTH_LOCK_TIMEOUT`] so a
/// caller can never hang the async runtime forever.
pub fn acquire_auth_file_lock(paths: &PluginPaths) -> Result<AuthFileLock, String> {
    let lock_path = paths.auth_lock_path();
    if let Some(parent) = lock_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }

    let started = std::time::Instant::now();
    loop {
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&lock_path)
        {
            Ok(_) => return Ok(AuthFileLock { path: lock_path }),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = fs::metadata(&lock_path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                    .map(|age| age > AUTH_LOCK_STALE)
                    .unwrap_or(false);
                if stale {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if started.elapsed() > AUTH_LOCK_TIMEOUT {
                    return Err(format!(
                        "Timed out waiting for the plugin auth lock {}",
                        lock_path.display()
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                return Err(format!(
                    "Failed to take the plugin auth lock {}: {error}",
                    lock_path.display()
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    #[test]
    fn builtin_market_sources_are_ordered_and_cannot_be_deleted() {
        let db = test_db();
        let sources = list_market_sources(&db).unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].id, BUILTIN_MARKET_ID);
        assert!(sources[0].builtin);
        assert!(sources[0].enabled);
        assert_eq!(sources[1].id, GITHUB_DISCOVER_MARKET_ID);
        assert!(sources[1].builtin);
        assert!(sources[1].enabled);
        assert_eq!(sources[1].name, GITHUB_DISCOVER_MARKET_NAME);
        assert_eq!(sources[1].url, GITHUB_DISCOVER_MARKET_URL);

        // Custom sources follow the two built-ins, sorted by display name.
        upsert_market_source(
            &db,
            &MarketSourceRecord {
                id: "custom-zeta".to_string(),
                name: "Zeta".to_string(),
                url: "https://example.com/zeta.json".to_string(),
                enabled: true,
                ..MarketSourceRecord::default()
            },
        )
        .unwrap();
        upsert_market_source(
            &db,
            &MarketSourceRecord {
                id: "custom-alpha".to_string(),
                name: "Alpha".to_string(),
                url: "https://example.com/alpha.json".to_string(),
                enabled: true,
                ..MarketSourceRecord::default()
            },
        )
        .unwrap();
        let sources = list_market_sources(&db).unwrap();
        assert_eq!(
            sources
                .iter()
                .map(|source| source.id.as_str())
                .collect::<Vec<_>>(),
            vec![
                BUILTIN_MARKET_ID,
                GITHUB_DISCOVER_MARKET_ID,
                "custom-alpha",
                "custom-zeta"
            ]
        );

        // Both built-in sources can be disabled but never deleted.
        let mut disabled_discover = sources[1].clone();
        disabled_discover.enabled = false;
        let saved = upsert_market_source(&db, &disabled_discover).unwrap();
        assert!(!saved.enabled);
        assert!(saved.builtin);
        let sources = list_market_sources(&db).unwrap();
        assert!(!sources[1].enabled);

        let mut disabled_builtin = sources[0].clone();
        disabled_builtin.enabled = false;
        upsert_market_source(&db, &disabled_builtin).unwrap();
        let sources = list_market_sources(&db).unwrap();
        assert!(!sources[0].enabled);
        assert_eq!(sources[0].id, BUILTIN_MARKET_ID);
        assert_eq!(sources[1].id, GITHUB_DISCOVER_MARKET_ID);

        let error = delete_market_source(&db, BUILTIN_MARKET_ID).unwrap_err();
        assert!(error.contains("cannot be deleted"), "{error}");
        let error = delete_market_source(&db, GITHUB_DISCOVER_MARKET_ID).unwrap_err();
        assert!(error.contains("cannot be deleted"), "{error}");
        assert!(get_market_source(&db, BUILTIN_MARKET_ID).unwrap().is_some());
        assert!(get_market_source(&db, GITHUB_DISCOVER_MARKET_ID)
            .unwrap()
            .is_some());

        // A caller cannot strip the builtin flag from a built-in id.
        let mut spoofed = sources[0].clone();
        spoofed.builtin = false;
        let saved = upsert_market_source(&db, &spoofed).unwrap();
        assert!(saved.builtin);
    }

    #[test]
    fn installed_plugin_roundtrips_through_the_store() {
        let db = test_db();
        let record = InstalledPluginRecord {
            id: "demo".to_string(),
            spec: "@scope/demo@1.0.0".to_string(),
            package_name: "@scope/demo".to_string(),
            display_name: "Demo".to_string(),
            version: "1.0.0".to_string(),
            kind: crate::plugins::types::PluginKind::Provider,
            enabled: true,
            source_type: "npm".to_string(),
            market_id: Some("magpie-community".to_string()),
            has_provider_entry: true,
            options: json!({ "region": "global" }),
            ..InstalledPluginRecord::default()
        };
        let saved = upsert_installed_plugin(&db, &record).unwrap();
        assert!(!saved.installed_at.is_empty());
        assert!(!saved.updated_at.is_empty());

        let listed = list_installed_plugins(&db).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].options["region"], "global");

        let disabled = set_plugin_enabled(&db, "demo", false).unwrap();
        assert!(!disabled.enabled);
        let updated = set_plugin_options(&db, "demo", &json!({ "region": "cn" })).unwrap();
        assert_eq!(updated.options["region"], "cn");

        assert!(delete_installed_plugin(&db, "demo").unwrap());
        assert!(get_installed_plugin(&db, "demo").unwrap().is_none());
    }

    #[test]
    fn plugin_settings_roundtrip_and_default() {
        let db = test_db();
        assert_eq!(get_plugin_settings(&db).unwrap(), PluginSettings::default());

        let settings = PluginSettings {
            bun_manual_path: "C:/bun/bun.exe".to_string(),
            npm_registry: "https://registry.npmmirror.com".to_string(),
            follow_app_proxy: false,
            provider_auto_checkin: HashMap::new(),
            ..PluginSettings::default()
        };
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert_eq!(saved, settings);
        assert_eq!(get_plugin_settings(&db).unwrap(), settings);
    }

    #[test]
    fn plugin_settings_preserve_the_backend_update_timestamp() {
        let db = test_db();
        set_last_auto_update_check_at(&db, "2026-11-28T12:00:00Z").unwrap();

        let mut stale = get_plugin_settings(&db).unwrap();
        stale.auto_update_enabled = false;
        // A caller that read settings before a newer check must not roll it back.
        stale.last_auto_update_check_at = Some("2020-01-01T00:00:00Z".to_string());
        let saved = save_plugin_settings(&db, &stale).unwrap();

        assert!(!saved.auto_update_enabled);
        assert_eq!(
            saved.last_auto_update_check_at.as_deref(),
            Some("2026-11-28T12:00:00Z")
        );
    }

    #[test]
    fn search_config_round_trips_and_generic_settings_save_preserves_it() {
        use crate::plugins::search_hub::types::PluginSearchSourceConfig;

        let db = test_db();
        assert_eq!(get_search_config(&db).unwrap(), PluginSearchConfig::default());

        let config = PluginSearchConfig {
            default_mode: "fast".to_string(),
            default_limit: 12,
            fast_timeout_secs: 3,
            cache_ttl_secs: 120,
            fetch_order: vec!["demo:web".to_string()],
            sources: vec![PluginSearchSourceConfig {
                source_key: "demo:web".to_string(),
                enabled: true,
                fallback_only: false,
                order: 2,
                timeout_secs: 30,
                modes: vec!["fast".to_string(), "balanced".to_string()],
            }],
            ..PluginSearchConfig::default()
        };
        let saved = save_search_config(&db, &config).unwrap();
        assert_eq!(saved, config);
        assert_eq!(get_search_config(&db).unwrap(), config);

        // A generic settings save carrying a stale/empty search config must
        // leave the backend-owned record untouched.
        let mut stale = PluginSettings::default();
        stale.search_config = None;
        save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(get_search_config(&db).unwrap(), config);

        // Validation errors never overwrite the stored config.
        let invalid = PluginSearchConfig {
            default_mode: "turbo".to_string(),
            ..config.clone()
        };
        assert!(save_search_config(&db, &invalid).is_err());
        assert_eq!(get_search_config(&db).unwrap(), config);
    }

    #[test]
    fn plugin_settings_clamp_the_auto_update_interval() {
        let db = test_db();
        let mut settings = PluginSettings::default();

        settings.auto_update_interval_hours = 0;
        assert_eq!(
            save_plugin_settings(&db, &settings)
                .unwrap()
                .auto_update_interval_hours,
            1
        );

        settings.auto_update_interval_hours = 721;
        assert_eq!(
            save_plugin_settings(&db, &settings)
                .unwrap()
                .auto_update_interval_hours,
            720
        );

        settings.auto_update_interval_hours = 12;
        assert_eq!(
            save_plugin_settings(&db, &settings)
                .unwrap()
                .auto_update_interval_hours,
            12
        );
    }

    #[test]
    fn set_last_auto_update_check_at_creates_or_patches_the_settings_row() {
        let db = test_db();
        assert!(get_plugin_settings(&db).unwrap().last_auto_update_check_at.is_none());

        set_last_auto_update_check_at(&db, "2026-11-28T12:00:00Z").unwrap();
        let first = get_plugin_settings(&db).unwrap();
        assert_eq!(
            first.last_auto_update_check_at.as_deref(),
            Some("2026-11-28T12:00:00Z")
        );
        assert_eq!(first.npm_registry, "https://registry.npmjs.org");

        set_last_auto_update_check_at(&db, "2026-11-29T12:00:00Z").unwrap();
        assert_eq!(
            get_plugin_settings(&db)
                .unwrap()
                .last_auto_update_check_at
                .as_deref(),
            Some("2026-11-29T12:00:00Z")
        );
    }

    #[test]
    fn provider_auto_checkin_does_not_clobber_the_update_timestamp() {
        let db = test_db();
        set_last_auto_update_check_at(&db, "2026-11-28T12:00:00Z").unwrap();

        assert!(set_provider_auto_checkin(&db, "demo", true).unwrap());
        let settings = get_plugin_settings(&db).unwrap();
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&true));
        assert_eq!(
            settings.last_auto_update_check_at.as_deref(),
            Some("2026-11-28T12:00:00Z")
        );

        // A settings save must keep both the channel map and the timestamp.
        let mut next = settings.clone();
        next.provider_auto_checkin.clear();
        next.last_auto_update_check_at = None;
        let saved = save_plugin_settings(&db, &next).unwrap();
        assert_eq!(saved.provider_auto_checkin.get("demo"), Some(&true));
        assert_eq!(
            saved.last_auto_update_check_at.as_deref(),
            Some("2026-11-28T12:00:00Z")
        );
    }

    #[test]
    fn provider_auto_checkin_prefers_the_explicit_channel_switch() {
        let db = test_db();

        // A legacy account-level flag turns its channel on while no explicit
        // channel switch exists.
        upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "legacy#2".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "legacy".to_string(),
                auto_checkin: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        // Older rows may not have provider_id; the account key prefix is used.
        upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "prefixed".to_string(),
                plugin_id: "demo-plugin".to_string(),
                auto_checkin: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();

        let resolved = resolve_provider_auto_checkin(&db).unwrap();
        assert_eq!(resolved.get("legacy"), Some(&true));
        assert_eq!(resolved.get("prefixed"), Some(&true));

        // An explicit off switch beats the legacy flag on that channel.
        assert!(!set_provider_auto_checkin(&db, "legacy", false).unwrap());
        let resolved = resolve_provider_auto_checkin(&db).unwrap();
        assert_eq!(resolved.get("legacy"), Some(&false));
        assert_eq!(resolved.get("prefixed"), Some(&true));

        // Saving the runtime settings form must not erase channel switches.
        let mut settings = get_plugin_settings(&db).unwrap();
        settings.npm_registry = "https://registry.npmjs.org".to_string();
        settings.provider_auto_checkin.clear();
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert_eq!(saved.provider_auto_checkin.get("legacy"), Some(&false));
        assert_eq!(
            resolve_provider_auto_checkin(&db).unwrap().get("legacy"),
            Some(&false)
        );
    }

    #[test]
    fn plugin_settings_normalize_reader_runtimes() {
        let db = test_db();
        let mut settings = PluginSettings::default();
        settings.reader_runtimes.insert(
            " NODE ".to_string(),
            "  C:/Program Files/nodejs/node.exe  ".to_string(),
        );
        settings
            .reader_runtimes
            .insert("BUN".to_string(), "   ".to_string());
        settings
            .reader_runtimes
            .insert("python".to_string(), "/usr/bin/python".to_string());
        settings
            .reader_runtimes
            .insert("Binary".to_string(), " /opt/reader ".to_string());
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert_eq!(
            saved.reader_runtimes.get("node").map(String::as_str),
            Some("C:/Program Files/nodejs/node.exe")
        );
        assert_eq!(
            saved.reader_runtimes.get("binary").map(String::as_str),
            Some("/opt/reader")
        );
        assert!(!saved.reader_runtimes.contains_key("bun"));
        assert!(!saved.reader_runtimes.contains_key("python"));
        assert!(saved.reader_runtimes.get("NODE").is_none());
    }

    #[test]
    fn plugin_settings_clamp_host_idle_sleep_minutes() {
        let db = test_db();
        let mut settings = PluginSettings {
            host_idle_sleep_enabled: true,
            host_idle_sleep_minutes: 0,
            ..PluginSettings::default()
        };
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert!(saved.host_idle_sleep_enabled);
        assert_eq!(saved.host_idle_sleep_minutes, 1);
        assert_eq!(get_plugin_settings(&db).unwrap().host_idle_sleep_minutes, 1);

        settings.host_idle_sleep_minutes = 9999;
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert_eq!(saved.host_idle_sleep_minutes, 1440);
        assert_eq!(get_plugin_settings(&db).unwrap().host_idle_sleep_minutes, 1440);

        // The enabled switch comes from the saved form, not the old record.
        settings.host_idle_sleep_enabled = false;
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert!(!saved.host_idle_sleep_enabled);
    }

    #[test]
    fn provider_options_and_account_metas_are_scoped_to_their_kinds() {
        let db = test_db();
        let option =
            set_provider_option(&db, "opencode-zen-free", &json!({ "region": "us" })).unwrap();
        assert_eq!(option.provider_id, "opencode-zen-free");
        assert_eq!(list_provider_options(&db).unwrap().len(), 1);

        let meta = PluginAccountMetaRecord {
            id: "acct-1".to_string(),
            plugin_id: "demo".to_string(),
            display_name: "Primary".to_string(),
            enabled: true,
            sort_index: 2,
            ..PluginAccountMetaRecord::default()
        };
        upsert_account_meta(&db, &meta).unwrap();
        let metas = list_account_metas(&db).unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].display_name, "Primary");
        assert_eq!(metas[0].sort_index, 2);
        assert!(delete_account_meta(&db, "acct-1").unwrap());

        // Account meta and provider option must not leak into installed plugins.
        assert!(list_installed_plugins(&db).unwrap().is_empty());
    }

    fn plugin(id: &str) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: id.to_string(),
            spec: id.to_string(),
            package_name: id.to_string(),
            display_name: id.to_string(),
            version: "1.0.0".to_string(),
            source_type: "npm".to_string(),
            enabled: true,
            ..InstalledPluginRecord::default()
        }
    }

    #[test]
    fn sort_order_is_persisted_and_orders_the_listing() {
        let db = test_db();
        upsert_installed_plugin(&db, &plugin("first")).unwrap();
        upsert_installed_plugin(&db, &plugin("second")).unwrap();
        upsert_installed_plugin(&db, &plugin("third")).unwrap();

        // No explicit order yet: install order, all `None`.
        let listed = list_installed_plugins(&db).unwrap();
        assert_eq!(
            listed.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(),
            vec!["first", "second", "third"]
        );
        assert!(listed.iter().all(|record| record.sort_order.is_none()));

        // An explicit order wins; the unlisted plugin stays after it.
        let reordered = reorder_installed_plugins(
            &db,
            &["third".to_string(), "first".to_string()],
        )
        .unwrap();
        assert_eq!(
            reordered
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            vec!["third", "first", "second"]
        );
        assert_eq!(
            reordered
                .iter()
                .map(|record| record.sort_order)
                .collect::<Vec<_>>(),
            vec![Some(0), Some(1), Some(2)]
        );

        // The order survives a fresh read (the JSON field is camelCase).
        let value = serde_json::to_value(&reordered[0]).unwrap();
        assert_eq!(value["sortOrder"], 0);
        let listed = list_installed_plugins(&db).unwrap();
        assert_eq!(listed[1].sort_order, Some(1));
        assert_eq!(
            listed
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            vec!["third", "first", "second"]
        );
    }

    #[test]
    fn reorder_ignores_duplicate_and_unknown_ids() {
        let db = test_db();
        upsert_installed_plugin(&db, &plugin("alpha")).unwrap();
        upsert_installed_plugin(&db, &plugin("beta")).unwrap();

        let reordered = reorder_installed_plugins(
            &db,
            &[
                "beta".to_string(),
                "beta".to_string(),
                "missing".to_string(),
                "  ".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(reordered.len(), 2);
        assert_eq!(reordered[0].id, "beta");
        assert_eq!(reordered[0].sort_order, Some(0));
        assert_eq!(reordered[1].id, "alpha");
        assert_eq!(reordered[1].sort_order, Some(1));
    }

    #[test]
    fn plugin_settings_preserve_the_model_router_policy() {
        let db = test_db();
        set_model_router_settings(&db, "weighted_round_robin", "disabled", 42).unwrap();
        let stored = get_plugin_settings(&db).unwrap();
        assert_eq!(
            stored.model_router_load_balancer_strategy,
            "weighted_round_robin"
        );
        assert_eq!(stored.model_router_sticky_mode, "disabled");
        // Out-of-range TTLs are clamped by the single writer.
        assert_eq!(stored.model_router_sticky_ttl_secs, 60);

        // A generic settings save (the runtime form) must keep the policy.
        let mut next = stored.clone();
        next.model_router_load_balancer_strategy = "adaptive".to_string();
        next.model_router_sticky_mode = "prefer_previous_channel".to_string();
        next.model_router_sticky_ttl_secs = 1800;
        next.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &next).unwrap();
        assert_eq!(
            saved.model_router_load_balancer_strategy,
            "weighted_round_robin"
        );
        assert_eq!(saved.model_router_sticky_mode, "disabled");
        assert_eq!(saved.model_router_sticky_ttl_secs, 60);
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");
    }

    #[test]
    fn root_compat_setting_has_a_dedicated_writer_and_survives_generic_saves() {
        let db = test_db();
        assert!(!get_model_router_root_compat(&db));

        let saved = set_model_router_settings_with_root_compat(
            &db,
            "adaptive",
            "disabled",
            1800,
            Some(true),
        )
        .unwrap();
        assert!(saved.model_router_root_compat);
        assert!(get_model_router_root_compat(&db));

        // The legacy writer preserves the stored switch.
        set_model_router_settings(&db, "failover", "disabled", 600).unwrap();
        let stored = get_plugin_settings(&db).unwrap();
        assert!(stored.model_router_root_compat);
        assert_eq!(stored.model_router_load_balancer_strategy, "failover");

        // A generic settings save must keep the stored switch.
        let mut next = stored.clone();
        next.model_router_root_compat = false;
        next.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &next).unwrap();
        assert!(saved.model_router_root_compat);
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");

        // None keeps the stored switch; Some(false) clears it.
        let saved = set_model_router_settings_with_root_compat(
            &db,
            "adaptive",
            "disabled",
            1800,
            None,
        )
        .unwrap();
        assert!(saved.model_router_root_compat);
        let saved = set_model_router_settings_with_root_compat(
            &db,
            "adaptive",
            "disabled",
            1800,
            Some(false),
        )
        .unwrap();
        assert!(!saved.model_router_root_compat);
        assert!(!get_model_router_root_compat(&db));
    }

    #[test]
    fn api_key_network_settings_are_validated_and_survive_generic_saves() {
        let db = test_db();
        set_api_key_auth_enabled(&db, true).unwrap();
        let saved = set_api_key_network_access(
            &db,
            true,
            vec![" 192.168.31.3/24 ".to_string(), "fd00::/8".to_string()],
        )
        .unwrap();
        assert!(saved.api_key_auth_enabled);
        assert!(saved.api_key_allow_remote);
        assert_eq!(saved.api_key_allowed_ips, vec!["192.168.31.0/24", "fd00::/8"]);

        // An invalid entry rejects the whole write and changes nothing.
        let error =
            set_api_key_network_access(&db, true, vec!["not-an-ip".to_string()]).unwrap_err();
        assert!(error.contains("not-an-ip"), "{error}");
        let stored = get_plugin_settings(&db).unwrap();
        assert!(stored.api_key_allow_remote);
        assert_eq!(stored.api_key_allowed_ips, vec!["192.168.31.0/24", "fd00::/8"]);

        // The runtime settings form must never clear the network policy.
        let mut next = stored.clone();
        next.api_key_allow_remote = false;
        next.api_key_allowed_ips.clear();
        next.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &next).unwrap();
        assert!(saved.api_key_allow_remote);
        assert_eq!(saved.api_key_allowed_ips, vec!["192.168.31.0/24", "fd00::/8"]);
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");

        // Disabling authentication also disables remote access, but keeps the
        // allowlist so re-enabling is a single toggle.
        let saved = set_api_key_auth_enabled(&db, false).unwrap();
        assert!(!saved.api_key_auth_enabled);
        assert!(!saved.api_key_allow_remote);
        assert_eq!(saved.api_key_allowed_ips, vec!["192.168.31.0/24", "fd00::/8"]);
        assert_eq!(get_plugin_settings(&db).unwrap(), saved);
    }

    #[test]
    fn provider_account_strategy_persists_and_survives_generic_saves() {
        let db = test_db();
        assert_eq!(
            resolve_provider_account_strategy(&db, "demo").unwrap(),
            "round_robin"
        );

        // The canonical spelling is what gets stored and returned.
        assert_eq!(
            set_provider_account_strategy(&db, "demo", "  Sticky ").unwrap(),
            "sticky"
        );
        assert_eq!(
            resolve_provider_account_strategy(&db, "demo").unwrap(),
            "sticky"
        );
        assert_eq!(
            resolve_provider_account_strategy(&db, "never-set").unwrap(),
            "round_robin"
        );
        assert!(set_provider_account_strategy(&db, "demo", "sometimes").is_err());
        assert!(set_provider_account_strategy(&db, "  ", "sticky").is_err());

        // The runtime settings form must not clear the per-provider map.
        let mut settings = get_plugin_settings(&db).unwrap();
        settings.provider_account_strategy.clear();
        settings.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &settings).unwrap();
        assert_eq!(
            saved.provider_account_strategy.get("demo"),
            Some(&"sticky".to_string())
        );
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");
    }

    #[test]
    fn provider_tags_persist_normalize_and_survive_generic_saves() {
        let db = test_db();
        let normalized = set_provider_tags(
            &db,
            " demo ",
            &[
                " vip ".to_string(),
                String::new(),
                "fast".to_string(),
                "vip".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(normalized, vec!["vip", "fast"]);
        let settings = get_plugin_settings(&db).unwrap();
        assert_eq!(
            settings.provider_tags.get("demo"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );

        // Invalid tags are rejected and leave the stored list untouched.
        let too_long = "x".repeat(crate::plugins::types::MAX_CHANNEL_TAG_CHARS + 1);
        assert!(set_provider_tags(&db, "demo", &[too_long]).is_err());
        assert!(set_provider_tags(&db, "  ", &["vip".to_string()]).is_err());
        assert_eq!(
            get_plugin_settings(&db).unwrap().provider_tags.get("demo"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );

        // The runtime settings form must not clear the tag map.
        let mut stale = get_plugin_settings(&db).unwrap();
        stale.provider_tags.clear();
        stale.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(
            saved.provider_tags.get("demo"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");

        // An empty list removes the provider entry entirely.
        assert!(set_provider_tags(&db, "demo", &["  ".to_string()]).unwrap().is_empty());
        assert!(!get_plugin_settings(&db)
            .unwrap()
            .provider_tags
            .contains_key("demo"));
    }

    #[test]
    fn provider_rate_limits_persist_normalize_and_survive_generic_saves() {
        use crate::plugins::channel_rate_limit::{RateLimitScope, RateLimitWindowMode};
        let db = test_db();
        let config = ChannelRateLimitConfig {
            scope: RateLimitScope::PerCredential,
            window_mode: RateLimitWindowMode::Sliding,
            rpm: Some(10),
            rph: Some(100),
            rpd: Some(1000),
            tpm: Some(5000),
            max_concurrent: Some(2),
            queue_size: Some(3),
            queue_timeout_ms: Some(1500),
            model_rules: Vec::new(),
        };
        let saved = set_provider_rate_limit(&db, " demo ", Some(config.clone())).unwrap();
        assert_eq!(saved, Some(config.clone()));
        assert_eq!(
            get_plugin_settings(&db)
                .unwrap()
                .provider_rate_limits
                .get("demo"),
            Some(&config)
        );
        assert_eq!(
            get_provider_rate_limit(&db, " demo ").unwrap(),
            Some(config.clone())
        );
        assert_eq!(get_provider_rate_limit(&db, "missing").unwrap(), None);
        assert_eq!(get_provider_rate_limit(&db, "  ").unwrap(), None);

        // Zero values normalize to unset and an all-empty config removes the entry.
        let cleared = set_provider_rate_limit(
            &db,
            "demo",
            Some(ChannelRateLimitConfig {
                rpm: Some(0),
                max_concurrent: Some(0),
                ..ChannelRateLimitConfig::default()
            }),
        )
        .unwrap();
        assert_eq!(cleared, None);
        assert!(!get_plugin_settings(&db)
            .unwrap()
            .provider_rate_limits
            .contains_key("demo"));

        // Queue options without maxConcurrent are rejected and leave storage untouched.
        let error = set_provider_rate_limit(
            &db,
            "demo",
            Some(ChannelRateLimitConfig {
                queue_size: Some(2),
                ..ChannelRateLimitConfig::default()
            }),
        )
        .unwrap_err();
        assert!(error.contains("maxConcurrent"), "{error}");
        assert!(set_provider_rate_limit(&db, "  ", Some(config.clone())).is_err());
        assert!(!get_plugin_settings(&db)
            .unwrap()
            .provider_rate_limits
            .contains_key("demo"));

        set_provider_rate_limit(&db, "demo", Some(config.clone())).unwrap();
        set_provider_rate_limit(
            &db,
            "other",
            Some(ChannelRateLimitConfig {
                rpm: Some(5),
                ..ChannelRateLimitConfig::default()
            }),
        )
        .unwrap();

        // The runtime settings form must not clear the rate limit map.
        let mut stale = get_plugin_settings(&db).unwrap();
        stale.provider_rate_limits.clear();
        stale.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(
            saved.provider_rate_limits.get("demo"),
            Some(&config)
        );
        assert_eq!(
            saved.provider_rate_limits.get("other"),
            Some(&ChannelRateLimitConfig {
                rpm: Some(5),
                ..ChannelRateLimitConfig::default()
            })
        );
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");
    }

    #[test]
    fn provider_request_overlays_persist_normalize_and_survive_generic_saves() {
        use crate::coding::proxy_gateway::types::ReasoningEffortMappingRule;
        let db = test_db();

        // Unknown providers and blank ids yield empty defaults.
        assert_eq!(
            get_provider_request_overlays(&db, "missing").unwrap(),
            PluginProviderRequestOverlays::default()
        );
        assert_eq!(
            get_provider_request_overlays(&db, "  ").unwrap(),
            PluginProviderRequestOverlays::default()
        );

        let saved = set_provider_overrides(
            &db,
            " demo ",
            vec![
                CustomHeaderOverride {
                    op: " SET ".to_string(),
                    name: " X-Test ".to_string(),
                    value: " one ".to_string(),
                    from: String::new(),
                    to: String::new(),
                },
                CustomHeaderOverride {
                    op: "delete".to_string(),
                    name: " ".to_string(),
                    ..CustomHeaderOverride::default()
                },
            ],
            vec![CustomBodyOverride {
                op: " SET ".to_string(),
                path: " a.b ".to_string(),
                value: Some(json!(1)),
                ..CustomBodyOverride::default()
            }],
        )
        .unwrap();
        assert_eq!(saved.header_overrides.len(), 1);
        assert_eq!(saved.header_overrides[0].op, "set");
        assert_eq!(saved.header_overrides[0].name, "X-Test");
        assert_eq!(saved.header_overrides[0].value, "one");
        assert_eq!(saved.body_overrides.len(), 1);
        assert_eq!(saved.body_overrides[0].op, "set");
        assert_eq!(saved.body_overrides[0].path, "a.b");
        assert_eq!(
            get_provider_request_overlays(&db, "demo").unwrap(),
            PluginProviderRequestOverlays {
                header_overrides: saved.header_overrides.clone(),
                body_overrides: saved.body_overrides.clone(),
                transform_options: CustomTransformOptions::default(),
            }
        );

        // Invalid body overrides / blank ids are rejected without writing.
        assert!(set_provider_overrides(
            &db,
            "demo",
            Vec::new(),
            vec![CustomBodyOverride {
                op: "bogus".to_string(),
                ..CustomBodyOverride::default()
            }],
        )
        .is_err());
        assert!(set_provider_overrides(&db, "  ", Vec::new(), Vec::new()).is_err());
        assert_eq!(
            get_provider_request_overlays(&db, "demo")
                .unwrap()
                .body_overrides,
            saved.body_overrides
        );

        // Transform options trim mappings, drop blank rows and reject duplicates.
        let normalized = set_provider_transform_options(
            &db,
            "demo",
            CustomTransformOptions {
                force_array_inputs: true,
                reasoning_effort_mapping: vec![
                    ReasoningEffortMappingRule {
                        from: " HIGH ".to_string(),
                        to: " max ".to_string(),
                    },
                    ReasoningEffortMappingRule {
                        from: " ".to_string(),
                        to: "low".to_string(),
                    },
                ],
                ..CustomTransformOptions::default()
            },
        )
        .unwrap();
        assert!(normalized.force_array_inputs);
        assert_eq!(
            normalized.reasoning_effort_mapping,
            vec![ReasoningEffortMappingRule {
                from: "HIGH".to_string(),
                to: "max".to_string(),
            }]
        );
        assert!(set_provider_transform_options(
            &db,
            "demo",
            CustomTransformOptions {
                reasoning_effort_mapping: vec![
                    ReasoningEffortMappingRule {
                        from: "high".to_string(),
                        to: "one".to_string(),
                    },
                    ReasoningEffortMappingRule {
                        from: "HIGH".to_string(),
                        to: "two".to_string(),
                    },
                ],
                ..CustomTransformOptions::default()
            },
        )
        .is_err());
        assert_eq!(
            get_provider_request_overlays(&db, "demo")
                .unwrap()
                .transform_options,
            normalized
        );

        // A generic settings save must preserve all three overlay maps.
        let mut stale = get_plugin_settings(&db).unwrap();
        stale.provider_header_overrides.clear();
        stale.provider_body_overrides.clear();
        stale.provider_transform_options.clear();
        stale.npm_registry = "https://registry.npmmirror.com".to_string();
        let stored = save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(stored.provider_header_overrides.get("demo"), Some(&saved.header_overrides));
        assert_eq!(stored.provider_body_overrides.get("demo"), Some(&saved.body_overrides));
        assert_eq!(stored.provider_transform_options.get("demo"), Some(&normalized));
        assert_eq!(stored.npm_registry, "https://registry.npmmirror.com");

        // Empty lists / no-op transform options remove the provider entries.
        let cleared = set_provider_overrides(&db, "demo", Vec::new(), Vec::new()).unwrap();
        assert!(cleared.header_overrides.is_empty());
        assert!(cleared.body_overrides.is_empty());
        let cleared_options =
            set_provider_transform_options(&db, "demo", CustomTransformOptions::default()).unwrap();
        assert!(cleared_options.is_empty());
        let settings = get_plugin_settings(&db).unwrap();
        assert!(!settings.provider_header_overrides.contains_key("demo"));
        assert!(!settings.provider_body_overrides.contains_key("demo"));
        assert!(!settings.provider_transform_options.contains_key("demo"));
        assert_eq!(
            get_provider_request_overlays(&db, "demo").unwrap(),
            PluginProviderRequestOverlays::default()
        );
    }

    #[test]
    fn bulk_manage_provider_tags_adds_removes_and_reports_every_target() {
        let db = test_db();
        set_provider_tags(&db, "alpha", &["vip".to_string(), "cn".to_string()]).unwrap();
        set_provider_tags(&db, "untouched", &["keep".to_string()]).unwrap();

        let updated = bulk_manage_provider_tags(
            &db,
            &[
                " alpha ".to_string(),
                "beta".to_string(),
                "alpha".to_string(),
                "  ".to_string(),
            ],
            &[" vip ".to_string(), "fast".to_string(), "fast".to_string()],
            &["cn".to_string()],
        )
        .unwrap();

        assert_eq!(
            updated.get("alpha"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );
        // A provider with no stored tags still receives the added tags.
        assert_eq!(
            updated.get("beta"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );
        assert_eq!(updated.len(), 2);
        let settings = get_plugin_settings(&db).unwrap();
        assert_eq!(
            settings.provider_tags.get("alpha"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );
        assert_eq!(
            settings.provider_tags.get("beta"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );
        assert_eq!(
            settings.provider_tags.get("untouched"),
            Some(&vec!["keep".to_string()])
        );

        // Removing every tag keeps the key in the result but cleans the map.
        let updated = bulk_manage_provider_tags(
            &db,
            &["alpha".to_string(), "missing".to_string()],
            &[],
            &["vip".to_string(), "fast".to_string()],
        )
        .unwrap();
        assert_eq!(updated.get("alpha"), Some(&Vec::new()));
        assert_eq!(updated.get("missing"), Some(&Vec::new()));
        assert!(!get_plugin_settings(&db)
            .unwrap()
            .provider_tags
            .contains_key("alpha"));
        assert!(!get_plugin_settings(&db)
            .unwrap()
            .provider_tags
            .contains_key("missing"));

        // Exceeding the limit fails the whole call without partial writes.
        set_provider_tags(&db, "beta", &[]).unwrap();
        let full: Vec<String> = (0..crate::plugins::types::MAX_CHANNEL_TAGS)
            .map(|index| format!("full-{index}"))
            .collect();
        set_provider_tags(&db, "full", &full).unwrap();
        let error = bulk_manage_provider_tags(
            &db,
            &["beta".to_string(), "full".to_string()],
            &["one-too-many".to_string()],
            &[],
        )
        .unwrap_err();
        assert!(error.contains("Too many"), "{error}");
        let settings = get_plugin_settings(&db).unwrap();
        assert!(!settings.provider_tags.contains_key("beta"));
        assert_eq!(settings.provider_tags.get("full"), Some(&full));

        assert!(bulk_manage_provider_tags(&db, &[], &["vip".to_string()], &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn provider_and_account_proxies_persist_and_survive_generic_saves() {
        let db = test_db();

        // Channel-level proxy selection.
        set_provider_proxy(&db, " demo ", Some(ProxySelection::profile("p1"))).unwrap();
        assert_eq!(
            get_plugin_settings(&db)
                .unwrap()
                .provider_proxies
                .get("demo"),
            Some(&ProxySelection::profile("p1"))
        );
        // `inherit` normalizes to None and removes the stored entry.
        set_provider_proxy(&db, "demo", Some(ProxySelection::inherit())).unwrap();
        assert!(!get_plugin_settings(&db)
            .unwrap()
            .provider_proxies
            .contains_key("demo"));
        // Profile mode requires an id; invalid provider ids are rejected.
        assert!(set_provider_proxy(&db, "demo", Some(ProxySelection::profile("  "))).is_err());
        assert!(set_provider_proxy(&db, "  ", Some(ProxySelection::direct())).is_err());
        set_provider_proxy(&db, "demo", Some(ProxySelection::system())).unwrap();
        set_provider_proxy(&db, "other", Some(ProxySelection::direct())).unwrap();

        // The runtime settings form must not clear the proxy map.
        let mut stale = get_plugin_settings(&db).unwrap();
        stale.provider_proxies.clear();
        stale.npm_registry = "https://registry.npmmirror.com".to_string();
        let saved = save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(
            saved.provider_proxies.get("demo"),
            Some(&ProxySelection::system())
        );
        assert_eq!(
            saved.provider_proxies.get("other"),
            Some(&ProxySelection::direct())
        );
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");

        // Account-level proxy override, creating the metadata row when missing.
        set_account_proxy(
            &db,
            "demo",
            "demo#2",
            Some(ProxySelection::profile("p2")),
        )
        .unwrap();
        let metas = list_account_metas(&db).unwrap();
        let meta = metas.iter().find(|meta| meta.id == "demo#2").unwrap();
        assert_eq!(meta.provider_id, "demo");
        assert_eq!(meta.proxy, Some(ProxySelection::profile("p2")));

        // Updating keeps other metadata fields and can clear the override.
        set_account_proxy(&db, "demo", "demo#2", Some(ProxySelection::direct())).unwrap();
        let metas = list_account_metas(&db).unwrap();
        assert_eq!(
            metas.iter().find(|meta| meta.id == "demo#2").unwrap().proxy,
            Some(ProxySelection::direct())
        );
        set_account_proxy(&db, "demo", "demo#2", None).unwrap();
        let metas = list_account_metas(&db).unwrap();
        assert_eq!(
            metas.iter().find(|meta| meta.id == "demo#2").unwrap().proxy,
            None
        );
        assert!(set_account_proxy(&db, "demo", "  ", None).is_err());
    }

    #[test]
    fn auth_lock_file_is_created_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();

        let lock = acquire_auth_file_lock(&paths).unwrap();
        assert!(paths.auth_lock_path().exists());
        drop(lock);
        assert!(!paths.auth_lock_path().exists());
    }

    #[test]
    fn auth_lock_recovers_a_stale_lock_file() {
        let root = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(root.path());
        paths.ensure_dirs().unwrap();
        let lock_path = paths.auth_lock_path();
        fs::write(&lock_path, b"left by a dead host").unwrap();
        let file = fs::File::options().write(true).open(&lock_path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        drop(file);

        let lock = acquire_auth_file_lock(&paths).expect("stale lock must be reclaimed");
        assert!(lock_path.exists());
        drop(lock);
        assert!(!lock_path.exists());
    }

    #[test]
    fn list_sort_settings_update_independently_and_normalize() {
        let db = test_db();
        let defaults = get_plugin_settings(&db).unwrap();
        assert_eq!(defaults.channel_sort_mode, "default");
        assert!(defaults.channel_order.is_empty());
        assert_eq!(defaults.page_sort_mode, "default");
        assert!(defaults.page_order.is_empty());
        let default_state = PluginListSortState::default();
        assert_eq!(default_state.sort_mode, "default");
        assert!(default_state.order.is_empty());

        // Sort mode only.
        let state = set_channel_sort(&db, Some(" name_asc "), None).unwrap();
        assert_eq!(
            state,
            PluginListSortState {
                sort_mode: "name_asc".to_string(),
                order: Vec::new(),
            }
        );

        // Order only keeps the stored mode; entries are trimmed, blanks are
        // dropped and duplicates collapse in first-seen order.
        let state = set_channel_sort(
            &db,
            None,
            Some(&[
                " beta ".to_string(),
                String::new(),
                "   ".to_string(),
                "alpha".to_string(),
                "beta".to_string(),
            ]),
        )
        .unwrap();
        assert_eq!(state.sort_mode, "name_asc");
        assert_eq!(state.order, vec!["beta", "alpha"]);

        // An invalid mode falls back to default; both fields can change at once.
        let state =
            set_channel_sort(&db, Some("size_desc"), Some(&[" gamma ".to_string()])).unwrap();
        assert_eq!(state.sort_mode, "default");
        assert_eq!(state.order, vec!["gamma"]);
        let state = set_channel_sort(&db, Some("   "), None).unwrap();
        assert_eq!(state.sort_mode, "default");
        assert_eq!(state.order, vec!["gamma"]);

        // Switching from custom to default keeps the saved order.
        let state = set_channel_sort(&db, Some("custom"), None).unwrap();
        assert_eq!(state.sort_mode, "custom");
        assert_eq!(state.order, vec!["gamma"]);
        let state = set_channel_sort(&db, Some("default"), None).unwrap();
        assert_eq!(state.sort_mode, "default");
        assert_eq!(state.order, vec!["gamma"]);

        let settings = get_plugin_settings(&db).unwrap();
        assert_eq!(settings.channel_sort_mode, "default");
        assert_eq!(settings.channel_order, vec!["gamma"]);
        assert_eq!(settings.page_sort_mode, "default");
        assert!(settings.page_order.is_empty());

        // Page sort is independent from channel sort.
        let state = set_page_sort(&db, Some("name_desc"), None).unwrap();
        assert_eq!(
            state,
            PluginListSortState {
                sort_mode: "name_desc".to_string(),
                order: Vec::new(),
            }
        );
        let state = set_page_sort(
            &db,
            None,
            Some(&[
                "demo:one".to_string(),
                "demo:one".to_string(),
                "other:two".to_string(),
            ]),
        )
        .unwrap();
        assert_eq!(state.sort_mode, "name_desc");
        assert_eq!(state.order, vec!["demo:one", "other:two"]);
        // Switching to default keeps the saved order; it is only ignored when
        // rendering. An empty custom order clears it.
        let state = set_page_sort(&db, Some("default"), None).unwrap();
        assert_eq!(state.sort_mode, "default");
        assert_eq!(state.order, vec!["demo:one", "other:two"]);
        let state = set_page_sort(&db, Some("custom"), Some(&[])).unwrap();
        assert_eq!(state.sort_mode, "custom");
        assert!(state.order.is_empty());

        let settings = get_plugin_settings(&db).unwrap();
        assert_eq!(settings.channel_sort_mode, "default");
        assert_eq!(settings.channel_order, vec!["gamma"]);
        assert_eq!(settings.page_sort_mode, "custom");
        assert!(settings.page_order.is_empty());
    }

    #[test]
    fn generic_settings_save_preserves_list_sort_state() {
        let db = test_db();
        set_channel_sort(
            &db,
            Some("name_asc"),
            Some(&["beta".to_string(), "alpha".to_string()]),
        )
        .unwrap();
        set_page_sort(&db, Some("name_desc"), Some(&["demo:pages".to_string()])).unwrap();

        // A stale snapshot (for example the runtime settings form) must not
        // overwrite the backend-owned sort state.
        let mut stale = PluginSettings::default();
        stale.npm_registry = "https://registry.npmmirror.com".to_string();
        stale.channel_sort_mode = "custom".to_string();
        stale.channel_order = vec!["stale-channel".to_string()];
        stale.page_sort_mode = "name_asc".to_string();
        stale.page_order = vec!["stale:page".to_string()];
        let saved = save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");
        assert_eq!(saved.channel_sort_mode, "name_asc");
        assert_eq!(saved.channel_order, vec!["beta", "alpha"]);
        assert_eq!(saved.page_sort_mode, "name_desc");
        assert_eq!(saved.page_order, vec!["demo:pages"]);

        let stored = get_plugin_settings(&db).unwrap();
        assert_eq!(stored.channel_sort_mode, "name_asc");
        assert_eq!(stored.channel_order, vec!["beta", "alpha"]);
        assert_eq!(stored.page_sort_mode, "name_desc");
        assert_eq!(stored.page_order, vec!["demo:pages"]);
    }

    #[test]
    fn task_list_sort_settings_update_independently_and_normalize() {
        let db = test_db();
        let defaults = get_plugin_settings(&db).unwrap();
        assert_eq!(defaults.task_sort_mode, "default");
        assert!(defaults.task_order.is_empty());
        assert_eq!(defaults.task_template_sort_mode, "default");
        assert!(defaults.task_template_order.is_empty());

        // Task instance sort: mode only keeps the stored order.
        let state = set_task_sort(&db, Some(" custom "), None).unwrap();
        assert_eq!(
            state,
            PluginListSortState {
                sort_mode: "custom".to_string(),
                order: Vec::new(),
            }
        );
        // Order only keeps the stored mode; entries are trimmed, blanks are
        // dropped and duplicates collapse in first-seen order.
        let state = set_task_sort(
            &db,
            None,
            Some(&[
                " task-b ".to_string(),
                String::new(),
                "   ".to_string(),
                "task-a".to_string(),
                "task-b".to_string(),
            ]),
        )
        .unwrap();
        assert_eq!(state.sort_mode, "custom");
        assert_eq!(state.order, vec!["task-b", "task-a"]);
        // An invalid mode falls back to default.
        let state = set_task_sort(&db, Some("size_desc"), None).unwrap();
        assert_eq!(state.sort_mode, "default");
        assert_eq!(state.order, vec!["task-b", "task-a"]);

        // Template & script sort is independent from task instance sort.
        let state = set_task_template_sort(&db, Some("custom"), None).unwrap();
        assert_eq!(
            state,
            PluginListSortState {
                sort_mode: "custom".to_string(),
                order: Vec::new(),
            }
        );
        let state = set_task_template_sort(
            &db,
            None,
            Some(&[
                " script:one ".to_string(),
                "manifest:plugin:task".to_string(),
                "script:one".to_string(),
            ]),
        )
        .unwrap();
        assert_eq!(state.sort_mode, "custom");
        assert_eq!(state.order, vec!["script:one", "manifest:plugin:task"]);
        let state = set_task_template_sort(&db, Some("   "), None).unwrap();
        assert_eq!(state.sort_mode, "default");
        assert_eq!(state.order, vec!["script:one", "manifest:plugin:task"]);

        let settings = get_plugin_settings(&db).unwrap();
        assert_eq!(settings.task_sort_mode, "default");
        assert_eq!(settings.task_order, vec!["task-b", "task-a"]);
        assert_eq!(settings.task_template_sort_mode, "default");
        assert_eq!(
            settings.task_template_order,
            vec!["script:one", "manifest:plugin:task"]
        );
        assert_eq!(settings.channel_sort_mode, "default");
        assert!(settings.channel_order.is_empty());
        assert_eq!(settings.page_sort_mode, "default");
        assert!(settings.page_order.is_empty());
    }

    #[test]
    fn generic_settings_save_preserves_task_list_sort_state() {
        let db = test_db();
        set_task_sort(
            &db,
            Some("custom"),
            Some(&["task-b".to_string(), "task-a".to_string()]),
        )
        .unwrap();
        set_task_template_sort(
            &db,
            Some("custom"),
            Some(&["script:one".to_string(), "manifest:plugin:task".to_string()]),
        )
        .unwrap();

        // A stale snapshot (for example the runtime settings form) must not
        // overwrite the backend-owned sort state.
        let mut stale = PluginSettings::default();
        stale.npm_registry = "https://registry.npmmirror.com".to_string();
        stale.task_sort_mode = "default".to_string();
        stale.task_order = vec!["stale-task".to_string()];
        stale.task_template_sort_mode = "default".to_string();
        stale.task_template_order = vec!["stale-template".to_string()];
        let saved = save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(saved.npm_registry, "https://registry.npmmirror.com");
        assert_eq!(saved.task_sort_mode, "custom");
        assert_eq!(saved.task_order, vec!["task-b", "task-a"]);
        assert_eq!(saved.task_template_sort_mode, "custom");
        assert_eq!(
            saved.task_template_order,
            vec!["script:one", "manifest:plugin:task"]
        );

        let stored = get_plugin_settings(&db).unwrap();
        assert_eq!(stored.task_sort_mode, "custom");
        assert_eq!(stored.task_order, vec!["task-b", "task-a"]);
        assert_eq!(stored.task_template_sort_mode, "custom");
        assert_eq!(
            stored.task_template_order,
            vec!["script:one", "manifest:plugin:task"]
        );
    }

    #[test]
    fn manifest_task_dismissals_dedupe_preserve_order_and_survive_settings_saves() {
        let db = test_db();
        mark_manifest_task_dismissed(&db, "plugin-a", "task-1").unwrap();
        mark_manifest_task_dismissed(&db, "plugin-b", "task-2").unwrap();
        mark_manifest_task_dismissed(&db, "plugin-a", "task-1").unwrap();
        mark_manifest_task_dismissed(&db, "plugin-a", "task-3").unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["plugin-a:task-1", "plugin-b:task-2", "plugin-a:task-3"]
        );

        let mut stale = PluginSettings::default();
        stale.dismissed_manifest_tasks = vec!["stale:task".to_string()];
        save_plugin_settings(&db, &stale).unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["plugin-a:task-1", "plugin-b:task-2", "plugin-a:task-3"]
        );

        clear_manifest_task_dismissed(&db, "plugin-a", "task-1").unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["plugin-b:task-2", "plugin-a:task-3"]
        );
        clear_dismissed_manifest_tasks_for_plugin(&db, "plugin-a").unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["plugin-b:task-2"]
        );
    }
}
