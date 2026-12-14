//! Tauri commands, settings synchronization and gateway target discovery.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};
use crate::host::{Emitter, Manager};

use crate::coding::proxy_gateway::cli_proxy::{self, agent::AgentTakeoverState};
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    GatewayCliKey, GatewayCliTakeoverState, ProxyGatewayStatus,
};
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::plugins::{agent_rt, custom_channels, PluginManagerState};

use super::import::{
    detect_agent_purge_personas, import_from_github, import_from_local_dir,
    import_from_local_dir_with_source, import_from_markdown,
};
use super::push::{
    list_persona_prompt_targets, push_persona_to_clis, rollback_persona_prompt_sync,
};
use super::rewrite::build_persona_preview;
use super::store::{
    delete_persona, delete_personas, get_persona, get_persona_settings, list_personas,
    reorder_personas, save_persona_settings, strip_frontmatter, upsert_persona_with_options,
};
use super::types::{
    AgentPurgeDetection, PersonaAppendPosition, PersonaApplyTarget, PersonaGatewayTarget,
    PersonaImportInput, PersonaImportResult, PersonaMode, PersonaPreviewInput,
    PersonaPreviewResult, PersonaPushCliResult, PersonaRecord, PersonaSettings,
    PERSONA_SOURCE_AGENT_PURGE,
};
use super::{emit_persona_changed, refresh_persona_runtime};

/// Mirror the active persona into the configured CLI prompt presets, but only
/// when the user opted into `gateway_and_prompts`. The default `gateway_only`
/// mode never touches a CLI prompt file. Sync failures only warn: they must
/// never block saving the persona or its settings.
async fn sync_active_persona_to_prompts_if_enabled(
    app: &crate::host::AppHandle,
    settings: &PersonaSettings,
) -> Vec<PersonaPushCliResult> {
    if !settings.enabled {
        return Vec::new();
    }
    if settings.apply_target != PersonaApplyTarget::GatewayAndPrompts
        || settings.sync_prompt_clis.is_empty()
    {
        return Vec::new();
    }
    let Some(persona_id) = settings.active_persona_id.clone() else {
        return Vec::new();
    };
    match push_persona_to_clis(app, &persona_id, &settings.sync_prompt_clis).await {
        Ok(results) => {
            let failed_items = results
                .iter()
                .filter(|result| !result.success)
                .cloned()
                .collect::<Vec<_>>();
            for result in &failed_items {
                log::warn!(
                    "Persona prompt sync failed for '{}': {}",
                    result.cli_key,
                    result.message
                );
            }
            if !failed_items.is_empty() {
                let _ = app.emit(
                    "persona-sync-warning",
                    json!({ "failed": failed_items }),
                );
            }
            results
        }
        Err(error) => {
            log::warn!("Failed to sync active persona '{persona_id}' to CLI prompts: {error}");
            Vec::new()
        }
    }
}

/// Derive which CLI prompt targets must be rolled back after one settings
/// change. Only transitions away from an enabled `gateway_and_prompts` state
/// (or removed sync targets in that state) can have persona presets applied.
pub(super) fn persona_rollback_targets(
    previous: &PersonaSettings,
    saved: &PersonaSettings,
) -> Vec<String> {
    if !previous.enabled || previous.apply_target != PersonaApplyTarget::GatewayAndPrompts {
        return Vec::new();
    }
    if !saved.enabled || saved.apply_target != PersonaApplyTarget::GatewayAndPrompts {
        return previous.sync_prompt_clis.clone();
    }
    previous
        .sync_prompt_clis
        .iter()
        .filter(|key| !saved.sync_prompt_clis.contains(key))
        .cloned()
        .collect()
}

/// Save settings, refresh the runtime cache, roll back prompt presets that no
/// longer apply, then mirror the active persona into CLI prompts when the
/// update changes the persona, the apply target or the sync list.
///
/// The sync lock serializes this flow with the push flows in the persona
/// upsert/delete/import commands, so rapid persona switches cannot write CLI
/// files out of order.
async fn save_settings_and_sync(
    app: &crate::host::AppHandle,
    manager: &PluginManagerState,
    incoming: Value,
) -> Result<PersonaSettings, String> {
    let _sync_guard = manager.personas().lock_sync().await;
    let previous = get_persona_settings(manager.db())?;
    let saved = save_persona_settings(manager.db(), incoming)?;
    refresh_persona_runtime(manager);

    let rollback_keys = persona_rollback_targets(&previous, &saved);
    if !rollback_keys.is_empty() {
        rollback_persona_prompt_sync(app, &rollback_keys).await;
    }

    let sync_inputs_changed = previous.active_persona_id != saved.active_persona_id
        || previous.apply_target != saved.apply_target
        || previous.sync_prompt_clis != saved.sync_prompt_clis;
    let enabled_turned_on = !previous.enabled && saved.enabled;
    if sync_inputs_changed || enabled_turned_on {
        sync_active_persona_to_prompts_if_enabled(app, &saved).await;
    }
    emit_persona_changed(app);
    Ok(saved)
}

pub async fn set_persona_enabled(
    app: &crate::host::AppHandle,
    manager: &PluginManagerState,
    enabled: bool,
) -> Result<PersonaSettings, String> {
    save_settings_and_sync(app, manager, json!({ "enabled": enabled })).await
}

pub async fn set_active_persona(
    app: &crate::host::AppHandle,
    manager: &PluginManagerState,
    persona_id: Option<String>,
) -> Result<PersonaSettings, String> {
    let value = match persona_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(id) => json!(id),
        None => Value::Null,
    };
    save_settings_and_sync(app, manager, json!({ "activePersonaId": value })).await
}

// ---------------------------------------------------------------------------
// Gateway targets
// ---------------------------------------------------------------------------

fn is_gateway_takeover(state: GatewayCliTakeoverState) -> bool {
    matches!(
        state,
        GatewayCliTakeoverState::TakeoverApplied
            | GatewayCliTakeoverState::GatewayStopped
            | GatewayCliTakeoverState::OutdatedOrigin
            | GatewayCliTakeoverState::Drifted
            | GatewayCliTakeoverState::RestoreUnavailable
    )
}

fn is_agent_takeover(state: &AgentTakeoverState) -> bool {
    matches!(
        state,
        AgentTakeoverState::TakeoverApplied
            | AgentTakeoverState::GatewayStopped
            | AgentTakeoverState::OutdatedOrigin
            | AgentTakeoverState::Drifted
            | AgentTakeoverState::RestoreUnavailable
    )
}

const GATEWAY_CLI_TARGETS: &[(GatewayCliKey, &str)] = &[
    (GatewayCliKey::Claude, "Claude Code"),
    (GatewayCliKey::ClaudeDesktop, "Claude Desktop"),
    (GatewayCliKey::Codex, "Codex"),
    (GatewayCliKey::Grok, "Grok CLI"),
    (GatewayCliKey::Kimi, "Kimi"),
    (GatewayCliKey::Gemini, "Gemini CLI"),
    (GatewayCliKey::Antigravity, "Antigravity"),
    (GatewayCliKey::Workbuddy, "WorkBuddy Desktop"),
    (GatewayCliKey::Codebuddy, "CodeBuddy CLI"),
];

pub async fn list_persona_gateway_targets(
    app: &crate::host::AppHandle,
) -> Result<Vec<PersonaGatewayTarget>, String> {
    let manager = app.state::<PluginManagerState>();
    let gateway_state = app.state::<ProxyGatewayState>();
    let status: ProxyGatewayStatus = {
        let gateway_manager = gateway_state
            .manager
            .lock()
            .map_err(|_| "Proxy gateway manager lock poisoned".to_string())?;
        gateway_manager.status()
    };
    let paths = ProxyGatewayPaths::new(manager.paths().app_data_dir().to_path_buf());

    let mut states: HashMap<GatewayCliKey, GatewayCliTakeoverState> =
        cli_proxy::cli_takeover_statuses(manager.db(), &paths, &status)
            .await
            .into_iter()
            .map(|entry| (entry.cli_key, entry.state))
            .collect();
    if !states.contains_key(&GatewayCliKey::Antigravity) {
        let antigravity = cli_proxy::cli_takeover_status(
            manager.db(),
            &paths,
            GatewayCliKey::Antigravity,
            &status,
        )
        .await;
        states.insert(GatewayCliKey::Antigravity, antigravity.state);
    }

    let mut targets = Vec::new();
    for (cli_key, display_name) in GATEWAY_CLI_TARGETS {
        let taken_over = states
            .get(cli_key)
            .copied()
            .map(is_gateway_takeover)
            .unwrap_or(false);
        targets.push(PersonaGatewayTarget {
            key: cli_key.as_str().to_string(),
            display_name: display_name.to_string(),
            kind: "cli".to_string(),
            taken_over,
        });
    }

    let discovery = agent_rt::discovery_for_manager(&manager)?;
    let enabled = agent_rt::store::load_agent_enabled_map(manager.db())?;
    for agent in discovery.agents {
        let is_enabled = enabled.get(&agent.id).copied().unwrap_or(true);
        if !is_enabled {
            continue;
        }
        if matches!(agent.source, agent_rt::AgentSource::Builtin)
            && !agent_rt::store::is_builtin_agent_installed(manager.db(), &agent.id)?
        {
            continue;
        }
        let agent_status = cli_proxy::agent::agent_status(
            &paths,
            &agent,
            status.running,
            status.base_url.as_deref(),
        );
        targets.push(PersonaGatewayTarget {
            key: format!("agent:{}", agent.id),
            display_name: agent.name,
            kind: "agent".to_string(),
            taken_over: is_agent_takeover(&agent_status.state),
        });
    }

    targets.push(PersonaGatewayTarget {
        key: "plugin:model-router".to_string(),
        display_name: "Model Router".to_string(),
        kind: "plugin".to_string(),
        taken_over: status.running,
    });

    for channel in custom_channels::list_custom_channel_views(manager.db())? {
        if !channel.enabled {
            continue;
        }
        targets.push(PersonaGatewayTarget {
            key: format!("plugin:{}", channel.id),
            display_name: channel.name,
            kind: "plugin".to_string(),
            taken_over: status.running,
        });
    }

    // Plugin providers served by the Bun host. Only the already-cached rows are
    // read: listing targets must never start a stopped plugin host.
    let mut plugin_keys: HashSet<String> = targets
        .iter()
        .filter(|target| target.key.starts_with("plugin:"))
        .map(|target| target.key.clone())
        .collect();
    for row in manager.gateway().cached_provider_rows() {
        let key = format!("plugin:{}", row.id);
        if !plugin_keys.insert(key.clone()) {
            continue;
        }
        targets.push(PersonaGatewayTarget {
            key,
            display_name: row.name,
            kind: "plugin_provider".to_string(),
            taken_over: status.running,
        });
    }
    // Installed and enabled plugins declare their provider ids statically, so
    // they are still visible before the host has cached a listing.
    for plugin in crate::plugins::store::list_installed_plugins(manager.db())? {
        if !plugin.enabled {
            continue;
        }
        for provider_id in &plugin.providers {
            let provider_id = provider_id.trim();
            if provider_id.is_empty() {
                continue;
            }
            let key = format!("plugin:{provider_id}");
            if !plugin_keys.insert(key.clone()) {
                continue;
            }
            targets.push(PersonaGatewayTarget {
                key,
                display_name: provider_id.to_string(),
                kind: "plugin_provider".to_string(),
                taken_over: status.running,
            });
        }
    }

    Ok(targets)
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_list(
    manager: crate::host::State<'_, PluginManagerState>,
) -> Result<Vec<PersonaRecord>, String> {
    list_personas(manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_get(
    manager: crate::host::State<'_, PluginManagerState>,
    id: String,
) -> Result<Option<PersonaRecord>, String> {
    get_persona(manager.db(), &id)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_upsert(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    input: PersonaRecord,
    allow_overwrite: Option<bool>,
) -> Result<PersonaRecord, String> {
    // Hold the same lock as settings saves for the whole read-modify-sync
    // flow: a persona write must never race a stale settings snapshot.
    let _sync_guard = manager.personas().lock_sync().await;
    let saved = upsert_persona_with_options(manager.db(), input, allow_overwrite.unwrap_or(true))?;
    refresh_persona_runtime(&manager);
    let settings = get_persona_settings(manager.db())?;
    if settings.active_persona_id.as_deref() == Some(saved.id.as_str()) {
        sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
    }
    emit_persona_changed(&app);
    Ok(saved)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_delete(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    id: String,
) -> Result<(), String> {
    let _sync_guard = manager.personas().lock_sync().await;
    let previous_settings = get_persona_settings(manager.db())?;
    delete_persona(manager.db(), &id)?;
    refresh_persona_runtime(&manager);
    if previous_settings.active_persona_id.as_deref() == Some(id.as_str()) {
        // Deleting the active persona falls back to another one; mirror that
        // fallback into the synced CLI prompts.
        let settings = get_persona_settings(manager.db())?;
        sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
    }
    emit_persona_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_delete_batch(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    ids: Vec<String>,
) -> Result<usize, String> {
    let _sync_guard = manager.personas().lock_sync().await;
    let previous_settings = get_persona_settings(manager.db())?;
    let deleted_count = delete_personas(manager.db(), &ids)?;
    if deleted_count == 0 {
        return Ok(0);
    }
    refresh_persona_runtime(&manager);
    let settings = get_persona_settings(manager.db())?;
    if previous_settings.active_persona_id != settings.active_persona_id {
        // Deleting the active persona falls back once to a remaining one;
        // mirror that final fallback into the synced CLI prompts.
        sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
    }
    emit_persona_changed(&app);
    Ok(deleted_count)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_reorder(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    ids: Vec<String>,
) -> Result<Vec<PersonaRecord>, String> {
    let personas = reorder_personas(manager.db(), &ids)?;
    refresh_persona_runtime(&manager);
    emit_persona_changed(&app);
    Ok(personas)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_get_settings(
    manager: crate::host::State<'_, PluginManagerState>,
) -> Result<PersonaSettings, String> {
    get_persona_settings(manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_save_settings(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    settings: Value,
) -> Result<PersonaSettings, String> {
    save_settings_and_sync(&app, &manager, settings).await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_preview(
    manager: crate::host::State<'_, PluginManagerState>,
    input: PersonaPreviewInput,
) -> Result<PersonaPreviewResult, String> {
    let protocol = AiProtocol::from_api_format(&input.protocol)
        .ok_or_else(|| format!("Unknown protocol '{}'", input.protocol))?;
    let persona_id = input
        .persona_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let explicit_body = input
        .body
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let persona = match (persona_id, explicit_body) {
        (Some(id), _) => get_persona(manager.db(), id)?
            .map(|record| record.body)
            .filter(|body| !body.trim().is_empty())
            .ok_or_else(|| format!("Persona '{id}' not found"))?,
        (None, Some(body)) => strip_frontmatter(body),
        (None, None) => return Err("A personaId or body is required for the preview".to_string()),
    };

    let settings = get_persona_settings(manager.db())?;
    let mode = input
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PersonaMode::normalize)
        .unwrap_or(settings.default_mode);
    let append_position = input
        .append_position
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PersonaAppendPosition::normalize)
        .unwrap_or(settings.append_position);

    build_persona_preview(
        protocol,
        &input.sample_body,
        &persona,
        mode.as_str(),
        append_position.as_str(),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_detect_agent_purge() -> Result<AgentPurgeDetection, String> {
    detect_agent_purge_personas()
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_import(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    input: PersonaImportInput,
) -> Result<PersonaImportResult, String> {
    // Import writes personas and may persist the GitHub mirror; share the
    // settings lock so a concurrent save cannot interleave a stale snapshot.
    let _sync_guard = manager.personas().lock_sync().await;
    let overwrite = input.overwrite.unwrap_or(true);
    let result = match input.kind.trim().to_ascii_lowercase().as_str() {
        "markdown" => import_from_markdown(
            manager.db(),
            input.id,
            input.name,
            input.description,
            &input.raw_markdown,
            overwrite,
        )?,
        "local_dir" => import_from_local_dir(manager.db(), &input.dir_path, overwrite)?,
        "agent_purge" => {
            let detection = detect_agent_purge_personas()?;
            if !detection.exists {
                return Err(format!(
                    "The agent-purge persona directory was not found: {}",
                    detection.path
                ));
            }
            import_from_local_dir_with_source(
                manager.db(),
                &detection.path,
                overwrite,
                PERSONA_SOURCE_AGENT_PURGE,
            )?
        }
        "github" => {
            import_from_github(
                manager.inner(),
                &app,
                &input.source,
                overwrite,
                input.mirror.as_deref(),
                input.clear_mirror.unwrap_or(false),
            )
            .await?
        }
        other => return Err(format!("Unknown persona import kind '{other}'")),
    };

    refresh_persona_runtime(&manager);
    let settings = get_persona_settings(manager.db())?;
    if let Some(active_id) = settings.active_persona_id.as_deref() {
        let overwrote_active = result.imported.iter().any(|entry| entry.id == active_id);
        if overwrote_active {
            sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
        }
    }
    emit_persona_changed(&app);
    Ok(result)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_list_gateway_targets(
    app: crate::host::AppHandle,
) -> Result<Vec<PersonaGatewayTarget>, String> {
    list_persona_gateway_targets(&app).await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_persona_list_prompt_targets(
    app: crate::host::AppHandle,
) -> Result<Vec<super::types::PersonaPromptTarget>, String> {
    list_persona_prompt_targets(&app)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_persona_push_to_clis(
    app: crate::host::AppHandle,
    persona_id: String,
    cli_keys: Vec<String>,
) -> Result<Vec<PersonaPushCliResult>, String> {
    let manager = app.state::<PluginManagerState>();
    let _sync_guard = manager.personas().lock_sync().await;
    push_persona_to_clis(&app, &persona_id, &cli_keys).await
}
