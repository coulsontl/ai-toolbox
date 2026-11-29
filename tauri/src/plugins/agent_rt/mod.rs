//! CLI agent plugins.
//!
//! A `magpie.agent` package describes a CLI that AI Toolbox does not wire
//! natively: where it keeps its model, which other keys point it at the local
//! gateway, and two pure functions (`connect`, optionally `formatModels` /
//! `diagnose`). The Rust host reads and writes every file after validating
//! the declared paths; the JavaScript never touches the filesystem or network.
//!
//! The built-in Antigravity App package is embedded in the binary and
//! materialised under `<app_data>/plugins/agents/builtin/` so users can read
//! its source while still getting the official wiring without a download.

pub mod sandbox;
pub mod store;

/// Discover built-in and marketplace agents for a live `PluginManager`.
pub fn discovery_for_manager(
    manager: &super::PluginManager,
) -> Result<AgentDiscovery, String> {
    let plugins = super::store::list_installed_plugins(manager.db())?;
    let home = home_dir()?;
    Ok(discover_all(manager.paths(), &home, &plugins))
}

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{installer, types::InstalledPluginRecord};
use crate::plugins::paths::PluginPaths;

pub const AGENT_ID_MAX_CHARS: usize = 40;
pub const AGENT_FILE_FORMATS: &[&str] = &["json", "jsonc", "toml", "yaml", "env"];

const BUILTIN_ANTIGRAVITY_PACKAGE_JSON: &str = include_str!(
    "../../../resources/builtin_agents/antigravity-app/package.json"
);
const BUILTIN_ANTIGRAVITY_AGENT_JS: &str =
    include_str!("../../../resources/builtin_agents/antigravity-app/agent.js");

/// Where an agent package came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentSource {
    Builtin,
    /// Installed marketplace package id.
    Plugin(String),
}

impl AgentSource {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Plugin(_) => "plugin",
        }
    }

    pub fn plugin_id(&self) -> Option<&str> {
        match self {
            Self::Builtin => None,
            Self::Plugin(id) => Some(id),
        }
    }
}

/// Card style an agent CLI renders with. The host only knows the three fixed
/// provider-card variants; an unknown value falls back to `codex`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentUi {
    pub card_style: String,
    pub supports_model_catalog: bool,
    pub supports_model_fetch: bool,
    pub supports_failover: bool,
}

impl Default for AgentUi {
    fn default() -> Self {
        Self {
            card_style: "codex".to_string(),
            supports_model_catalog: true,
            supports_model_fetch: false,
            supports_failover: false,
        }
    }
}

impl AgentUi {
    fn normalized(mut self) -> Self {
        self.card_style = match self.card_style.trim().to_ascii_lowercase().as_str() {
            "claude" => "claude".to_string(),
            "opencode" => "opencode".to_string(),
            _ => "codex".to_string(),
        };
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentGatewayConfig {
    /// `chat` | `responses` | `anthropic` | `gemini`.
    pub protocol: String,
    /// `passthrough` | `mapped`.
    pub model_routing: String,
    pub usage_group: Option<String>,
}

impl Default for AgentGatewayConfig {
    fn default() -> Self {
        Self {
            protocol: "chat".to_string(),
            model_routing: "passthrough".to_string(),
            usage_group: None,
        }
    }
}

impl AgentGatewayConfig {
    fn normalized(mut self) -> Self {
        self.protocol = match self.protocol.trim().to_ascii_lowercase().as_str() {
            "responses" => "responses".to_string(),
            "anthropic" => "anthropic".to_string(),
            "gemini" => "gemini".to_string(),
            _ => "chat".to_string(),
        };
        self.model_routing = match self.model_routing.trim().to_ascii_lowercase().as_str() {
            "mapped" => "mapped".to_string(),
            _ => "passthrough".to_string(),
        };
        self.usage_group = self
            .usage_group
            .map(|group| group.trim().to_string())
            .filter(|group| !group.is_empty());
        self
    }
}

/// One config file the agent owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentFileSpec {
    pub id: String,
    /// Expanded absolute path (always under the user's home directory).
    pub path: PathBuf,
    /// The path as written in the plugin, for display.
    pub display_path: String,
    /// `json` | `jsonc` | `toml` | `yaml` | `env`.
    pub format: String,
    pub primary: bool,
}

/// A safe existence probe. The host evaluates these itself; plugins never see
/// file contents or environment values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentProbe {
    pub id: String,
    /// `file` | `env`.
    pub kind: String,
    pub path: Option<PathBuf>,
    pub display_path: Option<String>,
    pub names: Vec<String>,
}

/// Library paths the package declares. Only metadata this iteration; the host
/// does not write instructions/MCP/skills yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentLibrary {
    pub instructions: Option<String>,
    pub mcp: Option<String>,
    pub mcp_format: Option<String>,
    pub skills: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AgentManifest {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub description: String,
    pub version: String,
    pub notice: String,
    pub source: AgentSource,
    pub root: PathBuf,
    pub entry: PathBuf,
    /// Home directory the package was parsed against. Writable paths are
    /// validated again against this value at read/write time.
    pub home: PathBuf,
    pub files: Vec<AgentFileSpec>,
    /// Dotted path where the selected model is written into the primary file.
    pub model_key: Option<String>,
    /// Prefix the agent needs before the model id (Magpie's `prefix`).
    pub prefix: String,
    pub ui: AgentUi,
    pub gateway: AgentGatewayConfig,
    pub probes: Vec<AgentProbe>,
    pub library: Option<AgentLibrary>,
}

impl AgentManifest {
    pub fn primary_file(&self) -> Option<&AgentFileSpec> {
        self.files.iter().find(|file| file.primary).or_else(|| self.files.first())
    }

    pub fn file_by_id(&self, id: &str) -> Option<&AgentFileSpec> {
        self.files.iter().find(|file| file.id == id)
    }

    /// Runtime `cli_key` used by `cli_provider` / `cli_config` rows and the
    /// `app_type` column. The colon is never part of a built-in CLI key.
    pub fn cli_key(&self) -> String {
        format!("agent:{}", self.id)
    }
}

/// One agent's DTO for the frontend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCliInfo {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub description: String,
    pub version: String,
    pub notice: String,
    pub source: String,
    pub plugin_id: Option<String>,
    pub enabled: bool,
    pub ui: AgentUi,
    pub gateway: AgentGatewayConfig,
    pub files: Vec<AgentFileInfo>,
    pub probes: Vec<AgentProbeInfo>,
    pub library: Option<AgentLibrary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentFileInfo {
    pub id: String,
    pub path: String,
    /// Absolute path after `~` / environment expansion. Frontends need this
    /// for "open folder"; `path` keeps the package's display spelling.
    pub resolved_path: String,
    pub format: String,
    pub exists: bool,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProbeInfo {
    pub id: String,
    pub kind: String,
    pub target: String,
    pub exists: bool,
}

impl AgentCliInfo {
    pub fn from_manifest(manifest: &AgentManifest, enabled: bool) -> Self {
        Self {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            icon: manifest.icon.clone(),
            description: manifest.description.clone(),
            version: manifest.version.clone(),
            notice: manifest.notice.clone(),
            source: manifest.source.kind().to_string(),
            plugin_id: manifest.source.plugin_id().map(str::to_string),
            enabled,
            ui: manifest.ui.clone(),
            gateway: manifest.gateway.clone(),
            files: manifest
                .files
                .iter()
                .map(|file| AgentFileInfo {
                    id: file.id.clone(),
                    path: file.display_path.clone(),
                    resolved_path: file.path.to_string_lossy().to_string(),
                    format: file.format.clone(),
                    exists: file.path.exists(),
                    primary: file.primary,
                })
                .collect(),
            probes: manifest
                .probes
                .iter()
                .map(|probe| AgentProbeInfo {
                    id: probe.id.clone(),
                    kind: probe.kind.clone(),
                    target: probe
                        .display_path
                        .clone()
                        .or_else(|| Some(probe.names.join(", ")))
                        .unwrap_or_default(),
                    exists: evaluate_probe(probe),
                })
                .collect(),
            library: manifest.library.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct AgentDiscovery {
    pub agents: Vec<AgentManifest>,
    pub errors: Vec<AgentLoadError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLoadError {
    pub source: String,
    pub message: String,
}

pub fn evaluate_probe(probe: &AgentProbe) -> bool {
    match probe.kind.as_str() {
        "env" => probe
            .names
            .iter()
            .any(|name| env::var(name).is_ok_and(|value| !value.trim().is_empty())),
        _ => probe.path.as_ref().is_some_and(|path| path.exists()),
    }
}

pub fn home_dir() -> Result<PathBuf, String> {
    for name in ["USERPROFILE", "HOME"] {
        if let Ok(value) = env::var(name) {
            let value = value.trim();
            if !value.is_empty() {
                return Ok(PathBuf::from(value));
            }
        }
    }
    Err("Cannot resolve the user home directory".to_string())
}

fn expand_home(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Agent config path is empty".to_string());
    }
    let expanded = if trimmed == "~" {
        home.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\")) {
        home.join(rest)
    } else if let Some(rest) = trimmed
        .strip_prefix("$HOME/")
        .or_else(|| trimmed.strip_prefix("$HOME\\"))
    {
        home.join(rest)
    } else if trimmed == "$HOME" {
        home.to_path_buf()
    } else {
        PathBuf::from(trimmed)
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        home.join(expanded)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                return Err(format!(
                    "Agent config path '{}' must not contain '..'",
                    raw.trim()
                ));
            }
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    if !normalized.starts_with(home) {
        return Err(format!(
            "Agent config path '{}' must stay inside the user's home directory",
            raw.trim()
        ));
    }
    Ok(normalized)
}

/// Expand a read-only probe path. Unlike writable config paths, probes may
/// point outside the user's home (administrator policy files, system paths)
/// and may use environment variables such as `%ProgramData%`.
fn expand_probe_path(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Agent probe path is empty".to_string());
    }
    let expanded = expand_environment_variables(trimmed);
    let expanded = if expanded == "~" {
        home.to_path_buf()
    } else if let Some(rest) = expanded
        .strip_prefix("~/")
        .or_else(|| expanded.strip_prefix("~\\"))
    {
        home.join(rest)
    } else if expanded == "$HOME" || expanded.eq_ignore_ascii_case("%USERPROFILE%") {
        home.to_path_buf()
    } else {
        PathBuf::from(&expanded)
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        home.join(expanded)
    };
    let normalized = normalize_without_parent(absolute, raw.trim())?;
    Ok(normalized)
}

/// Expand `%VAR%`, `$VAR`, and `${VAR}` in a probe path. Unknown variables are
/// left untouched so a Windows path evaluated on macOS simply does not exist.
fn expand_environment_variables(raw: &str) -> String {
    let mut value = raw.replace("%USERPROFILE%", &home_dir_for_expansion());
    let mut rest = value.as_str();
    let mut output = String::new();
    while let Some(start) = rest.find('%') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            break;
        };
        let name = &after[..end];
        if !name.is_empty() && name.chars().all(|character| character.is_ascii_alphanumeric() || character == '_') {
            if let Ok(replacement) = std::env::var(name) {
                output.push_str(&rest[..start]);
                output.push_str(&replacement);
                rest = &after[end + 1..];
                continue;
            }
        }
        output.push_str(&rest[..start + 1]);
        rest = after;
    }
    output.push_str(rest);
    value = output;

    // `$NAME` / `${NAME}` (POSIX shells and launchd-style configs).
    let mut output = String::new();
    let mut chars = value.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '$' {
            output.push(character);
            continue;
        }
        let braced = chars.peek() == Some(&'{');
        if braced {
            chars.next();
        }
        let mut name = String::new();
        while let Some(next) = chars.peek().copied() {
            if next.is_ascii_alphanumeric() || next == '_' {
                name.push(next);
                chars.next();
            } else {
                break;
            }
        }
        if braced {
            if chars.peek() == Some(&'}') {
                chars.next();
            } else {
                output.push('$');
                output.push('{');
                output.push_str(&name);
                continue;
            }
        }
        if !name.is_empty() {
            if let Ok(replacement) = std::env::var(&name) {
                output.push_str(&replacement);
                continue;
            }
        }
        output.push('$');
        output.push_str(&name);
    }
    output
}

fn home_dir_for_expansion() -> String {
    home_dir().unwrap_or_default().to_string_lossy().to_string()
}

fn normalize_without_parent(absolute: PathBuf, raw: &str) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::ParentDir => {
                return Err(format!("Agent path '{raw}' must not contain '..'"));
            }
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

/// Writable config files must stay inside the user's home and must not target
/// credential stores or shell startup files. This runs at manifest parse time
/// and again before every read/write.
pub fn validate_writable_path(path: &Path, home: &Path) -> Result<(), String> {
    if !path.starts_with(home) {
        return Err(format!(
            "Agent config path '{}' must stay inside the user's home directory",
            path.display()
        ));
    }
    let relative = path
        .strip_prefix(home)
        .map_err(|_| "Agent config path must stay inside the user's home directory".to_string())?;
    for component in relative.components() {
        let name = component.as_os_str().to_string_lossy();
        let lower = name.to_ascii_lowercase();
        let blocked = matches!(
            lower.as_str(),
            ".ssh"
                | ".aws"
                | ".gnupg"
                | ".kube"
                | ".bashrc"
                | ".zshrc"
                | ".profile"
                | ".gitconfig"
                | "start menu"
                | "startup"
        );
        if blocked {
            return Err(format!(
                "Agent config path '{}' targets a protected file or directory",
                path.display()
            ));
        }
    }
    ensure_no_symlink_escape(path, home)
}

fn ensure_no_symlink_escape(path: &Path, home: &Path) -> Result<(), String> {
    // `~/.gemini/config/config.json` usually does not exist before the first
    // takeover, and on a fresh machine even `home` may be missing. Resolve the
    // longest existing prefix and re-append the missing tail, so the two
    // canonical paths stay comparable without requiring the target to exist.
    let canonical_home = canonicalize_allow_missing(home)?;
    let canonical_path = canonicalize_allow_missing(path)?;
    if !canonical_path.starts_with(&canonical_home) {
        return Err(format!(
            "Agent config path '{}' resolves outside the user's home directory",
            path.display()
        ));
    }
    Ok(())
}

fn canonicalize_allow_missing(path: &Path) -> Result<PathBuf, String> {
    let mut missing = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match current.canonicalize() {
            Ok(canonical) => {
                let mut resolved = canonical;
                for part in missing.iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(error) => {
                let Some(name) = current.file_name().map(|name| name.to_os_string()) else {
                    return Err(format!("Cannot resolve '{}': {error}", path.display()));
                };
                missing.push(name);
                if !current.pop() {
                    return Err(format!("Cannot resolve '{}': {error}", path.display()));
                }
            }
        }
    }
}

pub fn is_valid_agent_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    id.chars().count() <= AGENT_ID_MAX_CHARS
        && id
            .chars()
            .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_' || character == '-')
}

fn normalize_format(raw: Option<&str>, path: &Path) -> String {
    if let Some(format) = raw.map(str::trim).filter(|format| !format.is_empty()) {
        let format = format.to_ascii_lowercase();
        if AGENT_FILE_FORMATS.contains(&format.as_str()) {
            return format;
        }
    }
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jsonc") => "jsonc".to_string(),
        Some("toml") => "toml".to_string(),
        Some("yaml" | "yml") => "yaml".to_string(),
        Some("env") => "env".to_string(),
        _ => "json".to_string(),
    }
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Build a manifest from the exported `agent` object.
pub fn manifest_from_agent_value(
    root: &Path,
    entry: &Path,
    agent: &Value,
    home: &Path,
    source: AgentSource,
    version: String,
) -> Result<AgentManifest, String> {
    let id = string_field(agent, "id").ok_or_else(|| "agent.id is required".to_string())?;
    if !is_valid_agent_id(&id) {
        return Err(format!(
            "agent.id '{id}' must match ^[a-z0-9][a-z0-9_-]{{0,39}}$"
        ));
    }
    let name = string_field(agent, "name").unwrap_or_else(|| id.clone());
    let mut files = Vec::new();
    if let Some(entries) = agent.get("files").and_then(Value::as_array) {
        for (index, entry) in entries.iter().enumerate() {
            let Some(raw_path) = string_field(entry, "path") else {
                return Err(format!("agent.files[{index}].path is required"));
            };
            let id = string_field(entry, "id").unwrap_or_else(|| format!("file{}", index + 1));
            let path = expand_home(&raw_path, home)?;
            validate_writable_path(&path, home)?;
            let format = normalize_format(string_field(entry, "format").as_deref(), &path);
            files.push(AgentFileSpec {
                id,
                path,
                display_path: raw_path,
                format,
                primary: entry.get("primary").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    if files.is_empty() {
        if let Some(config) = string_field(agent, "config") {
            let path = expand_home(&config, home)?;
            validate_writable_path(&path, home)?;
            let format = normalize_format(None, &path);
            files.push(AgentFileSpec {
                id: "config".to_string(),
                path,
                display_path: config,
                format,
                primary: true,
            });
        }
    }
    if files.is_empty() {
        return Err("agent.config or agent.files is required".to_string());
    }
    let primary_index = files.iter().position(|file| file.primary).unwrap_or(0);
    for (index, file) in files.iter_mut().enumerate() {
        file.primary = index == primary_index;
    }
    let ids: std::collections::BTreeSet<&str> = files.iter().map(|file| file.id.as_str()).collect();
    if ids.len() != files.len() {
        return Err("agent.files ids must be unique".to_string());
    }

    let ui = serde_json::from_value::<AgentUi>(agent.get("ui").cloned().unwrap_or(Value::Null))
        .unwrap_or_default()
        .normalized();
    let gateway =
        serde_json::from_value::<AgentGatewayConfig>(agent.get("gateway").cloned().unwrap_or(Value::Null))
            .unwrap_or_default()
            .normalized();
    let probes = parse_probes(agent.get("probes"), home)?;
    let library = agent
        .get("library")
        .cloned()
        .and_then(|value| serde_json::from_value::<AgentLibrary>(value).ok());

    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let entry = entry
        .canonicalize()
        .map_err(|error| format!("Failed to resolve agent entry '{}': {error}", entry.display()))?;
    if !entry.starts_with(&root) {
        return Err("agent entry must stay inside its package directory".to_string());
    }

    Ok(AgentManifest {
        id,
        name,
        icon: string_field(agent, "icon").unwrap_or_default(),
        description: string_field(agent, "description").unwrap_or_default(),
        version,
        notice: string_field(agent, "notice").unwrap_or_default(),
        source,
        root,
        entry,
        home: home.to_path_buf(),
        files,
        model_key: string_field(agent, "model"),
        prefix: string_field(agent, "prefix").unwrap_or_default(),
        ui,
        gateway,
        probes,
        library,
    })
}

fn parse_probes(value: Option<&Value>, home: &Path) -> Result<Vec<AgentProbe>, String> {
    let Some(entries) = value.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut probes = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let id = string_field(entry, "id").unwrap_or_else(|| format!("probe{}", index + 1));
        let kind = string_field(entry, "kind").unwrap_or_else(|| "file".to_string());
        match kind.as_str() {
            "env" => {
                let names = entry
                    .get("names")
                    .and_then(Value::as_array)
                    .map(|values| {
                        values
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if names.is_empty() {
                    return Err(format!("agent.probes[{index}] env probe needs names"));
                }
                probes.push(AgentProbe {
                    id,
                    kind,
                    path: None,
                    display_path: None,
                    names,
                });
            }
            _ => {
                let raw_path = string_field(entry, "path")
                    .ok_or_else(|| format!("agent.probes[{index}].path is required"))?;
                let path = expand_probe_path(&raw_path, home)?;
                probes.push(AgentProbe {
                    id,
                    kind: "file".to_string(),
                    path: Some(path),
                    display_path: Some(raw_path),
                    names: Vec::new(),
                });
            }
        }
    }
    Ok(probes)
}

/// Resolve the module named by `magpie.agent`.
fn resolve_agent_entry(root: &Path, marker: &Value) -> Result<PathBuf, String> {
    let relative = match marker {
        Value::String(value) if !value.trim().is_empty() => Some(value.trim().to_string()),
        Value::Object(object) => object
            .get("entry")
            .or_else(|| object.get("path"))
            .and_then(Value::as_str)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
        _ => None,
    };
    if let Some(relative) = relative {
        if relative.starts_with('/') || relative.contains('\\') || relative.contains("..") {
            return Err(format!("magpie.agent '{}' must be a relative file", relative));
        }
        let path = root.join(&relative);
        if !path.is_file() {
            return Err(format!("magpie.agent '{}' does not exist", relative));
        }
        return Ok(path);
    }
    // Marker `true` or an object without a path: find a `*.agent.js/.mjs`.
    let entries = fs::read_dir(root)
        .map_err(|error| format!("Failed to read plugin directory: {error}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".agent.js") || name.ends_with(".agent.mjs") {
            return Ok(entry.path());
        }
    }
    Err("No magpie.agent entry file found".to_string())
}

fn plugin_entry_and_marker(root: &Path) -> Result<(PathBuf, String), String> {
    if root.is_file() {
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        if name.to_ascii_lowercase().ends_with(".agent.js")
            || name.to_ascii_lowercase().ends_with(".agent.mjs")
        {
            return Ok((root.to_path_buf(), String::new()));
        }
        return Err("A single-file agent plugin must end with .agent.js or .agent.mjs".to_string());
    }
    let package_json_path = root.join("package.json");
    let bytes = fs::read(&package_json_path)
        .map_err(|error| format!("Failed to read '{}': {error}", package_json_path.display()))?;
    let package: Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Invalid package.json: {error}"))?;
    let marker = package
        .pointer("/magpie/agent")
        .cloned()
        .ok_or_else(|| "package.json does not declare magpie.agent".to_string())?;
    let version = package
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let entry = resolve_agent_entry(root, &marker)?;
    Ok((entry, version))
}

/// Load one agent package directory (or single `*.agent.js` file).
pub fn load_agent_package(
    root: &Path,
    home: &Path,
    source: AgentSource,
) -> Result<AgentManifest, String> {
    let (entry, version) = plugin_entry_and_marker(root)?;
    let definition = sandbox::read_agent_definition(&entry)?;
    manifest_from_agent_value(root, &entry, &definition, home, source, version)
}

pub fn discover_installed_plugin_agents(
    paths: &PluginPaths,
    home: &Path,
    plugins: &[InstalledPluginRecord],
) -> AgentDiscovery {
    let mut discovery = AgentDiscovery::default();
    for plugin in plugins {
        if !plugin.enabled || !plugin.contributions.has_agent {
            continue;
        }
        let root = installer::plugin_target_path(paths, plugin);
        match load_agent_package(&root, home, AgentSource::Plugin(plugin.id.clone())) {
            Ok(manifest) => discovery.agents.push(manifest),
            Err(error) => discovery.errors.push(AgentLoadError {
                source: format!("plugin:{}", plugin.id),
                message: error,
            }),
        }
    }
    discovery
}

fn write_embedded_file(path: &Path, content: &str) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create '{}': {error}", parent.display()))?;
    }
    let temporary = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default()
    ));
    fs::write(&temporary, content)
        .map_err(|error| format!("Failed to write '{}': {error}", temporary.display()))?;
    fs::rename(&temporary, path)
        .map_err(|error| format!("Failed to install '{}': {error}", path.display()))
}

/// Materialise the embedded built-in agents and return their manifests.
pub fn ensure_and_discover_builtin_agents(
    paths: &PluginPaths,
    home: &Path,
) -> AgentDiscovery {
    let mut discovery = AgentDiscovery::default();
    let builtin = [
        (
            "antigravity-app",
            BUILTIN_ANTIGRAVITY_PACKAGE_JSON,
            BUILTIN_ANTIGRAVITY_AGENT_JS,
        ),
    ];
    for (folder, package_json, agent_js) in builtin {
        let root = paths.builtin_agents_dir().join(folder);
        if let Err(error) = write_embedded_file(&root.join("package.json"), package_json) {
            discovery.errors.push(AgentLoadError {
                source: format!("builtin:{folder}"),
                message: error,
            });
            continue;
        }
        if let Err(error) = write_embedded_file(&root.join("agent.js"), agent_js) {
            discovery.errors.push(AgentLoadError {
                source: format!("builtin:{folder}"),
                message: error,
            });
            continue;
        }
        match load_agent_package(&root, home, AgentSource::Builtin) {
            Ok(manifest) => discovery.agents.push(manifest),
            Err(error) => discovery.errors.push(AgentLoadError {
                source: format!("builtin:{folder}"),
                message: error,
            }),
        }
    }
    discovery
}

/// Built-in plus installed marketplace agents, in a stable order.
pub fn discover_all(
    paths: &PluginPaths,
    home: &Path,
    plugins: &[InstalledPluginRecord],
) -> AgentDiscovery {
    let mut discovery = ensure_and_discover_builtin_agents(paths, home);
    let installed = discover_installed_plugin_agents(paths, home, plugins);
    for agent in installed.agents {
        // A marketplace package that reuses a built-in id must not shadow it.
        if !discovery.agents.iter().any(|existing| existing.id == agent.id) {
            discovery.agents.push(agent);
        }
    }
    discovery.errors.extend(installed.errors);
    discovery.agents.sort_by(|left, right| {
        (left.source != AgentSource::Builtin, &left.name).cmp(&(right.source != AgentSource::Builtin, &right.name))
    });
    discovery
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value, home: &Path) -> Result<AgentManifest, String> {
        let root = home.join("package");
        std::fs::create_dir_all(&root).unwrap();
        let entry = root.join("agent.js");
        std::fs::write(&entry, "export const agent = {}").unwrap();
        manifest_from_agent_value(&root, &entry, &value, home, AgentSource::Builtin, "1.0.0".into())
    }

    #[test]
    fn magpie_agent_fields_become_files_and_cli_key() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "aider_like",
                "name": "Aider",
                "config": "~/.aider.conf.yml",
                "model": "model",
                "prefix": "openai/",
                "ui": { "cardStyle": "claude" },
                "gateway": { "protocol": "anthropic", "modelRouting": "mapped" }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(manifest.cli_key(), "agent:aider_like");
        assert_eq!(manifest.files.len(), 1);
        assert_eq!(manifest.files[0].format, "yaml");
        assert!(manifest.files[0].primary);
        assert_eq!(manifest.model_key.as_deref(), Some("model"));
        assert_eq!(manifest.prefix, "openai/");
        assert_eq!(manifest.ui.card_style, "claude");
        assert_eq!(manifest.gateway.protocol, "anthropic");
    }

    #[test]
    fn files_win_over_config_and_a_single_primary_is_forced() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "double",
                "config": "~/.double/ignored.json",
                "files": [
                    { "id": "a", "path": "~/.double/a.json", "format": "json" },
                    { "id": "b", "path": "~/.double/b.json", "format": "json" }
                ]
            }),
            &home,
        )
        .unwrap();
        assert_eq!(manifest.files.len(), 2);
        assert!(manifest.files[0].primary);
        assert!(!manifest.files[1].primary);
    }

    #[test]
    fn invalid_ids_and_empty_paths_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        assert!(parse(json!({ "id": "Bad Id", "config": "~/.x.json" }), &home).is_err());
        assert!(parse(json!({ "id": "empty" }), &home).is_err());
    }

    #[test]
    fn the_builtin_antigravity_agent_is_discoverable() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let paths = PluginPaths::new(temp.path().join("app-data"));
        let discovery = ensure_and_discover_builtin_agents(&paths, &home);
        assert!(
            discovery.errors.is_empty(),
            "{}",
            discovery
                .errors
                .iter()
                .map(|error| format!("{}: {}", error.source, error.message))
                .collect::<Vec<_>>()
                .join("; ")
        );
        let agent = discovery
            .agents
            .iter()
            .find(|agent| agent.id == "antigravity_app")
            .expect("builtin agent");
        assert_eq!(agent.files.len(), 2);
        assert_eq!(agent.ui.card_style, "codex");
        assert!(agent.ui.supports_model_fetch);
        assert!(!agent.ui.supports_failover);
        assert_eq!(agent.gateway.protocol, "chat");
        assert_eq!(agent.gateway.usage_group.as_deref(), Some("antigravity"));
        // The Windows probe keeps both backslashes; a single `\A` in the JS
        // source silently collapsed the path to `%ProgramData%Antigravity...`.
        assert!(agent.probes.iter().any(|probe| {
            probe.id == "admin_settings_programdata"
                && probe.display_path.as_deref()
                    == Some("%ProgramData%\\Antigravity\\admin_settings.json")
        }));
        assert_eq!(agent.gateway.usage_group.as_deref(), Some("antigravity"));
        assert!(paths.builtin_agents_dir().join("antigravity-app/agent.js").is_file());

        // Execute the shipped module once: a syntax error or a regression that
        // rewrites `gateway.url` to the `/v1` base would otherwise only show up
        // when a user applies the agent.
        let connected = sandbox::call_connect(
            &agent.entry,
            &json!({
                "gateway": {
                    "url": "http://127.0.0.1:3425/agent/antigravity_app",
                    "v1": "http://127.0.0.1:3425/agent/antigravity_app/v1",
                    "key": "k"
                },
                "model": "demo-model",
                "models": [],
                "config": null,
                "base": { "files": {} },
                "agent": { "id": "antigravity_app", "name": "Antigravity App" }
            }),
        )
        .expect("builtin connect runs")
        .expect("builtin connect returns patches");
        let files = connected.get("files").expect("files patch");
        for file_id in ["main", "legacy"] {
            assert_eq!(
                files[file_id]["set"]["gateway.url"],
                "http://127.0.0.1:3425/agent/antigravity_app"
            );
            assert_eq!(files[file_id]["set"]["models.defaultModelId"], "demo-model");
        }
        assert!(files["main"]["set"]["models.listSource"]
            .as_str()
            .is_some_and(|value| value.ends_with("/v1/models?format=antigravity")));

        let formatted = sandbox::call_format_models(
            &agent.entry,
            &json!({
                "models": [{ "id": "m1", "name": "M1", "maxTokens": 100, "maxOutputTokens": 10 }],
                "query": { "format": "antigravity" }
            }),
        )
        .expect("formatModels runs")
        .expect("formatModels returns a value");
        assert_eq!(formatted["list"][0]["modelId"], "m1");
        assert!(sandbox::call_format_models(
            &agent.entry,
            &json!({ "models": [], "query": { "format": "other" } }),
        )
        .expect("formatModels runs for another format")
        .is_none());

        let notices = sandbox::call_diagnose(&agent.entry, &json!({ "probes": [] }))
            .expect("diagnose runs")
            .expect("diagnose returns notices");
        let notices = notices.as_array().expect("notice array");
        assert!(!notices.is_empty());
        assert!(notices[0]["title"]["zh"].is_string());
        assert!(notices[0]["message"]["en"].is_string());
    }

    #[test]
    fn paths_outside_home_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let result = parse(json!({ "id": "outside", "config": "/etc/passwd" }), &home);
        assert!(result.is_err());
    }

    #[test]
    fn writable_paths_reject_credential_and_shell_files() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        for path in [
            "~/.ssh/config",
            "~/.aws/credentials",
            "~/.gnupg/gpg.conf",
            "~/.kube/config",
            "~/.bashrc",
            "~/.zshrc",
            "~/.profile",
            "~/.gitconfig",
            "~/AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/app.json",
        ] {
            let result = parse(json!({ "id": "blocked", "config": path }), &home);
            assert!(result.is_err(), "{path} must be rejected");
        }
    }

    #[test]
    fn read_only_probes_may_point_outside_home_but_not_escape_with_parent_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let outside = temp.path().join("policy/admin_settings.json");
        std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
        std::fs::write(&outside, "{}").unwrap();

        let manifest = parse(
            json!({
                "id": "probes",
                "config": "~/.probe.json",
                "probes": [
                    { "id": "system", "kind": "file", "path": outside.to_string_lossy() },
                    { "id": "env", "kind": "file", "path": "%ProgramData%\\Antigravity\\admin_settings.json" }
                ]
            }),
            &home,
        )
        .unwrap();
        assert!(manifest.probes[0].path.as_ref().unwrap().exists());
        assert!(manifest.probes[1].path.as_ref().unwrap().is_absolute());

        let escape = parse(
            json!({
                "id": "escape",
                "config": "~/.probe.json",
                "probes": [{ "id": "relative", "kind": "file", "path": "../escape.json" }]
            }),
            &home,
        );
        assert!(escape.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn writable_paths_reject_a_symlink_that_escapes_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("link")).unwrap();
        let result = parse(json!({ "id": "symlink", "config": "~/link/config.json" }), &home);
        assert!(result.is_err());
    }
}
