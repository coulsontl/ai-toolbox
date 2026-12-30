//! Tauri commands for plugin CLI agents.
//!
//! All of these are registered through `plugins::invoke_handler` rather than
//! `lib.rs`'s root handler, for the Windows 1 MiB main-thread stack reason
//! documented in `tauri/src/plugins/AGENTS.md`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::SocketAddr;
use crate::host::Emitter;

use crate::coding::open_code::models_api::{
    run_connectivity_test_for_model, ConnectivityApiFormat, ConnectivityTestRequest,
};
use crate::coding::proxy_gateway::cli_proxy::agent as agent_proxy;
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::{self_loop, ProxyGatewayState};
use crate::plugins::agent_rt::store::{
    AgentModelDto, AgentModelRecord, AgentProviderDto, AgentProviderInput, AgentProviderRecord,
};
use crate::plugins::agent_rt::{self, store, AgentCliInfo, AgentLoadError, AgentManifest};
use crate::plugins::PluginManagerState;

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCliListDto {
    pub agents: Vec<AgentCliInfo>,
    pub errors: Vec<AgentLoadError>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderConnectivityResult {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub message: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderConnectivityInput {
    pub provider_id: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub api_format: Option<String>,
    pub model: Option<String>,
}

fn discover(manager: &PluginManagerState) -> Result<(Vec<AgentManifest>, Vec<AgentLoadError>), String> {
    // Idempotent upgrade of the pre-shared-scope Antigravity rows. Every agent
    // command funnels through here (provider, prompt, official-account and
    // takeover entries), so the first command after an upgrade migrates the
    // data before anything reads it.
    if let Err(error) = store::migrate_antigravity_shared_scopes(
        manager.db(),
        &ProxyGatewayPaths::new(manager.paths().app_data_dir().to_path_buf()),
    ) {
        log::warn!("failed to migrate Antigravity shared agent scopes: {error}");
    }
    let discovery = manager.agents().discover(manager.db(), manager.paths())?;
    Ok((discovery.agents, discovery.errors))
}

pub(crate) fn gateway_paths(manager: &PluginManagerState) -> ProxyGatewayPaths {
    ProxyGatewayPaths::new(manager.paths().app_data_dir().to_path_buf())
}

/// Every agent the user currently has active. Built-in agents must be both
/// installed and enabled; marketplace agents only need the enable switch,
/// because discovery already drops disabled plugin packages.
pub(crate) fn active_agents(manager: &PluginManagerState) -> Result<Vec<AgentManifest>, String> {
    let (agents, _errors) = discover(manager)?;
    let enabled = store::load_agent_enabled_map(manager.db())?;
    let mut active = Vec::new();
    for agent in agents {
        if !enabled.get(&agent.id).copied().unwrap_or(true) {
            continue;
        }
        let is_active = match agent.source {
            agent_rt::AgentSource::Builtin => {
                store::is_builtin_agent_installed(manager.db(), &agent.id)?
            }
            agent_rt::AgentSource::Plugin(_) => true,
        };
        if is_active {
            active.push(agent);
        }
    }
    Ok(active)
}

/// Active agents other than `agent` that share its takeover scope. Their
/// projection must be re-applied together with the caller's.
fn active_takeover_siblings(
    manager: &PluginManagerState,
    agent: &AgentManifest,
) -> Result<Vec<AgentManifest>, String> {
    Ok(active_agents(manager)?
        .into_iter()
        .filter(|sibling| {
            sibling.id != agent.id && sibling.takeover_scope() == agent.takeover_scope()
        })
        .collect())
}

/// Clear takeover state for `targets` while preserving shared scopes that a
/// still-active sibling owns.
///
/// `active` must already exclude the targets. Restoring a takeover fails
/// closed: a failure aborts the whole disable/uninstall instead of leaving an
/// orphaned gateway configuration with no restore record.
pub(crate) fn release_takeovers(
    db: &crate::db::SqliteDbState,
    paths: &ProxyGatewayPaths,
    targets: &[&AgentManifest],
    active: &[AgentManifest],
) -> Result<(), String> {
    for target in targets {
        if !active
            .iter()
            .any(|sibling| sibling.takeover_scope() == target.takeover_scope())
        {
            agent_proxy::restore_agent(paths, target)?;
        }
        if !active
            .iter()
            .any(|sibling| sibling.provider_scope() == target.provider_scope())
        {
            store::set_applied_agent_provider_in_scope(
                db,
                &target.provider_scope(),
                None,
            )?;
        }
    }
    Ok(())
}

/// Disable/uninstall preflight shared by the agent page and the plugin
/// manager: restore takeovers no active sibling still needs and clear applied
/// providers only when their whole provider scope is going away.
pub(crate) fn release_agents_before_disable(
    manager: &PluginManagerState,
    target_ids: &[String],
) -> Result<(), String> {
    let (agents, _errors) = discover(manager)?;
    let targets: Vec<&AgentManifest> = agents
        .iter()
        .filter(|agent| target_ids.contains(&agent.id))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    let active: Vec<AgentManifest> = active_agents(manager)?
        .into_iter()
        .filter(|agent| !target_ids.contains(&agent.id))
        .collect();
    release_takeovers(
        manager.db(),
        &gateway_paths(manager),
        &targets,
        &active,
    )
}

pub(crate) fn find_agent(
    manager: &PluginManagerState,
    agent_id: &str,
) -> Result<AgentManifest, String> {
    let (agents, errors) = discover(manager)?;
    agents
        .into_iter()
        .find(|agent| agent.id == agent_id)
        .ok_or_else(|| {
            let detail = errors
                .iter()
                .find(|error| error.source.ends_with(agent_id))
                .map(|error| format!(": {}", error.message))
                .unwrap_or_default();
            format!("Unknown agent CLI '{agent_id}'{detail}")
        })
}

/// Usage-only collectors have no CLI config target. Reject the interactive
/// provider/takeover entry points with a precise error instead of letting an
/// empty `files` list surface a misleading message.
pub(crate) fn require_cli_tab_agent(agent: &AgentManifest) -> Result<(), String> {
    if !agent.shows_cli_tab() {
        return Err(format!(
            "Agent '{}' is a usage-only plugin without a CLI config target",
            agent.id
        ));
    }
    Ok(())
}

fn gateway_origin(gateway_state: &ProxyGatewayState) -> Result<(bool, Option<String>), String> {
    let manager = gateway_state
        .manager
        .lock()
        .map_err(|_| "Proxy gateway manager lock poisoned".to_string())?;
    let status = manager.status();
    Ok((status.running, status.base_url))
}

fn emit_config_changed(app: &crate::host::AppHandle) {
    let _ = app.emit("config-changed", "window");
}

/// Whether `base_url` points at this app's plugin route
/// (`/plugin/<provider_id>/...`). Such providers only exist inside the gateway
/// bridge, so a direct projection would point the CLI at nothing.
fn base_url_targets_plugin_route(base_url: &str, gateway_addrs: &[SocketAddr]) -> bool {
    base_url_targets_plugin_route_with_root_compat(base_url, gateway_addrs, false)
}

/// Root-compat aware variant of [`base_url_targets_plugin_route`].
fn base_url_targets_plugin_route_with_root_compat(
    base_url: &str,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    if gateway_addrs.is_empty() {
        return self_loop::is_loopback_plugin_route_url_with_root_compat(
            base_url,
            root_compat_enabled,
        );
    }
    self_loop::extract_local_gateway_plugin_provider_id_with_root_compat(
        base_url,
        gateway_addrs,
        root_compat_enabled,
    )
    .is_some()
}

fn agent_gateway_addrs(
    manager: &PluginManagerState,
    gateway_state: &ProxyGatewayState,
) -> Vec<SocketAddr> {
    let active_status = gateway_state
        .manager
        .lock()
        .ok()
        .map(|manager| manager.status());
    let configured =
        crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(manager.db())
            .ok();
    self_loop::gateway_addrs_from_status_and_settings(
        active_status.as_ref(),
        configured.as_ref(),
    )
}

/// Map `provider.api_format` onto the wire protocol the agent's config writes.
/// A direct projection can only carry the provider's native protocol; anything
/// else needs the gateway's converter.
fn api_format_matches_gateway_protocol(api_format: &str, protocol: &str) -> bool {
    let expected = match protocol {
        "chat" => "openai_chat",
        "responses" => "openai_responses",
        "anthropic" => "anthropic",
        "gemini" => "gemini",
        _ => return false,
    };
    store::normalize_api_format(api_format).is_ok_and(|format| format == expected)
}

/// `meta.gatewayProfile.profileId` or `meta.providerType` names GitHub
/// Copilot, whose token exchange and fingerprint headers only exist inside the
/// gateway runtime.
fn meta_declares_github_copilot(meta: &Value) -> bool {
    let profile_id = meta
        .get("gatewayProfile")
        .or_else(|| meta.get("gateway_profile"))
        .and_then(|reference| {
            reference
                .get("profileId")
                .or_else(|| reference.get("profile_id"))
        })
        .and_then(Value::as_str)
        .map(str::trim);
    let provider_type = meta
        .get("providerType")
        .or_else(|| meta.get("provider_type"))
        .and_then(Value::as_str)
        .map(str::trim);
    [profile_id, provider_type]
        .into_iter()
        .flatten()
        .any(|value| value.eq_ignore_ascii_case("github_copilot"))
}

/// `meta.isFullUrl` / `meta.is_full_url` opts into RawURL forwarding, which the
/// direct projection cannot express.
fn meta_declares_full_url(meta: &Value) -> bool {
    ["isFullUrl", "is_full_url"]
        .iter()
        .any(|key| meta.get(*key).is_some_and(json_flag_truthy))
}

/// Same truthy coercion as the frontend `isGatewayConfigFlagEnabled`.
fn json_flag_truthy(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        Value::String(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        ),
        _ => false,
    }
}

/// The final URL path segment is a version token (`v` + ASCII digits) other
/// than `v1`.
///
/// The agent direct projection only strips `/v1`; any other suffix such as
/// `/api/v3` would become `/api/v3/v1/chat/completions` once the client
/// appends its protocol path. `v2ray` and a bare host (`http://v2`) are not
/// version tokens.
fn base_url_has_non_v1_version_segment(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url.trim()) else {
        return false;
    };
    let path = url.path().trim_end_matches('/');
    let last_segment = path.rsplit('/').next().unwrap_or_default();
    let Some(first) = last_segment.chars().next() else {
        return false;
    };
    if !matches!(first, 'v' | 'V') {
        return false;
    }
    let digits = &last_segment[1..];
    !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && !last_segment.eq_ignore_ascii_case("v1")
}

/// Whether applying `provider` must go through the local gateway instead of a
/// direct `projectDirect()` write.
///
/// - `gateway_only` packages only ever use the gateway.
/// - Plugin-backed providers only exist inside the gateway bridge.
/// - GitHub Copilot providers depend on gateway-only token exchange / headers.
/// - RawURL (`##`) and `isFullUrl` providers require full-URL forwarding.
/// - With a `chat` gateway protocol, a non-`v1` trailing version segment would
///   be duplicated by the client's `/v1/...` append against a direct
///   projection; the gateway's version dedup must handle it.
/// - A direct projection cannot translate protocols, so the provider's API
///   format must equal the protocol the package writes.
pub(crate) fn agent_provider_needs_gateway(
    agent: &AgentManifest,
    provider: &AgentProviderRecord,
    gateway_addrs: &[SocketAddr],
) -> bool {
    agent_provider_needs_gateway_with_root_compat(agent, provider, gateway_addrs, false)
}

/// Root-compat aware variant of [`agent_provider_needs_gateway`].
pub(crate) fn agent_provider_needs_gateway_with_root_compat(
    agent: &AgentManifest,
    provider: &AgentProviderRecord,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    if agent.providers.mode == "gateway_only" {
        return true;
    }
    let meta = provider.meta.as_ref();
    let meta_has_plugin = meta.is_some_and(|meta| {
        ["pluginProvider", "plugin_provider"].iter().any(|key| {
            meta.get(*key)
                .is_some_and(|value| !value.is_null())
        })
    });
    if meta_has_plugin
        || provider
            .plugin_provider_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        || base_url_targets_plugin_route_with_root_compat(
            &provider.base_url,
            gateway_addrs,
            root_compat_enabled,
        )
    {
        return true;
    }
    if meta.is_some_and(|meta| meta_declares_github_copilot(meta) || meta_declares_full_url(meta))
        || provider.base_url.trim().ends_with("##")
    {
        return true;
    }
    if agent.gateway.protocol == "chat"
        && base_url_has_non_v1_version_segment(&provider.base_url)
    {
        return true;
    }
    !api_format_matches_gateway_protocol(&provider.api_format, &agent.gateway.protocol)
}

/// The `models` array handed to `connect()` / `projectDirect()`. This is the
/// real provider catalog, not a hard-coded empty list.
pub(crate) fn provider_models_json(provider: &AgentProviderRecord) -> Vec<Value> {
    provider
        .models
        .iter()
        .map(|model| {
            serde_json::json!({
                "id": model.id,
                "name": model.name,
                "maxContextTokens": model.max_context_tokens,
                "maxOutputTokens": model.max_output_tokens,
                "supportsImages": model.supports_images,
                "supportsThinking": model.supports_thinking,
                "extra": model.extra,
            })
        })
        .collect()
}

/// Non-sensitive connection fields passed to gateway projections. The upstream
/// API key is deliberately never included.
pub(crate) fn provider_connection_json(provider: &AgentProviderRecord) -> Value {
    serde_json::json!({
        "id": provider.id,
        "name": provider.name,
        "baseUrl": provider.base_url,
        "apiFormat": provider.api_format,
        "defaultModel": provider.default_model,
    })
}

/// Connection fields for a direct projection.
///
/// Built-in packages ship with the app and are the only ones allowed to
/// receive the upstream API key: their `projectDirect()` writes it into a
/// first-party config. Third-party packages keep the existing no-key policy.
pub(crate) fn provider_connection_json_for_direct(
    agent: &AgentManifest,
    provider: &AgentProviderRecord,
) -> Value {
    let mut json = provider_connection_json(provider);
    if agent.source == agent_rt::AgentSource::Builtin {
        json["apiKey"] = Value::String(provider.api_key.clone());
    }
    json
}

/// Gateway mode is required when the package routes through it, when the
/// provider only exists inside the bridge, or while the active takeover is
/// already gateway-routed. Direct mode is otherwise safe to keep.
fn default_use_gateway(needs_gateway: bool, current: Option<bool>) -> bool {
    needs_gateway || current == Some(true)
}

fn effective_provider_model(provider: &AgentProviderRecord) -> Result<String, String> {
    let model = effective_default_model(&provider.default_model, &provider.models);
    if model.is_empty() {
        return Err("Add at least one model to this provider".to_string());
    }
    Ok(model)
}

/// Apply one provider in the requested mode. Gateway mode needs the running
/// gateway origin; direct mode never does.
///
/// Every still-active sibling sharing the caller's takeover scope is projected
/// too, so a shared manifest stays consistent (for example applying from the
/// Antigravity CLI page must refresh the desktop app's legacy settings file).
fn engage_provider(
    manager: &PluginManagerState,
    paths: &ProxyGatewayPaths,
    agent: &AgentManifest,
    provider: &AgentProviderRecord,
    use_gateway: bool,
    gateway_origin: Option<&str>,
    model: &str,
    gateway_addrs: &[SocketAddr],
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    let models = if use_gateway {
        store::gateway_provider_models_json(manager.db(), provider, Some(manager), gateway_addrs)?
    } else {
        provider_models_json(provider)
    };
    let provider_json = if use_gateway {
        provider_connection_json(provider)
    } else {
        provider_connection_json_for_direct(agent, provider)
    };
    let siblings = active_takeover_siblings(manager, agent)?;
    agent_proxy::engage_shared_agents(
        paths,
        agent,
        &siblings,
        use_gateway,
        gateway_origin,
        model,
        &models,
        Some(&provider_json),
    )
}

/// Result of the atomic provider save used by the agent provider page.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProviderSaveResult {
    pub provider: AgentProviderDto,
    /// Present only when the save forced a re-takeover.
    pub status: Option<agent_proxy::AgentTakeoverStatus>,
    pub reengaged: bool,
}

/// The model the CLI configuration points at: the explicit default model,
/// otherwise the first catalog entry.
fn effective_default_model(default_model: &str, models: &[AgentModelRecord]) -> String {
    let default_model = default_model.trim();
    if !default_model.is_empty() {
        return default_model.to_string();
    }
    models
        .iter()
        .find_map(|model| {
            let id = model.id.trim();
            (!id.is_empty()).then(|| id.to_string())
        })
        .unwrap_or_default()
}

/// The effective default model `store::update_agent_provider` will persist for
/// this input. Mirrors `AgentProviderInput::normalized` without touching the
/// database, so the re-takeover decision can be made before any write.
fn effective_input_default_model(input: &AgentProviderInput) -> String {
    let default_model = input.default_model.trim();
    if !default_model.is_empty() {
        return default_model.to_string();
    }
    input
        .models
        .iter()
        .find_map(|model| {
            let id = model.id.trim();
            (!id.is_empty()).then(|| id.to_string())
        })
        .unwrap_or_default()
}

/// The normalized thinking configuration of `default_model` in an input
/// payload. Missing models compare as thinking-off defaults, matching what a
/// gateway catalog would publish for a default id with no model entry.
fn input_default_model_thinking(
    input: &AgentProviderInput,
    default_model: &str,
) -> (bool, Vec<String>, Option<String>) {
    let default_model = default_model.trim();
    input
        .models
        .iter()
        .find_map(|model| {
            (model.id.trim() == default_model).then(|| {
                store::normalize_model_thinking(
                    model.supports_thinking,
                    model.reasoning_efforts.iter(),
                    model.default_effort.as_deref(),
                )
            })
        })
        .unwrap_or((false, Vec::new(), None))
}

/// The normalized thinking configuration of `default_model` in the stored
/// model list.
fn record_default_model_thinking(
    models: &[AgentModelRecord],
    default_model: &str,
) -> (bool, Vec<String>, Option<String>) {
    let default_model = default_model.trim();
    models
        .iter()
        .find_map(|model| {
            (model.id.trim() == default_model).then(|| {
                store::normalize_model_thinking(
                    model.supports_thinking,
                    model.reasoning_efforts.iter(),
                    model.default_effort.as_deref(),
                )
            })
        })
        .unwrap_or((false, Vec::new(), None))
}

/// Compare the stored model catalog with the catalog `input` would persist,
/// using the same normalization as `store::update_agent_provider_in_scope`
/// (blank ids dropped, blank names default to the id, thinking fields
/// normalized).
fn input_models_equal(existing: &[AgentModelRecord], input: &[AgentModelDto]) -> bool {
    let next: Vec<Value> = input
        .iter()
        .filter_map(|model| {
            let id = model.id.trim();
            (!id.is_empty()).then(|| {
                let (supports_thinking, reasoning_efforts, default_effort) =
                    store::normalize_model_thinking(
                        model.supports_thinking,
                        model.reasoning_efforts.iter(),
                        model.default_effort.as_deref(),
                    );
                serde_json::json!({
                    "id": id,
                    "name": if model.name.trim().is_empty() { id } else { model.name.trim() },
                    "max_context_tokens": model.max_context_tokens,
                    "max_output_tokens": model.max_output_tokens,
                    "supports_images": model.supports_images,
                    "supports_thinking": supports_thinking,
                    "reasoning_efforts": reasoning_efforts,
                    "default_effort": default_effort,
                    "extra": model.extra,
                })
            })
        })
        .collect();
    let current: Vec<Value> = existing
        .iter()
        .map(|model| {
            let (supports_thinking, reasoning_efforts, default_effort) =
                store::normalize_model_thinking(
                    model.supports_thinking,
                    model.reasoning_efforts.iter(),
                    model.default_effort.as_deref(),
                );
            serde_json::json!({
                "id": model.id,
                "name": model.name,
                "max_context_tokens": model.max_context_tokens,
                "max_output_tokens": model.max_output_tokens,
                "supports_images": model.supports_images,
                "supports_thinking": supports_thinking,
                "reasoning_efforts": reasoning_efforts,
                "default_effort": default_effort,
                "extra": model.extra,
            })
        })
        .collect();
    next == current
}

/// Create or update an agent provider and keep the takeover consistent with
/// the saved model.
///
/// - A new provider is persisted as-is.
/// - An un-applied provider, or one whose CLI is not taken over, is only
///   written to the database.
/// - A gateway takeover only embeds the default model, so a save that keeps
///   the effective default model unchanged is database-only, even when the
///   gateway is stopped. This is what makes editing notes / adding
///   non-default models safe while the gateway is down.
/// - A direct takeover embeds the whole connection, so changing
///   `default_model` / `base_url` / `api_key` / `api_format` / `models`
///   re-runs the direct projection (no gateway needed). A save that turns the
///   provider into one that needs the gateway switches it back to proxy mode.
/// - Every re-takeover runs `restore -> update DB -> engage`, with every
///   precondition checked before touching the database or disk, so a failure
///   can never break a takeover that was working.
pub(crate) fn save_agent_provider_internal(
    manager: &PluginManagerState,
    gateway_state: &ProxyGatewayState,
    agent_id: &str,
    provider_id: Option<&str>,
    input: &AgentProviderInput,
) -> Result<AgentProviderSaveResult, String> {
    let agent = find_agent(manager, agent_id)?;
    let scope = agent.provider_scope();
    let gateway_addrs = agent_gateway_addrs(manager, gateway_state);
    let Some(provider_id) = provider_id else {
        let record = store::create_agent_provider_in_scope(manager.db(), &scope, input)?;
        return Ok(AgentProviderSaveResult {
            provider: AgentProviderDto::from(&record),
            status: None,
            reengaged: false,
        });
    };
    let existing = store::get_agent_provider_in_scope(manager.db(), &scope, provider_id)?
        .ok_or_else(|| "Provider not found".to_string())?;
    let old_model = effective_default_model(&existing.default_model, &existing.models);
    let new_model = effective_input_default_model(input);
    // Predict the stored record without touching the database, so every
    // precondition is checked before anything is written.
    let predicted = AgentProviderRecord {
        base_url: input.base_url.trim().trim_end_matches('/').to_string(),
        api_format: store::normalize_api_format(&input.api_format)?,
        plugin_provider_id: existing.plugin_provider_id.clone(),
        meta: input.meta.clone().or_else(|| existing.meta.clone()),
        ..AgentProviderRecord::default()
    };
    let next_needs_gateway = agent_provider_needs_gateway_with_root_compat(
        &agent,
        &predicted,
        &gateway_addrs,
        crate::plugins::store::get_model_router_root_compat(manager.db()),
    );
    let (running, origin) = gateway_origin(gateway_state)?;
    let status = existing.is_applied.then(|| {
        agent_proxy::agent_status(
            &gateway_paths(manager),
            &agent,
            running,
            origin.as_deref(),
        )
    });
    let taken_over = status
        .as_ref()
        .is_some_and(|status| status.state != agent_proxy::AgentTakeoverState::NotTakenOver);
    let was_direct = status.as_ref().is_some_and(|status| status.direct);
    // What matters differs by mode. A gateway takeover embeds only the
    // gateway endpoint and the default model, so note/model edits that keep the
    // default model stay database-only. A direct projection writes the whole
    // connection (endpoint, key, wire format) and the inline model list, so any
    // of those changes must re-take over.
    let model_changed = old_model != new_model;
    // A gateway takeover writes the default model id (and, for agents with
    // effort variants, the default variant) into the CLI config. Switching the
    // default model's thinking configuration must update that file even when
    // the model id itself is unchanged.
    let gateway_default_thinking_changed = old_model == new_model
        && record_default_model_thinking(&existing.models, &old_model)
            != input_default_model_thinking(input, &new_model);
    let api_key_changed = {
        let next_key = input.api_key.trim();
        !next_key.is_empty() && next_key != existing.api_key.trim()
    };
    let direct_connection_changed = model_changed
        || predicted.base_url != existing.base_url.trim_end_matches('/')
        || api_key_changed
        || predicted.api_format != existing.api_format
        || !input_models_equal(&existing.models, &input.models);
    let needs_reengage = taken_over
        && if was_direct {
            next_needs_gateway || direct_connection_changed
        } else {
            model_changed || gateway_default_thinking_changed
        };
    if !existing.is_applied || !needs_reengage {
        let record = store::update_agent_provider_in_scope(manager.db(), &scope, provider_id, input)?;
        let _ = gateway_state.clear_provider_cache();
        return Ok(AgentProviderSaveResult {
            provider: AgentProviderDto::from(&record),
            status: None,
            reengaged: false,
        });
    }

    // A direct provider that now needs transcoding switches back to gateway
    // mode; a gateway takeover stays on the gateway.
    let use_gateway = if was_direct { next_needs_gateway } else { true };

    // Fail closed before mutating anything: a restore that cannot be followed
    // by an engage would leave the CLI pointing at a dead endpoint.
    if use_gateway && !running {
        return Err(
            "Start the proxy gateway before changing the applied provider's default model"
                .to_string(),
        );
    }
    if use_gateway {
        let _ = origin
            .as_deref()
            .ok_or_else(|| "The gateway has no address yet".to_string())?;
    }
    if new_model.is_empty() {
        return Err("Add at least one model to this provider".to_string());
    }
    if !status
        .as_ref()
        .is_some_and(|status| status.can_restore_direct)
    {
        return Err(
            "Cannot change the applied provider because the original config backup is unavailable; restore direct mode first"
                .to_string(),
        );
    }

    let paths = gateway_paths(manager);
    agent_proxy::restore_agent(&paths, &agent)?;
    let record =
        match store::update_agent_provider_in_scope(manager.db(), &scope, provider_id, input) {
            Ok(record) => record,
            Err(error) => {
                // Put the previous takeover back; the database still describes it.
                let _ = engage_provider(
                    manager,
                    &paths,
                    &agent,
                    &existing,
                    !was_direct,
                    origin.as_deref(),
                    &old_model,
                    &gateway_addrs,
                );
                return Err(error);
            }
        };
    let mut next_status = match engage_provider(
        manager,
        &paths,
        &agent,
        &record,
        use_gateway,
        origin.as_deref(),
        &new_model,
        &gateway_addrs,
    ) {
        Ok(status) => status,
        Err(error) => {
            let _ = store::set_applied_agent_provider_in_scope(manager.db(), &scope, None);
            return Err(error);
        }
    };
    next_status.gateway_running = running;
    let _ = gateway_state.clear_provider_cache();
    Ok(AgentProviderSaveResult {
        provider: AgentProviderDto::from(&record),
        status: Some(next_status),
        reengaged: true,
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_agents_list(
    manager: crate::host::State<'_, PluginManagerState>,
) -> Result<AgentCliListDto, String> {
    let (agents, errors) = discover(&manager)?;
    crate::coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(&manager);
    let enabled = store::load_agent_enabled_map(manager.db())?;
    let mut infos = Vec::with_capacity(agents.len());
    for agent in &agents {
        let info = AgentCliInfo::from_manifest(
            agent,
            enabled.get(&agent.id).copied().unwrap_or(true),
        );
        infos.push(info.with_official_account_index(
            store::official_account_index_for_scope(manager.db(), &agent.provider_scope())?,
        ));
    }
    Ok(AgentCliListDto {
        agents: infos,
        errors,
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_agents_set_enabled(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    enabled: bool,
) -> Result<AgentCliInfo, String> {
    let agent = find_agent(&manager, &agent_id)?;
    if !enabled {
        // Never leave an orphaned takeover behind a hidden sidebar entry, but
        // keep the shared takeover/provider state while an active sibling
        // (Antigravity App vs CLI) still uses it.
        release_agents_before_disable(&manager, &[agent.id.clone()])?;
    }
    store::set_agent_enabled(manager.db(), &agent.id, enabled)?;
    crate::coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(&manager);
    let _ = app.emit("config-changed", "window");
    let _ = app.emit(
        "plugins-changed",
        serde_json::json!({ "id": format!("agent:{}", agent.id) }),
    );
    let index =
        store::official_account_index_for_scope(manager.db(), &agent.provider_scope())?;
    Ok(AgentCliInfo::from_manifest(&agent, enabled).with_official_account_index(index))
}

/// Install a built-in agent from the plugin market. Installing also enables
/// it, so the top-level tab and the installed list appear immediately.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_agents_install(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<AgentCliInfo, String> {
    let agent = find_agent(&manager, &agent_id)?;
    if agent.source != agent_rt::AgentSource::Builtin {
        return Err(
            "Only built-in agents can be installed this way; install the plugin package instead"
                .to_string(),
        );
    }
    store::set_builtin_agent_installed(manager.db(), &agent.id, true)?;
    store::set_agent_enabled(manager.db(), &agent.id, true)?;
    crate::coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(&manager);
    let _ = app.emit("config-changed", "window");
    let _ = app.emit(
        "plugins-changed",
        serde_json::json!({ "id": format!("agent:{}", agent.id) }),
    );
    let index =
        store::official_account_index_for_scope(manager.db(), &agent.provider_scope())?;
    Ok(AgentCliInfo::from_manifest(&agent, true).with_official_account_index(index))
}

/// Uninstall a built-in agent. It returns to the market's uninstalled state,
/// its tab disappears, but its providers, accounts and configuration stay on
/// disk so reinstalling resumes where the user left off.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_agents_uninstall(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    if agent.source != agent_rt::AgentSource::Builtin {
        return Err(
            "Only built-in agents can be uninstalled this way; uninstall the plugin package instead"
                .to_string(),
        );
    }
    // Never leave an orphaned takeover behind a hidden tab; a still-active
    // sibling keeps the shared takeover/provider state.
    release_agents_before_disable(&manager, &[agent.id.clone()])?;
    store::set_builtin_agent_installed(manager.db(), &agent.id, false)?;
    store::set_agent_enabled(manager.db(), &agent.id, false)?;
    crate::coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(&manager);
    let _ = app.emit("config-changed", "window");
    let _ = app.emit(
        "plugins-changed",
        serde_json::json!({ "id": format!("agent:{}", agent.id) }),
    );
    Ok(())
}

/// Persist where the official-account card sits inside the provider list.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_agents_set_official_account_index(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    index: i64,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    // App and CLI agents share a provider scope: write the one shared key and
    // notify the other page immediately.
    store::set_official_account_index_for_scope(
        manager.db(),
        &agent.provider_scope(),
        index,
    )?;
    let _ = app.emit("config-changed", "window");
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_providers_list(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentProviderDto>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    Ok(
        store::list_agent_providers_in_scope(manager.db(), &agent.provider_scope())?
            .iter()
            .map(AgentProviderDto::from)
            .collect(),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_provider_create(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    input: AgentProviderInput,
) -> Result<AgentProviderDto, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let record = store::create_agent_provider_in_scope(
        manager.db(),
        &agent.provider_scope(),
        &input,
    )?;
    Ok(AgentProviderDto::from(&record))
}

/// Atomic save used by the agent provider page. `providerId: None` creates a
/// row; otherwise the existing row is updated. Returns the take-over status
/// only when the save re-engaged the CLI.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_provider_save(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
    provider_id: Option<String>,
    input: AgentProviderInput,
) -> Result<AgentProviderSaveResult, String> {
    let result = save_agent_provider_internal(
        &manager,
        &gateway_state,
        &agent_id,
        provider_id.as_deref(),
        &input,
    )?;
    emit_config_changed(&app);
    Ok(result)
}

/// Legacy update command kept for older frontends. It shares the atomic save
/// path (including the re-takeover rules) but only returns the provider DTO.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_provider_update(
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
    provider_id: String,
    input: AgentProviderInput,
) -> Result<AgentProviderDto, String> {
    Ok(save_agent_provider_internal(
        &manager,
        &gateway_state,
        &agent_id,
        Some(&provider_id),
        &input,
    )?
    .provider)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_provider_delete(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
    provider_id: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    let scope = agent.provider_scope();
    if let Some(provider) =
        store::get_agent_provider_in_scope(manager.db(), &scope, &provider_id)?
    {
        if provider.is_applied {
            agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
        }
    }
    store::delete_agent_provider_in_scope(manager.db(), &scope, &provider_id)?;
    // Deleting the applied row leaves no applied provider; the scope helper
    // above already cleared it when it was applied, but a manual cleanup makes
    // the invariant explicit for records written by older builds.
    if store::applied_agent_provider_in_scope(manager.db(), &scope)?.is_none() {
        let _ = store::set_applied_agent_provider_in_scope(manager.db(), &scope, None)?;
    }
    let _ = gateway_state.clear_provider_cache();
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_provider_set_disabled(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
    provider_id: String,
    disabled: bool,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    let scope = agent.provider_scope();
    if disabled {
        if let Some(provider) =
            store::get_agent_provider_in_scope(manager.db(), &scope, &provider_id)?
        {
            if provider.is_applied {
                agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
                store::set_applied_agent_provider_in_scope(manager.db(), &scope, None)?;
            }
        }
    }
    store::set_agent_provider_disabled_in_scope(
        manager.db(),
        &scope,
        &provider_id,
        disabled,
    )?;
    let _ = gateway_state.clear_provider_cache();
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_providers_reorder(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    ordered_ids: Vec<String>,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    store::reorder_agent_providers_in_scope(
        manager.db(),
        &agent.provider_scope(),
        &ordered_ids,
    )?;
    emit_config_changed(&app);
    Ok(())
}

/// Core apply path shared by the Tauri command and the tray menu. It keeps the
/// current routing mode: direct stays direct, gateway stays gateway.
pub(crate) fn apply_agent_provider_internal(
    manager: &PluginManagerState,
    gateway_state: &ProxyGatewayState,
    agent: &AgentManifest,
    provider_id: &str,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    apply_agent_provider_internal_with_mode(
        manager,
        gateway_state,
        agent,
        provider_id,
        None,
    )
}

/// Apply one provider, optionally forcing direct (`Some(false)`) or gateway
/// (`Some(true)`) routing. `None` keeps the current takeover mode, defaulting
/// to direct only when the provider can be written without the gateway.
pub(crate) fn apply_agent_provider_internal_with_mode(
    manager: &PluginManagerState,
    gateway_state: &ProxyGatewayState,
    agent: &AgentManifest,
    provider_id: &str,
    use_gateway: Option<bool>,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    if agent.providers.mode == "multi_catalog" {
        return Err(
            "This agent writes every provider into one catalog; single-provider apply is not supported"
                .to_string(),
        );
    }
    if !store::is_agent_enabled(manager.db(), &agent.id)? {
        return Err(format!("Agent CLI '{}' is disabled", agent.id));
    }
    let scope = agent.provider_scope();
    let provider = store::get_agent_provider_in_scope(manager.db(), &scope, provider_id)?
        .ok_or_else(|| "Provider not found".to_string())?;
    if provider.is_disabled {
        return Err("This provider is disabled".to_string());
    }
    let gateway_addrs = agent_gateway_addrs(manager, gateway_state);
    let needs_gateway = agent_provider_needs_gateway_with_root_compat(
        agent,
        &provider,
        &gateway_addrs,
        crate::plugins::store::get_model_router_root_compat(manager.db()),
    );
    if use_gateway == Some(false) && needs_gateway {
        return Err(
            "This provider must be applied through the proxy gateway (plugin-backed or requires protocol conversion); start the gateway and apply it there"
                .to_string(),
        );
    }
    let paths = gateway_paths(manager);
    let should_use_gateway = use_gateway.unwrap_or_else(|| {
        default_use_gateway(
            needs_gateway,
            agent_proxy::takeover_uses_gateway(&paths, agent.takeover_scope()),
        )
    });
    let (running, origin) = gateway_origin(gateway_state)?;
    if should_use_gateway {
        if !running {
            return Err("Start the proxy gateway before taking over an agent".to_string());
        }
        origin
            .as_deref()
            .ok_or_else(|| "The gateway has no address yet".to_string())?;
    }
    let model = effective_provider_model(&provider)?;
    let mut status = engage_provider(
        manager,
        &paths,
        agent,
        &provider,
        should_use_gateway,
        origin.as_deref(),
        &model,
        &gateway_addrs,
    )?;
    status.gateway_running = running;
    store::set_applied_agent_provider_in_scope(manager.db(), &scope, Some(provider_id))?;
    let _ = gateway_state.clear_provider_cache();
    Ok(status)
}

/// `useGateway: false` forces a direct projection; omitted keeps the current
/// mode (gateway when the provider needs it or the takeover is gateway-routed,
/// direct otherwise).
#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_provider_apply(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
    provider_id: String,
    use_gateway: Option<bool>,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    require_cli_tab_agent(&agent)?;
    let status = apply_agent_provider_internal_with_mode(
        &manager,
        &gateway_state,
        &agent,
        &provider_id,
        use_gateway,
    )?;
    emit_config_changed(&app);
    Ok(status)
}

/// The preview must work while the gateway is stopped. Fall back to the
/// persisted listen address instead of a hard-coded default, so a custom port
/// is reflected in the preview.
fn preview_gateway_origin(
    manager: &PluginManagerState,
    gateway_state: &ProxyGatewayState,
) -> Result<String, String> {
    let (_, origin) = gateway_origin(gateway_state)?;
    if let Some(origin) = origin {
        return Ok(origin);
    }
    let settings =
        crate::coding::proxy_gateway::settings::load_settings_from_sqlite_state(manager.db())?;
    Ok(
        crate::coding::proxy_gateway::listen::format_listen_base_url(
            &settings.listen_host,
            settings.listen_port,
        ),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_preview_config(
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
) -> Result<Vec<agent_proxy::AgentConfigPreview>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    require_cli_tab_agent(&agent)?;
    let gateway_addrs = agent_gateway_addrs(&manager, &gateway_state);
    let mut use_gateway = false;
    let applied_input = match store::applied_agent_provider_in_scope(
        manager.db(),
        &agent.provider_scope(),
    )? {
        Some(provider) => {
            // Preview the mode the CLI is actually in; without a takeover the
            // provider's compatibility decides what applying would do.
            use_gateway = agent_proxy::takeover_uses_gateway(
                &gateway_paths(&manager),
                agent.takeover_scope(),
            )
            .unwrap_or_else(|| {
                agent_provider_needs_gateway_with_root_compat(
                    &agent,
                    &provider,
                    &gateway_addrs,
                    crate::plugins::store::get_model_router_root_compat(manager.db()),
                )
            });
            let model = if provider.default_model.trim().is_empty() {
                provider
                    .models
                    .first()
                    .map(|model| model.id.clone())
                    .unwrap_or_default()
            } else {
                provider.default_model.clone()
            };
            let origin = preview_gateway_origin(&manager, &gateway_state)?;
            let models = if use_gateway {
                store::gateway_provider_models_json(
                    manager.db(),
                    &provider,
                    Some(manager.inner()),
                    &gateway_addrs,
                )?
            } else {
                provider_models_json(&provider)
            };
            let provider_json = if use_gateway {
                provider_connection_json(&provider)
            } else {
                provider_connection_json_for_direct(&agent, &provider)
            };
            Some((origin, model, models, Some(provider_json)))
        }
        None => None,
    };
    agent_proxy::preview_agent_config(
        &agent,
        applied_input.as_ref().map(|(origin, model, models, provider)| {
            (
                origin.as_str(),
                model.as_str(),
                models.as_slice(),
                provider.as_ref(),
            )
        }),
        use_gateway,
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_official_accounts_status(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<agent_rt::AgentOfficialAccountsStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    agent_rt::official_accounts_status(&agent)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_common_config_get(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<agent_proxy::AgentCommonConfig, String> {
    let agent = find_agent(&manager, &agent_id)?;
    require_cli_tab_agent(&agent)?;
    if !agent.capabilities.common_config {
        return Err("This agent does not support common config editing".to_string());
    }
    agent_proxy::read_common_config(&gateway_paths(&manager), &agent)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_common_config_save(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    value: Value,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    require_cli_tab_agent(&agent)?;
    if !agent.capabilities.common_config {
        return Err("This agent does not support common config editing".to_string());
    }
    agent_proxy::save_common_config(&gateway_paths(&manager), &agent, &value)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_restore_direct(
    app: crate::host::AppHandle,
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let mut status = agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
    // `restore_agent` does not know the gateway state; fill the informational
    // field so the page does not briefly disable proxy actions after a restore.
    let (running, _) = gateway_origin(&gateway_state)?;
    status.gateway_running = running;
    store::set_applied_agent_provider_in_scope(manager.db(), &agent.provider_scope(), None)?;
    let _ = gateway_state.clear_provider_cache();
    emit_config_changed(&app);
    Ok(status)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_takeover_status(
    manager: crate::host::State<'_, PluginManagerState>,
    gateway_state: crate::host::State<'_, ProxyGatewayState>,
    agent_id: String,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let (running, origin) = gateway_origin(&gateway_state)?;
    Ok(agent_proxy::agent_status(
        &gateway_paths(&manager),
        &agent,
        running,
        origin.as_deref(),
    ))
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_diagnose(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<Value>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    agent_proxy::diagnose_agent(&agent)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_list_models(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentModelDto>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    Ok(
        store::catalog_models_in_scope(
            manager.db(),
            &agent.provider_scope(),
            agent.ui.supports_failover,
        )?
        .iter()
        .map(AgentModelDto::from)
        .collect(),
    )
}

impl From<&AgentModelRecord> for AgentModelDto {
    fn from(record: &AgentModelRecord) -> Self {
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            max_context_tokens: record.max_context_tokens,
            max_output_tokens: record.max_output_tokens,
            supports_images: record.supports_images,
            supports_thinking: record.supports_thinking,
            reasoning_efforts: record.reasoning_efforts.clone(),
            default_effort: record.default_effort.clone(),
            extra: record.extra.clone(),
        }
    }
}

/// Map an agent provider's wire format onto the shared connectivity engine.
/// The engine picks URL, auth and request shape from this enum, so agent
/// providers go through exactly the same probe path as native CLI providers.
fn connectivity_api_format(api_format: &str) -> (ConnectivityApiFormat, &'static str) {
    match api_format {
        "anthropic" => (
            ConnectivityApiFormat::AnthropicMessages,
            "@ai-sdk/anthropic",
        ),
        "gemini" => (ConnectivityApiFormat::GeminiNative, "@ai-sdk/google"),
        "openai_responses" => (ConnectivityApiFormat::OpenaiResponses, "@ai-sdk/openai"),
        _ => (
            ConnectivityApiFormat::OpenaiChat,
            "@ai-sdk/openai-compatible",
        ),
    }
}

/// Flatten `meta.customHeaders` `set` rows into the header map the shared
/// connectivity engine accepts. Other ops need a base header map the probe
/// does not have, so they are skipped.
fn connectivity_custom_headers(meta: Option<&Value>) -> Option<Value> {
    let meta = meta?;
    let items = meta
        .get("customHeaders")
        .or_else(|| meta.get("custom_headers"))?
        .as_array()?;
    let mut headers = serde_json::Map::new();
    for item in items {
        let op = item.get("op").and_then(Value::as_str).unwrap_or("set");
        if op != "set" {
            continue;
        }
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let Some(value) = item.get("value").and_then(Value::as_str) else {
            continue;
        };
        headers.insert(name.to_string(), Value::String(value.to_string()));
    }
    (!headers.is_empty()).then(|| Value::Object(headers))
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_cli_test_connectivity(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
    input: AgentProviderConnectivityInput,
) -> Result<AgentProviderConnectivityResult, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let (base_url, api_key, api_format, model, meta) =
        if let Some(provider_id) = input.provider_id.as_deref() {
            let provider = store::get_agent_provider_in_scope(
                manager.db(),
                &agent.provider_scope(),
                provider_id,
            )?
            .ok_or_else(|| "Provider not found".to_string())?;
            let model = input
                .model
                .clone()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| {
                    let default_model = provider.default_model.trim();
                    if default_model.is_empty() {
                        provider
                            .models
                            .first()
                            .map(|model| model.id.clone())
                            .unwrap_or_default()
                    } else {
                        default_model.to_string()
                    }
                });
            (
                provider.base_url,
                provider.api_key,
                provider.api_format,
                model,
                provider.meta,
            )
        } else {
            (
                input.base_url.clone().unwrap_or_default(),
                input.api_key.clone().unwrap_or_default(),
                input
                    .api_format
                    .clone()
                    .unwrap_or_else(|| store::DEFAULT_AGENT_API_FORMAT.to_string()),
                input.model.clone().unwrap_or_default(),
                None,
            )
        };
    if base_url.trim().is_empty() || model.trim().is_empty() {
        return Err("Base URL and model are required".to_string());
    }
    let base_url = base_url.trim().trim_end_matches('/');
    let (connectivity_format, npm) = connectivity_api_format(&api_format);
    let request = ConnectivityTestRequest {
        npm: npm.to_string(),
        api_format: Some(connectivity_format),
        provider_id: None,
        base_url: base_url.to_string(),
        custom_path: None,
        api_key: Some(api_key),
        reasoning_effort: None,
        headers: connectivity_custom_headers(meta.as_ref()),
        prompt: "ping".to_string(),
        temperature: None,
        max_tokens: Some(1),
        max_output_tokens: Some(16),
        stream: Some(false),
        body: None,
        model_ids: vec![model.clone()],
        timeout_secs: Some(30),
        config_value_mode: None,
        vision_probe: false,
    };
    let client = crate::http_client::client_with_timeout(manager.db(), 30).await?;
    let result = run_connectivity_test_for_model(&client, &request, &model).await;
    let message = result.error_message.clone().unwrap_or_else(|| {
        serde_json::to_string(&result.response_body.clone().unwrap_or(Value::Null))
            .unwrap_or_default()
    });
    Ok(AgentProviderConnectivityResult {
        ok: result.status == "success",
        status_code: result.status_code,
        latency_ms: result.total_ms.or(result.first_byte_ms).unwrap_or(0),
        message: message.chars().take(300).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;

    fn provider_input(default_model: &str, models: &[&str]) -> AgentProviderInput {
        AgentProviderInput {
            name: "Provider".to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: "key".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: default_model.to_string(),
            models: models
                .iter()
                .map(|id| AgentModelDto {
                    id: id.to_string(),
                    ..AgentModelDto::default()
                })
                .collect(),
            notes: None,
            meta: None,
        }
    }

    #[test]
    fn antigravity_app_and_cli_share_provider_rows_and_applied_state() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));

        let app = find_agent(&manager, "antigravity_app").unwrap();
        let cli = find_agent(&manager, "antigravity_cli").unwrap();
        assert_eq!(app.provider_scope(), "agent:antigravity");
        assert_eq!(app.provider_scope(), cli.provider_scope());
        assert_eq!(app.takeover_scope(), cli.takeover_scope());
        assert_eq!(app.official_account_scope(), cli.official_account_scope());

        let created = store::create_agent_provider_in_scope(
            manager.db(),
            &app.provider_scope(),
            &provider_input("", &["m1"]),
        )
        .unwrap();
        let from_cli = store::list_agent_providers_in_scope(
            manager.db(),
            &cli.provider_scope(),
        )
        .unwrap();
        assert_eq!(from_cli.len(), 1);
        assert_eq!(from_cli[0].id, created.id);

        store::set_applied_agent_provider_in_scope(
            manager.db(),
            &app.provider_scope(),
            Some(&created.id),
        )
        .unwrap();
        let from_cli = store::list_agent_providers_in_scope(
            manager.db(),
            &cli.provider_scope(),
        )
        .unwrap();
        assert!(from_cli[0].is_applied);
    }

    #[test]
    fn antigravity_app_and_cli_share_one_official_account_index_record() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));

        let app = find_agent(&manager, "antigravity_app").unwrap();
        let cli = find_agent(&manager, "antigravity_cli").unwrap();

        // The set command receives either agent id, resolves its provider
        // scope, and writes the shared key.
        store::set_official_account_index_for_scope(
            manager.db(),
            &app.provider_scope(),
            2,
        )
        .unwrap();

        assert_eq!(
            store::official_account_index_for_scope(manager.db(), &cli.provider_scope()).unwrap(),
            2
        );
        let records = manager
            .db()
            .with_conn(|conn| {
                crate::db::helpers::db_list(
                    conn,
                    crate::db::schema::DbTable::PluginEntity(crate::db::schema::PluginEntityKind::AgentCli),
                    None,
                )
            })
            .unwrap();
        assert_eq!(records.len(), 1, "the index must be stored only once");
        assert_eq!(records[0]["id"], "scope:agent:antigravity");
    }

    fn test_agent_manifest(
        home: &std::path::Path,
        id: &str,
        takeover_scope: &str,
        provider_scope: &str,
    ) -> AgentManifest {
        let root = home.join(format!("package-{id}"));
        std::fs::create_dir_all(&root).unwrap();
        let entry = root.join("agent.js");
        std::fs::write(&entry, "export const agent = {}").unwrap();
        agent_rt::manifest_from_agent_value(
            &root,
            &entry,
            &serde_json::json!({
                "id": id,
                "name": id,
                "config": "~/.demo/config.json",
                "storage": {
                    "takeoverScope": takeover_scope,
                    "providerScope": provider_scope,
                }
            }),
            home,
            agent_rt::AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap()
    }

    fn write_test_manifest(
        paths: &ProxyGatewayPaths,
        home: &std::path::Path,
        scope: &str,
        agent_id: &str,
    ) {
        use agent_proxy::{AgentProxyFileRecord, AgentProxyManifest};
        let manifest = AgentProxyManifest {
            schema_version: 1,
            managed_by: "ai-toolbox-agent-cli".to_string(),
            agent_id: agent_id.to_string(),
            agent_name: agent_id.to_string(),
            enabled: true,
            base_origin: "http://127.0.0.1:3425".to_string(),
            model: "m".to_string(),
            usage_group: None,
            supports_failover: false,
            takeover_scope: Some(scope.to_string()),
            provider_scope: Some(format!("agent:{agent_id}")),
            direct: false,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            files: vec![AgentProxyFileRecord {
                id: "main".to_string(),
                format: "json".to_string(),
                path: home.join(".demo/config.json").to_string_lossy().to_string(),
                existed: false,
                backup_rel_path: "backups/main.bak".to_string(),
                backup_sha256: None,
                backup_size: None,
                managed_fields: Vec::new(),
                deleted_fields: Vec::new(),
                expected: Default::default(),
                created: true,
            }],
        };
        let directory = paths.agent_cli_dir(scope);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn disabling_a_shared_agent_keeps_state_while_a_sibling_is_active() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        let target = test_agent_manifest(&home, "demo_app", "demo", "agent:demo");
        let sibling = test_agent_manifest(&home, "demo_cli", "demo", "agent:demo");
        write_test_manifest(&paths, &home, "demo", "demo_app");

        let provider = store::create_agent_provider_in_scope(
            &db,
            &target.provider_scope(),
            &provider_input("", &["m"]),
        )
        .unwrap();
        store::set_applied_agent_provider_in_scope(
            &db,
            &target.provider_scope(),
            Some(&provider.id),
        )
        .unwrap();
        let manifest_file = paths.agent_cli_dir("demo").join("manifest.json");

        // A still-active sibling shares both scopes: nothing may be released.
        release_takeovers(&db, &paths, &[&target], std::slice::from_ref(&sibling)).unwrap();
        assert!(manifest_file.is_file(), "sibling takeover must survive");
        assert_eq!(
            store::applied_agent_provider_in_scope(&db, &target.provider_scope())
                .unwrap()
                .map(|provider| provider.id),
            Some(provider.id.clone())
        );

        // The last sibling leaves: the shared takeover and applied row go away.
        release_takeovers(&db, &paths, &[&target], &[]).unwrap();
        assert!(!manifest_file.exists(), "last sibling must restore");
        assert!(
            store::applied_agent_provider_in_scope(&db, &target.provider_scope())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn disabling_clears_applied_state_but_keeps_a_shared_takeover_sibling() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));

        let target = test_agent_manifest(&home, "demo_app", "demo", "agent:demo");
        // Same takeover scope, different provider scope.
        let sibling = test_agent_manifest(&home, "demo_cli", "demo", "agent:demo_cli");
        write_test_manifest(&paths, &home, "demo", "demo_app");
        let provider = store::create_agent_provider_in_scope(
            &db,
            &target.provider_scope(),
            &provider_input("", &["m"]),
        )
        .unwrap();
        store::set_applied_agent_provider_in_scope(
            &db,
            &target.provider_scope(),
            Some(&provider.id),
        )
        .unwrap();

        release_takeovers(&db, &paths, &[&target], std::slice::from_ref(&sibling)).unwrap();
        assert!(paths.agent_cli_dir("demo").join("manifest.json").is_file());
        assert!(
            store::applied_agent_provider_in_scope(&db, &target.provider_scope())
                .unwrap()
                .is_none(),
            "an orphaned provider scope must be cleared"
        );
    }

    #[test]
    fn effective_default_model_prefers_the_explicit_value() {
        assert_eq!(
            effective_input_default_model(&provider_input("explicit", &["m1"])),
            "explicit"
        );
        assert_eq!(
            effective_input_default_model(&provider_input("", &["m1", "m2"])),
            "m1"
        );
        assert_eq!(
            effective_input_default_model(&provider_input("  ", &[" "])),
            ""
        );

        let record = store::AgentProviderRecord {
            default_model: String::new(),
            models: vec![AgentModelRecord {
                id: "m".to_string(),
                ..AgentModelRecord::default()
            }],
            ..store::AgentProviderRecord::default()
        };
        assert_eq!(
            effective_default_model(&record.default_model, &record.models),
            "m"
        );
    }

    /// An un-applied provider is a pure database edit: it must not need a
    /// running gateway, and it must never trigger a re-takeover.
    #[test]
    fn updating_an_unapplied_provider_does_not_require_the_gateway() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));
        let gateway_state = ProxyGatewayState::default();

        let created = save_agent_provider_internal(
            &manager,
            &gateway_state,
            "antigravity_app",
            None,
            &provider_input("", &["m1"]),
        )
        .expect("create agent provider");
        assert!(!created.reengaged);
        assert!(created.status.is_none());

        let mut update = provider_input("", &["m1"]);
        update.notes = Some("edited while the gateway is stopped".to_string());
        let saved = save_agent_provider_internal(
            &manager,
            &gateway_state,
            "antigravity_app",
            Some(&created.provider.id),
            &update,
        )
        .expect("update unapplied provider");
        assert!(!saved.reengaged);
        assert!(saved.status.is_none());
        assert_eq!(saved.provider.notes, "edited while the gateway is stopped");
    }

    fn provider_record(base_url: &str, api_format: &str) -> AgentProviderRecord {
        AgentProviderRecord {
            base_url: base_url.to_string(),
            api_format: api_format.to_string(),
            ..AgentProviderRecord::default()
        }
    }

    #[test]
    fn provider_gateway_requirement_follows_mode_source_and_protocol() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));
        let antigravity = find_agent(&manager, "antigravity_app").unwrap();
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        assert_eq!(antigravity.providers.mode, "single_active");
        assert_eq!(antigravity.gateway.protocol, "chat");

        // Only the package's own protocol can be written directly.
        assert!(!agent_provider_needs_gateway(
            &antigravity,
            &provider_record("https://api.example.com/v1", "openai_chat"),
            &addrs,
        ));
        for format in ["openai_responses", "anthropic", "gemini"] {
            assert!(
                agent_provider_needs_gateway(
                    &antigravity,
                    &provider_record("https://api.example.com", format),
                    &addrs,
                ),
                "{format} requires protocol conversion"
            );
        }

        // Plugin-backed providers only exist inside the gateway bridge, both
        // through the metadata marker and through a local `/plugin/` endpoint.
        let plugin_meta = AgentProviderRecord {
            meta: Some(serde_json::json!({
                "pluginProvider": { "providerId": "p", "pluginSpec": "demo" }
            })),
            ..provider_record("https://api.example.com/v1", "openai_chat")
        };
        assert!(agent_provider_needs_gateway(&antigravity, &plugin_meta, &addrs));
        let plugin_meta_snake = AgentProviderRecord {
            meta: Some(serde_json::json!({
                "plugin_provider": { "provider_id": "p", "plugin_spec": "demo" }
            })),
            ..provider_record("https://api.example.com/v1", "openai_chat")
        };
        assert!(agent_provider_needs_gateway(
            &antigravity,
            &plugin_meta_snake,
            &addrs
        ));
        assert!(agent_provider_needs_gateway(
            &antigravity,
            &provider_record("http://127.0.0.1:37123/plugin/demo/v1", "openai_chat"),
            &addrs,
        ));

        // Remote `/plugin/` URLs are never this gateway's plugin route.
        for remote in [
            "http://192.0.2.10:37123/plugin/model-router",
            "http://192.0.2.10:37123/plugin/demo/v1",
        ] {
            let remote_record = provider_record(remote, "openai_chat");
            assert!(
                !agent_provider_needs_gateway(&antigravity, &remote_record, &addrs),
                "{remote} must not be treated as a local plugin route"
            );
            assert!(
                !agent_provider_needs_gateway(&antigravity, &remote_record, &[]),
                "{remote} must not match the loopback fallback either"
            );
        }
        // Same host on a different port is not this gateway while the real
        // addresses are known.
        assert!(!agent_provider_needs_gateway(
            &antigravity,
            &provider_record("http://127.0.0.1:47123/plugin/model-router", "openai_chat"),
            &addrs,
        ));
        // Without known gateway addresses only loopback routes are assumed.
        assert!(agent_provider_needs_gateway(
            &antigravity,
            &provider_record("http://127.0.0.1:3425/plugin/demo/v1", "openai_chat"),
            &[],
        ));
        assert!(base_url_targets_plugin_route(
            "http://127.0.0.1:37123/plugin/model-router",
            &addrs
        ));
        assert!(!base_url_targets_plugin_route(
            "http://192.0.2.10:37123/plugin/model-router",
            &addrs
        ));

        // `gateway_only` packages always route through the gateway.
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut gateway_only = test_agent_manifest(&home, "demo", "demo", "agent:demo");
        gateway_only.providers.mode = "gateway_only".to_string();
        assert!(agent_provider_needs_gateway(
            &gateway_only,
            &provider_record("https://api.example.com/v1", "openai_chat"),
            &addrs,
        ));
    }

    #[test]
    fn provider_gateway_requirement_covers_copilot_raw_url_and_non_v1_version_segments() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));
        let antigravity = find_agent(&manager, "antigravity_app").unwrap();
        assert_eq!(antigravity.providers.mode, "single_active");
        assert_eq!(antigravity.gateway.protocol, "chat");
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];

        // GitHub Copilot depends on gateway-only token exchange and headers,
        // whether selected through a profile reference or a legacy provider type.
        for meta in [
            serde_json::json!({
                "gatewayProfile": {
                    "tool": "codex",
                    "profileId": "github_copilot",
                    "endpointId": "openai_chat"
                }
            }),
            serde_json::json!({
                "gateway_profile": {
                    "tool": "codex",
                    "profile_id": " GitHub_Copilot ",
                    "endpoint_id": "openai_chat"
                }
            }),
            serde_json::json!({ "providerType": "GitHub_Copilot" }),
            serde_json::json!({ "provider_type": " github_copilot " }),
        ] {
            let record = AgentProviderRecord {
                meta: Some(meta),
                ..provider_record("https://api.githubcopilot.com", "openai_chat")
            };
            assert!(
                agent_provider_needs_gateway(&antigravity, &record, &addrs),
                "github_copilot must route through the gateway"
            );
        }

        // Non-v1 version segments would be duplicated by the client's `/v1`
        // append against a direct projection.
        for base_url in [
            "https://open.bigmodel.cn/api/coding/paas/v4",
            "https://ark.cn-beijing.volces.com/api/v3",
            "https://example.com/V2",
        ] {
            let record = provider_record(base_url, "openai_chat");
            assert!(
                agent_provider_needs_gateway(&antigravity, &record, &addrs),
                "{base_url} must route through the gateway"
            );
        }

        // `/v1` stays direct; `/v2ray` and a bare host are not version tokens.
        for base_url in [
            "https://api.example.com/v1",
            "https://api.example.com/v1/",
            "https://api.example.com/v2ray",
            "http://v2",
        ] {
            let record = provider_record(base_url, "openai_chat");
            assert!(
                !agent_provider_needs_gateway(&antigravity, &record, &addrs),
                "{base_url} must stay direct"
            );
        }

        // Full-URL providers cannot be expressed by the direct projection.
        for (base_url, meta) in [
            ("https://example.com/v1/chat/completions##", None),
            (
                "https://example.com/v1/chat/completions",
                Some(serde_json::json!({ "isFullUrl": true })),
            ),
            (
                "https://example.com/v1/chat/completions",
                Some(serde_json::json!({ "is_full_url": true })),
            ),
        ] {
            let record = AgentProviderRecord {
                meta,
                ..provider_record(base_url, "openai_chat")
            };
            assert!(
                agent_provider_needs_gateway(&antigravity, &record, &addrs),
                "{base_url} must route through the gateway"
            );
        }
    }

    #[test]
    fn direct_connection_exposes_the_api_key_only_to_builtin_packages() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut agent = test_agent_manifest(&home, "demo", "demo", "agent:demo");
        let provider = AgentProviderRecord {
            base_url: "https://api.example.com/v1".to_string(),
            api_key: "sk-secret".to_string(),
            ..AgentProviderRecord::default()
        };

        // Gateway projections never see the key.
        assert!(provider_connection_json(&provider).get("apiKey").is_none());
        assert_eq!(
            provider_connection_json_for_direct(&agent, &provider)["apiKey"],
            "sk-secret"
        );

        // Third-party packages keep the no-key policy.
        agent.source = agent_rt::AgentSource::Plugin("demo-plugin".to_string());
        assert!(provider_connection_json_for_direct(&agent, &provider)
            .get("apiKey")
            .is_none());
    }

    #[test]
    fn forcing_direct_rejects_providers_that_need_the_gateway() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));
        let gateway_state = ProxyGatewayState::default();
        let agent = find_agent(&manager, "antigravity_app").unwrap();
        let scope = agent.provider_scope();

        for format in ["anthropic", "openai_responses", "gemini"] {
            let mut input = provider_input("m1", &["m1"]);
            input.api_format = format.to_string();
            let provider = store::create_agent_provider_in_scope(manager.db(), &scope, &input)
                .unwrap();
            let error = apply_agent_provider_internal_with_mode(
                &manager,
                &gateway_state,
                &agent,
                &provider.id,
                Some(false),
            )
            .unwrap_err();
            assert!(error.contains("proxy gateway"), "{format}: {error}");
        }

        let plugin_provider = AgentProviderRecord {
            meta: Some(serde_json::json!({
                "pluginProvider": { "providerId": "p", "pluginSpec": "demo" }
            })),
            ..AgentProviderRecord::default()
        };
        let mut input = provider_input("m1", &["m1"]);
        input.meta = plugin_provider.meta.clone();
        let provider =
            store::create_agent_provider_in_scope(manager.db(), &scope, &input).unwrap();
        let error = apply_agent_provider_internal_with_mode(
            &manager,
            &gateway_state,
            &agent,
            &provider.id,
            Some(false),
        )
        .unwrap_err();
        assert!(error.contains("proxy gateway"), "{error}");
    }

    #[test]
    fn input_models_equal_tracks_normalized_thinking_fields() {
        let existing = vec![AgentModelRecord {
            id: "m1".to_string(),
            name: "M1".to_string(),
            supports_thinking: true,
            reasoning_efforts: vec!["low".to_string(), "high".to_string()],
            default_effort: Some("high".to_string()),
            ..Default::default()
        }];
        let mut input = provider_input("m1", &["m1"]);
        input.models[0].name = "M1".to_string();
        input.models[0].reasoning_efforts =
            vec!["HIGH".to_string(), " low ".to_string(), "bogus".to_string()];
        input.models[0].default_effort = Some("HIGH".to_string());
        // supportsThinking is false in the DTO, but non-empty efforts imply it.
        assert!(input_models_equal(&existing, &input.models));

        input.models[0].reasoning_efforts = vec!["low".to_string()];
        assert!(!input_models_equal(&existing, &input.models));

        input.models[0].reasoning_efforts =
            vec!["low".to_string(), "high".to_string()];
        input.models[0].default_effort = Some("low".to_string());
        assert!(!input_models_equal(&existing, &input.models));

        // Thinking-off drops the default effort during normalization.
        let thinking_off_existing = vec![AgentModelRecord {
            id: "m1".to_string(),
            name: "M1".to_string(),
            supports_thinking: false,
            ..Default::default()
        }];
        let mut thinking_off_input = provider_input("m1", &["m1"]);
        thinking_off_input.models[0].name = "M1".to_string();
        thinking_off_input.models[0].supports_thinking = false;
        thinking_off_input.models[0].default_effort = Some("high".to_string());
        assert!(input_models_equal(
            &thinking_off_existing,
            &thinking_off_input.models
        ));
    }

    #[test]
    fn default_model_thinking_change_detects_gateway_variant_updates() {
        let mut input = provider_input("m1", &["m1"]);
        input.models[0].supports_thinking = true;
        input.models[0].reasoning_efforts =
            vec!["low".to_string(), "high".to_string()];
        input.models[0].default_effort = Some("high".to_string());
        let input_thinking = input_default_model_thinking(&input, "m1");
        assert_eq!(
            input_thinking,
            (
                true,
                vec!["low".to_string(), "high".to_string()],
                Some("high".to_string())
            )
        );

        let existing_same = vec![AgentModelRecord {
            id: "m1".to_string(),
            name: "m1".to_string(),
            supports_thinking: true,
            reasoning_efforts: vec!["low".to_string(), "high".to_string()],
            default_effort: Some("high".to_string()),
            ..Default::default()
        }];
        assert_eq!(
            record_default_model_thinking(&existing_same, "m1"),
            input_thinking
        );

        let existing_before = vec![AgentModelRecord {
            id: "m1".to_string(),
            name: "m1".to_string(),
            supports_thinking: true,
            ..Default::default()
        }];
        assert_ne!(
            record_default_model_thinking(&existing_before, "m1"),
            input_thinking
        );
        assert_eq!(
            record_default_model_thinking(&existing_before, "missing"),
            (false, Vec::new(), None)
        );
    }

    #[test]
    fn root_compat_makes_local_short_root_urls_require_the_gateway() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = crate::plugins::PluginManager::new(db, temp.path().join("app-data"));
        let antigravity = find_agent(&manager, "antigravity_app").unwrap();
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];

        for url in [
            "http://127.0.0.1:37123",
            "http://127.0.0.1:37123/v1",
            "http://127.0.0.1:37123/v1beta",
        ] {
            let provider = provider_record(url, "openai_chat");
            assert!(
                !agent_provider_needs_gateway(&antigravity, &provider, &addrs),
                "{url}"
            );
            assert!(
                agent_provider_needs_gateway_with_root_compat(
                    &antigravity,
                    &provider,
                    &addrs,
                    true
                ),
                "{url}"
            );
            assert!(
                base_url_targets_plugin_route_with_root_compat(url, &addrs, true),
                "{url}"
            );
        }

        for rejected in [
            "http://127.0.0.1:37123/openai/v1",
            "http://127.0.0.1:37123/anthropic",
            "http://127.0.0.1:37123/mcp",
            "http://127.0.0.1:37123/v1/chat/completions",
        ] {
            let provider = provider_record(rejected, "openai_chat");
            assert!(
                !agent_provider_needs_gateway_with_root_compat(
                    &antigravity,
                    &provider,
                    &addrs,
                    true
                ),
                "{rejected}"
            );
            assert!(
                !base_url_targets_plugin_route_with_root_compat(rejected, &addrs, true),
                "{rejected}"
            );
        }

        assert!(base_url_targets_plugin_route_with_root_compat(
            "http://localhost:47123/v1beta",
            &[],
            true
        ));
        assert!(!base_url_targets_plugin_route_with_root_compat(
            "http://localhost:47123/v1beta",
            &[],
            false
        ));
    }
}
