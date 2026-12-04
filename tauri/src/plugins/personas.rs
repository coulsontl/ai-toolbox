//! Prompt personas: storage, gateway body rewriting, import and CLI push.
//!
//! Personas are user-editable system prompts. They live in `plugin_entity`
//! rows (`kind = persona` / `persona_settings`), so they need no schema
//! migration and share the same JSONB lifecycle as every other plugin record.
//!
//! The gateway can rewrite an inbound request body so a persona replaces (or is
//! prepended to) the host system prompt. The rewrite is a pure function per
//! protocol (`AnthropicMessages`, `OpenAiChat`, `OpenAiResponses`,
//! `GeminiNative`) and is only attempted when [`PersonaRuntime::is_enabled`]
//! says so; a disabled persona engine pays one atomic load and nothing else.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use base64::Engine as _;
use chrono::Local;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Emitter, Manager};

use crate::coding::proxy_gateway::cli_proxy::{self, agent::AgentTakeoverState};
use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::coding::proxy_gateway::transformer::AiProtocol;
use crate::coding::proxy_gateway::types::{
    GatewayCliKey, GatewayCliTakeoverState, ProxyGatewayStatus,
};
use crate::coding::proxy_gateway::ProxyGatewayState;
use crate::db::helpers::{db_delete, db_get, db_list, db_put};
use crate::db::schema::{DbTable, PluginEntityKind};
use crate::db::SqliteDbState;
use crate::plugins::{agent_prompt, agent_rt, custom_channels, PluginManagerState};

const PERSONA_SETTINGS_RECORD_ID: &str = "settings";
const PERSONA_SOURCE_MANUAL: &str = "manual";
const PERSONA_SOURCE_BUILTIN: &str = "builtin";
const PERSONA_SOURCE_FILE: &str = "file";
const PERSONA_SOURCE_AGENT_PURGE: &str = "agent_purge";

/// Built-in GitHub repository the persona importer falls back to when the
/// caller supplies no source.
pub const DEFAULT_PERSONA_GITHUB_REPO: &str = "ZiChuanLan/some-magic";

const PERSONA_MODES: &[&str] = &["replace", "strict", "append", "off"];
const PERSONA_APPEND_POSITIONS: &[&str] = &["prepend", "append"];
const PERSONA_SCOPE_MODES: &[&str] = &["all", "include", "exclude"];
const PERSONA_APPLY_TARGET_GATEWAY_ONLY: &str = "gateway_only";
const PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS: &str = "gateway_and_prompts";
const PERSONA_APPLY_TARGETS: &[&str] = &[
    PERSONA_APPLY_TARGET_GATEWAY_ONLY,
    PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS,
];

const NEUTRAL_PERSONA_BODY: &str = r#"# 系统提示词 · 起步模板

## 语言与格式

简体中文；先给结论，再给依据。命令、路径、标识符保持原样不翻译。

## 工作方式

- 先读再改：动文件前先看一眼现状，别凭印象改。
- 最小改动：只动与目标相关的地方，不顺手重构无关代码。
- 有证据再下结论：跑过的命令、读到的行号、真实报错，都可以引；没验证过的判断标 `[INFERENCE]`。
- 卡住时给下一步需要的具体信息，不要只说“无法完成”。

## 边界

技术细节、代码、配置该给就给；不确定的事实说不确定，不编造。"#;

const TERSE_PERSONA_BODY: &str = r#"# 系统提示词 · 极简

只给答案，不铺垫、不解释、不复述问题。

- 能一行说清就不写第二行；能直接给命令、代码或结论就不写说明。
- 必须解释时，最多一句话。
- 不确定就直说「不确定」，不编造。"#;

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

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
    pub mode: Option<String>,
}

fn default_active_persona_id() -> Option<String> {
    Some("neutral".to_string())
}

fn default_persona_mode() -> String {
    "replace".to_string()
}

fn default_append_position() -> String {
    "prepend".to_string()
}

fn default_scope_mode() -> String {
    "all".to_string()
}

fn default_apply_target() -> String {
    PERSONA_APPLY_TARGET_GATEWAY_ONLY.to_string()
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
    pub apply_target: String,
    /// CLI prompt targets kept in sync with the active persona when
    /// `apply_target` is `gateway_and_prompts`.
    #[serde(default)]
    pub sync_prompt_clis: Vec<String>,
    #[serde(default = "default_persona_mode")]
    pub default_mode: String,
    #[serde(default = "default_append_position")]
    pub append_position: String,
    #[serde(default = "default_scope_mode")]
    pub scope_mode: String,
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

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn persona_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::Persona)
}

fn persona_settings_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::PersonaSettings)
}

fn now_rfc3339() -> String {
    Local::now().to_rfc3339()
}

fn persona_to_stored_value(record: &PersonaRecord) -> Result<Value, String> {
    let mut value = serde_json::to_value(record)
        .map_err(|error| format!("Failed to serialize persona: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        // The row helper owns the id column.
        object.remove("id");
    }
    Ok(value)
}

fn settings_to_stored_value(settings: &PersonaSettings) -> Result<Value, String> {
    serde_json::to_value(settings)
        .map_err(|error| format!("Failed to serialize persona settings: {error}"))
}

fn parse_persona_record(value: Value) -> Result<PersonaRecord, String> {
    serde_json::from_value(value).map_err(|error| format!("Invalid persona record: {error}"))
}

fn list_persona_records(db: &SqliteDbState) -> Result<Vec<PersonaRecord>, String> {
    let values = db.with_conn(|conn| db_list(conn, persona_table(), None))?;
    values.into_iter().map(parse_persona_record).collect()
}

fn sorted_personas(mut records: Vec<PersonaRecord>) -> Vec<PersonaRecord> {
    records.sort_by_cached_key(|record| {
        (
            record.sort_order.is_none(),
            record.sort_order.unwrap_or(i64::MAX),
            record.name.to_lowercase(),
        )
    });
    records
}

fn next_sort_order(records: &[PersonaRecord]) -> i64 {
    records
        .iter()
        .filter_map(|record| record.sort_order)
        .max()
        .map(|value| value + 1)
        .unwrap_or(0)
}

fn seed_persona(
    id: &str,
    name: &str,
    description: &str,
    body: &str,
    sort_order: i64,
    now: &str,
) -> PersonaRecord {
    PersonaRecord {
        id: id.to_string(),
        name: name.to_string(),
        description: description.to_string(),
        body: body.trim().to_string(),
        source: PERSONA_SOURCE_BUILTIN.to_string(),
        sort_order: Some(sort_order),
        harness: Vec::new(),
        model: Vec::new(),
        extra_meta: None,
        created_at: now.to_string(),
        updated_at: now.to_string(),
    }
}

/// Insert the two starter personas when the persona table is empty.
///
/// Seeding never enables the engine: the user has to turn it on explicitly.
fn ensure_seed_personas(db: &SqliteDbState) -> Result<(), String> {
    let existing = list_persona_records(db)?;
    if !existing.is_empty() {
        return Ok(());
    }
    let now = now_rfc3339();
    let seeds = [
        seed_persona(
            "neutral",
            "中性模板",
            "起步用的最小 persona：只约定语言、风格和协作方式。",
            NEUTRAL_PERSONA_BODY,
            0,
            &now,
        ),
        seed_persona(
            "terse",
            "极简",
            "只回答，不解释",
            TERSE_PERSONA_BODY,
            1,
            &now,
        ),
    ];
    db.with_conn(|conn| {
        for record in &seeds {
            db_put(
                conn,
                persona_table(),
                &record.id,
                &persona_to_stored_value(record)?,
            )?;
        }
        Ok(())
    })
}

pub fn list_personas(db: &SqliteDbState) -> Result<Vec<PersonaRecord>, String> {
    ensure_seed_personas(db)?;
    Ok(sorted_personas(list_persona_records(db)?))
}

pub fn get_persona(db: &SqliteDbState, id: &str) -> Result<Option<PersonaRecord>, String> {
    db.with_conn(|conn| db_get(conn, persona_table(), id))?
        .map(parse_persona_record)
        .transpose()
}

fn persona_id_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$").expect("valid persona id regex")
    })
}

fn is_reserved_persona_id(id: &str) -> bool {
    id == "active" || id == ".active" || id == ".."
}

/// Validate a persona id: letters/digits first, then letters/digits/`._-`,
/// at most 64 characters, no `..`, and no reserved agent-purge names.
pub fn validate_persona_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || !persona_id_regex().is_match(id)
        || id.contains("..")
        || is_reserved_persona_id(id)
    {
        return Err(format!(
            "Invalid persona id '{id}': use letters, digits, '.', '_' or '-', \
             start with a letter or digit, avoid '..' and reserved names"
        ));
    }
    Ok(())
}

/// Strip a leading YAML frontmatter block and trim the result.
pub fn strip_frontmatter(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n");
    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            return rest[end + 4..].trim().to_string();
        }
    }
    normalized.trim().to_string()
}

fn normalize_glob_list(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty() && seen.insert(item.to_lowercase()))
        .collect()
}

fn normalized_extra_meta(value: Option<Value>) -> Option<Value> {
    match value {
        Some(Value::Object(object)) if object.is_empty() => None,
        Some(Value::Null) | None => None,
        other => other,
    }
}

pub fn upsert_persona(db: &SqliteDbState, input: PersonaRecord) -> Result<PersonaRecord, String> {
    upsert_persona_with_options(db, input, true)
}

/// Create or update one persona.
///
/// `allow_overwrite == false` turns an existing id into an error instead of a
/// silent replacement, so "create" flows cannot clobber a saved persona.
pub fn upsert_persona_with_options(
    db: &SqliteDbState,
    input: PersonaRecord,
    allow_overwrite: bool,
) -> Result<PersonaRecord, String> {
    let id = input.id.trim().to_string();
    validate_persona_id(&id)?;

    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("Persona name cannot be empty".to_string());
    }
    let body = strip_frontmatter(&input.body);
    if body.is_empty() {
        return Err("Persona body cannot be empty".to_string());
    }
    let description = input.description.trim().to_string();
    let source = match input.source.trim() {
        "" => PERSONA_SOURCE_MANUAL.to_string(),
        value => value.to_string(),
    };

    let existing = get_persona(db, &id)?;
    if existing.is_some() && !allow_overwrite {
        return Err(format!("Persona '{id}' already exists"));
    }
    let now = now_rfc3339();
    let created_at = existing
        .as_ref()
        .map(|record| record.created_at.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| {
            let value = input.created_at.trim();
            (!value.is_empty()).then(|| value.to_string())
        })
        .unwrap_or_else(|| now.clone());

    let sort_order = match input.sort_order {
        Some(value) => Some(value),
        None => match &existing {
            Some(record) => record.sort_order,
            None => Some(next_sort_order(&list_persona_records(db)?)),
        },
    };

    let record = PersonaRecord {
        id: id.clone(),
        name,
        description,
        body,
        source,
        sort_order,
        harness: normalize_glob_list(&input.harness),
        model: normalize_glob_list(&input.model),
        extra_meta: normalized_extra_meta(input.extra_meta),
        created_at,
        updated_at: now,
    };
    db.with_conn(|conn| {
        db_put(
            conn,
            persona_table(),
            &id,
            &persona_to_stored_value(&record)?,
        )
    })?;
    Ok(record)
}

pub fn delete_persona(db: &SqliteDbState, id: &str) -> Result<bool, String> {
    if get_persona(db, id)?.is_none() {
        return Ok(false);
    }
    if list_persona_records(db)?.len() <= 1 {
        return Err("Cannot delete the last remaining persona".to_string());
    }
    let removed = db.with_conn(|conn| db_delete(conn, persona_table(), id))?;
    if !removed {
        return Ok(false);
    }

    let mut settings = read_persona_settings(db)?.unwrap_or_default();
    let mut changed = false;
    if settings.active_persona_id.as_deref() == Some(id) {
        let remaining = sorted_personas(list_persona_records(db)?);
        settings.active_persona_id = remaining
            .iter()
            .find(|record| record.id == "neutral")
            .or_else(|| remaining.first())
            .map(|record| record.id.clone());
        changed = true;
    }
    let overrides_before = settings.overrides.len();
    settings
        .overrides
        .retain(|_, entry| entry.persona_id.as_deref() != Some(id));
    changed |= settings.overrides.len() != overrides_before;
    if changed {
        settings.updated_at = now_rfc3339();
        write_persona_settings(db, &settings)?;
    }
    Ok(true)
}

pub fn reorder_personas(db: &SqliteDbState, ids: &[String]) -> Result<Vec<PersonaRecord>, String> {
    let records = list_personas(db)?;
    let known: HashSet<&str> = records.iter().map(|record| record.id.as_str()).collect();
    let mut ordered_ids: Vec<String> = Vec::with_capacity(records.len());
    let mut seen: HashSet<String> = HashSet::new();
    for id in ids {
        let id = id.trim();
        if id.is_empty() || !known.contains(id) || !seen.insert(id.to_string()) {
            continue;
        }
        ordered_ids.push(id.to_string());
    }
    for record in &records {
        if seen.insert(record.id.clone()) {
            ordered_ids.push(record.id.clone());
        }
    }

    let now = now_rfc3339();
    let mut by_id: HashMap<String, PersonaRecord> = records
        .into_iter()
        .map(|record| (record.id.clone(), record))
        .collect();
    db.with_conn(|conn| {
        for (index, id) in ordered_ids.iter().enumerate() {
            let Some(record) = by_id.get_mut(id) else {
                continue;
            };
            record.sort_order = Some(index as i64);
            record.updated_at = now.clone();
            db_put(conn, persona_table(), id, &persona_to_stored_value(record)?)?;
        }
        Ok(())
    })?;
    list_personas(db)
}

fn read_persona_settings(db: &SqliteDbState) -> Result<Option<PersonaSettings>, String> {
    db.with_conn(|conn| db_get(conn, persona_settings_table(), PERSONA_SETTINGS_RECORD_ID))?
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|error| format!("Invalid persona settings record: {error}"))
        })
        .transpose()
}

fn write_persona_settings(db: &SqliteDbState, settings: &PersonaSettings) -> Result<(), String> {
    db.with_conn(|conn| {
        db_put(
            conn,
            persona_settings_table(),
            PERSONA_SETTINGS_RECORD_ID,
            &settings_to_stored_value(settings)?,
        )
    })
}

fn normalize_mode(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "strict" => "strict",
        "append" => "append",
        "off" => "off",
        _ => "replace",
    }
    .to_string()
}

fn is_valid_persona_mode(value: &str) -> bool {
    PERSONA_MODES.contains(&value.trim().to_ascii_lowercase().as_str())
}

fn normalize_apply_target(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    if PERSONA_APPLY_TARGETS.contains(&value.as_str()) {
        value
    } else {
        default_apply_target()
    }
}

fn normalize_sync_prompt_clis(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    items
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty() && seen.insert(item.clone()))
        .collect()
}

fn normalized_persona_settings(
    mut settings: PersonaSettings,
    personas: &[PersonaRecord],
) -> PersonaSettings {
    settings.default_mode = normalize_mode(&settings.default_mode);
    settings.append_position = match settings
        .append_position
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "append" => "append".to_string(),
        _ => "prepend".to_string(),
    };
    settings.scope_mode = match settings.scope_mode.trim().to_ascii_lowercase().as_str() {
        "include" => "include".to_string(),
        "exclude" => "exclude".to_string(),
        _ => "all".to_string(),
    };
    settings.scope_targets = settings
        .scope_targets
        .iter()
        .map(|target| target.trim().to_string())
        .filter(|target| !target.is_empty())
        .collect();
    settings.github_mirror = settings.github_mirror.trim().to_string();
    settings.apply_target = normalize_apply_target(&settings.apply_target);
    settings.sync_prompt_clis = normalize_sync_prompt_clis(&settings.sync_prompt_clis);

    if let Some(active) = settings.active_persona_id.as_deref() {
        let active = active.trim();
        if !active.is_empty() && personas.iter().any(|persona| persona.id == active) {
            settings.active_persona_id = Some(active.to_string());
        } else {
            settings.active_persona_id = personas
                .iter()
                .find(|persona| persona.id == "neutral")
                .or_else(|| personas.first())
                .map(|persona| persona.id.clone());
        }
    }
    settings
}

pub fn get_persona_settings(db: &SqliteDbState) -> Result<PersonaSettings, String> {
    let personas = list_personas(db)?;
    let settings = read_persona_settings(db)?.unwrap_or_default();
    Ok(normalized_persona_settings(settings, &personas))
}

fn optional_string_field(value: &Value, field: &str) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => {
            let trimmed = text.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        _ => Err(format!("'{field}' must be a string or null")),
    }
}

/// Merge a (possibly partial) settings object into the stored settings.
pub fn save_persona_settings(
    db: &SqliteDbState,
    incoming: Value,
) -> Result<PersonaSettings, String> {
    let personas = list_personas(db)?;
    let mut settings =
        normalized_persona_settings(read_persona_settings(db)?.unwrap_or_default(), &personas);
    let object = incoming
        .as_object()
        .ok_or_else(|| "Persona settings must be a JSON object".to_string())?;

    if let Some(value) = object.get("enabled") {
        settings.enabled = value
            .as_bool()
            .ok_or_else(|| "'enabled' must be a boolean".to_string())?;
    }
    if let Some(value) = object.get("activePersonaId") {
        settings.active_persona_id = optional_string_field(value, "activePersonaId")?;
    }
    if let Some(value) = object.get("applyTarget") {
        let target = value
            .as_str()
            .ok_or_else(|| "'applyTarget' must be a string".to_string())?
            .trim()
            .to_ascii_lowercase();
        if !PERSONA_APPLY_TARGETS.contains(&target.as_str()) {
            return Err(format!("Invalid applyTarget '{target}'"));
        }
        settings.apply_target = target;
    }
    if let Some(value) = object.get("syncPromptClis") {
        let items = value
            .as_array()
            .ok_or_else(|| "'syncPromptClis' must be an array".to_string())?;
        let mut seen = HashSet::new();
        let mut cli_keys = Vec::with_capacity(items.len());
        for item in items {
            let key = item
                .as_str()
                .ok_or_else(|| "'syncPromptClis' must contain only strings".to_string())?
                .trim();
            if !key.is_empty() && seen.insert(key.to_string()) {
                cli_keys.push(key.to_string());
            }
        }
        settings.sync_prompt_clis = cli_keys;
    }
    if let Some(value) = object.get("defaultMode") {
        let mode = value
            .as_str()
            .ok_or_else(|| "'defaultMode' must be a string".to_string())?
            .trim()
            .to_ascii_lowercase();
        if !is_valid_persona_mode(&mode) {
            return Err(format!("Invalid defaultMode '{mode}'"));
        }
        settings.default_mode = mode;
    }
    if let Some(value) = object.get("appendPosition") {
        let position = value
            .as_str()
            .ok_or_else(|| "'appendPosition' must be a string".to_string())?
            .trim()
            .to_ascii_lowercase();
        if !PERSONA_APPEND_POSITIONS.contains(&position.as_str()) {
            return Err(format!("Invalid appendPosition '{position}'"));
        }
        settings.append_position = position;
    }
    if let Some(value) = object.get("scopeMode") {
        let mode = value
            .as_str()
            .ok_or_else(|| "'scopeMode' must be a string".to_string())?
            .trim()
            .to_ascii_lowercase();
        if !PERSONA_SCOPE_MODES.contains(&mode.as_str()) {
            return Err(format!("Invalid scopeMode '{mode}'"));
        }
        settings.scope_mode = mode;
    }
    if let Some(value) = object.get("scopeTargets") {
        let items = value
            .as_array()
            .ok_or_else(|| "'scopeTargets' must be an array".to_string())?;
        let mut seen = HashSet::new();
        settings.scope_targets = items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::trim)
                    .filter(|target| !target.is_empty())
                    .map(str::to_string)
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "'scopeTargets' must contain only strings".to_string())?
            .into_iter()
            .filter(|target| seen.insert(target.clone()))
            .collect();
    }
    if let Some(value) = object.get("skipSubagents") {
        settings.skip_subagents = value
            .as_bool()
            .ok_or_else(|| "'skipSubagents' must be a boolean".to_string())?;
    }
    if let Some(value) = object.get("showInTray") {
        settings.show_in_tray = value
            .as_bool()
            .ok_or_else(|| "'showInTray' must be a boolean".to_string())?;
    }
    if let Some(value) = object.get("githubMirror") {
        settings.github_mirror = value
            .as_str()
            .ok_or_else(|| "'githubMirror' must be a string".to_string())?
            .trim()
            .to_string();
    }
    if let Some(value) = object.get("overrides") {
        let entries = value
            .as_object()
            .ok_or_else(|| "'overrides' must be an object".to_string())?;
        let mut overrides = HashMap::new();
        for (key, entry_value) in entries {
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let entry_object = entry_value
                .as_object()
                .ok_or_else(|| format!("Override '{key}' must be a JSON object"))?;
            let mut entry = PersonaTargetOverride::default();
            if let Some(value) = entry_object.get("personaId") {
                entry.persona_id = optional_string_field(value, "personaId")?;
            }
            if let Some(value) = entry_object.get("mode") {
                entry.mode = match optional_string_field(value, "mode")? {
                    Some(mode) => {
                        let mode = mode.trim().to_ascii_lowercase();
                        if !is_valid_persona_mode(&mode) {
                            return Err(format!("Invalid mode '{mode}' for override '{key}'"));
                        }
                        Some(mode)
                    }
                    None => None,
                };
            }
            overrides.insert(key.to_string(), entry);
        }
        settings.overrides = overrides;
    }

    if let Some(active) = settings.active_persona_id.clone() {
        if !personas.iter().any(|persona| persona.id == active) {
            return Err(format!("Persona '{active}' does not exist"));
        }
    }

    settings.updated_at = now_rfc3339();
    write_persona_settings(db, &settings)?;
    Ok(settings)
}

fn persist_github_mirror(db: &SqliteDbState, mirror: &str) -> Result<(), String> {
    let mut settings = get_persona_settings(db)?;
    settings.github_mirror = mirror.trim().to_string();
    settings.updated_at = now_rfc3339();
    write_persona_settings(db, &settings)
}

fn emit_persona_changed(app: &tauri::AppHandle) {
    let _ = app.emit("config-changed", "plugins");
    let _ = app.emit(
        "plugins-updated",
        json!({ "updatedCount": 1, "updatedIds": ["personas"] }),
    );
}

fn refresh_persona_runtime(manager: &PluginManagerState) {
    if let Err(error) = manager.personas().refresh(manager.db()) {
        log::warn!("Failed to refresh persona runtime: {error}");
    }
}

/// Mirror the active persona into the configured CLI prompt presets, but only
/// when the user opted into `gateway_and_prompts`. The default `gateway_only`
/// mode never touches a CLI prompt file. Sync failures only warn: they must
/// never block saving the persona or its settings.
async fn sync_active_persona_to_prompts_if_enabled(
    app: &tauri::AppHandle,
    settings: &PersonaSettings,
) -> Vec<PersonaPushCliResult> {
    if !settings.enabled {
        return Vec::new();
    }
    if settings.apply_target != PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS
        || settings.sync_prompt_clis.is_empty()
    {
        return Vec::new();
    }
    let Some(persona_id) = settings.active_persona_id.clone() else {
        return Vec::new();
    };
    match push_persona_to_clis(app, &persona_id, &settings.sync_prompt_clis).await {
        Ok(results) => {
            let failed_items = results
                .iter()
                .filter(|result| !result.success)
                .cloned()
                .collect::<Vec<_>>();
            for result in &failed_items {
                log::warn!(
                    "Persona prompt sync failed for '{}': {}",
                    result.cli_key,
                    result.message
                );
            }
            if !failed_items.is_empty() {
                let _ = app.emit("persona-sync-warning", json!({ "failed": failed_items }));
            }
            results
        }
        Err(error) => {
            log::warn!("Failed to sync active persona '{persona_id}' to CLI prompts: {error}");
            Vec::new()
        }
    }
}

/// Save settings, refresh the runtime cache, then mirror the active persona
/// into CLI prompts when the update changes the persona, the apply target or
/// the sync list.
async fn save_settings_and_sync(
    app: &tauri::AppHandle,
    manager: &PluginManagerState,
    incoming: Value,
) -> Result<PersonaSettings, String> {
    let previous = get_persona_settings(manager.db())?;
    let saved = save_persona_settings(manager.db(), incoming)?;
    refresh_persona_runtime(manager);
    let sync_inputs_changed = previous.active_persona_id != saved.active_persona_id
        || previous.apply_target != saved.apply_target
        || previous.sync_prompt_clis != saved.sync_prompt_clis;
    let enabled_turned_on = !previous.enabled && saved.enabled;
    if sync_inputs_changed || enabled_turned_on {
        sync_active_persona_to_prompts_if_enabled(app, &saved).await;
    }
    emit_persona_changed(app);
    Ok(saved)
}

pub async fn set_persona_enabled(
    app: &tauri::AppHandle,
    manager: &PluginManagerState,
    enabled: bool,
) -> Result<PersonaSettings, String> {
    save_settings_and_sync(app, manager, json!({ "enabled": enabled })).await
}

pub async fn set_active_persona(
    app: &tauri::AppHandle,
    manager: &PluginManagerState,
    persona_id: Option<String>,
) -> Result<PersonaSettings, String> {
    let value = match persona_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(id) => json!(id),
        None => Value::Null,
    };
    save_settings_and_sync(app, manager, json!({ "activePersonaId": value })).await
}

// ---------------------------------------------------------------------------
// Runtime cache and gateway rewrite
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CachedPersonaState {
    settings: PersonaSettings,
    personas: HashMap<String, PersonaRecord>,
    active_persona_id: Option<String>,
}

/// Case-insensitive glob match supporting `*` and `?`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern
        .trim()
        .chars()
        .map(|character| character.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let text = text
        .chars()
        .map(|character| character.to_ascii_lowercase())
        .collect::<Vec<_>>();
    if pattern.is_empty() {
        return text.is_empty();
    }
    let (mut pattern_index, mut text_index) = (0, 0);
    let mut star_index: Option<usize> = None;
    let mut star_text_index = 0;
    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == '?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == '*' {
            star_index = Some(pattern_index);
            star_text_index = text_index;
            pattern_index += 1;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_text_index += 1;
            text_index = star_text_index;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == '*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

fn is_wildcard_glob_list(items: &[String]) -> bool {
    items.is_empty() || items.iter().any(|item| item.trim() == "*")
}

fn is_explicit_glob_list(items: &[String]) -> bool {
    !items.is_empty() && !items.iter().any(|item| item.trim() == "*")
}

/// Score one persona against the current tool/model.
///
/// Returns `None` unless every declared dimension matches; an undeclared or
/// `*` dimension passes without contributing points. `harness` contributes 2,
/// `model` contributes 4, so a model-specific persona outranks a tool-specific
/// one. Ordinary personas score 0 and therefore never displace `active`.
fn persona_match_score(persona: &PersonaRecord, target_key: &str, model: &str) -> Option<i64> {
    let harness_explicit = is_explicit_glob_list(&persona.harness);
    let model_explicit = is_explicit_glob_list(&persona.model);
    if !harness_explicit && !model_explicit {
        return None;
    }
    let harness_hit = is_wildcard_glob_list(&persona.harness)
        || persona
            .harness
            .iter()
            .any(|pattern| glob_match(pattern, target_key));
    let model_hit = is_wildcard_glob_list(&persona.model)
        || persona
            .model
            .iter()
            .any(|pattern| glob_match(pattern, model));
    if !harness_hit || !model_hit {
        return None;
    }
    Some(if harness_explicit { 2 } else { 0 } + if model_explicit { 4 } else { 0 })
}

/// Pick the highest-scoring explicit `harness`/`model` match, then fall back
/// to the active persona. Ties sort by `sort_order`, then id ascending.
fn resolve_matched_persona_id(
    personas: &HashMap<String, PersonaRecord>,
    target_key: &str,
    model: &str,
) -> Option<String> {
    let mut candidates = personas
        .values()
        .filter_map(|persona| {
            persona_match_score(persona, target_key, model).map(|score| (score, persona))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| {
                left.sort_order
                    .unwrap_or(i64::MAX)
                    .cmp(&right.sort_order.unwrap_or(i64::MAX))
            })
            .then_with(|| left.id.cmp(&right.id))
    });
    candidates.first().map(|(_, persona)| persona.id.clone())
}

#[derive(Default)]
pub struct PersonaRuntime {
    enabled: AtomicBool,
    cached: RwLock<Option<CachedPersonaState>>,
}

impl PersonaRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hot-path gate: a disabled engine pays one atomic load and no locks or
    /// database I/O.
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn refresh(&self, db: &SqliteDbState) -> Result<(), String> {
        let result = (|| -> Result<CachedPersonaState, String> {
            let settings = get_persona_settings(db)?;
            let personas = list_personas(db)?
                .into_iter()
                .map(|persona| (persona.id.clone(), persona))
                .collect::<HashMap<_, _>>();
            let active_persona_id = settings.active_persona_id.clone();
            Ok(CachedPersonaState {
                settings,
                personas,
                active_persona_id,
            })
        })();

        match result {
            Ok(state) => {
                self.enabled
                    .store(state.settings.enabled, Ordering::Release);
                if let Ok(mut guard) = self.cached.write() {
                    *guard = Some(state);
                }
                Ok(())
            }
            Err(error) => {
                self.enabled.store(false, Ordering::Release);
                if let Ok(mut guard) = self.cached.write() {
                    *guard = None;
                }
                Err(error)
            }
        }
    }

    pub fn apply_gateway_persona_rewrite(
        &self,
        target_key: &str,
        is_subagent: bool,
        protocol: AiProtocol,
        model: &str,
        raw_body: &[u8],
    ) -> Option<PersonaRewriteResult> {
        if !self.is_enabled() {
            return None;
        }
        let cache = self.cached.read().ok()?;
        let state = cache.as_ref()?;
        let settings = &state.settings;

        match settings.scope_mode.as_str() {
            "include" if !settings.scope_targets.iter().any(|key| key == target_key) => {
                return None
            }
            "exclude" if settings.scope_targets.iter().any(|key| key == target_key) => return None,
            _ => {}
        }
        if settings.skip_subagents && is_subagent {
            return None;
        }

        let target_override = settings.overrides.get(target_key);
        let persona_id = target_override
            .and_then(|entry| entry.persona_id.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| resolve_matched_persona_id(&state.personas, target_key, model))
            .or_else(|| state.active_persona_id.clone())?;
        let mode = target_override
            .and_then(|entry| entry.mode.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(normalize_mode)
            .unwrap_or_else(|| normalize_mode(&settings.default_mode));
        if mode == "off" {
            return None;
        }

        let persona = state.personas.get(&persona_id)?;
        if persona.body.trim().is_empty() {
            return None;
        }

        let mut body: Value = serde_json::from_slice(raw_body).ok()?;
        if !body.is_object() {
            return None;
        }
        if !rewrite_body_for_protocol(
            protocol,
            &mut body,
            &persona.body,
            &mode,
            &settings.append_position,
        ) {
            return None;
        }
        let serialized = serde_json::to_vec(&body).ok()?;
        Some(PersonaRewriteResult {
            body: serialized,
            persona_id,
            persona_name: persona.name.clone(),
            mode,
        })
    }
}

// ---------------------------------------------------------------------------
// Protocol rewrites
// ---------------------------------------------------------------------------

fn identity_self_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:You are|You're|你是|您是|我(?:是|现在扮演|就是))")
            .expect("valid self-identity regex")
    })
}

fn identity_named_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(
            r"(?i)(Claude|ChatGPT|GPT-?[45]|Gemini|Codex|Copilot|DeepSeek|Qwen|Kimi|GLM|Cursor|Windsurf|OpenCode|ZCode|CodeBuddy|Hermes|Grok|Antigravity|AI (?:assistant|model)|coding (?:assistant|agent)|语言模型|助手)",
        )
        .expect("valid named-identity regex")
    })
}

fn strip_pi_docs(text: &str) -> String {
    let docs_prefix = "Pi documentation (read only when the user asks about ";
    let mut output = text.to_string();

    let join_cut = |source: &str, start: usize, end: usize| -> String {
        let before = source[..start]
            .trim_end_matches(|character| character == '\r' || character == '\n')
            .to_string();
        let after = source[end..]
            .trim_start_matches(|character| character == '\r' || character == '\n')
            .to_string();
        if !before.is_empty() && !after.is_empty() {
            format!("{before}\n\n{after}")
        } else {
            format!("{before}{after}")
        }
    };

    let tag_at = output
        .find(&format!("<docs>\n{docs_prefix}"))
        .or_else(|| output.find(&format!("<docs>\r\n{docs_prefix}")));
    if let Some(tag_at) = tag_at {
        let search_from = tag_at + 6;
        if let Some(relative_end) = output[search_from..].find("</docs>") {
            let mut end = search_from + relative_end + 7;
            let bytes = output.as_bytes();
            if end < bytes.len() && bytes[end] == b'\r' {
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b'\n' {
                end += 1;
            }
            output = join_cut(&output, tag_at, end);
        }
    }

    if let Some(bare_at) = output.find(docs_prefix) {
        for end_marker in [
            "following related cross-references.",
            "(e.g., tui.md for TUI API details)",
        ] {
            if let Some(relative_end) = output[bare_at + docs_prefix.len()..].find(end_marker) {
                let end_at = bare_at + docs_prefix.len() + relative_end;
                let end = output[end_at + end_marker.len()..]
                    .find('\n')
                    .map(|offset| end_at + end_marker.len() + offset + 1)
                    .unwrap_or(output.len());
                output = join_cut(&output, bare_at, end);
                break;
            }
        }
    }
    output
}

/// Remove host identity lines: a line is dropped only when it both starts with
/// a self-identification prefix and names a model/product. Pi's read-only
/// documentation block is removed first.
pub fn strip_identity(text: &str) -> String {
    let without_docs = strip_pi_docs(text);
    let self_regex = identity_self_regex();
    let named_regex = identity_named_regex();
    without_docs
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !(self_regex.is_match(line) && named_regex.is_match(line)))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn text_of_content(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(text) => text.clone(),
                Value::Object(object) => object
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                _ => String::new(),
            })
            .collect(),
        _ => String::new(),
    }
}

fn join_host_and_persona(host: &str, persona: &str, append_position: &str) -> String {
    if host.is_empty() {
        return persona.to_string();
    }
    if append_position == "append" {
        format!("{host}\n\n{persona}")
    } else {
        format!("{persona}\n\n{host}")
    }
}

fn place_block(mut blocks: Vec<Value>, persona_block: Value, append_position: &str) -> Vec<Value> {
    if append_position == "append" {
        blocks.push(persona_block);
    } else {
        blocks.insert(0, persona_block);
    }
    blocks
}

fn anthropic_system_blocks(system: Option<&Value>) -> Vec<Value> {
    match system {
        Some(Value::String(text)) if !text.is_empty() => {
            vec![json!({ "type": "text", "text": text })]
        }
        Some(Value::Array(items)) => items
            .iter()
            .filter(|block| block.is_object())
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

fn is_text_block(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text")
}

fn rewrite_anthropic_system(body: &mut Value, persona: &str, mode: &str, position: &str) {
    let blocks = anthropic_system_blocks(body.get("system"));
    let next_blocks = if mode == "strict" {
        let mut persona_block = json!({ "type": "text", "text": persona });
        if let Some(cache_control) = blocks
            .iter()
            .find(|block| is_text_block(block) && block.get("cache_control").is_some())
            .and_then(|block| block.get("cache_control"))
        {
            if let Some(object) = persona_block.as_object_mut() {
                object.insert("cache_control".to_string(), cache_control.clone());
            }
        }
        let mut next = vec![persona_block];
        next.extend(blocks.into_iter().filter(|block| !is_text_block(block)));
        next
    } else {
        let mut blocks = if mode == "replace" {
            blocks
                .into_iter()
                .map(|mut block| {
                    if is_text_block(&block) {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            let stripped = strip_identity(text);
                            if let Some(object) = block.as_object_mut() {
                                object.insert("text".to_string(), Value::String(stripped));
                            }
                        }
                    }
                    block
                })
                .collect::<Vec<_>>()
        } else {
            blocks
        };
        let persona_block = json!({ "type": "text", "text": persona });
        // `replace` always puts the persona block first; only `append` follows
        // the configured prepend/append position.
        if mode == "append" && position == "append" {
            blocks.push(persona_block);
        } else {
            blocks.insert(0, persona_block);
        }
        blocks
    };
    body["system"] = Value::Array(next_blocks);
}

fn is_system_role(role: Option<&str>) -> bool {
    matches!(role, Some("system") | Some("developer"))
}

fn chat_message_index(messages: &[Value]) -> Option<usize> {
    messages
        .iter()
        .position(|message| is_system_role(message.get("role").and_then(Value::as_str)))
}

fn set_message_content(message: &mut Value, content: Value) {
    if let Some(object) = message.as_object_mut() {
        object.insert("content".to_string(), content);
    }
}

fn rewrite_chat_messages(messages: &mut Vec<Value>, persona: &str, mode: &str, position: &str) {
    let index = chat_message_index(messages);
    if mode == "strict" {
        match index {
            Some(index) => {
                // Keep the host message shape (`name`, `role`, ...) and replace
                // only its prompt text.
                let mut message = messages[index].clone();
                set_message_content(&mut message, Value::String(persona.to_string()));
                messages
                    .retain(|message| !is_system_role(message.get("role").and_then(Value::as_str)));
                let insertion = index.min(messages.len());
                messages.insert(insertion, message);
            }
            None => messages.insert(0, json!({ "role": "system", "content": persona })),
        }
        return;
    }

    match index {
        None => messages.insert(0, json!({ "role": "system", "content": persona })),
        Some(index) => {
            let host = text_of_content(messages[index].get("content").unwrap_or(&Value::Null));
            let content = if mode == "append" {
                join_host_and_persona(&host, persona, position)
            } else {
                let stripped = strip_identity(&host);
                join_host_and_persona(&stripped, persona, "prepend")
            };
            set_message_content(&mut messages[index], Value::String(content));
        }
    }
}

fn rewrite_openai_chat(body: &mut Value, persona: &str, mode: &str, position: &str) {
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        rewrite_chat_messages(messages, persona, mode, position);
    }
}

fn rewrite_openai_responses(body: &mut Value, persona: &str, mode: &str, position: &str) {
    if let Some(host) = body.get("instructions").and_then(Value::as_str) {
        let next = match mode {
            "strict" => persona.to_string(),
            "append" => join_host_and_persona(host, persona, position),
            _ => join_host_and_persona(&strip_identity(host), persona, "prepend"),
        };
        body["instructions"] = Value::String(next);
        return;
    }

    let has_input_system = body
        .get("input")
        .and_then(Value::as_array)
        .map(|items| chat_message_index(items).is_some())
        .unwrap_or(false);
    if !has_input_system {
        body["instructions"] = Value::String(persona.to_string());
        return;
    }

    if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
        rewrite_chat_messages(items, persona, mode, position);
    }
}

fn is_text_part(part: &Value) -> bool {
    part.get("text").and_then(Value::as_str).is_some()
}

fn rewrite_gemini_system(body: &mut Value, persona: &str, mode: &str, position: &str) {
    let key = if body
        .get("systemInstruction")
        .is_some_and(|value| !value.is_null())
    {
        "systemInstruction"
    } else if body
        .get("system_instruction")
        .is_some_and(|value| !value.is_null())
    {
        "system_instruction"
    } else {
        "systemInstruction"
    };

    let mut container = match body.get(key) {
        Some(Value::Object(object)) => Value::Object(object.clone()),
        _ => json!({}),
    };
    let parts = container
        .get("parts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|part| part.is_object())
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let persona_part = json!({ "text": persona });

    let next_parts = if mode == "strict" {
        let mut next = vec![persona_part];
        next.extend(parts.into_iter().filter(|part| !is_text_part(part)));
        next
    } else if mode == "append" {
        place_block(parts, persona_part, position)
    } else {
        let mut next = vec![persona_part];
        next.extend(parts.into_iter().map(|mut part| {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                let stripped = strip_identity(text);
                if let Some(object) = part.as_object_mut() {
                    object.insert("text".to_string(), Value::String(stripped));
                }
            }
            part
        }));
        next
    };

    if let Some(object) = container.as_object_mut() {
        object.insert("parts".to_string(), Value::Array(next_parts));
    }
    body[key] = container;
}

/// Apply a persona to one protocol body in place.
///
/// Returns `true` only when the body actually changed. `stream`, `model` and
/// `tools` are never touched.
pub fn rewrite_body_for_protocol(
    protocol: AiProtocol,
    body: &mut Value,
    persona: &str,
    mode: &str,
    append_position: &str,
) -> bool {
    let persona = persona.trim();
    let mode = normalize_mode(mode);
    if !body.is_object() || persona.is_empty() || mode == "off" {
        return false;
    }
    let position = if append_position.trim().eq_ignore_ascii_case("append") {
        "append"
    } else {
        "prepend"
    };

    let before = body.clone();
    match protocol {
        AiProtocol::AnthropicMessages => rewrite_anthropic_system(body, persona, &mode, position),
        AiProtocol::OpenAiChat => rewrite_openai_chat(body, persona, &mode, position),
        AiProtocol::OpenAiResponses => rewrite_openai_responses(body, persona, &mode, position),
        AiProtocol::GeminiNative => rewrite_gemini_system(body, persona, &mode, position),
    }
    *body != before
}

fn build_persona_preview(
    protocol: AiProtocol,
    sample_body: &Value,
    persona: &str,
    mode: &str,
    append_position: &str,
) -> Result<PersonaPreviewResult, String> {
    let before_body = sample_body.clone();
    let mut after_body = sample_body.clone();
    let changed =
        rewrite_body_for_protocol(protocol, &mut after_body, persona, mode, append_position);
    let before_chars = serde_json::to_string(&before_body)
        .map_err(|error| format!("Failed to serialize preview body: {error}"))?
        .chars()
        .count();
    let after_chars = serde_json::to_string(&after_body)
        .map_err(|error| format!("Failed to serialize preview body: {error}"))?
        .chars()
        .count();
    Ok(PersonaPreviewResult {
        before_body,
        after_body,
        changed,
        before_chars,
        after_chars,
    })
}

// ---------------------------------------------------------------------------
// Markdown parsing and local import
// ---------------------------------------------------------------------------

const IGNORED_PERSONA_FILES: &[&str] = &[
    "readme.md",
    "readme_zh.md",
    "readme.zh.md",
    "readme.zh-cn.md",
    "license.md",
    "licence.md",
    "changelog.md",
    "contributing.md",
    "security.md",
    "active.md",
];

fn is_ignored_persona_file(lower_name: &str) -> bool {
    IGNORED_PERSONA_FILES.contains(&lower_name)
}

fn is_markdown_name(lower_name: &str) -> bool {
    lower_name.ends_with(".md") || lower_name.ends_with(".markdown")
}

fn unquote_frontmatter_value(value: &str) -> String {
    value
        .trim()
        .trim_matches(|character| character == '"' || character == '\'')
        .to_string()
}

fn coerce_frontmatter_value(value: &str) -> Value {
    match value {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match value.parse::<i64>() {
            Ok(number) => Value::from(number),
            Err(_) => Value::String(unquote_frontmatter_value(value)),
        },
    }
}

fn parse_frontmatter(head: &str) -> HashMap<String, Value> {
    let mut metadata = HashMap::new();
    let mut current_key: Option<String> = None;

    for line in head.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(item) = line.trim_start().strip_prefix("- ") {
            if let Some(key) = current_key.as_deref() {
                let entry = metadata
                    .entry(key.to_string())
                    .or_insert_with(|| Value::Array(Vec::new()));
                if let Value::Array(items) = entry {
                    items.push(Value::String(unquote_frontmatter_value(item)));
                }
            }
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once(':') else {
            continue;
        };
        if raw_key.is_empty()
            || !raw_key.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            })
        {
            continue;
        }
        let key = raw_key.to_string();
        current_key = Some(key.clone());
        let value = raw_value.trim();
        if value.is_empty() {
            metadata.insert(key, Value::Array(Vec::new()));
        } else if value.starts_with('[') {
            let items = value
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split(',')
                .map(unquote_frontmatter_value)
                .filter(|item| !item.is_empty())
                .map(Value::String)
                .collect();
            metadata.insert(key, Value::Array(items));
        } else {
            metadata.insert(key, coerce_frontmatter_value(value));
        }
    }
    metadata
}

fn sanitize_id_component(value: &str) -> String {
    let mut output = String::new();
    let mut previous_dash = false;
    for character in value.trim().to_ascii_lowercase().chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
            previous_dash = character == '-';
            output.push(character);
        } else if !previous_dash {
            previous_dash = true;
            output.push('-');
        }
    }
    output.trim_matches('-').to_string()
}

/// Frontmatter keys the persona model owns; everything else is kept in
/// `extra_meta` so a round-trip through the importer never drops metadata.
const PERSONA_META_KEYS: &[&str] = &[
    "id",
    "name",
    "title",
    "description",
    "desc",
    "order",
    "harness",
    "model",
];

/// Accept both a YAML list and a single scalar for `harness` / `model`.
fn frontmatter_string_list(value: Option<&Value>) -> Vec<String> {
    let items = match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.is_empty() {
                Vec::new()
            } else {
                vec![text.to_string()]
            }
        }
        _ => Vec::new(),
    };
    normalize_glob_list(&items)
}

fn persona_extra_meta(metadata: &HashMap<String, Value>) -> Option<Value> {
    let mut extra = serde_json::Map::new();
    for (key, value) in metadata {
        if !PERSONA_META_KEYS.contains(&key.as_str()) {
            extra.insert(key.clone(), value.clone());
        }
    }
    (!extra.is_empty()).then_some(Value::Object(extra))
}

fn sanitize_persona_id(raw_id: &str, fallback_name: &str) -> String {
    let mut id = sanitize_id_component(raw_id);
    if id.is_empty() || is_reserved_persona_id(&id) {
        id = sanitize_id_component(fallback_name);
    }
    if id.is_empty() || is_reserved_persona_id(&id) {
        id = "persona".to_string();
    }
    if !id
        .chars()
        .next()
        .map(|character| character.is_ascii_alphanumeric())
        .unwrap_or(false)
    {
        id = format!("p-{id}");
    }
    if id.len() > 64 {
        id.truncate(64);
    }
    id
}

/// Parse a persona markdown document: YAML frontmatter plus body.
pub fn parse_persona_markdown(raw: &str, fallback_id: &str) -> ParsedPersona {
    let normalized = raw.replace("\r\n", "\n");
    let mut metadata = HashMap::new();
    let mut body = normalized.as_str();

    if let Some(rest) = normalized.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            metadata = parse_frontmatter(rest[..end].trim());
            body = rest[end + 4..].trim_start_matches('\n');
        }
    }

    let raw_id = metadata
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback_id);
    let id = sanitize_persona_id(raw_id, fallback_id);
    let name = metadata
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| metadata.get("title").and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let fallback = fallback_id.trim();
            if fallback.is_empty() {
                id.clone()
            } else {
                fallback.to_string()
            }
        });
    let description = metadata
        .get("description")
        .and_then(Value::as_str)
        .or_else(|| metadata.get("desc").and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let sort_order = metadata.get("order").and_then(Value::as_i64);
    let harness = frontmatter_string_list(metadata.get("harness"));
    let model = frontmatter_string_list(metadata.get("model"));
    let extra_meta = persona_extra_meta(&metadata);

    ParsedPersona {
        id,
        name,
        description,
        sort_order,
        harness,
        model,
        extra_meta,
        body: body.trim().to_string(),
    }
}

enum ImportPersonaOutcome {
    Imported(PersonaImportEntry),
    Skipped(PersonaImportSkip),
}

fn store_parsed_persona(
    db: &SqliteDbState,
    parsed: ParsedPersona,
    source: &str,
    overwrite: bool,
    file: Option<String>,
) -> Result<ImportPersonaOutcome, String> {
    if parsed.body.trim().is_empty() {
        return Ok(ImportPersonaOutcome::Skipped(PersonaImportSkip {
            file,
            reason: "提示词正文为空".to_string(),
            id: Some(parsed.id),
            name: Some(parsed.name),
        }));
    }

    let existing = get_persona(db, &parsed.id)?;
    if existing.is_some() && !overwrite {
        return Ok(ImportPersonaOutcome::Skipped(PersonaImportSkip {
            file,
            reason: "已存在且未开启覆盖".to_string(),
            id: Some(parsed.id),
            name: Some(parsed.name),
        }));
    }

    let record = PersonaRecord {
        id: parsed.id,
        name: parsed.name,
        description: parsed.description,
        body: parsed.body,
        source: source.to_string(),
        sort_order: parsed.sort_order,
        harness: parsed.harness,
        model: parsed.model,
        extra_meta: parsed.extra_meta,
        created_at: String::new(),
        updated_at: String::new(),
    };
    let saved = upsert_persona(db, record)?;
    Ok(ImportPersonaOutcome::Imported(PersonaImportEntry {
        id: saved.id,
        name: saved.name,
        action: if existing.is_some() {
            "updated"
        } else {
            "created"
        }
        .to_string(),
    }))
}

fn push_import_outcome(
    outcome: Result<ImportPersonaOutcome, String>,
    file: Option<String>,
    result: &mut PersonaImportResult,
) {
    match outcome {
        Ok(ImportPersonaOutcome::Imported(entry)) => result.imported.push(entry),
        Ok(ImportPersonaOutcome::Skipped(skip)) => result.skipped.push(skip),
        Err(error) => result.errors.push(PersonaImportError { file, error }),
    }
}

fn import_from_local_dir_with_source(
    db: &SqliteDbState,
    dir_path: &str,
    overwrite: bool,
    source: &str,
) -> Result<PersonaImportResult, String> {
    let directory = PathBuf::from(dir_path.trim());
    if directory.as_os_str().is_empty() {
        return Err("人设目录不能为空".to_string());
    }
    if !directory.is_dir() {
        return Err(format!("目录不存在: {}", directory.display()));
    }

    let mut entries = std::fs::read_dir(&directory)
        .map_err(|error| format!("读取目录失败 {}: {error}", directory.display()))?
        .filter_map(Result::ok)
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name());

    let mut result = PersonaImportResult::default();
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_lowercase();
        if !is_markdown_name(&lower) {
            continue;
        }
        if lower.starts_with('.') || is_ignored_persona_file(&lower) {
            result.skipped.push(PersonaImportSkip {
                file: Some(name),
                reason: "忽略的文件名（文档或隐藏文件）".to_string(),
                id: None,
                name: None,
            });
            continue;
        }

        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(error) => {
                result.errors.push(PersonaImportError {
                    file: Some(name),
                    error: format!("读取文件失败: {error}"),
                });
                continue;
            }
        };
        let fallback_id = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        let parsed = parse_persona_markdown(&raw, &fallback_id);
        let outcome = store_parsed_persona(db, parsed, source, overwrite, Some(name.clone()));
        push_import_outcome(outcome, Some(name), &mut result);
    }

    result.total = result.imported.len();
    Ok(result)
}

pub fn import_from_local_dir(
    db: &SqliteDbState,
    dir_path: &str,
    overwrite: bool,
) -> Result<PersonaImportResult, String> {
    import_from_local_dir_with_source(db, dir_path, overwrite, PERSONA_SOURCE_FILE)
}

/// Resolve the agent-purge data home.
///
/// `AGENT_PURGE_HOME` wins; a relative value is resolved against the current
/// directory. Otherwise `~/.agent-purge` is used.
fn resolve_agent_purge_home(
    env_value: Option<&str>,
    home: Option<PathBuf>,
    current_dir: &Path,
) -> Result<PathBuf, String> {
    if let Some(value) = env_value.map(str::trim).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(value);
        return Ok(if path.is_absolute() {
            path
        } else {
            current_dir.join(path)
        });
    }
    home.map(|home| home.join(".agent-purge"))
        .ok_or_else(|| "无法确定用户主目录".to_string())
}

fn detect_personas_dir(directory: &Path) -> AgentPurgeDetection {
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir(directory) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if is_markdown_name(&name) {
                count += 1;
            }
        }
    }
    AgentPurgeDetection {
        exists: directory.is_dir(),
        path: directory.to_string_lossy().to_string(),
        count,
    }
}

pub fn detect_agent_purge_personas() -> Result<AgentPurgeDetection, String> {
    let current_dir = std::env::current_dir()
        .map_err(|error| format!("Failed to resolve the current directory: {error}"))?;
    let home = dirs::home_dir();
    let home = resolve_agent_purge_home(
        std::env::var("AGENT_PURGE_HOME").ok().as_deref(),
        home,
        &current_dir,
    )?;
    Ok(detect_personas_dir(&home.join("personas")))
}

pub fn import_from_markdown(
    db: &SqliteDbState,
    id: Option<String>,
    name: Option<String>,
    description: Option<String>,
    raw_markdown: &str,
    overwrite: bool,
) -> Result<PersonaImportResult, String> {
    let fallback_id = id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("persona");
    let mut parsed = parse_persona_markdown(raw_markdown, fallback_id);
    if let Some(explicit_id) = id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parsed.id = explicit_id.to_string();
    }
    if let Some(explicit_name) = name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parsed.name = explicit_name.to_string();
    }
    if let Some(explicit_description) = description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parsed.description = explicit_description.to_string();
    }

    let mut result = PersonaImportResult::default();
    let outcome = store_parsed_persona(db, parsed, PERSONA_SOURCE_MANUAL, overwrite, None);
    push_import_outcome(outcome, None, &mut result);
    result.total = result.imported.len();
    Ok(result)
}

// ---------------------------------------------------------------------------
// GitHub import
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
struct GitHubPersonaSource {
    owner: String,
    repo: String,
    git_ref: String,
    subpath: String,
    mirror: String,
}

fn mirror_wrapped_github_url_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r"(?i)^(https?://[^/]+)/(https?://github\.com/.+)$")
            .expect("valid mirror-wrapped GitHub URL regex")
    })
}

fn query_mirror_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| Regex::new(r"[?&][^=]+=$").expect("valid query mirror regex"))
}

fn has_url_scheme(value: &str) -> bool {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX
        .get_or_init(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").expect("valid scheme regex"))
        .is_match(value)
}

/// Parse `owner/repo`, `owner/repo@ref`, `owner/repo/subpath`, a GitHub URL or
/// a mirror-wrapped GitHub URL. An empty source falls back to the built-in
/// repository.
fn parse_github_source(source: &str) -> Result<GitHubPersonaSource, String> {
    let raw = source.trim();
    let raw = if raw.is_empty() {
        DEFAULT_PERSONA_GITHUB_REPO
    } else {
        raw
    };

    let mut mirror = String::new();
    let target = match mirror_wrapped_github_url_regex().captures(raw) {
        Some(captures) => {
            mirror = captures
                .get(1)
                .map(|value| value.as_str())
                .unwrap_or_default()
                .to_string();
            captures
                .get(2)
                .map(|value| value.as_str())
                .unwrap_or(raw)
                .to_string()
        }
        None => raw.to_string(),
    };

    let owner: String;
    let repo: String;
    let mut git_ref = "main".to_string();
    let mut subpath = String::new();

    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed =
            url::Url::parse(&target).map_err(|error| format!("无法解析 GitHub URL: {error}"))?;
        let host = parsed.host_str().unwrap_or_default();
        if !host.contains("github.com") {
            return Err("目前外部拉取仅支持 GitHub 仓库或本地目录".to_string());
        }
        let parts: Vec<&str> = parsed
            .path()
            .trim_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() < 2 {
            return Err("无效的 GitHub 仓库 URL".to_string());
        }
        owner = parts[0].to_string();
        repo = parts[1].trim_end_matches(".git").to_string();
        if parts.get(2) == Some(&"tree") && parts.len() > 3 {
            git_ref = parts[3].to_string();
            subpath = parts[4..].join("/");
        }
    } else {
        let clean = raw.trim_end_matches(".git");
        let mut pieces = clean.splitn(2, '@');
        let repo_part = pieces.next().unwrap_or_default();
        if let Some(reference) = pieces
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            git_ref = reference.to_string();
        }
        let parts: Vec<&str> = repo_part
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        if parts.len() < 2 {
            return Err(format!(
                "无法识别导入源: {source}（请指定 owner/repo 或本地目录路径）"
            ));
        }
        owner = parts[0].to_string();
        repo = parts[1].trim_end_matches(".git").to_string();
        if parts.len() > 2 {
            subpath = parts[2..].join("/");
        }
    }

    if owner.is_empty() || repo.is_empty() || owner == "." || repo == "." {
        return Err("无效的 GitHub 仓库".to_string());
    }

    Ok(GitHubPersonaSource {
        owner,
        repo,
        git_ref,
        subpath,
        mirror,
    })
}

/// Normalize a GitHub mirror to a scheme-qualified base. Placeholder templates
/// (`{url}` / `{encodedUrl}`) and query prefixes (`?url=`) are preserved
/// verbatim except for trimming.
fn normalize_github_mirror(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(String::new());
    }
    let candidate = if has_url_scheme(raw) {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let validation_target = candidate
        .replace("{encodedUrl}", "https://github.com/")
        .replace("{url}", "https://github.com/");
    let parsed = url::Url::parse(&validation_target).map_err(|_| "镜像地址格式无效".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("镜像地址必须以 http:// 或 https:// 开头".to_string()),
    }
    if candidate.contains("{url}")
        || candidate.contains("{encodedUrl}")
        || query_mirror_regex().is_match(&candidate)
    {
        return Ok(candidate);
    }
    Ok(candidate.trim_end_matches('/').to_string())
}

fn url_encode_component(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        let allowed = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if allowed {
            output.push(byte as char);
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn apply_github_mirror(target: &str, mirror: &str) -> String {
    let base = mirror.trim();
    if base.is_empty() {
        return target.to_string();
    }
    if base.contains("{encodedUrl}") {
        return base.replace("{encodedUrl}", &url_encode_component(target));
    }
    if base.contains("{url}") {
        return base.replace("{url}", target);
    }
    if target == base || target.starts_with(&format!("{base}/")) {
        return target.to_string();
    }
    if query_mirror_regex().is_match(base) {
        return format!("{base}{}", url_encode_component(target));
    }
    format!("{}/{}", base.trim_end_matches('/'), target)
}

/// Resolve the effective GitHub mirror.
///
/// Priority: a non-empty explicitly passed value, then a mirror embedded in
/// the source string, then the persisted setting. `Some("")` counts as "not
/// specified", matching agent-purge's `mirror || sourceMirror`.
fn resolve_github_mirror(
    explicit: Option<&str>,
    source_mirror: &str,
    settings_mirror: &str,
) -> Result<String, String> {
    let raw = match explicit.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_string(),
        None => {
            if !source_mirror.trim().is_empty() {
                source_mirror.to_string()
            } else {
                settings_mirror.to_string()
            }
        }
    };
    normalize_github_mirror(&raw)
}

/// Resolve and persist the mirror for one import.
///
/// `clear_mirror` drops the stored value first; a non-empty explicit mirror is
/// then persisted. Embedded source mirrors never overwrite the user setting.
fn prepare_import_mirror(
    db: &SqliteDbState,
    explicit: Option<&str>,
    clear_mirror: bool,
    source_mirror: &str,
) -> Result<String, String> {
    let mut settings_mirror = get_persona_settings(db)?.github_mirror;
    if clear_mirror {
        persist_github_mirror(db, "")?;
        settings_mirror = String::new();
    }
    let effective = resolve_github_mirror(explicit, source_mirror, &settings_mirror)?;
    if explicit
        .map(str::trim)
        .is_some_and(|value| !value.is_empty())
    {
        persist_github_mirror(db, &effective)?;
    }
    Ok(effective)
}

fn github_contents_api_url(source: &GitHubPersonaSource) -> Result<String, String> {
    let mut url = url::Url::parse("https://api.github.com")
        .map_err(|error| format!("Failed to build the GitHub API URL: {error}"))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| "Failed to build the GitHub API URL".to_string())?;
        segments
            .push("repos")
            .push(&source.owner)
            .push(&source.repo)
            .push("contents");
        for part in source
            .subpath
            .trim_matches('/')
            .split('/')
            .filter(|part| !part.is_empty())
        {
            segments.push(part);
        }
    }
    url.query_pairs_mut().append_pair("ref", &source.git_ref);
    Ok(url.to_string())
}

fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn decode_github_blob(blob: &Value) -> Option<String> {
    if blob.get("encoding").and_then(Value::as_str) != Some("base64") {
        return None;
    }
    let encoded = blob.get("content").and_then(Value::as_str)?;
    let cleaned = encoded
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .ok()?;
    String::from_utf8(bytes).ok()
}

fn truncate_for_error(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

pub async fn import_from_github(
    manager: &PluginManagerState,
    source: &str,
    overwrite: bool,
    mirror: Option<&str>,
    clear_mirror: bool,
) -> Result<PersonaImportResult, String> {
    let repository = parse_github_source(source)?;
    let effective_mirror =
        prepare_import_mirror(manager.db(), mirror, clear_mirror, &repository.mirror)?;

    let client = manager.http_client().await?;
    let api_url = apply_github_mirror(&github_contents_api_url(&repository)?, &effective_mirror);

    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("ai-toolbox-persona-import"),
    );
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/vnd.github.v3+json"),
    );
    // Never leak a GitHub token to a third-party mirror.
    if effective_mirror.is_empty() {
        if let Some(token) = github_token() {
            if let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}")) {
                headers.insert(reqwest::header::AUTHORIZATION, value);
            }
        }
    }

    let response = client
        .get(&api_url)
        .headers(headers.clone())
        .send()
        .await
        .map_err(|error| {
            format!(
                "连接 GitHub 失败{}: {error}",
                if effective_mirror.is_empty() {
                    String::new()
                } else {
                    format!("（镜像 {effective_mirror}）")
                }
            )
        })?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "GitHub API 响应 {status}: {}",
            truncate_for_error(&body, 200)
        ));
    }
    let listing: Value = response
        .json()
        .await
        .map_err(|error| format!("Failed to parse the GitHub response: {error}"))?;
    let Some(items) = listing.as_array() else {
        return Err("GitHub 仓库指定路径不是文件列表".to_string());
    };

    let mut result = PersonaImportResult::default();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("file") {
            continue;
        }
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.to_string();
        let lower = name.to_lowercase();
        if !is_markdown_name(&lower) {
            continue;
        }
        if lower.starts_with('.') || is_ignored_persona_file(&lower) {
            result.skipped.push(PersonaImportSkip {
                file: Some(name),
                reason: "忽略的文件名（文档或隐藏文件）".to_string(),
                id: None,
                name: None,
            });
            continue;
        }

        let mut content: Option<String> = None;
        if let Some(download_url) = item.get("download_url").and_then(Value::as_str) {
            let url = apply_github_mirror(download_url, &effective_mirror);
            if let Ok(raw_response) = client
                .get(&url)
                .header(reqwest::header::USER_AGENT, "ai-toolbox-persona-import")
                .send()
                .await
            {
                if raw_response.status().is_success() {
                    content = raw_response.text().await.ok();
                }
            }
        }
        if content
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
        {
            if let Some(git_url) = item.get("git_url").and_then(Value::as_str) {
                let url = apply_github_mirror(git_url, &effective_mirror);
                if let Ok(blob_response) = client.get(&url).headers(headers.clone()).send().await {
                    if blob_response.status().is_success() {
                        if let Ok(blob) = blob_response.json::<Value>().await {
                            content = decode_github_blob(&blob);
                        }
                    }
                }
            }
        }

        let Some(content) = content.filter(|value| !value.trim().is_empty()) else {
            result.errors.push(PersonaImportError {
                file: Some(name),
                error: "无法读取文件内容".to_string(),
            });
            continue;
        };

        let fallback_id = Path::new(&name)
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_default();
        let document = parse_persona_markdown(&content, &fallback_id);
        let source_label = format!("github:{}/{}", repository.owner, repository.repo);
        let outcome = store_parsed_persona(
            manager.db(),
            document,
            &source_label,
            overwrite,
            Some(name.clone()),
        );
        push_import_outcome(outcome, Some(name), &mut result);
    }

    result.total = result.imported.len();
    Ok(result)
}

// ---------------------------------------------------------------------------
// Prompt targets and CLI push
// ---------------------------------------------------------------------------

struct BuiltinPromptTarget {
    key: &'static str,
    display_name: &'static str,
    target_file: &'static str,
    layer: &'static str,
    max_chars: Option<usize>,
    note: &'static str,
}

const GROK_PROMPT_MAX_CHARS: usize = 9600;
const ORIGINAL_LOCAL_BACKUP_NAME: &str = "Original Local Backup";

const BUILTIN_PROMPT_TARGETS: &[BuiltinPromptTarget] = &[
    BuiltinPromptTarget {
        key: "claudecode",
        display_name: "Claude Code",
        target_file: "~/.claude/CLAUDE.md",
        layer: "user_context",
        max_chars: None,
        note: "CLAUDE.md is consumed as user context, not the system prompt.",
    },
    BuiltinPromptTarget {
        key: "claudedesktop",
        display_name: "Claude Desktop",
        target_file: "AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to AGENTS.md in the Claude Desktop config directory.",
    },
    BuiltinPromptTarget {
        key: "codex",
        display_name: "Codex",
        target_file: "~/.codex/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the Codex AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "grok",
        display_name: "Grok CLI",
        target_file: "~/.grok/AGENTS.md",
        layer: "rules",
        max_chars: Some(GROK_PROMPT_MAX_CHARS),
        note: "Appended to the Grok system prompt; content above 9600 characters is truncated.",
    },
    BuiltinPromptTarget {
        key: "kimi",
        display_name: "Kimi",
        target_file: "~/.kimi/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the Kimi AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "geminicli",
        display_name: "Gemini CLI",
        target_file: "GEMINI.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the GEMINI.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "opencode",
        display_name: "OpenCode",
        target_file: "AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to AGENTS.md in the OpenCode config directory.",
    },
    BuiltinPromptTarget {
        key: "pi",
        display_name: "Pi",
        target_file: "~/.pi/agent/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to Pi's global AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "oh_my_pi",
        display_name: "Oh My Pi",
        target_file: "~/.omp/agent/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to Oh My Pi's global AGENTS.md rules file.",
    },
    BuiltinPromptTarget {
        key: "omo_native",
        display_name: "OmO Native",
        target_file: "~/.omo/agent/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to OmO's agent AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "hermes",
        display_name: "Hermes",
        target_file: "~/.hermes/SOUL.md",
        layer: "system",
        max_chars: None,
        note: "SOUL.md is Hermes' identity slot and is read when a session is created.",
    },
    BuiltinPromptTarget {
        key: "dsh",
        display_name: "DeepSeek Harness",
        target_file: "~/.dsh/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the DeepSeek Harness AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "zcode",
        display_name: "ZCode",
        target_file: "~/.zcode/AGENTS.md",
        layer: "rules",
        max_chars: None,
        note: "Written to ZCode's global AGENTS.md instruction file.",
    },
    BuiltinPromptTarget {
        key: "codebuddy",
        display_name: "CodeBuddy",
        target_file: "CODEBUDDY.md",
        layer: "rules",
        max_chars: None,
        note: "Written to the CODEBUDDY.md instruction file.",
    },
];

pub fn list_persona_prompt_targets(
    app: &tauri::AppHandle,
) -> Result<Vec<PersonaPromptTarget>, String> {
    let mut targets = BUILTIN_PROMPT_TARGETS
        .iter()
        .map(|target| PersonaPromptTarget {
            key: target.key.to_string(),
            display_name: target.display_name.to_string(),
            kind: "builtin".to_string(),
            target_file: target.target_file.to_string(),
            layer: target.layer.to_string(),
            max_chars: target.max_chars,
            note: target.note.to_string(),
        })
        .collect::<Vec<_>>();

    let manager = app.state::<PluginManagerState>();
    let discovery = agent_rt::discovery_for_manager(&manager)?;
    let enabled = agent_rt::store::load_agent_enabled_map(manager.db())?;
    for agent in discovery.agents {
        let is_enabled = enabled.get(&agent.id).copied().unwrap_or(true);
        if !is_enabled {
            continue;
        }
        if matches!(agent.source, agent_rt::AgentSource::Builtin)
            && !agent_rt::store::is_builtin_agent_installed(manager.db(), &agent.id)?
        {
            continue;
        }
        if !agent.capabilities.prompt {
            continue;
        }
        targets.push(PersonaPromptTarget {
            key: format!("agent:{}", agent.id),
            display_name: agent.name,
            kind: "agent".to_string(),
            target_file: String::new(),
            layer: "rules".to_string(),
            max_chars: None,
            note: "Managed by the plugin agent prompt presets.".to_string(),
        });
    }
    Ok(targets)
}

fn push_agent_prompt(
    app: &tauri::AppHandle,
    key: &str,
    target_name: &str,
    content: &str,
) -> Result<&'static str, String> {
    let agent_id = key
        .strip_prefix("agent:")
        .ok_or_else(|| format!("Unknown persona prompt target '{key}'"))?;
    let manager = app.state::<PluginManagerState>();
    let configs =
        agent_prompt::plugins_cli_prompt_configs_list(manager.clone(), agent_id.to_string())?;
    let existing_id = configs
        .iter()
        .find(|config| config.name == target_name)
        .map(|config| config.id.clone());
    let input = agent_prompt::AgentPromptConfigInput {
        id: existing_id.clone(),
        name: target_name.to_string(),
        content: content.to_string(),
        target_file: None,
    };
    let action = if existing_id.is_some() {
        "updated"
    } else {
        "created"
    };
    let saved = if existing_id.is_some() {
        agent_prompt::plugins_cli_prompt_config_update(
            manager.clone(),
            (*app).clone(),
            agent_id.to_string(),
            input,
        )?
    } else {
        agent_prompt::plugins_cli_prompt_config_create(
            manager.clone(),
            (*app).clone(),
            agent_id.to_string(),
            input,
        )?
    };
    agent_prompt::plugins_cli_prompt_config_apply(
        manager,
        (*app).clone(),
        agent_id.to_string(),
        saved.id,
    )?;
    Ok(action)
}

/// Grok appends the prompt file to its system prompt and silently truncates
/// above 9,600 characters. Truncate explicitly on a UTF-8 character boundary so
/// the limit is visible in the push result.
fn persona_push_content(target_key: &str, content: &str) -> (String, bool) {
    if target_key == "grok" && content.chars().count() > GROK_PROMPT_MAX_CHARS {
        (content.chars().take(GROK_PROMPT_MAX_CHARS).collect(), true)
    } else {
        (content.to_string(), false)
    }
}

pub async fn push_persona_to_clis(
    app: &tauri::AppHandle,
    persona_id: &str,
    cli_keys: &[String],
) -> Result<Vec<PersonaPushCliResult>, String> {
    let manager = app.state::<PluginManagerState>();
    let persona = get_persona(manager.db(), persona_id)?
        .ok_or_else(|| format!("Persona '{persona_id}' not found"))?;
    if persona.body.trim().is_empty() {
        return Err("Persona body cannot be empty".to_string());
    }
    // Fixed naming contract: the pushed preset is discoverable and updatable
    // across runs because every push reuses this exact name.
    let target_name = format!("Persona: {}", persona.name);
    let content = persona.body.clone();

    let available = list_persona_prompt_targets(app)?;
    let requested: Vec<String> = if cli_keys.is_empty() {
        available.iter().map(|target| target.key.clone()).collect()
    } else {
        cli_keys.to_vec()
    };

    // Every persona body we know about; a live prompt file whose content
    // already equals one of them was written by a previous persona push and is
    // not the user's original handwritten prompt.
    let persona_bodies: HashSet<String> = list_persona_records(manager.db())?
        .into_iter()
        .map(|record| record.body.trim().to_string())
        .filter(|body| !body.is_empty())
        .collect();

    macro_rules! push_native {
        ($list:path, $create:path, $update:path, $apply:path, $input:ty, $content:expr) => {
            async {
                let db_state = app.state::<SqliteDbState>();
                let handle = (*app).clone();
                let configs = $list(db_state.clone()).await?;
                let config_value = serde_json::to_value(&configs)
                    .map_err(|error| format!("Failed to serialize prompt presets: {error}"))?;
                let items = config_value.as_array();
                let has_db_preset = items.is_some_and(|items| {
                    items.iter().any(|item| {
                        item.get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| id != "__local__")
                    })
                });
                // Preserve a hand-written live prompt before it is replaced:
                // create a backup preset but do not apply it, so the user can
                // restore the original from the CLI prompt page at any time.
                let local_backup = if has_db_preset {
                    None
                } else {
                    items
                        .and_then(|items| {
                            items.iter().find(|item| {
                                item.get("id").and_then(Value::as_str) == Some("__local__")
                            })
                        })
                        .and_then(|item| {
                            let local_name = item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let local_content = item
                                .get("content")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .trim();
                            let already_persona = local_name.starts_with("Persona: ")
                                || local_name == ORIGINAL_LOCAL_BACKUP_NAME
                                || persona_bodies.contains(local_content);
                            (!local_content.is_empty() && !already_persona)
                                .then(|| local_content.to_string())
                        })
                };
                if let Some(local_content) = local_backup {
                    let backup_input_value = json!({
                        "id": Value::Null,
                        "name": ORIGINAL_LOCAL_BACKUP_NAME,
                        "content": local_content,
                    });
                    let backup_input: $input = serde_json::from_value(backup_input_value)
                        .map_err(|error| format!("Invalid prompt preset input: {error}"))?;
                    $create(db_state.clone(), handle.clone(), backup_input).await?;
                }
                let existing_id = items
                    .and_then(|items| {
                        items.iter().find(|item| {
                            item.get("name").and_then(Value::as_str)
                                == Some(target_name.as_str())
                        })
                    })
                    .and_then(|item| item.get("id").and_then(Value::as_str))
                    .map(str::to_string);
                let action = if existing_id.is_some() {
                    "updated"
                } else {
                    "created"
                };
                let input_value = json!({
                    "id": existing_id.clone(),
                    "name": target_name,
                    "content": $content,
                });
                let input: $input = serde_json::from_value(input_value)
                    .map_err(|error| format!("Invalid prompt preset input: {error}"))?;
                let saved = if existing_id.is_some() {
                    $update(db_state.clone(), handle.clone(), input).await?
                } else {
                    $create(db_state.clone(), handle.clone(), input).await?
                };
                let saved_value = serde_json::to_value(&saved)
                    .map_err(|error| format!("Failed to serialize prompt preset: {error}"))?;
                let config_id = saved_value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Prompt preset is missing an id".to_string())?
                    .to_string();
                $apply(db_state, handle, config_id).await?;
                Ok::<&'static str, String>(action)
            }
            .await
        };
    }

    let mut results = Vec::with_capacity(requested.len());
    for key in requested {
        let target = available.iter().find(|target| target.key == key);
        let display_name = target
            .map(|target| target.display_name.clone())
            .unwrap_or_else(|| key.clone());
        let (target_content, truncated) = persona_push_content(&key, &content);
        let outcome: Result<&'static str, String> = match key.as_str() {
            "claudecode" => push_native!(
                crate::coding::claude_code::commands::list_claude_prompt_configs,
                crate::coding::claude_code::commands::create_claude_prompt_config,
                crate::coding::claude_code::commands::update_claude_prompt_config,
                crate::coding::claude_code::commands::apply_claude_prompt_config,
                crate::coding::claude_code::types::ClaudePromptConfigInput,
                target_content.clone()
            ),
            "claudedesktop" => push_native!(
                crate::coding::claude_desktop::prompt::list_claude_desktop_prompt_configs,
                crate::coding::claude_desktop::prompt::create_claude_desktop_prompt_config,
                crate::coding::claude_desktop::prompt::update_claude_desktop_prompt_config,
                crate::coding::claude_desktop::prompt::apply_claude_desktop_prompt_config,
                crate::coding::claude_desktop::types::ClaudeDesktopPromptConfigInput,
                target_content.clone()
            ),
            "codex" => push_native!(
                crate::coding::codex::commands::list_codex_prompt_configs,
                crate::coding::codex::commands::create_codex_prompt_config,
                crate::coding::codex::commands::update_codex_prompt_config,
                crate::coding::codex::commands::apply_codex_prompt_config,
                crate::coding::codex::types::CodexPromptConfigInput,
                target_content.clone()
            ),
            "grok" => push_native!(
                crate::coding::grok::commands::list_grok_prompt_configs,
                crate::coding::grok::commands::create_grok_prompt_config,
                crate::coding::grok::commands::update_grok_prompt_config,
                crate::coding::grok::commands::apply_grok_prompt_config,
                crate::coding::grok::types::GrokPromptConfigInput,
                target_content.clone()
            ),
            "kimi" => push_native!(
                crate::coding::kimi::commands::list_kimi_prompt_configs,
                crate::coding::kimi::commands::create_kimi_prompt_config,
                crate::coding::kimi::commands::update_kimi_prompt_config,
                crate::coding::kimi::commands::apply_kimi_prompt_config,
                crate::coding::kimi::types::KimiPromptConfigInput,
                target_content.clone()
            ),
            "geminicli" => push_native!(
                crate::coding::gemini_cli::commands::list_gemini_cli_prompt_configs,
                crate::coding::gemini_cli::commands::create_gemini_cli_prompt_config,
                crate::coding::gemini_cli::commands::update_gemini_cli_prompt_config,
                crate::coding::gemini_cli::commands::apply_gemini_cli_prompt_config,
                crate::coding::gemini_cli::types::GeminiCliPromptConfigInput,
                target_content.clone()
            ),
            "opencode" => push_native!(
                crate::coding::open_code::commands::list_opencode_prompt_configs,
                crate::coding::open_code::commands::create_opencode_prompt_config,
                crate::coding::open_code::commands::update_opencode_prompt_config,
                crate::coding::open_code::commands::apply_opencode_prompt_config,
                crate::coding::open_code::types::OpenCodePromptConfigInput,
                target_content.clone()
            ),
            "pi" => push_native!(
                crate::coding::pi::commands::list_pi_prompt_configs,
                crate::coding::pi::commands::create_pi_prompt_config,
                crate::coding::pi::commands::update_pi_prompt_config,
                crate::coding::pi::commands::apply_pi_prompt_config,
                crate::coding::pi::types::PiPromptConfigInput,
                target_content.clone()
            ),
            "oh_my_pi" => push_native!(
                crate::coding::oh_my_pi::commands::list_omp_prompt_configs,
                crate::coding::oh_my_pi::commands::create_omp_prompt_config,
                crate::coding::oh_my_pi::commands::update_omp_prompt_config,
                crate::coding::oh_my_pi::commands::apply_omp_prompt_config,
                crate::coding::oh_my_pi::types::OmpPromptConfigInput,
                target_content.clone()
            ),
            "omo_native" => push_native!(
                crate::coding::omo_native::prompt::list_omo_native_prompt_configs,
                crate::coding::omo_native::prompt::create_omo_native_prompt_config,
                crate::coding::omo_native::prompt::update_omo_native_prompt_config,
                crate::coding::omo_native::prompt::apply_omo_native_prompt_config,
                crate::coding::omo_native::types::OmoNativePromptConfigInput,
                target_content.clone()
            ),
            "hermes" => push_native!(
                crate::coding::hermes::commands::list_hermes_prompt_configs,
                crate::coding::hermes::commands::create_hermes_prompt_config,
                crate::coding::hermes::commands::update_hermes_prompt_config,
                crate::coding::hermes::commands::apply_hermes_prompt_config,
                crate::coding::hermes::types::HermesPromptConfigInput,
                target_content.clone()
            ),
            "dsh" => push_native!(
                crate::coding::dsh::commands::list_dsh_prompt_configs,
                crate::coding::dsh::commands::create_dsh_prompt_config,
                crate::coding::dsh::commands::update_dsh_prompt_config,
                crate::coding::dsh::commands::apply_dsh_prompt_config,
                crate::coding::dsh::types::DshPromptConfigInput,
                target_content.clone()
            ),
            "zcode" => push_native!(
                crate::coding::zcode::commands::list_zcode_prompt_configs,
                crate::coding::zcode::commands::create_zcode_prompt_config,
                crate::coding::zcode::commands::update_zcode_prompt_config,
                crate::coding::zcode::commands::apply_zcode_prompt_config,
                crate::coding::zcode::types::ZcodePromptConfigInput,
                target_content.clone()
            ),
            "codebuddy" => push_native!(
                crate::coding::codebuddy::commands::list_codebuddy_prompt_configs,
                crate::coding::codebuddy::commands::create_codebuddy_prompt_config,
                crate::coding::codebuddy::commands::update_codebuddy_prompt_config,
                crate::coding::codebuddy::commands::apply_codebuddy_prompt_config,
                crate::coding::codebuddy::types::CodebuddyPromptConfigInput,
                target_content.clone()
            ),
            other if other.starts_with("agent:") => {
                push_agent_prompt(app, other, &target_name, &content)
            }
            other => Err(format!("Unknown persona prompt target '{other}'")),
        };

        results.push(match outcome {
            Ok(action) => {
                let mut message = if action == "created" {
                    "Created and applied".to_string()
                } else {
                    "Updated and applied".to_string()
                };
                if truncated {
                    message.push_str(" (truncated to 9600 chars for Grok limit)");
                }
                PersonaPushCliResult {
                    cli_key: key,
                    display_name,
                    success: true,
                    action: action.to_string(),
                    message,
                }
            }
            Err(error) => PersonaPushCliResult {
                cli_key: key,
                display_name,
                success: false,
                action: "failed".to_string(),
                message: error,
            },
        });
    }
    Ok(results)
}

// ---------------------------------------------------------------------------
// Gateway targets
// ---------------------------------------------------------------------------

fn is_gateway_takeover(state: GatewayCliTakeoverState) -> bool {
    matches!(
        state,
        GatewayCliTakeoverState::TakeoverApplied
            | GatewayCliTakeoverState::GatewayStopped
            | GatewayCliTakeoverState::OutdatedOrigin
            | GatewayCliTakeoverState::Drifted
            | GatewayCliTakeoverState::RestoreUnavailable
    )
}

fn is_agent_takeover(state: &AgentTakeoverState) -> bool {
    matches!(
        state,
        AgentTakeoverState::TakeoverApplied
            | AgentTakeoverState::GatewayStopped
            | AgentTakeoverState::OutdatedOrigin
            | AgentTakeoverState::Drifted
            | AgentTakeoverState::RestoreUnavailable
    )
}

const GATEWAY_CLI_TARGETS: &[(GatewayCliKey, &str)] = &[
    (GatewayCliKey::Claude, "Claude Code"),
    (GatewayCliKey::ClaudeDesktop, "Claude Desktop"),
    (GatewayCliKey::Codex, "Codex"),
    (GatewayCliKey::Grok, "Grok CLI"),
    (GatewayCliKey::Kimi, "Kimi"),
    (GatewayCliKey::Gemini, "Gemini CLI"),
    (GatewayCliKey::Antigravity, "Antigravity"),
    (GatewayCliKey::Workbuddy, "WorkBuddy Desktop"),
    (GatewayCliKey::Codebuddy, "CodeBuddy CLI"),
];

pub async fn list_persona_gateway_targets(
    app: &tauri::AppHandle,
) -> Result<Vec<PersonaGatewayTarget>, String> {
    let manager = app.state::<PluginManagerState>();
    let gateway_state = app.state::<ProxyGatewayState>();
    let status: ProxyGatewayStatus = {
        let gateway_manager = gateway_state
            .manager
            .lock()
            .map_err(|_| "Proxy gateway manager lock poisoned".to_string())?;
        gateway_manager.status()
    };
    let paths = ProxyGatewayPaths::new(manager.paths().app_data_dir().to_path_buf());

    let mut states: HashMap<GatewayCliKey, GatewayCliTakeoverState> =
        cli_proxy::cli_takeover_statuses(manager.db(), &paths, &status)
            .await
            .into_iter()
            .map(|entry| (entry.cli_key, entry.state))
            .collect();
    if !states.contains_key(&GatewayCliKey::Antigravity) {
        let antigravity = cli_proxy::cli_takeover_status(
            manager.db(),
            &paths,
            GatewayCliKey::Antigravity,
            &status,
        )
        .await;
        states.insert(GatewayCliKey::Antigravity, antigravity.state);
    }

    let mut targets = Vec::new();
    for (cli_key, display_name) in GATEWAY_CLI_TARGETS {
        let taken_over = states
            .get(cli_key)
            .copied()
            .map(is_gateway_takeover)
            .unwrap_or(false);
        targets.push(PersonaGatewayTarget {
            key: cli_key.as_str().to_string(),
            display_name: display_name.to_string(),
            kind: "cli".to_string(),
            taken_over,
        });
    }

    let discovery = agent_rt::discovery_for_manager(&manager)?;
    let enabled = agent_rt::store::load_agent_enabled_map(manager.db())?;
    for agent in discovery.agents {
        let is_enabled = enabled.get(&agent.id).copied().unwrap_or(true);
        if !is_enabled {
            continue;
        }
        if matches!(agent.source, agent_rt::AgentSource::Builtin)
            && !agent_rt::store::is_builtin_agent_installed(manager.db(), &agent.id)?
        {
            continue;
        }
        let agent_status = cli_proxy::agent::agent_status(
            &paths,
            &agent,
            status.running,
            status.base_url.as_deref(),
        );
        targets.push(PersonaGatewayTarget {
            key: format!("agent:{}", agent.id),
            display_name: agent.name,
            kind: "agent".to_string(),
            taken_over: is_agent_takeover(&agent_status.state),
        });
    }

    targets.push(PersonaGatewayTarget {
        key: "plugin:model-router".to_string(),
        display_name: "Model Router".to_string(),
        kind: "plugin".to_string(),
        taken_over: status.running,
    });

    for channel in custom_channels::list_custom_channel_views(manager.db())? {
        if !channel.enabled {
            continue;
        }
        targets.push(PersonaGatewayTarget {
            key: format!("plugin:{}", channel.id),
            display_name: channel.name,
            kind: "plugin".to_string(),
            taken_over: status.running,
        });
    }

    // Plugin providers served by the Bun host. Only the already-cached rows are
    // read: listing targets must never start a stopped plugin host.
    let mut plugin_keys: HashSet<String> = targets
        .iter()
        .filter(|target| target.key.starts_with("plugin:"))
        .map(|target| target.key.clone())
        .collect();
    for row in manager.gateway().cached_provider_rows() {
        let key = format!("plugin:{}", row.id);
        if !plugin_keys.insert(key.clone()) {
            continue;
        }
        targets.push(PersonaGatewayTarget {
            key,
            display_name: row.name,
            kind: "plugin_provider".to_string(),
            taken_over: status.running,
        });
    }
    // Installed and enabled plugins declare their provider ids statically, so
    // they are still visible before the host has cached a listing.
    for plugin in crate::plugins::store::list_installed_plugins(manager.db())? {
        if !plugin.enabled {
            continue;
        }
        for provider_id in &plugin.providers {
            let provider_id = provider_id.trim();
            if provider_id.is_empty() {
                continue;
            }
            let key = format!("plugin:{provider_id}");
            if !plugin_keys.insert(key.clone()) {
                continue;
            }
            targets.push(PersonaGatewayTarget {
                key,
                display_name: provider_id.to_string(),
                kind: "plugin_provider".to_string(),
                taken_over: status.running,
            });
        }
    }

    Ok(targets)
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn plugins_persona_list(
    manager: tauri::State<'_, PluginManagerState>,
) -> Result<Vec<PersonaRecord>, String> {
    list_personas(manager.db())
}

#[tauri::command]
pub fn plugins_persona_get(
    manager: tauri::State<'_, PluginManagerState>,
    id: String,
) -> Result<Option<PersonaRecord>, String> {
    get_persona(manager.db(), &id)
}

#[tauri::command]
pub async fn plugins_persona_upsert(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    input: PersonaRecord,
    allow_overwrite: Option<bool>,
) -> Result<PersonaRecord, String> {
    let saved = upsert_persona_with_options(manager.db(), input, allow_overwrite.unwrap_or(true))?;
    refresh_persona_runtime(&manager);
    let settings = get_persona_settings(manager.db())?;
    if settings.active_persona_id.as_deref() == Some(saved.id.as_str()) {
        sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
    }
    emit_persona_changed(&app);
    Ok(saved)
}

#[tauri::command]
pub async fn plugins_persona_delete(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    id: String,
) -> Result<(), String> {
    let previous_settings = get_persona_settings(manager.db())?;
    delete_persona(manager.db(), &id)?;
    refresh_persona_runtime(&manager);
    if previous_settings.active_persona_id.as_deref() == Some(id.as_str()) {
        // Deleting the active persona falls back to another one; mirror that
        // fallback into the synced CLI prompts.
        let settings = get_persona_settings(manager.db())?;
        sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
    }
    emit_persona_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn plugins_persona_reorder(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    ids: Vec<String>,
) -> Result<Vec<PersonaRecord>, String> {
    let personas = reorder_personas(manager.db(), &ids)?;
    refresh_persona_runtime(&manager);
    emit_persona_changed(&app);
    Ok(personas)
}

#[tauri::command]
pub fn plugins_persona_get_settings(
    manager: tauri::State<'_, PluginManagerState>,
) -> Result<PersonaSettings, String> {
    get_persona_settings(manager.db())
}

#[tauri::command]
pub async fn plugins_persona_save_settings(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    settings: Value,
) -> Result<PersonaSettings, String> {
    save_settings_and_sync(&app, &manager, settings).await
}

#[tauri::command]
pub fn plugins_persona_preview(
    manager: tauri::State<'_, PluginManagerState>,
    input: PersonaPreviewInput,
) -> Result<PersonaPreviewResult, String> {
    let protocol = AiProtocol::from_api_format(&input.protocol)
        .ok_or_else(|| format!("Unknown protocol '{}'", input.protocol))?;
    let persona_id = input
        .persona_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let explicit_body = input
        .body
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let persona = match (persona_id, explicit_body) {
        (Some(id), _) => get_persona(manager.db(), id)?
            .map(|record| record.body)
            .filter(|body| !body.trim().is_empty())
            .ok_or_else(|| format!("Persona '{id}' not found"))?,
        (None, Some(body)) => strip_frontmatter(body),
        (None, None) => return Err("A personaId or body is required for the preview".to_string()),
    };

    let settings = get_persona_settings(manager.db())?;
    let mode = input
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_mode)
        .unwrap_or_else(|| settings.default_mode.clone());
    let append_position = input
        .append_position
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(&settings.append_position)
        .to_string();

    build_persona_preview(
        protocol,
        &input.sample_body,
        &persona,
        &mode,
        &append_position,
    )
}

#[tauri::command]
pub fn plugins_persona_detect_agent_purge() -> Result<AgentPurgeDetection, String> {
    detect_agent_purge_personas()
}

#[tauri::command]
pub async fn plugins_persona_import(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    input: PersonaImportInput,
) -> Result<PersonaImportResult, String> {
    let overwrite = input.overwrite.unwrap_or(true);
    let result = match input.kind.trim().to_ascii_lowercase().as_str() {
        "markdown" => import_from_markdown(
            manager.db(),
            input.id,
            input.name,
            input.description,
            &input.raw_markdown,
            overwrite,
        )?,
        "local_dir" => import_from_local_dir(manager.db(), &input.dir_path, overwrite)?,
        "agent_purge" => {
            let detection = detect_agent_purge_personas()?;
            if !detection.exists {
                return Err(format!("未找到 agent-purge 人设目录: {}", detection.path));
            }
            import_from_local_dir_with_source(
                manager.db(),
                &detection.path,
                overwrite,
                PERSONA_SOURCE_AGENT_PURGE,
            )?
        }
        "github" => {
            import_from_github(
                manager.inner(),
                &input.source,
                overwrite,
                input.mirror.as_deref(),
                input.clear_mirror.unwrap_or(false),
            )
            .await?
        }
        other => return Err(format!("Unknown persona import kind '{other}'")),
    };

    refresh_persona_runtime(&manager);
    let settings = get_persona_settings(manager.db())?;
    if let Some(active_id) = settings.active_persona_id.as_deref() {
        let overwrote_active = result.imported.iter().any(|entry| entry.id == active_id);
        if overwrote_active {
            sync_active_persona_to_prompts_if_enabled(&app, &settings).await;
        }
    }
    emit_persona_changed(&app);
    Ok(result)
}

#[tauri::command]
pub async fn plugins_persona_list_gateway_targets(
    app: tauri::AppHandle,
) -> Result<Vec<PersonaGatewayTarget>, String> {
    list_persona_gateway_targets(&app).await
}

#[tauri::command]
pub fn plugins_persona_list_prompt_targets(
    app: tauri::AppHandle,
) -> Result<Vec<PersonaPromptTarget>, String> {
    list_persona_prompt_targets(&app)
}

#[tauri::command]
pub async fn plugins_persona_push_to_clis(
    app: tauri::AppHandle,
    persona_id: String,
    cli_keys: Vec<String>,
) -> Result<Vec<PersonaPushCliResult>, String> {
    push_persona_to_clis(&app, &persona_id, &cli_keys).await
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_persona(id: &str, name: &str, body: &str) -> PersonaRecord {
        PersonaRecord {
            id: id.to_string(),
            name: name.to_string(),
            body: body.to_string(),
            ..Default::default()
        }
    }

    fn rewrite_with_anthropic(body: &mut Value, mode: &str, position: &str) -> bool {
        rewrite_body_for_protocol(
            AiProtocol::AnthropicMessages,
            body,
            "PERSONA",
            mode,
            position,
        )
    }

    #[test]
    fn persona_ids_are_strictly_validated() {
        for valid in ["neutral", "A.b_c-9", "x", "0persona"] {
            assert!(
                validate_persona_id(valid).is_ok(),
                "{valid} should be valid"
            );
        }
        let too_long = "a".repeat(65);
        for invalid in [
            "",
            "..",
            "active",
            ".active",
            "-leading",
            "a..b",
            "bad space",
            too_long.as_str(),
        ] {
            assert!(
                validate_persona_id(invalid).is_err(),
                "{invalid} should be rejected"
            );
        }

        let db = SqliteDbState::in_memory_for_test().unwrap();
        assert!(upsert_persona(&db, sample_persona("active", "Reserved", "body")).is_err());
        assert!(upsert_persona(&db, sample_persona("bad..id", "Bad", "body")).is_err());
    }

    #[test]
    fn frontmatter_is_stripped_before_saving() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let saved = upsert_persona(
            &db,
            PersonaRecord {
                id: "alpha".to_string(),
                name: " Alpha ".to_string(),
                body: "---\nname: ignored\n---\n\n  Real body  \n".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(saved.name, "Alpha");
        assert_eq!(saved.body, "Real body");
        assert_eq!(saved.source, PERSONA_SOURCE_MANUAL);
        assert_eq!(strip_frontmatter("---\r\nid: x\r\n---\r\n Body "), "Body");
        assert_eq!(strip_frontmatter("plain body  "), "plain body");
    }

    #[test]
    fn an_empty_database_seeds_neutral_and_terse() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let personas = list_personas(&db).unwrap();
        assert_eq!(personas.len(), 2);
        assert_eq!(personas[0].id, "neutral");
        assert_eq!(personas[0].name, "中性模板");
        assert_eq!(personas[0].sort_order, Some(0));
        assert_eq!(personas[1].id, "terse");
        assert_eq!(personas[1].name, "极简");
        assert_eq!(personas[1].sort_order, Some(1));
        assert!(personas
            .iter()
            .all(|persona| persona.source == PERSONA_SOURCE_BUILTIN));

        let settings = get_persona_settings(&db).unwrap();
        assert!(!settings.enabled);
        assert_eq!(settings.active_persona_id.as_deref(), Some("neutral"));
        assert_eq!(settings.default_mode, "replace");
        assert_eq!(settings.append_position, "prepend");
        assert_eq!(settings.scope_mode, "all");
        assert!(settings.show_in_tray);
        assert_eq!(settings.github_mirror, "");
    }

    #[test]
    fn upsert_preserves_created_at_and_delete_repairs_settings() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        list_personas(&db).unwrap();

        let created = upsert_persona(
            &db,
            PersonaRecord {
                id: "alpha".to_string(),
                name: "Alpha".to_string(),
                body: "Alpha body".to_string(),
                sort_order: Some(9),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!created.created_at.is_empty());
        assert!(!created.updated_at.is_empty());

        let updated = upsert_persona(
            &db,
            PersonaRecord {
                id: "alpha".to_string(),
                name: "Alpha renamed".to_string(),
                body: "Alpha body v2".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(updated.created_at, created.created_at);
        assert_eq!(updated.sort_order, Some(9));

        upsert_persona(
            &db,
            PersonaRecord {
                id: "beta".to_string(),
                name: "Beta".to_string(),
                body: "Beta body".to_string(),
                sort_order: Some(-1),
                ..Default::default()
            },
        )
        .unwrap();
        let ordered = list_personas(&db).unwrap();
        let ids = ordered
            .iter()
            .map(|persona| persona.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["beta", "neutral", "terse", "alpha"]);

        save_persona_settings(
            &db,
            json!({
                "enabled": true,
                "activePersonaId": "beta",
                "overrides": {
                    "claude": { "personaId": "beta", "mode": "strict" },
                    "codex": { "mode": "append" }
                }
            }),
        )
        .unwrap();

        assert!(delete_persona(&db, "beta").unwrap());
        assert!(get_persona(&db, "beta").unwrap().is_none());
        let settings = get_persona_settings(&db).unwrap();
        assert_eq!(settings.active_persona_id.as_deref(), Some("neutral"));
        assert!(!settings.overrides.contains_key("claude"));
        assert!(settings.overrides.contains_key("codex"));
        assert!(!delete_persona(&db, "missing").unwrap());
    }

    #[test]
    fn markdown_frontmatter_supplies_identity_fields() {
        let parsed = parse_persona_markdown(
            "---\nid: My Persona\nname: \"Smart One\"\ndescription: 'A desc'\norder: 7\n---\nBody\n",
            "fallback",
        );
        assert_eq!(parsed.id, "my-persona");
        assert_eq!(parsed.name, "Smart One");
        assert_eq!(parsed.description, "A desc");
        assert_eq!(parsed.sort_order, Some(7));
        assert_eq!(parsed.body, "Body");

        let titled = parse_persona_markdown("---\ntitle: Titled\ndesc: D\n---\nhello", "file-name");
        assert_eq!(titled.id, "file-name");
        assert_eq!(titled.name, "Titled");
        assert_eq!(titled.description, "D");
        assert!(titled.sort_order.is_none());

        let reserved = parse_persona_markdown("---\nid: active\n---\nbody", "fallback-id");
        assert_eq!(reserved.id, "fallback-id");
    }

    #[test]
    fn frontmatter_keeps_harness_model_and_unknown_metadata() {
        let parsed = parse_persona_markdown(
            "---\nid: scout\nharness: [codex, \"claude*\"]\nmodel: gpt-5*\nvendor: acme\ntier: 2\n---\nBody",
            "fallback",
        );
        assert_eq!(parsed.harness, vec!["codex", "claude*"]);
        assert_eq!(parsed.model, vec!["gpt-5*"]);
        assert_eq!(
            parsed.extra_meta,
            Some(json!({ "vendor": "acme", "tier": 2 }))
        );

        let scalar = parse_persona_markdown(
            "---\nharness: codex\nmodel: [\"gpt-*\"]\n---\nBody",
            "fallback",
        );
        assert_eq!(scalar.harness, vec!["codex"]);
        assert_eq!(scalar.model, vec!["gpt-*"]);
        assert!(scalar.extra_meta.is_none());

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let result = import_from_markdown(
            &db,
            Some("scouted".to_string()),
            None,
            None,
            "---\nharness: [codex]\nmodel: gpt-5*\nvendor: acme\n---\nScout body",
            false,
        )
        .unwrap();
        assert_eq!(result.total, 1);
        let saved = get_persona(&db, "scouted").unwrap().unwrap();
        assert_eq!(saved.harness, vec!["codex"]);
        assert_eq!(saved.model, vec!["gpt-5*"]);
        assert_eq!(saved.extra_meta, Some(json!({ "vendor": "acme" })));
    }

    #[test]
    fn empty_persona_bodies_and_last_persona_deletion_are_rejected() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        list_personas(&db).unwrap();
        let error = upsert_persona(&db, sample_persona("blank", "Blank", "  \n ")).unwrap_err();
        assert!(error.contains("body cannot be empty"), "{error}");

        assert!(delete_persona(&db, "terse").unwrap());
        let error = delete_persona(&db, "neutral").unwrap_err();
        assert!(error.contains("last remaining persona"), "{error}");
        assert!(get_persona(&db, "neutral").unwrap().is_some());
    }

    #[test]
    fn overwrite_guard_rejects_existing_ids() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        list_personas(&db).unwrap();
        let duplicate = sample_persona("neutral", "Hijack", "Body");
        let error = upsert_persona_with_options(&db, duplicate.clone(), false).unwrap_err();
        assert!(error.contains("already exists"), "{error}");
        assert_eq!(
            get_persona(&db, "neutral").unwrap().unwrap().name,
            "中性模板"
        );

        let saved = upsert_persona_with_options(&db, duplicate, true).unwrap();
        assert_eq!(saved.name, "Hijack");
    }

    #[test]
    fn strip_identity_removes_self_identification_and_pi_docs() {
        assert_eq!(
            strip_identity("You are Claude Code.\nKeep this line\n你是 Gemini 助手\n你好"),
            "Keep this line\n你好"
        );
        assert_eq!(
            strip_identity("You are a helpful assistant."),
            "You are a helpful assistant."
        );

        let docs = "intro\n\n<docs>\nPi documentation (read only when the user asks about pi)\nmore\n</docs>\n\noutro";
        let stripped = strip_identity(docs);
        assert!(!stripped.contains("Pi documentation"));
        assert!(stripped.contains("intro"));
        assert!(stripped.contains("outro"));

        let bare = "intro\nPi documentation (read only when the user asks about pi) and following related cross-references.\ntail";
        assert_eq!(strip_identity(bare), "intro\n\ntail");
    }

    #[test]
    fn anthropic_rewrites_keep_non_text_blocks_and_cache_control() {
        let mut body = json!({
            "system": [
                { "type": "text", "text": "You are Claude Code.", "cache_control": { "type": "ephemeral" } },
                { "type": "image", "source": { "data": "x" } },
                { "type": "text", "text": "Host rule" }
            ],
            "model": "m",
            "stream": true,
            "tools": [{ "name": "t" }]
        });
        assert!(rewrite_with_anthropic(&mut body, "strict", "prepend"));
        let blocks = body["system"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["text"], "PERSONA");
        assert_eq!(blocks[0]["cache_control"]["type"], "ephemeral");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(body["model"], "m");
        assert_eq!(body["stream"], true);
        assert_eq!(body["tools"], json!([{ "name": "t" }]));

        let mut replace_body = json!({
            "system": [
                { "type": "text", "text": "You are Claude Code." },
                { "type": "image" },
                { "type": "text", "text": "Host rule" }
            ]
        });
        assert!(rewrite_with_anthropic(
            &mut replace_body,
            "replace",
            "prepend"
        ));
        let blocks = replace_body["system"].as_array().unwrap();
        assert_eq!(blocks[0]["text"], "PERSONA");
        assert_eq!(blocks[1]["text"], "");
        assert_eq!(blocks[2]["type"], "image");
        assert_eq!(blocks[3]["text"], "Host rule");

        let mut prepend_body = json!({ "system": "Host" });
        assert!(rewrite_with_anthropic(
            &mut prepend_body,
            "append",
            "prepend"
        ));
        assert_eq!(
            prepend_body["system"],
            json!([
                { "type": "text", "text": "PERSONA" },
                { "type": "text", "text": "Host" }
            ])
        );

        let mut append_body = json!({ "system": "Host" });
        assert!(rewrite_with_anthropic(&mut append_body, "append", "append"));
        assert_eq!(append_body["system"][1]["text"], "PERSONA");

        // `replace` ignores append_position: the persona always leads.
        let mut replace_with_append_position = json!({ "system": "Host" });
        assert!(rewrite_with_anthropic(
            &mut replace_with_append_position,
            "replace",
            "append"
        ));
        assert_eq!(replace_with_append_position["system"][0]["text"], "PERSONA");
        assert_eq!(replace_with_append_position["system"][1]["text"], "Host");

        // Strict copies cache_control from the first text block that has it,
        // not merely from the first text block.
        let mut later_cache_control = json!({
            "system": [
                { "type": "text", "text": "first" },
                { "type": "text", "text": "second", "cache_control": { "type": "ephemeral" } }
            ]
        });
        assert!(rewrite_with_anthropic(
            &mut later_cache_control,
            "strict",
            "prepend"
        ));
        assert_eq!(
            later_cache_control["system"][0]["cache_control"]["type"],
            "ephemeral"
        );
    }

    #[test]
    fn openai_chat_rewrites_preserve_the_first_system_role() {
        let mut strict_body = json!({
            "messages": [
                { "role": "system", "content": "You are Claude Code." },
                { "role": "developer", "content": "dev rule" },
                { "role": "user", "content": "hi" }
            ],
            "model": "m",
            "stream": true
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut strict_body,
            "PERSONA",
            "strict",
            "prepend"
        ));
        let messages = strict_body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "PERSONA");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(strict_body["model"], "m");

        let mut developer_body = json!({
            "messages": [
                { "role": "developer", "name": "codex", "content": "You are Codex." },
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "hi" }
            ]
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut developer_body,
            "PERSONA",
            "strict",
            "prepend"
        ));
        let messages = developer_body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "developer");
        assert_eq!(messages[0]["name"], "codex");
        assert_eq!(messages[0]["content"], "PERSONA");

        let mut replace_body = json!({
            "messages": [
                { "role": "system", "content": "You are Claude Code.\nKeep me." },
                { "role": "user", "content": "hi" }
            ]
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut replace_body,
            "PERSONA",
            "replace",
            "prepend"
        ));
        assert_eq!(
            replace_body["messages"][0]["content"],
            "PERSONA\n\nKeep me."
        );

        let mut append_body = json!({
            "messages": [{ "role": "system", "content": "Host" }]
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut append_body,
            "PERSONA",
            "append",
            "append"
        ));
        assert_eq!(append_body["messages"][0]["content"], "Host\n\nPERSONA");

        let mut no_system = json!({ "messages": [{ "role": "user", "content": "hi" }] });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut no_system,
            "PERSONA",
            "append",
            "append"
        ));
        assert_eq!(no_system["messages"][0]["role"], "system");
        assert_eq!(no_system["messages"][0]["content"], "PERSONA");
        assert_eq!(no_system["messages"][1]["role"], "user");
    }

    #[test]
    fn openai_responses_handles_instructions_and_input_systems() {
        let mut strict_body = json!({
            "instructions": "You are Codex.\nRule",
            "input": [{ "role": "user", "content": "hi" }],
            "model": "m",
            "stream": true
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiResponses,
            &mut strict_body,
            "PERSONA",
            "strict",
            "prepend"
        ));
        assert_eq!(strict_body["instructions"], "PERSONA");
        assert_eq!(strict_body["model"], "m");

        let mut replace_body = json!({ "instructions": "You are Codex.\nRule" });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiResponses,
            &mut replace_body,
            "PERSONA",
            "replace",
            "prepend"
        ));
        assert_eq!(replace_body["instructions"], "PERSONA\n\nRule");

        let mut append_body = json!({ "instructions": "Host" });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiResponses,
            &mut append_body,
            "PERSONA",
            "append",
            "append"
        ));
        assert_eq!(append_body["instructions"], "Host\n\nPERSONA");

        let mut input_body = json!({
            "input": [
                { "role": "developer", "content": "You are Codex." },
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "hi" }
            ]
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiResponses,
            &mut input_body,
            "PERSONA",
            "strict",
            "prepend"
        ));
        let items = input_body["input"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["role"], "developer");
        assert_eq!(items[0]["content"], "PERSONA");
        assert_eq!(items[1]["role"], "user");

        let mut empty_body = json!({
            "input": [{ "role": "user", "content": "hi" }]
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::OpenAiResponses,
            &mut empty_body,
            "PERSONA",
            "replace",
            "prepend"
        ));
        assert_eq!(empty_body["instructions"], "PERSONA");
        assert_eq!(empty_body["input"][0]["role"], "user");
    }

    #[test]
    fn gemini_rewrites_support_both_keys_and_keep_non_text_parts() {
        let mut camel_body = json!({
            "systemInstruction": {
                "role": "system",
                "parts": [
                    { "text": "You are Gemini." },
                    { "inlineData": { "mimeType": "text/plain" } }
                ]
            },
            "contents": []
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::GeminiNative,
            &mut camel_body,
            "PERSONA",
            "strict",
            "prepend"
        ));
        let parts = camel_body["systemInstruction"]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["text"], "PERSONA");
        assert!(parts[1].get("inlineData").is_some());
        assert_eq!(camel_body["systemInstruction"]["role"], "system");

        let mut snake_body = json!({
            "system_instruction": { "parts": [{ "text": "You are Gemini." }] }
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::GeminiNative,
            &mut snake_body,
            "PERSONA",
            "replace",
            "prepend"
        ));
        assert!(snake_body.get("systemInstruction").is_none());
        assert_eq!(
            snake_body["system_instruction"]["parts"][0]["text"],
            "PERSONA"
        );
        assert_eq!(snake_body["system_instruction"]["parts"][1]["text"], "");

        let mut append_body = json!({
            "systemInstruction": { "parts": [{ "text": "Host" }] }
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::GeminiNative,
            &mut append_body,
            "PERSONA",
            "append",
            "append"
        ));
        let parts = append_body["systemInstruction"]["parts"]
            .as_array()
            .unwrap();
        assert_eq!(parts[0]["text"], "Host");
        assert_eq!(parts[1]["text"], "PERSONA");

        // A null camelCase key must not shadow a real snake_case one.
        let mut null_camel = json!({
            "systemInstruction": null,
            "system_instruction": { "parts": [{ "text": "Host" }] }
        });
        assert!(rewrite_body_for_protocol(
            AiProtocol::GeminiNative,
            &mut null_camel,
            "PERSONA",
            "strict",
            "prepend"
        ));
        assert!(null_camel["systemInstruction"].is_null());
        assert_eq!(
            null_camel["system_instruction"]["parts"][0]["text"],
            "PERSONA"
        );
    }

    #[test]
    fn rewrites_reject_non_objects_empty_personas_and_off() {
        let mut array_body = json!([{ "role": "user" }]);
        assert!(!rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut array_body,
            "PERSONA",
            "replace",
            "prepend"
        ));
        let mut body = json!({ "messages": [] });
        assert!(!rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut body,
            "   ",
            "replace",
            "prepend"
        ));
        assert!(!rewrite_body_for_protocol(
            AiProtocol::OpenAiChat,
            &mut body,
            "PERSONA",
            "off",
            "prepend"
        ));
    }

    #[test]
    fn runtime_respects_scope_overrides_and_subagents() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        list_personas(&db).unwrap();
        upsert_persona(&db, sample_persona("alt", "Alt", "ALT BODY")).unwrap();
        let runtime = PersonaRuntime::new();

        save_persona_settings(
            &db,
            json!({
                "enabled": true,
                "activePersonaId": "neutral",
                "scopeMode": "include",
                "scopeTargets": ["claude"]
            }),
        )
        .unwrap();
        runtime.refresh(&db).unwrap();
        let raw =
            br#"{"messages":[{"role":"system","content":"Host"},{"role":"user","content":"hi"}]}"#;
        assert!(runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .is_some());
        assert!(runtime
            .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "", raw)
            .is_none());

        save_persona_settings(
            &db,
            json!({ "scopeMode": "exclude", "scopeTargets": ["codex"] }),
        )
        .unwrap();
        runtime.refresh(&db).unwrap();
        assert!(runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .is_some());
        assert!(runtime
            .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "", raw)
            .is_none());

        save_persona_settings(
            &db,
            json!({
                "scopeMode": "all",
                "skipSubagents": true,
                "overrides": {
                    "claude": { "personaId": "alt", "mode": "strict" },
                    "codex": { "mode": "off" }
                }
            }),
        )
        .unwrap();
        runtime.refresh(&db).unwrap();
        let result = runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .unwrap();
        assert_eq!(result.persona_id, "alt");
        assert_eq!(result.mode, "strict");
        let rewritten: Value = serde_json::from_slice(&result.body).unwrap();
        assert_eq!(rewritten["messages"][0]["content"], "ALT BODY");
        assert!(runtime
            .apply_gateway_persona_rewrite("claude", true, AiProtocol::OpenAiChat, "", raw)
            .is_none());
        assert!(runtime
            .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "", raw)
            .is_none());
    }

    #[test]
    fn runtime_short_circuits_disabled_off_and_bad_json() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let runtime = PersonaRuntime::new();
        runtime.refresh(&db).unwrap();
        let raw = br#"{"messages":[{"role":"user","content":"hi"}]}"#;
        assert!(runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .is_none());

        save_persona_settings(&db, json!({ "enabled": true })).unwrap();
        runtime.refresh(&db).unwrap();
        let result = runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .unwrap();
        assert_eq!(result.persona_name, "中性模板");

        save_persona_settings(&db, json!({ "defaultMode": "off" })).unwrap();
        runtime.refresh(&db).unwrap();
        assert!(runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", raw)
            .is_none());

        save_persona_settings(&db, json!({ "defaultMode": "replace" })).unwrap();
        runtime.refresh(&db).unwrap();
        assert!(runtime
            .apply_gateway_persona_rewrite(
                "claude",
                false,
                AiProtocol::OpenAiChat,
                "",
                b"{not json"
            )
            .is_none());
        assert!(runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "", b"[1,2,3]")
            .is_none());
    }

    #[test]
    fn runtime_auto_matches_explicit_harness_and_model_metadata() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        list_personas(&db).unwrap();
        for (id, harness, model) in [
            ("codex-persona", vec!["codex"], vec![]),
            ("gpt-persona", vec![], vec!["GPT-5*"]),
            ("combo-persona", vec!["code*"], vec!["gpt-5*"]),
            ("wildcard-persona", vec!["*"], vec![]),
        ] {
            upsert_persona(
                &db,
                PersonaRecord {
                    id: id.to_string(),
                    name: id.to_string(),
                    body: format!("{id} body"),
                    harness: harness.into_iter().map(str::to_string).collect(),
                    model: model.into_iter().map(str::to_string).collect(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        save_persona_settings(
            &db,
            json!({
                "enabled": true,
                "activePersonaId": "neutral",
                "defaultMode": "strict",
            }),
        )
        .unwrap();
        let runtime = PersonaRuntime::new();
        runtime.refresh(&db).unwrap();
        let raw = br#"{"messages":[{"role":"user","content":"hi"}]}"#;

        // Explicit model outranks explicit harness, and both outrank nothing.
        let result = runtime
            .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "gpt-5.1", raw)
            .unwrap();
        assert_eq!(result.persona_id, "combo-persona");

        let result = runtime
            .apply_gateway_persona_rewrite("claude", false, AiProtocol::OpenAiChat, "gpt-5.1", raw)
            .unwrap();
        assert_eq!(result.persona_id, "gpt-persona");

        // The wildcard-only persona scores 0 and never displaces `active`.
        let result = runtime
            .apply_gateway_persona_rewrite(
                "claude",
                false,
                AiProtocol::OpenAiChat,
                "claude-sonnet",
                raw,
            )
            .unwrap();
        assert_eq!(result.persona_id, "neutral");

        // A per-target override still wins over automatic matching.
        save_persona_settings(
            &db,
            json!({ "overrides": { "codex": { "personaId": "terse" } } }),
        )
        .unwrap();
        runtime.refresh(&db).unwrap();
        let result = runtime
            .apply_gateway_persona_rewrite("codex", false, AiProtocol::OpenAiChat, "gpt-5.1", raw)
            .unwrap();
        assert_eq!(result.persona_id, "terse");
    }

    #[test]
    fn grok_push_content_is_truncated_on_character_boundaries() {
        let long = "汉".repeat(GROK_PROMPT_MAX_CHARS + 1);
        let (content, truncated) = persona_push_content("grok", &long);
        assert!(truncated);
        assert_eq!(content.chars().count(), GROK_PROMPT_MAX_CHARS);
        assert_eq!(content, "汉".repeat(GROK_PROMPT_MAX_CHARS));

        let (content, truncated) = persona_push_content("codex", &long);
        assert!(!truncated);
        assert_eq!(content.chars().count(), GROK_PROMPT_MAX_CHARS + 1);

        let (content, truncated) = persona_push_content("grok", "short");
        assert!(!truncated);
        assert_eq!(content, "short");
    }

    #[test]
    fn builtin_prompt_targets_disclose_file_layer_and_limits() {
        let grok = BUILTIN_PROMPT_TARGETS
            .iter()
            .find(|target| target.key == "grok")
            .expect("grok target");
        assert_eq!(grok.target_file, "~/.grok/AGENTS.md");
        assert_eq!(grok.layer, "rules");
        assert_eq!(grok.max_chars, Some(GROK_PROMPT_MAX_CHARS));

        let claude = BUILTIN_PROMPT_TARGETS
            .iter()
            .find(|target| target.key == "claudecode")
            .expect("claude target");
        assert_eq!(claude.target_file, "~/.claude/CLAUDE.md");
        assert_eq!(claude.layer, "user_context");

        let hermes = BUILTIN_PROMPT_TARGETS
            .iter()
            .find(|target| target.key == "hermes")
            .expect("hermes target");
        assert_eq!(hermes.target_file, "~/.hermes/SOUL.md");
        assert_eq!(hermes.layer, "system");

        assert!(BUILTIN_PROMPT_TARGETS
            .iter()
            .all(|target| !target.note.trim().is_empty()));
    }

    #[test]
    fn preview_reports_before_after_and_character_counts() {
        let sample = json!({
            "system": "You are Claude Code.",
            "model": "m"
        });
        let preview = build_persona_preview(
            AiProtocol::AnthropicMessages,
            &sample,
            "PERSONA",
            "replace",
            "prepend",
        )
        .unwrap();
        assert!(preview.changed);
        assert_eq!(preview.before_body, sample);
        assert_ne!(preview.after_body, sample);
        assert_eq!(preview.after_body["system"][0]["text"], "PERSONA");
        assert_eq!(
            preview.before_chars,
            serde_json::to_string(&preview.before_body)
                .unwrap()
                .chars()
                .count()
        );
        assert_eq!(
            preview.after_chars,
            serde_json::to_string(&preview.after_body)
                .unwrap()
                .chars()
                .count()
        );
    }

    #[test]
    fn settings_merge_supports_partial_updates_and_github_mirror() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let saved = save_persona_settings(&db, json!({ "enabled": true })).unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.active_persona_id.as_deref(), Some("neutral"));

        let saved =
            save_persona_settings(&db, json!({ "githubMirror": "  https://gh-proxy.com  " }))
                .unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.github_mirror, "https://gh-proxy.com");

        assert!(save_persona_settings(&db, json!({ "defaultMode": "weird" })).is_err());
        assert!(save_persona_settings(&db, json!({ "appendPosition": "middle" })).is_err());
        assert!(save_persona_settings(&db, json!({ "scopeMode": "some" })).is_err());
        assert!(save_persona_settings(&db, json!({ "activePersonaId": "missing" })).is_err());
        assert!(save_persona_settings(
            &db,
            json!({ "overrides": { "claude": { "mode": "weird" } } })
        )
        .is_err());
    }

    #[test]
    fn persona_settings_apply_target_defaults_to_gateway_only() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let settings = get_persona_settings(&db).unwrap();
        assert_eq!(settings.apply_target, PERSONA_APPLY_TARGET_GATEWAY_ONLY);
        assert!(settings.sync_prompt_clis.is_empty());

        // Old stored records without the new keys keep the safe default.
        let legacy: PersonaSettings = serde_json::from_value(json!({
            "enabled": true,
            "activePersonaId": "neutral",
        }))
        .unwrap();
        assert_eq!(legacy.apply_target, PERSONA_APPLY_TARGET_GATEWAY_ONLY);
        assert!(legacy.sync_prompt_clis.is_empty());
    }

    #[test]
    fn persona_settings_apply_target_validates_and_persists() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let saved = save_persona_settings(
            &db,
            json!({
                "applyTarget": " gateway_and_prompts ",
                "syncPromptClis": [" codex ", "kimi", "codex", "", "  "],
            }),
        )
        .unwrap();
        assert_eq!(saved.apply_target, PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS);
        assert_eq!(
            saved.sync_prompt_clis,
            vec!["codex".to_string(), "kimi".to_string()]
        );

        // A partial update of an unrelated field keeps both new values.
        let saved = save_persona_settings(&db, json!({ "enabled": true })).unwrap();
        assert_eq!(saved.apply_target, PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS);
        assert_eq!(
            saved.sync_prompt_clis,
            vec!["codex".to_string(), "kimi".to_string()]
        );

        // An empty array clears the list without changing the target.
        let saved = save_persona_settings(&db, json!({ "syncPromptClis": [] })).unwrap();
        assert_eq!(saved.apply_target, PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS);
        assert!(saved.sync_prompt_clis.is_empty());

        assert!(save_persona_settings(&db, json!({ "applyTarget": "everywhere" })).is_err());
        assert!(save_persona_settings(&db, json!({ "applyTarget": 1 })).is_err());
        assert!(save_persona_settings(&db, json!({ "syncPromptClis": "codex" })).is_err());
        assert!(save_persona_settings(&db, json!({ "syncPromptClis": ["codex", 1] })).is_err());
        // A rejected update must not alter what was already stored.
        let stored = get_persona_settings(&db).unwrap();
        assert_eq!(
            stored.apply_target,
            PERSONA_APPLY_TARGET_GATEWAY_AND_PROMPTS
        );
    }

    #[test]
    fn local_directory_import_ignores_docs_and_honours_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("readme.md"), "# Readme").unwrap();
        std::fs::write(
            dir.path().join("alpha.md"),
            "---\nid: alpha\nname: Alpha\ndescription: first\norder: 3\n---\nAlpha body",
        )
        .unwrap();
        std::fs::write(dir.path().join("empty.md"), "---\nname: Empty\n---\n   ").unwrap();
        std::fs::write(dir.path().join("beta.markdown"), "Beta body").unwrap();
        std::fs::write(dir.path().join(".secret.md"), "Hidden body").unwrap();

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let first = import_from_local_dir(&db, &dir.path().to_string_lossy(), false).unwrap();
        assert_eq!(first.total, 2);
        assert!(first.imported.iter().any(|entry| entry.id == "alpha"));
        assert!(first.imported.iter().any(|entry| entry.id == "beta"));
        assert!(first
            .skipped
            .iter()
            .any(|skip| skip.file.as_deref() == Some("readme.md")));
        assert!(first
            .skipped
            .iter()
            .any(|skip| skip.file.as_deref() == Some("empty.md")));
        assert_eq!(first.errors.len(), 0);

        let alpha = get_persona(&db, "alpha").unwrap().unwrap();
        assert_eq!(alpha.description, "first");
        assert_eq!(alpha.sort_order, Some(3));
        assert_eq!(alpha.source, PERSONA_SOURCE_FILE);

        let second = import_from_local_dir(&db, &dir.path().to_string_lossy(), false).unwrap();
        assert_eq!(second.total, 0);
        assert!(second
            .skipped
            .iter()
            .any(|skip| skip.reason.contains("已存在")));

        let overwritten = import_from_local_dir(&db, &dir.path().to_string_lossy(), true).unwrap();
        assert_eq!(overwritten.total, 2);
        assert!(overwritten
            .imported
            .iter()
            .all(|entry| entry.action == "updated"));
    }

    #[test]
    fn agent_purge_detection_and_import_use_the_personas_directory() {
        let root = tempfile::tempdir().unwrap();
        let personas_dir = root.path().join(".agent-purge").join("personas");
        std::fs::create_dir_all(&personas_dir).unwrap();
        std::fs::write(personas_dir.join("one.md"), "One body").unwrap();
        std::fs::write(personas_dir.join("two.markdown"), "Two body").unwrap();

        let detection = detect_personas_dir(&personas_dir);
        assert!(detection.exists);
        assert_eq!(detection.count, 2);

        let absolute = root.path().join("external-home");
        assert_eq!(
            resolve_agent_purge_home(Some(&absolute.to_string_lossy()), None, root.path()).unwrap(),
            absolute
        );
        assert_eq!(
            resolve_agent_purge_home(Some("relative-home"), None, root.path()).unwrap(),
            root.path().join("relative-home")
        );
        assert_eq!(
            resolve_agent_purge_home(None, Some(root.path().to_path_buf()), root.path()).unwrap(),
            root.path().join(".agent-purge")
        );

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let result = import_from_local_dir_with_source(
            &db,
            &personas_dir.to_string_lossy(),
            true,
            PERSONA_SOURCE_AGENT_PURGE,
        )
        .unwrap();
        assert_eq!(result.total, 2);
        assert_eq!(
            get_persona(&db, "one").unwrap().unwrap().source,
            PERSONA_SOURCE_AGENT_PURGE
        );
    }

    #[test]
    fn markdown_import_overrides_parsed_fields_and_skips_existing() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let first = import_from_markdown(
            &db,
            Some("manual-one".to_string()),
            Some("Manual Name".to_string()),
            Some("Manual description".to_string()),
            "# Body",
            false,
        )
        .unwrap();
        assert_eq!(first.total, 1);
        assert_eq!(first.imported[0].id, "manual-one");
        assert_eq!(first.imported[0].action, "created");

        let saved = get_persona(&db, "manual-one").unwrap().unwrap();
        assert_eq!(saved.name, "Manual Name");
        assert_eq!(saved.description, "Manual description");
        assert_eq!(saved.source, PERSONA_SOURCE_MANUAL);
        assert_eq!(saved.body, "# Body");

        let second = import_from_markdown(
            &db,
            Some("manual-one".to_string()),
            None,
            None,
            "# Changed",
            false,
        )
        .unwrap();
        assert_eq!(second.total, 0);
        assert!(second.skipped[0].reason.contains("已存在"));

        let overwritten = import_from_markdown(
            &db,
            Some("manual-one".to_string()),
            None,
            None,
            "# Changed",
            true,
        )
        .unwrap();
        assert_eq!(overwritten.total, 1);
        assert_eq!(overwritten.imported[0].action, "updated");
        assert_eq!(
            get_persona(&db, "manual-one").unwrap().unwrap().body,
            "# Changed"
        );
    }

    #[test]
    fn github_sources_and_mirror_priority_are_resolved() {
        let default_source = parse_github_source("").unwrap();
        assert_eq!(default_source.owner, "ZiChuanLan");
        assert_eq!(default_source.repo, "some-magic");
        assert_eq!(default_source.git_ref, "main");

        let shorthand = parse_github_source("owner/repo/sub/dir").unwrap();
        assert_eq!(shorthand.owner, "owner");
        assert_eq!(shorthand.repo, "repo");
        assert_eq!(shorthand.subpath, "sub/dir");

        let with_ref = parse_github_source("owner/repo@dev").unwrap();
        assert_eq!(with_ref.git_ref, "dev");

        let url_source =
            parse_github_source("https://github.com/owner/repo/tree/dev/path").unwrap();
        assert_eq!(url_source.owner, "owner");
        assert_eq!(url_source.repo, "repo");
        assert_eq!(url_source.git_ref, "dev");
        assert_eq!(url_source.subpath, "path");

        let mirrored =
            parse_github_source("https://gh-proxy.com/https://github.com/owner/repo").unwrap();
        assert_eq!(mirrored.mirror, "https://gh-proxy.com");
        assert_eq!(mirrored.owner, "owner");
        assert_eq!(mirrored.repo, "repo");

        // An empty explicit value is "not specified": the embedded mirror wins.
        assert_eq!(
            resolve_github_mirror(Some(""), "https://m1", "https://m2").unwrap(),
            "https://m1"
        );
        assert_eq!(
            resolve_github_mirror(Some("   "), "", "https://m2").unwrap(),
            "https://m2"
        );
        assert_eq!(
            resolve_github_mirror(None, "https://m1", "https://m2").unwrap(),
            "https://m1"
        );
        assert_eq!(
            resolve_github_mirror(None, "", "https://m2").unwrap(),
            "https://m2"
        );
        assert_eq!(
            resolve_github_mirror(Some("https://m3/"), "https://m1", "https://m2").unwrap(),
            "https://m3"
        );

        assert_eq!(
            apply_github_mirror("https://api.github.com/x", "https://gh-proxy.com"),
            "https://gh-proxy.com/https://api.github.com/x"
        );
        assert_eq!(
            apply_github_mirror("https://api.github.com/x", "https://gh-proxy.com/?url="),
            "https://gh-proxy.com/?url=https%3A%2F%2Fapi.github.com%2Fx"
        );
        assert_eq!(
            apply_github_mirror(
                "https://api.github.com/x",
                "https://mirror.example/{encodedUrl}"
            ),
            "https://mirror.example/https%3A%2F%2Fapi.github.com%2Fx"
        );
    }

    #[test]
    fn import_mirror_handles_empty_values_and_explicit_clears() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        persist_github_mirror(&db, "https://stored").unwrap();

        // `Some("")` must not clobber a mirror embedded in the source URL.
        assert_eq!(
            prepare_import_mirror(&db, Some(""), false, "https://embedded").unwrap(),
            "https://embedded"
        );
        assert_eq!(
            get_persona_settings(&db).unwrap().github_mirror,
            "https://stored"
        );

        // `clear_mirror` drops the stored value; an embedded source mirror is
        // used for this import but is not persisted.
        assert_eq!(
            prepare_import_mirror(&db, None, true, "https://embedded").unwrap(),
            "https://embedded"
        );
        assert_eq!(get_persona_settings(&db).unwrap().github_mirror, "");

        // A non-empty explicit mirror is persisted.
        assert_eq!(
            prepare_import_mirror(&db, Some("https://explicit/"), false, "https://embedded")
                .unwrap(),
            "https://explicit"
        );
        assert_eq!(
            get_persona_settings(&db).unwrap().github_mirror,
            "https://explicit"
        );
    }
}
