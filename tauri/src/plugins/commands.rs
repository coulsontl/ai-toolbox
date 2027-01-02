//! Tauri commands for the gateway plugin system.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::host::{AppHandle, Emitter, Manager, State};
use serde_json::{json, Value};

use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomHeaderOverride, CustomTransformOptions,
};
use crate::db::SqliteDbState;
use crate::settings::proxy_pool::ProxySelection;

use super::background_tasks;
use super::bun_host::auth::{self, PluginAccountSummary};
use super::bun_host::{BunHostStatus, RuntimeLogEntry};
use super::bun_runtime::{BunPathProbe, BunRuntimeStatus};
use super::channel_rate_limit::{
    account_subject_key, credential_subject_key, ChannelRateLimitConfig, ChannelRateLimitStatus,
};
use super::credential_schedule::{schedule_strategy_or_default, DEFAULT_SCHEDULE_STRATEGY};
use super::dist;
use super::extension_fs::{self, ExtensionFsRequest, ExtensionSqliteRequest};
use super::extension_net::{self, ExtensionNetRequest};
use super::extension_process::{self, ExtensionProcessPrepareRequest, PreparedProcessRequest};
use super::extension_tray;
use super::extension_webview::{self, ExtensionWebviewBounds};
use super::gateway_bridge;
use super::git_plugin::BeforeReplaceHook;
use super::installer;
use super::market;
use super::middleware_rt::stats::MiddlewareStateView;
use super::page_bridge;
use super::page_storage;
use super::reader;
use super::search_hub;
use super::search_hub::types::{
    PluginSearchCacheClearResult, PluginSearchConfig, PluginSearchListingView,
    PluginSearchSourceView, PluginWebFetchRequest, PluginWebFetchResponse,
    PluginWebSearchRequest, PluginWebSearchResponse,
};
use super::store;
use super::tasks;
use super::tools_mcp;
use super::types::{
    empty_json_object, normalize_channel_tags, normalize_channel_tags_lenient,
    BulkManageChannelTagsInput, BulkManageChannelTagsResult, DeclaredFsRootStatus,
    ExtensionFsGrant, ExtensionProcessGrant, ExtensionTrayItemsSnapshot, GatewayHookStateDto,
    InstalledPluginRecord, MarketPluginListing, MarketSourceRecord, PluginAccountMetaRecord,
    PluginKind, PluginListSortState, PluginPagePolicyPatch, PluginPagePolicyView,
    PluginPageSession, PluginProviderOptionValue, PluginProviderOverrides, PluginSettings,
    PluginToolDto,
    PluginToolsSummaryDto, PluginTrayMenuItem, ReaderProbeInput, ReaderProbeResult,
    ReaderRuntimePathProbe, RegisteredPluginAction, RegisteredPluginGatewayWidget,
    RegisteredPluginPage, RegisteredPluginPanel, RegisteredPluginReader, RegisteredPluginTab,
};
use super::updater::{self, PluginUpdateSummary};
use super::{PluginManager, PluginManagerState};

pub(super) fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

fn provider_options_value(db: &SqliteDbState) -> Result<Value, String> {
    let mut map = serde_json::Map::new();
    for option in store::list_provider_options(db)? {
        map.insert(option.provider_id, option.options);
    }
    Ok(Value::Object(map))
}

/// Merge each provider's persisted option values into the host listing, so the
/// UI restores its switches after a page reload instead of assuming defaults.
fn attach_provider_option_values(db: &SqliteDbState, listing: Value) -> Result<Value, String> {
    let saved = store::list_provider_options(db)?
        .into_iter()
        .map(|option| (option.provider_id, option.options))
        .collect::<HashMap<_, _>>();
    let Some(rows) = listing.as_array() else {
        return Ok(listing);
    };
    let rows = rows
        .iter()
        .map(|row| {
            let mut row = row.clone();
            if let Some(object) = row.as_object_mut() {
                let provider_id = object
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let values = saved
                    .get(&provider_id)
                    .cloned()
                    .unwrap_or_else(empty_json_object);
                object.insert("optionValues".to_string(), values);
            }
            row
        })
        .collect::<Vec<_>>();
    Ok(Value::Array(rows))
}

/// Attach the effective channel-level settings to each provider row: the auto
/// check-in switch (including the legacy account-level fallback) and the
/// account scheduling strategy. Both are persisted outside the host listing,
/// so they must be merged in here for every provider list response.
fn attach_provider_settings(db: &SqliteDbState, listing: Value) -> Result<Value, String> {
    let switches = store::resolve_provider_auto_checkin(db)?;
    let installed_records = store::list_installed_plugins(db)?;
    let settings = store::get_plugin_settings(db)?;
    let strategies = settings.provider_account_strategy;
    let provider_tags = settings.provider_tags;
    let provider_proxies = settings.provider_proxies;
    let provider_rate_limits = settings.provider_rate_limits;
    let provider_header_overrides = settings.provider_header_overrides;
    let provider_body_overrides = settings.provider_body_overrides;
    let provider_transform_options = settings.provider_transform_options;
    let Some(rows) = listing.as_array() else {
        return Ok(listing);
    };
    let rows = rows
        .iter()
        .map(|row| {
            let mut row = row.clone();
            if let Some(object) = row.as_object_mut() {
                let provider_id = object
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let enabled = switches.get(&provider_id).copied().unwrap_or(false);
                object.insert("autoCheckin".to_string(), Value::Bool(enabled));
                let strategy = strategies
                    .get(&provider_id)
                    .map(|strategy| schedule_strategy_or_default(strategy))
                    .unwrap_or(DEFAULT_SCHEDULE_STRATEGY);
                object.insert(
                    "accountStrategy".to_string(),
                    Value::String(strategy.to_string()),
                );
                let tags = normalize_channel_tags_lenient(
                    provider_tags
                        .get(&provider_id)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]),
                );
                object.insert(
                    "tags".to_string(),
                    Value::Array(tags.into_iter().map(Value::String).collect()),
                );
                let proxy = provider_proxies
                    .get(&provider_id)
                    .and_then(|selection| serde_json::to_value(selection).ok())
                    .unwrap_or(Value::Null);
                object.insert("proxy".to_string(), proxy);
                let rate_limit = provider_rate_limits
                    .get(&provider_id)
                    .and_then(|config| serde_json::to_value(config).ok())
                    .unwrap_or(Value::Null);
                object.insert("rateLimit".to_string(), rate_limit);
                let header_overrides = provider_header_overrides
                    .get(&provider_id)
                    .and_then(|rows| serde_json::to_value(rows).ok())
                    .unwrap_or_else(|| Value::Array(Vec::new()));
                object.insert("headerOverrides".to_string(), header_overrides);
                let body_overrides = provider_body_overrides
                    .get(&provider_id)
                    .and_then(|rows| serde_json::to_value(rows).ok())
                    .unwrap_or_else(|| Value::Array(Vec::new()));
                object.insert("bodyOverrides".to_string(), body_overrides);
                let transform_options = provider_transform_options
                    .get(&provider_id)
                    .cloned()
                    .unwrap_or_default();
                object.insert(
                    "transformOptions".to_string(),
                    serde_json::to_value(&transform_options)
                        .unwrap_or_else(|_| empty_json_object()),
                );
                let row_spec = object
                    .get("spec")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let metadata = gateway_bridge::provider_installed_metadata(
                    &installed_records,
                    &provider_id,
                    row_spec.as_deref(),
                );
                object.insert("risk".to_string(), Value::Bool(metadata.risk));
                object.insert(
                    "riskNote".to_string(),
                    metadata
                        .risk_note
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
                object.insert(
                    "localFolder".to_string(),
                    Value::Bool(metadata.local_folder),
                );
            }
            row
        })
        .collect::<Vec<_>>();
    Ok(Value::Array(rows))
}

fn installed_by_package(
    db: &SqliteDbState,
) -> Result<HashMap<String, InstalledPluginRecord>, String> {
    Ok(store::list_installed_plugins(db)?
        .into_iter()
        .filter(|record| !record.package_name.is_empty())
        .map(|record| (record.package_name.clone(), record))
        .collect())
}

pub(crate) async fn reload_runtimes(manager: &PluginManagerState) {
    reload_runtimes_inner(manager, None, true).await;
}

/// Stop runtimes that may hold a plugin's files open on Windows before its
/// installed directory is replaced. When `plugin_id` is unknown (for example a
/// reinstall that switches source types before the package name is read), every
/// runtime is stopped so no stale handle blocks the replacement.
pub(super) async fn stop_runtimes_before_plugin_replace(
    manager: &PluginManagerState,
    app: Option<&AppHandle>,
    plugin_id: Option<&str>,
) {
    match plugin_id {
        Some(id) => {
            manager.readers().cancel_for_plugin(id);
            tasks::scheduler::stop_tasks_for_plugin(manager, id);
            if let Some(app) = app {
                extension_webview::destroy_for_plugin(app, id).await;
            }
        }
        None => {
            manager.readers().cancel_all();
            manager.tasks().stop_all();
            if let Some(app) = app {
                extension_webview::destroy_all(app).await;
            }
        }
    }
    manager.host().stop_for_plugin_removal().await;
}

/// Reload every runtime after one plugin changed.
///
/// A change scoped to one plugin only cancels that plugin's reader workers;
/// unrelated plugins keep their running sidecars and in-flight reads. A full
/// reload (`changed_plugin_id == None`) still cancels every reader worker.
/// `notify_plugins_changed` skips the Bun host when its plugin/fingerprint
/// signature did not change, so pure reader/agent/middleware/page edits cost
/// no restart.
pub(crate) async fn reload_runtimes_for_plugin(
    manager: &PluginManagerState,
    changed_plugin_id: Option<&str>,
) {
    reload_runtimes_inner(manager, changed_plugin_id, false).await;
}

async fn reload_runtimes_inner(
    manager: &PluginManagerState,
    changed_plugin_id: Option<&str>,
    force_bun_restart: bool,
) {
    // Reader workers may hold plugin code and open file handles; a plugin set
    // change always terminates the affected workers before the reload.
    match changed_plugin_id {
        Some(plugin_id) => manager.readers().cancel_for_plugin(plugin_id),
        None => manager.readers().cancel_all(),
    }
    manager.agents().invalidate();
    // Keep the Skills/MCP runtime tool snapshot in step with install, uninstall
    // and enable toggles.
    crate::coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(manager);
    manager.sync_model_router_root_compat();
    manager.gateway().clear_provider_cache();
    // Plugin search APIs may have been added, removed or disabled; cached
    // queries would otherwise keep returning results from the old source set.
    manager.search_hub().clear_cache();
    manager.middleware().reload().await;
    if let Err(error) = manager.page_server().sync_enabled_plugins(manager.db()) {
        log::warn!("revoking plugin page tokens after a plugin change failed: {error}");
    }
    let host_result = if force_bun_restart {
        manager.host().notify_plugins_changed_force().await
    } else {
        manager.host().notify_plugins_changed().await
    };
    if let Err(error) = host_result {
        log::warn!("plugin host restart after a plugin change failed: {error}");
    }
    // A probe that started between the early clear and the host restart can
    // have stored the previous provider set; drop it once the host is back.
    manager.gateway().clear_provider_cache();
}

/// Keep the scheduled tasks materialized from `aiToolbox.tasks` in sync with
/// the installed records. A sync failure must never block an install or a
/// reload: the package itself is still valid, only its tasks are stale.
fn sync_manifest_tasks(
    manager: &PluginManagerState,
    records: &[InstalledPluginRecord],
    only: Option<&str>,
) {
    for record in records {
        if only.is_some_and(|id| record.id != id) {
            continue;
        }
        if let Err(error) =
            tasks::store::sync_manifest_tasks_for_plugin(manager.db(), manager.paths(), record)
        {
            log::warn!(
                "Failed to sync scheduled tasks for plugin {}: {error}",
                record.id
            );
        }
    }
}

/// Rebuild the system tray in the background after a plugin's menu changed.
/// A tray rebuild reads the database and creates native menu handles, so it
/// must never block install/enable/uninstall/reload.
fn refresh_tray_after_plugin_change(app: &AppHandle) {
    let app = app.clone();
    crate::host::async_runtime::spawn(async move {
        if let Err(error) = crate::host::refresh_tray_menu(&app).await {
            log::warn!("Failed to refresh tray menus after a plugin change: {error}");
        }
    });
}

/// Atomic reload shared by the desktop command and the control API.
///
/// Rescans installed manifests, recompiles middleware, re-syncs page tokens,
/// restarts the Bun host when provider plugins are present and finally emits
/// one `plugins-changed` event so open desktop pages refresh without a restart.
pub async fn reload_plugins(
    manager: &PluginManagerState,
    app: &AppHandle,
    id: Option<&str>,
) -> Result<Vec<InstalledPluginRecord>, String> {
    let _update_guard = manager.update_lock.lock().await;
    let target_record = if let Some(id) = id {
        let Some(record) = store::get_installed_plugin(manager.db(), id)? else {
            return Err(format!("Plugin '{id}' is not installed"));
        };
        Some(record)
    } else {
        None
    };
    let records = installer::refresh_installed_plugins(manager.db(), manager.paths())?;
    // A manifest refresh may have added, changed or removed `aiToolbox.tasks`.
    sync_manifest_tasks(manager, &records, id);
    // Reloading one pure reader/agent/middleware/page plugin must neither kill
    // unrelated readers nor restart Bun; reloading a Bun-hosted plugin or all
    // plugins forces a drained restart so edits to transitive local files apply.
    let force_bun = match target_record {
        None => true,
        Some(record) => {
            (record.has_provider_entry || record.contributions.has_hooks) && !record.is_page_only()
        }
    };
    reload_runtimes_inner(manager, id, force_bun).await;
    // A reload re-reads the manifest; native webviews created by the previous
    // revision must not keep running with nothing controlling them.
    match id {
        Some(id) => {
            extension_webview::destroy_for_plugin(app, id).await;
            extension_tray::clear_for_plugin(id);
        }
        None => {
            extension_webview::destroy_all(app).await;
            if let Err(error) = extension_tray::clear_stale_dynamic_items(manager.db()) {
                log::warn!("Failed to clean up stale plugin tray menus: {error}");
            }
        }
    }
    refresh_tray_after_plugin_change(app);
    let _ = app.emit("plugins-changed", json!({ "id": id }));
    Ok(records)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_reload(
    manager: State<'_, PluginManagerState>,
    app: AppHandle,
    id: Option<String>,
) -> Result<Vec<InstalledPluginRecord>, String> {
    let manager = manager.inner().clone();
    reload_plugins(&manager, &app, id.as_deref()).await
}

/// Apply updates and notify open desktop pages. Shared by the Tauri command
/// and the Control API so both paths emit the same event.
pub async fn update_plugins(
    manager: &PluginManagerState,
    app: &AppHandle,
    plugin_id: Option<&str>,
) -> Result<PluginUpdateSummary, String> {
    let summary = updater::check_and_update_plugins(manager, plugin_id, true, true).await?;
    if summary.updated_count > 0 {
        let updated_ids: Vec<&str> = summary
            .items
            .iter()
            .filter(|item| item.status == "updated")
            .map(|item| item.plugin_id.as_str())
            .collect();
        let _ = app.emit(
            "plugins-updated",
            json!({
                "updatedCount": summary.updated_count,
                "updatedIds": updated_ids,
            }),
        );
    }
    Ok(summary)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_check_updates(
    manager: State<'_, PluginManagerState>,
    plugin_id: Option<String>,
    record_check_time: Option<bool>,
) -> Result<PluginUpdateSummary, String> {
    let manager = manager.inner().clone();
    if record_check_time.unwrap_or(true) {
        updater::check_and_update_plugins(&manager, plugin_id.as_deref(), false, true).await
    } else {
        updater::check_plugins_read_only(&manager, plugin_id.as_deref()).await
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_update_plugins(
    manager: State<'_, PluginManagerState>,
    app: AppHandle,
    plugin_id: Option<String>,
) -> Result<PluginUpdateSummary, String> {
    let manager = manager.inner().clone();
    update_plugins(&manager, &app, plugin_id.as_deref()).await
}

/// Built-in agents ship inside the binary and never get an install row, so the
/// plugin center receives virtual records for them, ahead of installed packages.
/// They only appear once the user installed them from the market; the enable
/// switch and the installed flag live in `plugin_entity` under the bare
/// manifest id.
fn list_installed_with_builtin_agents(
    manager: &PluginManagerState,
    mut installed: Vec<InstalledPluginRecord>,
) -> Result<Vec<InstalledPluginRecord>, String> {
    // Agent discovery is an enhancement, not a prerequisite: a broken agent
    // package must never hide the real installed plugins.
    let Ok(discovery) = super::agent_rt::discovery_for_manager(manager) else {
        return Ok(installed);
    };
    let enabled = super::agent_rt::store::load_agent_enabled_map(manager.db()).unwrap_or_default();
    let mut seen = HashSet::new();
    let mut records = discovery
        .agents
        .into_iter()
        .filter(|agent| agent.source == super::agent_rt::AgentSource::Builtin)
        .filter(|agent| {
            super::agent_rt::store::is_builtin_agent_installed(manager.db(), &agent.id)
                .unwrap_or(false)
        })
        .filter(|agent| seen.insert(agent.id.clone()))
        .map(|agent| {
            let id = agent.cli_key();
            InstalledPluginRecord {
                id: id.clone(),
                spec: format!("builtin:{}", agent.id),
                package_name: agent.id.clone(),
                display_name: agent.name.clone(),
                version: agent.version.clone(),
                kind: PluginKind::Agent,
                enabled: enabled.get(&agent.id).copied().unwrap_or(true),
                source_type: "builtin".to_string(),
                icon: agent.icon.clone(),
                ..InstalledPluginRecord::default()
            }
        })
        .collect::<Vec<_>>();
    records.append(&mut installed);
    Ok(records)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_installed(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<InstalledPluginRecord>, String> {
    let installed = installer::refresh_installed_plugins_cached(manager.db(), manager.paths())?;
    // The manifest refresh may have added or removed `magpie.hooks`, and the
    // gateway reads the cached flag on every request. The refresh already read
    // every record, so only re-read SQLite when the records disagree with the
    // cached flag instead of querying the installed table on every poll.
    let hooks_enabled = installed.iter().any(|record| {
        record.enabled
            && record.contributions.has_hooks
            && !record.contributions.hooks_entry.trim().is_empty()
    });
    if manager.host().has_enabled_gateway_hooks() != hooks_enabled {
        manager.host().refresh_gateway_hooks_flag();
    }
    list_installed_with_builtin_agents(manager.inner(), installed)
}

/// Read-only filtered query over the security audit log, newest first.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_security_audit_logs(
    db: State<'_, SqliteDbState>,
    limit: Option<usize>,
    category: Option<String>,
    search: Option<String>,
) -> Result<Vec<crate::db::security_audit::SecurityAuditRecord>, String> {
    crate::db::security_audit::query_security_audit_events(
        db.inner(),
        limit.unwrap_or(200),
        category.as_deref(),
        search.as_deref(),
    )
}

/// Best-effort plugin lifecycle audit event (`plugin.install` /
/// `plugin.uninstall`). Never carries credentials or plugin options.
fn record_plugin_security_audit(
    db: &SqliteDbState,
    event_type: &str,
    target: &str,
    detail_json: Value,
) {
    crate::db::security_audit::record_security_audit_event(
        db,
        crate::db::security_audit::SecurityAuditEvent {
            event_type: event_type.to_string(),
            actor: None,
            client_ip: None,
            user_agent: None,
            target: Some(target.to_string()),
            outcome: "success".to_string(),
            detail_json: Some(detail_json),
        },
    );
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_install(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    spec: String,
    market_id: Option<String>,
) -> Result<InstalledPluginRecord, String> {
    let manager = manager.inner().clone();
    let _update_guard = manager.update_lock.lock().await;
    // The client is only needed for the npm dist fallback. A broken proxy
    // setting must not block installing a local plugin. Do not echo the
    // underlying error: proxy URLs may contain credentials.
    let client = match manager.http_client().await {
        Ok(client) => Some(client),
        Err(_) => {
            log::warn!("Failed to create the plugin HTTP client; dist fallback is unavailable");
            None
        }
    };
    let proxy_url = match manager.proxy_url().await {
        Ok(value) if !value.trim().is_empty() => Some(value),
        Ok(_) => None,
        Err(_) => {
            // Do not echo the underlying error: proxy URLs may contain
            // credentials.
            log::warn!("Failed to resolve the plugin proxy URL; Git operations will run directly");
            None
        }
    };
    let hook_spec = installer::parse_source(&spec)
        .ok()
        .map(|source| source.spec().to_string())
        .unwrap_or_else(|| spec.trim().to_string());
    let hook_manager = manager.clone();
    let hook_app = app.clone();
    let before_replace: BeforeReplaceHook = std::sync::Arc::new(move |plugin_id: Option<String>| {
        let manager = hook_manager.clone();
        let app = hook_app.clone();
        let spec = hook_spec.clone();
        Box::pin(async move {
            let target_id = match plugin_id {
                Some(plugin_id) => Some(plugin_id),
                None => store::list_installed_plugins(manager.db())
                    .ok()
                    .and_then(|records| {
                        records
                            .into_iter()
                            .find(|record| record.spec == spec || record.id == spec)
                            .map(|record| record.id)
                    }),
            };
            stop_runtimes_before_plugin_replace(&manager, Some(&app), target_id.as_deref()).await;
        })
    });
    let record = installer::install_plugin_with_options(
        manager.db(),
        manager.paths(),
        manager.bun(),
        client.as_ref(),
        &spec,
        market_id,
        Some(before_replace),
        proxy_url.as_deref(),
    )
    .await?;
    let audit_target = if record.id.trim().is_empty() {
        record.spec.trim()
    } else {
        record.id.trim()
    };
    record_plugin_security_audit(
        manager.db(),
        "plugin.install",
        audit_target,
        json!({
            "sourceType": record.source_type.clone(),
            "packageName": record.package_name.clone(),
        }),
    );
    // The package may declare `aiToolbox.tasks`; materialize them immediately so
    // the tasks page shows the new entries without waiting for a reload.
    sync_manifest_tasks(&manager, std::slice::from_ref(&record), None);
    reload_runtimes_for_plugin(&manager, Some(&record.id)).await;
    // Install from the desktop, Control API or a plugin update all funnel into
    // this command, so open pages must learn about the new provider entry.
    refresh_tray_after_plugin_change(&app);
    let _ = app.emit("plugins-changed", json!({ "id": record.id }));
    Ok(record)
}

/// Agent ids contributed by one installed plugin package.
fn agent_ids_for_plugin(
    manager: &PluginManagerState,
    plugin_id: &str,
) -> Result<Vec<String>, String> {
    let discovery = super::agent_rt::discovery_for_manager(manager)?;
    Ok(discovery
        .agents
        .into_iter()
        .filter(|agent| agent.source.plugin_id() == Some(plugin_id))
        .map(|agent| agent.id)
        .collect())
}

/// Whether the installed record advertises an agent contribution. This stays
/// true even when the package fails to load, so the tray still refreshes.
fn plugin_contributes_agents(
    manager: &PluginManagerState,
    plugin_id: &str,
) -> Result<bool, String> {
    Ok(store::get_installed_plugin(manager.db(), plugin_id)?
        .map(|record| record.contributions.has_agent)
        .unwrap_or(false))
}

/// Restore takeovers and clear applied providers before removing/disabling a
/// plugin that contributes agents. Fails closed: a restore error aborts the
/// uninstall/disable instead of leaving an orphaned gateway configuration.
fn release_plugin_agents(
    manager: &PluginManagerState,
    plugin_id: &str,
) -> Result<Vec<String>, String> {
    let agent_ids = agent_ids_for_plugin(manager, plugin_id)?;
    if !agent_ids.is_empty() {
        super::agent_commands::release_agents_before_disable(manager, &agent_ids)?;
    }
    Ok(agent_ids)
}

/// Provider ids a departing plugin owns that no remaining installed record
/// keeps, used to strip them from check-in plans on uninstall.
///
/// Ownership comes from the record's static `providers`, cached provider rows
/// whose spec matches the record, and account metadata naming the plugin.
/// Providers still declared by a remaining record (or claimed by a cached row
/// of a remaining record) are excluded so shared providers survive.
fn collect_uninstalling_provider_ids(
    db: &SqliteDbState,
    record: &InstalledPluginRecord,
    cached_provider_rows: &[gateway_bridge::PluginProviderRow],
    remaining_records: &[InstalledPluginRecord],
) -> HashSet<String> {
    let mut provider_ids: HashSet<String> = HashSet::new();
    for provider_id in &record.providers {
        let provider_id = provider_id.trim();
        if !provider_id.is_empty() {
            provider_ids.insert(provider_id.to_string());
        }
    }
    for row in cached_provider_rows {
        if background_tasks::provider_row_belongs_to_record(row, record) {
            let provider_id = row.id.trim();
            if !provider_id.is_empty() {
                provider_ids.insert(provider_id.to_string());
            }
        }
    }
    let metas = store::list_account_metas(db).unwrap_or_else(|error| {
        log::warn!(
            "Failed to list account metadata while uninstalling plugin '{}': {error}",
            record.id
        );
        Vec::new()
    });
    let plugin_id = record.id.trim();
    for meta in &metas {
        if meta.plugin_id.trim() == plugin_id {
            let provider_id = store::provider_id_for_meta(meta).trim();
            if !provider_id.is_empty() {
                provider_ids.insert(provider_id.to_string());
            }
        }
    }

    let remaining_cached_rows: Vec<gateway_bridge::PluginProviderRow> = cached_provider_rows
        .iter()
        .filter(|row| !background_tasks::provider_row_belongs_to_record(row, record))
        .cloned()
        .collect();
    let mut still_owned: HashSet<String> = HashSet::new();
    for remaining in remaining_records {
        for provider_id in &remaining.providers {
            let provider_id = provider_id.trim();
            if !provider_id.is_empty() {
                still_owned.insert(provider_id.to_string());
            }
        }
    }
    for row in cached_provider_rows {
        let belongs_to_remaining = remaining_records
            .iter()
            .any(|remaining| background_tasks::provider_row_belongs_to_record(row, remaining));
        if belongs_to_remaining {
            let provider_id = row.id.trim();
            if !provider_id.is_empty() {
                still_owned.insert(provider_id.to_string());
            }
        }
    }
    provider_ids.retain(|provider_id| !still_owned.contains(provider_id));

    // A dynamic provider plugin's ids are only known at runtime. Once its
    // record and cached rows are removed, any plan provider that no remaining
    // installed plugin can serve is provably orphaned and included as well.
    if background_tasks::is_dynamic_provider_plugin(record) {
        let remaining_resolution = background_tasks::PluginResolutionContext::from_records(
            remaining_records,
            &remaining_cached_rows,
        );
        let meta_map: HashMap<String, PluginAccountMetaRecord> = metas
            .into_iter()
            .map(|meta| (meta.id.clone(), meta))
            .collect();
        if let Ok(Some(config)) = super::checkin::store::read_config(db) {
            for plan in &config.plans {
                for provider in &plan.providers {
                    let provider_id = provider.provider_id.trim();
                    if !provider_id.is_empty()
                        && remaining_resolution
                            .is_provably_uninstalled_provider(provider_id, &meta_map)
                    {
                        provider_ids.insert(provider_id.to_string());
                    }
                }
            }
        }
    }

    provider_ids
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_uninstall(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
    purge_data: Option<bool>,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    let _update_guard = manager.update_lock.lock().await;
    let purge_data = purge_data.unwrap_or(false);
    let contributes_agents = plugin_contributes_agents(&manager, &id)?;
    let released_agents = release_plugin_agents(&manager, &id)?;
    manager.readers().cancel_for_plugin(&id);
    // Stop the plugin's running tasks and native surfaces before its code
    // disappears: a live webview can hold the page's files open on Windows.
    tasks::scheduler::stop_tasks_for_plugin(&manager, &id);
    extension_webview::destroy_for_plugin(&app, &id).await;
    extension_tray::clear_for_plugin(&id);
    // Capture the departing plugin's providers before the record, the cached
    // provider listing or the check-in schedule are touched.
    let records = store::list_installed_plugins(manager.db())?;
    let record = records
        .iter()
        .find(|record| record.id == id)
        .cloned()
        .ok_or_else(|| format!("Plugin '{id}' is not installed"))?;
    let remaining_records: Vec<InstalledPluginRecord> = records
        .into_iter()
        .filter(|record| record.id != id)
        .collect();
    let cached_provider_rows = manager.gateway().cached_provider_rows();
    let was_provider_plugin = record.has_provider_entry || !record.providers.is_empty();
    let uninstalling_providers = collect_uninstalling_provider_ids(
        manager.db(),
        &record,
        &cached_provider_rows,
        &remaining_records,
    );
    // Rate limit configs and counters of providers owned exclusively by the
    // departing plugin must not outlive it.
    clear_provider_rate_limits(&manager, &uninstalling_providers);
    // Request overrides and transform options keyed by the departing provider
    // ids must not leak into a later provider that reuses the same id.
    clear_provider_request_overlays(&manager, &uninstalling_providers);
    // Delete the record first so a Bun host that starts or reloads while the
    // old process is shutting down never loads the departing plugin again.
    let uninstall = installer::prepare_plugin_uninstall(manager.db(), &id)?;
    record_plugin_security_audit(
        manager.db(),
        "plugin.uninstall",
        &record.id,
        json!({ "packageName": record.package_name }),
    );
    // Check-in plans must never outlive their plugin; a failed cleanup must
    // not block the uninstall itself.
    let checkin_changed = match super::checkin::store::remove_providers_from_plans(
        manager.db(),
        &uninstalling_providers,
    ) {
        Ok(changed) => changed,
        Err(error) => {
            log::warn!(
                "Failed to remove uninstalled plugin {id} providers from check-in plans: {error}"
            );
            false
        }
    };
    // Stop the Bun host that has the plugin loaded and wait for it (and its
    // descendants) to exit, releasing file handles on `node_modules/<pkg>`
    // before the package files are removed. The next request lazily starts a
    // host from the remaining records.
    manager.host().stop_for_plugin_removal().await;
    let uninstall_result =
        installer::uninstall_plugin(manager.paths(), manager.bun(), uninstall).await;
    if let Err(error) = &uninstall_result {
        log::warn!(
            "Plugin {id} was removed from the database, but cleaning up its package files failed: {error}"
        );
    }
    // Task records must never outlive their plugin; run logs and storage only
    // go when the user asked to purge this plugin's data.
    if let Err(error) =
        tasks::store::delete_tasks_for_plugin(manager.db(), manager.paths(), &id, purge_data)
    {
        log::warn!("Failed to delete the scheduled tasks of plugin {id}: {error}");
    }
    let purge_result = if purge_data {
        // The record is gone already; a stale data folder is harmless, a
        // failed purge must still be reported — after the runtimes have been
        // reloaded, so the plugin can never keep serving with revoked tokens.
        let data_result = page_storage::purge_plugin_data(manager.paths(), &id);
        let grants_result = extension_fs::purge_plugin_grants(manager.paths(), &id);
        let process_grants_result = extension_process::purge_plugin_grants(manager.paths(), &id);
        data_result.and(grants_result).and(process_grants_result)
    } else {
        Ok(())
    };
    reload_runtimes_for_plugin(&manager, Some(&id)).await;
    refresh_tray_after_plugin_change(&app);
    let _ = app.emit("plugins-changed", json!({ "id": id }));
    if checkin_changed || was_provider_plugin {
        super::checkin::scheduler::emit_checkin_changed(
            &app,
            json!({ "change": "plugin-uninstalled", "pluginId": id.clone() }),
        );
    }
    if contributes_agents || !released_agents.is_empty() {
        // The tray renders agent providers/prompts from live discovery; the
        // plugin manager event path only emits `plugins-changed`.
        let _ = app.emit("config-changed", "plugins");
    }
    match (uninstall_result, purge_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(uninstall_error), Err(purge_error)) => {
            Err(format!("{uninstall_error}; {purge_error}"))
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_set_enabled(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
    enabled: bool,
) -> Result<InstalledPluginRecord, String> {
    let manager = manager.inner().clone();
    let _update_guard = manager.update_lock.lock().await;
    let contributes_agents = plugin_contributes_agents(&manager, &id)?;
    let released_agents = if enabled {
        Vec::new()
    } else {
        // Disabling a plugin revokes its reader workers immediately, before
        // any new caller can open a session against stale code.
        manager.readers().cancel_for_plugin(&id);
        // A disabled plugin must not keep running tasks.
        tasks::scheduler::stop_tasks_for_plugin(&manager, &id);
        release_plugin_agents(&manager, &id)?
    };
    let record = store::set_plugin_enabled(manager.db(), &id, enabled)?;
    reload_runtimes_for_plugin(&manager, Some(&record.id)).await;
    if !enabled {
        extension_webview::destroy_for_plugin(&app, &record.id).await;
        extension_tray::clear_for_plugin(&record.id);
    }
    // Provider entry visibility changes with the enabled flag; pages keeping
    // the model-route picker open must refresh without a manual reload.
    refresh_tray_after_plugin_change(&app);
    let _ = app.emit("plugins-changed", json!({ "id": record.id }));
    if record.has_provider_entry || !record.providers.is_empty() {
        super::checkin::scheduler::emit_checkin_changed(
            &app,
            json!({
                "change": "plugin-toggled",
                "pluginId": record.id,
                "enabled": enabled,
            }),
        );
    }
    if contributes_agents || !released_agents.is_empty() {
        let _ = app.emit("config-changed", "plugins");
    }
    Ok(record)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_set_options(
    manager: State<'_, PluginManagerState>,
    app: AppHandle,
    id: String,
    options: Value,
) -> Result<InstalledPluginRecord, String> {
    let manager = manager.inner().clone();
    let _update_guard = manager.update_lock.lock().await;
    let record = store::set_plugin_options(manager.db(), &id, &options)?;
    reload_runtimes_for_plugin(&manager, Some(&record.id)).await;
    // Options can move a page service port or a provider label; any surface
    // that keeps one of those open refreshes without a manual reload.
    let _ = app.emit("plugins-changed", json!({ "id": record.id }));
    Ok(record)
}

/// Persist the middleware order the user dragged into place and reload the
/// runtimes so `onRequest` / `onProvider` run in the new order immediately.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_reorder_plugins(
    manager: State<'_, PluginManagerState>,
    app: AppHandle,
    plugin_ids: Vec<String>,
) -> Result<Vec<InstalledPluginRecord>, String> {
    let manager = manager.inner().clone();
    let _update_guard = manager.update_lock.lock().await;
    let records = store::reorder_installed_plugins(manager.db(), &plugin_ids)?;
    reload_runtimes(&manager).await;
    let _ = app.emit(
        "plugins-updated",
        json!({ "updatedCount": records.len(), "updatedIds": plugin_ids }),
    );
    Ok(records)
}

/// Persist the plugin channel list sort mode and/or custom order. The state is
/// backend-owned; a generic settings save preserves the stored values.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_channel_sort(
    manager: State<'_, PluginManagerState>,
    sort_mode: Option<String>,
    order: Option<Vec<String>>,
) -> Result<PluginListSortState, String> {
    store::set_channel_sort(manager.db(), sort_mode.as_deref(), order.as_deref())
}

/// Persist the plugin page list sort mode and/or custom order, then notify
/// open host views so the page list refreshes.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_page_sort(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    sort_mode: Option<String>,
    order: Option<Vec<String>>,
) -> Result<PluginListSortState, String> {
    let saved = store::set_page_sort(manager.db(), sort_mode.as_deref(), order.as_deref())?;
    let _ = app.emit("plugin-page-sort-changed", ());
    Ok(saved)
}

/// Persist the scheduled-task instance list sort mode and/or custom order.
///
/// The state is backend-owned; a generic settings save preserves the stored
/// values.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_task_sort(
    manager: State<'_, PluginManagerState>,
    sort_mode: Option<String>,
    order: Option<Vec<String>>,
) -> Result<PluginListSortState, String> {
    store::set_task_sort(manager.db(), sort_mode.as_deref(), order.as_deref())
}

/// Persist the task template & script list sort mode and/or custom order.
///
/// The state is backend-owned; a generic settings save preserves the stored
/// values.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_task_template_sort(
    manager: State<'_, PluginManagerState>,
    sort_mode: Option<String>,
    order: Option<Vec<String>>,
) -> Result<PluginListSortState, String> {
    store::set_task_template_sort(manager.db(), sort_mode.as_deref(), order.as_deref())
}

// ---- custom pages ----------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_pages(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<RegisteredPluginPage>, String> {
    page_bridge::list_registered_pages(manager.db(), manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_open_page(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    page_id: Option<String>,
) -> Result<PluginPageSession, String> {
    let manager = manager.inner().clone();
    page_bridge::open_page(&manager, &plugin_id, page_id).await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_page_bridge_read(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    scope: String,
    params: Option<Value>,
) -> Result<Value, String> {
    page_bridge::read_scope(
        manager.db(),
        manager.inner(),
        &plugin_id,
        &scope,
        params.as_ref(),
    )
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_page_bridge_set_options(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    options: Value,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let _update_guard = manager.update_lock.lock().await;
    let page_only = store::get_installed_plugin(manager.db(), &plugin_id)?
        .is_some_and(|record| record.is_page_only());
    let saved = page_bridge::set_page_options(manager.db(), &plugin_id, &options)?;
    if page_only {
        // A pure page plugin owns nothing in the Bun host; restarting it would
        // only churn a runtime the page never talks to.
        manager.gateway().clear_provider_cache();
        if let Err(error) = manager.page_server().sync_enabled_plugins(manager.db()) {
            log::warn!("revoking plugin page tokens after an option change failed: {error}");
        }
    } else {
        reload_runtimes(&manager).await;
    }
    // Options saved from a plugin page can change search sources, provider
    // switches or page service settings; host views refresh like any other
    // option update instead of waiting for a manual reload.
    let _ = app.emit("plugins-changed", json!({ "id": plugin_id }));
    Ok(saved)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_close_page(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    page_id: String,
) -> Result<(), String> {
    manager
        .page_server()
        .revoke_plugin_page(&plugin_id, &page_id);
    Ok(())
}

// ---- extension tabs (`aiToolbox.tabs`) --------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_tabs(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<RegisteredPluginTab>, String> {
    page_bridge::list_registered_tabs(manager.db(), manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_open_tab(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    tab_id: String,
) -> Result<PluginPageSession, String> {
    let manager = manager.inner().clone();
    page_bridge::open_tab(&manager, &plugin_id, &tab_id).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_close_tab(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    tab_id: String,
) -> Result<(), String> {
    page_bridge::close_tab(manager.inner(), &plugin_id, &tab_id)
}

// ---- gateway dashboard widgets (`aiToolbox.gatewayWidgets`) ----------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_gateway_widgets(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<RegisteredPluginGatewayWidget>, String> {
    page_bridge::list_registered_gateway_widgets(manager.db(), manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_open_gateway_widget(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    widget_id: String,
) -> Result<PluginPageSession, String> {
    let manager = manager.inner().clone();
    page_bridge::open_gateway_widget(&manager, &plugin_id, &widget_id).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_close_gateway_widget(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    widget_id: String,
) -> Result<(), String> {
    page_bridge::close_gateway_widget(manager.inner(), &plugin_id, &widget_id)
}

// ---- extension file/sqlite grants (`aiToolbox.fsRoots`) --------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_list_grants(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<Vec<ExtensionFsGrant>, String> {
    extension_fs::list_grants(manager.db(), manager.paths(), &plugin_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_list_declared_roots(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<Vec<DeclaredFsRootStatus>, String> {
    extension_fs::list_declared_roots_status(manager.db(), manager.paths(), &plugin_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_approve_declared_root(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    declared_id: String,
) -> Result<ExtensionFsGrant, String> {
    extension_fs::approve_declared_root(manager.db(), manager.paths(), &plugin_id, &declared_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_register_picked_grant(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    path: String,
    kind: String,
    mode: String,
    label: Option<String>,
) -> Result<ExtensionFsGrant, String> {
    extension_fs::register_picked_grant(
        manager.db(),
        manager.paths(),
        &plugin_id,
        &path,
        &kind,
        &mode,
        label.as_deref().unwrap_or_default(),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_revoke_grant(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    grant_id: String,
) -> Result<bool, String> {
    extension_fs::revoke_grant(manager.paths(), &plugin_id, &grant_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_fs_op(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    request: ExtensionFsRequest,
) -> Result<Value, String> {
    extension_fs::fs_op(manager.db(), manager.paths(), &plugin_id, &request)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_sqlite_op(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    request: ExtensionSqliteRequest,
) -> Result<Value, String> {
    extension_fs::sqlite_op(manager.db(), manager.paths(), &plugin_id, &request)
}

// ---- extension processes (`process:spawn`) ---------------------------------

/// Validate one `extension.process.launch` / `extension.process.exec`
/// request. Nothing runs until the frontend confirms with the returned token.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_process_prepare(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    request: ExtensionProcessPrepareRequest,
) -> Result<PreparedProcessRequest, String> {
    extension_process::prepare_process(manager.db(), manager.paths(), &plugin_id, &request)
}

/// Consume an approval token and run the prepared process.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_process_confirm(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    approval_token: String,
    remember: Option<bool>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    extension_process::confirm_and_run_process(
        manager.db(),
        manager.paths(),
        &plugin_id,
        &approval_token,
        remember.unwrap_or(false),
    )
    .await
}

/// Drop a pending approval token the user declined.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_process_cancel(
    plugin_id: String,
    approval_token: String,
) -> Result<bool, String> {
    extension_process::cancel_pending_process(&plugin_id, &approval_token)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_process_list_grants(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<Vec<ExtensionProcessGrant>, String> {
    extension_process::list_process_grants(manager.db(), manager.paths(), &plugin_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_process_revoke_grant(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    grant_id: String,
) -> Result<bool, String> {
    extension_process::revoke_process_grant(manager.paths(), &plugin_id, &grant_id)
}

// ---- extension network (`aiToolbox.net.allowHosts`) ------------------------

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_net_fetch(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    request: ExtensionNetRequest,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    extension_net::net_fetch(&manager, &plugin_id, &request).await
}

// ---- extension native webviews (`webview:embed`) ---------------------------

#[ai_toolbox_rpc_macros::command]
#[allow(clippy::too_many_arguments)]
pub async fn plugins_extension_webview_mount(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
    url: String,
    profile: Option<String>,
    bounds: ExtensionWebviewBounds,
    visible: Option<bool>,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::mount_embedded(
        &app,
        &manager,
        &plugin_id,
        &slot_id,
        &url,
        profile.as_deref(),
        bounds,
        visible.unwrap_or(true),
    )
    .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_webview_set_bounds(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
    bounds: ExtensionWebviewBounds,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::ensure_allowed(manager.db(), &plugin_id)?;
    extension_webview::set_bounds(&app, &plugin_id, &slot_id, bounds).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_webview_set_visible(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
    visible: bool,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::ensure_allowed(manager.db(), &plugin_id)?;
    extension_webview::set_visible(&app, &plugin_id, &slot_id, visible).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_webview_navigate(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
    url: String,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::ensure_allowed(manager.db(), &plugin_id)?;
    extension_webview::navigate(&app, &plugin_id, &slot_id, &url).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_webview_reload(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::ensure_allowed(manager.db(), &plugin_id)?;
    extension_webview::reload(&app, &plugin_id, &slot_id).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_webview_destroy(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::ensure_allowed(manager.db(), &plugin_id)?;
    extension_webview::destroy(&app, &plugin_id, &slot_id).await
}

#[ai_toolbox_rpc_macros::command]
#[allow(clippy::too_many_arguments)]
pub async fn plugins_extension_webview_open_window(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    slot_id: String,
    url: String,
    title: Option<String>,
    profile: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    extension_webview::open_window(
        &app,
        &manager,
        &plugin_id,
        &slot_id,
        &url,
        title.as_deref(),
        profile.as_deref(),
        width,
        height,
    )
    .await
}

/// Cleanup path: removes every native webview of one plugin even when its
/// record is already gone, so it intentionally does not check permissions.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_webview_destroy_for_plugin(
    app: AppHandle,
    plugin_id: String,
) -> Result<(), String> {
    extension_webview::destroy_for_plugin(&app, &plugin_id).await;
    Ok(())
}

// ---- extension plugin system-tray shortcut menus (`aiToolbox.tray`) ---------

/// Replace one plugin's tray menu at runtime. Requires `tray:menu`; the menu
/// is validated with the same rules as a static `aiToolbox.tray` manifest.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_tray_set_items(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    items: Vec<PluginTrayMenuItem>,
) -> Result<ExtensionTrayItemsSnapshot, String> {
    let manager = manager.inner().clone();
    let snapshot = extension_tray::set_dynamic_items(manager.db(), &plugin_id, items)?;
    refresh_tray_after_plugin_change(&app);
    Ok(snapshot)
}

/// Drop the runtime override so the static `aiToolbox.tray` menu is effective
/// again (or no menu at all when the package declared none).
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_tray_clear_items(
    app: AppHandle,
    _manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<(), String> {
    // A disabled plugin may still clear its stale override; the command does
    // not need the manifest permission for cleanup.
    extension_tray::clear_dynamic_items(&plugin_id);
    refresh_tray_after_plugin_change(&app);
    Ok(())
}

/// The tray menu one plugin currently shows.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_extension_tray_get_items(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<ExtensionTrayItemsSnapshot, String> {
    extension_tray::get_effective_items(manager.db(), &plugin_id)
}

/// Run one tray item as if the user clicked it. Shares the click dispatch
/// chain, including check-state flips and `openTab` navigation.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_extension_tray_trigger_item(
    app: AppHandle,
    _manager: State<'_, PluginManagerState>,
    plugin_id: String,
    item_id: String,
) -> Result<(), String> {
    extension_tray::trigger_tray_item_by_id(&app, &plugin_id, &item_id).await
}

// ---- plugin menus and panels (`magpie.actions` / `magpie.panels`) -----------

/// Every action of an enabled plugin, in install order. The action opens the
/// plugin's first page, mirroring Magpie where a package has one page.
fn registered_actions(records: &[InstalledPluginRecord]) -> Vec<RegisteredPluginAction> {
    let mut actions = Vec::new();
    for record in records {
        if !record.enabled || record.actions.is_empty() {
            continue;
        }
        let Some(page) = record.pages.first() else {
            continue;
        };
        for action in &record.actions {
            let title = if action.title.trim().is_empty() {
                if page.title.trim().is_empty() {
                    plugin_display_name(record)
                } else {
                    page.title.clone()
                }
            } else {
                action.title.clone()
            };
            actions.push(RegisteredPluginAction {
                plugin_id: record.id.clone(),
                plugin_name: plugin_display_name(record),
                page_id: page.id.clone(),
                id: action.id.clone(),
                menu: action.menu.clone(),
                title,
                titles: action.titles.clone(),
            });
        }
    }
    actions
}

/// Every panel of an enabled plugin, in install order.
fn registered_panels(records: &[InstalledPluginRecord]) -> Vec<RegisteredPluginPanel> {
    let mut panels = Vec::new();
    for record in records {
        if !record.enabled || record.panels.is_empty() {
            continue;
        }
        for panel in &record.panels {
            let title = if panel.title.trim().is_empty() {
                plugin_display_name(record)
            } else {
                panel.title.clone()
            };
            panels.push(RegisteredPluginPanel {
                plugin_id: record.id.clone(),
                plugin_name: plugin_display_name(record),
                panel_id: panel.id.clone(),
                slot: panel.slot.clone(),
                title,
                titles: panel.titles.clone(),
                permissions: record.permissions.clone(),
            });
        }
    }
    panels
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_actions(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<RegisteredPluginAction>, String> {
    let records = store::list_installed_plugins(manager.db())?;
    Ok(registered_actions(&records))
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_panels(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<RegisteredPluginPanel>, String> {
    let records = store::list_installed_plugins(manager.db())?;
    Ok(registered_panels(&records))
}

/// Mint a token-scoped session for one panel's HTML.
///
/// Panels never get a local service: they are static HTML in a sandbox, and
/// handing them an arbitrary `127.0.0.1:<port>` through the CSP would let a
/// panel reach another program on this machine. The route lives under the
/// plugin's token table as `panel:<id>`, so disabling or uninstalling the
/// plugin revokes it with its pages.
async fn open_panel_session(
    manager: &PluginManager,
    plugin_id: &str,
    panel_id: &str,
) -> Result<PluginPageSession, String> {
    let record = store::get_installed_plugin(manager.db(), plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    let panel = record
        .panels
        .iter()
        .find(|panel| panel.id == panel_id)
        .ok_or_else(|| format!("Plugin '{plugin_id}' has no panel '{panel_id}'"))?;
    let target = installer::plugin_target_path(manager.paths(), &record);
    let entry = installer::resolve_page_entry(&target, &panel.entry_file)?;
    let route_id = format!("panel:{panel_id}");
    let policy = page_bridge::effective_page_policy(manager.page_server(), &record);
    let token = manager
        .page_server()
        .register_page_with_policy(
            &record.id,
            &route_id,
            &entry,
            None,
            policy.external_csp,
            policy.allow_same_origin,
            policy.panel_frame_ancestor,
        )?;
    let entry_name = entry
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("'{}' has no usable file name", entry.display()))?;
    let url = page_bridge::page_session_url(manager.page_server(), &token, entry_name).await?;
    let runtime_options = page_bridge::effective_runtime_options_for_plugin(manager.db(), &record);
    Ok(PluginPageSession {
        plugin_id: record.id,
        page_id: panel.id.clone(),
        url,
        service_url: None,
        options: runtime_options,
        permissions: record.permissions,
        keep_alive: false,
        allow_same_origin: policy.allow_same_origin,
        isolated_origin: policy.isolated_origin,
    })
}

fn close_panel(manager: &PluginManager, plugin_id: &str, panel_id: &str) {
    manager
        .page_server()
        .revoke_plugin_page(plugin_id, &format!("panel:{panel_id}"));
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_open_panel(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    panel_id: String,
) -> Result<PluginPageSession, String> {
    let manager = manager.inner().clone();
    open_panel_session(&manager, &plugin_id, &panel_id).await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_page_policy(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<PluginPagePolicyView, String> {
    page_bridge::get_page_policy(manager.inner(), &plugin_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_save_page_policy<R: crate::host::Runtime>(
    app: AppHandle<R>,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    patch: PluginPagePolicyPatch,
) -> Result<PluginPagePolicyView, String> {
    page_bridge::save_page_policy(&app, manager.inner(), &plugin_id, patch)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_close_panel(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    panel_id: String,
) -> Result<(), String> {
    close_panel(manager.inner(), &plugin_id, &panel_id);
    Ok(())
}

// ---- asynchronous gateway hook diagnostics (`magpie.hooks`) -----------------

/// Map the Bun host's per-spec diagnostics onto installed plugin records.
fn gateway_hook_states(
    states: &Value,
    records: &[InstalledPluginRecord],
) -> Vec<GatewayHookStateDto> {
    let Some(states) = states.as_object() else {
        return Vec::new();
    };
    let mut output = Vec::new();
    for record in records {
        if !record.enabled || !record.contributions.has_hooks {
            continue;
        }
        let Some(state) = states.get(&record.spec) else {
            continue;
        };
        let last_error = state
            .get("lastError")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .map(str::to_string);
        output.push(GatewayHookStateDto {
            plugin_id: record.id.clone(),
            plugin_spec: record.spec.clone(),
            plugin_name: plugin_display_name(record),
            calls: state.get("calls").and_then(Value::as_u64).unwrap_or(0),
            failures: state.get("failures").and_then(Value::as_u64).unwrap_or(0),
            avg_millis: state
                .get("avgMillis")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            last_outcome: state
                .get("lastOutcome")
                .and_then(Value::as_str)
                .unwrap_or("idle")
                .to_string(),
            last_bytes: state.get("lastBytes").and_then(Value::as_u64).unwrap_or(0),
            last_error,
        });
    }
    output
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_gateway_hook_states(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<GatewayHookStateDto>, String> {
    let manager = manager.inner().clone();
    let states = manager.host().gateway_states().await?;
    let records = store::list_installed_plugins(manager.db())?;
    Ok(gateway_hook_states(&states, &records))
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_page_bridge_copy_image(data_base64: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || page_bridge::copy_image_base64(&data_base64))
        .await
        .map_err(|error| format!("Clipboard task failed: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_page_bridge_save_image(
    data_base64: String,
    filename: Option<String>,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        page_bridge::save_image_base64(&data_base64, filename.as_deref())
    })
    .await
    .map_err(|error| format!("Image save task failed: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_page_bridge_kv(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    op: String,
    key: Option<String>,
    value: Option<Value>,
    prefix: Option<String>,
) -> Result<Value, String> {
    page_storage::kv_op(
        manager.db(),
        manager.paths(),
        &plugin_id,
        &op,
        key,
        value,
        prefix,
    )
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_page_bridge_files(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    op: String,
    path: Option<String>,
    content: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    tokio::task::spawn_blocking(move || {
        page_storage::files_op(
            manager.db(),
            manager.paths(),
            &plugin_id,
            &op,
            path,
            content,
        )
    })
    .await
    .map_err(|error| format!("Plugin file task failed: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_markets(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<MarketSourceRecord>, String> {
    store::list_market_sources(manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_add_market(
    manager: State<'_, PluginManagerState>,
    name: String,
    url: String,
) -> Result<MarketSourceRecord, String> {
    let manager = manager.inner().clone();
    let url = market::normalize_market_url(&url)?;
    let client = manager.http_client().await?;
    let mirror = dist::configured_github_mirror(manager.db());
    let listings = market::fetch_registry_with_mirror(&client, &url, mirror.as_deref()).await?;

    let id = uuid::Uuid::new_v4().simple().to_string();
    market::write_market_cache(manager.paths(), &id, &listings)?;

    let name = name.trim();
    let name = if name.is_empty() {
        url::Url::parse(&url)
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_string))
            .unwrap_or_else(|| "Custom market".to_string())
    } else {
        name.to_string()
    };

    let record = MarketSourceRecord {
        id,
        name,
        url,
        enabled: true,
        builtin: false,
        plugin_count: listings.len(),
        last_synced_at: Some(now_rfc3339()),
        last_error: None,
    };
    store::upsert_market_source(manager.db(), &record)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_update_market(
    manager: State<'_, PluginManagerState>,
    id: String,
    name: Option<String>,
    url: Option<String>,
    enabled: Option<bool>,
) -> Result<MarketSourceRecord, String> {
    let manager = manager.inner().clone();
    let db = manager.db();
    let mut record = store::get_market_source(db, &id)?
        .ok_or_else(|| format!("Market source '{id}' does not exist"))?;

    if let Some(url) = url.as_deref().map(str::trim).filter(|url| !url.is_empty()) {
        let url = market::normalize_market_url(url)?;
        if url != record.url {
            let client = manager.http_client().await?;
            let mirror = dist::configured_github_mirror(db);
            let listings = if record.id == market::GITHUB_DISCOVER_MARKET_ID {
                market::fetch_tagged_catalog_with_mirror(&client, &url, mirror.as_deref()).await?
            } else {
                market::fetch_registry_with_mirror(&client, &url, mirror.as_deref()).await?
            };
            market::write_market_cache(manager.paths(), &record.id, &listings)?;
            record.url = url;
            record.plugin_count = listings.len();
            record.last_synced_at = Some(now_rfc3339());
            record.last_error = None;
        }
    }
    if let Some(name) = name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        record.name = name.to_string();
    }
    if let Some(enabled) = enabled {
        record.enabled = enabled;
    }

    store::upsert_market_source(db, &record)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_remove_market(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<bool, String> {
    store::delete_market_source(manager.db(), &id)
}

/// Fold one market refresh outcome into its source record.
///
/// A failed refresh (an offline fallback snapshot or cached copy) is not a
/// fresh sync: it keeps the previous `last_synced_at` so a stale cache is not
/// marked as just synced.
fn apply_market_refresh_outcome(
    source: &mut MarketSourceRecord,
    outcome: &market::MarketFetchOutcome,
    synced_at: String,
) {
    source.plugin_count = outcome.listings.len();
    if outcome.last_error.is_none() {
        source.last_synced_at = Some(synced_at);
    }
    source.last_error = outcome.last_error.clone();
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_refresh_markets(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<MarketSourceRecord>, String> {
    let manager = manager.inner().clone();
    let db = manager.db();
    let client = manager.http_client().await?;
    let mirror = dist::configured_github_mirror(db);

    let mut refreshed = Vec::new();
    for mut source in store::list_market_sources(db)? {
        if !source.enabled {
            refreshed.push(source);
            continue;
        }
        let outcome = market::refresh_market_source_with_mirror(
            &client,
            manager.paths(),
            &source,
            mirror.as_deref(),
        )
        .await;
        apply_market_refresh_outcome(&mut source, &outcome, now_rfc3339());
        refreshed.push(store::upsert_market_source(db, &source)?);
    }
    Ok(refreshed)
}

/// Third-party agent packages are installed from the plugins page, not the
/// market; the market's Agent filter only offers the host's built-in agents.
fn remove_third_party_agent_listings(listings: &mut Vec<MarketPluginListing>) {
    listings.retain(|listing| PluginKind::from_listing_kind(&listing.kind) != PluginKind::Agent);
}

/// Built-in plugins ship with the app rather than a market, so the market view
/// injects them itself. Like built-in agents they are not tied to a market id
/// and are built after npm enrichment, which must never see a `builtin:*`
/// package.
fn builtin_plugin_market_listings(
    manager: &PluginManagerState,
    search: Option<&str>,
    kind: Option<&str>,
) -> Vec<MarketPluginListing> {
    let installed = store::list_installed_plugins(manager.db()).unwrap_or_default();
    let listings = super::builtin_plugins::all_builtin_plugins()
        .iter()
        .map(|def| {
            let record = installed
                .iter()
                .find(|record| record.spec == def.spec || record.id == def.spec);
            let mut summary = BTreeMap::new();
            summary.insert("zh".to_string(), def.summary_zh.to_string());
            summary.insert("en".to_string(), def.summary_en.to_string());
            MarketPluginListing {
                package: def.spec.to_string(),
                name: def.display_name.to_string(),
                icon: def.icon_data_url(),
                kind: def.kind.to_string(),
                summary,
                installed: record.is_some(),
                installed_version: record.map(|record| record.version.clone()),
                latest_version: Some(def.version.to_string()),
                description: def.summary_en.to_string(),
                install_spec: Some(def.spec.to_string()),
                ..MarketPluginListing::default()
            }
        })
        .collect();
    market::filter_market_listings(listings, search, kind)
}

/// Built-in agents are host features rather than market packages, so the
/// market view injects them itself. They are not tied to a market id and are
/// built after npm enrichment, which must never see a `builtin:*` package.
fn builtin_agent_market_listings(
    manager: &PluginManagerState,
    search: Option<&str>,
    kind: Option<&str>,
) -> Vec<MarketPluginListing> {
    let Ok(discovery) = super::agent_rt::discovery_for_manager(manager) else {
        return Vec::new();
    };
    let listings = discovery
        .agents
        .into_iter()
        .filter(|agent| agent.source == super::agent_rt::AgentSource::Builtin)
        .map(|agent| {
            let installed =
                super::agent_rt::store::is_builtin_agent_installed(manager.db(), &agent.id)
                    .unwrap_or(false);
            let mut summary = BTreeMap::new();
            match &agent.description_i18n {
                Some(super::agent_rt::AgentLocalizedText::Localized { zh, en }) => {
                    summary.insert("zh".to_string(), zh.clone());
                    summary.insert("en".to_string(), en.clone());
                }
                Some(super::agent_rt::AgentLocalizedText::Text(text)) => {
                    summary.insert("en".to_string(), text.clone());
                }
                None => {}
            }
            MarketPluginListing {
                package: format!("builtin:{}", agent.id),
                name: agent.name.clone(),
                icon: agent.icon.clone(),
                kind: "agent".to_string(),
                summary,
                installed,
                installed_version: installed.then(|| agent.version.clone()),
                latest_version: Some(agent.version.clone()),
                description: agent.description.clone(),
                builtin_agent_id: Some(agent.id.clone()),
                ..MarketPluginListing::default()
            }
        })
        .collect();
    market::filter_market_listings(listings, search, kind)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_market_listings(
    manager: State<'_, PluginManagerState>,
    search: Option<String>,
    kind: Option<String>,
    market_id: Option<String>,
    include_npm_search: Option<bool>,
) -> Result<Vec<MarketPluginListing>, String> {
    let manager = manager.inner().clone();
    let db = manager.db();
    let settings = store::get_plugin_settings(db)?;
    let client = manager.http_client().await?;
    let mirror = dist::configured_github_mirror(db);

    let selected: Vec<MarketSourceRecord> = store::list_market_sources(db)?
        .into_iter()
        .filter(|source| source.enabled)
        .filter(|source| {
            market_id
                .as_deref()
                .map(|wanted| source.id == wanted)
                .unwrap_or(true)
        })
        .collect();

    let mut markets: Vec<(String, Vec<market::MarketListing>)> = Vec::new();
    for mut source in selected {
        let listings = match market::read_market_cache(manager.paths(), &source.id) {
            Some(cached) => cached,
            None => {
                let outcome = market::refresh_market_source_with_mirror(
                    &client,
                    manager.paths(),
                    &source,
                    mirror.as_deref(),
                )
                .await;
                apply_market_refresh_outcome(&mut source, &outcome, now_rfc3339());
                store::upsert_market_source(db, &source)?;
                outcome.listings
            }
        };
        markets.push((source.id, listings));
    }

    let installed = installed_by_package(db)?;
    let merged = market::merge_market_listings(&markets, &installed);
    // npm search cannot tell an agent package from a provider package (it only
    // sees keywords), so remember the registry's agent packages and keep the
    // online search from adding them back as provider listings.
    let hidden_agent_packages: HashSet<String> = merged
        .iter()
        .filter(|listing| PluginKind::from_listing_kind(&listing.kind) == PluginKind::Agent)
        .map(|listing| listing.package.clone())
        .collect();
    let mut listings = market::filter_market_listings(merged, search.as_deref(), kind.as_deref());
    remove_third_party_agent_listings(&mut listings);

    market::enrich_listings_with_npm_info(
        &client,
        &settings.npm_registry,
        &manager.paths().npm_cache_path(),
        &mut listings,
    )
    .await;
    market::enrich_listings_with_dist_info_with_mirror(
        &client,
        manager.paths(),
        &mut listings,
        mirror.as_deref(),
    )
    .await;
    market::hide_unpublished_listings(&mut listings);

    if include_npm_search.unwrap_or(false) {
        if let Some(query) = search
            .as_deref()
            .map(str::trim)
            .filter(|query| !query.is_empty())
        {
            match market::search_npm(&client, &settings.npm_registry, query).await {
                Ok(hits) => {
                    let mut hits = market::filter_market_listings(hits, None, kind.as_deref());
                    remove_third_party_agent_listings(&mut hits);
                    let mut known: HashSet<String> = listings
                        .iter()
                        .map(|listing| listing.package.clone())
                        .chain(hidden_agent_packages.iter().cloned())
                        .collect();
                    for mut hit in hits {
                        if !known.insert(hit.package.clone()) {
                            continue;
                        }
                        if let Some(record) = installed.get(&hit.package) {
                            hit.installed = true;
                            hit.installed_version = Some(record.version.clone());
                        }
                        listings.push(hit);
                    }
                }
                Err(error) => {
                    log::warn!("npm plugin search failed: {error}");
                }
            }
        }
    }

    // Built-in agents are not market packages, so they go first and skip npm
    // enrichment; the filter above already applied the page's search/kind.
    // An explicit single-market filter (for example the GitHub community
    // discovery catalog) must not show them.
    if market_id.is_some() {
        return Ok(listings);
    }
    let mut builtin = builtin_plugin_market_listings(&manager, search.as_deref(), kind.as_deref());
    builtin.append(&mut builtin_agent_market_listings(
        &manager,
        search.as_deref(),
        kind.as_deref(),
    ));
    builtin.append(&mut listings);
    Ok(builtin)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_settings(
    manager: State<'_, PluginManagerState>,
) -> Result<PluginSettings, String> {
    store::get_plugin_settings(manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_save_settings(
    manager: State<'_, PluginManagerState>,
    settings: PluginSettings,
) -> Result<PluginSettings, String> {
    let saved = store::save_plugin_settings(manager.db(), &settings)?;
    // The executable may have moved; make the next status re-probe it.
    manager.bun().invalidate();
    // The proxy is an input of `provider_listing_params`, so a settings save
    // must not leave the previous listing cached.
    manager.gateway().clear_provider_cache();
    Ok(saved)
}

// ---- read-only source readers ----------------------------------------------

pub(crate) fn normalize_reader_selector(value: &str, field: &str) -> Result<String, String> {
    reader::normalize_selector(value)
        .ok_or_else(|| format!("Invalid {field} '{value}': expected ^[a-z0-9][a-z0-9_-]{{0,39}}$"))
}

/// Tool-key validation: the built-in CLI shape or a dynamic `agent:<id>`.
pub(crate) fn normalize_reader_tool_key(value: &str, field: &str) -> Result<String, String> {
    reader::normalize_tool_key_selector(value).ok_or_else(|| {
        format!("Invalid {field} '{value}': expected ^[a-z0-9][a-z0-9_-]{{0,39}}$ or agent:<id>")
    })
}

/// Authoritative `(toolKey, sourceKind)` gate shared by the desktop command,
/// the Control API and the probe.
///
/// Built-in tools keep the `session_import` host matrix. Dynamic agent
/// targets only serve their own `transcript` root: the agent must currently be
/// active and declare at least one directory session root, otherwise the
/// reader could never be opened.
pub(crate) fn validate_host_reader_target(
    manager: &PluginManagerState,
    tool_key: &str,
    source_kind: &str,
) -> Result<(), String> {
    let tool_key = tool_key.trim().to_ascii_lowercase();
    let source_kind = source_kind.trim().to_ascii_lowercase();
    if let Some(agent_id) = tool_key.strip_prefix("agent:") {
        if source_kind != "transcript" {
            return Err(format!(
                "Unsupported reader target '{tool_key}/{source_kind}': plugin agent sessions \
                 only expose transcripts"
            ));
        }
        let agents = crate::plugins::agent_commands::active_agents(manager)?;
        let agent = agents
            .into_iter()
            .find(|agent| agent.cli_key() == tool_key)
            .ok_or_else(|| format!("Agent CLI '{agent_id}' is not installed or not enabled"))?;
        if crate::plugins::agent_sessions::agent_dir_reader_roots(&agent).is_empty() {
            return Err(format!(
                "Unsupported reader target '{tool_key}/transcript': agent '{}' declares no \
                 directory session roots",
                agent.id
            ));
        }
        return Ok(());
    }
    crate::coding::proxy_gateway::session_import::validate_reader_target(&tool_key, &source_kind)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_list_readers(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<RegisteredPluginReader>, String> {
    let manager = manager.inner().clone();
    manager
        .readers()
        .list_registered_readers()
        .await
        .map_err(|error| error.to_string())
}

/// Validate the optional `(toolKey, sourceKind)` of a probe before it runs.
///
/// Shared by the desktop command and the Control API: the selectors must be
/// well-formed, the host must support the target, the plugin must be installed
/// and enabled, and the reader must declare that exact target. Wildcard
/// declarations never auto-route, so they cannot be probed as a target either.
pub(crate) fn validate_probe_reader_target(
    manager: &PluginManagerState,
    input: &ReaderProbeInput,
) -> Result<(), String> {
    let Some(raw_tool_key) = input.tool_key.as_deref() else {
        return Ok(());
    };
    let tool_key = normalize_reader_tool_key(raw_tool_key, "toolKey")?;
    let source_kind = input
        .source_kind
        .as_deref()
        .ok_or_else(|| "sourceKind is required when toolKey is provided".to_string())?;
    let source_kind = normalize_reader_selector(source_kind, "sourceKind")?;
    validate_host_reader_target(manager, &tool_key, &source_kind)?;
    let record = store::get_installed_plugin(manager.db(), input.plugin_id.trim())?
        .ok_or_else(|| format!("Plugin '{}' is not installed", input.plugin_id))?;
    if !record.enabled {
        return Err(format!("Plugin '{}' is disabled", record.id));
    }
    let reader = record
        .readers
        .iter()
        .find(|reader| reader.id == input.reader_id)
        .ok_or_else(|| {
            format!(
                "Plugin '{}' does not provide reader '{}'",
                record.id, input.reader_id
            )
        })?;
    if !reader.supports_exact_target(&tool_key, &source_kind) {
        return Err(format!(
            "Reader '{}/{}' does not declare the exact target {}/{}; automatic routing only \
             matches exact `aiToolbox.readers[].supports[].tools` entries",
            record.id, reader.id, tool_key, source_kind
        ));
    }
    Ok(())
}

/// Roots a probe must use for a dynamic `agent:<id>` target.
///
/// The reader manager only knows the built-in `(toolKey, sourceKind)` matrix,
/// so agent sessions resolve their directory roots here and hand them over.
/// Built-in targets return `None` and keep the shared resolver.
fn agent_reader_probe_roots(
    manager: &PluginManagerState,
    input: &ReaderProbeInput,
) -> Result<Option<(Vec<reader::ReaderRootSpec>, Vec<&'static str>)>, String> {
    let Some(raw_tool_key) = input.tool_key.as_deref() else {
        return Ok(None);
    };
    let tool_key = normalize_reader_tool_key(raw_tool_key, "toolKey")?;
    if !tool_key.starts_with("agent:") {
        return Ok(None);
    }
    let source_kind = input
        .source_kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "sourceKind is required when toolKey is provided".to_string())?;
    let source_kind = normalize_reader_selector(source_kind, "sourceKind")?;
    validate_host_reader_target(manager, &tool_key, &source_kind)?;
    let agent = crate::plugins::agent_commands::active_agents(manager)?
        .into_iter()
        .find(|agent| agent.cli_key() == tool_key)
        .ok_or_else(|| format!("Agent CLI '{tool_key}' is not installed or not enabled"))?;
    Ok(Some((
        crate::plugins::agent_sessions::agent_dir_reader_roots(&agent),
        Vec::new(),
    )))
}

/// Explicit read-only probe.
///
/// With a `toolKey` the command resolves the declared source root and runs a
/// discovery sample. Without one it only performs the initialize + shutdown
/// handshake. Nothing is persisted and the usage ledger is untouched.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_probe_reader(
    manager: State<'_, PluginManagerState>,
    input: ReaderProbeInput,
) -> Result<ReaderProbeResult, String> {
    let manager = manager.inner().clone();
    validate_probe_reader_target(&manager, &input)?;
    let roots_override = agent_reader_probe_roots(&manager, &input)?;
    Ok(manager
        .readers()
        .probe_reader_with_roots(&input, roots_override)
        .await)
}

/// Probe a Node.js/Bun executable for the settings page.
///
/// The path is not persisted and no worker is started: the command only runs
/// `<path> --version` after resolving an empty path the same way a reader
/// would. Operational failures stay in the payload (`ok: false`) so the UI can
/// show the reason next to the input.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_probe_reader_runtime_path(
    manager: State<'_, PluginManagerState>,
    runtime: String,
    path: String,
) -> Result<ReaderRuntimePathProbe, String> {
    let manager = manager.inner().clone();
    Ok(manager.readers().probe_runtime_path(&runtime, &path).await)
}

// ---- Bun runtime -----------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_bun_status(
    manager: State<'_, PluginManagerState>,
) -> Result<BunRuntimeStatus, String> {
    let manager = manager.inner().clone();
    Ok(manager.bun().status().await)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_bun_ensure(
    manager: State<'_, PluginManagerState>,
) -> Result<BunRuntimeStatus, String> {
    let manager = manager.inner().clone();
    manager.bun().ensure().await?;
    Ok(manager.bun().status().await)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_bun_probe_path(
    manager: State<'_, PluginManagerState>,
    path: String,
) -> Result<BunPathProbe, String> {
    let manager = manager.inner().clone();
    Ok(manager.bun().probe_path(&path).await)
}

// ---- Bun host --------------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_host_status(
    manager: State<'_, PluginManagerState>,
) -> Result<BunHostStatus, String> {
    let manager = manager.inner().clone();
    Ok(manager.host().status().await)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_host_restart(
    manager: State<'_, PluginManagerState>,
) -> Result<BunHostStatus, String> {
    let manager = manager.inner().clone();
    manager.host().restart().await?;
    // A restarted host may report a different provider listing.
    manager.gateway().clear_provider_cache();
    Ok(manager.host().status().await)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_runtime_logs(
    manager: State<'_, PluginManagerState>,
    limit: Option<usize>,
) -> Result<Vec<RuntimeLogEntry>, String> {
    Ok(manager.host().logs(limit.unwrap_or(200)))
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_clear_runtime_logs(manager: State<'_, PluginManagerState>) -> Result<(), String> {
    manager.host().clear_logs();
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tool_call_logs(
    manager: State<'_, PluginManagerState>,
    limit: Option<usize>,
    tool_name: Option<String>,
) -> Result<Vec<tools_mcp::PluginToolCallLogEntry>, String> {
    tools_mcp::list_tool_call_logs(
        manager.paths(),
        limit.unwrap_or(tools_mcp::DEFAULT_TOOL_CALL_LOG_QUERY_LIMIT),
        tool_name.as_deref(),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_clear_tool_call_logs(
    manager: State<'_, PluginManagerState>,
    tool_name: Option<String>,
) -> Result<(), String> {
    tools_mcp::clear_tool_call_logs(manager.paths(), tool_name.as_deref())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_middleware_states(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<MiddlewareStateView>, String> {
    Ok(manager.middleware().states())
}

// ---- provider plugins ------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_list_providers(
    manager: State<'_, PluginManagerState>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    // The host `providers` RPC runs every provider plugin's models hook, so the
    // workspace tabs reuse one reply for a minute. A miss takes the listing
    // lock and re-checks the cache: a probe already in flight for another tab
    // stores its reply while this caller waits.
    let listing = match manager.gateway().cached_raw_provider_listing() {
        Some(listing) => listing,
        None => {
            let _guard = manager.gateway().lock_provider_listing().await;
            match manager.gateway().cached_raw_provider_listing() {
                Some(listing) => listing,
                None => {
                    // Capture the generation before the probe: a
                    // `clear_provider_cache` that lands while the host runs
                    // must invalidate this reply, not be overwritten by it.
                    let generation = manager.gateway().provider_listing_generation();
                    let params = gateway_bridge::provider_listing_params(&manager).await?;
                    let listing = manager.host().providers(params).await?;
                    let _ = manager
                        .gateway()
                        .store_raw_provider_listing_if_current(listing.clone(), generation);
                    listing
                }
            }
        }
    };
    // Option values and channel settings live in the database, so merge them
    // into the cached reply on every read.
    let dynamic_tags = manager.host().model_tags().await;
    let listing = gateway_bridge::attach_host_model_tags_to_listing(listing, &dynamic_tags);
    let listing = attach_provider_option_values(manager.db(), listing)?;
    attach_provider_settings(manager.db(), listing)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_refresh_provider_models(
    manager: State<'_, PluginManagerState>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    // An explicit refresh must always reach the plugins, so drop both the raw
    // listing cache and the parsed provider rows first.
    manager.gateway().clear_provider_cache();
    let generation = manager.gateway().provider_listing_generation();
    // `setProviderOptions` is the host's only cache-invalidating call; with
    // the current options it just drops every cached models list, so the
    // following `providers` reaches each plugin again.
    let _ = manager
        .host()
        .set_provider_options(provider_options_value(manager.db())?)
        .await;
    let params = gateway_bridge::provider_listing_params(&manager).await?;
    let listing = manager.host().providers(params).await?;
    // If another clear landed during this probe the result is stale and the
    // next listing call probes again instead of reusing it.
    let _ = manager
        .gateway()
        .store_raw_provider_listing_if_current(listing.clone(), generation);
    let dynamic_tags = manager.host().model_tags().await;
    let listing = gateway_bridge::attach_host_model_tags_to_listing(listing, &dynamic_tags);
    let listing = attach_provider_option_values(manager.db(), listing)?;
    attach_provider_settings(manager.db(), listing)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_prompt(
    manager: State<'_, PluginManagerState>,
    provider: String,
    method: Option<String>,
    inputs: Option<Value>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    manager
        .host()
        .login_prompt(json!({
            "provider": provider,
            "method": method,
            "inputs": inputs.unwrap_or_else(empty_json_object),
        }))
        .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_validate(
    manager: State<'_, PluginManagerState>,
    provider: String,
    method: Option<String>,
    key: Option<String>,
    value: Option<Value>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    manager
        .host()
        .validate(json!({
            "provider": provider,
            "method": method,
            "key": key,
            "value": value.unwrap_or(Value::Null),
        }))
        .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_authorize(
    manager: State<'_, PluginManagerState>,
    provider: String,
    method: Option<String>,
    inputs: Option<Value>,
    account: Option<String>,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let account_key = account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.as_str());
    let resolved_proxy =
        gateway_bridge::resolve_plugin_proxy(&manager, &provider, account_key, proxy.as_deref())
            .await?;
    manager
        .host()
        .authorize(json!({
            "provider": provider,
            "method": method,
            "inputs": inputs.unwrap_or_else(empty_json_object),
            "account": account,
            "proxy": resolved_proxy,
        }))
        .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_callback(
    manager: State<'_, PluginManagerState>,
    session: String,
    code: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let result = manager
        .host()
        .callback(json!({ "session": session, "code": code }))
        .await?;
    manager.gateway().clear_provider_cache();
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_api_key(
    manager: State<'_, PluginManagerState>,
    provider: String,
    method: Option<String>,
    inputs: Option<Value>,
    key: Option<String>,
    account: Option<String>,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let account_key = account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.as_str());
    let resolved_proxy =
        gateway_bridge::resolve_plugin_proxy(&manager, &provider, account_key, proxy.as_deref())
            .await?;
    let result = manager
        .host()
        .api_key(json!({
            "provider": provider,
            "method": method,
            "inputs": inputs.unwrap_or_else(empty_json_object),
            "key": key,
            "account": account,
            "proxy": resolved_proxy,
        }))
        .await?;
    manager.gateway().clear_provider_cache();
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_import_files(
    manager: State<'_, PluginManagerState>,
    provider: String,
    texts: Value,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let resolved_proxy =
        gateway_bridge::resolve_plugin_proxy(&manager, &provider, "", proxy.as_deref()).await?;
    let result = manager
        .host()
        .import_files(json!({ "provider": provider, "texts": texts, "proxy": resolved_proxy }))
        .await?;
    manager.gateway().clear_provider_cache();
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_login_cancel(manager: State<'_, PluginManagerState>) -> Result<usize, String> {
    let manager = manager.inner().clone();
    Ok(manager.host().abort_signin().await)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_list_accounts(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<PluginAccountSummary>, String> {
    let manager = manager.inner().clone();
    tokio::task::spawn_blocking(move || auth::list_accounts(manager.db(), manager.paths()))
        .await
        .map_err(|error| format!("Plugin account task failed: {error}"))?
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_account_sign_out(
    manager: State<'_, PluginManagerState>,
    provider: String,
    account: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let result = manager
        .host()
        .sign_out(json!({ "provider": provider, "account": account }))
        .await?;
    manager.gateway().clear_provider_cache();
    Ok(result)
}

/// `host.js`'s `usageOf` normalizes an empty plugin reply into a fixed object
/// with every field present but empty (`{"plan":"","until":"",…,"windows":[]}`),
/// so `object.is_empty()` never fires. A snapshot is only worth persisting when
/// at least one field carries real content; `error` alone is not a snapshot.
fn usage_snapshot_has_meaningful_data(object: &serde_json::Map<String, Value>) -> bool {
    object.iter().any(|(key, value)| {
        if key == "error" || key == "notRead" {
            return false;
        }
        match value {
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(map) => !map.is_empty(),
            Value::Number(_) | Value::Bool(_) => true,
            Value::Null => false,
        }
    })
}

fn record_usage_snapshot(
    db: &SqliteDbState,
    provider: &str,
    account: Option<&str>,
    usage: &Value,
) -> Result<(), String> {
    let Some(object) = usage.as_object() else {
        return Ok(());
    };
    let has_error = object
        .get("error")
        .and_then(Value::as_str)
        .is_some_and(|message| !message.trim().is_empty());
    let not_read = object
        .get("notRead")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if has_error || not_read || !usage_snapshot_has_meaningful_data(object) {
        return Ok(());
    }
    let account_key = account
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider);
    let mut record = super::background_tasks::find_account_meta(db, account_key, provider)?;
    if record.provider_id.trim().is_empty() {
        record.provider_id = provider.to_string();
    }
    record.quota = usage.clone();
    record.quota_updated_at = Some(now_rfc3339());
    store::upsert_account_meta(db, &record)?;
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_account_check(
    manager: State<'_, PluginManagerState>,
    provider: String,
    account: Option<String>,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let account_key = account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.as_str());
    let proxy =
        gateway_bridge::resolve_plugin_proxy(&manager, &provider, account_key, proxy.as_deref())
            .await?;
    let result = manager
        .host()
        .check(json!({ "provider": provider, "account": account, "proxy": proxy }))
        .await?;
    if let Some(usage) = result.get("usage") {
        if let Err(error) =
            record_usage_snapshot(manager.db(), &provider, account.as_deref(), usage)
        {
            log::warn!("saving the usage snapshot of {provider} failed: {error}");
        }
    }
    Ok(result)
}

async fn run_account_usage(
    manager: PluginManagerState,
    provider: String,
    account: Option<String>,
    proxy: Option<String>,
    print_only: bool,
    asked: bool,
    usage_cmd_only: bool,
) -> Result<Value, String> {
    let account_key = account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.as_str());
    let proxy =
        gateway_bridge::resolve_plugin_proxy(&manager, &provider, account_key, proxy.as_deref())
            .await?;
    let result = manager
        .host()
        .usage(json!({
            "provider": provider,
            "account": account,
            "proxy": proxy,
            "printOnly": print_only,
            "asked": asked,
            "usageCmdOnly": usage_cmd_only,
        }))
        .await?;
    if let Err(error) = record_usage_snapshot(manager.db(), &provider, account.as_deref(), &result)
    {
        log::warn!("saving the usage snapshot of {provider} failed: {error}");
    }
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_account_usage(
    manager: State<'_, PluginManagerState>,
    provider: String,
    account: Option<String>,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    run_account_usage(manager, provider, account, proxy, false, false, false).await
}

/// `plugins_account_usage` with the host's Magpie `usageOf` flags: `printOnly`,
/// `asked` and `usageCmdOnly`. Kept as its own command so the existing
/// four-argument callers stay source-compatible.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_account_usage_with_options(
    manager: State<'_, PluginManagerState>,
    provider: String,
    account: Option<String>,
    proxy: Option<String>,
    print_only: Option<bool>,
    asked: Option<bool>,
    usage_cmd_only: Option<bool>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    run_account_usage(
        manager,
        provider,
        account,
        proxy,
        print_only.unwrap_or(false),
        asked.unwrap_or(false),
        usage_cmd_only.unwrap_or(false),
    )
    .await
}

/// Run one card action a provider declared (`auth.action`, e.g. renew or
/// redeem a code). Returns `{message, messages?, url?}` from the plugin.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_run_account_action(
    manager: State<'_, PluginManagerState>,
    provider: String,
    account: Option<String>,
    id: String,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let account_key = account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.as_str());
    let proxy =
        gateway_bridge::resolve_plugin_proxy(&manager, &provider, account_key, proxy.as_deref())
            .await?;
    manager
        .host()
        .action(json!({
            "provider": provider,
            "account": account,
            "id": id,
            "proxy": proxy,
        }))
        .await
}

/// Record one manual single-account check-in through the unified recorder:
/// account metadata, a `source = "manual"` run record and the plan's
/// `last_run_at`, then notify listeners.
///
/// The `plugins_account_checkin` command signature stays unchanged for the
/// control API caller; the event goes through the scheduler's captured handle.
fn record_manual_checkin_outcome(
    manager: &super::PluginManagerState,
    provider: &str,
    account_key: &str,
    result: &Value,
) {
    let config = match super::checkin::store::load_config(manager.db()) {
        Ok(config) => config,
        Err(error) => {
            log::warn!("loading the check-in schedule for a manual run failed: {error}");
            super::checkin::types::CheckinScheduleConfig::default()
        }
    };
    let (plan_id, plan_name, window_label) =
        super::checkin::store::plan_context_for_provider(&config, provider);
    let provider_name = super::checkin::store::provider_display_names(manager)
        .get(provider)
        .cloned()
        .unwrap_or_else(|| provider.to_string());
    let account_display_name = store::list_account_metas(manager.db())
        .ok()
        .and_then(|metas| {
            metas
                .into_iter()
                .find(|meta| meta.id == account_key)
                .map(|meta| meta.display_name)
                .filter(|name| !name.trim().is_empty())
        })
        .unwrap_or_else(|| account_key.to_string());
    let context = super::checkin::types::RecordCheckinContext {
        plan_id,
        plan_name,
        provider_id: provider.to_string(),
        provider_name,
        account_key: account_key.to_string(),
        account_display_name,
        source: "manual".to_string(),
        window_label,
        fixed_retry_slot: None,
    };
    let now = super::checkin::planner::beijing_now();
    match super::checkin::store::record_checkin_outcome(
        manager.db(),
        manager.paths(),
        &context,
        result,
        now,
    ) {
        Ok(record) => manager.checkin().emit_changed(json!({
            "change": "run",
            "planId": record.plan_id,
            "planName": record.plan_name,
            "providerId": record.provider_id,
            "accountKey": record.account_key,
            "source": record.source,
            "outcome": record.outcome,
        })),
        Err(error) => log::warn!("saving the check-in result of {provider} failed: {error}"),
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_account_checkin(
    manager: State<'_, PluginManagerState>,
    provider: String,
    account: Option<String>,
    proxy: Option<String>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let account_key = account
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.as_str());
    let proxy = match gateway_bridge::resolve_plugin_proxy(
        &manager,
        &provider,
        account_key,
        proxy.as_deref(),
    )
    .await
    {
        Ok(proxy) => proxy,
        Err(error) => {
            log::warn!("resolving the proxy for a manual check-in of {provider} failed: {error}");
            return Err(error);
        }
    };
    let result = match manager
        .host()
        .checkin(json!({ "provider": provider, "account": account, "proxy": proxy }))
        .await
    {
        Ok(result) => result,
        Err(error) => {
            let failed = json!({ "outcome": "failed", "message": &error });
            record_manual_checkin_outcome(&manager, &provider, account_key, &failed);
            return Err(error);
        }
    };
    // A manual press also updates the account's card and the daily automatic
    // pass's bookkeeping, so it never asks the vendor twice the same day.
    record_manual_checkin_outcome(&manager, &provider, account_key, &result);
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_account_set_auto_checkin(
    manager: State<'_, PluginManagerState>,
    account: String,
    plugin_id: String,
    provider: Option<String>,
    enabled: bool,
) -> Result<PluginAccountMetaRecord, String> {
    let existing = store::list_account_metas(manager.db())?
        .into_iter()
        .find(|meta| meta.id == account);
    let mut record = existing.unwrap_or_else(|| PluginAccountMetaRecord {
        id: account.clone(),
        plugin_id: plugin_id.clone(),
        ..PluginAccountMetaRecord::default()
    });
    record.auto_checkin = enabled;
    if let Some(provider) = provider.filter(|value| !value.trim().is_empty()) {
        record.provider_id = provider;
    }
    if record.plugin_id.trim().is_empty() {
        record.plugin_id = plugin_id;
    }
    store::upsert_account_meta(manager.db(), &record)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_provider_auto_checkin(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    enabled: bool,
) -> Result<bool, String> {
    let saved = store::set_provider_auto_checkin(manager.db(), &provider_id, enabled)?;
    // The channel-level switch edits the check-in schedule in reverse too, so
    // notify the orchestration page to refresh its snapshot.
    manager.checkin().emit_changed(json!({
        "change": "plan",
        "providerId": provider_id.trim(),
    }));
    Ok(saved)
}

/// Persist one channel-level account scheduling strategy and return its
/// canonical spelling.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_provider_account_strategy(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    strategy: String,
) -> Result<String, String> {
    store::set_provider_account_strategy(manager.db(), &provider_id, &strategy)
}

/// Persist one channel-level proxy selection for a plugin provider.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_provider_proxy(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    proxy: Option<ProxySelection>,
) -> Result<(), String> {
    store::set_provider_proxy(manager.db(), &provider_id, proxy)?;
    manager.gateway().clear_provider_cache();
    Ok(())
}

/// Persist one account-level proxy selection override.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_account_proxy(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    account: String,
    proxy: Option<ProxySelection>,
) -> Result<(), String> {
    store::set_account_proxy(manager.db(), &provider_id, &account, proxy)?;
    manager.gateway().clear_provider_cache();
    Ok(())
}

/// Persist one provider channel's tags and return the normalized list.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_provider_tags(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    tags: Vec<String>,
) -> Result<Vec<String>, String> {
    store::set_provider_tags(manager.db(), &provider_id, &tags)
}

/// Shared implementation of [`plugins_set_provider_overrides`], split from the
/// command so it can be unit tested without a Tauri runtime.
fn set_provider_overrides_for_manager(
    manager: &PluginManager,
    provider_id: &str,
    header_overrides: Vec<CustomHeaderOverride>,
    body_overrides: Vec<CustomBodyOverride>,
) -> Result<PluginProviderOverrides, String> {
    let saved =
        store::set_provider_overrides(manager.db(), provider_id, header_overrides, body_overrides)?;
    manager.gateway().clear_provider_cache();
    Ok(saved)
}

/// Shared implementation of [`plugins_set_provider_transform_options`], split
/// from the command so it can be unit tested without a Tauri runtime.
fn set_provider_transform_options_for_manager(
    manager: &PluginManager,
    provider_id: &str,
    transform_options: CustomTransformOptions,
) -> Result<CustomTransformOptions, String> {
    let saved = store::set_provider_transform_options(manager.db(), provider_id, transform_options)?;
    manager.gateway().clear_provider_cache();
    Ok(saved)
}

/// Persist one provider channel's request header/body overrides and return the
/// normalized pair.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_provider_overrides(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    header_overrides: Vec<CustomHeaderOverride>,
    body_overrides: Vec<CustomBodyOverride>,
) -> Result<PluginProviderOverrides, String> {
    set_provider_overrides_for_manager(
        manager.inner().as_ref(),
        &provider_id,
        header_overrides,
        body_overrides,
    )
}

/// Persist one provider channel's request-shape transform options and return
/// the normalized value.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_provider_transform_options(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    transform_options: CustomTransformOptions,
) -> Result<CustomTransformOptions, String> {
    set_provider_transform_options_for_manager(
        manager.inner().as_ref(),
        &provider_id,
        transform_options,
    )
}

/// Shared implementation of bulk channel tag management, split from the
/// command so it can be unit tested without a Tauri runtime.
fn bulk_manage_channel_tags_for_db(
    db: &SqliteDbState,
    input: BulkManageChannelTagsInput,
) -> Result<BulkManageChannelTagsResult, String> {
    let mut seen_ids: HashSet<String> = HashSet::new();
    let channel_ids: Vec<String> = input
        .channel_ids
        .iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty() && seen_ids.insert(id.clone()))
        .collect();
    let add_tags = normalize_channel_tags(&input.add_tags)?;
    let remove_tags = normalize_channel_tags(&input.remove_tags)?;
    if channel_ids.is_empty() || (add_tags.is_empty() && remove_tags.is_empty()) {
        return Ok(BulkManageChannelTagsResult::default());
    }
    let mut custom_ids = Vec::new();
    let mut provider_ids = Vec::new();
    for channel_id in &channel_ids {
        if super::custom_channels::is_custom_provider(channel_id, None) {
            custom_ids.push(channel_id.clone());
        } else {
            provider_ids.push(channel_id.clone());
        }
    }
    // Validate and apply both stores inside one SQLite transaction so a
    // failure on either side (for example a provider whose merged tags exceed
    // the limit) rolls back every write and leaves both stores untouched.
    let (custom_records, provider_tags) = db.with_conn(|conn| {
        let transaction = conn
            .unchecked_transaction()
            .map_err(|error| format!("Failed to start bulk channel tags transaction: {error}"))?;
        let custom_records = if custom_ids.is_empty() {
            Vec::new()
        } else {
            super::custom_channels::bulk_manage_custom_channel_tags_in_conn(
                &transaction,
                &custom_ids,
                &add_tags,
                &remove_tags,
            )?
        };
        let provider_tags = if provider_ids.is_empty() {
            HashMap::new()
        } else {
            store::bulk_manage_provider_tags_in_conn(
                &transaction,
                &provider_ids,
                &add_tags,
                &remove_tags,
            )?
        };
        transaction
            .commit()
            .map_err(|error| format!("Failed to commit bulk channel tags transaction: {error}"))?;
        Ok((custom_records, provider_tags))
    })?;
    let custom_channels = if custom_records.is_empty() {
        Vec::new()
    } else {
        super::custom_channels::custom_channel_views_for_records(db, &custom_records)?
    };
    Ok(BulkManageChannelTagsResult {
        updated_count: custom_channels.len() + provider_tags.len(),
        custom_channels,
        provider_tags,
    })
}

/// Add and/or remove tags across a mixed selection of custom and plugin
/// channels.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_bulk_manage_channel_tags(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: BulkManageChannelTagsInput,
) -> Result<BulkManageChannelTagsResult, String> {
    let result = bulk_manage_channel_tags_for_db(manager.db(), input)?;
    if !result.custom_channels.is_empty() {
        let _ = app.emit("config-changed", "window");
        let _ = app.emit("config-changed", "custom-channels");
    }
    Ok(result)
}

fn normalized_rate_limit_channel_id(channel_id: &str) -> Result<String, String> {
    let trimmed = channel_id.trim();
    if trimmed.is_empty() {
        return Err("Channel id cannot be empty".to_string());
    }
    Ok(trimmed.to_string())
}

fn custom_channel_rate_limit_subjects(
    record: &super::custom_channels::CustomChannelRecord,
) -> Vec<(String, Option<String>)> {
    record
        .active_api_keys()
        .into_iter()
        .map(|key| {
            let label = super::custom_channels::api_key_preview(&key);
            (credential_subject_key(&key), Some(label))
        })
        .collect()
}

fn plugin_provider_rate_limit_subjects_from_accounts(
    accounts: &[PluginAccountSummary],
    provider_id: &str,
) -> Vec<(String, Option<String>)> {
    accounts
        .iter()
        .filter(|account| account.provider == provider_id && account.enabled)
        .map(|account| {
            let label = if account.display_name.trim().is_empty() {
                account.account.clone()
            } else {
                account.display_name.trim().to_string()
            };
            (account_subject_key(&account.account), Some(label))
        })
        .collect()
}

fn plugin_provider_rate_limit_subjects(
    db: &SqliteDbState,
    manager: &PluginManagerState,
    provider_id: &str,
) -> Result<Vec<(String, Option<String>)>, String> {
    let accounts = auth::list_accounts(db, manager.paths())?;
    Ok(plugin_provider_rate_limit_subjects_from_accounts(
        &accounts,
        provider_id,
    ))
}

fn custom_channel_rate_limit_status(
    manager: &PluginManagerState,
    record: &super::custom_channels::CustomChannelRecord,
) -> ChannelRateLimitStatus {
    let active_config = record.rate_limit.as_ref().filter(|config| config.is_active());
    let subjects = match active_config {
        Some(config) if config.needs_credential_subjects() => {
            custom_channel_rate_limit_subjects(record)
        }
        _ => Vec::new(),
    };
    manager
        .rate_limiter()
        .get_channel_status(&record.id, active_config, &subjects)
}

fn plugin_provider_rate_limit_status(
    db: &SqliteDbState,
    manager: &PluginManagerState,
    provider_id: &str,
    config: Option<ChannelRateLimitConfig>,
) -> Result<ChannelRateLimitStatus, String> {
    let active_config = config.filter(|config| config.is_active());
    let subjects = match active_config.as_ref() {
        Some(config) if config.needs_credential_subjects() => {
            plugin_provider_rate_limit_subjects(db, manager, provider_id)?
        }
        _ => Vec::new(),
    };
    Ok(manager
        .rate_limiter()
        .get_channel_status(provider_id, active_config.as_ref(), &subjects))
}

/// Remove persisted rate limit configs and live counters of plugin providers
/// that no longer belong to any installed plugin.
fn clear_provider_rate_limits(manager: &PluginManagerState, provider_ids: &HashSet<String>) {
    for provider_id in provider_ids {
        if let Err(error) = store::set_provider_rate_limit(manager.db(), provider_id, None) {
            log::warn!(
                "Failed to remove the rate limit config of uninstalled plugin provider '{provider_id}': {error}"
            );
        }
        manager.rate_limiter().sync_channel_config(provider_id, None);
        let _ = manager.rate_limiter().reset_channel(provider_id, None);
    }
}

/// Remove persisted request header/body overrides and transform options of
/// plugin providers that no longer belong to any installed plugin, so a later
/// provider reusing the same id never inherits stale request rewriting.
fn clear_provider_request_overlays(manager: &PluginManagerState, provider_ids: &HashSet<String>) {
    for provider_id in provider_ids {
        if let Err(error) =
            store::set_provider_overrides(manager.db(), provider_id, Vec::new(), Vec::new())
        {
            log::warn!(
                "Failed to remove the request overrides of uninstalled plugin provider '{provider_id}': {error}"
            );
        }
        if let Err(error) = store::set_provider_transform_options(
            manager.db(),
            provider_id,
            CustomTransformOptions::default(),
        ) {
            log::warn!(
                "Failed to remove the transform options of uninstalled plugin provider '{provider_id}': {error}"
            );
        }
    }
}

/// Sync runtime limiters and clean counters after a channel rate limit save.
///
/// Clearing a config wipes every counter of the channel so re-enabling it
/// starts fresh; changing a config keeps the current counters (raising or
/// lowering a limit must not lose usage), except for model rules removed by the
/// edit whose own buckets are dropped. The channel default bucket and every
/// surviving model bucket stay untouched.
fn apply_saved_channel_rate_limit(
    manager: &PluginManagerState,
    channel_id: &str,
    previous: Option<&ChannelRateLimitConfig>,
    saved: Option<&ChannelRateLimitConfig>,
) {
    manager
        .rate_limiter()
        .apply_saved_config(channel_id, previous, saved);
}

/// Persist one channel's rate limit configuration (custom channel or plugin
/// provider) and sync the runtime concurrency limiters.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_channel_rate_limit(
    app: AppHandle,
    db: State<'_, SqliteDbState>,
    manager: State<'_, PluginManagerState>,
    channel_id: String,
    rate_limit: Option<ChannelRateLimitConfig>,
) -> Result<Option<ChannelRateLimitConfig>, String> {
    let channel_id = normalized_rate_limit_channel_id(&channel_id)?;
    let is_custom = super::custom_channels::is_custom_provider(&channel_id, None);
    let previous = if is_custom {
        super::custom_channels::get_custom_channel_record(db.inner(), &channel_id)
            .ok()
            .flatten()
            .and_then(|record| record.rate_limit)
    } else {
        store::get_provider_rate_limit(db.inner(), &channel_id)
            .ok()
            .flatten()
    };
    let saved = if is_custom {
        super::custom_channels::set_custom_channel_rate_limit(db.inner(), &channel_id, rate_limit)?
    } else {
        store::set_provider_rate_limit(db.inner(), &channel_id, rate_limit)?
    };
    apply_saved_channel_rate_limit(manager.inner(), &channel_id, previous.as_ref(), saved.as_ref());
    if is_custom {
        let _ = app.emit("config-changed", "window");
        let _ = app.emit("config-changed", "custom-channels");
    } else {
        manager.gateway().clear_provider_cache();
    }
    Ok(saved)
}

/// Return the live rate limit status of one channel.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_channel_rate_limit_status(
    db: State<'_, SqliteDbState>,
    manager: State<'_, PluginManagerState>,
    channel_id: String,
) -> Result<ChannelRateLimitStatus, String> {
    let channel_id = normalized_rate_limit_channel_id(&channel_id)?;
    if super::custom_channels::is_custom_provider(&channel_id, None) {
        let record = super::custom_channels::get_custom_channel_record(db.inner(), &channel_id)?
            .ok_or_else(|| format!("Custom channel '{channel_id}' was not found"))?;
        Ok(custom_channel_rate_limit_status(manager.inner(), &record))
    } else {
        let config = store::get_provider_rate_limit(db.inner(), &channel_id)?;
        plugin_provider_rate_limit_status(db.inner(), manager.inner(), &channel_id, config)
    }
}

/// Return live rate limit statuses for every channel with rate limits
/// configured (custom channels and plugin providers).
#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_channel_rate_limit_statuses(
    db: State<'_, SqliteDbState>,
    manager: State<'_, PluginManagerState>,
) -> Result<HashMap<String, ChannelRateLimitStatus>, String> {
    let mut statuses = HashMap::new();
    for record in super::custom_channels::list_custom_channel_records(db.inner())? {
        if record
            .rate_limit
            .as_ref()
            .is_some_and(|config| config.is_active())
        {
            let status = custom_channel_rate_limit_status(manager.inner(), &record);
            statuses.insert(record.id.clone(), status);
        }
    }
    let settings = store::get_plugin_settings(db.inner())?;
    let plugin_configs: Vec<(String, ChannelRateLimitConfig)> = settings
        .provider_rate_limits
        .into_iter()
        .filter(|(_, config)| config.is_active())
        .collect();
    if !plugin_configs.is_empty() {
        let needs_accounts = plugin_configs
            .iter()
            .any(|(_, config)| config.needs_credential_subjects());
        let accounts = if needs_accounts {
            auth::list_accounts(db.inner(), manager.paths())?
        } else {
            Vec::new()
        };
        for (provider_id, config) in plugin_configs {
            let subjects = if config.needs_credential_subjects() {
                plugin_provider_rate_limit_subjects_from_accounts(&accounts, &provider_id)
            } else {
                Vec::new()
            };
            let status = manager.rate_limiter().get_channel_status(
                &provider_id,
                Some(&config),
                &subjects,
            );
            statuses.insert(provider_id, status);
        }
    }
    Ok(statuses)
}

/// Clear rate limit counters for one channel (or one subject) and flush them.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_reset_channel_rate_limit(
    manager: State<'_, PluginManagerState>,
    channel_id: String,
    subject_key: Option<String>,
) -> Result<(), String> {
    let channel_id = normalized_rate_limit_channel_id(&channel_id)?;
    manager
        .rate_limiter()
        .reset_channel(&channel_id, subject_key.as_deref())
}

/// Persist the display order of one provider's accounts.
///
/// `account_keys` is the user's order. Keys that do not belong to this
/// provider are dropped; the provider's accounts missing from the list keep
/// their current relative order after the listed ones. Every account gets a
/// contiguous `sort_index`, creating default metadata when it has none.
fn reorder_plugin_accounts(
    manager: &PluginManagerState,
    provider_id: &str,
    plugin_id: &str,
    account_keys: &[String],
) -> Result<Vec<PluginAccountSummary>, String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let plugin_id = plugin_id.trim();
    if plugin_id.is_empty() {
        return Err("Plugin id cannot be empty".to_string());
    }
    let accounts = auth::list_accounts(manager.db(), manager.paths())?;
    let provider_accounts = accounts
        .iter()
        .filter(|account| account.provider == provider_id)
        .map(|account| account.account.clone())
        .collect::<Vec<_>>();

    let mut ordered: Vec<String> = Vec::with_capacity(provider_accounts.len());
    let mut seen: HashSet<String> = HashSet::new();
    for key in account_keys {
        let key = key.trim();
        if key.is_empty()
            || !provider_accounts.iter().any(|account| account == key)
            || !seen.insert(key.to_string())
        {
            continue;
        }
        ordered.push(key.to_string());
    }
    for account in provider_accounts {
        if seen.insert(account.clone()) {
            ordered.push(account);
        }
    }

    let mut metas = store::list_account_metas(manager.db())?
        .into_iter()
        .map(|meta| (meta.id.clone(), meta))
        .collect::<HashMap<_, _>>();
    for (index, account_key) in ordered.iter().enumerate() {
        let mut meta = metas
            .remove(account_key)
            .unwrap_or_else(|| PluginAccountMetaRecord {
                id: account_key.clone(),
                plugin_id: plugin_id.to_string(),
                provider_id: provider_id.to_string(),
                ..PluginAccountMetaRecord::default()
            });
        if meta.plugin_id.trim().is_empty() {
            meta.plugin_id = plugin_id.to_string();
        }
        if meta.provider_id.trim().is_empty() {
            meta.provider_id = provider_id.to_string();
        }
        meta.sort_index = index as i64;
        store::upsert_account_meta(manager.db(), &meta)?;
    }
    auth::list_accounts(manager.db(), manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_reorder_accounts(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    plugin_id: String,
    account_keys: Vec<String>,
) -> Result<Vec<PluginAccountSummary>, String> {
    reorder_plugin_accounts(manager.inner(), &provider_id, &plugin_id, &account_keys)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_account_set_enabled(
    manager: State<'_, PluginManagerState>,
    account: String,
    plugin_id: String,
    provider: Option<String>,
    display_name: Option<String>,
    enabled: bool,
) -> Result<PluginAccountMetaRecord, String> {
    let existing = store::list_account_metas(manager.db())?
        .into_iter()
        .find(|meta| meta.id == account);
    let mut record = existing.unwrap_or_else(|| PluginAccountMetaRecord {
        id: account.clone(),
        plugin_id: plugin_id.clone(),
        ..PluginAccountMetaRecord::default()
    });
    record.enabled = enabled;
    if let Some(provider) = provider.filter(|value| !value.trim().is_empty()) {
        record.provider_id = provider;
    }
    if let Some(display_name) = display_name {
        record.display_name = display_name;
    }
    if record.plugin_id.trim().is_empty() {
        record.plugin_id = plugin_id;
    }
    store::upsert_account_meta(manager.db(), &record)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_set_provider_option(
    manager: State<'_, PluginManagerState>,
    provider_id: String,
    options: Value,
) -> Result<PluginProviderOptionValue, String> {
    let manager = manager.inner().clone();
    let record = store::set_provider_option(manager.db(), &provider_id, &options)?;
    manager.gateway().clear_provider_cache();

    if let Err(error) = manager
        .host()
        .set_provider_options(provider_options_value(manager.db())?)
        .await
    {
        log::warn!("pushing provider options to the plugin host failed: {error}");
    }
    Ok(record)
}

// ---- plugin tools -> central MCP server ------------------------------------

const PLUGIN_TOOLS_MCP_SERVER_NAME: &str = "ai-toolbox-plugins";
const PLUGIN_TOOLS_MCP_SERVER_DESCRIPTION: &str = "AI Toolbox plugin tools (Streamable HTTP MCP)";

/// The gateway's current listen target and whether it is actually running.
/// A stopped gateway still has a configured port, so the URL a user copies
/// stays stable until they start it.
fn gateway_listen_target(app: &AppHandle, db: &SqliteDbState) -> (bool, String, u16) {
    if let Some(state) = app.try_state::<crate::coding::proxy_gateway::ProxyGatewayState>() {
        if let Ok(manager) = state.manager.lock() {
            let status = manager.status();
            if status.running {
                if let Some(port) = status.listen_port {
                    return (true, status.listen_host, port);
                }
            }
        }
    }
    let settings = crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(db)
        .unwrap_or_default();
    (false, settings.listen_host, settings.listen_port)
}

/// A host a client on this machine can dial: wildcard binds become loopback.
fn endpoint_host(host: &str) -> String {
    match host.trim() {
        "" | "0.0.0.0" | "::" | "[::]" => "127.0.0.1".to_string(),
        host => host.to_string(),
    }
}

/// The MCP endpoint and its Magpie-compatible alias.
fn plugin_tools_urls(host: &str, port: u16) -> (String, String) {
    let host = endpoint_host(host);
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    (
        format!("http://{authority}{}", tools_mcp::MCP_PATH),
        format!("http://{authority}{}", tools_mcp::MCP_ALIAS_PATH),
    )
}

fn plugin_display_name(record: &InstalledPluginRecord) -> String {
    if record.display_name.trim().is_empty() {
        record.package_name.clone()
    } else {
        record.display_name.clone()
    }
}

/// The central HTTP MCP server that mirrors the plugin tools endpoint, if it
/// was created before.
async fn find_plugin_tools_mcp_server(
    db: &SqliteDbState,
) -> Option<crate::coding::mcp::types::McpServer> {
    crate::coding::mcp::mcp_store::get_mcp_servers(db)
        .await
        .ok()?
        .into_iter()
        .find(|server| {
            server.name == PLUGIN_TOOLS_MCP_SERVER_NAME
                || (server.server_type == "http"
                    && server
                        .server_config
                        .get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|url| {
                            url.trim_end_matches('/').ends_with(tools_mcp::MCP_PATH)
                        }))
        })
}

/// Every tool the enabled provider plugins offer, plus where the gateway
/// serves them. Reading the list never starts Bun unless a provider plugin is
/// enabled.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_list_tools(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
) -> Result<PluginToolsSummaryDto, String> {
    let manager = manager.inner().clone();
    let (gateway_running, host, port) = gateway_listen_target(&app, manager.db());
    let (endpoint_url, alias_url) = plugin_tools_urls(&host, port);
    let sets = manager.host().list_tools().await?;
    let records = store::list_installed_plugins(manager.db())?;
    let by_spec = records
        .iter()
        .map(|record| (record.spec.as_str(), record))
        .collect::<HashMap<_, _>>();
    let tools = tools_mcp::named_tools(&sets)
        .into_iter()
        .map(|tool| {
            let record = by_spec.get(tool.spec.as_str()).copied();
            PluginToolDto {
                plugin_id: record.map(|record| record.id.clone()).unwrap_or_default(),
                plugin_spec: tool.spec.clone(),
                plugin_name: record
                    .map(plugin_display_name)
                    .unwrap_or_else(|| tool.spec.clone()),
                tool_name: tool.tool_name,
                mcp_name: tool.mcp_name,
                description: tool.description,
                input_schema: tool.parameters,
            }
        })
        .collect();
    let mcp_server_id = find_plugin_tools_mcp_server(manager.db())
        .await
        .map(|server| server.id);
    Ok(PluginToolsSummaryDto {
        endpoint_url,
        alias_url,
        gateway_running,
        mcp_server_id,
        tools,
    })
}

/// Pick the tools the central plugin-tools MCP server is enabled for: the
/// user's preferred tools when configured, otherwise every installed tool that
/// supports MCP.
fn plugin_tools_server_enabled_tools_for(
    preferred_tools: &[String],
    installed_mcp_tool_keys: &[String],
) -> Vec<String> {
    if preferred_tools.is_empty() {
        installed_mcp_tool_keys.to_vec()
    } else {
        preferred_tools.to_vec()
    }
}

async fn plugin_tools_server_enabled_tools(db: &SqliteDbState) -> Result<Vec<String>, String> {
    let preferences = crate::coding::mcp::mcp_store::get_mcp_preferences(db).await?;
    if !preferences.preferred_tools.is_empty() {
        return Ok(plugin_tools_server_enabled_tools_for(
            &preferences.preferred_tools,
            &[],
        ));
    }
    let custom_tools = crate::coding::tools::custom_store::get_custom_tools(db)
        .await
        .unwrap_or_default();
    let mut installed = Vec::new();
    for tool in crate::coding::tools::detection::get_mcp_runtime_tools(&custom_tools) {
        if crate::coding::tools::detection::is_tool_installed_with_db_async(db, &tool).await {
            installed.push(tool.key);
        }
    }
    Ok(plugin_tools_server_enabled_tools_for(&[], &installed))
}

/// Create or refresh the central `ai-toolbox-plugins` MCP server. A server
/// that exists but was never enabled for any tool gets the current selection
/// so a stale empty record cannot keep the endpoint unused. Returns its id and
/// the tool keys it is enabled for.
async fn upsert_plugin_tools_mcp_server(
    db: &SqliteDbState,
    endpoint_url: String,
) -> Result<(String, Vec<String>), String> {
    let now = crate::coding::mcp::types::now_ms();
    let enabled_tools = plugin_tools_server_enabled_tools(db).await?;
    match find_plugin_tools_mcp_server(db).await {
        Some(mut server) => {
            let mut config = server.server_config.clone();
            if !config.is_object() {
                config = json!({});
            }
            config["url"] = Value::String(endpoint_url);
            server.server_config = config;
            if server.enabled_tools.is_empty() {
                server.enabled_tools = enabled_tools;
            }
            server.updated_at = now;
            let server_id = crate::coding::mcp::mcp_store::upsert_mcp_server(db, &server).await?;
            Ok((server_id, server.enabled_tools))
        }
        None => {
            let server = crate::coding::mcp::types::McpServer {
                id: String::new(),
                name: PLUGIN_TOOLS_MCP_SERVER_NAME.to_string(),
                server_type: "http".to_string(),
                server_config: json!({ "url": endpoint_url }),
                enabled_tools: enabled_tools.clone(),
                sync_details: None,
                description: Some(PLUGIN_TOOLS_MCP_SERVER_DESCRIPTION.to_string()),
                user_group: None,
                user_note: None,
                tags: Vec::new(),
                timeout: None,
                sort_index: 0,
                management_enabled: true,
                disabled_previous_tools: Vec::new(),
                created_at: now,
                updated_at: now,
            };
            let server_id = crate::coding::mcp::mcp_store::upsert_mcp_server(db, &server).await?;
            Ok((server_id, enabled_tools))
        }
    }
}

/// Create or refresh the central `ai-toolbox-plugins` MCP server so every
/// tool's config points at the gateway, then re-sync all MCP servers.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_sync_tools_mcp_server(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
) -> Result<String, String> {
    let manager = manager.inner().clone();
    let (_running, host, port) = gateway_listen_target(&app, manager.db());
    let (endpoint_url, _alias_url) = plugin_tools_urls(&host, port);
    let (server_id, enabled_tools) =
        upsert_plugin_tools_mcp_server(manager.db(), endpoint_url).await?;

    let results =
        crate::coding::mcp::commands::mcp_sync_all(app.clone(), app.state::<SqliteDbState>())
            .await
            .map_err(|error| {
                format!("Syncing MCP servers after the plugin tools server update failed: {error}")
            })?;

    // `McpSyncResultDto` names the tool, not the server, so attribute failures
    // to this server by the tools it is enabled for. A failed projection must
    // never be reported as a successful sync.
    let failures = results
        .iter()
        .filter(|result| !result.success && enabled_tools.contains(&result.tool))
        .map(|result| {
            format!(
                "{}: {}",
                result.tool,
                result.error_message.as_deref().unwrap_or("unknown error")
            )
        })
        .collect::<Vec<_>>();
    if !failures.is_empty() {
        return Err(format!(
            "The plugin tools MCP server was updated, but syncing it to these tools failed: {}",
            failures.join("; ")
        ));
    }

    Ok(server_id)
}

// ---- plugin web search / page read aggregation ------------------------------

/// Every search / read source the enabled plugins declare, the current cache
/// size and where `/mcp/plugins` currently serves the built-in tools.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_list_searches(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
) -> Result<PluginSearchListingView, String> {
    let manager = manager.inner().clone();
    let (gateway_running, host, port) = gateway_listen_target(&app, manager.db());
    let (endpoint_url, _alias_url) = plugin_tools_urls(&host, port);
    let config = store::get_search_config(manager.db())?;
    let sources = search_hub::discover_sources(&manager, &config).await?;
    let mcp_server = find_plugin_tools_mcp_server(manager.db()).await;
    let mcp_server_id = mcp_server
        .as_ref()
        .map(|server| server.id.clone())
        .unwrap_or_default();
    let mcp_synced = mcp_server.as_ref().is_some_and(|server| {
        server
            .server_config
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| {
                url.trim().trim_end_matches('/') == endpoint_url.trim_end_matches('/')
            })
    });
    Ok(PluginSearchListingView {
        sources: sources.iter().map(PluginSearchSourceView::from).collect(),
        cache_entries: manager.search_hub().cache_len(),
        endpoint_url,
        gateway_running,
        mcp_server_id,
        mcp_synced,
    })
}

/// The persisted search hub config (defaults when none was saved yet).
#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_search_config(
    manager: State<'_, PluginManagerState>,
) -> Result<PluginSearchConfig, String> {
    store::get_search_config(manager.db())
}

/// Validate, normalize and persist the search hub config. Changing routing or
/// cache settings clears the in-process query cache.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_save_search_config(
    manager: State<'_, PluginManagerState>,
    config: PluginSearchConfig,
) -> Result<PluginSearchConfig, String> {
    let saved = store::save_search_config(manager.db(), &config)?;
    manager.search_hub().clear_cache();
    Ok(saved)
}

/// Drop every cached search query and report how many entries were removed.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_clear_search_cache(
    manager: State<'_, PluginManagerState>,
) -> Result<PluginSearchCacheClearResult, String> {
    let cleared = manager.search_hub().clear_cache();
    Ok(PluginSearchCacheClearResult { cleared })
}

/// Run a web search across the enabled plugin search sources.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_run_web_search(
    manager: State<'_, PluginManagerState>,
    request: PluginWebSearchRequest,
) -> Result<PluginWebSearchResponse, String> {
    let manager = manager.inner().clone();
    let config = store::get_search_config(manager.db())?;
    let sources = search_hub::discover_sources(&manager, &config).await?;
    let backend = search_hub::HostSearchBackend::new(manager.clone());
    search_hub::execute_search(
        &config,
        &sources,
        &backend,
        manager.search_hub().cache(),
        request,
    )
    .await
}

/// Read pages through the enabled plugin sources that declare a `read` hook.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_run_web_fetch(
    manager: State<'_, PluginManagerState>,
    request: PluginWebFetchRequest,
) -> Result<PluginWebFetchResponse, String> {
    let manager = manager.inner().clone();
    let config = store::get_search_config(manager.db())?;
    let sources = search_hub::discover_sources(&manager, &config).await?;
    let backend = search_hub::HostSearchBackend::new(manager.clone());
    search_hub::execute_fetch(&config, &sources, &backend, request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::gateway_bridge::PluginProviderRow;

    #[test]
    fn installed_plugins_include_builtin_agents_as_virtual_records() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));
        crate::plugins::agent_rt::store::set_builtin_agent_installed(&db, "antigravity_app", true)
            .unwrap();
        crate::plugins::agent_rt::store::set_agent_enabled(&db, "antigravity_app", false).unwrap();

        let installed = vec![InstalledPluginRecord {
            id: "demo".to_string(),
            package_name: "demo".to_string(),
            ..InstalledPluginRecord::default()
        }];
        let records = list_installed_with_builtin_agents(&manager, installed).unwrap();

        assert_eq!(records.len(), 2);
        let agent = &records[0];
        assert_eq!(agent.id, "agent:antigravity_app");
        assert_eq!(agent.spec, "builtin:antigravity_app");
        assert_eq!(agent.package_name, "antigravity_app");
        assert_eq!(agent.display_name, "Antigravity");
        assert_eq!(agent.version, "1.0.0");
        assert_eq!(agent.kind, PluginKind::Agent);
        assert_eq!(agent.source_type, "builtin");
        assert_eq!(agent.icon, "antigravity");
        assert!(!agent.enabled);
        assert_eq!(records[1].id, "demo");
    }

    #[test]
    fn uninstalled_builtin_agents_are_hidden_from_the_installed_list() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db, root.path().join("app-data"));

        let installed = vec![InstalledPluginRecord {
            id: "demo".to_string(),
            package_name: "demo".to_string(),
            ..InstalledPluginRecord::default()
        }];
        let records = list_installed_with_builtin_agents(&manager, installed).unwrap();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "demo");
    }

    #[test]
    fn market_listings_drop_third_party_agent_packages_only() {
        let mut listings = vec![
            MarketPluginListing {
                package: "agent-package".to_string(),
                kind: "agent".to_string(),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "provider-package".to_string(),
                kind: String::new(),
                ..MarketPluginListing::default()
            },
            MarketPluginListing {
                package: "page-package".to_string(),
                kind: "page".to_string(),
                ..MarketPluginListing::default()
            },
        ];

        remove_third_party_agent_listings(&mut listings);

        assert_eq!(
            listings
                .iter()
                .map(|listing| listing.package.as_str())
                .collect::<Vec<_>>(),
            vec!["provider-package", "page-package"]
        );
    }

    #[test]
    fn builtin_agent_market_listing_describes_the_host_agent() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));

        let listings = builtin_agent_market_listings(&manager, None, None);
        let listing = listings
            .iter()
            .find(|listing| listing.builtin_agent_id.as_deref() == Some("antigravity_app"))
            .expect("built-in Antigravity listing");
        assert_eq!(listing.package, "builtin:antigravity_app");
        assert_eq!(listing.name, "Antigravity");
        assert_eq!(listing.kind, "agent");
        assert!(!listing.installed);
        assert!(listing.installed_version.is_none());
        assert_eq!(listing.latest_version.as_deref(), Some("1.0.0"));

        crate::plugins::agent_rt::store::set_builtin_agent_installed(&db, "antigravity_app", true)
            .unwrap();
        let listings = builtin_agent_market_listings(&manager, None, None);
        let listing = listings
            .iter()
            .find(|listing| listing.builtin_agent_id.as_deref() == Some("antigravity_app"))
            .expect("installed built-in Antigravity listing");
        assert!(listing.installed);
        assert_eq!(listing.installed_version.as_deref(), Some("1.0.0"));

        // The market's provider filter must not surface the built-in agent.
        assert!(builtin_agent_market_listings(&manager, None, Some("provider")).is_empty());
    }

    #[test]
    fn builtin_plugin_market_listing_describes_the_host_plugin() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));

        let listings = builtin_plugin_market_listings(&manager, None, None);
        let listing = listings
            .iter()
            .find(|listing| listing.package == "builtin:search-x")
            .expect("built-in SearchX listing");
        assert_eq!(listing.install_spec.as_deref(), Some("builtin:search-x"));
        assert_eq!(listing.name, "SearchX");
        assert_eq!(listing.kind, "provider");
        assert!(listing.builtin_agent_id.is_none());
        assert!(!listing.installed);
        assert!(listing.installed_version.is_none());
        assert_eq!(listing.latest_version.as_deref(), Some("1.0.0"));
        assert!(listing.icon.starts_with("data:image/svg+xml;base64,"));
        assert!(listing.summary["zh"].contains("SearXNG"));
        assert!(listing.summary["en"].contains("Tavily"));
        assert!(listing
            .summary
            .values()
            .any(|summary| summary.contains("SearXNG")));
        assert!(!listing.summary.values().any(|summary| summary.contains("WorkBuddy")));

        assert!(builtin_plugin_market_listings(&manager, Some("searchx"), None)
            .iter()
            .any(|listing| listing.package == "builtin:search-x"));
        assert!(builtin_plugin_market_listings(&manager, None, Some("provider"))
            .iter()
            .any(|listing| listing.package == "builtin:search-x"));
        assert!(builtin_plugin_market_listings(&manager, None, Some("page")).is_empty());

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "builtin:search-x".to_string(),
                spec: "builtin:search-x".to_string(),
                package_name: "@ai-toolbox/search-x".to_string(),
                version: "1.0.0".to_string(),
                source_type: "builtin".to_string(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        let listings = builtin_plugin_market_listings(&manager, None, None);
        let listing = listings
            .iter()
            .find(|listing| listing.package == "builtin:search-x")
            .unwrap();
        assert!(listing.installed);
        assert_eq!(listing.installed_version.as_deref(), Some("1.0.0"));
    }

    #[test]
    fn provider_listing_carries_saved_option_values() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::set_provider_option(&db, "demo", &json!({"fast": true})).unwrap();
        store::set_provider_option(&db, "other", &json!({"retries": 3})).unwrap();

        let listing = json!([
            {"id": "demo", "name": "Demo", "models": []},
            {"id": "unknown", "name": "Unknown", "models": []},
            "not-an-object",
        ]);
        let merged = attach_provider_option_values(&db, listing).unwrap();
        let rows = merged.as_array().unwrap();
        assert_eq!(rows[0]["optionValues"], json!({"fast": true}));
        assert_eq!(rows[1]["optionValues"], json!({}));
        assert_eq!(rows[2], json!("not-an-object"));
        assert_eq!(rows[0]["name"], "Demo");
    }

    #[test]
    fn provider_listing_without_saved_options_stays_empty() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let merged = attach_provider_option_values(&db, json!([{"id": "demo"}])).unwrap();
        assert_eq!(merged[0]["optionValues"], json!({}));
    }

    #[test]
    fn provider_listing_carries_the_channel_auto_checkin_switch() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::set_provider_auto_checkin(&db, "demo", true).unwrap();
        store::set_provider_auto_checkin(&db, "off", false).unwrap();

        let listing = json!([
            {"id": "demo", "name": "Demo"},
            {"id": "off", "name": "Off"},
            {"id": "unknown", "name": "Unknown"},
            "not-an-object",
        ]);
        store::set_provider_account_strategy(&db, "demo", "priority").unwrap();

        let merged = attach_provider_settings(&db, listing).unwrap();
        let rows = merged.as_array().unwrap();
        assert_eq!(rows[0]["autoCheckin"], true);
        assert_eq!(rows[1]["autoCheckin"], false);
        assert_eq!(rows[2]["autoCheckin"], false);
        assert_eq!(rows[3], json!("not-an-object"));
        assert_eq!(rows[0]["accountStrategy"], "priority");
        assert_eq!(rows[1]["accountStrategy"], "round_robin");
        assert_eq!(rows[2]["accountStrategy"], "round_robin");
    }

    #[test]
    fn provider_listing_carries_risk_note_and_local_folder_metadata() {
        use crate::plugins::types::ProviderRiskManifest;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "plugin-a".to_string(),
                spec: "magpie-plugin-a".to_string(),
                enabled: true,
                providers: vec![
                    "risky".to_string(),
                    "quiet".to_string(),
                    "local-cli".to_string(),
                ],
                provider_risks: std::collections::BTreeMap::from([
                    (
                        "risky".to_string(),
                        ProviderRiskManifest {
                            note: Some("Account may be suspended".to_string()),
                        },
                    ),
                    (
                        "quiet".to_string(),
                        ProviderRiskManifest { note: None },
                    ),
                ]),
                local_folder_providers: vec!["local-cli".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let merged = attach_provider_settings(
            &db,
            json!([
                { "id": "risky", "spec": "magpie-plugin-a" },
                { "id": "quiet", "spec": "magpie-plugin-a" },
                { "id": "local-cli", "spec": "magpie-plugin-a" },
                { "id": "unknown", "spec": "other-plugin" },
                "not-an-object",
            ]),
        )
        .unwrap();
        let rows = merged.as_array().unwrap();
        assert_eq!(rows[0]["risk"], true);
        assert_eq!(rows[0]["riskNote"], "Account may be suspended");
        assert_eq!(rows[0]["localFolder"], false);
        assert_eq!(rows[1]["risk"], true);
        assert_eq!(rows[1]["riskNote"], Value::Null);
        assert_eq!(rows[2]["risk"], false);
        assert_eq!(rows[2]["riskNote"], Value::Null);
        assert_eq!(rows[2]["localFolder"], true);
        assert_eq!(rows[3]["risk"], false);
        assert_eq!(rows[3]["riskNote"], Value::Null);
        assert_eq!(rows[3]["localFolder"], false);
        assert_eq!(rows[4], json!("not-an-object"));
    }

    #[test]
    fn provider_listing_carries_channel_tags() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::set_provider_tags(&db, "demo", &[" vip ".to_string(), "fast".to_string()]).unwrap();

        let listing = json!([
            {"id": "demo", "name": "Demo"},
            {"id": "unknown", "name": "Unknown"},
            "not-an-object",
        ]);
        let merged = attach_provider_settings(&db, listing).unwrap();
        let rows = merged.as_array().unwrap();
        assert_eq!(rows[0]["tags"], json!(["vip", "fast"]));
        assert_eq!(rows[1]["tags"], json!([]));
        assert_eq!(rows[2], json!("not-an-object"));
    }

    #[test]
    fn provider_listing_carries_channel_rate_limits() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::set_provider_rate_limit(
            &db,
            "demo",
            Some(ChannelRateLimitConfig {
                rpm: Some(10),
                max_concurrent: Some(2),
                ..ChannelRateLimitConfig::default()
            }),
        )
        .unwrap();

        let listing = json!([
            {"id": "demo", "name": "Demo"},
            {"id": "unknown", "name": "Unknown"},
        ]);
        let merged = attach_provider_settings(&db, listing).unwrap();
        let rows = merged.as_array().unwrap();
        assert_eq!(rows[0]["rateLimit"]["rpm"], 10);
        assert_eq!(rows[0]["rateLimit"]["maxConcurrent"], 2);
        assert_eq!(rows[0]["rateLimit"]["scope"], "channel");
        assert_eq!(rows[1]["rateLimit"], Value::Null);
    }

    #[test]
    fn provider_listing_carries_channel_overrides_and_transform_options() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::set_provider_overrides(
            &db,
            "demo",
            vec![CustomHeaderOverride {
                op: "set".to_string(),
                name: "X-Test".to_string(),
                value: "1".to_string(),
                ..CustomHeaderOverride::default()
            }],
            vec![CustomBodyOverride {
                op: "set".to_string(),
                path: "temperature".to_string(),
                value: Some(json!(0.2)),
                ..CustomBodyOverride::default()
            }],
        )
        .unwrap();
        store::set_provider_transform_options(
            &db,
            "demo",
            CustomTransformOptions {
                force_array_inputs: true,
                ..CustomTransformOptions::default()
            },
        )
        .unwrap();

        let merged = attach_provider_settings(
            &db,
            json!([
                {"id": "demo", "name": "Demo"},
                {"id": "unknown", "name": "Unknown"},
            ]),
        )
        .unwrap();
        let rows = merged.as_array().unwrap();
        assert_eq!(rows[0]["headerOverrides"][0]["name"], "X-Test");
        assert_eq!(rows[0]["bodyOverrides"][0]["path"], "temperature");
        assert_eq!(rows[0]["transformOptions"]["forceArrayInputs"], true);
        assert_eq!(rows[1]["headerOverrides"], json!([]));
        assert_eq!(rows[1]["bodyOverrides"], json!([]));
        assert_eq!(
            rows[1]["transformOptions"],
            json!(CustomTransformOptions::default())
        );
    }

    #[test]
    fn provider_overlay_commands_persist_and_clear_the_provider_cache() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));
        let gateway = manager.gateway();
        let generation = gateway.provider_listing_generation();
        assert!(gateway.store_raw_provider_listing_if_current(
            json!([{"id": "demo", "name": "Demo"}]),
            generation,
        ));
        assert_eq!(gateway.cached_provider_rows().len(), 1);

        let saved = set_provider_overrides_for_manager(
            &manager,
            " demo ",
            vec![CustomHeaderOverride {
                op: "set".to_string(),
                name: " X-Test ".to_string(),
                value: " one ".to_string(),
                ..CustomHeaderOverride::default()
            }],
            vec![CustomBodyOverride {
                op: "set".to_string(),
                path: "temperature".to_string(),
                value: Some(json!(0.2)),
                ..CustomBodyOverride::default()
            }],
        )
        .unwrap();
        assert_eq!(saved.header_overrides[0].name, "X-Test");
        assert!(gateway.cached_provider_rows().is_empty());

        let generation = gateway.provider_listing_generation();
        assert!(gateway.store_raw_provider_listing_if_current(
            json!([{"id": "demo", "name": "Demo"}]),
            generation,
        ));
        assert_eq!(gateway.cached_provider_rows().len(), 1);
        let saved = set_provider_transform_options_for_manager(
            &manager,
            "demo",
            CustomTransformOptions {
                force_array_instructions: true,
                ..CustomTransformOptions::default()
            },
        )
        .unwrap();
        assert!(saved.force_array_instructions);
        assert!(gateway.cached_provider_rows().is_empty());

        let overlays = store::get_provider_request_overlays(&db, "demo").unwrap();
        assert_eq!(overlays.header_overrides[0].name, "X-Test");
        assert_eq!(overlays.body_overrides[0].path, "temperature");
        assert!(overlays.transform_options.force_array_instructions);

        // Invalid writes fail before touching the cache.
        let generation = gateway.provider_listing_generation();
        assert!(gateway.store_raw_provider_listing_if_current(
            json!([{"id": "demo", "name": "Demo"}]),
            generation,
        ));
        assert!(set_provider_overrides_for_manager(
            &manager,
            "demo",
            Vec::new(),
            vec![CustomBodyOverride {
                op: "bogus".to_string(),
                ..CustomBodyOverride::default()
            }],
        )
        .is_err());
        assert_eq!(gateway.cached_provider_rows().len(), 1);
    }

    #[test]
    fn rate_limit_subjects_never_expose_plaintext_credentials() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let input: crate::plugins::custom_channels::CustomChannelCreateInput =
            serde_json::from_value(json!({
                "name": "Custom",
                "protocol": "openai-chat",
                "baseUrl": "https://api.example.com",
                "apiKey": "sk-secret-1234567890, sk-second-9876543210",
            }))
            .unwrap();
        let view = crate::plugins::custom_channels::create_custom_channel(&db, input).unwrap();
        let record = crate::plugins::custom_channels::get_custom_channel_record(&db, &view.id)
            .unwrap()
            .unwrap();
        let subjects = custom_channel_rate_limit_subjects(&record);
        assert_eq!(subjects.len(), 2);
        for (subject_key, label) in &subjects {
            assert!(subject_key.starts_with("key:"));
            assert_eq!(subject_key.len(), 4 + 16);
            assert!(!subject_key.contains("sk-secret"));
            let label = label.as_deref().unwrap();
            assert!(!label.contains("1234567890"));
            assert!(!label.contains("9876543210"));
        }

        let account = PluginAccountSummary {
            account: "demo#2".to_string(),
            provider: "demo".to_string(),
            enabled: true,
            display_name: " Work ".to_string(),
            ..PluginAccountSummary::default()
        };
        let disabled = PluginAccountSummary {
            account: "demo#3".to_string(),
            provider: "demo".to_string(),
            enabled: false,
            ..PluginAccountSummary::default()
        };
        let subjects = plugin_provider_rate_limit_subjects_from_accounts(
            &[account, disabled],
            "demo",
        );
        assert_eq!(
            subjects,
            vec![("acct:demo#2".to_string(), Some("Work".to_string()))]
        );
    }

    #[test]
    fn bulk_manage_channel_tags_handles_custom_and_plugin_channels_together() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let custom_input: crate::plugins::custom_channels::CustomChannelCreateInput =
            serde_json::from_value(json!({
                "name": "Custom",
                "protocol": "openai-chat",
                "baseUrl": "https://api.example.com",
                "apiKey": "sk-test-1234567890",
            }))
            .unwrap();
        let custom =
            crate::plugins::custom_channels::create_custom_channel(&db, custom_input).unwrap();
        store::set_provider_tags(&db, "plugin-a", &[" cn ".to_string()]).unwrap();

        let result = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec![
                    custom.id.clone(),
                    " plugin-a ".to_string(),
                    "custom-missing".to_string(),
                    custom.id.clone(),
                    "   ".to_string(),
                ],
                add_tags: vec![" vip ".to_string(), "fast".to_string()],
                remove_tags: vec!["cn".to_string()],
            },
        )
        .unwrap();
        assert_eq!(result.updated_count, 2);
        assert_eq!(result.custom_channels.len(), 1);
        assert_eq!(result.custom_channels[0].id, custom.id);
        assert_eq!(result.custom_channels[0].tags, vec!["vip", "fast"]);
        assert_eq!(
            result.provider_tags.get("plugin-a"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );
        assert_eq!(result.provider_tags.len(), 1);
        assert_eq!(
            crate::plugins::custom_channels::get_custom_channel_record(&db, &custom.id)
                .unwrap()
                .unwrap()
                .tags,
            vec!["vip", "fast"]
        );
        assert_eq!(
            store::get_plugin_settings(&db)
                .unwrap()
                .provider_tags
                .get("plugin-a"),
            Some(&vec!["vip".to_string(), "fast".to_string()])
        );

        // Removing tags clears the provider entry in the map but still reports it.
        let result = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec!["plugin-a".to_string()],
                add_tags: Vec::new(),
                remove_tags: vec!["vip".to_string(), "fast".to_string()],
            },
        )
        .unwrap();
        assert_eq!(result.updated_count, 1);
        assert_eq!(result.provider_tags.get("plugin-a"), Some(&Vec::new()));
        assert!(!store::get_plugin_settings(&db)
            .unwrap()
            .provider_tags
            .contains_key("plugin-a"));

        // Empty channel ids or no tag changes short-circuit to an empty result.
        let empty = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec!["  ".to_string()],
                add_tags: vec!["vip".to_string()],
                remove_tags: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(empty, BulkManageChannelTagsResult::default());
        let no_tags = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec![custom.id.clone()],
                add_tags: Vec::new(),
                remove_tags: vec!["   ".to_string()],
            },
        )
        .unwrap();
        assert_eq!(no_tags, BulkManageChannelTagsResult::default());

        // Invalid tags are rejected before touching either store.
        let error = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec![custom.id.clone(), "plugin-a".to_string()],
                add_tags: vec!["x".repeat(41)],
                remove_tags: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(error.contains("maximum"), "{error}");
        assert_eq!(
            crate::plugins::custom_channels::get_custom_channel_record(&db, &custom.id)
                .unwrap()
                .unwrap()
                .tags,
            vec!["vip", "fast"]
        );
    }

    #[test]
    fn bulk_manage_channel_tags_is_atomic_across_custom_and_plugin_stores() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let custom_input: crate::plugins::custom_channels::CustomChannelCreateInput =
            serde_json::from_value(json!({
                "name": "Custom",
                "protocol": "openai-chat",
                "baseUrl": "https://api.example.com",
                "apiKey": "sk-test-1234567890",
                "tags": ["original"],
            }))
            .unwrap();
        let custom =
            crate::plugins::custom_channels::create_custom_channel(&db, custom_input).unwrap();
        let full: Vec<String> = (0..crate::plugins::types::MAX_CHANNEL_TAGS)
            .map(|index| format!("full-{index}"))
            .collect();
        store::set_provider_tags(&db, "plugin-full", &full).unwrap();

        // The provider rejects the merged tag list; the custom channel write
        // made earlier in the call must be rolled back as well.
        let error = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec![custom.id.clone(), "plugin-full".to_string()],
                add_tags: vec!["one-too-many".to_string()],
                remove_tags: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(error.contains("Too many"), "{error}");
        assert_eq!(
            crate::plugins::custom_channels::get_custom_channel_record(&db, &custom.id)
                .unwrap()
                .unwrap()
                .tags,
            vec!["original"]
        );
        assert_eq!(
            store::get_plugin_settings(&db)
                .unwrap()
                .provider_tags
                .get("plugin-full"),
            Some(&full)
        );

        // Reverse direction: the custom channel rejects the merged tag list
        // and the plugin provider must stay untouched.
        let custom_full_input: crate::plugins::custom_channels::CustomChannelCreateInput =
            serde_json::from_value(json!({
                "name": "Custom Full",
                "protocol": "openai-chat",
                "baseUrl": "https://api.full.example.com",
                "apiKey": "sk-test-0987654321",
                "tags": full.clone(),
            }))
            .unwrap();
        let custom_full =
            crate::plugins::custom_channels::create_custom_channel(&db, custom_full_input).unwrap();
        store::set_provider_tags(&db, "plugin-a", &["cn".to_string()]).unwrap();

        let error = bulk_manage_channel_tags_for_db(
            &db,
            BulkManageChannelTagsInput {
                channel_ids: vec!["plugin-a".to_string(), custom_full.id.clone()],
                add_tags: vec!["overflow".to_string()],
                remove_tags: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(error.contains("Too many"), "{error}");
        assert_eq!(
            crate::plugins::custom_channels::get_custom_channel_record(&db, &custom_full.id)
                .unwrap()
                .unwrap()
                .tags,
            full
        );
        assert_eq!(
            store::get_plugin_settings(&db)
                .unwrap()
                .provider_tags
                .get("plugin-a"),
            Some(&vec!["cn".to_string()])
        );
    }

    fn provider_order_test_manager() -> (tempfile::TempDir, crate::plugins::PluginManagerState) {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, root.path().to_path_buf());
        manager.paths().ensure_dirs().unwrap();
        std::fs::write(
            manager.paths().auth_path(),
            json!({
                "demo": { "type": "oauth", "access": "one" },
                "demo#2": { "type": "oauth", "access": "two" },
                "demo#3": { "type": "oauth", "access": "three" },
                "other": { "type": "api", "key": "four" },
            })
            .to_string(),
        )
        .unwrap();
        (root, manager)
    }

    #[test]
    fn reorder_accounts_persists_sort_indices_in_list_accounts_order() {
        let (_root, manager) = provider_order_test_manager();
        let accounts = reorder_plugin_accounts(
            &manager,
            "demo",
            "demo-plugin",
            &["demo#3".to_string(), "demo".to_string()],
        )
        .expect("reorder accounts");

        let demo_order = accounts
            .iter()
            .filter(|account| account.provider == "demo")
            .map(|account| account.account.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            demo_order,
            vec!["demo#3", "demo", "demo#2"],
            "listed accounts come first; unlisted ones keep their trailing order"
        );
        assert_eq!(
            accounts
                .iter()
                .filter(|account| account.provider == "demo")
                .map(|account| account.sort_index)
                .collect::<Vec<_>>(),
            vec![0, 1, 2]
        );

        // The freshly created metadata is enabled and scoped to the provider.
        let metas = store::list_account_metas(manager.db()).unwrap();
        let demo3 = metas
            .iter()
            .find(|meta| meta.id == "demo#3")
            .expect("metadata created for the reordered account");
        assert!(demo3.enabled);
        assert_eq!(demo3.plugin_id, "demo-plugin");
        assert_eq!(demo3.provider_id, "demo");
        assert_eq!(
            gateway_bridge::enabled_accounts(&manager, "demo").unwrap(),
            vec![
                "demo#3".to_string(),
                "demo".to_string(),
                "demo#2".to_string()
            ]
        );

        // A second reorder with an empty list keeps the current order stable.
        let again = reorder_plugin_accounts(&manager, "demo", "demo-plugin", &[]).unwrap();
        assert_eq!(
            again
                .iter()
                .filter(|account| account.provider == "demo")
                .map(|account| account.account.as_str())
                .collect::<Vec<_>>(),
            vec!["demo#3", "demo", "demo#2"]
        );
    }

    #[test]
    fn legacy_account_auto_checkin_reaches_the_provider_listing() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "demo#2".to_string(),
                plugin_id: "demo-plugin".to_string(),
                auto_checkin: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        let merged = attach_provider_settings(&db, json!([{"id": "demo"}])).unwrap();
        assert_eq!(merged[0]["autoCheckin"], true);
    }

    #[test]
    fn usage_snapshot_persists_without_disabling_account_or_overwriting_with_errors() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        record_usage_snapshot(
            &db,
            "qoder",
            Some("qoder#1"),
            &json!({ "plan": "Pro", "windows": [{ "name": "Daily", "used": 25 }] }),
        )
        .unwrap();

        let metas = store::list_account_metas(&db).unwrap();
        assert_eq!(metas.len(), 1);
        assert!(metas[0].enabled);
        assert_eq!(metas[0].provider_id, "qoder");
        assert_eq!(metas[0].quota["plan"], "Pro");
        assert!(metas[0].quota_updated_at.is_some());

        // Error payloads must not clobber the last valid cached quota snapshot.
        record_usage_snapshot(
            &db,
            "qoder",
            Some("qoder#1"),
            &json!({ "error": "upstream timeout" }),
        )
        .unwrap();
        let metas = store::list_account_metas(&db).unwrap();
        assert_eq!(metas[0].quota["plan"], "Pro");
    }

    #[test]
    fn registered_actions_and_panels_skip_disabled_plugins_and_fill_titles() {
        use crate::plugins::types::{
            PluginActionManifest, PluginPageManifest, PluginPanelManifest,
        };

        let record = InstalledPluginRecord {
            id: "demo".to_string(),
            spec: "demo".to_string(),
            package_name: "demo".to_string(),
            display_name: "Demo".to_string(),
            enabled: true,
            pages: vec![PluginPageManifest {
                id: "default".to_string(),
                title: "Daily".to_string(),
                ..PluginPageManifest::default()
            }],
            actions: vec![
                PluginActionManifest {
                    id: "refresh".to_string(),
                    menu: "provider".to_string(),
                    title: String::new(),
                    ..PluginActionManifest::default()
                },
                PluginActionManifest {
                    id: "ping".to_string(),
                    menu: "agent".to_string(),
                    title: "Ping".to_string(),
                    ..PluginActionManifest::default()
                },
            ],
            panels: vec![PluginPanelManifest {
                id: "settings-1".to_string(),
                slot: "settings".to_string(),
                title: String::new(),
                entry_file: "panel/index.html".to_string(),
                ..PluginPanelManifest::default()
            }],
            permissions: vec!["usage:summary".to_string()],
            ..InstalledPluginRecord::default()
        };

        let actions = registered_actions(std::slice::from_ref(&record));
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].page_id, "default");
        // An action without its own title takes the page's.
        assert_eq!(actions[0].title, "Daily");
        assert_eq!(actions[1].title, "Ping");

        let panels = registered_panels(std::slice::from_ref(&record));
        assert_eq!(panels.len(), 1);
        assert_eq!(panels[0].panel_id, "settings-1");
        assert_eq!(panels[0].title, "Demo");
        assert_eq!(panels[0].permissions, vec!["usage:summary"]);

        let disabled = InstalledPluginRecord {
            enabled: false,
            ..record
        };
        assert!(registered_actions(std::slice::from_ref(&disabled)).is_empty());
        assert!(registered_panels(std::slice::from_ref(&disabled)).is_empty());
    }

    #[test]
    fn gateway_hook_states_map_specs_to_installed_records() {
        use crate::plugins::types::PluginContributions;

        let hooks = InstalledPluginRecord {
            id: "hooks-1".to_string(),
            spec: "hooks-pkg".to_string(),
            package_name: "hooks-pkg".to_string(),
            display_name: "Hooks".to_string(),
            enabled: true,
            contributions: PluginContributions {
                has_hooks: true,
                ..PluginContributions::default()
            },
            ..InstalledPluginRecord::default()
        };
        let provider = InstalledPluginRecord {
            id: "provider-1".to_string(),
            spec: "provider-pkg".to_string(),
            package_name: "provider-pkg".to_string(),
            enabled: true,
            ..InstalledPluginRecord::default()
        };
        let states = json!({
            "hooks-pkg": {
                "calls": 4,
                "failures": 1,
                "avgMillis": 2.5,
                "lastOutcome": "ready",
                "lastBytes": 128
            },
            "provider-pkg": { "calls": 9 }
        });

        let mapped = gateway_hook_states(&states, &[hooks, provider]);
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0].plugin_id, "hooks-1");
        assert_eq!(mapped[0].plugin_name, "Hooks");
        assert_eq!(mapped[0].calls, 4);
        assert_eq!(mapped[0].failures, 1);
        assert_eq!(mapped[0].avg_millis, 2.5);
        assert_eq!(mapped[0].last_outcome, "ready");
        assert_eq!(mapped[0].last_bytes, 128);
        assert_eq!(mapped[0].last_error, None);
        let serialized = serde_json::to_value(&mapped[0]).unwrap();
        assert!(serialized.get("lastError").is_none());

        assert!(gateway_hook_states(&json!({}), &[]).is_empty());
        assert!(gateway_hook_states(&Value::Null, &[]).is_empty());
    }

    #[test]
    fn gateway_hook_states_expose_load_errors_from_the_host() {
        use crate::plugins::types::PluginContributions;

        let hooks = InstalledPluginRecord {
            id: "hooks-load-error".to_string(),
            spec: "@magpie-community/middleware-company-guard".to_string(),
            package_name: "@magpie-community/middleware-company-guard".to_string(),
            display_name: "Company Guard".to_string(),
            enabled: true,
            contributions: PluginContributions {
                has_hooks: true,
                ..PluginContributions::default()
            },
            ..InstalledPluginRecord::default()
        };
        let states = json!({
            "@magpie-community/middleware-company-guard": {
                "calls": 0,
                "failures": 0,
                "avgMillis": 0,
                "totalMillis": 0,
                "lastOutcome": "load_error",
                "lastBytes": 0,
                "lastError": "ReferenceError: process.getuid is not a function"
            }
        });

        let mapped = gateway_hook_states(&states, std::slice::from_ref(&hooks));
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0].plugin_id, "hooks-load-error");
        assert_eq!(mapped[0].plugin_spec, hooks.spec);
        assert_eq!(mapped[0].calls, 0);
        assert_eq!(mapped[0].failures, 0);
        assert_eq!(mapped[0].avg_millis, 0.0);
        assert_eq!(mapped[0].last_outcome, "load_error");
        assert_eq!(mapped[0].last_bytes, 0);
        assert_eq!(
            mapped[0].last_error.as_deref(),
            Some("ReferenceError: process.getuid is not a function")
        );
        let serialized = serde_json::to_value(&mapped[0]).unwrap();
        assert_eq!(serialized["lastOutcome"], "load_error");
        assert_eq!(
            serialized["lastError"],
            "ReferenceError: process.getuid is not a function"
        );
    }

    async fn http_status(url: &str) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let rest = url.strip_prefix("http://").expect("http url");
        let (authority, path) = rest.split_once('/').expect("path");
        let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
        let request =
            format!("GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        String::from_utf8_lossy(&bytes)
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn panel_sessions_issue_tokens_and_close_revokes_them() {
        use crate::plugins::types::PluginPanelManifest;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));
        let plugin_dir = root.path().join("panel-plugin");
        std::fs::create_dir_all(plugin_dir.join("panel")).unwrap();
        std::fs::write(
            plugin_dir.join("panel/index.html"),
            "<html><body>panel</body></html>",
        )
        .unwrap();

        store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "panel-plugin".to_string(),
                spec: "panel-plugin".to_string(),
                package_name: "panel-plugin".to_string(),
                display_name: "Panel Plugin".to_string(),
                enabled: true,
                source_type: "local".to_string(),
                local_path: plugin_dir.to_string_lossy().to_string(),
                panels: vec![PluginPanelManifest {
                    id: "settings-1".to_string(),
                    slot: "settings".to_string(),
                    title: "Settings".to_string(),
                    entry_file: "panel/index.html".to_string(),
                    ..PluginPanelManifest::default()
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();

        let session = open_panel_session(&manager, "panel-plugin", "settings-1")
            .await
            .unwrap();
        assert_eq!(session.plugin_id, "panel-plugin");
        assert_eq!(session.page_id, "settings-1");
        // Panels never receive a local service.
        assert!(session.service_url.is_none());
        assert!(session.url.contains("/_plugin/"));
        #[cfg(feature = "desktop")]
        {
            assert_eq!(http_status(&session.url).await, 200);

            close_panel(&manager, "panel-plugin", "settings-1");
            assert_eq!(http_status(&session.url).await, 404);
        }
        #[cfg(not(feature = "desktop"))]
        {
            assert!(session.url.starts_with("/_plugin/"));
            assert_eq!(
                manager
                    .page_server()
                    .handle_http_request("GET", &session.url, None)
                    .await
                    .status,
                200
            );
            close_panel(&manager, "panel-plugin", "settings-1");
            assert_eq!(
                manager
                    .page_server()
                    .handle_http_request("GET", &session.url, None)
                    .await
                    .status,
                404
            );
        }

        // A disabled plugin has no panel to open.
        store::set_plugin_enabled(&db, "panel-plugin", false).unwrap();
        assert!(open_panel_session(&manager, "panel-plugin", "settings-1")
            .await
            .is_err());
    }

    #[test]
    fn an_all_empty_normalized_usage_snapshot_keeps_the_previous_quota() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        record_usage_snapshot(
            &db,
            "qoder",
            Some("qoder#1"),
            &json!({ "plan": "Pro", "windows": [{ "name": "Daily", "used": 25 }] }),
        )
        .unwrap();
        let before = store::list_account_metas(&db).unwrap();
        let previous_updated_at = before[0].quota_updated_at.clone();
        assert!(previous_updated_at.is_some());

        // The Bun host normalizes a missing usage reply into this fixed object.
        record_usage_snapshot(
            &db,
            "qoder",
            Some("qoder#1"),
            &json!({
                "plan": "",
                "until": "",
                "renew": "",
                "balance": "",
                "error": "",
                "user": "",
                "signIn": "",
                "resets": null,
                "windows": []
            }),
        )
        .unwrap();

        let after = store::list_account_metas(&db).unwrap();
        assert_eq!(after[0].quota["plan"], "Pro");
        assert_eq!(after[0].quota_updated_at, previous_updated_at);
    }

    #[test]
    fn plugin_tools_server_prefers_the_configured_tools_over_detection() {
        assert_eq!(
            plugin_tools_server_enabled_tools_for(
                &["claude".to_string()],
                &["codex".to_string(), "opencode".to_string()],
            ),
            vec!["claude".to_string()]
        );
        assert_eq!(
            plugin_tools_server_enabled_tools_for(
                &[],
                &["codex".to_string(), "opencode".to_string()],
            ),
            vec!["codex".to_string(), "opencode".to_string()]
        );
        assert!(plugin_tools_server_enabled_tools_for(&[], &[]).is_empty());
    }

    #[tokio::test]
    async fn plugin_tools_server_gets_enabled_tools_when_created_or_repaired() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut preferences = crate::coding::mcp::types::McpPreferences::default();
        preferences.preferred_tools = vec!["claude".to_string()];
        crate::coding::mcp::mcp_store::save_mcp_preferences(&db, &preferences)
            .await
            .unwrap();

        let endpoint = "http://127.0.0.1:37123/mcp/plugins".to_string();
        let (server_id, enabled_tools) = upsert_plugin_tools_mcp_server(&db, endpoint.clone())
            .await
            .expect("create server");
        assert_eq!(enabled_tools, vec!["claude".to_string()]);
        let created = find_plugin_tools_mcp_server(&db)
            .await
            .expect("server exists");
        assert_eq!(created.id, server_id);
        assert_eq!(created.enabled_tools, vec!["claude".to_string()]);
        assert_eq!(created.server_config["url"], endpoint);

        // Re-running preserves a selection the user already made, even when
        // the preferred list changed afterwards.
        preferences.preferred_tools = vec!["codex".to_string()];
        crate::coding::mcp::mcp_store::save_mcp_preferences(&db, &preferences)
            .await
            .unwrap();
        let (same_id, kept_tools) =
            upsert_plugin_tools_mcp_server(&db, "http://127.0.0.1:38000/mcp/plugins".to_string())
                .await
                .expect("update server");
        assert_eq!(same_id, server_id);
        assert_eq!(kept_tools, vec!["claude".to_string()]);
        let updated = find_plugin_tools_mcp_server(&db)
            .await
            .expect("server exists");
        assert_eq!(
            updated.server_config["url"],
            "http://127.0.0.1:38000/mcp/plugins"
        );

        // A stale record with no tools at all is repaired instead of staying
        // unused.
        let empty_db = SqliteDbState::in_memory_for_test().unwrap();
        crate::coding::mcp::mcp_store::save_mcp_preferences(&empty_db, &preferences)
            .await
            .unwrap();
        let legacy_id = crate::coding::mcp::mcp_store::upsert_mcp_server(
            &empty_db,
            &crate::coding::mcp::types::McpServer {
                id: String::new(),
                name: PLUGIN_TOOLS_MCP_SERVER_NAME.to_string(),
                server_type: "http".to_string(),
                server_config: json!({ "url": endpoint }),
                enabled_tools: Vec::new(),
                sync_details: None,
                description: None,
                user_group: None,
                user_note: None,
                tags: Vec::new(),
                timeout: None,
                sort_index: 0,
                management_enabled: true,
                disabled_previous_tools: Vec::new(),
                created_at: 0,
                updated_at: 0,
            },
        )
        .await
        .unwrap();
        let (repaired_id, repaired_tools) = upsert_plugin_tools_mcp_server(&empty_db, endpoint)
            .await
            .expect("repair server");
        assert_eq!(repaired_id, legacy_id);
        assert_eq!(repaired_tools, vec!["codex".to_string()]);
    }

    // ---- reader probe validation -------------------------------------------

    fn install_reader_plugin(
        db: &SqliteDbState,
        supports: Vec<crate::plugins::types::PluginReaderSupport>,
    ) -> InstalledPluginRecord {
        let record = InstalledPluginRecord {
            id: "reader-plugin".to_string(),
            spec: "reader-plugin".to_string(),
            package_name: "reader-plugin".to_string(),
            display_name: "Reader Plugin".to_string(),
            version: "1.2.3".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            readers: vec![crate::plugins::types::PluginReaderManifest {
                id: "transcript".to_string(),
                protocol_version: 1,
                runtime: "node".to_string(),
                entry: "worker.js".to_string(),
                capabilities: vec!["discover".to_string()],
                supports,
            }],
            ..InstalledPluginRecord::default()
        };
        store::upsert_installed_plugin(db, &record).unwrap();
        record
    }

    fn reader_probe_input(tool_key: &str, source_kind: &str) -> ReaderProbeInput {
        ReaderProbeInput {
            plugin_id: "reader-plugin".to_string(),
            reader_id: "transcript".to_string(),
            tool_key: Some(tool_key.to_string()),
            source_kind: Some(source_kind.to_string()),
            limit: None,
        }
    }

    /// Minimal plugin manager over a test database. The temp dir must stay
    /// alive for the whole test because the manager points its paths at it.
    fn test_plugin_manager(db: &SqliteDbState) -> (tempfile::TempDir, PluginManagerState) {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("appdata"));
        (dir, manager)
    }

    #[test]
    fn probe_validation_enforces_the_host_target_matrix() {
        use crate::plugins::types::PluginReaderSupport;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_dir, manager) = test_plugin_manager(&db);
        install_reader_plugin(
            &db,
            vec![
                PluginReaderSupport {
                    source_kind: "transcript".to_string(),
                    tools: vec!["qodercli".to_string(), "qodercli_cn".to_string()],
                },
                PluginReaderSupport {
                    source_kind: "dynamic_model_labels".to_string(),
                    tools: vec!["qodercli".to_string(), "qodercli_cn".to_string()],
                },
            ],
        );

        // Selectors are normalized before the host matrix is consulted.
        assert!(validate_probe_reader_target(
            &manager,
            &reader_probe_input(" QoderCLI ", "Transcript"),
        )
        .is_ok());

        for (tool_key, source_kind) in [
            ("codex", "transcript"),
            ("qwencode", "transcript"),
            ("gemini", "dynamic_model_labels"),
            ("qodercli", "unknown_source"),
            ("not_a_tool", "transcript"),
        ] {
            let error =
                validate_probe_reader_target(&manager, &reader_probe_input(tool_key, source_kind))
                    .unwrap_err();
            assert!(
                error.contains("Unsupported"),
                "{tool_key}/{source_kind}: {error}"
            );
        }

        assert!(validate_probe_reader_target(
            &manager,
            &reader_probe_input("qodercli", "dynamic_model_labels"),
        )
        .is_ok());
        assert!(validate_probe_reader_target(
            &manager,
            &reader_probe_input("qodercli_cn", "dynamic_model_labels"),
        )
        .is_ok());
    }

    #[test]
    fn probe_validation_requires_an_exact_declared_target() {
        use crate::plugins::types::PluginReaderSupport;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let (_dir, manager) = test_plugin_manager(&db);
        install_reader_plugin(
            &db,
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec!["gemini".to_string()],
            }],
        );

        let error =
            validate_probe_reader_target(&manager, &reader_probe_input("qodercli", "transcript"))
                .unwrap_err();
        assert!(
            error.contains("exact target"),
            "an undeclared tool must be rejected: {error}"
        );
        assert!(validate_probe_reader_target(
            &manager,
            &reader_probe_input("gemini", "transcript"),
        )
        .is_ok());

        // An empty `tools` list is generic, not an exact declaration.
        install_reader_plugin(
            &db,
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: Vec::new(),
            }],
        );
        let error =
            validate_probe_reader_target(&manager, &reader_probe_input("claude", "transcript"))
                .unwrap_err();
        assert!(error.contains("exact target"), "{error}");

        // A wildcard tools list never auto-routes and cannot be probed as one.
        install_reader_plugin(
            &db,
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec!["*".to_string()],
            }],
        );
        let error =
            validate_probe_reader_target(&manager, &reader_probe_input("claude", "transcript"))
                .unwrap_err();
        assert!(error.contains("exact target"), "{error}");

        // A disabled plugin and a missing reader stay diagnosable errors.
        store::set_plugin_enabled(&db, "reader-plugin", false).unwrap();
        let error =
            validate_probe_reader_target(&manager, &reader_probe_input("claude", "transcript"))
                .unwrap_err();
        assert!(error.contains("is disabled"), "{error}");
    }

    // ---- dynamic agent reader targets --------------------------------------

    /// Install one local plugin package whose `agent.js` declares session
    /// roots. Discovery runs against the real home; the declared roots are
    /// only validated, never created or read by these tests.
    fn install_agent_plugin(
        db: &SqliteDbState,
        root: &std::path::Path,
        plugin_id: &str,
        agent_id: &str,
        roots: Value,
    ) {
        let package = root.join(plugin_id);
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("package.json"),
            json!({
                "name": plugin_id,
                "version": "1.0.0",
                "magpie": { "agent": "./agent.js" },
            })
            .to_string(),
        )
        .unwrap();
        let definition = json!({
            "id": agent_id,
            "name": "Test Agent",
            "config": format!("~/.{agent_id}/config.json"),
            "sessions": { "readOnly": true, "roots": roots },
        });
        std::fs::write(
            package.join("agent.js"),
            format!(
                "export const agent = {};",
                serde_json::to_string(&definition).unwrap()
            ),
        )
        .unwrap();
        store::upsert_installed_plugin(
            db,
            &InstalledPluginRecord {
                id: plugin_id.to_string(),
                spec: plugin_id.to_string(),
                package_name: plugin_id.to_string(),
                display_name: "Agent Plugin".to_string(),
                version: "1.0.0".to_string(),
                kind: PluginKind::Agent,
                enabled: true,
                source_type: "local".to_string(),
                local_path: package.to_string_lossy().to_string(),
                contributions: crate::plugins::types::PluginContributions {
                    has_agent: true,
                    ..Default::default()
                },
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn probe_validation_accepts_active_agents_with_directory_roots() {
        use crate::plugins::types::PluginReaderSupport;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("appdata"));
        install_agent_plugin(
            &db,
            dir.path(),
            "agent-plugin",
            "demo_agent",
            json!([{
                "id": "logs",
                "kind": "dir",
                "path": "~/.demo-agent/logs",
                "extensions": ["jsonl"],
            }]),
        );
        install_reader_plugin(
            &db,
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec!["agent:demo_agent".to_string()],
            }],
        );

        // Selectors normalize to lower case before the agent is resolved.
        assert!(validate_probe_reader_target(
            &manager,
            &reader_probe_input("Agent:Demo_Agent", "transcript"),
        )
        .is_ok());

        // Plugin agents only expose transcripts.
        let error = validate_probe_reader_target(
            &manager,
            &reader_probe_input("agent:demo_agent", "dynamic_model_labels"),
        )
        .unwrap_err();
        assert!(error.contains("Unsupported"), "{error}");

        // Unknown agents and undeclared exact targets are rejected.
        let error = validate_probe_reader_target(
            &manager,
            &reader_probe_input("agent:missing", "transcript"),
        )
        .unwrap_err();
        assert!(error.contains("not installed or not enabled"), "{error}");
    }

    #[test]
    fn probe_validation_rejects_agents_without_directory_roots_and_wildcards() {
        use crate::plugins::types::PluginReaderSupport;

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), dir.path().join("appdata"));
        install_agent_plugin(
            &db,
            dir.path(),
            "sqlite-agent-plugin",
            "sqlite_agent",
            json!([{
                "id": "db",
                "kind": "sqlite",
                "path": "~/.sqlite-agent/sessions.db",
            }]),
        );
        install_reader_plugin(
            &db,
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec!["agent:sqlite_agent".to_string()],
            }],
        );

        let error = validate_probe_reader_target(
            &manager,
            &reader_probe_input("agent:sqlite_agent", "transcript"),
        )
        .unwrap_err();
        assert!(
            error.contains("no directory session roots"),
            "SQLite-only agents cannot serve a reader: {error}"
        );

        // A reader declaring another tool cannot serve this agent target.
        let dir_agent_plugin = tempfile::tempdir().unwrap();
        install_agent_plugin(
            &db,
            dir_agent_plugin.path(),
            "dir-agent-plugin",
            "dir_agent",
            json!([{
                "id": "logs",
                "kind": "dir",
                "path": "~/.dir-agent/logs",
            }]),
        );
        install_reader_plugin(
            &db,
            vec![PluginReaderSupport {
                source_kind: "transcript".to_string(),
                tools: vec!["gemini".to_string()],
            }],
        );
        let error = validate_probe_reader_target(
            &manager,
            &reader_probe_input("agent:dir_agent", "transcript"),
        )
        .unwrap_err();
        assert!(error.contains("exact target"), "{error}");

        // `agent:*` and `*` are not exact declarations any more: a generic
        // reader must never auto-hijack every plugin agent.
        for wildcard in ["agent:*", "*"] {
            install_reader_plugin(
                &db,
                vec![PluginReaderSupport {
                    source_kind: "transcript".to_string(),
                    tools: vec![wildcard.to_string()],
                }],
            );
            let error = validate_probe_reader_target(
                &manager,
                &reader_probe_input("agent:dir_agent", "transcript"),
            )
            .unwrap_err();
            assert!(error.contains("exact target"), "{wildcard}: {error}");
        }
    }

    #[test]
    fn tool_key_selector_accepts_agent_ids_but_not_malformed_ones() {
        assert_eq!(
            normalize_reader_tool_key(" Agent:Demo_1 ", "toolKey").unwrap(),
            "agent:demo_1"
        );
        assert_eq!(
            normalize_reader_tool_key("QoderCLI", "toolKey").unwrap(),
            "qodercli"
        );
        for bad in ["agent:", "agent:Bad ID", "agent:-x", "Bad Key"] {
            assert!(normalize_reader_tool_key(bad, "toolKey").is_err(), "{bad}");
        }
        // A bare `agent` is still a syntactically valid built-in selector; the
        // host-target gate rejects it as an unknown tool.
        assert_eq!(
            normalize_reader_tool_key("agent", "toolKey").unwrap(),
            "agent"
        );
    }

    #[test]
    fn collect_uninstalling_provider_ids_for_a_static_plugin_skips_shared_providers() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let record = InstalledPluginRecord {
            id: "static-plugin".to_string(),
            spec: "static-plugin".to_string(),
            package_name: "static-plugin".to_string(),
            enabled: true,
            source_type: "npm".to_string(),
            has_provider_entry: true,
            providers: vec!["alpha".to_string(), "shared".to_string()],
            ..InstalledPluginRecord::default()
        };
        let remaining = vec![InstalledPluginRecord {
            id: "other-plugin".to_string(),
            spec: "other-plugin".to_string(),
            package_name: "other-plugin".to_string(),
            enabled: true,
            source_type: "npm".to_string(),
            has_provider_entry: true,
            providers: vec!["shared".to_string(), "beta".to_string()],
            ..InstalledPluginRecord::default()
        }];
        let cached_rows = vec![
            PluginProviderRow {
                id: "row-extra".to_string(),
                spec: "static-plugin".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "shared".to_string(),
                spec: "static-plugin".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "beta-row".to_string(),
                spec: "other-plugin".to_string(),
                ..PluginProviderRow::default()
            },
        ];
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "gamma#1".to_string(),
                plugin_id: "static-plugin".to_string(),
                provider_id: "gamma".to_string(),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "delta#1".to_string(),
                plugin_id: "other-plugin".to_string(),
                provider_id: "delta".to_string(),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        // Older meta rows may only carry the account key prefix.
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "legacy-provider#1".to_string(),
                plugin_id: "static-plugin".to_string(),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();

        let ids = collect_uninstalling_provider_ids(&db, &record, &cached_rows, &remaining);
        let expected: HashSet<String> = ["alpha", "row-extra", "gamma", "legacy-provider"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn collect_uninstalling_provider_ids_for_a_dynamic_plugin_covers_rows_metas_and_plans() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let record = InstalledPluginRecord {
            id: "opencode-anyrouter-auth".to_string(),
            spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
            package_name: "opencode-anyrouter-auth".to_string(),
            enabled: true,
            source_type: "github".to_string(),
            has_provider_entry: true,
            providers: Vec::new(),
            ..InstalledPluginRecord::default()
        };
        let remaining = vec![InstalledPluginRecord {
            id: "qoder-plugin".to_string(),
            spec: "qoder-plugin".to_string(),
            package_name: "qoder-plugin".to_string(),
            enabled: true,
            source_type: "npm".to_string(),
            has_provider_entry: true,
            providers: vec!["qoder".to_string()],
            ..InstalledPluginRecord::default()
        }];
        let cached_rows = vec![
            PluginProviderRow {
                id: "anyrouter".to_string(),
                spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "stray".to_string(),
                spec: "opencode-anyrouter-auth".to_string(),
                ..PluginProviderRow::default()
            },
            PluginProviderRow {
                id: "qoder".to_string(),
                spec: "qoder-plugin".to_string(),
                ..PluginProviderRow::default()
            },
        ];
        store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "meta-provider#1".to_string(),
                plugin_id: "opencode-anyrouter-auth".to_string(),
                provider_id: "meta-provider".to_string(),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        crate::plugins::checkin::store::upsert_plan(
            &db,
            crate::plugins::checkin::types::CheckinPlanInput {
                id: Some("dynamic".to_string()),
                name: "Dynamic".to_string(),
                enabled: Some(true),
                start_time: "07:00".to_string(),
                end_time: "07:30".to_string(),
                providers: vec![
                    crate::plugins::checkin::types::CheckinPlanProvider {
                        provider_id: "plan-only".to_string(),
                        custom_start_time: None,
                        ..Default::default()
                    },
                    crate::plugins::checkin::types::CheckinPlanProvider {
                        provider_id: "qoder".to_string(),
                        custom_start_time: None,
                        ..Default::default()
                    },
                ],
            },
        )
        .unwrap();

        let ids = collect_uninstalling_provider_ids(&db, &record, &cached_rows, &remaining);
        let expected: HashSet<String> = ["anyrouter", "stray", "meta-provider", "plan-only"]
            .into_iter()
            .map(str::to_string)
            .collect();

        assert_eq!(ids, expected);
    }

    #[test]
    fn market_refresh_outcome_keeps_previous_sync_time_when_the_fetch_fails() {
        let mut source = MarketSourceRecord {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            url: "https://example.com/registry.json".to_string(),
            enabled: true,
            plugin_count: 3,
            last_synced_at: Some("2026-12-01T00:00:00Z".to_string()),
            last_error: None,
            ..MarketSourceRecord::default()
        };
        let failure = market::MarketFetchOutcome {
            listings: vec![market::MarketListing {
                package: "cached".to_string(),
                name: "Cached".to_string(),
                ..Default::default()
            }],
            last_error: Some("network down".to_string()),
            from_fallback: false,
        };
        apply_market_refresh_outcome(
            &mut source,
            &failure,
            "2026-12-24T12:00:00Z".to_string(),
        );
        assert_eq!(
            source.last_synced_at.as_deref(),
            Some("2026-12-01T00:00:00Z")
        );
        assert_eq!(source.last_error.as_deref(), Some("network down"));
        assert_eq!(source.plugin_count, 1);

        let success = market::MarketFetchOutcome {
            listings: vec![
                market::MarketListing {
                    package: "a".to_string(),
                    name: "A".to_string(),
                    ..Default::default()
                },
                market::MarketListing {
                    package: "b".to_string(),
                    name: "B".to_string(),
                    ..Default::default()
                },
            ],
            last_error: None,
            from_fallback: false,
        };
        apply_market_refresh_outcome(
            &mut source,
            &success,
            "2026-12-24T12:30:00Z".to_string(),
        );
        assert_eq!(
            source.last_synced_at.as_deref(),
            Some("2026-12-24T12:30:00Z")
        );
        assert_eq!(source.last_error, None);
        assert_eq!(source.plugin_count, 2);

        // A source that was never synced stays unsynced after a failure.
        let mut never_synced = MarketSourceRecord {
            id: "never".to_string(),
            name: "Never".to_string(),
            url: "https://example.com/registry.json".to_string(),
            enabled: true,
            ..MarketSourceRecord::default()
        };
        apply_market_refresh_outcome(
            &mut never_synced,
            &failure,
            "2026-12-24T12:00:00Z".to_string(),
        );
        assert_eq!(never_synced.last_synced_at, None);
    }

    fn channel_config(configure: impl FnOnce(&mut ChannelRateLimitConfig)) -> ChannelRateLimitConfig {
        let mut config = ChannelRateLimitConfig {
            scope: crate::plugins::channel_rate_limit::RateLimitScope::Channel,
            ..Default::default()
        };
        configure(&mut config);
        config
    }

    #[test]
    fn clearing_saved_rate_limit_resets_counters_and_restarts_fresh() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db, root.path().join("app-data"));
        let channel_id = "channel-clear";
        let config = channel_config(|config| config.rpm = Some(1));
        manager
            .rate_limiter()
            .sync_channel_config(channel_id, Some(&config));
        manager
            .rate_limiter()
            .try_acquire_rate(channel_id, "", &config)
            .expect("consume the only request");
        assert!(
            manager
                .rate_limiter()
                .get_channel_status(channel_id, Some(&config), &[])
                .exhausted
        );

        apply_saved_channel_rate_limit(&manager, channel_id, Some(&config), None);

        let status = manager
            .rate_limiter()
            .get_channel_status(channel_id, Some(&config), &[]);
        assert_eq!(
            status.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            0
        );
        assert!(!status.exhausted);
        manager
            .rate_limiter()
            .try_acquire_rate(channel_id, "", &config)
            .expect("a re-enabled limit starts with fresh counters");
    }

    #[test]
    fn updating_saved_rate_limit_preserves_existing_counters() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db, root.path().join("app-data"));
        let channel_id = "channel-adjust";
        let previous = channel_config(|config| config.rpm = Some(2));
        let next = channel_config(|config| config.rpm = Some(1));
        manager
            .rate_limiter()
            .sync_channel_config(channel_id, Some(&previous));
        manager
            .rate_limiter()
            .try_acquire_rate(channel_id, "", &previous)
            .expect("first request under the old limit");

        apply_saved_channel_rate_limit(&manager, channel_id, Some(&previous), Some(&next));

        let status = manager
            .rate_limiter()
            .get_channel_status(channel_id, Some(&next), &[]);
        assert_eq!(
            status.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            1,
            "changing the limit must not wipe already recorded requests"
        );
        assert!(status.exhausted);
        assert!(manager
            .rate_limiter()
            .try_acquire_rate(channel_id, "", &next)
            .is_err());
    }

    #[test]
    fn removing_model_rule_clears_only_the_removed_models_bucket() {
        use crate::plugins::channel_rate_limit::{
            ChannelModelRateLimitRule, RateLimitRuleLimits,
        };

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db, root.path().join("app-data"));
        let channel_id = "channel-models";
        let previous = channel_config(|config| {
            config.rpm = Some(10);
            config.model_rules = vec![
                ChannelModelRateLimitRule {
                    model_ids: vec!["model-a".to_string()],
                    rpm: Some(1),
                    ..Default::default()
                },
                ChannelModelRateLimitRule {
                    model_ids: vec!["model-b".to_string()],
                    rpm: Some(1),
                    ..Default::default()
                },
            ];
        });
        let next = channel_config(|config| {
            config.rpm = Some(10);
            config.model_rules = vec![ChannelModelRateLimitRule {
                model_ids: vec!["model-b".to_string()],
                rpm: Some(1),
                ..Default::default()
            }];
        });
        for model in ["model-a", "model-b"] {
            let layers = previous.resolve_layers(&[model], "");
            let refs: Vec<(&str, &RateLimitRuleLimits)> = layers
                .iter()
                .map(|layer| (layer.subject_key.as_str(), &layer.limits))
                .collect();
            manager
                .rate_limiter()
                .try_acquire_rate_layers(channel_id, &refs)
                .expect("record request");
        }

        apply_saved_channel_rate_limit(&manager, channel_id, Some(&previous), Some(&next));

        let next_status = manager
            .rate_limiter()
            .get_channel_status(channel_id, Some(&next), &[]);
        assert_eq!(
            next_status
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            2,
            "the channel default bucket must keep its counters"
        );
        assert_eq!(next_status.models.len(), 1);
        assert_eq!(next_status.models[0].model_id, "model-b");
        assert_eq!(
            next_status.models[0]
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            1,
            "the surviving model-b bucket must keep its counters"
        );
        let previous_status = manager
            .rate_limiter()
            .get_channel_status(channel_id, Some(&previous), &[]);
        let removed_model = previous_status
            .models
            .iter()
            .find(|model| model.model_id == "model-a")
            .expect("model-a status");
        assert_eq!(
            removed_model
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            0,
            "the removed model-a bucket must be cleared"
        );
        assert!(!removed_model.exhausted);
    }

    #[test]
    fn clear_provider_rate_limits_removes_config_counters_and_cache() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));
        let provider_id = "provider-removed";
        let config = channel_config(|config| config.rpm = Some(1));
        store::set_provider_rate_limit(&db, provider_id, Some(config.clone()))
            .expect("store provider rate limit");
        manager
            .rate_limiter()
            .sync_channel_config(provider_id, Some(&config));
        manager
            .rate_limiter()
            .try_acquire_rate(provider_id, "", &config)
            .expect("consume provider quota");
        assert!(manager
            .rate_limiter()
            .get_cached_channel_config(&db, provider_id)
            .is_some());

        let provider_ids = HashSet::from([provider_id.to_string()]);
        clear_provider_rate_limits(&manager, &provider_ids);

        assert_eq!(
            store::get_provider_rate_limit(&db, provider_id).unwrap(),
            None
        );
        let status = manager
            .rate_limiter()
            .get_channel_status(provider_id, Some(&config), &[]);
        assert_eq!(
            status.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            0
        );
        assert!(manager
            .rate_limiter()
            .get_cached_channel_config(&db, provider_id)
            .is_none());
    }

    #[test]
    fn clear_provider_request_overlays_removes_only_uninstalled_providers() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(db.clone(), root.path().join("app-data"));
        let removed_id = "provider-removed";
        let kept_id = "provider-kept";
        let header_overrides = vec![CustomHeaderOverride {
            op: "set".to_string(),
            name: "X-API-Key".to_string(),
            value: "sk-secret".to_string(),
            ..CustomHeaderOverride::default()
        }];
        let body_overrides = vec![CustomBodyOverride {
            op: "set".to_string(),
            path: "temperature".to_string(),
            value: Some(json!(0.2)),
            ..CustomBodyOverride::default()
        }];
        let transform_options = CustomTransformOptions {
            force_array_inputs: true,
            ..CustomTransformOptions::default()
        };
        for provider_id in [removed_id, kept_id] {
            store::set_provider_overrides(
                &db,
                provider_id,
                header_overrides.clone(),
                body_overrides.clone(),
            )
            .expect("store provider overrides");
            store::set_provider_transform_options(&db, provider_id, transform_options.clone())
                .expect("store provider transform options");
        }

        let provider_ids = HashSet::from([removed_id.to_string()]);
        clear_provider_request_overlays(&manager, &provider_ids);

        let cleared = store::get_provider_request_overlays(&db, removed_id).unwrap();
        assert!(cleared.header_overrides.is_empty());
        assert!(cleared.body_overrides.is_empty());
        assert!(cleared.transform_options.is_empty());

        let kept = store::get_provider_request_overlays(&db, kept_id).unwrap();
        assert_eq!(kept.header_overrides, header_overrides);
        assert_eq!(kept.body_overrides, body_overrides);
        assert_eq!(kept.transform_options, transform_options);
    }
}
