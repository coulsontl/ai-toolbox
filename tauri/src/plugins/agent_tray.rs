//! System-tray sections for plugin CLI agents.
//!
//! The tray is rebuilt from the same core commands the page uses: providers
//! come from the agent's (possibly shared) provider scope, prompt presets from
//! its prompt scope. Applying an item reuses
//! `agent_commands::apply_agent_provider_internal` /
//! `agent_prompt::apply_for_agent`, so the tray never grows a second write
//! path.

use crate::host::{AppHandle, Emitter, Manager, Runtime};

use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::coding::local_bridge::LOCAL_CONFIG_ID;

use super::agent_commands;
use super::agent_prompt;
use super::agent_rt::{store, AgentManifest, AgentSource};
use super::PluginManagerState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTrayProviderItem {
    pub id: String,
    pub display_name: String,
    pub is_selected: bool,
    pub is_disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTrayPromptItem {
    pub id: String,
    pub display_name: String,
    pub is_selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentTraySection {
    pub agent_id: String,
    pub display_name: String,
    pub providers: Vec<AgentTrayProviderItem>,
    pub prompts: Vec<AgentTrayPromptItem>,
}

impl AgentTraySection {
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty() && self.prompts.is_empty()
    }
}

fn agent_is_available(manager: &PluginManagerState, agent: &AgentManifest) -> bool {
    let enabled = store::is_agent_enabled(manager.db(), &agent.id).unwrap_or(true);
    if !enabled {
        return false;
    }
    match agent.source {
        AgentSource::Builtin => {
            store::is_builtin_agent_installed(manager.db(), &agent.id).unwrap_or(false)
        }
        AgentSource::Plugin(_) => true,
    }
}

/// Every enabled + installed plugin agent that has something selectable.
pub fn collect_agent_tray_sections<R: Runtime>(app: &AppHandle<R>) -> Vec<AgentTraySection> {
    let Some(manager) = app.try_state::<PluginManagerState>() else {
        return Vec::new();
    };
    let discovery = match crate::plugins::agent_rt::discovery_for_manager(&manager) {
        Ok(discovery) => discovery,
        Err(error) => {
            log::warn!("Failed to discover agents for the tray menu: {error}");
            return Vec::new();
        }
    };
    let mut sections = Vec::new();
    for agent in &discovery.agents {
        if !agent_is_available(&manager, agent) {
            continue;
        }
        if !agent.shows_cli_tab() {
            continue;
        }
        let providers = if agent.providers.mode == "multi_catalog" {
            Vec::new()
        } else {
            store::list_agent_providers_in_scope(
                manager.db(),
                &agent.provider_scope(),
            )
            .unwrap_or_default()
            .into_iter()
            .map(|provider| AgentTrayProviderItem {
                display_name: if provider.name.trim().is_empty() {
                    provider.id.clone()
                } else {
                    provider.name.clone()
                },
                id: provider.id,
                is_selected: provider.is_applied,
                is_disabled: provider.is_disabled,
            })
            .collect::<Vec<_>>()
        };
        let prompts = if agent.capabilities.prompt {
            agent_prompt::list_for_agent(&manager, agent)
                .unwrap_or_default()
                .into_iter()
                .filter(|config| config.id != LOCAL_CONFIG_ID)
                .map(|config| AgentTrayPromptItem {
                    id: config.id,
                    display_name: config.name,
                    is_selected: config.is_applied,
                })
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let section = AgentTraySection {
            agent_id: agent.id.clone(),
            display_name: agent.name.clone(),
            providers,
            prompts,
        };
        if !section.is_empty() {
            sections.push(section);
        }
    }
    sections
}

/// Tray action: apply one provider through the page's core path.
pub fn apply_agent_tray_provider<R: Runtime>(
    app: &AppHandle<R>,
    agent_id: &str,
    provider_id: &str,
) -> Result<(), String> {
    let manager = app.state::<PluginManagerState>();
    let gateway_state = app.state::<ProxyGatewayState>();
    let agent = agent_commands::find_agent(&manager, agent_id)?;
    agent_commands::apply_agent_provider_internal(
        &manager,
        &gateway_state,
        &agent,
        provider_id,
    )?;
    let _ = app.emit("config-changed", "tray");
    Ok(())
}

/// Tray action: apply one prompt preset through the page's core path.
pub fn apply_agent_tray_prompt<R: Runtime>(
    app: &AppHandle<R>,
    agent_id: &str,
    prompt_id: &str,
) -> Result<(), String> {
    let manager = app.state::<PluginManagerState>();
    let agent = agent_commands::find_agent(&manager, agent_id)?;
    if !agent.capabilities.prompt {
        return Err(format!(
            "Agent CLI '{}' does not declare prompt management",
            agent.name
        ));
    }
    agent_prompt::apply_for_agent(&manager, &agent, prompt_id)?;
    let _ = app.emit("config-changed", "tray");
    Ok(())
}
