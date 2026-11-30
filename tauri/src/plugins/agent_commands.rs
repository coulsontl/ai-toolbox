//! Tauri commands for plugin CLI agents.
//!
//! All of these are registered through `plugins::invoke_handler` rather than
//! `lib.rs`'s root handler, for the Windows 1 MiB main-thread stack reason
//! documented in `tauri/src/plugins/AGENTS.md`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::Emitter;

use crate::coding::proxy_gateway::cli_proxy::agent as agent_proxy;
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::plugins::agent_rt::store::{
    AgentModelDto, AgentModelRecord, AgentProviderDto, AgentProviderInput,
};
use crate::plugins::agent_rt::{self, store, AgentCliInfo, AgentLoadError, AgentManifest};
use crate::plugins::{store as plugin_store, PluginManagerState};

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
    let plugins = plugin_store::list_installed_plugins(manager.db())?;
    let home = agent_rt::home_dir()?;
    let discovery = agent_rt::discover_all(manager.paths(), &home, &plugins);
    Ok((discovery.agents, discovery.errors))
}

fn gateway_paths(manager: &PluginManagerState) -> ProxyGatewayPaths {
    ProxyGatewayPaths::new(manager.paths().app_data_dir().to_path_buf())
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

fn gateway_origin(gateway_state: &ProxyGatewayState) -> Result<(bool, Option<String>), String> {
    let manager = gateway_state
        .manager
        .lock()
        .map_err(|_| "Proxy gateway manager lock poisoned".to_string())?;
    let status = manager.status();
    Ok((status.running, status.base_url))
}

#[tauri::command]
pub fn plugins_agents_list(
    manager: tauri::State<'_, PluginManagerState>,
) -> Result<AgentCliListDto, String> {
    let (agents, errors) = discover(&manager)?;
    let enabled = store::load_agent_enabled_map(manager.db())?;
    let mut infos = Vec::with_capacity(agents.len());
    for agent in &agents {
        let info = AgentCliInfo::from_manifest(
            agent,
            enabled.get(&agent.id).copied().unwrap_or(true),
        );
        infos.push(info.with_official_account_index(store::official_account_index(
            manager.db(),
            &agent.id,
        )?));
    }
    Ok(AgentCliListDto {
        agents: infos,
        errors,
    })
}

#[tauri::command]
pub fn plugins_agents_set_enabled(
    app: tauri::AppHandle,
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    enabled: bool,
) -> Result<AgentCliInfo, String> {
    let agent = find_agent(&manager, &agent_id)?;
    if !enabled {
        // Never leave an orphaned takeover behind a hidden sidebar entry.
        let _ = agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
        store::set_applied_agent_provider(manager.db(), &agent.id, None)?;
    }
    store::set_agent_enabled(manager.db(), &agent.id, enabled)?;
    let _ = app.emit("config-changed", "window");
    let index = store::official_account_index(manager.db(), &agent.id)?;
    Ok(AgentCliInfo::from_manifest(&agent, enabled).with_official_account_index(index))
}

/// Install a built-in agent from the plugin market. Installing also enables
/// it, so the top-level tab and the installed list appear immediately.
#[tauri::command]
pub fn plugins_agents_install(
    app: tauri::AppHandle,
    manager: tauri::State<'_, PluginManagerState>,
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
    let _ = app.emit("config-changed", "window");
    let index = store::official_account_index(manager.db(), &agent.id)?;
    Ok(AgentCliInfo::from_manifest(&agent, true).with_official_account_index(index))
}

/// Uninstall a built-in agent. It returns to the market's uninstalled state,
/// its tab disappears, but its providers, accounts and configuration stay on
/// disk so reinstalling resumes where the user left off.
#[tauri::command]
pub fn plugins_agents_uninstall(
    app: tauri::AppHandle,
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    if agent.source != agent_rt::AgentSource::Builtin {
        return Err(
            "Only built-in agents can be uninstalled this way; uninstall the plugin package instead"
                .to_string(),
        );
    }
    // Never leave an orphaned takeover behind a hidden tab.
    let _ = agent_proxy::restore_agent(&gateway_paths(&manager), &agent);
    store::set_applied_agent_provider(manager.db(), &agent.id, None)?;
    store::set_builtin_agent_installed(manager.db(), &agent.id, false)?;
    store::set_agent_enabled(manager.db(), &agent.id, false)?;
    let _ = app.emit("config-changed", "window");
    Ok(())
}

/// Persist where the official-account card sits inside the provider list.
#[tauri::command]
pub fn plugins_agents_set_official_account_index(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    index: i64,
) -> Result<(), String> {
    find_agent(&manager, &agent_id)?;
    store::set_agent_official_account_index(manager.db(), &agent_id, index)
}

#[tauri::command]
pub fn plugins_cli_providers_list(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentProviderDto>, String> {
    find_agent(&manager, &agent_id)?;
    Ok(store::list_agent_providers(manager.db(), &agent_id)?
        .iter()
        .map(AgentProviderDto::from)
        .collect())
}

#[tauri::command]
pub fn plugins_cli_provider_create(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    input: AgentProviderInput,
) -> Result<AgentProviderDto, String> {
    find_agent(&manager, &agent_id)?;
    let record = store::create_agent_provider(manager.db(), &agent_id, &input)?;
    Ok(AgentProviderDto::from(&record))
}

#[tauri::command]
pub fn plugins_cli_provider_update(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    provider_id: String,
    input: AgentProviderInput,
) -> Result<AgentProviderDto, String> {
    find_agent(&manager, &agent_id)?;
    let record = store::update_agent_provider(manager.db(), &agent_id, &provider_id, &input)?;
    Ok(AgentProviderDto::from(&record))
}

#[tauri::command]
pub fn plugins_cli_provider_delete(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    provider_id: String,
) -> Result<(), String> {
    find_agent(&manager, &agent_id)?;
    if let Some(provider) = store::get_agent_provider(manager.db(), &agent_id, &provider_id)? {
        if provider.is_applied {
            let agent = find_agent(&manager, &agent_id)?;
            agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
        }
    }
    store::delete_agent_provider(manager.db(), &agent_id, &provider_id)?;
    // Deleting the applied row leaves no applied provider; the scope helper
    // above already cleared it when it was applied, but a manual cleanup makes
    // the invariant explicit for records written by older builds.
    if store::applied_agent_provider(manager.db(), &agent_id)?.is_none() {
        let _ = store::set_applied_agent_provider(manager.db(), &agent_id, None)?;
    }
    Ok(())
}

#[tauri::command]
pub fn plugins_cli_provider_set_disabled(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    provider_id: String,
    disabled: bool,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    if disabled {
        if let Some(provider) = store::get_agent_provider(manager.db(), &agent_id, &provider_id)? {
            if provider.is_applied {
                agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
                store::set_applied_agent_provider(manager.db(), &agent_id, None)?;
            }
        }
    }
    store::set_agent_provider_disabled(manager.db(), &agent_id, &provider_id, disabled)
}

#[tauri::command]
pub fn plugins_cli_providers_reorder(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    ordered_ids: Vec<String>,
) -> Result<(), String> {
    find_agent(&manager, &agent_id)?;
    store::reorder_agent_providers(manager.db(), &agent_id, &ordered_ids)
}

#[tauri::command]
pub fn plugins_cli_provider_apply(
    manager: tauri::State<'_, PluginManagerState>,
    gateway_state: tauri::State<'_, ProxyGatewayState>,
    agent_id: String,
    provider_id: String,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let provider = store::get_agent_provider(manager.db(), &agent_id, &provider_id)?
        .ok_or_else(|| "Provider not found".to_string())?;
    if provider.is_disabled {
        return Err("This provider is disabled".to_string());
    }
    let (running, origin) = gateway_origin(&gateway_state)?;
    if !running {
        return Err("Start the proxy gateway before taking over an agent".to_string());
    }
    let origin = origin.ok_or_else(|| "The gateway has no address yet".to_string())?;
    let model = if provider.default_model.trim().is_empty() {
        provider
            .models
            .first()
            .map(|model| model.id.clone())
            .ok_or_else(|| "Add at least one model to this provider".to_string())?
    } else {
        provider.default_model.clone()
    };
    let status = agent_proxy::engage_agent(&gateway_paths(&manager), &agent, &origin, &model)?;
    store::set_applied_agent_provider(manager.db(), &agent_id, Some(&provider_id))?;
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

#[tauri::command]
pub fn plugins_cli_preview_config(
    manager: tauri::State<'_, PluginManagerState>,
    gateway_state: tauri::State<'_, ProxyGatewayState>,
    agent_id: String,
) -> Result<Vec<agent_proxy::AgentConfigPreview>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let applied_input = match store::applied_agent_provider(manager.db(), &agent_id)? {
        Some(provider) => {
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
            Some((origin, model))
        }
        None => None,
    };
    agent_proxy::preview_agent_config(
        &agent,
        applied_input
            .as_ref()
            .map(|(origin, model)| (origin.as_str(), model.as_str())),
    )
}

#[tauri::command]
pub fn plugins_cli_official_accounts_status(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<agent_rt::AgentOfficialAccountsStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    agent_rt::official_accounts_status(&agent)
}

#[tauri::command]
pub fn plugins_cli_common_config_get(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<agent_proxy::AgentCommonConfig, String> {
    let agent = find_agent(&manager, &agent_id)?;
    if !agent.capabilities.common_config {
        return Err("This agent does not support common config editing".to_string());
    }
    agent_proxy::read_common_config(&gateway_paths(&manager), &agent)
}

#[tauri::command]
pub fn plugins_cli_common_config_save(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    value: Value,
) -> Result<(), String> {
    let agent = find_agent(&manager, &agent_id)?;
    if !agent.capabilities.common_config {
        return Err("This agent does not support common config editing".to_string());
    }
    agent_proxy::save_common_config(&gateway_paths(&manager), &agent, &value)
}

#[tauri::command]
pub fn plugins_cli_restore_direct(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<agent_proxy::AgentTakeoverStatus, String> {
    let agent = find_agent(&manager, &agent_id)?;
    let status = agent_proxy::restore_agent(&gateway_paths(&manager), &agent)?;
    store::set_applied_agent_provider(manager.db(), &agent_id, None)?;
    Ok(status)
}

#[tauri::command]
pub fn plugins_cli_takeover_status(
    manager: tauri::State<'_, PluginManagerState>,
    gateway_state: tauri::State<'_, ProxyGatewayState>,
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

#[tauri::command]
pub fn plugins_cli_diagnose(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<Value>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    agent_proxy::diagnose_agent(&agent)
}

#[tauri::command]
pub fn plugins_cli_list_models(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentModelDto>, String> {
    let agent = find_agent(&manager, &agent_id)?;
    Ok(store::catalog_models(manager.db(), &agent_id, agent.ui.supports_failover)?
        .iter()
        .map(AgentModelDto::from)
        .collect())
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
        }
    }
}

#[tauri::command]
pub async fn plugins_cli_fetch_models(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    provider_id: String,
) -> Result<Vec<AgentModelDto>, String> {
    find_agent(&manager, &agent_id)?;
    let provider = store::get_agent_provider(manager.db(), &agent_id, &provider_id)?
        .ok_or_else(|| "Provider not found".to_string())?;
    let client = crate::http_client::client_with_timeout(manager.db(), 20).await?;
    let url = format!("{}/models", provider.base_url.trim_end_matches('/'));
    let request = match provider.api_format.as_str() {
        "anthropic" => client
            .get(&url)
            .header("x-api-key", &provider.api_key)
            .header("anthropic-version", "2023-06-01"),
        "gemini" => client.get(&url).header("x-goog-api-key", &provider.api_key),
        _ => client.get(&url).bearer_auth(&provider.api_key),
    };
    let response = request
        .send()
        .await
        .map_err(|error| format!("Failed to fetch models: {error}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|error| format!("Failed to read the model list: {error}"))?;
    if !status.is_success() {
        return Err(format!(
            "The provider answered {status}: {}",
            body.chars().take(300).collect::<String>()
        ));
    }
    let value: Value = serde_json::from_str(&body)
        .map_err(|error| format!("The provider returned invalid JSON: {error}"))?;
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut models = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entry in entries {
        let raw_id = entry
            .get("id")
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let Some(raw_id) = raw_id else {
            continue;
        };
        // Gemini lists models as `models/<id>`.
        let id = raw_id.strip_prefix("models/").unwrap_or(raw_id);
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = entry
            .get("displayName")
            .or_else(|| entry.get("display_name"))
            .or_else(|| entry.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty() && !name.starts_with("models/"))
            .unwrap_or(id);
        let context = crate::coding::preset_models::context_limit_for_model_id(id);
        let supports_images = crate::coding::preset_models::input_modalities_for_model_id(id)
            .is_some_and(|modalities| modalities.iter().any(|modality| modality == "image"));
        models.push(AgentModelDto {
            id: id.to_string(),
            name: name.to_string(),
            max_context_tokens: context,
            max_output_tokens: crate::coding::preset_models::output_limit_for_model_id(id),
            supports_images,
            supports_thinking:
                crate::coding::preset_models::supports_reasoning_for_model_id(id),
        });
    }
    Ok(models)
}

#[tauri::command]
pub async fn plugins_cli_test_connectivity(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
    input: AgentProviderConnectivityInput,
) -> Result<AgentProviderConnectivityResult, String> {
    find_agent(&manager, &agent_id)?;
    let (base_url, api_key, api_format, model) =
        if let Some(provider_id) = input.provider_id.as_deref() {
            let provider = store::get_agent_provider(manager.db(), &agent_id, provider_id)?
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
            (provider.base_url, provider.api_key, provider.api_format, model)
        } else {
            (
                input.base_url.clone().unwrap_or_default(),
                input.api_key.clone().unwrap_or_default(),
                input
                    .api_format
                    .clone()
                    .unwrap_or_else(|| store::DEFAULT_AGENT_API_FORMAT.to_string()),
                input.model.clone().unwrap_or_default(),
            )
        };
    if base_url.trim().is_empty() || model.trim().is_empty() {
        return Err("Base URL and model are required".to_string());
    }
    let base_url = base_url.trim().trim_end_matches('/');
    let client = crate::http_client::client_with_timeout(manager.db(), 30).await?;
    let started = std::time::Instant::now();
    let response = match api_format.as_str() {
        "anthropic" => {
            let body = serde_json::json!({
                "model": model,
                "messages": [{ "role": "user", "content": "ping" }],
                "max_tokens": 1,
                "stream": false,
            });
            client
                .post(format!("{base_url}/messages"))
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .send()
                .await
        }
        "openai_responses" => {
            let body = serde_json::json!({
                "model": model,
                "input": "ping",
                "max_output_tokens": 16,
                "stream": false,
            });
            client
                .post(format!("{base_url}/responses"))
                .bearer_auth(&api_key)
                .json(&body)
                .send()
                .await
        }
        "gemini" => {
            let body = serde_json::json!({
                "contents": [{ "parts": [{ "text": "ping" }] }],
                "generationConfig": { "maxOutputTokens": 1 },
            });
            client
                .post(format!("{base_url}/models/{model}:generateContent"))
                .header("x-goog-api-key", &api_key)
                .json(&body)
                .send()
                .await
        }
        _ => {
            let body = serde_json::json!({
                "model": model,
                "messages": [{ "role": "user", "content": "ping" }],
                "max_tokens": 1,
                "stream": false,
            });
            client
                .post(format!("{base_url}/chat/completions"))
                .bearer_auth(&api_key)
                .json(&body)
                .send()
                .await
        }
    };
    let latency_ms = started.elapsed().as_millis() as u64;
    match response {
        Ok(response) => {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            Ok(AgentProviderConnectivityResult {
                ok: status.is_success(),
                status_code: Some(status.as_u16()),
                latency_ms,
                message: text.chars().take(300).collect(),
            })
        }
        Err(error) => Ok(AgentProviderConnectivityResult {
            ok: false,
            status_code: None,
            latency_ms,
            message: error.to_string(),
        }),
    }
}
