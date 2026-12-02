//! Tool installation detection logic
//!
//! Provides functions to detect whether tools are installed on the system.

use std::path::PathBuf;

use super::builtin::BUILTIN_TOOLS;
use super::path_utils::{resolve_storage_path, to_platform_path};
use super::types::{CustomTool, RuntimeTool, RuntimeToolDto, ToolDetectionDto};

fn resolve_github_copilot_intellij_mcp_path() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        return dirs::config_dir().map(|config_dir| {
            config_dir
                .join("github-copilot")
                .join("intellij")
                .join("mcp.json")
        });
    }

    #[cfg(target_os = "windows")]
    {
        return dirs::data_local_dir().map(|local_data_dir| {
            local_data_dir
                .join("github-copilot")
                .join("intellij")
                .join("mcp.json")
        });
    }

    #[cfg(target_os = "macos")]
    {
        return dirs::config_dir().map(|config_dir| {
            config_dir
                .join("GitHub Copilot")
                .join("intellij")
                .join("mcp.json")
        });
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        None
    }
}

fn resolve_special_mcp_config_path(tool: &RuntimeTool) -> Option<PathBuf> {
    match tool.key.as_str() {
        "opencode" => crate::coding::mcp::opencode_path::get_opencode_mcp_config_path_sync(),
        "github_copilot_intellij" => resolve_github_copilot_intellij_mcp_path(),
        // MCP lives in the normal Claude Desktop config JSON (`mcpServers`).
        "claude_desktop" => crate::coding::claude_desktop::config_writer::current_platform_paths()
            .map(|paths| paths.normal_config_path)
            .ok(),
        "hermes" => resolve_hermes_mcp_config_path(),
        "dsh" => resolve_dsh_mcp_config_path(),
        _ => None,
    }
}

/// Resolve the dsh `cordis.patch.yml` platform default.
/// This is a fallback; `resolve_mcp_config_path_with_db` uses the DB-priority
/// resolver from `dsh::commands` when available.
fn resolve_dsh_mcp_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".dsh").join("cordis.patch.yml"))
}

/// Resolve the Hermes `config.yaml` (holds `mcp_servers`) platform default.
/// Windows: `%LOCALAPPDATA%\hermes\config.yaml`; others: `~/.hermes/config.yaml`.
/// This is a fallback; `resolve_mcp_config_path_with_db` uses the DB-priority
/// resolver from `hermes::commands` when available.
fn resolve_hermes_mcp_config_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        dirs::data_local_dir().map(|dir| dir.join("hermes").join("config.yaml"))
    }

    #[cfg(not(target_os = "windows"))]
    {
        dirs::home_dir().map(|home| home.join(".hermes").join("config.yaml"))
    }
}

/// Check if a runtime tool is installed by checking its detect directory
pub fn is_tool_installed(tool: &RuntimeTool) -> bool {
    // Custom tools are always considered installed
    if tool.is_custom {
        return true;
    }

    // Some MCP targets have OS-specific paths that cannot be represented by a
    // single static storage string.
    if matches!(
        tool.key.as_str(),
        "opencode" | "github_copilot_intellij" | "claude_desktop" | "hermes" | "dsh"
    ) {
        if let Some(config_path) = resolve_mcp_config_path(tool) {
            if config_path.exists() {
                return true;
            }
            if let Some(parent) = config_path.parent() {
                if parent.exists() {
                    return true;
                }
            }
        }
        // Fall through to default detection
    }

    if let Some(ref detect_dir) = tool.relative_detect_dir {
        // Use path_utils to resolve the storage path (handles ~/ and %APPDATA%/)
        if let Some(resolved) = resolve_storage_path(detect_dir) {
            return resolved.exists();
        }
    }
    false
}

/// Resolve OS-specific skills paths that cannot be represented by a single
/// static storage string. Mirrors `resolve_special_mcp_config_path`.
fn resolve_special_skills_path(tool: &RuntimeTool) -> Option<PathBuf> {
    match tool.key.as_str() {
        // Hermes skills live at <hermes_root>/skills. On Windows the hermes root
        // is %LOCALAPPDATA%\hermes (not %USERPROFILE%\.hermes), so the static
        // `~/.hermes/skills` would resolve to the wrong place. Reuse the same
        // platform root as config.yaml and append "skills".
        "hermes" => resolve_hermes_skills_path(),
        _ => None,
    }
}

/// Resolve the Hermes skills directory for the current platform.
/// Windows: `%LOCALAPPDATA%\hermes\skills`; others: `~/.hermes/skills`.
fn resolve_hermes_skills_path() -> Option<PathBuf> {
    resolve_hermes_mcp_config_path()
        .and_then(|config_path| config_path.parent().map(|root| root.join("skills")))
}

/// Resolve the skills path for a tool
pub fn resolve_skills_path(tool: &RuntimeTool) -> Option<PathBuf> {
    if let Some(path) = resolve_special_skills_path(tool) {
        return Some(path);
    }
    tool.relative_skills_dir.as_ref().and_then(|dir| {
        // Use path_utils to resolve (handles ~/ and %APPDATA%/ paths)
        resolve_storage_path(dir)
    })
}

/// Resolve the MCP config path for a tool
pub fn resolve_mcp_config_path(tool: &RuntimeTool) -> Option<PathBuf> {
    if let Some(config_path) = resolve_special_mcp_config_path(tool) {
        return Some(config_path);
    }

    // Use path_utils to resolve (handles ~/ and %APPDATA%/ paths)
    tool.mcp_config_path
        .as_ref()
        .and_then(|path| resolve_storage_path(path))
}

/// Tools whose root the generic `runtime_location` resolver does not track, so
/// they keep a dedicated DB-priority lookup here. Everything else falls through
/// to `runtime_location`, which returns `None` for keys it does not know and
/// lets the caller fall back to the static `BUILTIN_TOOLS` path.
///
/// Keeping a per-tool allowlist here instead of calling the resolver for every
/// key meant the two lists could drift: zcode was registered in
/// `runtime_location` but missing from the allowlist, so a custom root directory
/// was silently ignored on the MCP and Skills pages.
fn resolve_special_mcp_config_path_with_db(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Option<PathBuf> {
    match tool.key.as_str() {
        // Hermes/dsh's file operations and runtime_location's Direct status use
        // these same DB-priority resolvers (custom > env > shell > default).
        // Without this branch, MCP sync would ignore a user-customized config dir.
        "hermes" => crate::coding::hermes::commands::get_hermes_root_path_info_from_db(db)
            .ok()
            .map(|info| PathBuf::from(info.path).join("config.yaml")),
        "dsh" => crate::coding::dsh::commands::get_dsh_root_path_info_from_db(db)
            .ok()
            .map(|info| PathBuf::from(info.path).join("cordis.patch.yml")),
        _ => None,
    }
}

pub fn resolve_mcp_config_path_with_db(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Option<PathBuf> {
    resolve_special_mcp_config_path_with_db(db, tool)
        .or_else(|| {
            crate::coding::runtime_location::get_tool_mcp_config_path_sync(db, &tool.key)
        })
        .or_else(|| resolve_mcp_config_path(tool))
}

pub async fn resolve_mcp_config_path_with_db_async(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Option<PathBuf> {
    match resolve_special_mcp_config_path_with_db(db, tool) {
        Some(path) => Some(path),
        None => crate::coding::runtime_location::get_tool_mcp_config_path_async(db, &tool.key)
            .await
            .or_else(|| resolve_mcp_config_path(tool)),
    }
}

/// Skills counterpart of `resolve_special_mcp_config_path_with_db`. Hermes is
/// the only tool here: its skills dir is `<hermes_root>/skills`, and the hermes
/// root comes from a DB-priority lookup rather than the generic module map.
fn resolve_special_skills_path_with_db(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Option<PathBuf> {
    match tool.key.as_str() {
        "hermes" => crate::coding::hermes::commands::get_hermes_root_path_info_from_db(db)
            .ok()
            .map(|info| PathBuf::from(info.path).join("skills")),
        _ => None,
    }
}

pub fn resolve_skills_path_with_db(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Option<PathBuf> {
    resolve_special_skills_path_with_db(db, tool)
        .or_else(|| crate::coding::runtime_location::get_tool_skills_path_sync(db, &tool.key))
        .or_else(|| resolve_skills_path(tool))
}

pub async fn resolve_skills_path_with_db_async(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> Option<PathBuf> {
    match resolve_special_skills_path_with_db(db, tool) {
        Some(path) => Some(path),
        None => crate::coding::runtime_location::get_tool_skills_path_async(db, &tool.key)
            .await
            .or_else(|| resolve_skills_path(tool)),
    }
}

pub fn is_tool_installed_with_db(db: &crate::db::SqliteDbState, tool: &RuntimeTool) -> bool {
    if tool.is_custom {
        return true;
    }

    if let Some(path) = resolve_mcp_config_path_with_db(db, tool) {
        if path.exists() {
            return true;
        }
        if let Some(parent) = path.parent() {
            if parent.exists() {
                return true;
            }
        }
    }

    if let Some(path) = resolve_skills_path_with_db(db, tool) {
        if path.exists() {
            return true;
        }
        if let Some(parent) = path.parent() {
            if parent.exists() {
                return true;
            }
        }
    }

    is_tool_installed(tool)
}

pub async fn is_tool_installed_with_db_async(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> bool {
    if tool.is_custom {
        return true;
    }

    if let Some(path) = resolve_mcp_config_path_with_db_async(db, tool).await {
        if path.exists() {
            return true;
        }
        if let Some(parent) = path.parent() {
            if parent.exists() {
                return true;
            }
        }
    }

    if let Some(path) = resolve_skills_path_with_db_async(db, tool).await {
        if path.exists() {
            return true;
        }
        if let Some(parent) = path.parent() {
            if parent.exists() {
                return true;
            }
        }
    }

    is_tool_installed(tool)
}

/// Get all tools (built-in + custom + plugin agents) as RuntimeTool.
///
/// Plugin agents declare `library.skills` / `library.mcp`; the converted
/// snapshot lives in [`super::plugin_registry`]. A key already present in the
/// static lists is skipped so a plugin cannot shadow a built-in or custom tool.
pub fn get_all_runtime_tools(custom_tools: &[CustomTool]) -> Vec<RuntimeTool> {
    let mut tools: Vec<RuntimeTool> = BUILTIN_TOOLS.iter().map(RuntimeTool::from).collect();

    for custom in custom_tools {
        tools.push(RuntimeTool::from(custom));
    }

    for plugin_tool in super::plugin_registry::get_plugin_runtime_tools() {
        if tools.iter().any(|tool| tool.key == plugin_tool.key) {
            continue;
        }
        tools.push(plugin_tool);
    }

    tools
}

/// Get tools that support Skills
pub fn get_skills_runtime_tools(custom_tools: &[CustomTool]) -> Vec<RuntimeTool> {
    get_all_runtime_tools(custom_tools)
        .into_iter()
        .filter(|t| t.relative_skills_dir.is_some())
        .collect()
}

/// Get tools that support MCP
pub fn get_mcp_runtime_tools(custom_tools: &[CustomTool]) -> Vec<RuntimeTool> {
    get_all_runtime_tools(custom_tools)
        .into_iter()
        .filter(|t| t.mcp_config_path.is_some())
        .collect()
}

/// Get installed tools that support Skills
pub fn get_installed_skills_tools(custom_tools: &[CustomTool]) -> Vec<RuntimeTool> {
    get_skills_runtime_tools(custom_tools)
        .into_iter()
        .filter(|t| is_tool_installed(t))
        .collect()
}

/// Get installed tools that support MCP
pub fn get_installed_mcp_tools(custom_tools: &[CustomTool]) -> Vec<RuntimeTool> {
    get_mcp_runtime_tools(custom_tools)
        .into_iter()
        .filter(|t| is_tool_installed(t))
        .collect()
}

/// Find a runtime tool by key
pub fn runtime_tool_by_key(key: &str, custom_tools: &[CustomTool]) -> Option<RuntimeTool> {
    get_all_runtime_tools(custom_tools)
        .into_iter()
        .find(|t| t.key == key)
}

/// Convert RuntimeTool to RuntimeToolDto with installation status
pub fn to_runtime_tool_dto(tool: &RuntimeTool) -> RuntimeToolDto {
    let installed = is_tool_installed(tool);
    let skills_path = resolve_skills_path(tool).map(|p| p.to_string_lossy().to_string());

    RuntimeToolDto {
        key: tool.key.clone(),
        display_name: tool.display_name.clone(),
        is_custom: tool.is_custom,
        installed,
        relative_skills_dir: tool.relative_skills_dir.clone(),
        skills_path,
        icon_url: tool.icon_url.clone(),
        supports_skills: tool.relative_skills_dir.is_some(),
        mcp_config_path: tool.mcp_config_path.as_ref().map(|p| to_platform_path(p)),
        mcp_config_format: tool.mcp_config_format.clone(),
        mcp_field: tool.mcp_field.clone(),
        supports_mcp: tool.mcp_config_path.is_some(),
    }
}

pub fn to_runtime_tool_dto_with_db(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> RuntimeToolDto {
    let installed = is_tool_installed_with_db(db, tool);
    let skills_path =
        resolve_skills_path_with_db(db, tool).map(|p| p.to_string_lossy().to_string());
    let mcp_config_path = resolve_mcp_config_path_with_db(db, tool)
        .map(|p| p.to_string_lossy().to_string())
        .or_else(|| tool.mcp_config_path.as_ref().map(|p| to_platform_path(p)));

    RuntimeToolDto {
        key: tool.key.clone(),
        display_name: tool.display_name.clone(),
        is_custom: tool.is_custom,
        installed,
        relative_skills_dir: tool.relative_skills_dir.clone(),
        skills_path,
        icon_url: tool.icon_url.clone(),
        supports_skills: tool.relative_skills_dir.is_some(),
        mcp_config_path,
        mcp_config_format: tool.mcp_config_format.clone(),
        mcp_field: tool.mcp_field.clone(),
        supports_mcp: tool.mcp_config_path.is_some(),
    }
}

pub async fn to_runtime_tool_dto_with_db_async(
    db: &crate::db::SqliteDbState,
    tool: &RuntimeTool,
) -> RuntimeToolDto {
    let installed = is_tool_installed_with_db_async(db, tool).await;
    let skills_path = resolve_skills_path_with_db_async(db, tool)
        .await
        .map(|p| p.to_string_lossy().to_string());
    let mcp_config_path = resolve_mcp_config_path_with_db_async(db, tool)
        .await
        .map(|p| p.to_string_lossy().to_string())
        .or_else(|| tool.mcp_config_path.as_ref().map(|p| to_platform_path(p)));

    RuntimeToolDto {
        key: tool.key.clone(),
        display_name: tool.display_name.clone(),
        is_custom: tool.is_custom,
        installed,
        relative_skills_dir: tool.relative_skills_dir.clone(),
        skills_path,
        icon_url: tool.icon_url.clone(),
        supports_skills: tool.relative_skills_dir.is_some(),
        mcp_config_path,
        mcp_config_format: tool.mcp_config_format.clone(),
        mcp_field: tool.mcp_field.clone(),
        supports_mcp: tool.mcp_config_path.is_some(),
    }
}

/// Get tool detection results
pub fn detect_all_tools(custom_tools: &[CustomTool]) -> Vec<ToolDetectionDto> {
    get_all_runtime_tools(custom_tools)
        .iter()
        .map(|tool| ToolDetectionDto {
            key: tool.key.clone(),
            display_name: tool.display_name.clone(),
            installed: is_tool_installed(tool),
            supports_skills: tool.relative_skills_dir.is_some(),
            supports_mcp: tool.mcp_config_path.is_some(),
        })
        .collect()
}
