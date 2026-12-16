//! Shared MCP sync filtering for SSH and WSL remote sync.
//!
//! The filter selects which MCP servers should be synced to a remote
//! environment. It reuses the Skills sync filter primitives (mode validation
//! and ID normalization) so Skills and MCP share the same mode vocabulary.
//!
//! For direct-write targets (Claude Code `~/.claude.json`), unselected servers
//! are simply skipped. For file-mapping targets, uploaded remote copies are
//! pruned of unselected server entries while foreign/manual entries survive.

use std::collections::HashSet;

use super::types::McpServer;

pub use crate::coding::skills::sync_filter::{
    normalize_skills_sync_ids, normalize_skills_sync_mode, validate_skills_sync_mode,
    SKILLS_SYNC_MODE_ALL, SKILLS_SYNC_MODE_EXCLUDE, SKILLS_SYNC_MODE_INCLUDE,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSyncFilter {
    /// Wired from `config.skills_sync_filter_enabled` (the shared custom sync
    /// scope switch gating both Skills and MCP).
    pub enabled: bool,
    pub mode: String,
    pub server_ids: Vec<String>,
}

/// Select the MCP servers that should be synced to a remote environment.
///
/// - Filter disabled or mode `all`: every server is selected.
/// - `include`: only servers whose ID is listed (empty list selects none).
/// - `exclude`: only servers whose ID is not listed.
pub fn filter_mcp_servers_for_remote_sync<'a>(
    servers: &'a [McpServer],
    filter: &McpSyncFilter,
) -> Vec<&'a McpServer> {
    if !filter.enabled {
        return servers.iter().collect();
    }

    let mode = normalize_skills_sync_mode(Some(&filter.mode));
    match mode.as_str() {
        SKILLS_SYNC_MODE_INCLUDE => {
            let selected_ids: HashSet<&str> =
                filter.server_ids.iter().map(String::as_str).collect();
            servers
                .iter()
                .filter(|server| selected_ids.contains(server.id.as_str()))
                .collect()
        }
        SKILLS_SYNC_MODE_EXCLUDE => {
            let excluded_ids: HashSet<&str> =
                filter.server_ids.iter().map(String::as_str).collect();
            servers
                .iter()
                .filter(|server| !excluded_ids.contains(server.id.as_str()))
                .collect()
        }
        _ => servers.iter().collect(),
    }
}

/// Names of remote MCP entries that must be removed from uploaded file-mapping
/// copies so they match the selected server set.
///
/// Computed as `all_names - selected_names` by server `name`, not by ID,
/// because remote config files key servers by name. A name shared with any
/// selected server is therefore protected and never excluded.
pub fn excluded_mcp_server_names_for_remote_sync(
    servers: &[McpServer],
    filter: &McpSyncFilter,
) -> HashSet<String> {
    if !filter.enabled || normalize_skills_sync_mode(Some(&filter.mode)) == SKILLS_SYNC_MODE_ALL {
        return HashSet::new();
    }

    let selected_names: HashSet<&str> = filter_mcp_servers_for_remote_sync(servers, filter)
        .into_iter()
        .map(|server| server.name.as_str())
        .collect();

    servers
        .iter()
        .filter(|server| !selected_names.contains(server.name.as_str()))
        .map(|server| server.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn build_server(id: &str, name: &str) -> McpServer {
        McpServer {
            id: id.to_string(),
            name: name.to_string(),
            server_type: "stdio".to_string(),
            server_config: json!({ "command": "npx", "args": ["-y", "pkg"] }),
            enabled_tools: vec!["claude_code".to_string()],
            sync_details: None,
            description: None,
            user_group: None,
            user_note: None,
            tags: vec![],
            timeout: None,
            sort_index: 0,
            management_enabled: true,
            disabled_previous_tools: vec![],
            created_at: 0,
            updated_at: 0,
        }
    }

    fn sample_servers() -> Vec<McpServer> {
        vec![
            build_server("server-a", "alpha"),
            build_server("server-b", "beta"),
            build_server("server-c", "gamma"),
        ]
    }

    fn ids_of(selected: &[&McpServer]) -> Vec<String> {
        selected.iter().map(|server| server.id.clone()).collect()
    }

    #[test]
    fn filter_disabled_ignores_include_and_exclude() {
        let servers = sample_servers();
        for mode in [SKILLS_SYNC_MODE_INCLUDE, SKILLS_SYNC_MODE_EXCLUDE] {
            let filter = McpSyncFilter {
                enabled: false,
                mode: mode.to_string(),
                server_ids: vec!["server-a".to_string()],
            };
            let selected = filter_mcp_servers_for_remote_sync(&servers, &filter);
            assert_eq!(selected.len(), servers.len(), "mode={mode}");
        }
    }

    #[test]
    fn filter_all_mode_returns_every_server() {
        let servers = sample_servers();
        let filter = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_ALL.to_string(),
            server_ids: vec!["server-a".to_string()],
        };

        let selected = filter_mcp_servers_for_remote_sync(&servers, &filter);
        assert_eq!(ids_of(&selected), vec!["server-a", "server-b", "server-c"]);
    }

    #[test]
    fn filter_invalid_mode_falls_back_to_all() {
        let servers = sample_servers();
        let filter = McpSyncFilter {
            enabled: true,
            mode: "unknown".to_string(),
            server_ids: vec!["server-a".to_string()],
        };

        let selected = filter_mcp_servers_for_remote_sync(&servers, &filter);
        assert_eq!(selected.len(), servers.len());
    }

    #[test]
    fn filter_include_selects_only_listed_ids() {
        let servers = sample_servers();
        let filter = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            server_ids: vec!["server-a".to_string(), "server-c".to_string()],
        };

        let selected = filter_mcp_servers_for_remote_sync(&servers, &filter);
        assert_eq!(ids_of(&selected), vec!["server-a", "server-c"]);
    }

    #[test]
    fn filter_include_with_empty_ids_selects_nothing() {
        let servers = sample_servers();
        let filter = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            server_ids: vec![],
        };

        assert!(filter_mcp_servers_for_remote_sync(&servers, &filter).is_empty());
    }

    #[test]
    fn filter_exclude_drops_listed_ids() {
        let servers = sample_servers();
        let filter = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_EXCLUDE.to_string(),
            server_ids: vec!["server-a".to_string(), "server-c".to_string()],
        };

        let selected = filter_mcp_servers_for_remote_sync(&servers, &filter);
        assert_eq!(ids_of(&selected), vec!["server-b"]);
    }

    #[test]
    fn excluded_names_empty_when_disabled_or_all_or_invalid_mode() {
        let servers = sample_servers();
        let disabled = McpSyncFilter {
            enabled: false,
            mode: SKILLS_SYNC_MODE_EXCLUDE.to_string(),
            server_ids: vec!["server-a".to_string()],
        };
        assert!(excluded_mcp_server_names_for_remote_sync(&servers, &disabled).is_empty());

        let all = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_ALL.to_string(),
            server_ids: vec!["server-a".to_string()],
        };
        assert!(excluded_mcp_server_names_for_remote_sync(&servers, &all).is_empty());

        let invalid = McpSyncFilter {
            enabled: true,
            mode: "bogus".to_string(),
            server_ids: vec!["server-a".to_string()],
        };
        assert!(excluded_mcp_server_names_for_remote_sync(&servers, &invalid).is_empty());
    }

    #[test]
    fn excluded_names_are_complement_of_selected_names() {
        let servers = sample_servers();
        let include = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            server_ids: vec!["server-b".to_string()],
        };
        assert_eq!(
            excluded_mcp_server_names_for_remote_sync(&servers, &include),
            HashSet::from(["alpha".to_string(), "gamma".to_string()])
        );

        let exclude = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_EXCLUDE.to_string(),
            server_ids: vec!["server-a".to_string()],
        };
        assert_eq!(
            excluded_mcp_server_names_for_remote_sync(&servers, &exclude),
            HashSet::from(["alpha".to_string()])
        );
    }

    #[test]
    fn excluded_names_include_empty_selects_all_names() {
        let servers = sample_servers();
        let filter = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            server_ids: vec![],
        };
        assert_eq!(
            excluded_mcp_server_names_for_remote_sync(&servers, &filter),
            HashSet::from([
                "alpha".to_string(),
                "beta".to_string(),
                "gamma".to_string()
            ])
        );
    }

    #[test]
    fn excluded_names_protect_names_shared_with_a_selected_server() {
        let servers = vec![
            build_server("server-a", "shared"),
            build_server("server-b", "shared"),
            build_server("server-c", "other"),
        ];
        let include = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_INCLUDE.to_string(),
            server_ids: vec!["server-a".to_string()],
        };
        assert_eq!(
            excluded_mcp_server_names_for_remote_sync(&servers, &include),
            HashSet::from(["other".to_string()])
        );

        let exclude = McpSyncFilter {
            enabled: true,
            mode: SKILLS_SYNC_MODE_EXCLUDE.to_string(),
            server_ids: vec!["server-b".to_string()],
        };
        // server-a still selects the shared name, so the remote entry stays.
        assert!(excluded_mcp_server_names_for_remote_sync(&servers, &exclude).is_empty());
    }
}
