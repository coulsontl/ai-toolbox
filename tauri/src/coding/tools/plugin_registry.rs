//! Process-wide registry of plugin CLI agents as Skills/MCP runtime tools.
//!
//! `magpie.agent` packages may declare `library.skills` /
//! `library.mcp`. Those declarations are not tied to a coding tab, so they
//! join the shared Skills and MCP runtime tool lists. Discovery is cached in
//! `AgentRegistry`; this registry only keeps the converted `RuntimeTool`
//! snapshot so the synchronous tool-list helpers do not need a database or a
//! Tauri state handle.

use std::sync::{OnceLock, RwLock};

use super::builtin::BUILTIN_TOOLS;
use super::types::RuntimeTool;
use crate::plugins::agent_rt::{store, AgentManifest, AgentSource};
use crate::plugins::PluginManagerState;

static PLUGIN_RUNTIME_TOOLS: OnceLock<RwLock<Vec<RuntimeTool>>> = OnceLock::new();

fn registry() -> &'static RwLock<Vec<RuntimeTool>> {
    PLUGIN_RUNTIME_TOOLS.get_or_init(|| RwLock::new(Vec::new()))
}

/// Replace the plugin runtime tool snapshot.
pub fn sync_plugin_runtime_tools(tools: Vec<RuntimeTool>) {
    let mut registry = registry()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *registry = tools;
}

/// The current plugin runtime tool snapshot.
pub fn get_plugin_runtime_tools() -> Vec<RuntimeTool> {
    registry()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Convert enabled agent packages that declare `library.skills` or
/// `library.mcp` into runtime tools.
pub fn runtime_tools_for_agents(
    agents: &[AgentManifest],
    enabled: impl Fn(&AgentManifest) -> bool,
) -> Vec<RuntimeTool> {
    let mut tools = Vec::new();
    for agent in agents {
        if !enabled(agent) {
            continue;
        }
        let Some(tool) = runtime_tool_from_agent(agent) else {
            continue;
        };
        if conflicts_with_builtin(&tool) {
            continue;
        }
        tools.push(tool);
    }
    tools
}

fn runtime_tool_from_agent(agent: &AgentManifest) -> Option<RuntimeTool> {
    let library = agent.library.as_ref()?;
    if library.skills.is_none() && library.mcp.is_none() {
        return None;
    }
    Some(RuntimeTool {
        key: format!("agent:{}", agent.id),
        display_name: agent.name.clone(),
        is_custom: true,
        relative_skills_dir: library.skills.clone(),
        relative_detect_dir: library.detect_dir.clone(),
        force_copy: library.skills_force_copy,
        // `agent.icon` is a brand key, not an image URL; custom tool icons
        // only accept http(s) URLs.
        icon_url: None,
        mcp_config_path: library.mcp.clone(),
        mcp_config_format: library.mcp_format.clone(),
        mcp_field: library.mcp_field.clone(),
    })
}

/// A plugin tool must never shadow a built-in tool with the same key or an
/// identical storage path, otherwise the Skills/MCP pages would list the same
/// location twice.
fn conflicts_with_builtin(tool: &RuntimeTool) -> bool {
    BUILTIN_TOOLS.iter().any(|builtin| {
        builtin.key == tool.key
            || (tool.relative_skills_dir.is_some()
                && builtin.relative_skills_dir == tool.relative_skills_dir.as_deref())
            || (tool.mcp_config_path.is_some()
                && builtin.mcp_config_path == tool.mcp_config_path.as_deref())
    })
}

/// Rebuild the snapshot from the manager's current agent discovery.
pub fn sync_plugin_runtime_tools_for_manager(manager: &PluginManagerState) {
    let discovery = match crate::plugins::agent_rt::discovery_for_manager(manager) {
        Ok(discovery) => discovery,
        Err(error) => {
            log::warn!("Failed to discover agents for the runtime tool registry: {error}");
            return;
        }
    };
    let enabled = store::load_agent_enabled_map(manager.db()).unwrap_or_default();
    // Built-in agents must be installed; marketplace agents only need the
    // enable switch (discovery already drops disabled packages).
    let tools = runtime_tools_for_agents(&discovery.agents, |agent| {
        if !enabled.get(&agent.id).copied().unwrap_or(true) {
            return false;
        }
        match agent.source {
            AgentSource::Builtin => {
                store::is_builtin_agent_installed(manager.db(), &agent.id).unwrap_or(false)
            }
            AgentSource::Plugin(_) => true,
        }
    });
    sync_plugin_runtime_tools(tools);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::agent_rt::manifest_from_agent_value;
    use serde_json::json;
    use std::path::Path;

    fn agent_with_library(home: &Path, library: serde_json::Value) -> AgentManifest {
        let root = home.join("package");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("agent.js"), "export const agent = {}").unwrap();
        let value = json!({
            "id": "skill_agent",
            "name": "Skill Agent",
            "config": "~/.skill/config.json",
            "library": library,
        });
        manifest_from_agent_value(
            &root,
            &root.join("agent.js"),
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap()
    }

    #[test]
    fn skills_and_mcp_declarations_become_runtime_tools() {
        let temp = tempfile::tempdir().unwrap();
        let agent = agent_with_library(
            temp.path(),
            json!({
                "skills": "~/.skill/skills",
                "skillsForceCopy": true,
                "detectDir": "~/.skill",
                "mcp": "~/.skill/mcp.json",
                "mcpFormat": "json",
                "mcpField": "servers"
            }),
        );
        let tools = runtime_tools_for_agents(&[agent], |_| true);
        assert_eq!(tools.len(), 1);
        let tool = &tools[0];
        assert_eq!(tool.key, "agent:skill_agent");
        assert_eq!(tool.display_name, "Skill Agent");
        assert!(tool.is_custom);
        assert_eq!(tool.relative_skills_dir.as_deref(), Some("~/.skill/skills"));
        assert_eq!(tool.relative_detect_dir.as_deref(), Some("~/.skill"));
        assert!(tool.force_copy);
        assert_eq!(tool.mcp_config_path.as_deref(), Some("~/.skill/mcp.json"));
        assert_eq!(tool.mcp_config_format.as_deref(), Some("json"));
        assert_eq!(tool.mcp_field.as_deref(), Some("servers"));
    }

    #[test]
    fn disabled_agents_and_builtin_path_collisions_are_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let agent = agent_with_library(
            temp.path(),
            json!({ "skills": "~/.claude/skills" }),
        );
        // Disabled agents contribute no tools.
        assert!(runtime_tools_for_agents(&[agent.clone()], |_| false).is_empty());
        // A path already owned by a built-in tool is not listed twice.
        assert!(runtime_tools_for_agents(&[agent], |_| true).is_empty());
    }

    #[test]
    fn the_registry_round_trips_and_feeds_both_shared_lists() {
        let tool = RuntimeTool {
            key: "agent:round_trip".to_string(),
            display_name: "Round Trip".to_string(),
            is_custom: true,
            relative_skills_dir: Some("~/.round/skills".to_string()),
            relative_detect_dir: Some("~/.round".to_string()),
            force_copy: true,
            icon_url: None,
            mcp_config_path: Some("~/.round/mcp.json".to_string()),
            mcp_config_format: Some("json".to_string()),
            mcp_field: Some("servers".to_string()),
        };
        sync_plugin_runtime_tools(vec![tool]);
        let snapshot = get_plugin_runtime_tools();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].key, "agent:round_trip");

        let runtime_tools = crate::coding::tools::detection::get_all_runtime_tools(&[]);
        let injected = runtime_tools
            .iter()
            .find(|tool| tool.key == "agent:round_trip")
            .expect("plugin tool joins get_all_runtime_tools");
        assert_eq!(injected.relative_skills_dir.as_deref(), Some("~/.round/skills"));
        assert_eq!(injected.mcp_field.as_deref(), Some("servers"));

        let adapters = crate::coding::skills::tool_adapters::get_all_tool_adapters(&[]);
        let adapter = adapters
            .iter()
            .find(|adapter| adapter.key == "agent:round_trip")
            .expect("plugin tool joins get_all_tool_adapters");
        assert_eq!(adapter.relative_skills_dir, "~/.round/skills");
        assert!(adapter.force_copy);
        assert!(adapter.is_custom);

        sync_plugin_runtime_tools(Vec::new());
        assert!(get_plugin_runtime_tools().is_empty());
        assert!(crate::coding::tools::detection::get_all_runtime_tools(&[])
            .iter()
            .all(|tool| tool.key != "agent:round_trip"));
    }
}
