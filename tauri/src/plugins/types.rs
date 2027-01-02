//! Serializable DTOs for the gateway plugin system.
//!
//! Records are stored as camelCase JSON so the same shape crosses the Tauri
//! boundary without a translation layer. The SQLite row still carries its own
//! `created_at` / `updated_at` columns; payloads that need to show a timestamp
//! carry their own `installedAt` / `updatedAt` fields.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::coding::proxy_gateway::types::{
    CustomBodyOverride, CustomHeaderOverride, CustomTransformOptions,
};
use crate::plugins::channel_rate_limit::ChannelRateLimitConfig;
use crate::plugins::custom_channels::CustomChannelView;
use crate::plugins::search_hub::types::PluginSearchConfig;
use crate::settings::proxy_pool::ProxySelection;
use crate::plugins::tasks::types::{
    TaskActionDef, TaskBrowserCaptureConfig, TaskFieldDef, TaskRunner, TaskSchedule,
    TaskStatusFieldDef,
};

/// What a plugin contributes to the gateway.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginKind {
    Provider,
    Middleware,
    Both,
    /// A package that only contributes a custom page (`magpie.page` /
    /// `magpie.pages`) with no provider or middleware entry.
    Page,
    /// A package that only adds a CLI agent (`magpie.agent`). It runs in the
    /// rquickjs agent sandbox and never starts Bun.
    Agent,
    /// A host extension: custom top-bar tabs (`aiToolbox.tabs`), read-only
    /// source readers (`aiToolbox.readers`), privacy-model launchers
    /// (`magpie.privacyModels`) and the file / SQLite / network / webview
    /// capabilities those tabs may use.
    Extension,
    #[default]
    Unknown,
}

impl PluginKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Middleware => "middleware",
            Self::Both => "both",
            Self::Page => "page",
            Self::Agent => "agent",
            Self::Extension => "extension",
            Self::Unknown => "unknown",
        }
    }

    /// Map a registry / package `kind` string onto the enum. Provider packages
    /// leave `kind` empty, which is why the empty string means Provider here.
    pub fn from_listing_kind(kind: &str) -> Self {
        match kind.trim().to_ascii_lowercase().as_str() {
            "" | "provider" => Self::Provider,
            "middleware" => Self::Middleware,
            // Pure `magpie.hooks` packages are classified as `Middleware` by
            // the installer; keep listing filters in step with it.
            "hooks" => Self::Middleware,
            "both" => Self::Both,
            "page" => Self::Page,
            "agent" => Self::Agent,
            "extension" | "privacy" => Self::Extension,
            // A tools package is a host module: it keeps a Bun entry and is
            // listed with providers on the plugins page.
            "tools" => Self::Provider,
            _ => Self::Unknown,
        }
    }
}

/// One page a plugin contributes to the host window.
///
/// `entry_file` and `icon_file` are paths relative to the plugin package root,
/// always with forward slashes. Parsing rejects absolute paths, `..`, and any
/// file that resolves outside the package.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPageManifest {
    /// `default` for `magpie.page`, an explicit `id` or a safe slug for an
    /// entry of `magpie.pages`.
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    pub entry_file: String,
    #[serde(default)]
    pub icon_file: Option<String>,
    #[serde(default)]
    pub keep_alive: bool,
    /// Declared port of the plugin's local HTTP service (`magpie.page.service.port`).
    #[serde(default)]
    pub service_port: Option<u16>,
    /// Plugin option that moves `service_port` (`magpie.page.service.option`).
    #[serde(default)]
    pub service_option: Option<String>,
}

/// One item a plugin adds to one of the host's menus (`magpie.actions`).
///
/// Actions are stored on the installed record; a registered action adds the
/// owning plugin and the page it opens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionManifest {
    /// Lower-case letters, digits and dashes (`^[a-z0-9][a-z0-9-]{0,39}$`).
    pub id: String,
    /// `provider` or `agent`.
    pub menu: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
}

/// One panel a plugin adds to one of the host's own pages (`magpie.panels`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPanelManifest {
    pub id: String,
    /// `provider`, `settings`, `usage` or `agents`.
    pub slot: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    /// Panel HTML file, relative to the package root with forward slashes.
    pub entry_file: String,
}

/// One `(sourceKind, tools)` pair a reader supports (`aiToolbox.readers[].supports`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginReaderSupport {
    pub source_kind: String,
    #[serde(default)]
    pub tools: Vec<String>,
}

/// One read-only source reader declared under `aiToolbox.readers`.
///
/// `entry` is a package-relative path with forward slashes. The installer
/// rejects paths that escape the package or point at a non-file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginReaderManifest {
    /// Lower-case letters, digits and dashes (`^[a-z0-9][a-z0-9-]{0,39}$`).
    pub id: String,
    /// Only protocol version 1 is accepted.
    pub protocol_version: u32,
    /// `node` | `bun` | `binary`.
    pub runtime: String,
    pub entry: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub supports: Vec<PluginReaderSupport>,
}

impl PluginReaderManifest {
    /// Whether this reader explicitly declares one host `(toolKey, sourceKind)`
    /// target.
    ///
    /// Automatic routing only matches exact declarations: wildcards (`*`,
    /// `agent:*`) and an empty `tools` list are ignored, so installing one
    /// generic reader can never silently take over an unrelated CLI. Both
    /// selectors are compared case-insensitively so a hand-written manifest
    /// does not create a silent mismatch.
    pub fn supports_exact_target(&self, tool_key: &str, source_kind: &str) -> bool {
        let tool_key = tool_key.trim();
        let source_kind = source_kind.trim();
        if tool_key.is_empty() || source_kind.is_empty() {
            return false;
        }
        self.supports.iter().any(|support| {
            support.source_kind.trim().eq_ignore_ascii_case(source_kind)
                && support.tools.iter().any(|tool| {
                    let tool = tool.trim();
                    !tool.is_empty()
                        && tool != "*"
                        && !tool.eq_ignore_ascii_case("agent:*")
                        && tool.eq_ignore_ascii_case(tool_key)
                })
        })
    }

    /// Every exact `(toolKey, sourceKind)` pair this reader declares.
    ///
    /// Returned normalized to lower case, with wildcards removed and
    /// duplicates collapsed in declaration order. This is the only set that
    /// auto-routes when the plugin is enabled.
    pub fn declared_exact_targets(&self) -> Vec<(String, String)> {
        let mut targets: Vec<(String, String)> = Vec::new();
        for support in &self.supports {
            let source_kind = support.source_kind.trim().to_ascii_lowercase();
            if source_kind.is_empty() {
                continue;
            }
            for tool in &support.tools {
                let tool = tool.trim();
                if tool.is_empty() || tool == "*" || tool.eq_ignore_ascii_case("agent:*") {
                    continue;
                }
                let target = (tool.to_ascii_lowercase(), source_kind.clone());
                if !targets.contains(&target) {
                    targets.push(target);
                }
            }
        }
        targets
    }
}

/// One custom top-bar tab a plugin declares (`aiToolbox.tabs[]`).
///
/// `entry_file` and `icon_file` are package-relative paths with forward
/// slashes. The installer rejects absolute paths, `..`, and anything that
/// resolves outside the package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginTabManifest {
    /// Lower-case letters, digits and dashes (`^[a-z0-9][a-z0-9-]{0,39}$`).
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    pub entry_file: String,
    #[serde(default)]
    pub icon_file: Option<String>,
    #[serde(default = "default_true")]
    pub keep_alive: bool,
}

impl Default for PluginTabManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            titles: BTreeMap::new(),
            entry_file: String::new(),
            icon_file: None,
            keep_alive: true,
        }
    }
}

/// Default span for a gateway widget declaration.
pub const DEFAULT_GATEWAY_WIDGET_SPAN: &str = "full";
/// Default height (CSS pixels) for a gateway widget declaration.
pub const DEFAULT_GATEWAY_WIDGET_HEIGHT: u32 = 220;

/// One gateway dashboard widget a plugin declares (`aiToolbox.gatewayWidgets[]`).
///
/// `entry_file` is a package-relative HTML path with forward slashes. The
/// installer validates it through `resolve_page_entry` (exists, `.html`/`.htm`,
/// stays inside the package).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginGatewayWidgetManifest {
    /// Lower-case letters, digits and dashes (`^[a-z0-9][a-z0-9-]{0,39}$`).
    pub id: String,
    pub title: String,
    pub titles: HashMap<String, String>,
    pub entry_file: String,
    /// Built-in dashboard slots this widget may replace.
    pub replaces: Vec<String>,
    /// `full` or `half`.
    pub default_span: String,
    /// Preferred height in CSS pixels (80..=960), default 220.
    pub default_height: u32,
}

impl Default for PluginGatewayWidgetManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            titles: HashMap::new(),
            entry_file: String::new(),
            replaces: Vec::new(),
            default_span: DEFAULT_GATEWAY_WIDGET_SPAN.to_string(),
            default_height: DEFAULT_GATEWAY_WIDGET_HEIGHT,
        }
    }
}

/// One gateway dashboard widget of an enabled plugin, ready for the host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegisteredPluginGatewayWidget {
    pub plugin_id: String,
    pub plugin_name: String,
    pub package_name: String,
    pub plugin_version: String,
    pub plugin_icon: String,
    pub widget_id: String,
    pub title: String,
    pub titles: HashMap<String, String>,
    pub replaces: Vec<String>,
    pub default_span: String,
    pub default_height: u32,
    pub permissions: Vec<String>,
}

impl Default for RegisteredPluginGatewayWidget {
    fn default() -> Self {
        Self {
            plugin_id: String::new(),
            plugin_name: String::new(),
            package_name: String::new(),
            plugin_version: String::new(),
            plugin_icon: String::new(),
            widget_id: String::new(),
            title: String::new(),
            titles: HashMap::new(),
            replaces: Vec::new(),
            default_span: DEFAULT_GATEWAY_WIDGET_SPAN.to_string(),
            default_height: DEFAULT_GATEWAY_WIDGET_HEIGHT,
            permissions: Vec::new(),
        }
    }
}

/// One scheduled task a package declares (`aiToolbox.tasks[]`).
///
/// The installer validates and normalizes every entry; the task store then
/// materializes one `ScheduledTaskRecord` per manifest task. A `sandbox` task
/// must name a package-relative `.js` / `.mjs` entry that never escapes the
/// package.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginTaskManifest {
    /// Lower-case letters, digits, dashes and underscores
    /// (`^[a-z0-9][a-z0-9_-]{0,39}$`).
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    #[serde(default)]
    pub description: String,
    /// `sandbox` | `host` | `event`.
    pub runner: TaskRunner,
    /// Package-relative script path (`sandbox`) or export entry hint.
    #[serde(default)]
    pub entry: String,
    /// Custom tab whose page receives `event` runner dispatches.
    #[serde(default)]
    pub tab_id: Option<String>,
    #[serde(default)]
    pub default_schedule: TaskSchedule,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
    #[serde(default = "default_task_timeout_secs")]
    pub timeout_secs: u32,
    #[serde(default)]
    pub fields: Vec<TaskFieldDef>,
    #[serde(default)]
    pub actions: Vec<TaskActionDef>,
    #[serde(default)]
    pub status_fields: Vec<TaskStatusFieldDef>,
    /// Optional task-scoped network allow-list (`example.com`, `*.example.com`, `*`).
    /// When empty, manifest tasks inherit `aiToolbox.net.allowHosts`.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Optional task-level persistent built-in browser capture contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_capture: Option<TaskBrowserCaptureConfig>,
}

fn default_task_timeout_secs() -> u32 {
    crate::plugins::tasks::types::DEFAULT_TIMEOUT_SECS
}

impl Default for PluginTaskManifest {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            titles: BTreeMap::new(),
            description: String::new(),
            runner: TaskRunner::Sandbox,
            entry: String::new(),
            tab_id: None,
            default_schedule: TaskSchedule::default(),
            default_enabled: true,
            timeout_secs: default_task_timeout_secs(),
            fields: Vec::new(),
            actions: Vec::new(),
            status_fields: Vec::new(),
            domains: Vec::new(),
            browser_capture: None,
        }
    }
}

/// One item of a plugin's system-tray shortcut menu (`aiToolbox.tray.items[]`).
///
/// The manifest form and the runtime `setItems` form share this shape; the
/// installer validates both through the same rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTrayMenuItem {
    /// `item` | `check` | `separator` | `submenu`. `type` is accepted as an
    /// alias so manifests can use either spelling.
    #[serde(default = "default_tray_item_kind", alias = "type")]
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub checked: bool,
    /// `openTab` | `openWindow` | `event`.
    #[serde(default = "default_tray_action")]
    pub action: String,
    #[serde(default)]
    pub tab_id: Option<String>,
    #[serde(default)]
    pub open_tab: bool,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    /// Nested items of a `submenu`; at most one level below the top level.
    #[serde(default)]
    pub children: Vec<PluginTrayMenuItem>,
}

impl Default for PluginTrayMenuItem {
    fn default() -> Self {
        Self {
            kind: default_tray_item_kind(),
            id: String::new(),
            title: String::new(),
            titles: BTreeMap::new(),
            enabled: true,
            checked: false,
            action: default_tray_action(),
            tab_id: None,
            open_tab: false,
            url: None,
            profile: None,
            width: None,
            height: None,
            children: Vec::new(),
        }
    }
}

/// A plugin's system-tray shortcut menu (`aiToolbox.tray`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginTrayManifest {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    #[serde(default)]
    pub items: Vec<PluginTrayMenuItem>,
}

/// The tray menu a plugin currently shows: a runtime `setItems` override when
/// one exists, otherwise its static `aiToolbox.tray` manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionTrayItemsSnapshot {
    /// `dynamic` | `manifest` | `none`.
    pub source: String,
    pub title: String,
    pub titles: BTreeMap<String, String>,
    pub items: Vec<PluginTrayMenuItem>,
}

/// One custom tab of an enabled plugin, ready for the host's top bar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RegisteredPluginTab {
    pub plugin_id: String,
    pub plugin_name: String,
    pub package_name: String,
    pub plugin_version: String,
    pub plugin_icon: String,
    pub tab_id: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    /// The tab icon as `data:<mime>;base64,...`, when it exists and is small.
    #[serde(default)]
    pub icon_data_url: Option<String>,
    #[serde(default)]
    pub keep_alive: bool,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub fs_roots: Vec<PluginDeclaredFsRoot>,
    #[serde(default)]
    pub net_allow_hosts: Vec<String>,
}

/// One directory or file a plugin asks the user to grant (`aiToolbox.fsRoots[]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginDeclaredFsRoot {
    /// Lower-case letters, digits, dashes and underscores
    /// (`^[a-z0-9][a-z0-9_-]{0,39}$`).
    pub id: String,
    /// Absolute path or a `~`-prefixed path, as declared by the package.
    pub path: String,
    /// `dir` | `file`.
    pub kind: String,
    /// `read` | `readwrite`.
    pub mode: String,
    pub label: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub reason: String,
}

impl Default for PluginDeclaredFsRoot {
    fn default() -> Self {
        Self {
            id: String::new(),
            path: String::new(),
            kind: "dir".to_string(),
            mode: "read".to_string(),
            label: String::new(),
            labels: BTreeMap::new(),
            reason: String::new(),
        }
    }
}

/// One approved directory or file grant, persisted in
/// `<app_data>/plugins/extension-grants.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionFsGrant {
    pub id: String,
    pub plugin_id: String,
    /// `declared` | `picked`.
    pub source: String,
    #[serde(default)]
    pub declared_id: Option<String>,
    /// `dir` | `file`.
    pub kind: String,
    /// `read` | `readwrite`.
    pub mode: String,
    /// Canonical absolute path at approval time.
    pub path: String,
    pub label: String,
    pub granted_at: String,
}

/// One remembered `process:spawn` approval, persisted in
/// `<app_data>/plugins/extension-process-grants.json`.
///
/// A grant matches exactly one plugin, executable path, argument list and
/// working directory; nothing here is trusted without a fresh plugin and
/// permission check.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionProcessGrant {
    pub id: String,
    pub plugin_id: String,
    pub executable_path: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub label: String,
    pub granted_at: String,
}

/// One declared root plus its live status, for the permissions UI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DeclaredFsRootStatus {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub mode: String,
    pub label: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub reason: String,
    pub exists: bool,
    pub approved: bool,
    #[serde(default)]
    pub grant_id: Option<String>,
}

/// One action of an enabled plugin, ready for the host's menus.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredPluginAction {
    pub plugin_id: String,
    pub plugin_name: String,
    /// The plugin page picking this action opens.
    pub page_id: String,
    pub id: String,
    pub menu: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
}

/// One panel of an enabled plugin, ready for the host's own pages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredPluginPanel {
    pub plugin_id: String,
    pub plugin_name: String,
    pub panel_id: String,
    pub slot: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// One exact declared reader target and its current routing state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderTargetStatus {
    pub tool_key: String,
    pub source_kind: String,
    /// `active` | `disabled` | `shadowed` | `unsupported`.
    pub status: String,
    /// The plugin currently owning this target when `status` is `shadowed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by_plugin_id: Option<String>,
}

/// One reader contributed by an installed plugin, with runtime readiness.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredPluginReader {
    pub plugin_id: String,
    pub plugin_name: String,
    pub package_name: String,
    pub plugin_version: String,
    pub plugin_enabled: bool,
    pub reader_id: String,
    pub protocol_version: u32,
    pub runtime: String,
    pub entry: String,
    pub capabilities: Vec<String>,
    pub supports: Vec<PluginReaderSupport>,
    pub runtime_available: bool,
    pub runtime_path: Option<String>,
    pub runtime_source: Option<String>,
    /// Exact declared targets with their current routing state.
    #[serde(default)]
    pub active_targets: Vec<ReaderTargetStatus>,
}

/// Input for `plugins_probe_reader`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderProbeInput {
    pub plugin_id: String,
    pub reader_id: String,
    #[serde(default)]
    pub tool_key: Option<String>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// One discovered file shown by a probe.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderProbeEntry {
    pub root_id: String,
    pub rel_path: String,
    pub size: u64,
    pub modified_nanos: u64,
}

/// The explicit read-only probe result. Operational failures are reported in
/// the payload (`ok: false`) instead of as a command error so the UI can show
/// the failing stage and stable error code.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderProbeResult {
    pub ok: bool,
    pub stage: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub duration_ms: u64,
    pub protocol_version: Option<u32>,
    pub capabilities: Vec<String>,
    pub runtime_path: Option<String>,
    pub root_paths: Vec<String>,
    pub discovered_count: usize,
    pub sample_entries: Vec<ReaderProbeEntry>,
}

/// One runtime-path probe result for the settings page.
///
/// `source` is `manual` for a typed path, `system` for a PATH-resolved Node.js
/// or Bun, and `managed` for the app-managed Bun download.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReaderRuntimePathProbe {
    pub ok: bool,
    pub version: Option<String>,
    pub resolved_path: Option<String>,
    pub source: Option<String>,
    pub error: Option<String>,
}

/// One asynchronous gateway hook's aggregate diagnostics, as the Bun host
/// reports them and the plugins page shows them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayHookStateDto {
    pub plugin_id: String,
    pub plugin_spec: String,
    pub plugin_name: String,
    pub calls: u64,
    pub failures: u64,
    pub avg_millis: f64,
    pub last_outcome: String,
    pub last_bytes: u64,
    /// Load error reported by the Bun host, present when the plugin's hooks
    /// module failed to load (`lastOutcome = "load_error"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// One page of an enabled plugin, ready for the frontend's page sidebar.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredPluginPage {
    pub plugin_id: String,
    pub plugin_name: String,
    pub package_name: String,
    pub plugin_version: String,
    /// The plugin package's own icon name (`magpie.icon`), not a data URL.
    pub plugin_icon: String,
    pub page_id: String,
    pub title: String,
    #[serde(default)]
    pub titles: BTreeMap<String, String>,
    /// The page icon as `data:<mime>;base64,...`, when it exists and is small.
    #[serde(default)]
    pub icon_data_url: Option<String>,
    #[serde(default)]
    pub keep_alive: bool,
    #[serde(default)]
    pub service_port: Option<u16>,
    #[serde(default)]
    pub service_option: Option<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
}

/// Everything a host page needs to load one plugin page through the local
/// page server.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPageSession {
    pub plugin_id: String,
    pub page_id: String,
    /// Token-scoped `http://127.0.0.1:<port>/_plugin/<token>/<entry>`.
    pub url: String,
    /// The plugin's own local service, when it declares one.
    #[serde(default)]
    pub service_url: Option<String>,
    #[serde(default = "empty_json_object")]
    pub options: Value,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub keep_alive: bool,
    /// Whether the page frame may carry `allow-same-origin` for this session.
    #[serde(default)]
    pub allow_same_origin: bool,
    /// Whether the page is served from an origin isolated from the host panel.
    #[serde(default)]
    pub isolated_origin: bool,
}

/// External sources a plugin package asks its page CSP to allow.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginPageCspManifest {
    #[serde(default)]
    pub script_src: Vec<String>,
    #[serde(default)]
    pub connect_src: Vec<String>,
    #[serde(default)]
    pub img_src: Vec<String>,
    #[serde(default)]
    pub frame_src: Vec<String>,
}

/// Maximum number of external sources accepted per CSP directive.
pub const MAX_PAGE_CSP_SOURCES_PER_DIRECTIVE: usize = 32;

impl PluginPageCspManifest {
    pub fn is_empty(&self) -> bool {
        self.script_src.is_empty()
            && self.connect_src.is_empty()
            && self.img_src.is_empty()
            && self.frame_src.is_empty()
    }

    /// Whether `new` declares any source that `old` did not approve.
    pub fn has_unapproved_additions(old: &Self, new: &Self) -> bool {
        fn adds(old_sources: &[String], new_sources: &[String]) -> bool {
            new_sources
                .iter()
                .any(|source| !old_sources.iter().any(|existing| existing == source))
        }
        adds(&old.script_src, &new.script_src)
            || adds(&old.connect_src, &new.connect_src)
            || adds(&old.img_src, &new.img_src)
            || adds(&old.frame_src, &new.frame_src)
    }
}

/// User-approved page policy flags persisted per plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginPagePolicy {
    pub allow_external_csp: bool,
    pub allow_same_origin: bool,
}

/// Partial update for [`PluginPagePolicy`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginPagePolicyPatch {
    #[serde(default)]
    pub allow_external_csp: Option<bool>,
    #[serde(default)]
    pub allow_same_origin: Option<bool>,
}

/// Public view of one plugin's page policy and environment capabilities.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPagePolicyView {
    pub plugin_id: String,
    pub page_csp: PluginPageCspManifest,
    pub has_declared_page_csp: bool,
    pub allow_external_csp: bool,
    pub allow_same_origin: bool,
    pub effective_allow_same_origin: bool,
    pub isolated_origin: bool,
    pub isolated_origin_reason: Option<String>,
}

fn is_valid_origin_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || character == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

fn normalize_origin_with_options(
    raw: &str,
    allow_root_slash: bool,
    allow_wildcard: bool,
) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || trimmed
            .chars()
            .any(|character| matches!(character, ';' | ',' | '\'' | '"' | '`' | '\\' | '@' | '?' | '#'))
    {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    let (scheme, rest) = if let Some(rest) = lowered.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = lowered.strip_prefix("http://") {
        ("http", rest)
    } else {
        return None;
    };
    let rest = if allow_root_slash {
        rest.strip_suffix('/').unwrap_or(rest)
    } else {
        rest
    };
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    let (host, port_raw) = if let Some(after_bracket) = rest.strip_prefix('[') {
        let end = after_bracket.find(']')?;
        let inside = &after_bracket[..end];
        let ip: std::net::Ipv6Addr = inside.parse().ok()?;
        let tail = &after_bracket[end + 1..];
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (format!("[{}]", ip), port)
    } else {
        let mut parts = rest.splitn(2, ':');
        let raw_host = parts.next()?;
        let port = parts.next();
        if raw_host.is_empty() {
            return None;
        }
        let host = if let Some(domain) = raw_host.strip_prefix("*.") {
            if !allow_wildcard || scheme != "https" || !is_valid_origin_hostname(domain) {
                return None;
            }
            format!("*.{domain}")
        } else if raw_host.contains('*') {
            return None;
        } else if let Ok(ip) = raw_host.parse::<std::net::Ipv4Addr>() {
            ip.to_string()
        } else if is_valid_origin_hostname(raw_host) {
            raw_host.to_string()
        } else {
            return None;
        };
        (host, port)
    };
    let port = match port_raw {
        None => None,
        Some(raw_port) => {
            if raw_port.is_empty() || !raw_port.chars().all(|character| character.is_ascii_digit()) {
                return None;
            }
            let port: u16 = raw_port.parse().ok()?;
            if port == 0 {
                return None;
            }
            if (scheme == "http" && port == 80) || (scheme == "https" && port == 443) {
                None
            } else {
                Some(port)
            }
        }
    };
    Some(match port {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// Normalize one CSP source declared by a plugin page.
///
/// Only `http(s)` origins are accepted (with an optional trailing root `/`),
/// plus `https://*.example.com` wildcards. `data:`, `javascript:`, `blob:`,
/// bare `*`, paths, queries, fragments and credentials are rejected.
pub fn normalize_page_csp_source(raw: &str) -> Option<String> {
    normalize_origin_with_options(raw, true, true)
}

/// Normalize a strict `http(s)` Origin (no path, query, fragment, credentials
/// or wildcard).
pub fn normalize_http_origin(raw: &str) -> Option<String> {
    normalize_origin_with_options(raw, false, false)
}

/// Extract the normalized origin from a full `http(s)` URL.
pub fn origin_from_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = match parsed.host()? {
        url::Host::Ipv6(ip) => format!("[{}]", ip),
        url::Host::Ipv4(ip) => ip.to_string(),
        url::Host::Domain(domain) => {
            let domain = domain.to_ascii_lowercase();
            if !is_valid_origin_hostname(&domain) {
                return None;
            }
            domain
        }
    };
    let mut origin = format!("{}://{}", parsed.scheme(), host);
    if let Some(port) = parsed.port() {
        origin.push_str(&format!(":{port}"));
    }
    Some(origin)
}

/// Launcher declared by `magpie.privacyModels` for a plugin-local detector.
///
/// M4a stores the declaration; the host does not start the process yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPrivacyModelsLauncher {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

/// A name written once (`"Silencer"`, stored as `{"en": "Silencer"}`) or per
/// language (`{"en": "...", "zh": "..."}`), matching Magpie's `Localized`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginLocalizedText(pub BTreeMap<String, String>);

impl PluginLocalizedText {
    pub fn from_text(text: impl Into<String>) -> Self {
        let mut text_map = BTreeMap::new();
        text_map.insert("en".to_string(), text.into());
        Self(text_map)
    }

    pub fn pick(&self, language: &str) -> String {
        if let Some(value) = self.0.get(language).filter(|value| !value.is_empty()) {
            return value.clone();
        }
        if let Some((base, _)) = language.split_once('-') {
            if let Some(value) = self.0.get(base).filter(|value| !value.is_empty()) {
                return value.clone();
            }
        }
        if let Some(value) = self.0.get("en").filter(|value| !value.is_empty()) {
            return value.clone();
        }
        self.0
            .values()
            .find(|value| !value.is_empty())
            .cloned()
            .unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.values().all(|value| value.is_empty())
    }
}

impl Serialize for PluginLocalizedText {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PluginLocalizedText {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum LocalizedRaw {
            Text(String),
            Map(BTreeMap<String, String>),
        }
        match LocalizedRaw::deserialize(deserializer)? {
            LocalizedRaw::Text(text) => Ok(Self::from_text(text)),
            LocalizedRaw::Map(map) => Ok(Self(map)),
        }
    }
}

/// One switch a `magpie.privacyRules` package adds under privacy settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPrivacyRuleCategory {
    /// Lower-case id unique inside the package (`^[a-z0-9][a-z0-9_-]{0,63}$`).
    pub id: String,
    #[serde(default)]
    pub name: PluginLocalizedText,
    #[serde(default)]
    pub summary: PluginLocalizedText,
    /// Span label the launcher writes and the placeholder kind it becomes
    /// (`^[A-Z][A-Z0-9_]{0,23}$`).
    pub label: String,
    #[serde(default)]
    pub on: bool,
}

/// A rule pack declared in `magpie.privacyRules`. Its launcher speaks the
/// same `pf-serve` protocol as plugin models but reads no model files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPrivacyRulesManifest {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub name: PluginLocalizedText,
    #[serde(default)]
    pub summary: PluginLocalizedText,
    #[serde(default)]
    pub categories: Vec<PluginPrivacyRuleCategory>,
}

/// What a plugin package declares beyond its provider entry.
///
/// The installer resolves these from the package manifest. `unsupported`
/// lists the declarations this build does not consume yet, so the UI can say
/// so instead of pretending the whole package works.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributions {
    #[serde(default)]
    pub has_hooks: bool,
    #[serde(default)]
    pub hooks_entry: String,
    #[serde(default)]
    pub has_panels: bool,
    #[serde(default)]
    pub has_actions: bool,
    #[serde(default)]
    pub has_replaces: bool,
    #[serde(default)]
    pub has_agent: bool,
    /// Whether the package declared at least one valid `aiToolbox.readers` entry.
    #[serde(default)]
    pub has_readers: bool,
    /// Whether the package declared at least one valid `aiToolbox.tabs` entry.
    #[serde(default)]
    pub has_tabs: bool,
    /// Whether the package declared at least one valid `aiToolbox.gatewayWidgets` entry.
    #[serde(default)]
    pub has_gateway_widgets: bool,
    /// Whether the package declared a non-empty `aiToolbox.tray` menu.
    #[serde(default)]
    pub has_tray: bool,
    /// Whether the package declared at least one valid `aiToolbox.tasks` entry.
    #[serde(default)]
    pub has_tasks: bool,
    /// Whether the package declared a valid `privacyModels` launcher. The
    /// launcher itself is kept even while inference is not implemented yet.
    #[serde(default)]
    pub has_privacy_models: bool,
    #[serde(default)]
    pub privacy_models: Option<PluginPrivacyModelsLauncher>,
    /// Whether the package declared a valid `magpie.privacyRules` rule pack.
    #[serde(default)]
    pub has_privacy_rules: bool,
    #[serde(default)]
    pub unsupported_features: Vec<String>,
}

/// What a package's `magpie.providers.<id>.risk` says about one vendor
/// (Magpie's `risk.go`): `true` in the manifest means "the vendor may
/// suspend or ban an account used through the tool", and a string adds the
/// plugin author's own note (at most 300 characters, single line).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRiskManifest {
    /// The plugin's own note, cleaned and capped; `None` when it declared
    /// only `true`, or when its note had control/format characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One installed plugin package.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginRecord {
    pub id: String,
    pub spec: String,
    pub package_name: String,
    pub display_name: String,
    pub version: String,
    pub kind: PluginKind,
    pub enabled: bool,
    /// `npm` | `github` | `local`.
    pub source_type: String,
    #[serde(default)]
    pub market_id: Option<String>,
    #[serde(default)]
    pub local_path: String,
    #[serde(default)]
    pub middleware_entry: String,
    #[serde(default)]
    pub has_provider_entry: bool,
    #[serde(default)]
    pub providers: Vec<String>,
    /// `magpie.providers.<id>.risk` declarations, by provider id (Magpie's
    /// `risk.go`). Empty for old records and packages without one.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub provider_risks: BTreeMap<String, ProviderRiskManifest>,
    /// Provider ids whose `magpie.providers.<id>.localFolder` is strictly
    /// `true`: their vendor CLI runs in a folder on this computer (Magpie's
    /// `local_folder.go`). Empty for old records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_folder_providers: Vec<String>,
    /// Custom pages the package declares (`magpie.page` / `magpie.pages`).
    #[serde(default)]
    pub pages: Vec<PluginPageManifest>,
    /// Items the package adds to the host's menus (`magpie.actions`).
    #[serde(default)]
    pub actions: Vec<PluginActionManifest>,
    /// User-chosen middleware order. `None` keeps the plugin in install order
    /// after every explicitly ordered plugin; an absent field keeps old
    /// records compatible without a migration.
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// Panels the package adds to the host's own pages (`magpie.panels`).
    #[serde(default)]
    pub panels: Vec<PluginPanelManifest>,
    /// Read-only source readers the package declares (`aiToolbox.readers`).
    #[serde(default)]
    pub readers: Vec<PluginReaderManifest>,
    /// Custom top-bar tabs the package declares (`aiToolbox.tabs`).
    #[serde(default)]
    pub tabs: Vec<PluginTabManifest>,
    /// Gateway dashboard widgets the package declares (`aiToolbox.gatewayWidgets`).
    #[serde(default)]
    pub gateway_widgets: Vec<PluginGatewayWidgetManifest>,
    /// System-tray shortcut menu the package declares (`aiToolbox.tray`).
    #[serde(default)]
    pub tray: Option<PluginTrayManifest>,
    /// Scheduled tasks the package declares (`aiToolbox.tasks`).
    #[serde(default)]
    pub tasks: Vec<PluginTaskManifest>,
    /// Directories and files the package asks the user to grant
    /// (`aiToolbox.fsRoots`).
    #[serde(default)]
    pub fs_roots: Vec<PluginDeclaredFsRoot>,
    /// Hosts the package may reach through the host's network proxy
    /// (`aiToolbox.net.allowHosts`).
    #[serde(default)]
    pub net_allow_hosts: Vec<String>,
    /// Reads the package asks its pages to be granted (`magpie.permissions`
    /// merged with `aiToolbox.permissions`).
    #[serde(default)]
    pub permissions: Vec<String>,
    /// External CSP sources declared by `aiToolbox.pageCsp`.
    #[serde(default)]
    pub page_csp: PluginPageCspManifest,
    /// User-approved page policy flags.
    #[serde(default)]
    pub page_policy: PluginPagePolicy,
    /// Capability matrix resolved from the package manifest.
    #[serde(default)]
    pub contributions: PluginContributions,
    /// Validated `magpie.privacyRules` declaration, when the package has one.
    /// Absent on old records and on packages without a rule pack.
    #[serde(default)]
    pub privacy_rules: Option<PluginPrivacyRulesManifest>,
    #[serde(default = "empty_json_object")]
    pub options: Value,
    #[serde(default)]
    pub summary: BTreeMap<String, String>,
    /// The icon shown in the plugin list: `aiToolbox.icon` / `magpie.icon` as
    /// declared (a brand name or URL), a `data:image/...` URL derived from a
    /// package-relative image, or the first tab/page icon as a fallback.
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub installed_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub last_error: Option<String>,
}

impl InstalledPluginRecord {
    /// Whether the package declares at least one task that must run inside the
    /// Bun host (`runner: "host"`). Sandbox and event tasks never need it.
    pub fn has_host_tasks(&self) -> bool {
        self.tasks
            .iter()
            .any(|task| task.runner == TaskRunner::Host)
    }

    /// A package that is only UI or a privacy-model launcher: it has no
    /// provider entry, no middleware, no asynchronous gateway hooks and no
    /// page declares a local service, so nothing of it belongs in the Bun
    /// host.
    ///
    /// Custom tabs, reader-only and privacy-model-only packages count as UI
    /// here: they must never start Bun just because an option or an install
    /// reload ran.
    pub fn is_page_only(&self) -> bool {
        let has_ui = !self.pages.is_empty()
            || !self.panels.is_empty()
            || !self.tabs.is_empty()
            || !self.gateway_widgets.is_empty()
            || !self.readers.is_empty()
            || !self.tasks.is_empty()
            || self.contributions.has_privacy_models
            || self.contributions.has_privacy_rules
            || self
                .tray
                .as_ref()
                .is_some_and(|tray| !tray.items.is_empty());
        !self.has_provider_entry
            && !self.contributions.has_hooks
            && self.middleware_entry.trim().is_empty()
            && has_ui
            && self.pages.iter().all(|page| page.service_port.is_none())
    }
}

/// One plugin tool as the tools MCP server and the plugins page name it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolDto {
    pub plugin_id: String,
    pub plugin_spec: String,
    pub plugin_name: String,
    pub tool_name: String,
    pub mcp_name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Every tool the enabled provider plugins offer, plus where the gateway
/// serves them as a Streamable HTTP MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolsSummaryDto {
    pub endpoint_url: String,
    pub alias_url: String,
    pub gateway_running: bool,
    pub mcp_server_id: Option<String>,
    pub tools: Vec<PluginToolDto>,
}

/// One configured market registry.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketSourceRecord {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    /// The built-in Magpie Community source. It may be disabled but never
    /// deleted, so the offline fallback list always has an owner.
    pub builtin: bool,
    #[serde(default)]
    pub plugin_count: usize,
    #[serde(default)]
    pub last_synced_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// One listing after every market has been merged and npm metadata applied.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketPluginListing {
    pub package: String,
    pub name: String,
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub community: bool,
    #[serde(default)]
    pub replaces: Option<String>,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub summary: BTreeMap<String, String>,
    /// Every market that lists this package, in source order.
    #[serde(default)]
    pub market_ids: Vec<String>,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub weekly_downloads: Option<u64>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    /// `Some(false)` only when npm explicitly answered 404; `None` means
    /// "unknown" and must stay visible.
    #[serde(default)]
    pub npm_published: Option<bool>,
    /// Whether the official community dist branch provides this package. Only
    /// queried after npm explicitly answered 404.
    #[serde(default)]
    pub dist_published: Option<bool>,
    /// Set for host built-in agents; the UI installs them through the agent
    /// commands instead of npm.
    #[serde(default)]
    pub builtin_agent_id: Option<String>,
    /// The install spec a catalog entry was validated against
    /// (`github:owner/repo` or the npm package name).
    #[serde(default)]
    pub install_spec: Option<String>,
    #[serde(default)]
    pub stars: Option<u64>,
    #[serde(default)]
    pub pushed_at: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    /// Discovered from an unreviewed GitHub community catalog rather than the
    /// curated market. Such listings are not enriched through npm/dist.
    #[serde(default)]
    pub unverified: bool,
}

/// Default per-file limit for reader workers, in MiB.
pub const READER_MAX_FILE_SIZE_MB_DEFAULT: u64 = 256;
/// Smallest configurable non-zero per-file limit, in MiB.
pub const READER_MAX_FILE_SIZE_MB_MIN: u64 = 16;
/// Largest configurable per-file limit, in MiB.
pub const READER_MAX_FILE_SIZE_MB_MAX: u64 = 4096;
/// Default total job budget for one reader worker, in seconds.
pub const READER_JOB_TIMEOUT_SECS_DEFAULT: u64 = 1800;
/// Smallest configurable non-zero job budget, in seconds.
pub const READER_JOB_TIMEOUT_SECS_MIN: u64 = 60;
/// Largest configurable job budget, in seconds.
pub const READER_JOB_TIMEOUT_SECS_MAX: u64 = 7200;
/// Default inter-frame silence budget for reader workers, in seconds.
pub const READER_IDLE_TIMEOUT_SECS_DEFAULT: u64 = 60;
/// Smallest inter-frame silence budget, in seconds. Zero is not allowed: the
/// idle timeout is the only guard left when the job budget is unlimited.
pub const READER_IDLE_TIMEOUT_SECS_MIN: u64 = 10;
/// Largest inter-frame silence budget, in seconds.
pub const READER_IDLE_TIMEOUT_SECS_MAX: u64 = 600;

/// Normalize a persisted reader file-size limit. `0` stays "unlimited";
/// every other value is clamped into the documented range.
pub fn normalize_reader_max_file_size_mb(value: u64) -> u64 {
    if value == 0 {
        0
    } else {
        value.clamp(READER_MAX_FILE_SIZE_MB_MIN, READER_MAX_FILE_SIZE_MB_MAX)
    }
}

/// Normalize a persisted reader job timeout. `0` stays "unlimited"; every
/// other value is clamped into the documented range.
pub fn normalize_reader_job_timeout_secs(value: u64) -> u64 {
    if value == 0 {
        0
    } else {
        value.clamp(READER_JOB_TIMEOUT_SECS_MIN, READER_JOB_TIMEOUT_SECS_MAX)
    }
}

/// Normalize a persisted reader idle timeout. Unlike the other two limits it
/// must stay positive, because it is the hang guard of last resort.
pub fn normalize_reader_idle_timeout_secs(value: u64) -> u64 {
    value.clamp(READER_IDLE_TIMEOUT_SECS_MIN, READER_IDLE_TIMEOUT_SECS_MAX)
}

/// Default idle minutes before the Bun host sleeps when idle sleep is enabled.
pub const HOST_IDLE_SLEEP_MINUTES_DEFAULT: u64 = 10;
/// Smallest configurable host idle sleep threshold, in minutes.
pub const HOST_IDLE_SLEEP_MINUTES_MIN: u64 = 1;
/// Largest configurable host idle sleep threshold, in minutes (24 hours).
pub const HOST_IDLE_SLEEP_MINUTES_MAX: u64 = 1440;

/// Normalize a persisted host idle sleep threshold into the documented range.
pub fn normalize_host_idle_sleep_minutes(value: u64) -> u64 {
    value.clamp(HOST_IDLE_SLEEP_MINUTES_MIN, HOST_IDLE_SLEEP_MINUTES_MAX)
}

/// Maximum number of tags one channel may carry.
pub const MAX_CHANNEL_TAGS: usize = 32;
/// Maximum number of characters in one channel tag.
pub const MAX_CHANNEL_TAG_CHARS: usize = 40;

/// Trim, drop blanks, de-duplicate and validate channel tags.
///
/// The first occurrence wins so user order is preserved. Blank input entries
/// are skipped, oversized tags and too many distinct tags are rejected.
pub fn normalize_channel_tags(tags: &[String]) -> Result<Vec<String>, String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut normalized: Vec<String> = Vec::new();
    for raw in tags {
        let tag = raw.trim();
        if tag.is_empty() {
            continue;
        }
        let char_count = tag.chars().count();
        if char_count > MAX_CHANNEL_TAG_CHARS {
            return Err(format!(
                "Channel tag is too long: {char_count} characters (maximum {MAX_CHANNEL_TAG_CHARS})"
            ));
        }
        if seen.insert(tag.to_string()) {
            normalized.push(tag.to_string());
        }
    }
    if normalized.len() > MAX_CHANNEL_TAGS {
        return Err(format!(
            "Too many channel tags: {} (maximum {})",
            normalized.len(),
            MAX_CHANNEL_TAGS
        ));
    }
    Ok(normalized)
}

/// Best-effort tag normalization for values read back from storage.
///
/// Trims, skips blank entries and removes duplicates in first-seen order
/// without failing on legacy or over-limit data.
pub fn normalize_channel_tags_lenient(tags: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    tags.iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
        .filter(|tag| seen.insert(tag.to_string()))
        .map(str::to_string)
        .collect()
}

/// Input for bulk tag management across custom and plugin channels.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkManageChannelTagsInput {
    #[serde(default)]
    pub channel_ids: Vec<String>,
    #[serde(default)]
    pub add_tags: Vec<String>,
    #[serde(default)]
    pub remove_tags: Vec<String>,
}

/// Result of one bulk channel tag management call.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BulkManageChannelTagsResult {
    pub updated_count: usize,
    pub custom_channels: Vec<CustomChannelView>,
    pub provider_tags: HashMap<String, Vec<String>>,
}

/// Default sort mode for the plugin channel list and page list: keep the
/// host's natural order.
pub const LIST_SORT_MODE_DEFAULT: &str = "default";
/// Sort channels/pages by the user's explicit saved order.
pub const LIST_SORT_MODE_CUSTOM: &str = "custom";
/// Sort channels/pages by display name ascending.
pub const LIST_SORT_MODE_NAME_ASC: &str = "name_asc";
/// Sort channels/pages by display name descending.
pub const LIST_SORT_MODE_NAME_DESC: &str = "name_desc";

/// Normalize a persisted list sort mode. Only `custom`, `name_asc` and
/// `name_desc` are accepted; every other value (including `default`, empty
/// strings and unknown spellings) falls back to `default`.
pub fn normalize_list_sort_mode(raw: &str) -> String {
    match raw.trim() {
        LIST_SORT_MODE_CUSTOM => LIST_SORT_MODE_CUSTOM.to_string(),
        LIST_SORT_MODE_NAME_ASC => LIST_SORT_MODE_NAME_ASC.to_string(),
        LIST_SORT_MODE_NAME_DESC => LIST_SORT_MODE_NAME_DESC.to_string(),
        _ => LIST_SORT_MODE_DEFAULT.to_string(),
    }
}

/// Trim, drop blanks and de-duplicate order keys in first-seen order.
pub fn normalize_order_ids(ids: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    ids.iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .filter(|id| seen.insert((*id).to_string()))
        .map(str::to_string)
        .collect()
}

/// Persisted sort mode and explicit order for one plugin list (channels or
/// pages), returned by the dedicated sort writers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginListSortState {
    pub sort_mode: String,
    pub order: Vec<String>,
}

impl Default for PluginListSortState {
    fn default() -> Self {
        Self {
            sort_mode: default_list_sort_mode(),
            order: Vec::new(),
        }
    }
}

/// The singleton plugin settings record (`plugin_entity` / `settings`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSettings {
    /// Explicit Bun executable; empty means "find `bun` on PATH".
    #[serde(default)]
    pub bun_manual_path: String,
    /// Manual runtime overrides for reader workers, keyed by runtime
    /// (`node` / `bun` / `binary`). Empty values fall back to auto-detection.
    #[serde(default)]
    pub reader_runtimes: HashMap<String, String>,
    /// Largest file a reader `read` may open, in MiB. `0` disables the limit.
    #[serde(default = "default_reader_max_file_size_mb")]
    pub reader_max_file_size_mb: u64,
    /// Total time budget of one reader job, in seconds. `0` disables it; the
    /// idle timeout still reclaims a hung worker.
    #[serde(default = "default_reader_job_timeout_secs")]
    pub reader_job_timeout_secs: u64,
    /// Maximum silence between worker frames, in seconds. Never zero.
    #[serde(default = "default_reader_idle_timeout_secs")]
    pub reader_idle_timeout_secs: u64,
    /// Whether the Bun host stops itself after being idle for
    /// [`Self::host_idle_sleep_minutes`]. Off by default; any later plugin
    /// request wakes the host on demand.
    #[serde(default)]
    pub host_idle_sleep_enabled: bool,
    /// Idle threshold in minutes before the Bun host sleeps; clamped on save.
    #[serde(default = "default_host_idle_sleep_minutes")]
    pub host_idle_sleep_minutes: u64,
    #[serde(default = "default_npm_registry")]
    pub npm_registry: String,
    /// Whether market/npm requests and the plugin host's vendor calls go
    /// through the app proxy.
    #[serde(default = "default_true")]
    pub follow_app_proxy: bool,
    /// Explicit per-provider auto check-in switches, keyed by provider id.
    ///
    /// Providers absent from this map fall back to the legacy account-level
    /// `PluginAccountMetaRecord::auto_checkin` flags; once the user toggles a
    /// channel, its explicit value wins from then on.
    #[serde(default)]
    pub provider_auto_checkin: HashMap<String, bool>,
    /// Explicit per-provider account scheduling strategies, keyed by provider
    /// id. Missing providers use `round_robin`. Written by
    /// `store::set_provider_account_strategy`; the generic settings save
    /// preserves the stored map.
    #[serde(default)]
    pub provider_account_strategy: HashMap<String, String>,
    /// Explicit per-channel tags, keyed by provider id. Written by
    /// `store::set_provider_tags` / `store::bulk_manage_provider_tags`; the
    /// generic settings save preserves the stored map.
    #[serde(default)]
    pub provider_tags: HashMap<String, Vec<String>>,
    /// Explicit per-channel proxy selections, keyed by provider id. Written by
    /// `store::set_provider_proxy`; the generic settings save preserves the
    /// stored map.
    #[serde(default)]
    pub provider_proxies: HashMap<String, ProxySelection>,
    /// Explicit per-channel rate limit configurations, keyed by provider id.
    /// Written by `store::set_provider_rate_limit`; the generic settings save
    /// preserves the stored map.
    #[serde(default)]
    pub provider_rate_limits: HashMap<String, ChannelRateLimitConfig>,
    /// Explicit per-channel request header overrides, keyed by provider id.
    /// Written by `store::set_provider_overrides`; the generic settings save
    /// preserves the stored map.
    #[serde(default)]
    pub provider_header_overrides: HashMap<String, Vec<CustomHeaderOverride>>,
    /// Explicit per-channel request body overrides, keyed by provider id.
    /// Written by `store::set_provider_overrides`; the generic settings save
    /// preserves the stored map.
    #[serde(default)]
    pub provider_body_overrides: HashMap<String, Vec<CustomBodyOverride>>,
    /// Explicit per-channel request-shape transform options, keyed by provider
    /// id. Written by `store::set_provider_transform_options`; the generic
    /// settings save preserves the stored map.
    #[serde(default)]
    pub provider_transform_options: HashMap<String, CustomTransformOptions>,
    /// Whether the background pass checks enabled, unpinned npm plugins.
    #[serde(default = "default_true")]
    pub auto_update_enabled: bool,
    /// How often the background pass checks for updates; clamped on save.
    #[serde(default = "default_auto_update_interval_hours")]
    pub auto_update_interval_hours: u32,
    /// Backend-owned timestamp of the last full check. Only
    /// `store::set_last_auto_update_check_at` may change it.
    #[serde(default)]
    pub last_auto_update_check_at: Option<String>,
    /// Gateway-wide load balancer strategy for the built-in model router.
    /// Routes may override it; `default` means "inherit this value".
    #[serde(default = "default_model_router_load_balancer_strategy")]
    pub model_router_load_balancer_strategy: String,
    /// Gateway-wide sticky-session mode for the built-in model router.
    #[serde(default = "default_model_router_sticky_mode")]
    pub model_router_sticky_mode: String,
    /// How long a successful channel stays pinned to its session.
    #[serde(default = "default_model_router_sticky_ttl_secs")]
    pub model_router_sticky_ttl_secs: u64,
    /// Whether the gateway exposes the built-in model router on the short root
    /// paths (`/v1`, `/v1beta`) and the plugin tools MCP server on `/mcp`.
    ///
    /// Written only by `store::set_model_router_settings_with_root_compat`;
    /// the generic settings save preserves the stored value.
    #[serde(default)]
    pub model_router_root_compat: bool,
    /// Whether plugin gateway routes require a generated API key.
    ///
    /// Off by default so upgrading users keep their current open-loopback
    /// behavior. Written only by `store::set_api_key_auth_enabled`; the
    /// generic settings save preserves the stored value.
    #[serde(default)]
    pub api_key_auth_enabled: bool,
    /// Whether the gateway listens on `0.0.0.0` and accepts non-local
    /// connections. Requires [`Self::api_key_auth_enabled`]; disabling
    /// authentication clears it. Written only by
    /// `store::set_api_key_network_access`; the generic settings save
    /// preserves the stored value.
    #[serde(default)]
    pub api_key_allow_remote: bool,
    /// Global source IP / CIDR allowlist for non-local connections. Empty
    /// means any address. Written only by `store::set_api_key_network_access`;
    /// the generic settings save preserves the stored value.
    #[serde(default)]
    pub api_key_allowed_ips: Vec<String>,
    /// Magpie search/read aggregation config (routing modes, query cache and
    /// MCP output budget). Written only by `store::save_search_config`; the
    /// generic settings save preserves the stored value. `None` means defaults.
    #[serde(default)]
    pub search_config: Option<PluginSearchConfig>,
    /// Sort mode of the plugin channel list (`default` / `custom` /
    /// `name_asc` / `name_desc`). Written only by `store::set_channel_sort`;
    /// the generic settings save preserves the stored value.
    #[serde(default = "default_list_sort_mode")]
    pub channel_sort_mode: String,
    /// Explicit custom channel order (channel ids). Written only by
    /// `store::set_channel_sort`; preserved by the generic settings save.
    #[serde(default)]
    pub channel_order: Vec<String>,
    /// Sort mode of the plugin page list (`default` / `custom` /
    /// `name_asc` / `name_desc`). Written only by `store::set_page_sort`; the
    /// generic settings save preserves the stored value.
    #[serde(default = "default_list_sort_mode")]
    pub page_sort_mode: String,
    /// Explicit custom page order (`<plugin_id>:<page_id>` keys). Written only
    /// by `store::set_page_sort`; preserved by the generic settings save.
    #[serde(default)]
    pub page_order: Vec<String>,
    /// Sort mode of the scheduled-task instance list (`default` / `custom`).
    /// Written only by `store::set_task_sort`; the generic settings save
    /// preserves the stored value.
    #[serde(default = "default_list_sort_mode")]
    pub task_sort_mode: String,
    /// Explicit custom task instance order (task ids). Written only by
    /// `store::set_task_sort`; preserved by the generic settings save.
    #[serde(default)]
    pub task_order: Vec<String>,
    /// Sort mode of the task template & script list (`default` / `custom`).
    /// Written only by `store::set_task_template_sort`; the generic settings
    /// save preserves the stored value.
    #[serde(default = "default_list_sort_mode")]
    pub task_template_sort_mode: String,
    /// Explicit custom template & script order (`manifest:<plugin_id>:<task_id>`
    /// / `script:<script_id>` keys). Written only by
    /// `store::set_task_template_sort`; preserved by the generic settings save.
    #[serde(default)]
    pub task_template_order: Vec<String>,
    /// Manifest task template keys (`"{plugin_id}:{plugin_task_id}"`) whose
    /// last scheduled-task instance was deleted by the user. Written only by
    /// the manifest dismissal helpers; the generic settings save preserves it.
    #[serde(default)]
    pub dismissed_manifest_tasks: Vec<String>,
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self {
            bun_manual_path: String::new(),
            reader_runtimes: HashMap::new(),
            reader_max_file_size_mb: default_reader_max_file_size_mb(),
            reader_job_timeout_secs: default_reader_job_timeout_secs(),
            reader_idle_timeout_secs: default_reader_idle_timeout_secs(),
            host_idle_sleep_enabled: false,
            host_idle_sleep_minutes: default_host_idle_sleep_minutes(),
            npm_registry: default_npm_registry(),
            follow_app_proxy: true,
            provider_auto_checkin: HashMap::new(),
            provider_account_strategy: HashMap::new(),
            provider_tags: HashMap::new(),
            provider_proxies: HashMap::new(),
            provider_rate_limits: HashMap::new(),
            provider_header_overrides: HashMap::new(),
            provider_body_overrides: HashMap::new(),
            provider_transform_options: HashMap::new(),
            auto_update_enabled: true,
            auto_update_interval_hours: default_auto_update_interval_hours(),
            last_auto_update_check_at: None,
            model_router_load_balancer_strategy: default_model_router_load_balancer_strategy(),
            model_router_sticky_mode: default_model_router_sticky_mode(),
            model_router_sticky_ttl_secs: default_model_router_sticky_ttl_secs(),
            model_router_root_compat: false,
            api_key_auth_enabled: false,
            api_key_allow_remote: false,
            api_key_allowed_ips: Vec::new(),
            search_config: None,
            channel_sort_mode: default_list_sort_mode(),
            channel_order: Vec::new(),
            page_sort_mode: default_list_sort_mode(),
            page_order: Vec::new(),
            task_sort_mode: default_list_sort_mode(),
            task_order: Vec::new(),
            task_template_sort_mode: default_list_sort_mode(),
            task_template_order: Vec::new(),
            dismissed_manifest_tasks: Vec::new(),
        }
    }
}

/// Saved request overlay operations for one plugin provider channel.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderOverrides {
    #[serde(default)]
    pub header_overrides: Vec<CustomHeaderOverride>,
    #[serde(default)]
    pub body_overrides: Vec<CustomBodyOverride>,
}

/// Request overlays loaded for one plugin provider channel right before the
/// gateway forwards a request (chat, non-chat and connectivity probe).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderRequestOverlays {
    #[serde(default)]
    pub header_overrides: Vec<CustomHeaderOverride>,
    #[serde(default)]
    pub body_overrides: Vec<CustomBodyOverride>,
    #[serde(default)]
    pub transform_options: CustomTransformOptions,
}

/// Per-provider gateway options supplied to a plugin.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderOptionValue {
    pub provider_id: String,
    #[serde(default = "empty_json_object")]
    pub options: Value,
    #[serde(default)]
    pub updated_at: String,
}

/// Display metadata and cached quota / check-in snapshots for one account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAccountMetaRecord {
    pub id: String,
    pub plugin_id: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub sort_index: i64,
    #[serde(default = "empty_json_object")]
    pub quota: Value,
    #[serde(default)]
    pub quota_updated_at: Option<String>,
    #[serde(default = "empty_json_object")]
    pub checkin: Value,
    /// Legacy per-account auto check-in flag, kept for decoding older records
    /// and first-run schedule bootstrap; check-in plans and channel switches
    /// are authoritative after that.
    #[serde(default)]
    pub auto_checkin: bool,
    /// Beijing day (`YYYY-MM-DD`) of the last automatic or manual check-in.
    #[serde(default)]
    pub last_checkin_day: Option<String>,
    /// The vendor's own day boundary (`until`) reported by the check-in.
    #[serde(default)]
    pub last_checkin_until: Option<String>,
    /// `claimed` | `done` | `ineligible` | `inactive` | `captcha` |
    /// `action_required` | `failed`.
    #[serde(default)]
    pub last_checkin_outcome: Option<String>,
    #[serde(default)]
    pub last_checkin_at: Option<String>,
    #[serde(default)]
    pub last_checkin_message: Option<String>,
    #[serde(default)]
    pub last_checkin_credit: Option<f64>,
    #[serde(default)]
    pub last_checkin_streak: Option<u64>,
    /// Number of automatic retries already spent on the current Beijing day.
    #[serde(default)]
    pub last_checkin_retry_count: u32,
    /// Marker of the last fixed retry slot executed on the current Beijing day
    /// (`YYYY-MM-DD HH:mm`), so the 30-second tick never repeats the same slot.
    #[serde(default)]
    pub last_fixed_retry_slot: Option<String>,
    /// Account-level proxy selection override. Written by
    /// `store::set_account_proxy`; `None` inherits the channel/global proxy.
    #[serde(default)]
    pub proxy: Option<ProxySelection>,
    #[serde(default)]
    pub updated_at: String,
}

impl Default for PluginAccountMetaRecord {
    fn default() -> Self {
        Self {
            id: String::new(),
            plugin_id: String::new(),
            provider_id: String::new(),
            display_name: String::new(),
            enabled: true,
            sort_index: 0,
            quota: empty_json_object(),
            quota_updated_at: None,
            checkin: empty_json_object(),
            auto_checkin: false,
            last_checkin_day: None,
            last_checkin_until: None,
            last_checkin_outcome: None,
            last_checkin_at: None,
            last_checkin_message: None,
            last_checkin_credit: None,
            last_checkin_streak: None,
            last_checkin_retry_count: 0,
            last_fixed_retry_slot: None,
            proxy: None,
            updated_at: String::new(),
        }
    }
}

pub fn empty_json_object() -> Value {
    Value::Object(Default::default())
}

fn default_npm_registry() -> String {
    "https://registry.npmjs.org".to_string()
}

fn default_auto_update_interval_hours() -> u32 {
    24
}

fn default_reader_max_file_size_mb() -> u64 {
    READER_MAX_FILE_SIZE_MB_DEFAULT
}

fn default_reader_job_timeout_secs() -> u64 {
    READER_JOB_TIMEOUT_SECS_DEFAULT
}

fn default_reader_idle_timeout_secs() -> u64 {
    READER_IDLE_TIMEOUT_SECS_DEFAULT
}

fn default_host_idle_sleep_minutes() -> u64 {
    HOST_IDLE_SLEEP_MINUTES_DEFAULT
}

fn default_model_router_load_balancer_strategy() -> String {
    "adaptive".to_string()
}

fn default_model_router_sticky_mode() -> String {
    "prefer_previous_channel".to_string()
}

fn default_model_router_sticky_ttl_secs() -> u64 {
    1800
}

fn default_list_sort_mode() -> String {
    LIST_SORT_MODE_DEFAULT.to_string()
}

fn default_true() -> bool {
    true
}

fn default_tray_item_kind() -> String {
    "item".to_string()
}

fn default_tray_action() -> String {
    "event".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plugin_kind_serializes_to_the_frontend_spelling() {
        assert_eq!(
            serde_json::to_value(PluginKind::Provider).unwrap(),
            json!("provider")
        );
        assert_eq!(
            serde_json::to_value(PluginKind::Middleware).unwrap(),
            json!("middleware")
        );
        assert_eq!(
            serde_json::to_value(PluginKind::Both).unwrap(),
            json!("both")
        );
        assert_eq!(
            serde_json::to_value(PluginKind::Page).unwrap(),
            json!("page")
        );
        assert_eq!(
            serde_json::to_value(PluginKind::Extension).unwrap(),
            json!("extension")
        );
        assert_eq!(
            serde_json::to_value(PluginKind::Unknown).unwrap(),
            json!("unknown")
        );
        assert_eq!(PluginKind::from_listing_kind(""), PluginKind::Provider);
        assert_eq!(
            PluginKind::from_listing_kind("MIDDLEWARE"),
            PluginKind::Middleware
        );
        assert_eq!(
            PluginKind::from_listing_kind("hooks"),
            PluginKind::Middleware
        );
        assert_eq!(
            PluginKind::from_listing_kind(" HOOKS "),
            PluginKind::Middleware
        );
        assert_eq!(PluginKind::from_listing_kind("page"), PluginKind::Page);
        assert_eq!(PluginKind::Page.as_str(), "page");
        assert_eq!(PluginKind::from_listing_kind("READER"), PluginKind::Unknown);
        assert_eq!(
            PluginKind::from_listing_kind("extension"),
            PluginKind::Extension
        );
        assert_eq!(
            PluginKind::from_listing_kind("privacy"),
            PluginKind::Extension
        );
        assert_eq!(
            PluginKind::from_listing_kind("PRIVACY"),
            PluginKind::Extension
        );
        assert_eq!(
            PluginKind::from_listing_kind("tools"),
            PluginKind::Provider
        );
        assert_eq!(
            PluginKind::from_listing_kind(" TOOLS "),
            PluginKind::Provider
        );
        assert_eq!(
            serde_json::from_value::<PluginKind>(json!("extension")).unwrap(),
            PluginKind::Extension
        );
        assert!(serde_json::from_value::<PluginKind>(json!("reader")).is_err());
        assert_eq!(PluginKind::Extension.as_str(), "extension");
    }

    #[test]
    fn reader_is_no_longer_a_plugin_kind() {
        let record = serde_json::from_value::<InstalledPluginRecord>(json!({
            "id": "old-reader",
            "spec": "old-reader",
            "packageName": "old-reader",
            "displayName": "Old Reader",
            "version": "1.0.0",
            "kind": "reader",
            "enabled": true,
            "sourceType": "local"
        }));
        assert!(record.is_err());
    }

    #[test]
    fn tab_and_fs_declarations_default_safely() {
        let tab: PluginTabManifest = serde_json::from_value(json!({
            "id": "board",
            "title": "Board",
            "entryFile": "tab/index.html"
        }))
        .unwrap();
        assert!(tab.keep_alive);
        assert!(tab.icon_file.is_none());
        assert!(tab.titles.is_empty());

        let root: PluginDeclaredFsRoot = serde_json::from_value(json!({
            "id": "notes",
            "path": "~/Notes"
        }))
        .unwrap();
        assert_eq!(root.kind, "dir");
        assert_eq!(root.mode, "read");

        let tab = PluginTabManifest {
            id: "board".to_string(),
            title: "Board".to_string(),
            titles: BTreeMap::from([("zh".to_string(), "看板".to_string())]),
            entry_file: "tab/index.html".to_string(),
            icon_file: Some("tab/icon.svg".to_string()),
            keep_alive: false,
        };
        let value = serde_json::to_value(&tab).unwrap();
        assert_eq!(value["entryFile"], "tab/index.html");
        assert_eq!(value["iconFile"], "tab/icon.svg");
        assert_eq!(value["keepAlive"], false);
        assert!(value.get("entry_file").is_none());

        let registered = RegisteredPluginTab {
            plugin_id: "demo".to_string(),
            plugin_name: "Demo".to_string(),
            package_name: "demo".to_string(),
            plugin_version: "1.0.0".to_string(),
            plugin_icon: "demo".to_string(),
            tab_id: "board".to_string(),
            title: "Board".to_string(),
            titles: BTreeMap::new(),
            icon_data_url: None,
            keep_alive: true,
            permissions: vec!["fs:read".to_string()],
            fs_roots: vec![root.clone()],
            net_allow_hosts: vec!["api.example.com".to_string()],
        };
        let value = serde_json::to_value(&registered).unwrap();
        assert_eq!(value["tabId"], "board");
        assert_eq!(value["fsRoots"][0]["id"], "notes");
        assert_eq!(value["netAllowHosts"][0], "api.example.com");

        let grant = ExtensionFsGrant {
            id: "declared:notes".to_string(),
            plugin_id: "demo".to_string(),
            source: "declared".to_string(),
            declared_id: Some("notes".to_string()),
            kind: "dir".to_string(),
            mode: "read".to_string(),
            path: "/home/demo/Notes".to_string(),
            label: "Notes".to_string(),
            granted_at: "2026-12-10T00:00:00Z".to_string(),
        };
        let value = serde_json::to_value(&grant).unwrap();
        assert_eq!(value["pluginId"], "demo");
        assert_eq!(value["declaredId"], "notes");
        assert_eq!(value["grantedAt"], "2026-12-10T00:00:00Z");
    }

    #[test]
    fn extension_only_records_never_reach_the_bun_host() {
        let mut record = InstalledPluginRecord {
            tabs: vec![PluginTabManifest {
                id: "board".to_string(),
                entry_file: "tab/index.html".to_string(),
                ..PluginTabManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        assert!(record.is_page_only());

        record.tabs.clear();
        record.gateway_widgets.push(PluginGatewayWidgetManifest {
            id: "widget".to_string(),
            entry_file: "widget/index.html".to_string(),
            ..PluginGatewayWidgetManifest::default()
        });
        assert!(record.is_page_only());

        record.gateway_widgets.clear();
        record.readers.push(PluginReaderManifest {
            id: "reader".to_string(),
            protocol_version: 1,
            runtime: "node".to_string(),
            entry: "reader.js".to_string(),
            capabilities: vec!["discover".to_string()],
            supports: Vec::new(),
        });
        assert!(record.is_page_only());

        record.middleware_entry = "entry.middleware.js".to_string();
        assert!(!record.is_page_only());

        record.middleware_entry.clear();
        record.has_provider_entry = true;
        assert!(!record.is_page_only());

        record.has_provider_entry = false;
        record.contributions.has_privacy_models = true;
        assert!(record.is_page_only());
        record.contributions.has_privacy_models = false;
        record.contributions.has_privacy_rules = true;
        assert!(record.is_page_only());
        record.contributions.has_hooks = true;
        assert!(!record.is_page_only());
    }

    #[test]
    fn page_only_records_never_reach_the_bun_host() {
        let page = PluginPageManifest {
            id: "default".to_string(),
            entry_file: "page/index.html".to_string(),
            ..PluginPageManifest::default()
        };
        let mut record = InstalledPluginRecord {
            pages: vec![page.clone()],
            ..InstalledPluginRecord::default()
        };
        assert!(record.is_page_only());

        record.has_provider_entry = true;
        assert!(!record.is_page_only());

        record.has_provider_entry = false;
        record.pages[0].service_port = Some(3477);
        assert!(!record.is_page_only());

        record.pages.clear();
        assert!(!record.is_page_only());

        // A panel-only package is UI too, unless it also contributes hooks.
        record.panels.push(PluginPanelManifest {
            id: "main".to_string(),
            entry_file: "panel/index.html".to_string(),
            ..PluginPanelManifest::default()
        });
        assert!(record.is_page_only());
        record.contributions.has_hooks = true;
        assert!(!record.is_page_only());
    }

    #[test]
    fn pages_and_permissions_default_to_empty_for_old_records() {
        let record: InstalledPluginRecord = serde_json::from_value(json!({
            "id": "demo",
            "spec": "demo",
            "packageName": "demo",
            "displayName": "Demo",
            "version": "1.0.0",
            "kind": "provider",
            "enabled": true,
            "sourceType": "npm"
        }))
        .unwrap();
        assert!(record.pages.is_empty());
        assert!(record.panels.is_empty());
        assert!(record.actions.is_empty());
        assert!(record.permissions.is_empty());
        assert_eq!(record.contributions, PluginContributions::default());
    }

    #[test]
    fn contributions_use_the_frontend_camel_case_shape() {
        let contributions = PluginContributions {
            has_hooks: true,
            hooks_entry: "index.hooks.ts".to_string(),
            has_panels: true,
            has_actions: false,
            has_replaces: true,
            has_agent: false,
            has_readers: false,
            has_tabs: false,
            has_gateway_widgets: true,
            has_tray: false,
            has_tasks: false,
            has_privacy_models: true,
            privacy_models: Some(PluginPrivacyModelsLauncher {
                command: "node".to_string(),
                args: vec!["serve".to_string()],
            }),
            has_privacy_rules: true,
            unsupported_features: vec![
                "replaces".to_string(),
                "agent".to_string(),
                "privacyModels".to_string(),
            ],
        };
        let value = serde_json::to_value(&contributions).unwrap();
        assert_eq!(value["hasHooks"], true);
        assert_eq!(value["hasGatewayWidgets"], true);
        assert_eq!(value["hooksEntry"], "index.hooks.ts");
        assert_eq!(value["hasPanels"], true);
        assert_eq!(value["hasActions"], false);
        assert_eq!(value["hasReplaces"], true);
        assert_eq!(value["hasAgent"], false);
        assert_eq!(value["hasPrivacyModels"], true);
        assert_eq!(value["privacyModels"]["command"], "node");
        assert_eq!(value["privacyModels"]["args"][0], "serve");
        assert_eq!(value["hasPrivacyRules"], true);
        assert_eq!(value["unsupportedFeatures"][2], "privacyModels");
        assert!(value.get("has_hooks").is_none());
    }

    #[test]
    fn privacy_launcher_args_default_and_old_contributions_stay_compatible() {
        let contributions: PluginContributions = serde_json::from_value(json!({
            "hasPrivacyModels": true,
            "privacyModels": { "command": "node" }
        }))
        .unwrap();
        assert_eq!(
            contributions.privacy_models,
            Some(PluginPrivacyModelsLauncher {
                command: "node".to_string(),
                args: Vec::new(),
            })
        );

        let legacy: PluginContributions = serde_json::from_value(json!({
            "hasHooks": true,
            "hooksEntry": "index.hooks.ts"
        }))
        .unwrap();
        assert!(legacy.privacy_models.is_none());
        assert!(!legacy.has_privacy_models);
    }

    #[test]
    fn action_panel_and_hook_state_dtos_use_the_frontend_camel_case_shape() {
        let action = RegisteredPluginAction {
            plugin_id: "demo".to_string(),
            plugin_name: "Demo".to_string(),
            page_id: "default".to_string(),
            id: "refresh".to_string(),
            menu: "provider".to_string(),
            title: "Refresh".to_string(),
            titles: BTreeMap::from([("zh".to_string(), "刷新".to_string())]),
        };
        let value = serde_json::to_value(&action).unwrap();
        assert_eq!(value["pluginId"], "demo");
        assert_eq!(value["pluginName"], "Demo");
        assert_eq!(value["pageId"], "default");
        assert_eq!(value["menu"], "provider");
        assert_eq!(value["titles"]["zh"], "刷新");
        assert!(value.get("plugin_id").is_none());

        let panel = RegisteredPluginPanel {
            plugin_id: "demo".to_string(),
            plugin_name: "Demo".to_string(),
            panel_id: "settings-1".to_string(),
            slot: "settings".to_string(),
            title: "Panel".to_string(),
            titles: BTreeMap::new(),
            permissions: vec!["usage:summary".to_string()],
        };
        let value = serde_json::to_value(&panel).unwrap();
        assert_eq!(value["panelId"], "settings-1");
        assert_eq!(value["slot"], "settings");
        assert_eq!(value["permissions"][0], "usage:summary");

        let state = GatewayHookStateDto {
            plugin_id: "demo".to_string(),
            plugin_spec: "demo".to_string(),
            plugin_name: "Demo".to_string(),
            calls: 3,
            failures: 1,
            avg_millis: 12.5,
            last_outcome: "ready".to_string(),
            last_bytes: 64,
            last_error: None,
        };
        let value = serde_json::to_value(&state).unwrap();
        assert_eq!(value["pluginSpec"], "demo");
        assert_eq!(value["avgMillis"], 12.5);
        assert_eq!(value["lastOutcome"], "ready");
        assert_eq!(value["lastBytes"], 64);
        assert!(value.get("lastError").is_none());

        let failed = GatewayHookStateDto {
            last_outcome: "load_error".to_string(),
            last_error: Some("ReferenceError: process.getuid is not a function".to_string()),
            ..state
        };
        let value = serde_json::to_value(&failed).unwrap();
        assert_eq!(value["lastOutcome"], "load_error");
        assert_eq!(
            value["lastError"],
            "ReferenceError: process.getuid is not a function"
        );
    }

    #[test]
    fn records_use_camel_case_on_the_wire() {
        let record = InstalledPluginRecord {
            id: "p1".to_string(),
            spec: "@scope/pkg".to_string(),
            package_name: "@scope/pkg".to_string(),
            display_name: "Pkg".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Provider,
            enabled: true,
            source_type: "npm".to_string(),
            market_id: Some("magpie-community".to_string()),
            local_path: String::new(),
            middleware_entry: String::new(),
            has_provider_entry: true,
            providers: vec!["demo".to_string()],
            provider_risks: BTreeMap::new(),
            local_folder_providers: Vec::new(),
            pages: Vec::new(),
            actions: Vec::new(),
            panels: Vec::new(),
            readers: Vec::new(),
            tabs: Vec::new(),
            tray: None,
            tasks: Vec::new(),
            fs_roots: Vec::new(),
            net_allow_hosts: Vec::new(),
            permissions: Vec::new(),
            page_csp: Default::default(),
            page_policy: Default::default(),
            contributions: PluginContributions::default(),
            privacy_rules: None,
            gateway_widgets: Vec::new(),
            sort_order: None,
            options: json!({ "region": "global" }),
            summary: BTreeMap::new(),
            icon: "demo".to_string(),
            installed_at: "2026-11-26T00:00:00Z".to_string(),
            updated_at: "2026-11-26T00:00:00Z".to_string(),
            last_error: None,
        };
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["packageName"], "@scope/pkg");
        assert_eq!(value["displayName"], "Pkg");
        assert_eq!(value["sourceType"], "npm");
        assert_eq!(value["marketId"], "magpie-community");
        assert_eq!(value["hasProviderEntry"], true);
        assert_eq!(value["installedAt"], "2026-11-26T00:00:00Z");
        assert!(value.get("package_name").is_none());
    }

    #[test]
    fn settings_default_to_the_public_registry_and_app_proxy() {
        let settings = PluginSettings::default();
        assert_eq!(settings.npm_registry, "https://registry.npmjs.org");
        assert!(settings.follow_app_proxy);
        assert!(settings.bun_manual_path.is_empty());
        assert_eq!(settings.reader_max_file_size_mb, 256);
        assert_eq!(settings.reader_job_timeout_secs, 1800);
        assert_eq!(settings.reader_idle_timeout_secs, 60);
        assert!(settings.auto_update_enabled);
        assert_eq!(settings.auto_update_interval_hours, 24);
        assert!(settings.last_auto_update_check_at.is_none());
        assert_eq!(settings.model_router_load_balancer_strategy, "adaptive");
        assert_eq!(settings.model_router_sticky_mode, "prefer_previous_channel");
        assert_eq!(settings.model_router_sticky_ttl_secs, 1800);
        assert!(!settings.api_key_auth_enabled);
        assert!(!settings.api_key_allow_remote);
        assert!(settings.api_key_allowed_ips.is_empty());

        let parsed: PluginSettings = serde_json::from_value(json!({})).unwrap();
        assert_eq!(parsed.npm_registry, settings.npm_registry);
        assert!(parsed.follow_app_proxy);
        assert_eq!(parsed.reader_max_file_size_mb, 256);
        assert_eq!(parsed.reader_job_timeout_secs, 1800);
        assert_eq!(parsed.reader_idle_timeout_secs, 60);
        assert!(parsed.auto_update_enabled);
        assert_eq!(parsed.auto_update_interval_hours, 24);
        assert!(parsed.last_auto_update_check_at.is_none());
        assert_eq!(parsed.model_router_load_balancer_strategy, "adaptive");
        assert_eq!(parsed.model_router_sticky_mode, "prefer_previous_channel");
        assert_eq!(parsed.model_router_sticky_ttl_secs, 1800);
        assert!(!parsed.api_key_auth_enabled);
        assert!(!parsed.api_key_allow_remote);
        assert!(parsed.api_key_allowed_ips.is_empty());

        let explicit_false: PluginSettings =
            serde_json::from_value(json!({"autoUpdateEnabled": false})).unwrap();
        assert!(!explicit_false.auto_update_enabled);
    }

    #[test]
    fn host_idle_sleep_defaults_to_off_with_ten_minutes() {
        let settings = PluginSettings::default();
        assert!(!settings.host_idle_sleep_enabled);
        assert_eq!(
            settings.host_idle_sleep_minutes,
            HOST_IDLE_SLEEP_MINUTES_DEFAULT
        );
        assert_eq!(HOST_IDLE_SLEEP_MINUTES_DEFAULT, 10);
        assert_eq!(HOST_IDLE_SLEEP_MINUTES_MIN, 1);
        assert_eq!(HOST_IDLE_SLEEP_MINUTES_MAX, 1440);
        assert_eq!(normalize_host_idle_sleep_minutes(0), 1);
        assert_eq!(normalize_host_idle_sleep_minutes(1), 1);
        assert_eq!(normalize_host_idle_sleep_minutes(1440), 1440);
        assert_eq!(normalize_host_idle_sleep_minutes(9999), 1440);

        let value = serde_json::to_value(PluginSettings::default()).unwrap();
        assert_eq!(value["hostIdleSleepEnabled"], false);
        assert_eq!(value["hostIdleSleepMinutes"], 10);

        // Older records without the new fields keep the defaults.
        let legacy: PluginSettings = serde_json::from_value(json!({
            "bunManualPath": "/opt/bun",
            "npmRegistry": "https://registry.npmjs.org",
            "readerMaxFileSizeMb": 256
        }))
        .unwrap();
        assert!(!legacy.host_idle_sleep_enabled);
        assert_eq!(legacy.host_idle_sleep_minutes, 10);

        let explicit: PluginSettings = serde_json::from_value(json!({
            "hostIdleSleepEnabled": true,
            "hostIdleSleepMinutes": 45
        }))
        .unwrap();
        assert!(explicit.host_idle_sleep_enabled);
        assert_eq!(explicit.host_idle_sleep_minutes, 45);
    }

    #[test]
    fn reader_manifests_and_dtos_use_the_frontend_camel_case_shape() {
        let manifest = PluginReaderManifest {
            id: "qoder-transcripts".to_string(),
            protocol_version: 1,
            runtime: "node".to_string(),
            entry: "reader.js".to_string(),
            capabilities: vec!["discover".to_string()],
            supports: vec![PluginReaderSupport {
                source_kind: "qoder-cli".to_string(),
                tools: vec!["qodercli".to_string()],
            }],
        };
        let value = serde_json::to_value(&manifest).unwrap();
        assert_eq!(value["protocolVersion"], 1);
        assert_eq!(value["entry"], "reader.js");
        assert_eq!(value["supports"][0]["sourceKind"], "qoder-cli");
        assert!(value.get("protocol_version").is_none());

        let record: InstalledPluginRecord = serde_json::from_value(json!({
            "id": "demo",
            "spec": "demo",
            "packageName": "demo",
            "displayName": "Demo",
            "version": "1.0.0",
            "kind": "extension",
            "enabled": true,
            "sourceType": "local",
            "readers": [value]
        }))
        .unwrap();
        assert_eq!(record.kind, PluginKind::Extension);
        assert_eq!(record.readers.len(), 1);
        assert!(!record.contributions.has_readers);

        let status = ReaderTargetStatus {
            tool_key: "qodercli".to_string(),
            source_kind: "transcript".to_string(),
            status: "active".to_string(),
            shadowed_by_plugin_id: None,
        };
        let value = serde_json::to_value(&status).unwrap();
        assert_eq!(value["toolKey"], "qodercli");
        assert_eq!(value["sourceKind"], "transcript");
        assert_eq!(value["status"], "active");
        assert!(value.get("shadowedByPluginId").is_none());

        let settings: PluginSettings = serde_json::from_value(json!({})).unwrap();
        assert!(settings.reader_runtimes.is_empty());
    }

    #[test]
    fn reader_manifest_exact_targets_ignore_wildcards() {
        let manifest = PluginReaderManifest {
            id: "reader".to_string(),
            protocol_version: 1,
            runtime: "node".to_string(),
            entry: "reader.js".to_string(),
            capabilities: Vec::new(),
            supports: vec![
                PluginReaderSupport {
                    source_kind: " Transcript ".to_string(),
                    tools: vec![
                        " QoderCLI ".to_string(),
                        "*".to_string(),
                        "agent:*".to_string(),
                        "qodercli".to_string(),
                    ],
                },
                PluginReaderSupport {
                    source_kind: "dynamic_model_labels".to_string(),
                    tools: vec!["QoderCLI".to_string()],
                },
                PluginReaderSupport {
                    source_kind: "transcript".to_string(),
                    tools: Vec::new(),
                },
            ],
        };

        assert!(manifest.supports_exact_target("qodercli", "transcript"));
        assert!(manifest.supports_exact_target("QODERCLI", "TRANSCRIPT"));
        assert!(manifest.supports_exact_target("qodercli", "dynamic_model_labels"));
        // A wildcard never matches an exact lookup.
        assert!(!manifest.supports_exact_target("agent:demo", "transcript"));
        assert!(!manifest.supports_exact_target("claude", "transcript"));
        // An empty `tools` list is generic, not an exact declaration.
        assert!(!manifest.supports_exact_target("gemini", "transcript"));

        assert_eq!(
            manifest.declared_exact_targets(),
            vec![
                ("qodercli".to_string(), "transcript".to_string()),
                ("qodercli".to_string(), "dynamic_model_labels".to_string()),
            ]
        );
    }

    #[test]
    fn account_meta_defaults_to_enabled_true() {
        let meta = PluginAccountMetaRecord::default();
        assert!(meta.enabled);
        assert!(!meta.auto_checkin);
        assert!(meta.quota.is_object());
        assert!(meta.checkin.is_object());
    }

    #[test]
    fn normalize_channel_tags_trims_dedups_and_preserves_order() {
        let normalized = normalize_channel_tags(&[
            "  vip ".to_string(),
            String::new(),
            "   ".to_string(),
            "fast".to_string(),
            "vip".to_string(),
            "fast".to_string(),
        ])
        .unwrap();
        assert_eq!(normalized, vec!["vip", "fast"]);

        assert!(normalize_channel_tags(&[]).unwrap().is_empty());
        assert!(normalize_channel_tags(&["   ".to_string()]).unwrap().is_empty());
    }

    #[test]
    fn normalize_channel_tags_enforces_length_and_count_limits() {
        let at_char_limit = "a".repeat(MAX_CHANNEL_TAG_CHARS);
        assert_eq!(
            normalize_channel_tags(std::slice::from_ref(&at_char_limit)).unwrap(),
            vec![at_char_limit]
        );
        // Characters, not bytes: 40 multi-byte characters are accepted.
        let unicode_at_limit = "标".repeat(MAX_CHANNEL_TAG_CHARS);
        assert_eq!(
            normalize_channel_tags(std::slice::from_ref(&unicode_at_limit)).unwrap(),
            vec![unicode_at_limit]
        );
        let too_long = "a".repeat(MAX_CHANNEL_TAG_CHARS + 1);
        let error = normalize_channel_tags(&[too_long]).unwrap_err();
        assert!(error.contains("maximum"), "{error}");
        let unicode_too_long = "标".repeat(MAX_CHANNEL_TAG_CHARS + 1);
        assert!(normalize_channel_tags(&[unicode_too_long]).is_err());

        let within_limit: Vec<String> = (0..MAX_CHANNEL_TAGS)
            .map(|index| format!("tag-{index}"))
            .collect();
        assert_eq!(
            normalize_channel_tags(&within_limit).unwrap().len(),
            MAX_CHANNEL_TAGS
        );
        // Duplicates do not count toward the limit.
        let mut with_duplicates = within_limit.clone();
        with_duplicates.push("tag-0".to_string());
        assert_eq!(
            normalize_channel_tags(&with_duplicates).unwrap().len(),
            MAX_CHANNEL_TAGS
        );

        let mut over_limit = within_limit;
        over_limit.push("one-too-many".to_string());
        let error = normalize_channel_tags(&over_limit).unwrap_err();
        assert!(error.contains("Too many"), "{error}");
    }

    #[test]
    fn normalize_channel_tags_lenient_never_fails_on_legacy_data() {
        let over_limit_tags: Vec<String> = (0..(MAX_CHANNEL_TAGS + 5))
            .map(|index| format!("long-{index}-{}", "x".repeat(MAX_CHANNEL_TAG_CHARS)))
            .collect();
        let mut tags = over_limit_tags;
        tags.push("  ".to_string());
        tags.push("long-".to_string());
        let normalized = normalize_channel_tags_lenient(&tags);
        assert!(normalized.len() > MAX_CHANNEL_TAGS);

        assert_eq!(
            normalize_channel_tags_lenient(&[
                " a ".to_string(),
                "".to_string(),
                "a".to_string(),
                " b".to_string(),
            ]),
            vec!["a", "b"]
        );
    }

    #[test]
    fn plugin_settings_provider_tags_default_and_serialize_camel_case() {
        let settings = PluginSettings::default();
        assert!(settings.provider_tags.is_empty());
        let parsed: PluginSettings = serde_json::from_value(json!({})).unwrap();
        assert!(parsed.provider_tags.is_empty());

        let mut settings = settings;
        settings
            .provider_tags
            .insert("demo".to_string(), vec!["vip".to_string()]);
        let value = serde_json::to_value(&settings).unwrap();
        assert_eq!(value["providerTags"]["demo"], json!(["vip"]));
        let roundtrip: PluginSettings = serde_json::from_value(value).unwrap();
        assert_eq!(roundtrip.provider_tags.get("demo"), Some(&vec!["vip".to_string()]));
    }

    #[test]
    fn market_listing_catalog_fields_default_and_use_camel_case() {
        let legacy: MarketPluginListing =
            serde_json::from_value(json!({ "package": "plain", "name": "Plain" })).unwrap();
        assert!(legacy.install_spec.is_none());
        assert!(legacy.stars.is_none());
        assert!(legacy.pushed_at.is_none());
        assert!(legacy.owner.is_none());
        assert!(!legacy.unverified);

        let listing = MarketPluginListing {
            package: "github-plugin".to_string(),
            name: "GitHub Plugin".to_string(),
            install_spec: Some("github:acme/github-plugin".to_string()),
            stars: Some(42),
            pushed_at: Some("2026-12-01T00:00:00Z".to_string()),
            owner: Some("acme".to_string()),
            unverified: true,
            ..MarketPluginListing::default()
        };
        let value = serde_json::to_value(&listing).unwrap();
        assert_eq!(value["installSpec"], "github:acme/github-plugin");
        assert_eq!(value["stars"], 42);
        assert_eq!(value["pushedAt"], "2026-12-01T00:00:00Z");
        assert_eq!(value["owner"], "acme");
        assert_eq!(value["unverified"], true);
        assert!(value.get("install_spec").is_none());
    }

    #[test]
    fn privacy_rules_manifest_accepts_localized_text_and_defaults_safely() {
        let manifest: PluginPrivacyRulesManifest = serde_json::from_value(json!({
            "command": " bin/detect ",
            "args": ["--quiet", "--rules"],
            "name": "Silencer",
            "summary": { "en": "Silence CN PII", "zh": "脱敏中国个人信息" },
            "categories": [
                {
                    "id": "uscc",
                    "name": "Unified social credit code",
                    "summary": { "zh": "统一社会信用代码" },
                    "label": "USCC"
                },
                {
                    "id": "idcard",
                    "name": { "en": "ID card" },
                    "label": "ID_CARD",
                    "on": true
                }
            ]
        }))
        .unwrap();
        assert_eq!(
            manifest.name,
            PluginLocalizedText::from_text("Silencer")
        );
        assert_eq!(manifest.summary.pick("zh"), "脱敏中国个人信息");
        assert_eq!(manifest.summary.pick("en"), "Silence CN PII");
        assert_eq!(manifest.categories[0].name.pick("en"), "Unified social credit code");
        assert_eq!(manifest.categories[0].summary.pick("zh"), "统一社会信用代码");
        assert!(!manifest.categories[0].on);
        assert!(manifest.categories[1].on);
        assert_eq!(manifest.categories[1].name.pick("en"), "ID card");

        let value = serde_json::to_value(&manifest).unwrap();
        assert_eq!(value["command"], " bin/detect ");
        assert_eq!(value["args"][1], "--rules");
        assert_eq!(value["name"]["en"], "Silencer");
        assert_eq!(value["categories"][0]["label"], "USCC");
        assert_eq!(value["categories"][0]["on"], false);
        assert_eq!(value["categories"][1]["on"], true);

        let legacy: InstalledPluginRecord = serde_json::from_value(json!({
            "id": "old",
            "spec": "old",
            "packageName": "old",
            "displayName": "Old",
            "version": "1.0.0",
            "kind": "extension",
            "enabled": true,
            "sourceType": "local"
        }))
        .unwrap();
        assert!(legacy.privacy_rules.is_none());
        assert!(!legacy.contributions.has_privacy_rules);

        let contributions = PluginContributions {
            has_privacy_rules: true,
            ..PluginContributions::default()
        };
        let value = serde_json::to_value(&contributions).unwrap();
        assert_eq!(value["hasPrivacyRules"], true);
        assert!(value.get("has_privacy_rules").is_none());

        let record = InstalledPluginRecord {
            privacy_rules: Some(manifest),
            ..InstalledPluginRecord::default()
        };
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["privacyRules"]["categories"][0]["id"], "uscc");
        assert_eq!(value["privacyRules"]["name"]["en"], "Silencer");
        assert!(value.get("privacy_rules").is_none());
    }

    #[test]
    fn localized_text_picks_language_fallbacks_like_magpie() {
        let localized = PluginLocalizedText(BTreeMap::from([
            ("en".to_string(), "English".to_string()),
            ("zh".to_string(), "中文".to_string()),
        ]));
        assert_eq!(localized.pick("zh-CN"), "中文");
        assert_eq!(localized.pick("en-US"), "English");
        assert_eq!(localized.pick("ja"), "English");
        assert_eq!(PluginLocalizedText::from_text("Only").pick("zh"), "Only");
        assert!(PluginLocalizedText::default().pick("en").is_empty());
    }

    #[test]
    fn provider_risks_and_local_folders_round_trip_without_touching_old_records() {
        let legacy: InstalledPluginRecord = serde_json::from_value(json!({
            "id": "old",
            "spec": "old",
            "packageName": "old",
            "displayName": "Old",
            "version": "1.0.0",
            "kind": "provider",
            "enabled": true,
            "sourceType": "npm"
        }))
        .unwrap();
        assert!(legacy.provider_risks.is_empty());
        assert!(legacy.local_folder_providers.is_empty());

        let record = InstalledPluginRecord {
            provider_risks: BTreeMap::from([
                (
                    "flagged".to_string(),
                    ProviderRiskManifest { note: None },
                ),
                (
                    "noted".to_string(),
                    ProviderRiskManifest {
                        note: Some("The vendor may ban accounts.".to_string()),
                    },
                ),
            ]),
            local_folder_providers: vec!["local".to_string()],
            ..InstalledPluginRecord::default()
        };
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["providerRisks"]["flagged"], json!({}));
        assert!(
            value["providerRisks"]["flagged"].get("note").is_none(),
            "a note-less manifest omits note"
        );
        assert_eq!(
            value["providerRisks"]["noted"]["note"],
            "The vendor may ban accounts."
        );
        assert_eq!(value["localFolderProviders"], json!(["local"]));
        assert!(value.get("provider_risks").is_none());

        let empty = serde_json::to_value(InstalledPluginRecord::default()).unwrap();
        assert!(empty.get("providerRisks").is_none());
        assert!(empty.get("localFolderProviders").is_none());
    }
}
