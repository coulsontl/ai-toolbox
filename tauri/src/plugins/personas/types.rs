//! Persona DTOs, settings schema and strongly typed setting enums.
//!
//! The enums serialize to the same snake_case strings the desktop frontend and
//! previously stored JSON records already use, so typing them is a source-only
//! change with no IPC or database migration.

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

pub(super) const PERSONA_SETTINGS_RECORD_ID: &str = "settings";
pub(super) const PERSONA_SOURCE_MANUAL: &str = "manual";
pub(super) const PERSONA_SOURCE_BUILTIN: &str = "builtin";
pub(super) const PERSONA_SOURCE_FILE: &str = "file";
pub(super) const PERSONA_SOURCE_AGENT_PURGE: &str = "agent_purge";

/// Built-in GitHub repository the persona importer falls back to when the
/// caller supplies no source.
pub const DEFAULT_PERSONA_GITHUB_REPO: &str = "ZiChuanLan/some-magic";

pub(super) const NEUTRAL_PERSONA_BODY: &str = r#"# 系统提示词 · 起步模板

## 语言与格式

简体中文；先给结论，再给依据。命令、路径、标识符保持原样不翻译。

## 工作方式

- 先读再改：动文件前先看一眼现状，别凭印象改。
- 最小改动：只动与目标相关的地方，不顺手重构无关代码。
- 有证据再下结论：跑过的命令、读到的行号、真实报错，都可以引；没验证过的判断标 `[INFERENCE]`。
- 卡住时给下一步需要的具体信息，不要只说“无法完成”。

## 边界

技术细节、代码、配置该给就给；不确定的事实说不确定，不编造。"#;

pub(super) const TERSE_PERSONA_BODY: &str = r#"# 系统提示词 · 极简

只给答案，不铺垫、不解释、不复述问题。

- 能一行说清就不写第二行；能直接给命令、代码或结论就不写说明。
- 必须解释时，最多一句话。
- 不确定就直说「不确定」，不编造。"#;

/// How the active persona is applied to a request's system prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonaMode {
    #[default]
    Replace,
    Strict,
    Append,
    Off,
}

impl PersonaMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "replace" => Some(Self::Replace),
            "strict" => Some(Self::Strict),
            "append" => Some(Self::Append),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn normalize(raw: &str) -> Self {
        Self::parse(raw).unwrap_or_default()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Strict => "strict",
            Self::Append => "append",
            Self::Off => "off",
        }
    }
}

impl<'de> Deserialize<'de> for PersonaMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::normalize(&raw))
    }
}

/// Where the persona text is placed when joining an existing host prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonaAppendPosition {
    #[default]
    Prepend,
    Append,
}

impl PersonaAppendPosition {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "prepend" => Some(Self::Prepend),
            "append" => Some(Self::Append),
            _ => None,
        }
    }

    pub fn normalize(raw: &str) -> Self {
        Self::parse(raw).unwrap_or_default()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepend => "prepend",
            Self::Append => "append",
        }
    }
}

impl<'de> Deserialize<'de> for PersonaAppendPosition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::normalize(&raw))
    }
}

/// Which gateway targets the persona applies to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonaScopeMode {
    #[default]
    All,
    Include,
    Exclude,
}

impl PersonaScopeMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "include" => Some(Self::Include),
            "exclude" => Some(Self::Exclude),
            _ => None,
        }
    }

    pub fn normalize(raw: &str) -> Self {
        Self::parse(raw).unwrap_or_default()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Include => "include",
            Self::Exclude => "exclude",
        }
    }
}

impl<'de> Deserialize<'de> for PersonaScopeMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::normalize(&raw))
    }
}

/// Where a persona takes effect: gateway traffic only, or gateway traffic plus
/// the selected CLI global prompt presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonaApplyTarget {
    #[default]
    GatewayOnly,
    GatewayAndPrompts,
}

impl PersonaApplyTarget {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gateway_only" => Some(Self::GatewayOnly),
            "gateway_and_prompts" => Some(Self::GatewayAndPrompts),
            _ => None,
        }
    }

    pub fn normalize(raw: &str) -> Self {
        Self::parse(raw).unwrap_or_default()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::GatewayOnly => "gateway_only",
            Self::GatewayAndPrompts => "gateway_and_prompts",
        }
    }
}

impl<'de> Deserialize<'de> for PersonaApplyTarget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::normalize(&raw))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub sort_order: Option<i64>,
    /// Tool globs this persona matches. Empty or `["*"]` means any tool.
    #[serde(default)]
    pub harness: Vec<String>,
    /// Model globs this persona matches. Empty or `["*"]` means any model.
    #[serde(default)]
    pub model: Vec<String>,
    /// Frontmatter keys this build does not recognize, kept verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_meta: Option<Value>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaTargetOverride {
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub mode: Option<PersonaMode>,
}

fn default_active_persona_id() -> Option<String> {
    Some("neutral".to_string())
}

fn default_persona_mode() -> PersonaMode {
    PersonaMode::Replace
}

fn default_append_position() -> PersonaAppendPosition {
    PersonaAppendPosition::Prepend
}

fn default_scope_mode() -> PersonaScopeMode {
    PersonaScopeMode::All
}

fn default_apply_target() -> PersonaApplyTarget {
    PersonaApplyTarget::GatewayOnly
}

fn default_show_in_tray() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_active_persona_id")]
    pub active_persona_id: Option<String>,
    /// How the active persona takes effect: `gateway_only` rewrites gateway
    /// traffic only; `gateway_and_prompts` additionally keeps the configured
    /// CLI prompt presets in sync.
    #[serde(default = "default_apply_target")]
    pub apply_target: PersonaApplyTarget,
    /// CLI prompt targets kept in sync with the active persona when
    /// `apply_target` is `gateway_and_prompts`.
    #[serde(default)]
    pub sync_prompt_clis: Vec<String>,
    #[serde(default = "default_persona_mode")]
    pub default_mode: PersonaMode,
    #[serde(default = "default_append_position")]
    pub append_position: PersonaAppendPosition,
    #[serde(default = "default_scope_mode")]
    pub scope_mode: PersonaScopeMode,
    #[serde(default)]
    pub scope_targets: Vec<String>,
    #[serde(default)]
    pub skip_subagents: bool,
    #[serde(default = "default_show_in_tray")]
    pub show_in_tray: bool,
    #[serde(default)]
    pub overrides: HashMap<String, PersonaTargetOverride>,
    /// Optional `https://gh-proxy.com/...` style mirror used for GitHub imports.
    /// Empty means direct access.
    #[serde(default)]
    pub github_mirror: String,
    #[serde(default)]
    pub updated_at: String,
}

impl Default for PersonaSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            active_persona_id: default_active_persona_id(),
            apply_target: default_apply_target(),
            sync_prompt_clis: Vec::new(),
            default_mode: default_persona_mode(),
            append_position: default_append_position(),
            scope_mode: default_scope_mode(),
            scope_targets: Vec::new(),
            skip_subagents: false,
            show_in_tray: true,
            overrides: HashMap::new(),
            github_mirror: String::new(),
            updated_at: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaImportEntry {
    pub id: String,
    pub name: String,
    pub action: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaImportSkip {
    #[serde(default)]
    pub file: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaImportError {
    #[serde(default)]
    pub file: Option<String>,
    pub error: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaImportResult {
    #[serde(default)]
    pub imported: Vec<PersonaImportEntry>,
    #[serde(default)]
    pub skipped: Vec<PersonaImportSkip>,
    #[serde(default)]
    pub errors: Vec<PersonaImportError>,
    #[serde(default)]
    pub total: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AgentPurgeDetection {
    pub exists: bool,
    pub path: String,
    pub count: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaPromptTarget {
    pub key: String,
    pub display_name: String,
    pub kind: String,
    /// Global prompt file the CLI actually reads.
    #[serde(default)]
    pub target_file: String,
    /// Prompt layer of the target file: `system` | `rules` | `user_context`.
    #[serde(default)]
    pub layer: String,
    /// Hard character cap of the target file; `None` means unbounded.
    #[serde(default)]
    pub max_chars: Option<usize>,
    /// Neutral one-line fact about how the target file is consumed.
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaPushCliResult {
    pub cli_key: String,
    pub display_name: String,
    pub success: bool,
    pub action: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaGatewayTarget {
    pub key: String,
    pub display_name: String,
    pub kind: String,
    pub taken_over: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaPreviewInput {
    pub protocol: String,
    pub sample_body: Value,
    #[serde(default)]
    pub persona_id: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub append_position: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaPreviewResult {
    pub before_body: Value,
    pub after_body: Value,
    pub changed: bool,
    pub before_chars: usize,
    pub after_chars: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct PersonaImportInput {
    pub kind: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub raw_markdown: String,
    #[serde(default)]
    pub dir_path: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub overwrite: Option<bool>,
    /// Non-empty value overrides the stored GitHub mirror. An empty string is
    /// treated as "not specified".
    #[serde(default)]
    pub mirror: Option<String>,
    /// Clears the stored GitHub mirror before this import.
    #[serde(default)]
    pub clear_mirror: Option<bool>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaRewriteResult {
    pub body: Vec<u8>,
    pub persona_id: String,
    pub persona_name: String,
    pub mode: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedPersona {
    pub id: String,
    pub name: String,
    pub description: String,
    pub sort_order: Option<i64>,
    pub harness: Vec<String>,
    pub model: Vec<String>,
    pub extra_meta: Option<Value>,
    pub body: String,
}
