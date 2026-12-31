//! CLI agent plugins.
//!
//! A `magpie.agent` package describes a CLI that AI Toolbox does not wire
//! natively: where it keeps its model, which other keys point it at the local
//! gateway, and two pure functions (`connect`, optionally `formatModels` /
//! `diagnose`). The Rust host reads and writes every file after validating
//! the declared paths; the JavaScript never touches the filesystem or network.
//!
//! The built-in Antigravity package is embedded in the binary and
//! materialised under `<app_data>/plugins/agents/builtin/` so users can read
//! its source while still getting the official wiring without a download.

pub mod sandbox;
pub mod store;

/// Discover built-in and marketplace agents for a live `PluginManager`.
///
/// The manager caches discovery results in [`AgentRegistry`], so gateway model
/// catalog requests do not compile every agent package again.
pub fn discovery_for_manager(
    manager: &super::PluginManager,
) -> Result<AgentDiscovery, String> {
    // One-time (idempotent) upgrade of the pre-shared-scope Antigravity data.
    // A migration failure must not hide every agent, so it is logged and the
    // discovery continues from whatever is still readable.
    manager
        .agents()
        .ensure_antigravity_migrated(manager.db(), manager.paths());
    manager.agents().discover(manager.db(), manager.paths())
}

use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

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
const BUILTIN_ANTIGRAVITY_CLI_PACKAGE_JSON: &str = include_str!(
    "../../../resources/builtin_agents/antigravity-cli/package.json"
);
const BUILTIN_ANTIGRAVITY_CLI_AGENT_JS: &str =
    include_str!("../../../resources/builtin_agents/antigravity-cli/agent.js");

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
    /// `None` defaults to showing the top CLI tab when `files` is non-empty and
    /// hiding it for usage-only collectors (no `config`/`files`). Setting
    /// `false` explicitly hides the top tab even when placeholder `config`/`files`
    /// are declared for backward compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_tab: Option<bool>,
}

impl Default for AgentUi {
    fn default() -> Self {
        Self {
            card_style: "codex".to_string(),
            supports_model_catalog: true,
            supports_model_fetch: false,
            supports_failover: false,
            show_tab: None,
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

/// Library paths the package declares. Skills and MCP declarations feed the
/// process-wide runtime tool registry (Skills / MCP pages); instructions feed
/// the global prompt presets.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentLibrary {
    pub instructions: Option<String>,
    pub mcp: Option<String>,
    pub mcp_format: Option<String>,
    pub skills: Option<String>,
    /// Field name holding the MCP server map when it is not `mcpServers`.
    pub mcp_field: Option<String>,
    /// Copy skill directories instead of linking them.
    pub skills_force_copy: bool,
    /// Existing directory used as the "installed" probe for Skills/MCP.
    pub detect_dir: Option<String>,
    /// Multiple writable global-rule files (layered CLIs such as Antigravity).
    /// When non-empty it replaces `instructions` as the prompt target list.
    pub instruction_targets: Vec<String>,
    /// Read-only globs scanned for local rule files (display only).
    pub extra_rule_globs: Vec<String>,
}

impl AgentLibrary {
    fn normalized(mut self) -> Self {
        self.instructions = self
            .instructions
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.mcp = self
            .mcp
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.mcp_format = self
            .mcp_format
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        self.skills = self
            .skills
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.mcp_field = self
            .mcp_field
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.detect_dir = self
            .detect_dir
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.instruction_targets = normalize_path_list(self.instruction_targets);
        self.extra_rule_globs = normalize_path_list(self.extra_rule_globs);
        self
    }
}

fn normalize_path_list(values: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && seen.insert(value.clone()))
        .collect()
}

/// Where the agent keeps its data. `file` (the default) means every state file
/// is declared individually; `rootDir` points at a single directory (for
/// example a CLI home) whose location may be overridden by an environment
/// variable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentStorageConfig {
    /// `file` | `rootDir`.
    pub kind: String,
    /// Default root directory (supports `~`, `$VAR`, `%VAR%`).
    pub root_dir: Option<String>,
    /// Environment variable that overrides `rootDir` when non-empty.
    pub root_dir_env: Option<String>,
    /// Shared provider scope. Unset means `agent:<id>`.
    pub provider_scope: Option<String>,
    /// Shared takeover manifest scope. Unset means `<id>`.
    pub takeover_scope: Option<String>,
    /// Shared prompt-preset scope. Unset means `agent:<id>`.
    pub prompt_scope: Option<String>,
    /// Shared official-account scope. Unset means `<id>`.
    pub official_account_scope: Option<String>,
}

impl Default for AgentStorageConfig {
    fn default() -> Self {
        Self {
            kind: "file".to_string(),
            root_dir: None,
            root_dir_env: None,
            provider_scope: None,
            takeover_scope: None,
            prompt_scope: None,
            official_account_scope: None,
        }
    }
}

impl AgentStorageConfig {
    fn normalized(mut self) -> Self {
        self.kind = match self.kind.trim().to_ascii_lowercase().as_str() {
            "rootdir" => "rootDir".to_string(),
            _ => "file".to_string(),
        };
        self.root_dir = self
            .root_dir
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.root_dir_env = self
            .root_dir_env
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.provider_scope = normalize_shared_scope(self.provider_scope);
        self.prompt_scope = normalize_shared_scope(self.prompt_scope);
        self.takeover_scope = normalize_scope_id(self.takeover_scope);
        self.official_account_scope = normalize_scope_id(self.official_account_scope);
        self
    }
}

/// Shared provider/prompt scopes keep the `agent:` prefix so they are
/// interchangeable with the legacy `agent:<id>` scope. A bare id is accepted
/// and normalized; anything invalid falls back to the default.
fn normalize_shared_scope(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    let bare = trimmed.strip_prefix("agent:").unwrap_or(&trimmed);
    is_valid_agent_id(bare).then(|| format!("agent:{bare}"))
}

/// Takeover / official-account scopes are plain ids because they are also
/// filesystem directory names.
fn normalize_scope_id(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    is_valid_agent_id(&trimmed).then_some(trimmed)
}

/// How providers are consumed by this CLI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentProvidersConfig {
    /// `gateway_only` (default) | `single_active` | `multi_catalog`.
    pub mode: String,
}

impl Default for AgentProvidersConfig {
    fn default() -> Self {
        Self {
            mode: "gateway_only".to_string(),
        }
    }
}

impl AgentProvidersConfig {
    fn normalized(mut self) -> Self {
        self.mode = match self.mode.trim().to_ascii_lowercase().as_str() {
            "single_active" => "single_active".to_string(),
            "multi_catalog" => "multi_catalog".to_string(),
            _ => "gateway_only".to_string(),
        };
        self
    }
}

/// Declarative sync metadata (backup / file inventory). The host records it
/// for future backup and WSL/SSH integrations; the current takeover engine
/// does not import it yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSyncConfig {
    /// `none` | `optional` (default) | `always`.
    pub backup_mode: String,
    pub files: Vec<AgentSyncFileSpec>,
}

impl AgentSyncConfig {
    fn normalized(mut self) -> Self {
        self.backup_mode = match self.backup_mode.trim().to_ascii_lowercase().as_str() {
            "none" => "none".to_string(),
            "always" => "always".to_string(),
            _ => "optional".to_string(),
        };
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSyncFileSpec {
    pub id: String,
    pub path: String,
    pub is_directory: bool,
    pub is_mcp: bool,
    pub sensitive: bool,
    pub exclude_from_sync: bool,
}

/// A manifest text field that may be localized (`name` / `description`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AgentLocalizedText {
    Text(String),
    Localized {
        #[serde(default)]
        zh: String,
        #[serde(default)]
        en: String,
    },
}

/// Optional plugin-page capabilities. Every switch defaults to `false` so an
/// existing manifest keeps the current, minimal page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentCapabilities {
    pub docs_url: Option<String>,
    /// Session-manager provider id this agent's sessions belong to. The id
    /// must name a shared tool that parses this agent's own storage layout;
    /// `None` keeps the session section hidden. The built-in Antigravity App
    /// declares `antigravity_app`, a read-only parser of the App's own
    /// `conversation_summaries.db` (the shared `antigravity` tool reads the
    /// CLI store instead).
    pub session_tool: Option<String>,
    pub preview_config: bool,
    pub customize_config: bool,
    pub common_config: bool,
    pub prompt: bool,
    pub official_accounts: AgentOfficialAccountsCapability,
    pub provider_list: AgentProviderListCapability,
    pub models: AgentModelCapability,
}

impl Default for AgentCapabilities {
    fn default() -> Self {
        Self {
            docs_url: None,
            session_tool: None,
            preview_config: false,
            customize_config: false,
            common_config: false,
            prompt: false,
            official_accounts: AgentOfficialAccountsCapability::default(),
            provider_list: AgentProviderListCapability::default(),
            models: AgentModelCapability::default(),
        }
    }
}

impl AgentCapabilities {
    fn normalized(mut self) -> Self {
        self.docs_url = self
            .docs_url
            .map(|url| url.trim().to_string())
            .filter(|url| !url.is_empty());
        self.session_tool = self
            .session_tool
            .map(|tool| tool.trim().to_ascii_lowercase())
            .filter(|tool| !tool.is_empty());
        self.official_accounts.mode = match self
            .official_accounts
            .mode
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "detect" => "detect".to_string(),
            "managed" => "managed".to_string(),
            _ => "none".to_string(),
        };
        self.official_accounts = std::mem::take(&mut self.official_accounts).normalized();
        self.models.management = match self.models.management.trim().to_ascii_lowercase().as_str() {
            "full" => "full".to_string(),
            _ => "provider".to_string(),
        };
        self
    }
}

/// How the page may manage an agent's official (vendor) accounts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOfficialAccountsCapability {
    /// `none` | `detect` | `managed`.
    pub mode: String,
    /// Native official-account implementation the host reuses in `managed`
    /// mode. Currently only `antigravity` is supported.
    pub tool: Option<String>,
    pub credentials: Vec<String>,
    /// Declarative managed-account storage. When declared, it takes precedence
    /// over the native `tool` bridge: the host moves the credential file's raw
    /// bytes between the live location and per-account snapshots.
    pub storage: Option<AgentOfficialAccountStorage>,
    pub conflict_with_gateway: bool,
}

impl Default for AgentOfficialAccountsCapability {
    fn default() -> Self {
        Self {
            mode: "none".to_string(),
            tool: None,
            credentials: Vec::new(),
            storage: None,
            conflict_with_gateway: true,
        }
    }
}

impl AgentOfficialAccountsCapability {
    fn normalized(mut self) -> Self {
        self.tool = self
            .tool
            .map(|tool| tool.trim().to_ascii_lowercase())
            .filter(|tool| !tool.is_empty());
        self.storage = self.storage.map(AgentOfficialAccountStorage::normalized);
        self
    }
}

/// How the host stores managed official accounts.
///
/// `file` is the declarative snapshot driver: the live credential file's bytes
/// are copied verbatim into per-account snapshots and written back unchanged on
/// switch. `keyring` names an OS credential slot; it is parsed and surfaced so
/// the manifest contract is stable, but no driver uses it yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOfficialAccountStorage {
    /// `file` | `keyring` (unknown values are preserved for diagnostics and
    /// rejected by the account commands).
    pub kind: String,
    /// Live credential file for `kind == "file"` (supports `~` / env vars).
    pub file: Option<String>,
    /// OS credential service / account / target for `kind == "keyring"`.
    pub service: Option<String>,
    pub account: Option<String>,
    pub target: Option<String>,
}

impl AgentOfficialAccountStorage {
    fn normalized(mut self) -> Self {
        self.kind = self.kind.trim().to_ascii_lowercase();
        self.file = trim_optional(self.file);
        self.service = trim_optional(self.service);
        self.account = trim_optional(self.account);
        self.target = trim_optional(self.target);
        self
    }
}

fn trim_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Declarative read-only session roots. The plugin still supplies the actual
/// parsing (`listSessions` / `loadSessionMessages` / `searchSessions`); the host
/// only exposes the declared roots through tightly scoped read-only host
/// primitives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSessionsConfig {
    /// Writes (delete / export / import / rename) are rejected when true.
    pub read_only: bool,
    pub roots: Vec<AgentSessionRootSpec>,
    /// Opt-in usage collection through `collectSessionUsage`.
    pub usage: Option<AgentSessionUsageConfig>,
}

impl Default for AgentSessionsConfig {
    fn default() -> Self {
        Self {
            read_only: true,
            roots: Vec::new(),
            usage: None,
        }
    }
}

/// Declarative opt-in for importing the agent's own usage records into the
/// Gateway session ledger. The plugin's `collectSessionUsage` runs in the same
/// read-only sandbox as the session listing functions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSessionUsageConfig {
    pub enabled: bool,
    /// Bumping this tells the host to ignore stale `usage_session_state`
    /// entries and re-import records with the updated plugin parser.
    pub parser_revision: u32,
}

impl Default for AgentSessionUsageConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            parser_revision: 1,
        }
    }
}

/// One declared session root. `path` uses the probe expansion rules (supports
/// `~` / env vars) and must resolve inside the user's home.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentSessionRootSpec {
    /// Stable id the plugin passes to `host.sqliteQuery` / `host.listFiles` /
    /// `host.readFileText`.
    pub id: String,
    /// `sqlite` | `dir`.
    pub kind: String,
    /// Declared spelling; validated and expanded by the host.
    pub path: String,
    /// Display spelling (`~/.codex`); defaults to `path`.
    pub display_path: String,
    /// File extensions accepted by `host.listFiles` (for `kind == "dir"`).
    pub extensions: Vec<String>,
}

/// A resolved, validated session root handed to the sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSessionRoot {
    pub id: String,
    pub kind: String,
    pub path: PathBuf,
    pub display_path: String,
    pub extensions: Vec<String>,
}

/// Summary sent to the page. The full roots stay in the backend; the page only
/// needs to know whether the panel should mount and whether it is read-only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionsInfo {
    pub read_only: bool,
    pub has_roots: bool,
    /// `sessions.usage.enabled` with at least one resolved root. The page only
    /// uses it as a diagnostic hint; the collector re-checks the manifest.
    #[serde(default)]
    pub usage_enabled: bool,
}

/// Existence-only status of one declared official-account credential file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCredentialStatus {
    /// Manifest spelling (`~/.gemini/oauth_creds.json`).
    pub path: String,
    pub exists: bool,
}

/// Official account detection result. The host only checks existence; it never
/// reads credential contents and never signs in or out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOfficialAccountsStatus {
    /// `none` | `detect` | `managed`.
    pub mode: String,
    pub signed_in: bool,
    pub credentials: Vec<AgentCredentialStatus>,
    pub conflict_with_gateway: bool,
}

/// Provider-list affordances the shared list section can enable.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentProviderListCapability {
    pub batch_test: bool,
    pub drag_sort: bool,
    pub detail_panel: bool,
    pub connectivity_status: bool,
}

/// How much model management the page offers (`provider` | `full`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentModelCapability {
    pub management: String,
}

impl Default for AgentModelCapability {
    fn default() -> Self {
        Self {
            management: "provider".to_string(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AgentManifest {
    pub id: String,
    pub name: String,
    pub name_i18n: Option<AgentLocalizedText>,
    pub icon: String,
    pub description: String,
    pub description_i18n: Option<AgentLocalizedText>,
    pub capabilities: AgentCapabilities,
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
    pub storage: AgentStorageConfig,
    pub providers: AgentProvidersConfig,
    pub sync: Option<AgentSyncConfig>,
    /// Declared read-only session roots and the write gate. The plugin parsing
    /// functions run through the sandbox's controlled read-only host object.
    pub sessions: Option<AgentSessionsConfig>,
}

impl AgentManifest {
    pub fn primary_file(&self) -> Option<&AgentFileSpec> {
        self.files.iter().find(|file| file.primary).or_else(|| self.files.first())
    }

    pub fn file_by_id(&self, id: &str) -> Option<&AgentFileSpec> {
        self.files.iter().find(|file| file.id == id)
    }

    /// Whether this agent exposes an interactive top-level CLI tab and accepts
    /// provider/takeover writes. Usage-only collectors (no `config`/`files`, or
    /// `ui.showTab == false`) still participate in Gateway usage collection,
    /// `proxy_gateway_usage_tools`, `dedupe-diagnose`, and `SourceReader` without
    /// adding a top-level tab.
    pub fn shows_cli_tab(&self) -> bool {
        !self.files.is_empty() && self.ui.show_tab.unwrap_or(true)
    }

    /// Runtime `cli_key` used by the gateway route and `app_type` column. The
    /// colon is never part of a built-in CLI key. This identity is always the
    /// agent id, even when providers are shared through a custom scope.
    pub fn cli_key(&self) -> String {
        format!("agent:{}", self.id)
    }

    /// `cli_provider` scope that stores this agent's provider rows. Two agents
    /// declaring the same `storage.providerScope` share one provider list.
    pub fn provider_scope(&self) -> String {
        self.storage
            .provider_scope
            .clone()
            .unwrap_or_else(|| self.cli_key())
    }

    /// Directory/manifest key for the takeover state. Two agents declaring the
    /// same `storage.takeoverScope` share one takeover.
    pub fn takeover_scope(&self) -> &str {
        self.storage
            .takeover_scope
            .as_deref()
            .unwrap_or(&self.id)
    }

    /// `cli_config` scope for global prompt presets.
    pub fn prompt_scope(&self) -> String {
        self.storage
            .prompt_scope
            .clone()
            .unwrap_or_else(|| self.cli_key())
    }

    /// Shared official-account scope. The built-in managed account storage is
    /// keyed by this value instead of the agent id.
    pub fn official_account_scope(&self) -> &str {
        self.storage
            .official_account_scope
            .as_deref()
            .unwrap_or(&self.id)
    }

    /// Resolved session roots. Invalid roots were dropped at parse time; this
    /// re-expands and re-validates so path checks run again at use time.
    pub fn session_roots(&self) -> Vec<AgentSessionRoot> {
        self.sessions
            .as_ref()
            .map(|config| {
                config
                    .roots
                    .iter()
                    .filter_map(|root| resolve_session_root(root, &self.home).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Summary for the page: mount the session panel only when roots survived
    /// validation, and keep the read-only gate authoritative in the backend.
    pub fn sessions_info(&self) -> Option<AgentSessionsInfo> {
        self.sessions.as_ref().map(|config| AgentSessionsInfo {
            read_only: config.read_only,
            has_roots: config.roots.iter().any(|root| {
                resolve_session_root(root, &self.home).is_ok()
            }),
            usage_enabled: self.session_usage_enabled(),
        })
    }

    /// `sessions.usage` is opt-in and only meaningful when at least one root
    /// survived validation.
    pub fn session_usage_enabled(&self) -> bool {
        let enabled = self
            .sessions
            .as_ref()
            .and_then(|config| config.usage.as_ref())
            .is_some_and(|usage| usage.enabled);
        enabled && self.sessions.is_some() && !self.session_roots().is_empty()
    }

    /// Parser revision the plugin declares for its usage records. A bump makes
    /// the host ignore stale ledger state and re-import with the new parser.
    pub fn session_usage_parser_revision(&self) -> u32 {
        self.sessions
            .as_ref()
            .and_then(|config| config.usage.as_ref())
            .map(|usage| usage.parser_revision)
            .unwrap_or(1)
    }

    /// `app_type` the plugin's usage rows are filed under.
    ///
    /// A `gateway.usageGroup` that names a known built-in usage tool (for
    /// example `antigravity`) keeps that shared bucket so the plugin's usage
    /// lands beside the native collector's rows. Everything else uses the
    /// dynamic `agent:<id>` namespace.
    pub fn usage_app_type(&self) -> String {
        if let Some(group) = self.gateway.usage_group.as_deref() {
            // `cli_key_from_app_type` accepts both the native usage spelling
            // (`workbuddy`) and the takeover spelling (`workbuddy_desktop`);
            // the wildcard `Agent` bucket is not a real built-in app type.
            let known_builtin =
                crate::coding::proxy_gateway::usage_stats::cli_key_from_app_type(group)
                    .is_some_and(|tool| {
                        tool != crate::coding::proxy_gateway::types::GatewayUsageTool::Agent
                    });
            if known_builtin {
                return group.to_string();
            }
        }
        self.cli_key()
    }

    /// `storage.rootDirEnv` (when non-empty) takes precedence over
    /// `storage.rootDir`. Both support `~` / `$VAR` / `%VAR%`.
    pub fn effective_root_dir(&self) -> Option<PathBuf> {
        if let Some(name) = self
            .storage
            .root_dir_env
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if let Ok(value) = env::var(name) {
                let value = value.trim();
                if !value.is_empty() {
                    return expand_probe_path(value, &self.home).ok();
                }
            }
        }
        let raw = self.storage.root_dir.as_deref()?;
        expand_probe_path(raw, &self.home).ok()
    }

    /// Every writable global prompt target, as `(declared spelling, path)`.
    ///
    /// `library.instructionTargets` (layered rule files) wins when non-empty;
    /// otherwise the legacy single `library.instructions` is the only target.
    /// An empty result means the package did not opt in.
    pub fn allowed_prompt_targets(&self) -> Result<Vec<(String, PathBuf)>, String> {
        let library = self.library.as_ref();
        let declared: Vec<String> = library
            .map(|library| library.instruction_targets.clone())
            .unwrap_or_default()
            .into_iter()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .collect();
        let targets = if !declared.is_empty() {
            declared
        } else {
            let Some(raw) = library
                .and_then(|library| library.instructions.as_deref())
                .map(str::trim)
                .filter(|path| !path.is_empty())
            else {
                return Ok(Vec::new());
            };
            vec![raw.to_string()]
        };
        // Two manifest spellings may resolve to one file (`~/.GEMINI.md` vs
        // `$HOME/.GEMINI.md`). Deduplicate by the resolved path so the UI never
        // offers the same target twice. Windows paths compare case-insensitively.
        let mut seen = std::collections::BTreeSet::new();
        let mut targets_out = Vec::with_capacity(targets.len());
        for raw in targets {
            let path = expand_probe_path(&raw, &self.home)?;
            validate_writable_path(&path, &self.home)?;
            if seen.insert(prompt_target_key(&path)) {
                targets_out.push((raw, path));
            }
        }
        Ok(targets_out)
    }
}

/// Comparison key for a resolved prompt target. Windows file systems are
/// case-insensitive, so both spellings must map to one entry.
pub(crate) fn prompt_target_key(path: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    if cfg!(windows) {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

/// One agent's DTO for the frontend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCliInfo {
    pub id: String,
    pub name: String,
    pub name_i18n: Option<AgentLocalizedText>,
    pub icon: String,
    pub description: String,
    pub description_i18n: Option<AgentLocalizedText>,
    pub capabilities: AgentCapabilities,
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
    pub storage: AgentStorageConfig,
    pub providers: AgentProvidersConfig,
    pub sync: Option<AgentSyncConfig>,
    /// Declared session roots summary (`null` when the package declares none).
    pub sessions: Option<AgentSessionsInfo>,
    /// Whether the agent exposes an interactive top-level CLI tab.
    pub has_cli_tab: bool,
    /// Sort position of the official-account card inside the provider list.
    pub official_account_index: i64,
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
            name_i18n: manifest.name_i18n.clone(),
            icon: manifest.icon.clone(),
            description: manifest.description.clone(),
            description_i18n: manifest.description_i18n.clone(),
            capabilities: manifest.capabilities.clone(),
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
            storage: manifest.storage.clone(),
            providers: manifest.providers.clone(),
            sync: manifest.sync.clone(),
            sessions: manifest.sessions_info(),
            has_cli_tab: manifest.shows_cli_tab(),
            official_account_index: 0,
        }
    }

    pub fn with_official_account_index(mut self, index: i64) -> Self {
        self.official_account_index = index.max(0);
        self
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

/// Thread-safe cache of the agent packages a `PluginManager` can see.
///
/// Before this registry every `/agent/<id>/v1/models` request ran
/// `discover_all`, which started a fresh `rquickjs` runtime per agent package
/// to read its `agent` export. Discovery is now keyed by a cheap filesystem
/// fingerprint: an unchanged fingerprint returns the cached clone without
/// compiling any JavaScript.
pub struct AgentRegistry {
    cache: Mutex<Option<AgentRegistryCache>>,
    antigravity_migration_done: AtomicBool,
    #[cfg(test)]
    load_count: std::sync::atomic::AtomicU64,
}

#[derive(Clone)]
struct AgentRegistryCache {
    fingerprint: AgentFingerprint,
    discovery: AgentDiscovery,
}

/// Everything that can change a discovery result without the database
/// changing: the home directory and the files behind every enabled agent
/// package (including the materialised built-ins).
#[derive(Clone, Debug, PartialEq, Eq)]
struct AgentFingerprint {
    home: String,
    builtin: Vec<AgentPackageFingerprint>,
    plugins: Vec<AgentPackageFingerprint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AgentPackageFingerprint {
    id: String,
    root_path: String,
    root: FileFingerprint,
    package_json: FileFingerprint,
    entry: FileFingerprint,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FileFingerprint {
    mtime_nanos: Option<u128>,
    len: Option<u64>,
}

impl Default for AgentRegistry {
    fn default() -> Self {
        Self {
            cache: Mutex::new(None),
            antigravity_migration_done: AtomicBool::new(false),
            #[cfg(test)]
            load_count: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl AgentRegistry {
    /// Run the idempotent Antigravity shared-scope migration once per process
    /// lifetime (per registry). A failure stays retryable on the next call.
    pub fn ensure_antigravity_migrated(
        &self,
        db: &crate::db::SqliteDbState,
        paths: &PluginPaths,
    ) {
        if self.antigravity_migration_done.load(Ordering::Acquire) {
            return;
        }
        if let Err(error) = store::migrate_antigravity_shared_scopes(
            db,
            &crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(
                paths.app_data_dir().to_path_buf(),
            ),
        ) {
            log::warn!("failed to migrate Antigravity shared agent scopes: {error}");
            return;
        }
        self.antigravity_migration_done.store(true, Ordering::Release);
    }

    /// Let the next discovery / agent command run the migration again, after a
    /// backup restore replaces the database rows.
    pub fn reset_antigravity_migration(&self) {
        self.antigravity_migration_done
            .store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn antigravity_migration_completed(&self) -> bool {
        self.antigravity_migration_done.load(Ordering::Acquire)
    }

    /// Built-in plus installed marketplace agents, reusing the cached result
    /// when nothing relevant changed on disk.
    pub fn discover(
        &self,
        db: &crate::db::SqliteDbState,
        paths: &PluginPaths,
    ) -> Result<AgentDiscovery, String> {
        let plugins = super::store::list_installed_plugins(db)?;
        let home = home_dir()?;
        let fingerprint = agent_fingerprint(paths, &home, &plugins);
        {
            let cache = self
                .cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(cache) = cache.as_ref() {
                if cache.fingerprint == fingerprint {
                    return Ok(cache.discovery.clone());
                }
            }
        }
        let discovery = discover_all(paths, &home, &plugins);
        // Materialising the embedded built-ins may have written files, so the
        // fingerprint has to be taken again before it can describe the cache.
        let fingerprint = agent_fingerprint(paths, &home, &plugins);
        #[cfg(test)]
        self.load_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = Some(AgentRegistryCache {
            fingerprint,
            discovery: discovery.clone(),
        });
        Ok(discovery)
    }

    /// Drop the cached discovery (plugin reload, install, enable toggle).
    pub fn invalidate(&self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cache = None;
    }

    #[cfg(test)]
    fn load_count(&self) -> u64 {
        self.load_count.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The embedded built-in packages, shared by discovery and the fingerprint so
/// a new built-in cannot be materialised without also participating in cache
/// invalidation.
const BUILTIN_AGENT_PACKAGES: &[(&str, &str, &str)] = &[
    (
        "antigravity-app",
        BUILTIN_ANTIGRAVITY_PACKAGE_JSON,
        BUILTIN_ANTIGRAVITY_AGENT_JS,
    ),
    (
        "antigravity-cli",
        BUILTIN_ANTIGRAVITY_CLI_PACKAGE_JSON,
        BUILTIN_ANTIGRAVITY_CLI_AGENT_JS,
    ),
];

fn agent_fingerprint(
    paths: &PluginPaths,
    home: &Path,
    plugins: &[InstalledPluginRecord],
) -> AgentFingerprint {
    let builtin = BUILTIN_AGENT_PACKAGES
        .iter()
        .map(|(folder, _, _)| {
            let root = paths.builtin_agents_dir().join(folder);
            package_fingerprint(
                format!("builtin:{folder}"),
                &root,
                Some(&root.join("agent.js")),
            )
        })
        .collect();
    let plugins = plugins
        .iter()
        .filter(|plugin| plugin.enabled && plugin.contributions.has_agent)
        .map(|plugin| {
            let root = installer::plugin_target_path(paths, plugin);
            let entry = resolve_entry_for_fingerprint(&root);
            package_fingerprint(plugin.id.clone(), &root, entry.as_deref())
        })
        .collect();
    AgentFingerprint {
        home: home.to_string_lossy().to_string(),
        builtin,
        plugins,
    }
}

fn package_fingerprint(
    id: String,
    root: &Path,
    entry: Option<&Path>,
) -> AgentPackageFingerprint {
    AgentPackageFingerprint {
        id,
        root_path: root.to_string_lossy().to_string(),
        root: file_fingerprint(root),
        package_json: file_fingerprint(&root.join("package.json")),
        entry: entry.map(file_fingerprint).unwrap_or_default(),
    }
}

fn file_fingerprint(path: &Path) -> FileFingerprint {
    match fs::metadata(path) {
        Ok(metadata) => FileFingerprint {
            mtime_nanos: metadata
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos()),
            len: Some(metadata.len()),
        },
        Err(_) => FileFingerprint::default(),
    }
}

/// Resolve the agent entry the same way `load_agent_package` does, without
/// executing the package. A broken package still gets a fingerprint (its
/// entry is absent), so fixing it later changes the cache key.
fn resolve_entry_for_fingerprint(root: &Path) -> Option<PathBuf> {
    if root.is_file() {
        return Some(root.to_path_buf());
    }
    let bytes = fs::read(root.join("package.json")).ok()?;
    let package: Value = serde_json::from_slice(&bytes).ok()?;
    let marker = package.pointer("/magpie/agent")?;
    resolve_agent_entry(root, marker).ok()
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

/// Expand a read-only path (probes, extra rule globs) with the probe rules:
/// environment variables and `~` are expanded, `..` is rejected, and paths
/// outside the home directory are allowed.
pub fn expand_read_only_path(raw: &str, home: &Path) -> Result<PathBuf, String> {
    expand_probe_path(raw, home)
}

/// Expand an official-account credential path with the same rules as probes.
/// The caller may only check whether the file exists; contents are never read.
fn expand_credential_path(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let path = expand_probe_path(raw, home)?;
    // Paths inside the home directory must not resolve elsewhere through a
    // symlink. System paths (for example `%ProgramData%`) are read-only probes
    // and keep the probe rules, which already reject `..`.
    if path.starts_with(home) {
        ensure_no_symlink_escape(&path, home)?;
    }
    Ok(path)
}

/// Report whether any declared official-account credential exists. The
/// official accounts `mode` gates detection: `none` always reports signed-out.
pub fn official_accounts_status(
    agent: &AgentManifest,
) -> Result<AgentOfficialAccountsStatus, String> {
    let capability = &agent.capabilities.official_accounts;
    let mut credentials = Vec::with_capacity(capability.credentials.len());
    for raw in &capability.credentials {
        let path = expand_credential_path(raw, &agent.home)?;
        credentials.push(AgentCredentialStatus {
            path: raw.clone(),
            exists: path.exists(),
        });
    }
    let signed_in = capability.mode != "none"
        && credentials.iter().any(|credential| credential.exists);
    Ok(AgentOfficialAccountsStatus {
        mode: capability.mode.clone(),
        signed_in,
        credentials,
        conflict_with_gateway: capability.conflict_with_gateway,
    })
}

/// Resolve the writable prompt file for an agent that declares prompt
/// management.
///
/// Both switches are required: `capabilities.prompt` gates the page section and
/// `library.instructions` names the one file the host may write. `Ok(None)`
/// means the package did not opt in; command callers turn that into an error.
pub fn prompt_target_path(agent: &AgentManifest) -> Result<Option<PathBuf>, String> {
    if !agent.capabilities.prompt {
        return Ok(None);
    }
    Ok(agent
        .allowed_prompt_targets()?
        .into_iter()
        .next()
        .map(|(_, path)| path))
}

/// [`prompt_target_path`] with the declaration treated as mandatory. Used by
/// the prompt commands so an undeclared package fails loudly instead of
/// silently reading or writing somewhere unexpected.
pub fn require_prompt_target_path(agent: &AgentManifest) -> Result<PathBuf, String> {
    prompt_target_path(agent)?.ok_or_else(|| {
        format!(
            "Agent CLI '{}' does not declare prompt management \
             (capabilities.prompt and library.instructions are both required)",
            agent.id
        )
    })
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
    // Protected single path components: credential stores, shell startup
    // files and auto-execution directories.
    for component in relative.components() {
        let name = component.as_os_str().to_string_lossy();
        let lower = name.to_ascii_lowercase();
        let blocked = matches!(
            lower.as_str(),
            ".ssh"
                | ".aws"
                | ".gnupg"
                | ".kube"
                | ".git-credentials"
                | ".netrc"
                | ".npmrc"
                | ".docker"
                | ".bashrc"
                | ".zshrc"
                | ".profile"
                | ".gitconfig"
                | "launchagents"
                | "launchdaemons"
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
    // Protected relative paths. These are deliberately narrow (exact file or
    // directory prefix) so Antigravity's own `~/.gemini/config/config.json`,
    // `~/.gemini/antigravity-cli/settings.json` and `~/.gemini/antigravity/**`
    // stay writable.
    let relative_display = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join("/")
        .to_ascii_lowercase();
    const BLOCKED_PREFIXES: &[&str] = &[
        ".config/gh",
        ".config/autostart",
        ".claude/.credentials.json",
        ".claude/settings.json",
        ".codex/config.toml",
        ".codex/auth.json",
        ".gemini/settings.json",
        ".gemini/oauth_creds.json",
    ];
    if BLOCKED_PREFIXES.iter().any(|prefix| {
        relative_display == *prefix || relative_display.starts_with(&format!("{prefix}/"))
    }) {
        return Err(format!(
            "Agent config path '{}' targets a protected credential or execution file",
            path.display()
        ));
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

/// Normalize and validate a declared session root. Only `sqlite` and `dir`
/// roots inside the user's home survive; the same rules as writable config
/// paths apply (no `..`, no credential/shell directories, no symlink escape).
fn resolve_session_root(
    spec: &AgentSessionRootSpec,
    home: &Path,
) -> Result<AgentSessionRoot, String> {
    let id = spec.id.trim();
    if id.is_empty() {
        return Err("agent.sessions.roots[].id is required".to_string());
    }
    let kind = match spec.kind.trim().to_ascii_lowercase().as_str() {
        "sqlite" => "sqlite".to_string(),
        "dir" => "dir".to_string(),
        other => {
            return Err(format!(
                "agent.sessions root '{id}' has unsupported kind '{other}'"
            ))
        }
    };
    let raw = spec.path.trim();
    if raw.is_empty() {
        return Err(format!("agent.sessions root '{id}' has an empty path"));
    }
    let path = expand_read_only_path(raw, home)?;
    validate_writable_path(&path, home)?;
    Ok(AgentSessionRoot {
        id: id.to_string(),
        kind,
        path,
        display_path: if spec.display_path.trim().is_empty() {
            raw.to_string()
        } else {
            spec.display_path.trim().to_string()
        },
        extensions: normalize_extensions(&spec.extensions),
    })
}

fn normalize_extensions(values: &[String]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    values
        .iter()
        .map(|value| {
            value
                .trim()
                .trim_start_matches('.')
                .to_ascii_lowercase()
        })
        .filter(|value| !value.is_empty() && seen.insert(value.clone()))
        .collect()
}

fn normalize_sessions_config(mut config: AgentSessionsConfig, home: &Path) -> AgentSessionsConfig {
    let mut seen = std::collections::BTreeSet::new();
    config.roots = config
        .roots
        .into_iter()
        .filter_map(|mut root| {
            root.id = root.id.trim().to_string();
            root.path = root.path.trim().to_string();
            if root.id.is_empty()
                || root.path.is_empty()
                || !seen.insert(root.id.clone())
            {
                return None;
            }
            let resolved = resolve_session_root(&root, home).ok()?;
            root.kind = resolved.kind;
            root.display_path = resolved.display_path;
            root.extensions = resolved.extensions;
            Some(root)
        })
        .collect();
    if let Some(usage) = config.usage.as_mut() {
        usage.parser_revision = usage.parser_revision.max(1);
    }
    config
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Read a manifest text field that may be a plain string or `{ zh, en }`.
/// Only objects produce a localized value; a plain string keeps the legacy
/// `name` / `description` behaviour.
fn localized_text_field(value: &Value, key: &str) -> Option<AgentLocalizedText> {
    let raw = value.get(key)?;
    if !raw.is_object() {
        return None;
    }
    match serde_json::from_value::<AgentLocalizedText>(raw.clone()).ok()? {
        AgentLocalizedText::Text(text) => {
            let text = text.trim().to_string();
            (!text.is_empty()).then_some(AgentLocalizedText::Text(text))
        }
        AgentLocalizedText::Localized { zh, en } => {
            let zh = zh.trim().to_string();
            let en = en.trim().to_string();
            (!zh.is_empty() || !en.is_empty()).then_some(AgentLocalizedText::Localized { zh, en })
        }
    }
}

/// Host-side fallback text for a localized value: English, then Chinese.
fn localized_text_display(value: &AgentLocalizedText) -> String {
    match value {
        AgentLocalizedText::Text(text) => text.trim().to_string(),
        AgentLocalizedText::Localized { zh, en } => {
            let en = en.trim();
            if en.is_empty() {
                zh.trim().to_string()
            } else {
                en.to_string()
            }
        }
    }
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
    let name_i18n = localized_text_field(agent, "name");
    let name = name_i18n
        .as_ref()
        .map(localized_text_display)
        .filter(|name| !name.is_empty())
        .or_else(|| string_field(agent, "name"))
        .unwrap_or_else(|| id.clone());
    let description_i18n = localized_text_field(agent, "description");
    let description = description_i18n
        .as_ref()
        .map(localized_text_display)
        .or_else(|| string_field(agent, "description"))
        .unwrap_or_default();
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
    // Parse sessions before the file gate: a pure usage collector may omit
    // `config` / `files` entirely when it enables `sessions.usage` and declares
    // at least one valid root.
    let sessions = agent
        .get("sessions")
        .cloned()
        .and_then(|value| serde_json::from_value::<AgentSessionsConfig>(value).ok())
        .map(|config| normalize_sessions_config(config, home));
    if files.is_empty() {
        let usage_only = sessions.as_ref().is_some_and(|config| {
            config.usage.as_ref().is_some_and(|usage| usage.enabled)
                && !config.roots.is_empty()
        });
        if !usage_only {
            return Err(
                "agent.config / agent.files or enabled sessions.usage with valid roots is required"
                    .to_string(),
            );
        }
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
        .and_then(|value| serde_json::from_value::<AgentLibrary>(value).ok())
        .map(AgentLibrary::normalized);
    let capabilities = serde_json::from_value::<AgentCapabilities>(
        agent.get("capabilities").cloned().unwrap_or(Value::Null),
    )
    .unwrap_or_default()
    .normalized();
    let storage = serde_json::from_value::<AgentStorageConfig>(
        agent.get("storage").cloned().unwrap_or(Value::Null),
    )
    .unwrap_or_default()
    .normalized();
    let providers = serde_json::from_value::<AgentProvidersConfig>(
        agent.get("providers").cloned().unwrap_or(Value::Null),
    )
    .unwrap_or_default()
    .normalized();
    let sync = agent
        .get("sync")
        .cloned()
        .and_then(|value| serde_json::from_value::<AgentSyncConfig>(value).ok())
        .map(AgentSyncConfig::normalized);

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
        name_i18n,
        icon: string_field(agent, "icon").unwrap_or_default(),
        description,
        description_i18n,
        capabilities,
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
        storage,
        providers,
        sync,
        sessions,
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
    for (folder, package_json, agent_js) in BUILTIN_AGENT_PACKAGES {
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
    fn sessions_roots_are_validated_and_summarized() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "session_agent",
                "config": "~/.session-agent/config.json",
                "sessions": {
                    "readOnly": true,
                    "roots": [
                        {
                            "id": "db",
                            "kind": "sqlite",
                            "path": "~/.session-agent/sessions.db"
                        },
                        {
                            "id": "logs",
                            "kind": "dir",
                            "path": "~/.session-agent/logs",
                            "extensions": [".JSONL", "jsonl", " txt "]
                        },
                        {
                            "id": "escape",
                            "kind": "dir",
                            "path": "~/.session-agent/../outside"
                        },
                        { "id": "ssh", "kind": "dir", "path": "~/.ssh" },
                        { "id": "db", "kind": "dir", "path": "~/.session-agent/dup" }
                    ]
                }
            }),
            &home,
        )
        .unwrap();

        let config = manifest.sessions.as_ref().expect("sessions config");
        assert!(config.read_only);
        // The `..` escape, the protected `.ssh` directory and the duplicate id
        // are dropped; extensions are trimmed, lowercased and deduplicated.
        assert_eq!(config.roots.len(), 2);
        assert_eq!(
            config.roots[1].extensions,
            vec!["jsonl".to_string(), "txt".to_string()]
        );

        let roots = manifest.session_roots();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].kind, "sqlite");
        assert!(roots[1].path.ends_with("logs"));

        let info = manifest.sessions_info().expect("sessions info");
        assert!(info.read_only);
        assert!(info.has_roots);
    }

    #[test]
    fn sessions_usage_is_opt_in_and_controls_the_app_type() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let usage_sessions = json!({
            "roots": [{ "id": "logs", "kind": "dir", "path": "~/.usage-agent/logs" }],
            "usage": { "enabled": true, "parserRevision": 0 }
        });
        let manifest = parse(
            json!({
                "id": "usage_agent",
                "config": "~/.usage-agent/config.json",
                "sessions": usage_sessions,
            }),
            &home,
        )
        .unwrap();
        assert!(manifest.session_usage_enabled());
        // Normalization clamps the revision to at least 1.
        assert_eq!(manifest.session_usage_parser_revision(), 1);
        assert_eq!(manifest.usage_app_type(), "agent:usage_agent");
        assert!(manifest.sessions_info().unwrap().usage_enabled);

        // A known built-in group keeps that shared usage bucket.
        let grouped = parse(
            json!({
                "id": "grouped_agent",
                "config": "~/.grouped/config.json",
                "gateway": { "usageGroup": "antigravity" },
                "sessions": {
                    "roots": [{ "id": "logs", "kind": "dir", "path": "~/.grouped/logs" }],
                    "usage": { "enabled": true, "parserRevision": 4 }
                }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(grouped.usage_app_type(), "antigravity");
        assert_eq!(grouped.session_usage_parser_revision(), 4);

        // Takeover-spelling groups are recognized as the same reported tool.
        let takeover_group = parse(
            json!({
                "id": "takeover_group",
                "config": "~/.takeover/config.json",
                "gateway": { "usageGroup": "workbuddy_desktop" },
                "sessions": {
                    "roots": [{ "id": "logs", "kind": "dir", "path": "~/.takeover/logs" }],
                    "usage": { "enabled": true }
                }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(takeover_group.usage_app_type(), "workbuddy_desktop");

        // Unknown groups do not invent a new native bucket.
        let unknown = parse(
            json!({
                "id": "unknown_group",
                "config": "~/.unknown/config.json",
                "gateway": { "usageGroup": "made-up" },
                "sessions": {
                    "roots": [{ "id": "logs", "kind": "dir", "path": "~/.unknown/logs" }],
                    "usage": { "enabled": true }
                }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(unknown.usage_app_type(), "agent:unknown_group");

        // Declaring roots without the usage opt-in never collects.
        let disabled = parse(
            json!({
                "id": "disabled_agent",
                "config": "~/.disabled/config.json",
                "sessions": {
                    "roots": [{ "id": "logs", "kind": "dir", "path": "~/.disabled/logs" }]
                }
            }),
            &home,
        )
        .unwrap();
        assert!(!disabled.session_usage_enabled());
        assert_eq!(disabled.session_usage_parser_revision(), 1);
        assert!(!disabled.sessions_info().unwrap().usage_enabled);
    }

    #[test]
    fn usage_only_agent_omits_config_and_hides_the_cli_tab() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "usage_only",
                "name": "Usage Only",
                "sessions": {
                    "readOnly": true,
                    "roots": [{ "id": "logs", "kind": "dir", "path": "~/.usage-only/logs" }],
                    "usage": { "enabled": true, "parserRevision": 1 }
                }
            }),
            &home,
        )
        .unwrap();

        assert!(manifest.files.is_empty());
        assert!(!manifest.shows_cli_tab());
        assert!(manifest.session_usage_enabled());
        assert!(!AgentCliInfo::from_manifest(&manifest, true).has_cli_tab);
    }

    #[test]
    fn usage_only_agent_requires_enabled_usage_with_valid_roots() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let expected = "agent.config / agent.files or enabled sessions.usage with valid roots is required";

        // No config/files and no sessions declaration.
        let error = parse(json!({ "id": "no_source" }), &home).unwrap_err();
        assert_eq!(error, expected);

        // Session roots without the usage opt-in are not a config target.
        let error = parse(
            json!({
                "id": "roots_only",
                "sessions": {
                    "roots": [{ "id": "logs", "kind": "dir", "path": "~/.roots-only/logs" }]
                }
            }),
            &home,
        )
        .unwrap_err();
        assert_eq!(error, expected);

        // Usage enabled but every declared root fails validation.
        let error = parse(
            json!({
                "id": "bad_roots",
                "sessions": {
                    "roots": [{ "id": "ssh", "kind": "dir", "path": "~/.ssh" }],
                    "usage": { "enabled": true }
                }
            }),
            &home,
        )
        .unwrap_err();
        assert_eq!(error, expected);
    }

    #[test]
    fn config_agent_shows_the_cli_tab_by_default() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "default_tab",
                "config": "~/.default-tab/config.json"
            }),
            &home,
        )
        .unwrap();

        assert!(!manifest.files.is_empty());
        assert!(manifest.shows_cli_tab());
        assert!(AgentCliInfo::from_manifest(&manifest, true).has_cli_tab);
    }

    #[test]
    fn explicit_show_tab_false_hides_the_cli_tab() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "hidden_tab",
                "config": "~/.hidden-tab/config.json",
                "ui": { "showTab": false }
            }),
            &home,
        )
        .unwrap();

        assert!(!manifest.files.is_empty());
        assert!(!manifest.shows_cli_tab());
        assert_eq!(manifest.ui.show_tab, Some(false));
        assert!(!AgentCliInfo::from_manifest(&manifest, true).has_cli_tab);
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
    fn undeclared_capabilities_are_conservative() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({ "id": "plain_agent", "name": "Plain", "config": "~/.plain.json" }),
            &home,
        )
        .unwrap();

        let capabilities = &manifest.capabilities;
        assert_eq!(capabilities.docs_url, None);
        assert_eq!(capabilities.session_tool, None);
        assert!(!capabilities.preview_config);
        assert!(!capabilities.customize_config);
        assert!(!capabilities.common_config);
        assert!(!capabilities.prompt);
        assert_eq!(capabilities.official_accounts.mode, "none");
        assert!(capabilities.official_accounts.tool.is_none());
        assert!(capabilities.official_accounts.credentials.is_empty());
        assert!(capabilities.official_accounts.conflict_with_gateway);
        assert!(!capabilities.provider_list.batch_test);
        assert!(!capabilities.provider_list.drag_sort);
        assert!(!capabilities.provider_list.detail_panel);
        assert!(!capabilities.provider_list.connectivity_status);
        assert_eq!(capabilities.models.management, "provider");
        assert!(manifest.name_i18n.is_none());
        assert!(manifest.description_i18n.is_none());
    }

    #[test]
    fn explicit_capabilities_are_parsed_and_normalized() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "capable_agent",
                "config": "~/.capable.json",
                "capabilities": {
                    "docsUrl": " https://example.com/docs ",
                    "sessionTool": " Antigravity ",
                    "previewConfig": true,
                    "customizeConfig": true,
                    "commonConfig": true,
                    "prompt": true,
                    "officialAccounts": {
                        "mode": "managed",
                        "tool": " Antigravity ",
                        "credentials": ["oauth"],
                        "conflictWithGateway": false
                    },
                    "providerList": {
                        "batchTest": true,
                        "dragSort": true,
                        "detailPanel": true,
                        "connectivityStatus": true
                    },
                    "models": { "management": "full" }
                }
            }),
            &home,
        )
        .unwrap();

        let capabilities = &manifest.capabilities;
        assert_eq!(
            capabilities.docs_url.as_deref(),
            Some("https://example.com/docs")
        );
        assert_eq!(capabilities.session_tool.as_deref(), Some("antigravity"));
        assert!(capabilities.preview_config);
        assert!(capabilities.customize_config);
        assert!(capabilities.common_config);
        assert!(capabilities.prompt);
        assert_eq!(capabilities.official_accounts.mode, "managed");
        assert_eq!(
            capabilities.official_accounts.tool.as_deref(),
            Some("antigravity")
        );
        assert_eq!(capabilities.official_accounts.credentials, vec!["oauth"]);
        assert!(!capabilities.official_accounts.conflict_with_gateway);
        assert!(capabilities.provider_list.batch_test);
        assert!(capabilities.provider_list.drag_sort);
        assert!(capabilities.provider_list.detail_panel);
        assert!(capabilities.provider_list.connectivity_status);
        assert_eq!(capabilities.models.management, "full");
    }

    #[test]
    fn official_accounts_detect_declared_credentials_by_existence() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "account_agent",
                "config": "~/.account/config.json",
                "capabilities": {
                    "officialAccounts": {
                        "mode": "detect",
                        "credentials": [
                            "~/.account/creds.json",
                            "~/.account/missing.json"
                        ],
                        "conflictWithGateway": true
                    }
                }
            }),
            &home,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".account")).unwrap();
        std::fs::write(home.join(".account/creds.json"), "not examined").unwrap();

        let status = official_accounts_status(&manifest).unwrap();

        assert_eq!(status.mode, "detect");
        assert!(status.signed_in);
        assert!(status.conflict_with_gateway);
        assert_eq!(status.credentials[0].path, "~/.account/creds.json");
        assert!(status.credentials[0].exists);
        assert_eq!(status.credentials[1].path, "~/.account/missing.json");
        assert!(!status.credentials[1].exists);
    }

    #[test]
    fn official_accounts_are_signed_out_when_no_credential_exists_or_mode_is_none() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let detect_manifest = parse(
            json!({
                "id": "account_agent",
                "config": "~/.account/config.json",
                "capabilities": {
                    "officialAccounts": {
                        "mode": "detect",
                        "credentials": ["~/.account/creds.json"]
                    }
                }
            }),
            &home,
        )
        .unwrap();
        assert!(!official_accounts_status(&detect_manifest).unwrap().signed_in);

        std::fs::create_dir_all(home.join(".account")).unwrap();
        std::fs::write(home.join(".account/creds.json"), "x").unwrap();
        let none_manifest = parse(
            json!({
                "id": "detect_off_agent",
                "config": "~/.account/config.json",
                "capabilities": {
                    "officialAccounts": {
                        "mode": "none",
                        "credentials": ["~/.account/creds.json"]
                    }
                }
            }),
            &home,
        )
        .unwrap();
        let status = official_accounts_status(&none_manifest).unwrap();
        assert_eq!(status.mode, "none");
        assert!(!status.signed_in);
        assert!(status.credentials[0].exists);
    }

    #[test]
    fn credential_paths_reject_parent_directory_escape() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "escaping_agent",
                "config": "~/.account/config.json",
                "capabilities": {
                    "officialAccounts": {
                        "mode": "detect",
                        "credentials": ["~/.account/../outside.json"]
                    }
                }
            }),
            &home,
        )
        .unwrap();
        assert!(official_accounts_status(&manifest).is_err());
    }

    #[test]
    fn prompt_target_requires_both_the_capability_and_the_instructions_path() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");

        let off = parse(
            json!({
                "id": "prompt_off",
                "config": "~/.prompt.json",
                "library": { "instructions": "~/.rules/RULES.md" }
            }),
            &home,
        )
        .unwrap();
        assert!(prompt_target_path(&off).unwrap().is_none());
        assert!(require_prompt_target_path(&off).is_err());

        let missing_target = parse(
            json!({
                "id": "prompt_no_target",
                "config": "~/.prompt.json",
                "capabilities": { "prompt": true }
            }),
            &home,
        )
        .unwrap();
        assert!(prompt_target_path(&missing_target).unwrap().is_none());
        assert!(require_prompt_target_path(&missing_target).is_err());

        let declared = parse(
            json!({
                "id": "prompt_declared",
                "config": "~/.prompt.json",
                "capabilities": { "prompt": true },
                "library": { "instructions": "~/.rules/RULES.md" }
            }),
            &home,
        )
        .unwrap();
        let target = prompt_target_path(&declared).unwrap().unwrap();
        assert_eq!(target, home.join(".rules").join("RULES.md"));
        assert_eq!(require_prompt_target_path(&declared).unwrap(), target);
    }

    #[test]
    fn prompt_target_rejects_paths_outside_home_and_protected_files() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let outside = parse(
            json!({
                "id": "prompt_outside",
                "config": "~/.prompt.json",
                "capabilities": { "prompt": true },
                "library": { "instructions": "/etc/passwd" }
            }),
            &home,
        )
        .unwrap();
        assert!(prompt_target_path(&outside).is_err());

        let protected = parse(
            json!({
                "id": "prompt_protected",
                "config": "~/.prompt.json",
                "capabilities": { "prompt": true },
                "library": { "instructions": "~/.ssh/config" }
            }),
            &home,
        )
        .unwrap();
        assert!(prompt_target_path(&protected).is_err());
    }

    #[test]
    fn unknown_capability_values_fall_back_to_defaults() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let unknown = parse(
            json!({
                "id": "odd_agent",
                "config": "~/.odd.json",
                "capabilities": {
                    "officialAccounts": { "mode": "automatic" },
                    "models": { "management": "everything" }
                }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(unknown.capabilities.official_accounts.mode, "none");
        assert_eq!(unknown.capabilities.models.management, "provider");

        // A malformed field drops the whole capability object back to defaults
        // rather than failing the plugin.
        let malformed = parse(
            json!({
                "id": "malformed_agent",
                "config": "~/.malformed.json",
                "capabilities": { "providerList": { "batchTest": "yes" } }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(malformed.capabilities.official_accounts.mode, "none");
        assert_eq!(malformed.capabilities.models.management, "provider");
        assert!(!malformed.capabilities.provider_list.batch_test);

        let normalized = parse(
            json!({
                "id": "normalized_agent",
                "config": "~/.normalized.json",
                "capabilities": {
                    "officialAccounts": { "mode": "DETECT" },
                    "models": { "management": "FULL" }
                }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(normalized.capabilities.official_accounts.mode, "detect");
        assert_eq!(normalized.capabilities.models.management, "full");
    }

    #[test]
    fn localized_name_and_description_fall_back_to_english() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "localized_agent",
                "config": "~/.localized.json",
                "name": { "zh": "本地化名称", "en": "Localized Name" },
                "description": { "zh": "中文描述", "en": "English description" }
            }),
            &home,
        )
        .unwrap();

        assert_eq!(manifest.name, "Localized Name");
        assert_eq!(manifest.description, "English description");
        assert!(matches!(
            manifest.name_i18n,
            Some(AgentLocalizedText::Localized { .. })
        ));
        assert!(matches!(
            manifest.description_i18n,
            Some(AgentLocalizedText::Localized { .. })
        ));

        let chinese_only = parse(
            json!({
                "id": "chinese_agent",
                "config": "~/.chinese.json",
                "name": { "zh": "只有中文" }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(chinese_only.name, "只有中文");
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
        assert_eq!(agent.name, "Antigravity");
        assert!(matches!(
            agent.name_i18n,
            Some(AgentLocalizedText::Localized { .. })
        ));
        assert!(matches!(
            agent.description_i18n,
            Some(AgentLocalizedText::Localized { .. })
        ));
        assert_eq!(
            agent.capabilities.docs_url.as_deref(),
            Some("https://antigravity.google/docs/overview/")
        );
        // The App parses its own conversation index through the read-only
        // `sessions` roots; no shared session tool is involved.
        assert_eq!(agent.capabilities.session_tool, None);
        let sessions = agent.sessions.as_ref().expect("App sessions config");
        assert!(sessions.read_only);
        assert_eq!(sessions.roots.len(), 1);
        assert_eq!(sessions.roots[0].id, "summaries");
        assert!(agent.sessions_info().is_some_and(|info| info.has_roots));
        // Provider rows, takeover state, prompt presets and official accounts
        // are shared with the Antigravity CLI plugin.
        assert_eq!(agent.provider_scope(), "agent:antigravity");
        assert_eq!(agent.takeover_scope(), "antigravity");
        assert_eq!(agent.prompt_scope(), "agent:antigravity");
        assert_eq!(agent.official_account_scope(), "antigravity");
        // Both the gateway and the direct projection are supported; the host
        // picks per provider.
        assert_eq!(agent.providers.mode, "single_active");
        assert!(agent.capabilities.provider_list.batch_test);
        assert!(agent.capabilities.provider_list.drag_sort);
        assert!(agent.capabilities.preview_config);
        assert!(agent.capabilities.common_config);
        assert!(agent.capabilities.prompt);
        let library = agent.library.as_ref().expect("App library");
        assert_eq!(
            library.instructions.as_deref(),
            Some("~/.gemini/config/GEMINI.md")
        );
        assert_eq!(library.instruction_targets.len(), 4);
        assert_eq!(library.extra_rule_globs, vec!["~/.gemini/config/rules/*.md"]);
        assert_eq!(
            library.skills.as_deref(),
            Some("~/.gemini/antigravity/skills")
        );
        assert_eq!(
            library.mcp.as_deref(),
            Some("~/.gemini/antigravity/mcp_config.json")
        );
        assert_eq!(library.mcp_field.as_deref(), Some("mcpServers"));
        assert_eq!(
            library.detect_dir.as_deref(),
            Some("~/.gemini/antigravity")
        );
        assert_eq!(
            prompt_target_path(agent).unwrap(),
            Some(home.join(".gemini").join("config").join("GEMINI.md"))
        );
        assert_eq!(agent.allowed_prompt_targets().unwrap().len(), 4);
        assert_eq!(agent.capabilities.official_accounts.mode, "managed");
        assert_eq!(
            agent.capabilities.official_accounts.tool.as_deref(),
            Some("antigravity")
        );
        assert!(agent.capabilities.official_accounts.credentials.is_empty());
        assert!(agent.capabilities.official_accounts.conflict_with_gateway);
        assert_eq!(agent.capabilities.models.management, "full");
        assert_eq!(agent.icon, "antigravity");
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
                "agent": { "id": "antigravity_app", "name": "Antigravity" }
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

        // Direct projection: an OpenAI Chat provider becomes the app's
        // `gateway.*` root (version and endpoint stripped), keeps the key, and
        // inlines the catalog.
        let direct = sandbox::call_project_direct(
            &agent.entry,
            &json!({
                "provider": {
                    "baseUrl": "https://api.example.com/v1/chat/completions",
                    "apiKey": "sk-antigravity"
                },
                "model": "demo-model",
                "models": [
                    { "id": "m1", "name": "M1", "maxContextTokens": 128000, "maxOutputTokens": 8000, "supportsImages": true },
                    { "id": "m2" }
                ],
                "config": null,
                "base": { "files": {} },
                "agent": { "id": "antigravity_app", "name": "Antigravity" }
            }),
        )
        .expect("builtin projectDirect runs")
        .expect("builtin projectDirect returns patches");
        let direct_files = direct.get("files").expect("direct files patch");
        for file_id in ["main", "legacy"] {
            assert_eq!(
                direct_files[file_id]["set"]["gateway.url"],
                "https://api.example.com"
            );
            assert_eq!(
                direct_files[file_id]["set"]["gateway.apiKey"],
                "sk-antigravity"
            );
            assert_eq!(
                direct_files[file_id]["set"]["gateway.wireProtocol"],
                "openai"
            );
            assert_eq!(
                direct_files[file_id]["set"]["models.defaultModelId"],
                "demo-model"
            );
            assert_eq!(
                direct_files[file_id]["set"]["models.list"][0]["modelId"],
                "m1"
            );
            assert_eq!(
                direct_files[file_id]["set"]["models.list"][0]["maxTokens"],
                128000
            );
            assert_eq!(
                direct_files[file_id]["set"]["models.list"][1]["displayName"],
                "m2"
            );
            assert_eq!(direct_files[file_id]["delete"][0], "models.listSource");
        }

        // A `/v1` base with an empty catalog strips the version and falls back
        // to the selected model.
        let direct_plain = sandbox::call_project_direct(
            &agent.entry,
            &json!({
                "provider": { "baseUrl": "https://api.example.com/v1/", "apiKey": "" },
                "model": "fallback-model",
                "models": [],
                "config": null,
                "base": { "files": {} },
                "agent": { "id": "antigravity_app", "name": "Antigravity" }
            }),
        )
        .expect("builtin projectDirect runs without models")
        .expect("builtin projectDirect returns patches");
        assert_eq!(
            direct_plain["files"]["main"]["set"]["gateway.url"],
            "https://api.example.com"
        );
        assert_eq!(direct_plain["files"]["main"]["set"]["gateway.apiKey"], "");
        assert_eq!(
            direct_plain["files"]["main"]["set"]["models.list"][0]["modelId"],
            "fallback-model"
        );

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

        // The CLI plugin is materialised alongside the desktop one and shares
        // every scope; only its storage root and files differ.
        let cli = discovery
            .agents
            .iter()
            .find(|agent| agent.id == "antigravity_cli")
            .expect("builtin Antigravity CLI agent");
        assert_eq!(cli.name, "Antigravity CLI");
        assert_eq!(cli.icon, "antigravity");
        assert!(matches!(
            cli.name_i18n,
            Some(AgentLocalizedText::Localized { .. })
        ));
        assert!(matches!(
            cli.description_i18n,
            Some(AgentLocalizedText::Localized { .. })
        ));
        assert_eq!(cli.storage.kind, "rootDir");
        assert_eq!(
            cli.storage.root_dir.as_deref(),
            Some("~/.gemini/antigravity-cli")
        );
        assert_eq!(
            cli.storage.root_dir_env.as_deref(),
            Some("ANTIGRAVITY_CLI_HOME")
        );
        assert_eq!(cli.provider_scope(), agent.provider_scope());
        assert_eq!(cli.takeover_scope(), agent.takeover_scope());
        assert_eq!(cli.prompt_scope(), agent.prompt_scope());
        assert_eq!(
            cli.official_account_scope(),
            agent.official_account_scope()
        );
        assert_eq!(cli.providers.mode, "single_active");
        assert_eq!(cli.files.len(), 2);
        assert_eq!(cli.files[0].id, "main");
        assert_eq!(cli.files[1].id, "cli_settings");
        assert_eq!(
            cli.capabilities.session_tool.as_deref(),
            Some("antigravity")
        );
        assert!(cli.sessions.is_none());
        assert!(cli.capabilities.official_accounts.mode == "managed");
        assert_eq!(cli.capabilities.models.management, "full");
        let cli_library = cli.library.as_ref().expect("CLI library");
        assert!(cli_library.skills_force_copy);
        assert_eq!(
            cli_library.skills.as_deref(),
            Some("~/.gemini/antigravity-cli/skills")
        );
        assert_eq!(
            cli_library.mcp.as_deref(),
            Some("~/.gemini/config/mcp_config.json")
        );
        assert_eq!(cli_library.instruction_targets.len(), 4);
        assert!(paths
            .builtin_agents_dir()
            .join("antigravity-cli/agent.js")
            .is_file());

        let cli_connected = sandbox::call_project_gateway(
            &cli.entry,
            &json!({
                "gateway": {
                    "url": "http://127.0.0.1:3425/agent/antigravity_cli",
                    "v1": "http://127.0.0.1:3425/agent/antigravity_cli/v1",
                    "key": "k"
                },
                "model": "demo-model",
                "models": [],
                "config": null,
                "base": { "files": {} },
                "agent": { "id": "antigravity_cli", "name": "Antigravity CLI" }
            }),
        )
        .expect("CLI projectGateway runs")
        .expect("CLI projectGateway returns patches");
        let cli_files = cli_connected.get("files").expect("files patch");
        assert_eq!(
            cli_files["main"]["set"]["gateway.url"],
            "http://127.0.0.1:3425/agent/antigravity_cli"
        );
        assert_eq!(
            cli_files["main"]["set"]["models.defaultModelId"],
            "demo-model"
        );
        assert!(cli_files.get("legacy").is_none());
        assert!(cli_files.get("cli_settings").is_none());

        // The CLI direct projection writes only the shared `main` file.
        let cli_direct = sandbox::call_project_direct(
            &cli.entry,
            &json!({
                "provider": {
                    "baseUrl": "https://api.example.com/v1",
                    "apiKey": "sk-agy"
                },
                "model": "demo-model",
                "models": [{ "id": "m1", "name": "M1" }],
                "config": null,
                "base": { "files": {} },
                "agent": { "id": "antigravity_cli", "name": "Antigravity CLI" }
            }),
        )
        .expect("CLI projectDirect runs")
        .expect("CLI projectDirect returns patches");
        let cli_direct_files = cli_direct.get("files").expect("direct files patch");
        assert_eq!(
            cli_direct_files["main"]["set"]["gateway.url"],
            "https://api.example.com"
        );
        assert_eq!(
            cli_direct_files["main"]["set"]["gateway.apiKey"],
            "sk-agy"
        );
        assert_eq!(
            cli_direct_files["main"]["set"]["models.list"][0]["modelId"],
            "m1"
        );
        assert_eq!(
            cli_direct_files["main"]["delete"][0],
            "models.listSource"
        );
        assert!(cli_direct_files.get("legacy").is_none());
        assert!(cli_direct_files.get("cli_settings").is_none());

        let cli_formatted = sandbox::call_format_models(
            &cli.entry,
            &json!({
                "models": [{ "id": "m1", "name": "M1" }],
                "query": { "format": "antigravity" }
            }),
        )
        .expect("CLI formatModels runs")
        .expect("CLI formatModels returns a value");
        assert_eq!(cli_formatted["list"][0]["modelId"], "m1");
        let cli_notices = sandbox::call_diagnose(&cli.entry, &json!({ "probes": [] }))
            .expect("CLI diagnose runs")
            .expect("CLI diagnose returns notices");
        assert!(!cli_notices.as_array().expect("notice array").is_empty());
    }

    #[test]
    fn builtin_antigravity_catalog_and_probes_enforce_the_documented_limits() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path().join("app-data"));
        let discovery = ensure_and_discover_builtin_agents(&paths, &temp.path().join("home"));
        assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
        let documented_env = [
            "AGY_LLM_GATEWAY_URL",
            "AGY_LLM_GATEWAY_API_KEY",
            "AGY_LLM_GATEWAY_WIRE_PROTOCOL",
            "AGY_LLM_GATEWAY_CA_CERT",
            "AGY_LLM_GATEWAY_MODELS",
            "AGY_LLM_GATEWAY_HEADERS",
        ];
        for agent_id in ["antigravity_app", "antigravity_cli"] {
            let agent = discovery
                .agents
                .iter()
                .find(|agent| agent.id == agent_id)
                .unwrap_or_else(|| panic!("missing builtin {agent_id}"));
            let env_probe = agent
                .probes
                .iter()
                .find(|probe| probe.id == "env_gateway")
                .expect("env gateway probe");
            for name in documented_env {
                assert!(
                    env_probe.names.iter().any(|candidate| candidate == name),
                    "{agent_id} is missing {name}"
                );
            }

            // `~/.gemini/oauth_creds.json` belongs to the Gemini CLI, not to
            // Antigravity's own credential store, and applying a gateway
            // provider never requires signing out of Google: neither package
            // probes for it or reports `google_login_conflict` anymore.
            assert!(
                !agent.probes.iter().any(|probe| probe.id == "google_login"),
                "{agent_id} must not declare the google_login probe"
            );
            let notices = sandbox::call_diagnose(
                &agent.entry,
                &json!({
                    "probes": [
                        { "id": "google_login", "kind": "file", "exists": true },
                        { "id": "admin_settings_programdata", "kind": "file", "exists": true },
                        { "id": "env_gateway", "kind": "env", "exists": true },
                    ]
                }),
            )
            .expect("diagnose runs")
            .expect("diagnose returns notices");
            let codes = notices
                .as_array()
                .expect("notice array")
                .iter()
                .filter_map(|notice| notice["code"].as_str())
                .collect::<Vec<_>>();
            assert!(
                !codes.contains(&"google_login_conflict"),
                "{agent_id} must not report google_login_conflict: {codes:?}"
            );
            assert!(
                codes.contains(&"gateway_mode_restart"),
                "{agent_id} is missing gateway_mode_restart: {codes:?}"
            );
            // The restart notice must only describe the restart; the old Google
            // login conflict wording was removed from both built-in packages.
            let restart_notice = notices
                .as_array()
                .expect("notice array")
                .iter()
                .find(|notice| notice["code"] == "gateway_mode_restart")
                .expect("gateway_mode_restart notice");
            for field in ["title", "message"] {
                for language in ["zh", "en"] {
                    let text = restart_notice[field][language].as_str().unwrap_or_else(|| {
                        panic!("{agent_id} gateway_mode_restart missing {field}.{language}")
                    });
                    assert!(
                        !text.contains("Google") && !text.contains("互斥"),
                        "{agent_id} gateway_mode_restart {field}.{language} still mentions the Google login conflict: {text}"
                    );
                }
            }
            assert!(
                codes.contains(&"admin_settings_override"),
                "{agent_id} is missing admin_settings_override: {codes:?}"
            );
            assert!(
                codes.contains(&"env_override"),
                "{agent_id} is missing env_override: {codes:?}"
            );

            // Antigravity requires maxTokens >= maxOutputTokens * 2 and ignores
            // `supportsThinking` unless effort variants are routed.
            let formatted = sandbox::call_format_models(
                &agent.entry,
                &json!({
                    "models": [
                        {
                            "id": "vendor-model",
                            "name": "Vendor",
                            "maxTokens": 32768,
                            "maxOutputTokens": 32000,
                            "supportsThinking": true,
                        },
                        { "id": "empty-model" },
                    ],
                    "query": { "format": "antigravity" },
                    "defaultModel": "vendor-model",
                }),
            )
            .expect("formatModels runs")
            .expect("formatModels returns a value");
            let list = formatted["list"].as_array().expect("model list");
            assert_eq!(list.len(), 2);
            assert_eq!(list[0]["modelId"], "vendor-model");
            assert_eq!(list[0]["maxTokens"], 32768);
            assert_eq!(list[0]["maxOutputTokens"], 16384);
            assert_eq!(list[0]["supportsThinking"], false);
            assert_eq!(list[1]["maxTokens"], 200000);
            assert_eq!(list[1]["maxOutputTokens"], 32000);
            for entry in list {
                let max_tokens = entry["maxTokens"].as_u64().expect("maxTokens");
                let max_output = entry["maxOutputTokens"].as_u64().expect("maxOutputTokens");
                assert!(max_tokens >= max_output * 2, "{agent_id}: {entry}");
                assert!(max_output >= 1, "{agent_id}: {entry}");
            }

            let catalog = |count: usize| -> Vec<Value> {
                (0..count)
                    .map(|index| json!({"id": format!("m{index}"), "name": format!("M{index}")}))
                    .collect()
            };

            // The 32-entry cap must never drop the configured default model.
            let formatted = sandbox::call_format_models(
                &agent.entry,
                &json!({
                    "models": catalog(40),
                    "query": { "format": "antigravity" },
                    "defaultModel": "m39",
                }),
            )
            .expect("formatModels runs")
            .expect("formatModels returns a value");
            let list = formatted["list"].as_array().expect("model list");
            assert_eq!(list.len(), 32);
            assert_eq!(list[31]["modelId"], "m39");

            // A default inside the window keeps the published order.
            let formatted = sandbox::call_format_models(
                &agent.entry,
                &json!({
                    "models": catalog(40),
                    "query": { "format": "antigravity" },
                    "defaultModel": "m5",
                }),
            )
            .expect("formatModels runs")
            .expect("formatModels returns a value");
            let list = formatted["list"].as_array().expect("model list");
            assert_eq!(list.len(), 32);
            assert_eq!(list[5]["modelId"], "m5");
            assert_eq!(list[31]["modelId"], "m31");

            // The direct projection publishes the same trimmed catalog.
            let direct = sandbox::call_project_direct(
                &agent.entry,
                &json!({
                    "provider": { "baseUrl": "https://api.example.com", "apiKey": "" },
                    "model": "m39",
                    "models": catalog(40),
                    "config": null,
                    "base": { "files": {} },
                    "agent": { "id": agent_id, "name": agent_id },
                }),
            )
            .expect("projectDirect runs")
            .expect("projectDirect returns patches");
            let inline = direct["files"]["main"]["set"]["models.list"]
                .as_array()
                .expect("inline model list");
            assert_eq!(inline.len(), 32);
            assert!(inline.iter().any(|model| model["modelId"] == "m39"));
        }
    }

    #[test]
    fn builtin_antigravity_gateway_effort_variants_expand_and_trim_by_group() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path().join("app-data"));
        let discovery = ensure_and_discover_builtin_agents(&paths, &temp.path().join("home"));
        assert!(discovery.errors.is_empty(), "{:?}", discovery.errors);
        let models = json!([
            {
                "id": "gemini-4-neon",
                "name": "Gemini 4 Neon (High)",
                "maxTokens": 1000000,
                "maxOutputTokens": 700000,
                "supportsImages": true,
                "supportsThinking": true,
                "efforts": ["XHIGH", "low", "medium", "high", "bogus", "low"],
                "defaultEffort": "high",
            },
            {
                "id": "single-effort",
                "name": "Single",
                "supportsThinking": true,
                "efforts": ["low"],
            },
            {
                "id": "thinking-off",
                "name": "Off",
                "supportsThinking": false,
                "efforts": ["low", "high"],
            },
        ]);
        for agent_id in ["antigravity_app", "antigravity_cli"] {
            let agent = discovery
                .agents
                .iter()
                .find(|agent| agent.id == agent_id)
                .unwrap_or_else(|| panic!("missing builtin {agent_id}"));
            let formatted = sandbox::call_format_models(
                &agent.entry,
                &json!({
                    "models": models.clone(),
                    "query": { "format": "antigravity" },
                    "defaultModel": "gemini-4-neon",
                }),
            )
            .expect("formatModels runs")
            .expect("formatModels returns a value");
            let list = formatted["list"].as_array().expect("model list");
            assert_eq!(list.len(), 6, "{agent_id}: {list:?}");
            let expected_levels = [
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
                ("xhigh", "XHigh"),
            ];
            for (index, (level, label)) in expected_levels.iter().enumerate() {
                assert_eq!(
                    list[index]["modelId"],
                    format!("gemini-4-neon@effort-{level}"),
                    "{agent_id}"
                );
                assert_eq!(
                    list[index]["displayName"],
                    format!("Gemini 4 Neon ({label})"),
                    "{agent_id}"
                );
                assert_eq!(list[index]["supportsThinking"], true, "{agent_id}");
                assert_eq!(list[index]["supportsImages"], true, "{agent_id}");
                assert_eq!(list[index]["maxTokens"], 1_000_000, "{agent_id}");
                assert_eq!(list[index]["maxOutputTokens"], 500_000, "{agent_id}");
            }
            assert!(
                !list.iter().any(|entry| entry["modelId"] == "gemini-4-neon"),
                "{agent_id}: the bare model must not be published beside its variants"
            );
            let single = list
                .iter()
                .find(|entry| entry["modelId"] == "single-effort")
                .expect("single effort model");
            assert_eq!(single["supportsThinking"], false, "{agent_id}");
            let thinking_off = list
                .iter()
                .find(|entry| entry["modelId"] == "thinking-off")
                .expect("thinking-off model");
            assert_eq!(thinking_off["supportsThinking"], false, "{agent_id}");
            for entry in list {
                let max_tokens = entry["maxTokens"].as_u64().expect("maxTokens");
                let max_output = entry["maxOutputTokens"].as_u64().expect("maxOutputTokens");
                assert!(max_tokens >= max_output * 2, "{agent_id}: {entry}");
            }

            let project_default_model = |model: &str, model_list: &Value| -> Value {
                let projected = sandbox::call_project_gateway(
                    &agent.entry,
                    &json!({
                        "gateway": {
                            "url": "http://127.0.0.1:3425/agent/demo",
                            "v1": "http://127.0.0.1:3425/agent/demo/v1",
                            "key": "k"
                        },
                        "model": model,
                        "models": model_list.clone(),
                        "config": null,
                        "base": { "files": {} },
                        "agent": { "id": agent_id, "name": agent_id }
                    }),
                )
                .expect("projectGateway runs")
                .expect("projectGateway returns patches");
                projected["files"]["main"]["set"]["models.defaultModelId"].clone()
            };
            assert_eq!(
                project_default_model("gemini-4-neon", &models),
                json!("gemini-4-neon@effort-high"),
                "{agent_id}: explicit defaultEffort wins"
            );
            assert_eq!(
                project_default_model(
                    "m",
                    &json!([{
                        "id": "m",
                        "name": "M",
                        "supportsThinking": true,
                        "efforts": ["low", "medium", "xhigh"]
                    }])
                ),
                json!("m@effort-medium"),
                "{agent_id}: medium is preferred over high"
            );
            assert_eq!(
                project_default_model(
                    "m",
                    &json!([{
                        "id": "m",
                        "name": "M",
                        "supportsThinking": true,
                        "efforts": ["low", "high", "xhigh"]
                    }])
                ),
                json!("m@effort-high"),
                "{agent_id}: high is preferred before the first level"
            );
            assert_eq!(
                project_default_model(
                    "m",
                    &json!([{
                        "id": "m",
                        "name": "M",
                        "supportsThinking": true,
                        "efforts": ["low", "high"],
                        "defaultEffort": "low"
                    }])
                ),
                json!("m@effort-low"),
                "{agent_id}: a valid explicit defaultEffort wins"
            );
            assert_eq!(
                project_default_model(
                    "single-effort",
                    &json!([{
                        "id": "single-effort",
                        "name": "Single",
                        "supportsThinking": true,
                        "efforts": ["low"]
                    }])
                ),
                json!("single-effort"),
                "{agent_id}: single-level models keep the bare id"
            );

            // 10 groups x 4 variants = 40 entries. The cap trims whole groups
            // and reserves room for the default group.
            let groups: Vec<Value> = (0..10)
                .map(|index| {
                    json!({
                        "id": format!("group-{index}"),
                        "name": format!("Group {index}"),
                        "supportsThinking": true,
                        "efforts": ["low", "medium", "high", "xhigh"],
                    })
                })
                .collect();
            let trimmed = sandbox::call_format_models(
                &agent.entry,
                &json!({
                    "models": groups,
                    "query": { "format": "antigravity" },
                    "defaultModel": "group-9",
                }),
            )
            .expect("formatModels runs")
            .expect("formatModels returns a value");
            let trimmed_list = trimmed["list"].as_array().expect("model list");
            assert_eq!(trimmed_list.len(), 32, "{agent_id}");
            for group in 0..10 {
                let prefix = format!("group-{group}@effort-");
                let kept_variants = trimmed_list
                    .iter()
                    .filter(|entry| {
                        entry["modelId"]
                            .as_str()
                            .is_some_and(|id| id.starts_with(&prefix))
                    })
                    .count();
                assert!(
                    kept_variants == 0 || kept_variants == 4,
                    "{agent_id}: group-{group} must be kept or dropped whole, got {kept_variants}"
                );
            }
            assert_eq!(
                trimmed_list[28..]
                    .iter()
                    .map(|entry| entry["modelId"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>(),
                vec![
                    "group-9@effort-low",
                    "group-9@effort-medium",
                    "group-9@effort-high",
                    "group-9@effort-xhigh",
                ],
                "{agent_id}: the default group must stay complete inside the 32 slots"
            );

            // Direct mode never expands variants or enables supportsThinking.
            let direct = sandbox::call_project_direct(
                &agent.entry,
                &json!({
                    "provider": { "baseUrl": "https://api.example.com", "apiKey": "" },
                    "model": "gemini-4-neon",
                    "models": models.clone(),
                    "config": null,
                    "base": { "files": {} },
                    "agent": { "id": agent_id, "name": agent_id },
                }),
            )
            .expect("projectDirect runs")
            .expect("projectDirect returns patches");
            let inline = direct["files"]["main"]["set"]["models.list"]
                .as_array()
                .expect("inline model list");
            assert_eq!(inline[0]["modelId"], "gemini-4-neon", "{agent_id}");
            assert_eq!(inline[0]["supportsThinking"], false, "{agent_id}");
            assert!(
                inline.iter().all(|entry| !entry["modelId"]
                    .as_str()
                    .unwrap()
                    .contains("@effort-")),
                "{agent_id}: direct projection must not publish effort variants"
            );
            assert_eq!(
                direct["files"]["main"]["set"]["models.defaultModelId"],
                json!("gemini-4-neon"),
                "{agent_id}"
            );
        }
    }

    #[test]
    fn registry_caches_discovery_until_files_change_or_it_is_invalidated() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path().join("app-data"));
        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        let registry = AgentRegistry::default();

        let first = registry.discover(&db, &paths).expect("first discovery");
        assert!(first.agents.iter().any(|agent| agent.id == "antigravity_app"));
        assert_eq!(registry.load_count(), 1);

        let second = registry.discover(&db, &paths).expect("cached discovery");
        assert_eq!(second.agents.len(), first.agents.len());
        assert_eq!(registry.load_count(), 1, "unchanged files must hit the cache");

        registry.invalidate();
        let _ = registry.discover(&db, &paths).expect("discovery after invalidation");
        assert_eq!(registry.load_count(), 2);

        // Changing the built-in entry invalidates the fingerprint even when
        // the database and the plugin list are unchanged.
        let entry = paths.builtin_agents_dir().join("antigravity-app/agent.js");
        let mut content = std::fs::read_to_string(&entry).unwrap();
        content.push('\n');
        std::fs::write(&entry, content).unwrap();
        let _ = registry.discover(&db, &paths).expect("discovery after entry change");
        assert_eq!(registry.load_count(), 3);
    }

    #[test]
    fn antigravity_migration_flag_short_circuits_until_reset() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path().join("app-data"));
        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        let registry = AgentRegistry::default();

        assert!(!registry.antigravity_migration_completed());
        registry.ensure_antigravity_migrated(&db, &paths);
        assert!(registry.antigravity_migration_completed());

        registry.reset_antigravity_migration();
        assert!(!registry.antigravity_migration_completed());

        registry.ensure_antigravity_migrated(&db, &paths);
        assert!(registry.antigravity_migration_completed());
    }

    #[test]
    fn storage_providers_and_sync_defaults_are_backward_compatible() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({ "id": "legacy_agent", "config": "~/.legacy.json" }),
            &home,
        )
        .unwrap();

        assert_eq!(manifest.storage.kind, "file");
        assert!(manifest.storage.root_dir.is_none());
        assert!(manifest.storage.root_dir_env.is_none());
        assert_eq!(manifest.provider_scope(), "agent:legacy_agent");
        assert_eq!(manifest.takeover_scope(), "legacy_agent");
        assert_eq!(manifest.prompt_scope(), "agent:legacy_agent");
        assert_eq!(manifest.official_account_scope(), "legacy_agent");
        assert_eq!(manifest.providers.mode, "gateway_only");
        assert!(manifest.sync.is_none());
        assert!(manifest.effective_root_dir().is_none());
    }

    #[test]
    fn shared_scopes_root_dir_and_sync_metadata_are_parsed() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let manifest = parse(
            json!({
                "id": "shared_app",
                "config": "~/.shared/config.json",
                "storage": {
                    "kind": "RootDir",
                    "rootDir": "~/.shared-home",
                    "rootDirEnv": "AI_TOOLBOX_TEST_AGENT_SHARED_ROOT",
                    "providerScope": "agent:shared",
                    "takeoverScope": "shared",
                    "promptScope": "shared_prompt",
                    "officialAccountScope": "shared"
                },
                "providers": { "mode": "SINGLE_ACTIVE" },
                "library": {
                    "instructions": "~/.shared/RULES.md",
                    "instructionTargets": [
                        "~/.shared/RULES.md",
                        " ~/.shared/AGENTS.md ",
                        "   "
                    ],
                    "extraRuleGlobs": ["~/.shared/rules/*.md"],
                    "skillsForceCopy": true,
                    "mcpField": "servers",
                    "detectDir": "~/.shared"
                },
                "sync": {
                    "backupMode": "ALWAYS",
                    "files": [{
                        "id": "cfg",
                        "path": "~/.shared/config.json",
                        "isDirectory": false,
                        "isMcp": false,
                        "sensitive": true,
                        "excludeFromSync": false
                    }]
                }
            }),
            &home,
        )
        .unwrap();

        assert_eq!(manifest.storage.kind, "rootDir");
        assert_eq!(manifest.provider_scope(), "agent:shared");
        assert_eq!(manifest.takeover_scope(), "shared");
        assert_eq!(manifest.prompt_scope(), "agent:shared_prompt");
        assert_eq!(manifest.official_account_scope(), "shared");
        assert_eq!(manifest.providers.mode, "single_active");
        assert_eq!(manifest.storage.root_dir.as_deref(), Some("~/.shared-home"));

        let library = manifest.library.as_ref().unwrap();
        assert!(library.skills_force_copy);
        assert_eq!(library.mcp_field.as_deref(), Some("servers"));
        assert_eq!(library.detect_dir.as_deref(), Some("~/.shared"));
        assert_eq!(
            library.instruction_targets,
            vec!["~/.shared/RULES.md", "~/.shared/AGENTS.md"]
        );
        assert_eq!(library.extra_rule_globs, vec!["~/.shared/rules/*.md"]);

        let targets = manifest.allowed_prompt_targets().unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].0, "~/.shared/RULES.md");
        assert_eq!(targets[1].0, "~/.shared/AGENTS.md");
        assert_eq!(targets[1].1, home.join(".shared").join("AGENTS.md"));

        let sync = manifest.sync.as_ref().unwrap();
        assert_eq!(sync.backup_mode, "always");
        assert_eq!(sync.files.len(), 1);
        assert_eq!(sync.files[0].id, "cfg");
        assert!(sync.files[0].sensitive);
        assert!(!sync.files[0].exclude_from_sync);
    }

    #[test]
    fn root_dir_env_overrides_root_dir_and_unknown_values_fall_back() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let env_name = "AI_TOOLBOX_TEST_AGENT_ROOT_OVERRIDE";
        let env_root = temp.path().join("env-root");
        std::env::set_var(env_name, &env_root);

        let manifest = parse(
            json!({
                "id": "env_agent",
                "config": "~/.env/config.json",
                "storage": {
                    "kind": "directory",
                    "rootDir": "~/.fallback-root",
                    "rootDirEnv": env_name,
                    "providerScope": "Not Valid",
                    "takeoverScope": "agent:not_allowed",
                    "promptScope": ""
                },
                "providers": { "mode": "everything" }
            }),
            &home,
        )
        .unwrap();

        assert_eq!(manifest.effective_root_dir(), Some(env_root.clone()));
        std::env::remove_var(env_name);
        assert_eq!(manifest.storage.kind, "file");
        assert_eq!(manifest.providers.mode, "gateway_only");
        // Invalid shared scopes fall back to the per-agent defaults.
        assert_eq!(manifest.provider_scope(), "agent:env_agent");
        assert_eq!(manifest.takeover_scope(), "env_agent");
        assert_eq!(manifest.prompt_scope(), "agent:env_agent");
    }

    #[test]
    fn instruction_targets_win_over_the_single_instructions_path() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let legacy = parse(
            json!({
                "id": "legacy_prompt",
                "config": "~/.legacy/config.json",
                "capabilities": { "prompt": true },
                "library": { "instructions": "~/.legacy/RULES.md" }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(
            legacy.allowed_prompt_targets().unwrap(),
            vec![(
                "~/.legacy/RULES.md".to_string(),
                home.join(".legacy").join("RULES.md")
            )]
        );

        let multi = parse(
            json!({
                "id": "multi_prompt",
                "config": "~/.multi/config.json",
                "capabilities": { "prompt": true },
                "library": {
                    "instructions": "~/.multi/RULES.md",
                    "instructionTargets": ["~/.multi/A.md", "~/.multi/B.md"]
                }
            }),
            &home,
        )
        .unwrap();
        assert_eq!(multi.allowed_prompt_targets().unwrap().len(), 2);
        assert_eq!(
            prompt_target_path(&multi).unwrap(),
            Some(home.join(".multi").join("A.md"))
        );

        let escaping = parse(
            json!({
                "id": "escaping_prompt",
                "config": "~/.escaping/config.json",
                "capabilities": { "prompt": true },
                "library": { "instructionTargets": ["/etc/passwd"] }
            }),
            &home,
        )
        .unwrap();
        assert!(escaping.allowed_prompt_targets().is_err());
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
    fn writable_paths_reject_execution_and_cross_product_credentials() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        for path in [
            "~/.git-credentials",
            "~/.netrc",
            "~/.npmrc",
            "~/.docker/config.json",
            "~/.config/gh/hosts.yml",
            "~/.config/autostart/app.desktop",
            "~/Library/LaunchAgents/com.example.agent.plist",
            "~/Library/LaunchDaemons/com.example.daemon.plist",
            "~/.claude/.credentials.json",
            "~/.claude/settings.json",
            "~/.codex/config.toml",
            "~/.codex/auth.json",
            "~/.gemini/settings.json",
            "~/.gemini/oauth_creds.json",
        ] {
            let result = parse(json!({ "id": "blocked", "config": path }), &home);
            assert!(result.is_err(), "{path} must be rejected");
        }
    }

    #[test]
    fn writable_paths_still_allow_antigravity_configuration() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        for path in [
            "~/.gemini/config/config.json",
            "~/.gemini/antigravity-cli/settings.json",
            "~/.gemini/GEMINI.md",
            "~/.gemini/antigravity/conversation_summaries.db",
            "~/.antigravity/settings.json",
        ] {
            let result = parse(json!({ "id": "allowed", "config": path }), &home);
            assert!(result.is_ok(), "{path} must stay writable: {result:?}");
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
