//! Tauri commands for the plugin gateway API keys.
//!
//! Every mutating command refreshes [`ApiKeyRuntime`] before returning, so the
//! gateway's authentication table and its global switch can never lag a
//! successful write. The command signatures stay free of Tauri-specific state
//! beyond `AppHandle` / `State`, so the Control API can reuse the same logic.

use std::collections::HashMap;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use crate::host::{AppHandle, Emitter, Manager, State};

use crate::coding::proxy_gateway::settings as gateway_settings;
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::db::SqliteDbState;

use super::brute_force::{GatewayBruteForceConfig, IpBanEntry};
use super::ip_filter::{
    detect_local_lan_ips, is_loopback_ip, normalize_and_validate_allowed_ips, unmap_ip,
};
use super::store;
use super::types::{
    api_key_last4, api_key_prefix, format_api_key_preview, normalize_max_total_cost_usd,
    normalize_max_total_requests, parse_max_total_cost_usd, ApiKeyAccessScope,
    ApiKeyRateLimitConfig, CreatePluginApiKeyInput, PluginApiKeyCreatedView,
    PluginApiKeyLimitStatus, PluginApiKeyListResponse, PluginApiKeyUsageDetail,
    PluginApiKeyUsageSummary, PluginApiKeyView, SetPluginApiKeyNetworkAccessInput,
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
    let records = store::list_api_keys(db)?;
    let usage_summaries = if records.is_empty() {
        HashMap::new()
    } else {
        usage::api_key_usage_summaries_batch(db)?
    };
    let items = records
        .iter()
        .map(|record| {
            let summary = usage_summaries
                .get(&record.id)
                .cloned()
                .unwrap_or_else(usage::empty_api_key_usage_summary);
            view_for_with_usage(record, summary)
        })
        .collect::<Vec<_>>();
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
    let summary = usage::api_key_usage_summary(db, &record.id)?;
    Ok(view_for_with_usage(record, summary))
}

fn view_for_with_usage(
    record: &super::types::PluginApiKeyRecord,
    usage: PluginApiKeyUsageSummary,
) -> PluginApiKeyView {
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
    PluginApiKeyView {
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
        rate_limit: record.rate_limit.clone(),
        max_total_cost_usd: record.max_total_cost_usd.clone(),
        max_total_requests: record.max_total_requests,
        expires_at: record.expires_at.clone(),
        allowed_models: record.allowed_models.clone(),
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
        usage,
    }
}

/// Sync the shared rate limiter and counters after an API key rate limit save.
///
/// Clearing the config resets the key's counters (re-enabling starts fresh);
/// changing it keeps the current counters.
fn apply_api_key_rate_limit_save(
    manager: &PluginManagerState,
    api_key_id: &str,
    previous: Option<&ApiKeyRateLimitConfig>,
    saved: Option<&ApiKeyRateLimitConfig>,
) {
    let previous_channel_config = previous
        .filter(|config| config.is_active())
        .map(ApiKeyRateLimitConfig::to_channel_rate_limit_config);
    let next_channel_config = saved
        .filter(|config| config.is_active())
        .map(ApiKeyRateLimitConfig::to_channel_rate_limit_config);
    manager.api_keys().rate_limiter().apply_saved_config(
        api_key_id,
        previous_channel_config.as_ref(),
        next_channel_config.as_ref(),
    );
}

fn api_key_limit_status(
    manager: &PluginManagerState,
    id: &str,
) -> Result<PluginApiKeyLimitStatus, String> {
    let id = id.trim();
    let record = store::get_api_key(manager.db(), id)?
        .ok_or_else(|| format!("API key '{id}' was not found"))?;
    let summary = usage::api_key_model_usage_summary(manager.db(), id)?;
    let total_cost = Decimal::from_str(summary.total_cost_usd.trim()).unwrap_or(Decimal::ZERO);
    let max_total_cost_usd =
        normalize_max_total_cost_usd(record.max_total_cost_usd.as_deref()).unwrap_or(None);
    let max_total_requests = normalize_max_total_requests(record.max_total_requests);
    let rate_limit_config = record
        .rate_limit
        .clone()
        .filter(ApiKeyRateLimitConfig::is_active);
    let channel_config = rate_limit_config
        .as_ref()
        .map(ApiKeyRateLimitConfig::to_channel_rate_limit_config);
    let rate_limit = channel_config.as_ref().map(|config| {
        manager
            .api_keys()
            .rate_limiter()
            .get_channel_status(id, Some(config), &[])
    });
    let cost_quota_exhausted = parse_max_total_cost_usd(max_total_cost_usd.as_deref())
        .is_some_and(|limit| total_cost >= limit);
    let request_quota_exhausted =
        max_total_requests.is_some_and(|limit| summary.request_count >= limit);
    let configured =
        rate_limit_config.is_some() || max_total_cost_usd.is_some() || max_total_requests.is_some();
    let exhausted = cost_quota_exhausted
        || request_quota_exhausted
        || rate_limit.as_ref().is_some_and(|status| status.exhausted);
    Ok(PluginApiKeyLimitStatus {
        api_key_id: id.to_string(),
        configured,
        exhausted,
        rate_limit_config,
        rate_limit,
        total_cost_usd: summary.total_cost_usd,
        max_total_cost_usd,
        cost_quota_exhausted,
        total_requests: summary.request_count,
        max_total_requests,
        request_quota_exhausted,
    })
}

fn reset_api_key_rate_limit_state(manager: &PluginManagerState, id: &str) -> Result<(), String> {
    let id = id.trim();
    usage::ensure_api_key_exists(manager.db(), id)?;
    manager.api_keys().rate_limiter().reset_channel(id, None)
}

fn record_api_key_audit(db: &SqliteDbState, event_type: &str, key_id: &str, key_name: &str) {
    record_api_key_audit_with_detail(db, event_type, key_id, json!({ "name": key_name }));
}

fn record_api_key_audit_with_detail(
    db: &SqliteDbState,
    event_type: &str,
    key_id: &str,
    detail_json: serde_json::Value,
) {
    crate::db::security_audit::record_security_audit_event(
        db,
        crate::db::security_audit::SecurityAuditEvent {
            event_type: event_type.to_string(),
            actor: None,
            client_ip: None,
            user_agent: None,
            target: Some(key_id.to_string()),
            outcome: "success".to_string(),
            detail_json: Some(detail_json),
        },
    );
}

fn record_api_key_global_audit(
    db: &SqliteDbState,
    event_type: &str,
    detail_json: serde_json::Value,
) {
    record_api_key_audit_with_detail(db, event_type, "global", detail_json);
}

fn create_api_key_with_audit(
    manager: &PluginManagerState,
    input: CreatePluginApiKeyInput,
) -> Result<(super::types::PluginApiKeyRecord, String), String> {
    let db = manager.db();
    let (record, secret_key) = store::create_api_key(db, input)?;
    record_api_key_audit_with_detail(
        db,
        "api_key.create",
        &record.id,
        json!({
            "name": record.name,
            "hasExpiresAt": record.expires_at.is_some(),
            "allowedModelCount": record.allowed_models.len(),
        }),
    );
    refresh_runtime(manager)?;
    Ok((record, secret_key))
}

fn update_api_key_with_audit(
    manager: &PluginManagerState,
    input: UpdatePluginApiKeyInput,
) -> Result<super::types::PluginApiKeyRecord, String> {
    let db = manager.db();
    // `input.rate_limit == None` keeps the stored config untouched, so only a
    // save that carries a rate limit needs the previous value for diffing.
    let rate_limit_touched = input.rate_limit.is_some();
    let previous_rate_limit = if rate_limit_touched {
        store::get_api_key(db, input.id.trim())?.and_then(|record| record.rate_limit)
    } else {
        None
    };
    let record = store::update_api_key(db, input)?;
    record_api_key_audit_with_detail(
        db,
        "api_key.update",
        &record.id,
        json!({
            "name": record.name,
            "enabled": record.enabled,
            "channelScope": record.effective_channel_scope(),
            "toolScope": record.effective_tool_scope(),
            "hasExpiresAt": record.expires_at.is_some(),
            "allowedModelCount": record.allowed_models.len(),
        }),
    );
    refresh_runtime(manager)?;
    if rate_limit_touched {
        apply_api_key_rate_limit_save(
            manager,
            &record.id,
            previous_rate_limit.as_ref(),
            record.rate_limit.as_ref(),
        );
    }
    Ok(record)
}

fn reveal_api_key_with_audit(
    manager: &PluginManagerState,
    id: &str,
) -> Result<String, String> {
    let db = manager.db();
    let record = store::get_api_key(db, id.trim())?
        .ok_or_else(|| format!("API key '{}' was not found", id.trim()))?;
    // Never put the plaintext secret or its preview into the audit detail.
    record_api_key_audit(db, "api_key.reveal", &record.id, &record.name);
    Ok(record.key)
}

fn set_api_key_auth_enabled_with_audit(
    db: &SqliteDbState,
    enabled: bool,
) -> Result<crate::plugins::types::PluginSettings, String> {
    let settings = plugin_store::set_api_key_auth_enabled(db, enabled)?;
    record_api_key_global_audit(
        db,
        "api_key.auth_toggled",
        json!({ "enabled": settings.api_key_auth_enabled }),
    );
    Ok(settings)
}

fn set_api_key_network_access_with_audit(
    db: &SqliteDbState,
    allow_remote: bool,
    allowed_ips: Vec<String>,
) -> Result<crate::plugins::types::PluginSettings, String> {
    let settings = plugin_store::set_api_key_network_access(db, allow_remote, allowed_ips)?;
    record_api_key_global_audit(
        db,
        "api_key.network_access_updated",
        json!({
            "allowRemote": settings.api_key_allow_remote,
            "allowedIpCount": settings.api_key_allowed_ips.len(),
        }),
    );
    Ok(settings)
}

fn rotate_api_key_with_audit(
    manager: &PluginManagerState,
    id: &str,
) -> Result<(super::types::PluginApiKeyRecord, String), String> {
    let db = manager.db();
    let (record, secret_key) = store::rotate_api_key(db, id.trim())?;
    record_api_key_audit(db, "api_key.rotate", &record.id, &record.name);
    refresh_runtime(manager)?;
    Ok((record, secret_key))
}

fn delete_api_key_with_runtime(manager: &PluginManagerState, id: &str) -> Result<(), String> {
    let id = id.trim().to_string();
    let db = manager.db();
    let existing = store::get_api_key(db, &id)?;
    store::delete_api_key(db, &id)?;
    if let Some(record) = existing {
        record_api_key_audit(db, "api_key.delete", &record.id, &record.name);
    }
    refresh_runtime(manager)?;
    manager.api_keys().remove_key_runtime_state(&id);
    Ok(())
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
    let settings = set_api_key_auth_enabled_with_audit(&db, enabled)?;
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
    let settings = set_api_key_network_access_with_audit(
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
    let (record, secret_key) = create_api_key_with_audit(&manager, input)?;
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
    let record = update_api_key_with_audit(&manager, input)?;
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
    let (record, secret_key) = rotate_api_key_with_audit(&manager, &id)?;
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
    delete_api_key_with_runtime(&manager, &id)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": id }));
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_reveal_api_key(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<String, String> {
    reveal_api_key_with_audit(&manager, &id)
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

#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_api_key_limit_status(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<PluginApiKeyLimitStatus, String> {
    api_key_limit_status(&manager, &id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_reset_api_key_rate_limit(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<(), String> {
    let id = id.trim().to_string();
    reset_api_key_rate_limit_state(&manager, &id)?;
    let _ = app.emit(API_KEYS_CHANGED_EVENT, json!({ "id": id }));
    Ok(())
}

fn record_ip_ban_audit(
    db: &SqliteDbState,
    event_type: &str,
    target: &str,
    detail_json: Option<serde_json::Value>,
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
            detail_json,
        },
    );
}

/// Payload for manually banning one IP from the API key panel.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddManualIpBanInput {
    pub ip: String,
    /// `None` or `Some(0)` means a permanent ban.
    #[serde(default)]
    pub duration_minutes: Option<u64>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_list_ip_bans(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<IpBanEntry>, String> {
    Ok(manager.api_keys().list_ip_bans())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_get_ip_ban_policy(
    manager: State<'_, PluginManagerState>,
) -> Result<GatewayBruteForceConfig, String> {
    Ok(manager.api_keys().get_ip_ban_policy())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_save_ip_ban_policy(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    config: GatewayBruteForceConfig,
) -> Result<GatewayBruteForceConfig, String> {
    let saved = manager
        .api_keys()
        .save_ip_ban_policy(manager.db(), config)?;
    record_ip_ban_audit(
        manager.db(),
        "security.ip_ban_policy_updated",
        "gateway_api_key",
        Some(json!({
            "enabled": saved.enabled,
            "threshold": saved.threshold,
            "windowSecs": saved.window_secs,
            "banMinutes": saved.ban_minutes,
            "exemptLoopback": saved.exempt_loopback,
        })),
    );
    let _ = app.emit(
        API_KEYS_CHANGED_EVENT,
        json!({ "ipBanPolicyUpdated": saved }),
    );
    Ok(saved)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_add_manual_ip_ban(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: AddManualIpBanInput,
) -> Result<IpBanEntry, String> {
    let parsed: std::net::IpAddr = input
        .ip
        .trim()
        .parse()
        .map_err(|_| format!("Invalid IP address: '{}'", input.ip.trim()))?;
    let normalized = unmap_ip(parsed);
    if is_loopback_ip(normalized) {
        return Err("Loopback addresses cannot be manually banned.".to_string());
    }
    let entry = manager.api_keys().add_manual_ip_ban(
        normalized,
        input.duration_minutes,
        input.reason.clone(),
        super::brute_force::IP_BAN_SCOPE_GATEWAY,
    );
    manager.api_keys().persist_ip_bans(manager.db())?;
    let permanent = entry.permanent;
    record_ip_ban_audit(
        manager.db(),
        "security.ip_manual_banned",
        &entry.ip,
        Some(json!({
            "durationMinutes": input.duration_minutes,
            "permanent": permanent,
            "reason": entry.reason,
        })),
    );
    let _ = app.emit(
        API_KEYS_CHANGED_EVENT,
        json!({ "ipBanAdded": entry.ip }),
    );
    Ok(entry)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_unban_ip(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    ip: String,
) -> Result<bool, String> {
    let normalized_ip = {
        let parsed: std::net::IpAddr = ip
            .trim()
            .parse()
            .map_err(|_| format!("Invalid IP address: '{}'", ip.trim()))?;
        unmap_ip(parsed).to_string()
    };
    let removed = manager.api_keys().unban_ip(&ip)?;
    if removed {
        manager.api_keys().persist_ip_bans(manager.db())?;
        record_ip_ban_audit(manager.db(), "security.ip_ban_removed", &normalized_ip, None);
        let _ = app.emit(
            API_KEYS_CHANGED_EVENT,
            json!({ "ipBanRemoved": normalized_ip }),
        );
    }
    Ok(removed)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_clear_ip_bans(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
) -> Result<usize, String> {
    let removed = manager.api_keys().clear_ip_bans();
    manager.api_keys().persist_ip_bans(manager.db())?;
    if removed > 0 {
        record_ip_ban_audit(
            manager.db(),
            "security.ip_ban_removed",
            "all",
            Some(json!({ "count": removed })),
        );
        let _ = app.emit(
            API_KEYS_CHANGED_EVENT,
            json!({ "ipBansCleared": removed }),
        );
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::super::ip_filter::IpAllowlist;
    use super::super::runtime::AuthenticatedApiKey;
    use super::*;
    use std::collections::HashSet;

    fn test_manager() -> (tempfile::TempDir, SqliteDbState, PluginManagerState) {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let dir = tempfile::tempdir().expect("temp dir");
        let manager = crate::plugins::PluginManager::new(db.clone(), dir.path().join("app-data"));
        (dir, db, manager)
    }

    fn insert_usage_row(
        db: &SqliteDbState,
        request_id: &str,
        api_key_id: &str,
        request_count: i64,
        cost: &str,
    ) {
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO proxy_request_logs (
                    request_id, provider_id, app_type, model, usage_request_count,
                    input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
                    total_cost_usd, status_code, stream_outcome, created_at, api_key_id
                 ) VALUES (?1, 'provider-a', 'claude', 'model-a', ?2, 0, 0, 0, 0, ?3, 200, 'completed', 1700000000, ?4)",
                rusqlite::params![request_id, request_count, cost, api_key_id],
            )
            .map(|_| ())
            .map_err(|error| error.to_string())
        })
        .expect("insert usage row");
    }

    fn authenticated_quota_key(
        id: &str,
        max_total_cost_usd: Option<&str>,
        max_total_requests: Option<u64>,
    ) -> AuthenticatedApiKey {
        AuthenticatedApiKey {
            id: id.to_string(),
            name: "Quota key".to_string(),
            enabled: true,
            channel_scope: ApiKeyAccessScope::All,
            allowed_channel_ids: HashSet::new(),
            tool_scope: ApiKeyAccessScope::All,
            allowed_tool_names: HashSet::new(),
            allowed_ips: IpAllowlist::default(),
            rate_limit: None,
            max_total_cost_usd: parse_max_total_cost_usd(max_total_cost_usd),
            max_total_requests,
            expires_at: None,
            allowed_models: Vec::new(),
        }
    }

    #[test]
    fn view_passes_limit_fields_and_status_reports_unconfigured_keys() {
        let (_dir, db, manager) = test_manager();
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Plain".to_string(),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");

        let view = view_for(&db, &record).expect("view");
        assert_eq!(view.rate_limit, None);
        assert_eq!(view.max_total_cost_usd, None);
        assert_eq!(view.max_total_requests, None);

        let status = api_key_limit_status(&manager, &record.id).expect("limit status");
        assert_eq!(status.api_key_id, record.id);
        assert!(!status.configured);
        assert!(!status.exhausted);
        assert_eq!(status.rate_limit_config, None);
        assert_eq!(status.rate_limit, None);
        assert_eq!(status.total_cost_usd, "0.000000");
        assert_eq!(status.max_total_cost_usd, None);
        assert!(!status.cost_quota_exhausted);
        assert_eq!(status.total_requests, 0);
        assert_eq!(status.max_total_requests, None);
        assert!(!status.request_quota_exhausted);

        assert_eq!(
            api_key_limit_status(&manager, "missing-key").unwrap_err(),
            "API key 'missing-key' was not found"
        );
    }

    #[test]
    fn limit_status_reports_live_rate_limit_and_quota_exhaustion() {
        let (_dir, db, manager) = test_manager();
        let rate_limit = ApiKeyRateLimitConfig {
            rpm: Some(1),
            ..ApiKeyRateLimitConfig::default()
        };
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Limited".to_string(),
                rate_limit: Some(rate_limit.clone()),
                max_total_cost_usd: Some("0.5".to_string()),
                max_total_requests: Some(2),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");

        insert_usage_row(&db, "req-1", &record.id, 1, "0.200000");
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert!(status.configured);
        assert!(!status.exhausted);
        assert_eq!(status.rate_limit_config, Some(rate_limit.clone()));
        assert_eq!(status.max_total_cost_usd.as_deref(), Some("0.5"));
        assert_eq!(status.max_total_requests, Some(2));
        assert_eq!(status.total_requests, 1);
        assert_eq!(status.total_cost_usd, "0.200000");
        assert!(!status.cost_quota_exhausted);
        assert!(!status.request_quota_exhausted);
        let live = status.rate_limit.expect("live rate limit status");
        assert_eq!(live.config, Some(rate_limit.to_channel_rate_limit_config()));
        assert_eq!(
            live.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            0
        );
        assert!(!live.exhausted);

        // Consume the single RPM slot through the shared runtime.
        manager
            .api_keys()
            .rate_limiter()
            .try_acquire_rate(
                &record.id,
                "",
                &rate_limit.to_channel_rate_limit_config(),
            )
            .expect("consume rpm slot");
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert!(status.exhausted);
        let live = status.rate_limit.expect("live rate limit status");
        assert!(live.exhausted);
        assert_eq!(
            live.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            1
        );
        assert!(!status.cost_quota_exhausted);
        assert!(!status.request_quota_exhausted);

        // Second persisted request exhausts the request quota.
        insert_usage_row(&db, "req-2", &record.id, 1, "0.100000");
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert!(status.request_quota_exhausted);
        assert_eq!(status.total_requests, 2);
        assert!(!status.cost_quota_exhausted);
        assert!(status.exhausted);

        // Additional cost reaches the cost quota.
        insert_usage_row(&db, "req-3", &record.id, 1, "0.200000");
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert!(status.cost_quota_exhausted);
        assert_eq!(status.total_cost_usd, "0.500000");
    }

    #[test]
    fn limit_status_reads_persisted_usage_instead_of_the_quota_cache() {
        let (_dir, db, manager) = test_manager();
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Quota".to_string(),
                max_total_requests: Some(5),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");
        insert_usage_row(&db, "req-1", &record.id, 3, "1.500000");

        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert_eq!(status.total_requests, 3);
        assert_eq!(status.total_cost_usd, "1.500000");
        assert!(!status.request_quota_exhausted);

        // Reserving twice moves the in-memory counter to 5, but the status
        // command must keep reporting the persisted usage (3).
        let key = authenticated_quota_key(&record.id, None, Some(5));
        assert_eq!(manager.api_keys().reserve_quota(&db, &key), Ok(true));
        assert_eq!(manager.api_keys().reserve_quota(&db, &key), Ok(true));
        assert_eq!(manager.api_keys().reserve_quota(&db, &key), Err(
            super::super::runtime::ApiKeyQuotaRejection::RequestQuotaExceeded {
                current: 5,
                limit: 5,
            }
        ));
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert_eq!(status.total_requests, 3);
        assert!(!status.request_quota_exhausted);
        assert!(!status.exhausted);
    }

    #[test]
    fn limit_status_ignores_tool_call_counts() {
        let (_dir, db, manager) = test_manager();
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Tools only".to_string(),
                max_total_requests: Some(1),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");
        for _ in 0..3 {
            usage::record_api_key_tool_call(&db, &record.id, "web_search", true).unwrap();
        }

        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert_eq!(status.total_requests, 0);
        assert_eq!(status.total_cost_usd, "0.000000");
        assert!(!status.request_quota_exhausted);
        assert!(!status.cost_quota_exhausted);
        assert!(!status.exhausted);

        // Display summaries still include tool calls; model-only summaries do not.
        let combined = usage::api_key_usage_summary(&db, &record.id).expect("summary");
        assert_eq!(combined.request_count, 3);
        assert_eq!(combined.success_count, 3);
        let model_only = usage::api_key_model_usage_summary(&db, &record.id).expect("model");
        assert_eq!(model_only.request_count, 0);
        assert!(model_only.last_used_at.is_none());
    }

    #[test]
    fn reset_api_key_rate_limit_clears_live_counters() {
        let (_dir, db, manager) = test_manager();
        let rate_limit = ApiKeyRateLimitConfig {
            rpm: Some(1),
            ..ApiKeyRateLimitConfig::default()
        };
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Resettable".to_string(),
                rate_limit: Some(rate_limit.clone()),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");
        manager
            .api_keys()
            .rate_limiter()
            .try_acquire_rate(
                &record.id,
                "",
                &rate_limit.to_channel_rate_limit_config(),
            )
            .expect("consume rpm slot");
        assert!(
            api_key_limit_status(&manager, &record.id)
                .unwrap()
                .exhausted
        );

        reset_api_key_rate_limit_state(&manager, &record.id).expect("reset rate limit");
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert!(!status.exhausted);
        let live = status.rate_limit.expect("live status");
        assert_eq!(
            live.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            0
        );
        assert!(!live.exhausted);

        assert_eq!(
            reset_api_key_rate_limit_state(&manager, "missing-key").unwrap_err(),
            "API key 'missing-key' was not found"
        );
    }

    #[test]
    fn clearing_rate_limit_on_update_resets_counters_while_changes_preserve_them() {
        let (_dir, db, manager) = test_manager();
        let initial = ApiKeyRateLimitConfig {
            rpm: Some(2),
            ..ApiKeyRateLimitConfig::default()
        };
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Updatable".to_string(),
                rate_limit: Some(initial.clone()),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");
        manager
            .api_keys()
            .rate_limiter()
            .try_acquire_rate(
                &record.id,
                "",
                &initial.to_channel_rate_limit_config(),
            )
            .expect("consume one rpm slot");

        // Changing the limit keeps the existing counter.
        let previous = record.rate_limit.clone();
        let updated = store::update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                rate_limit: Some(ApiKeyRateLimitConfig {
                    rpm: Some(1),
                    ..ApiKeyRateLimitConfig::default()
                }),
                ..Default::default()
            },
        )
        .expect("update rate limit");
        refresh_runtime(&manager).expect("refresh runtime");
        apply_api_key_rate_limit_save(
            &manager,
            &record.id,
            previous.as_ref(),
            updated.rate_limit.as_ref(),
        );
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        let live = status.rate_limit.expect("live status");
        assert_eq!(
            live.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            1
        );
        assert!(status.exhausted, "the preserved counter exhausts rpm=1");

        // Clearing the config resets the counter.
        let previous = updated.rate_limit.clone();
        let cleared = store::update_api_key(
            &db,
            UpdatePluginApiKeyInput {
                id: record.id.clone(),
                rate_limit: Some(ApiKeyRateLimitConfig::default()),
                ..Default::default()
            },
        )
        .expect("clear rate limit");
        refresh_runtime(&manager).expect("refresh runtime");
        apply_api_key_rate_limit_save(
            &manager,
            &record.id,
            previous.as_ref(),
            cleared.rate_limit.as_ref(),
        );
        let status = api_key_limit_status(&manager, &record.id).expect("status");
        assert!(!status.configured);
        assert!(!status.exhausted);
        assert_eq!(status.rate_limit_config, None);
        assert_eq!(status.rate_limit, None);
        let reset_status = manager
            .api_keys()
            .rate_limiter()
            .get_channel_status(
                &record.id,
                Some(&initial.to_channel_rate_limit_config()),
                &[],
            );
        assert_eq!(
            reset_status
                .overall
                .as_ref()
                .unwrap()
                .rpm
                .as_ref()
                .unwrap()
                .current,
            0
        );
    }

    #[test]
    fn delete_api_key_clears_runtime_rate_limit_and_quota_state() {
        let (_dir, db, manager) = test_manager();
        let rate_limit = ApiKeyRateLimitConfig {
            rpm: Some(1),
            ..ApiKeyRateLimitConfig::default()
        };
        let (record, _) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Deletable".to_string(),
                rate_limit: Some(rate_limit.clone()),
                max_total_requests: Some(5),
                ..Default::default()
            },
        )
        .expect("create key");
        refresh_runtime(&manager).expect("refresh runtime");
        manager
            .api_keys()
            .rate_limiter()
            .try_acquire_rate(
                &record.id,
                "",
                &rate_limit.to_channel_rate_limit_config(),
            )
            .expect("consume rpm slot");
        let key = authenticated_quota_key(&record.id, None, Some(5));
        assert_eq!(manager.api_keys().reserve_quota(&db, &key), Ok(true));
        assert!(manager.api_keys().has_cached_quota(&record.id));

        delete_api_key_with_runtime(&manager, &record.id).expect("delete key");

        assert!(store::get_api_key(&db, &record.id).unwrap().is_none());
        assert!(!manager.api_keys().has_cached_quota(&record.id));
        let status = manager
            .api_keys()
            .rate_limiter()
            .get_channel_status(
                &record.id,
                Some(&rate_limit.to_channel_rate_limit_config()),
                &[],
            );
        assert_eq!(
            status.overall.as_ref().unwrap().rpm.as_ref().unwrap().current,
            0
        );
        assert!(!status.exhausted);
    }

    #[test]
    fn api_key_write_operations_record_security_audit_without_secrets() {
        let (_dir, db, manager) = test_manager();

        let (created, create_secret) = create_api_key_with_audit(
            &manager,
            CreatePluginApiKeyInput {
                name: "Audited key".to_string(),
                ..Default::default()
            },
        )
        .expect("create key");
        let (rotated, rotate_secret) =
            rotate_api_key_with_audit(&manager, &created.id).expect("rotate key");
        assert_eq!(rotated.id, created.id);
        assert_eq!(rotated.name, "Audited key");
        delete_api_key_with_runtime(&manager, &created.id).expect("delete key");

        let records = crate::db::security_audit::list_recent_security_audit_events(&db, 10)
            .expect("list security audit events");
        let event_types: Vec<&str> = records
            .iter()
            .map(|record| record.event_type.as_str())
            .collect();
        assert_eq!(
            event_types,
            vec!["api_key.delete", "api_key.rotate", "api_key.create"]
        );
        for record in &records {
            assert_eq!(record.target.as_deref(), Some(created.id.as_str()));
            assert_eq!(record.outcome, "success");
            let expected = if record.event_type == "api_key.create" {
                json!({ "name": "Audited key", "hasExpiresAt": false, "allowedModelCount": 0 })
            } else {
                json!({ "name": "Audited key" })
            };
            assert_eq!(record.detail_json, Some(expected));
        }
        let serialized = serde_json::to_string(&records).expect("serialize audit records");
        assert!(!serialized.contains(&create_secret));
        assert!(!serialized.contains(&rotate_secret));
        assert!(!serialized.contains(&api_key_prefix(&create_secret)));
        assert!(!serialized.contains(&api_key_prefix(&rotate_secret)));
    }

    #[test]
    fn api_key_update_reveal_and_global_toggles_record_audit_without_secrets() {
        let (_dir, db, manager) = test_manager();
        let (created, secret) = store::create_api_key(
            &db,
            CreatePluginApiKeyInput {
                name: "Original".to_string(),
                ..Default::default()
            },
        )
        .expect("create key");

        let updated = update_api_key_with_audit(
            &manager,
            UpdatePluginApiKeyInput {
                id: created.id.clone(),
                name: Some("Renamed".to_string()),
                enabled: Some(false),
                channel_scope: Some(ApiKeyAccessScope::None),
                tool_scope: Some(ApiKeyAccessScope::None),
                ..Default::default()
            },
        )
        .expect("update key");
        assert_eq!(updated.name, "Renamed");
        assert!(!updated.enabled);

        let revealed = reveal_api_key_with_audit(&manager, &created.id).expect("reveal key");
        assert_eq!(revealed, secret);

        let settings = set_api_key_auth_enabled_with_audit(&db, true).expect("enable auth");
        assert!(settings.api_key_auth_enabled);
        let settings = set_api_key_network_access_with_audit(
            &db,
            true,
            vec!["192.168.1.0/24".to_string()],
        )
        .expect("network access");
        assert!(settings.api_key_allow_remote);
        assert_eq!(settings.api_key_allowed_ips.len(), 1);

        let records = crate::db::security_audit::list_recent_security_audit_events(&db, 10)
            .expect("list security audit events");
        let event_types: Vec<&str> = records
            .iter()
            .map(|record| record.event_type.as_str())
            .collect();
        assert_eq!(
            event_types,
            vec![
                "api_key.network_access_updated",
                "api_key.auth_toggled",
                "api_key.reveal",
                "api_key.update",
            ]
        );

        let update_record = records
            .iter()
            .find(|record| record.event_type == "api_key.update")
            .expect("update event");
        assert_eq!(update_record.target.as_deref(), Some(created.id.as_str()));
        assert_eq!(update_record.outcome, "success");
        assert_eq!(
            update_record.detail_json,
            Some(json!({
                "name": "Renamed",
                "enabled": false,
                "channelScope": "none",
                "toolScope": "none",
                "hasExpiresAt": false,
                "allowedModelCount": 0,
            }))
        );

        let reveal_record = records
            .iter()
            .find(|record| record.event_type == "api_key.reveal")
            .expect("reveal event");
        assert_eq!(reveal_record.target.as_deref(), Some(created.id.as_str()));
        assert_eq!(reveal_record.detail_json, Some(json!({ "name": "Renamed" })));

        let auth_record = records
            .iter()
            .find(|record| record.event_type == "api_key.auth_toggled")
            .expect("auth event");
        assert_eq!(auth_record.target.as_deref(), Some("global"));
        assert_eq!(auth_record.detail_json, Some(json!({ "enabled": true })));

        let network_record = records
            .iter()
            .find(|record| record.event_type == "api_key.network_access_updated")
            .expect("network access event");
        assert_eq!(network_record.target.as_deref(), Some("global"));
        assert_eq!(
            network_record.detail_json,
            Some(json!({ "allowRemote": true, "allowedIpCount": 1 }))
        );

        let serialized = serde_json::to_string(&records).expect("serialize audit records");
        assert!(!serialized.contains(&secret));
        assert!(!serialized.contains(&api_key_prefix(&secret)));
    }
}
