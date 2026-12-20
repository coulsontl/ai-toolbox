//! Tauri commands for the plugin gateway API keys.
//!
//! Every mutating command refreshes [`ApiKeyRuntime`] before returning, so the
//! gateway's authentication table and its global switch can never lag a
//! successful write. The command signatures stay free of Tauri-specific state
//! beyond `AppHandle` / `State`, so the Control API can reuse the same logic.

use serde_json::json;
use crate::host::{AppHandle, Emitter, Manager, State};

use crate::coding::proxy_gateway::settings as gateway_settings;
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::db::SqliteDbState;

use super::ip_filter::{detect_local_lan_ips, normalize_and_validate_allowed_ips};
use super::store;
use super::types::{
    api_key_last4, api_key_prefix, format_api_key_preview, ApiKeyAccessScope,
    CreatePluginApiKeyInput, PluginApiKeyCreatedView, PluginApiKeyListResponse,
    PluginApiKeyUsageDetail, PluginApiKeyView, SetPluginApiKeyNetworkAccessInput,
    UpdatePluginApiKeyInput,
};
use super::usage;
use crate::plugins::{store as plugin_store, PluginManagerState};

const API_KEYS_CHANGED_EVENT: &str = "plugins-api-keys-changed";

/// The gateway's live (or last saved) listening state, for the network card.
struct GatewayNetworkSnapshot {
    running: bool,
    listen_host: String,
    listen_port: u16,
}

fn gateway_network_snapshot(app: &AppHandle, db: &SqliteDbState) -> GatewayNetworkSnapshot {
    let persisted = gateway_settings::load_settings_from_sqlite_state(db).unwrap_or_default();
    let mut snapshot = GatewayNetworkSnapshot {
        running: false,
        listen_host: persisted.listen_host,
        listen_port: persisted.listen_port,
    };
    if let Some(state) = app.try_state::<ProxyGatewayState>() {
        if let Ok(manager) = state.manager.lock() {
            let status = manager.status();
            if status.running {
                snapshot.running = true;
                snapshot.listen_host = status.listen_host;
                snapshot.listen_port = status.listen_port.unwrap_or(snapshot.listen_port);
            }
        }
    }
    snapshot
}

fn refresh_runtime(manager: &PluginManagerState) -> Result<(), String> {
    manager
        .api_keys()
        .refresh(manager.db())
        .map_err(|error| format!("Failed to refresh the plugin API key runtime: {error}"))
}

fn list_response(
    app: &AppHandle,
    db: &SqliteDbState,
) -> Result<PluginApiKeyListResponse, String> {
    let settings = plugin_store::get_plugin_settings(db)?;
    let items = store::list_api_keys(db)?
        .into_iter()
        .map(|record| view_for(db, &record))
        .collect::<Result<Vec<_>, _>>()?;
    let network = gateway_network_snapshot(app, db);
    Ok(PluginApiKeyListResponse {
        auth_enabled: settings.api_key_auth_enabled,
        items,
        allow_remote: settings.api_key_allow_remote,
        allowed_ips: settings.api_key_allowed_ips.clone(),
        gateway_running: network.running,
        gateway_listen_host: network.listen_host,
        gateway_listen_port: network.listen_port,
        lan_addresses: if settings.api_key_allow_remote {
            detect_local_lan_ips()
        } else {
            Vec::new()
        },
    })
}

fn view_for(
    db: &SqliteDbState,
    record: &super::types::PluginApiKeyRecord,
) -> Result<PluginApiKeyView, String> {
    let channel_scope = record.effective_channel_scope();
    let tool_scope = record.effective_tool_scope();
    let allowed_channel_ids = if channel_scope == ApiKeyAccessScope::Selected {
        record.allowed_channel_ids.clone()
    } else {
        Vec::new()
    };
    let allowed_tool_names = if tool_scope == ApiKeyAccessScope::Selected {
        record.allowed_tool_names.clone()
    } else {
        Vec::new()
    };
    Ok(PluginApiKeyView {
        id: record.id.clone(),
        name: record.name.clone(),
        remark: record.remark.clone(),
        key_prefix: api_key_prefix(&record.key),
        key_last4: api_key_last4(&record.key),
        key_preview: format_api_key_preview(&record.key),
        enabled: record.enabled,
        channel_scope,
        allowed_channel_ids,
        tool_scope,
        allowed_tool_names,
        allowed_ips: record.allowed_ips.clone(),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        usage: usage::api_key_usage_summary(db, &record.id)?,
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_api_keys(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
) -> Result<PluginApiKeyListResponse, String> {
    list_response(&app, manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_api_key(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<Option<PluginApiKeyView>, String> {
    let db = manager.db();
    store::get_api_key(db, id.trim())?
        .map(|record| view_for(db, &record))
        .transpose()
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_set_api_key_auth_enabled(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    enabled: bool,
) -> Result<PluginApiKeyListResponse, String> {
    let db = manager.db().clone();
    let current = plugin_store::get_plugin_settings(&db)?;
    let settings = plugin_store::set_api_key_auth_enabled(&db, enabled)?;
    refresh_runtime(&manager)?;

    if !enabled {
        // Turning authentication off must also turn remote access off and
        // return the listener to loopback: an open gateway on 0.0.0.0 would
        // expose every route to the LAN.
        let stored_gateway_settings = gateway_settings::load_settings_from_sqlite_state(&db)?;
        if current.api_key_allow_remote
            || stored_gateway_settings.listen_host.trim() == "0.0.0.0"
        {
            let mut next_gateway_settings = stored_gateway_settings;
            next_gateway_settings.listen_host = "127.0.0.1".to_string();
            gateway_settings::save_settings(&db, next_gateway_settings)?;
            if gateway_network_snapshot(&app, &db).running {
                crate::coding::proxy_gateway::commands::proxy_gateway_restart(app.clone()).await?;
            }
        }
    }

    let _ = app.emit(
        API_KEYS_CHANGED_EVENT,
        json!({
            "authEnabled": settings.api_key_auth_enabled,
            "allowRemote": settings.api_key_allow_remote,
        }),
    );
    list_response(&app, &db)
}

/// Enable/disable non-local access and edit the global source allowlist.
///
/// Turning remote access on also moves the gateway listener to `0.0.0.0`;
/// turning it off returns the listener to loopback. A running gateway is
/// hot-restarted so the change applies immediately.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_set_api_key_network_access(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: SetPluginApiKeyNetworkAccessInput,
) -> Result<PluginApiKeyListResponse, String> {
    let db = manager.db().clone();
    let current = plugin_store::get_plugin_settings(&db)?;
    let next_allow_remote = input.allow_remote.unwrap_or(current.api_key_allow_remote);
    let next_allowed_ips = match input.allowed_ips {
        Some(entries) => normalize_and_validate_allowed_ips(&entries)?,
        None => current.api_key_allowed_ips.clone(),
    };
    if next_allow_remote && !current.api_key_auth_enabled {
        return Err(
            "Cannot allow non-local connections while plugin API key authentication is disabled. Enable API key authentication first."
                .to_string(),
        );
    }
    let settings = plugin_store::set_api_key_network_access(
        &db,
        next_allow_remote,
        next_allowed_ips,
    )?;
    refresh_runtime(&manager)?;

    let target_host = if settings.api_key_allow_remote {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    let stored_gateway_settings = gateway_settings::load_settings_from_sqlite_state(&db)?;
    if stored_gateway_settings.listen_host.trim() != target_host {
        let mut next_gateway_settings = stored_gateway_settings;
        next_gateway_settings.listen_host = target_host.to_string();
        gateway_settings::save_settings(&db, next_gateway_settings)?;
        if gateway_network_snapshot(&app, &db).running {
            crate::coding::proxy_gateway::commands::proxy_gateway_restart(app.clone()).await?;
        }
    }

    let _ = app.emit(
        API_KEYS_CHANGED_EVENT,
        json!({
            "allowRemote": settings.api_key_allow_remote,
            "allowedIps": settings.api_key_allowed_ips,
        }),
    );
    list_response(&app, &db)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_create_api_key(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: CreatePluginApiKeyInput,
) -> Result<PluginApiKeyCreatedView, String> {
    let db = manager.db();
    let (record, secret_key) = store::create_api_key(db, input)?;
    refresh_runtime(&manager)?;
    let item = view_for(db, &record)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": record.id }));
    Ok(PluginApiKeyCreatedView { item, secret_key })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_update_api_key(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: UpdatePluginApiKeyInput,
) -> Result<PluginApiKeyView, String> {
    let db = manager.db();
    let record = store::update_api_key(db, input)?;
    refresh_runtime(&manager)?;
    let item = view_for(db, &record)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": record.id }));
    Ok(item)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_set_api_key_enabled(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
    enabled: bool,
) -> Result<PluginApiKeyView, String> {
    let db = manager.db();
    let record = store::set_api_key_enabled(db, id.trim(), enabled)?;
    refresh_runtime(&manager)?;
    let item = view_for(db, &record)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": record.id }));
    Ok(item)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_rotate_api_key(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<PluginApiKeyCreatedView, String> {
    let db = manager.db();
    let (record, secret_key) = store::rotate_api_key(db, id.trim())?;
    refresh_runtime(&manager)?;
    let item = view_for(db, &record)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": record.id }));
    Ok(PluginApiKeyCreatedView { item, secret_key })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_delete_api_key(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<(), String> {
    let id = id.trim().to_string();
    store::delete_api_key(manager.db(), &id)?;
    refresh_runtime(&manager)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": id }));
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_reveal_api_key(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<String, String> {
    let record = store::get_api_key(manager.db(), id.trim())?
        .ok_or_else(|| format!("API key '{}' was not found", id.trim()))?;
    Ok(record.key)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_api_key_usage(
    manager: State<'_, PluginManagerState>,
    id: String,
    range: Option<String>,
) -> Result<PluginApiKeyUsageDetail, String> {
    let id = id.trim();
    usage::ensure_api_key_exists(manager.db(), id)?;
    usage::api_key_usage_detail(manager.db(), id, range.as_deref())
}
