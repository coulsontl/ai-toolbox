//! Tool adapters for Skills module
//!
//! This module provides backward-compatible tool adapter functionality for the Skills feature.
//! It wraps the shared tools module and provides Skills-specific types and functions.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::coding::tools::{self, BUILTIN_TOOLS};

/// Legacy CustomTool type for backward compatibility with Skills
/// This type has required fields while the new tools::CustomTool has optional fields
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CustomTool {
    pub key: String,
    pub display_name: String,
    pub relative_skills_dir: String,
    pub relative_detect_dir: String,
    pub created_at: i64,
    /// Force copy mode for skills sync (instead of symlink)
    #[serde(default)]
    pub force_copy: bool,
    /// Optional brand icon for UI display (http(s) image URL)
    #[serde(default)]
    pub icon_url: Option<String>,
}

/// Convert from shared CustomTool to skills CustomTool
impl From<tools::CustomTool> for CustomTool {
    fn from(tool: tools::CustomTool) -> Self {
        CustomTool {
            key: tool.key,
            display_name: tool.display_name,
            relative_skills_dir: tool.relative_skills_dir.unwrap_or_default(),
            relative_detect_dir: tool.relative_detect_dir.unwrap_or_default(),
            created_at: tool.created_at,
            force_copy: tool.force_copy,
            icon_url: tool.icon_url,
        }
    }
}

/// Convert from skills CustomTool to shared CustomTool
impl From<&CustomTool> for tools::CustomTool {
    fn from(tool: &CustomTool) -> Self {
        tools::CustomTool {
            key: tool.key.clone(),
            display_name: tool.display_name.clone(),
            relative_skills_dir: Some(tool.relative_skills_dir.clone()),
            relative_detect_dir: Some(tool.relative_detect_dir.clone()),
            force_copy: tool.force_copy,
            icon_url: tool.icon_url.clone(),
            mcp_config_path: None,
            mcp_config_format: None,
            mcp_field: None,
            created_at: tool.created_at,
        }
    }
}

/// Tool adapter with path information (legacy type for compatibility)
#[derive(Clone, Debug)]
pub struct ToolAdapter {
    pub key: &'static str,
    pub display_name: &'static str,
    pub relative_skills_dir: &'static str,
    pub relative_detect_dir: &'static str,
}

/// Get all default tool adapters (built-in tools that support Skills)
pub fn default_tool_adapters() -> Vec<ToolAdapter> {
    BUILTIN_TOOLS
        .iter()
        .filter(|t| t.relative_skills_dir.is_some())
        .filter_map(|tool| {
            Some(ToolAdapter {
                key: tool.key,
                display_name: tool.display_name,
                relative_skills_dir: tool.relative_skills_dir?,
                relative_detect_dir: tool.relative_detect_dir?,
            })
        })
        .collect()
}

/// Find adapter by key
pub fn adapter_by_key(key: &str) -> Option<ToolAdapter> {
    default_tool_adapters()
        .into_iter()
        .find(|adapter| adapter.key == key)
}

/// Resolve default skills path for a tool
pub fn resolve_default_path(adapter: &ToolAdapter) -> Result<PathBuf> {
    // Use path_utils to resolve (handles ~/  and %APPDATA%/ paths)
    tools::path_utils::resolve_storage_path(adapter.relative_skills_dir)
        .context("failed to resolve skills path")
}

/// Resolve detect path for a tool
pub fn resolve_detect_path(adapter: &ToolAdapter) -> Result<PathBuf> {
    // Use path_utils to resolve (handles ~/  and %APPDATA%/ paths)
    tools::path_utils::resolve_storage_path(adapter.relative_detect_dir)
        .context("failed to resolve detect path")
}

/// Runtime tool adapter (can be built-in or custom)
#[derive(Clone, Debug)]
pub struct RuntimeToolAdapter {
    pub key: String,
    pub display_name: String,
    pub relative_skills_dir: String,
    pub relative_detect_dir: String,
    pub is_custom: bool,
    /// Force copy mode for skills sync (instead of symlink)
    pub force_copy: bool,
    /// Optional brand icon for custom tools (http(s) image URL)
    pub icon_url: Option<String>,
}

impl From<&ToolAdapter> for RuntimeToolAdapter {
    fn from(adapter: &ToolAdapter) -> Self {
        RuntimeToolAdapter {
            key: adapter.key.to_string(),
            display_name: adapter.display_name.to_string(),
            relative_skills_dir: adapter.relative_skills_dir.to_string(),
            relative_detect_dir: adapter.relative_detect_dir.to_string(),
            is_custom: false,
            force_copy: false, // Built-in tools default to hybrid; forced-copy keys come from builtin_tool_forces_skill_copy
            icon_url: None,
        }
    }
}

impl From<&CustomTool> for RuntimeToolAdapter {
    fn from(tool: &CustomTool) -> Self {
        RuntimeToolAdapter {
            key: tool.key.clone(),
            display_name: tool.display_name.clone(),
            relative_skills_dir: tool.relative_skills_dir.clone(),
            relative_detect_dir: tool.relative_detect_dir.clone(),
            is_custom: true,
            force_copy: tool.force_copy,
            icon_url: tool.icon_url.clone(),
        }
    }
}

/// Get all tool adapters (built-in + custom + plugin agents).
///
/// Plugin agents join the Skills list only when they declare
/// `library.skills`; a key or path already owned by a static adapter is
/// skipped.
pub fn get_all_tool_adapters(custom_tools: &[CustomTool]) -> Vec<RuntimeToolAdapter> {
    let mut adapters: Vec<RuntimeToolAdapter> = default_tool_adapters()
        .iter()
        .map(RuntimeToolAdapter::from)
        .collect();

    for tool in custom_tools {
        adapters.push(RuntimeToolAdapter::from(tool));
    }

    for tool in tools::plugin_registry::get_plugin_runtime_tools() {
        let Some(relative_skills_dir) = tool.relative_skills_dir else {
            continue;
        };
        let duplicate = adapters.iter().any(|adapter| {
            adapter.key == tool.key || adapter.relative_skills_dir == relative_skills_dir
        });
        if duplicate {
            continue;
        }
        adapters.push(RuntimeToolAdapter {
            key: tool.key,
            display_name: tool.display_name,
            relative_skills_dir: relative_skills_dir.clone(),
            relative_detect_dir: tool
                .relative_detect_dir
                .clone()
                .unwrap_or_else(|| relative_skills_dir.clone()),
            is_custom: true,
            force_copy: tool.force_copy,
            icon_url: tool.icon_url,
        });
    }

    adapters
}

/// Find adapter by key (supports built-in, custom and plugin-agent tools)
pub fn runtime_adapter_by_key(
    key: &str,
    custom_tools: &[CustomTool],
) -> Option<RuntimeToolAdapter> {
    // Check built-in first
    if let Some(adapter) = adapter_by_key(key) {
        return Some(RuntimeToolAdapter::from(&adapter));
    }
    // Check custom tools
    if let Some(tool) = custom_tools.iter().find(|t| t.key == key) {
        return Some(RuntimeToolAdapter::from(tool));
    }
    // Check plugin agents
    get_all_tool_adapters(custom_tools)
        .into_iter()
        .find(|adapter| adapter.key == key)
}

/// Check if a tool is installed
/// Uses the shared detection logic from tools module
pub fn is_tool_installed(adapter: &RuntimeToolAdapter) -> Result<bool> {
    // Custom tools are always considered installed
    if adapter.is_custom {
        return Ok(true);
    }
    // Use shared detection logic for built-in tools
    if let Some(builtin) = tools::builtin_tool_by_key(&adapter.key) {
        let runtime_tool = tools::RuntimeTool::from(builtin);
        return Ok(tools::is_tool_installed(&runtime_tool));
    }
    // Fallback
    Ok(false)
}

pub fn is_tool_installed_with_state(
    db: &crate::db::SqliteDbState,
    adapter: &RuntimeToolAdapter,
) -> Result<bool> {
    if adapter.is_custom {
        return Ok(true);
    }

    if let Some(builtin) = tools::builtin_tool_by_key(&adapter.key) {
        let runtime_tool = tools::RuntimeTool::from(builtin);
        return Ok(tools::is_tool_installed_with_db(db, &runtime_tool));
    }

    Ok(false)
}

pub async fn is_tool_installed_async(adapter: &RuntimeToolAdapter) -> Result<bool> {
    if adapter.is_custom {
        return Ok(true);
    }

    if let Some(builtin) = tools::builtin_tool_by_key(&adapter.key) {
        let runtime_tool = tools::RuntimeTool::from(builtin);
        return Ok(tools::is_tool_installed(&runtime_tool));
    }

    Ok(false)
}

pub async fn is_tool_installed_with_state_async(
    db: &crate::db::SqliteDbState,
    adapter: &RuntimeToolAdapter,
) -> Result<bool> {
    if adapter.is_custom {
        return Ok(true);
    }

    if let Some(builtin) = tools::builtin_tool_by_key(&adapter.key) {
        let runtime_tool = tools::RuntimeTool::from(builtin);
        return Ok(tools::is_tool_installed_with_db_async(db, &runtime_tool).await);
    }

    Ok(false)
}

/// Resolve skills path for a runtime tool
pub fn resolve_runtime_skills_path(adapter: &RuntimeToolAdapter) -> Result<PathBuf> {
    // Use path_utils to resolve (handles ~/  and %APPDATA%/ paths for both built-in and custom tools)
    if let Some(resolved) = tools::path_utils::resolve_storage_path(&adapter.relative_skills_dir) {
        return Ok(resolved);
    }
    // Fallback: treat as absolute path
    Ok(PathBuf::from(&adapter.relative_skills_dir))
}

pub fn resolve_runtime_skills_path_with_state(
    db: &crate::db::SqliteDbState,
    adapter: &RuntimeToolAdapter,
) -> Result<PathBuf> {
    if let Some(builtin) = tools::builtin_tool_by_key(&adapter.key) {
        let runtime_tool = tools::RuntimeTool::from(builtin);
        if let Some(path) = tools::resolve_skills_path_with_db(db, &runtime_tool) {
            return Ok(path);
        }
    }
    resolve_runtime_skills_path(adapter)
}

pub async fn resolve_runtime_skills_path_async(adapter: &RuntimeToolAdapter) -> Result<PathBuf> {
    if let Some(resolved) = tools::path_utils::resolve_storage_path(&adapter.relative_skills_dir) {
        return Ok(resolved);
    }

    Ok(PathBuf::from(&adapter.relative_skills_dir))
}

pub async fn resolve_runtime_skills_path_with_state_async(
    db: &crate::db::SqliteDbState,
    adapter: &RuntimeToolAdapter,
) -> Result<PathBuf> {
    if let Some(builtin) = tools::builtin_tool_by_key(&adapter.key) {
        let runtime_tool = tools::RuntimeTool::from(builtin);
        if let Some(path) = tools::resolve_skills_path_with_db_async(db, &runtime_tool).await {
            return Ok(path);
        }
    }

    resolve_runtime_skills_path_async(adapter).await
}

/// Scan a tool directory for skills
pub fn scan_tool_dir(
    adapter: &ToolAdapter,
    dir: &Path,
) -> Result<Vec<super::types::DetectedSkill>> {
    let mut results = Vec::new();
    if !dir.exists() {
        return Ok(results);
    }

    // Ignore paths containing our central repo
    let ignore_hint = "Application Support/com.ai-toolbox/skills";

    for entry in std::fs::read_dir(dir).with_context(|| format!("read dir {:?}", dir))? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let is_dir = file_type.is_dir() || (file_type.is_symlink() && path.is_dir());
        if !is_dir {
            continue;
        }

        let name = entry.file_name().to_string_lossy().to_string();
        // Skip system directories
        if adapter.key == "codex" && name == ".system" {
            continue;
        }

        let (is_link, link_target) = detect_link(&path);
        if path.to_string_lossy().contains(ignore_hint)
            || link_target
                .as_ref()
                .map(|p| p.to_string_lossy().contains(ignore_hint))
                .unwrap_or(false)
        {
            continue;
        }

        results.push(super::types::DetectedSkill {
            tool: adapter.key.to_string(),
            tool_display: adapter.display_name.to_string(),
            name,
            path,
            is_link,
            link_target,
            source_enabled_tools: Vec::new(),
        });
    }

    Ok(results)
}

fn detect_link(path: &Path) -> (bool, Option<PathBuf>) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let target = std::fs::read_link(path).ok();
            (true, target)
        }
        _ => {
            let target = std::fs::read_link(path).ok();
            if target.is_some() {
                (true, target)
            } else {
                (false, None)
            }
        }
    }
}
