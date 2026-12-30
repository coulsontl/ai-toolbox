//! Persistence for plugin CLI agent state.
//!
//! Agent providers reuse the consolidated `cli_provider` table with the
//! dynamic scope `agent:<id>`; config presets would use `cli_config` the same
//! way. That keeps the database schema unchanged (no migration) while every
//! existing helper still enforces the scope through SQL.
//!
//! Enablement lives in `plugin_entity` under the `agent_cli` kind. A missing
//! `enabled` field means "enabled": installing a marketplace agent should not
//! require a second opt-in click. Built-in agents additionally carry an
//! `installed` flag that is false until the user installs them from the market.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::coding::preset_models;

use crate::coding::proxy_gateway::paths::ProxyGatewayPaths;
use crate::db::helpers::{
    db_count, db_create, db_delete, db_delete_all, db_get, db_list, db_patch_fields, db_put,
    db_transaction, db_update_applied_status,
};
use crate::db::schema::{
    Cli, CliConfigKind, DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind,
    ScopedTable, TableScope,
};
use crate::db::SqliteDbState;

use super::AgentManifest;

/// `cli_provider` scope table for one provider scope. Agent scopes always keep
/// the `agent:` prefix (`agent:<id>` by default, or a shared
/// `storage.providerScope`), so a provider scope is directly usable here.
pub fn provider_table_for_scope(scope: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliProvider(Cli::Claude).name(),
        TableScope::dynamic_cli(scope.to_string()),
    )
}

fn agent_state_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::AgentCli)
}

pub fn agent_cli_key(agent_id: &str) -> String {
    format!("agent:{agent_id}")
}

/// Wire protocol spoken by an agent provider's upstream. Kept as a short
/// snake_case string in the JSON record so the frontend can switch on it.
pub const DEFAULT_AGENT_API_FORMAT: &str = "openai_chat";

pub(crate) fn normalize_api_format(raw: &str) -> Result<String, String> {
    let normalized = raw.trim().to_ascii_lowercase().replace(['/', '-'], "_");
    if normalized.is_empty() {
        return Ok(DEFAULT_AGENT_API_FORMAT.to_string());
    }
    match normalized.as_str() {
        "openai_chat" | "chat" | "chat_completions" => Ok("openai_chat".to_string()),
        "openai_responses" | "responses" => Ok("openai_responses".to_string()),
        "anthropic" | "anthropic_messages" | "claude" => Ok("anthropic".to_string()),
        "gemini" | "gemini_native" => Ok("gemini".to_string()),
        other => Err(format!("Unsupported API format: {other}")),
    }
}

/// Legal reasoning effort levels for agent models, in their fixed display and
/// normalization order. Agent gateway catalogs only expose these five tiers.
pub const AGENT_REASONING_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Normalize a set of effort names to [`AGENT_REASONING_EFFORT_LEVELS`]:
/// trim, lowercase, drop unknown values, deduplicate, and return in the fixed
/// order.
pub fn normalize_reasoning_efforts<I, S>(efforts: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut present = [false; AGENT_REASONING_EFFORT_LEVELS.len()];
    for effort in efforts {
        let normalized = effort.as_ref().trim().to_ascii_lowercase();
        if let Some(index) = AGENT_REASONING_EFFORT_LEVELS
            .iter()
            .position(|level| *level == normalized)
        {
            present[index] = true;
        }
    }
    AGENT_REASONING_EFFORT_LEVELS
        .iter()
        .enumerate()
        .filter(|(index, _)| present[*index])
        .map(|(_, level)| (*level).to_string())
        .collect()
}

/// Normalize a default effort against the legal levels and the model's
/// effective effort list. An empty value, an unknown level, or a level not
/// present in a non-empty effort list resolves to `None`.
pub fn normalize_default_effort(
    raw_default_effort: Option<&str>,
    normalized_reasoning_efforts: &[String],
) -> Option<String> {
    let normalized = raw_default_effort?.trim().to_ascii_lowercase();
    if !AGENT_REASONING_EFFORT_LEVELS.contains(&normalized.as_str()) {
        return None;
    }
    if !normalized_reasoning_efforts.is_empty()
        && !normalized_reasoning_efforts
            .iter()
            .any(|effort| effort == &normalized)
    {
        return None;
    }
    Some(normalized)
}

/// Normalize one model's thinking fields. A non-empty effort list implies
/// thinking support; thinking-off models always clear both efforts and default.
pub fn normalize_model_thinking<I, S>(
    supports_thinking: bool,
    reasoning_efforts: I,
    default_effort: Option<&str>,
) -> (bool, Vec<String>, Option<String>)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let efforts = normalize_reasoning_efforts(reasoning_efforts);
    let supports_thinking = supports_thinking || !efforts.is_empty();
    if !supports_thinking {
        return (false, Vec::new(), None);
    }
    let default_effort = normalize_default_effort(default_effort, &efforts);
    (true, efforts, default_effort)
}

/// Normalize a stored model record in place using
/// [`normalize_model_thinking`].
pub fn normalize_agent_model_record(model: &mut AgentModelRecord) {
    let (supports_thinking, reasoning_efforts, default_effort) = normalize_model_thinking(
        model.supports_thinking,
        model.reasoning_efforts.iter(),
        model.default_effort.as_deref(),
    );
    model.supports_thinking = supports_thinking;
    model.reasoning_efforts = reasoning_efforts;
    model.default_effort = default_effort;
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentModelRecord {
    pub id: String,
    pub name: String,
    pub max_context_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_images: bool,
    pub supports_thinking: bool,
    /// Legal reasoning effort levels (`low|medium|high|xhigh|max`) the model
    /// accepts. Older records deserialize as empty (no variant routing).
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    /// Preferred effort level, validated against `reasoning_efforts`.
    #[serde(default)]
    pub default_effort: Option<String>,
    /// Agent-owned model metadata, passed through untouched. Gateway routing
    /// never reads it; it exists so plugins can persist display/limits data
    /// that later UI iterations understand.
    pub extra: Option<Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentProviderRecord {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    /// Wire protocol used to reach the upstream: `openai_chat`,
    /// `openai_responses`, `anthropic`, or `gemini`.
    #[serde(default = "default_api_format")]
    pub api_format: String,
    pub default_model: String,
    pub models: Vec<AgentModelRecord>,
    /// Free-form user note; display only, never used for routing.
    pub notes: String,
    pub is_applied: bool,
    pub is_disabled: bool,
    pub sort_index: i64,
    /// Set when this row was created from a Magpie plugin provider, so the
    /// plugin center can refresh its model list in place.
    #[serde(default)]
    pub plugin_provider_id: Option<String>,
    /// Record lifecycle timestamps (RFC3339). Create writes both; update keeps
    /// `created_at` and refreshes `updated_at`.
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Optional gateway metadata (custom headers, model rewrites, cost
    /// multipliers, …) parsed by `runtime/providers.rs` exactly like a native
    /// CLI provider's `data.meta`.
    #[serde(default)]
    pub meta: Option<Value>,
}

// ---- Tauri DTOs (camelCase) -------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentModelDto {
    pub id: String,
    pub name: String,
    pub max_context_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_images: bool,
    pub supports_thinking: bool,
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
    #[serde(default)]
    pub extra: Option<Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentProviderDto {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    pub api_format: String,
    pub default_model: String,
    pub models: Vec<AgentModelDto>,
    pub notes: String,
    pub is_applied: bool,
    pub is_disabled: bool,
    pub sort_index: i64,
    pub plugin_provider_id: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub meta: Option<Value>,
}

impl From<&AgentProviderRecord> for AgentProviderDto {
    fn from(record: &AgentProviderRecord) -> Self {
        Self {
            id: record.id.clone(),
            name: record.name.clone(),
            base_url: record.base_url.clone(),
            api_key: record.api_key.clone(),
            api_format: record.api_format.clone(),
            default_model: record.default_model.clone(),
            models: record
                .models
                .iter()
                .map(|model| AgentModelDto {
                    id: model.id.clone(),
                    name: model.name.clone(),
                    max_context_tokens: model.max_context_tokens,
                    max_output_tokens: model.max_output_tokens,
                    supports_images: model.supports_images,
                    supports_thinking: model.supports_thinking,
                    reasoning_efforts: model.reasoning_efforts.clone(),
                    default_effort: model.default_effort.clone(),
                    extra: model.extra.clone(),
                })
                .collect(),
            notes: record.notes.clone(),
            is_applied: record.is_applied,
            is_disabled: record.is_disabled,
            sort_index: record.sort_index,
            plugin_provider_id: record.plugin_provider_id.clone(),
            created_at: record.created_at.clone(),
            updated_at: record.updated_at.clone(),
            meta: record.meta.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentProviderInput {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    /// Empty means `openai_chat`, so payloads from older builds stay valid.
    pub api_format: String,
    pub default_model: String,
    pub models: Vec<AgentModelDto>,
    /// `None` keeps the stored note, so partial updates (model save, model
    /// fetch, plugin sync) cannot wipe it. `Some("")` clears it explicitly.
    pub notes: Option<String>,
    /// `None` keeps the stored metadata; `Some(value)` replaces it. Mirrors
    /// `notes` so partial updates cannot drop gateway settings.
    pub meta: Option<Value>,
}

fn default_api_format() -> String {
    DEFAULT_AGENT_API_FORMAT.to_string()
}

struct NormalizedAgentProvider {
    name: String,
    base_url: String,
    api_key: String,
    api_format: String,
    default_model: String,
    models: Vec<AgentModelRecord>,
    notes: Option<String>,
}

impl AgentProviderInput {
    fn normalized(&self) -> Result<NormalizedAgentProvider, String> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            return Err("Provider name is required".to_string());
        }
        let base_url = self.base_url.trim().trim_end_matches('/').to_string();
        if base_url.is_empty() {
            return Err("Base URL is required".to_string());
        }
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err("Base URL must start with http:// or https://".to_string());
        }
        let api_format = normalize_api_format(&self.api_format)?;
        let mut models = Vec::new();
        for model in &self.models {
            let id = model.id.trim().to_string();
            if id.is_empty() {
                continue;
            }
            let (supports_thinking, reasoning_efforts, default_effort) = normalize_model_thinking(
                model.supports_thinking,
                model.reasoning_efforts.iter(),
                model.default_effort.as_deref(),
            );
            models.push(AgentModelRecord {
                id: id.clone(),
                name: if model.name.trim().is_empty() {
                    id
                } else {
                    model.name.trim().to_string()
                },
                max_context_tokens: model.max_context_tokens,
                max_output_tokens: model.max_output_tokens,
                supports_images: model.supports_images,
                supports_thinking,
                reasoning_efforts,
                default_effort,
                extra: model.extra.clone(),
            });
        }
        let default_model = if self.default_model.trim().is_empty() {
            models.first().map(|model| model.id.clone()).unwrap_or_default()
        } else {
            self.default_model.trim().to_string()
        };
        Ok(NormalizedAgentProvider {
            name,
            base_url,
            api_key: self.api_key.trim().to_string(),
            api_format,
            default_model,
            models,
            notes: self.notes.as_deref().map(str::trim).map(str::to_string),
        })
    }
}

// ---- Enablement -------------------------------------------------------------

pub fn load_agent_enabled_map(db: &SqliteDbState) -> Result<BTreeMap<String, bool>, String> {
    let values = db.with_conn(|conn| {
        db_list(
            conn,
            agent_state_table(),
            Some(&OrderSpec::single(OrderField::created_at(OrderDirection::Asc))),
        )
    })?;
    let mut map = BTreeMap::new();
    for value in values {
        let Some(id) = value.get("id").and_then(Value::as_str) else {
            continue;
        };
        // Shared official-account-index records live in the same table but are
        // not agents; `load_agent_enabled_map` must not surface them as tabs.
        if id.starts_with("scope:") {
            continue;
        }
        let enabled = value.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        map.insert(id.to_string(), enabled);
    }
    Ok(map)
}

pub fn is_agent_enabled(db: &SqliteDbState, agent_id: &str) -> Result<bool, String> {
    Ok(load_agent_enabled_map(db)?
        .get(agent_id)
        .copied()
        .unwrap_or(true))
}

pub fn set_agent_enabled(
    db: &SqliteDbState,
    agent_id: &str,
    enabled: bool,
) -> Result<(), String> {
    db.with_conn(|conn| {
        if db_get(conn, agent_state_table(), agent_id)?.is_some() {
            db_patch_fields(conn, agent_state_table(), agent_id, &[("enabled", json!(enabled))])
                .map(|_| ())
        } else {
            db_put(
                conn,
                agent_state_table(),
                agent_id,
                &json!({ "enabled": enabled, "agent_id": agent_id }),
            )
        }
    })
}

/// Whether a built-in agent is installed.
///
/// Marketplace agent packages have their own installed-plugin record and never
/// consult this flag. A missing record or field means "not installed", so a
/// new database starts with no built-in agent tab.
pub fn is_builtin_agent_installed(db: &SqliteDbState, agent_id: &str) -> Result<bool, String> {
    let value = db.with_conn(|conn| db_get(conn, agent_state_table(), agent_id))?;
    Ok(value
        .and_then(|record| record.get("installed").and_then(Value::as_bool))
        .unwrap_or(false))
}

/// Persist a built-in agent's installed state only.
///
/// Install and uninstall are separate from the enable switch, like a normal
/// plugin's install row: the commands call [`set_agent_enabled`] explicitly so
/// a first install starts enabled and an uninstall resets both flags.
pub fn set_builtin_agent_installed(
    db: &SqliteDbState,
    agent_id: &str,
    installed: bool,
) -> Result<(), String> {
    db.with_conn(|conn| {
        if db_get(conn, agent_state_table(), agent_id)?.is_some() {
            db_patch_fields(
                conn,
                agent_state_table(),
                agent_id,
                &[("installed", json!(installed))],
            )
            .map(|_| ())
        } else {
            db_put(
                conn,
                agent_state_table(),
                agent_id,
                &json!({ "agent_id": agent_id, "installed": installed }),
            )
        }
    })
}

/// Shared-key record id for one provider scope's official-account position.
fn official_account_index_record_id(provider_scope: &str) -> String {
    format!("scope:{provider_scope}")
}

/// Old per-agent record ids that may still hold `official_account_index`
/// before [`migrate_antigravity_shared_scopes`] has run (or on a database that
/// never sees the migration). Returns the shared-scope legacy ids too.
fn legacy_official_account_index_ids(provider_scope: &str) -> Vec<&str> {
    let mut ids = Vec::new();
    if let Some(stripped) = provider_scope.strip_prefix("agent:") {
        ids.push(stripped);
    }
    if provider_scope == ANTIGRAVITY_SHARED_PROVIDER_SCOPE {
        ids.push("antigravity_app");
        ids.push("antigravity_cli");
    }
    ids
}

fn official_account_index_from_record(record: &Value) -> Option<i64> {
    record
        .get("official_account_index")
        .and_then(Value::as_i64)
        .map(|index| index.max(0))
}

/// Sort position of the official-account card inside the provider list.
///
/// Antigravity App and CLI share `provider_scope = agent:antigravity`, so the
/// position is stored once under `scope:agent:antigravity`; reading either
/// agent returns the same value. Missing records, missing fields and negative
/// values all mean `0`. Legacy per-agent records (the old
/// `antigravity_app`/`antigravity_cli` ids, or `agent:<id>` stripped) are read
/// as a fallback so an upgrade does not momentarily reset the UI.
pub fn official_account_index_for_scope(
    db: &SqliteDbState,
    provider_scope: &str,
) -> Result<i64, String> {
    let shared_id = official_account_index_record_id(provider_scope);
    let shared = db.with_conn(|conn| db_get(conn, agent_state_table(), &shared_id))?;
    if let Some(index) = shared.as_ref().and_then(official_account_index_from_record) {
        return Ok(index);
    }

    for legacy_id in legacy_official_account_index_ids(provider_scope) {
        let record = db.with_conn(|conn| db_get(conn, agent_state_table(), legacy_id))?;
        if let Some(index) = record.as_ref().and_then(official_account_index_from_record) {
            if index > 0 {
                return Ok(index);
            }
        }
    }
    Ok(0)
}

/// Persist only the shared official-account card position. The record is keyed
/// by `provider_scope`, so setting it from Antigravity App is immediately
/// visible to Antigravity CLI.
pub fn set_official_account_index_for_scope(
    db: &SqliteDbState,
    provider_scope: &str,
    index: i64,
) -> Result<(), String> {
    let index = index.max(0);
    let record_id = official_account_index_record_id(provider_scope);
    db.with_conn(|conn| {
        if db_get(conn, agent_state_table(), &record_id)?.is_some() {
            db_patch_fields(
                conn,
                agent_state_table(),
                &record_id,
                &[("official_account_index", json!(index))],
            )
            .map(|_| ())
        } else {
            db_put(
                conn,
                agent_state_table(),
                &record_id,
                &json!({
                    "provider_scope": provider_scope,
                    "official_account_index": index,
                }),
            )
        }
    })
}

// ---- Providers --------------------------------------------------------------

pub fn list_agent_providers(
    db: &SqliteDbState,
    agent_id: &str,
) -> Result<Vec<AgentProviderRecord>, String> {
    list_agent_providers_in_scope(db, &agent_cli_key(agent_id))
}

pub fn list_agent_providers_in_scope(
    db: &SqliteDbState,
    scope: &str,
) -> Result<Vec<AgentProviderRecord>, String> {
    let order = OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("created_at", OrderDirection::Asc)?,
    ]);
    let values = db.with_conn(|conn| db_list(conn, provider_table_for_scope(scope), Some(&order)))?;
    values
        .into_iter()
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|error| format!("Invalid agent provider record: {error}"))
        })
        .collect()
}

pub fn get_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
) -> Result<Option<AgentProviderRecord>, String> {
    get_agent_provider_in_scope(db, &agent_cli_key(agent_id), provider_id)
}

pub fn get_agent_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
    provider_id: &str,
) -> Result<Option<AgentProviderRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, provider_table_for_scope(scope), provider_id))?;
    value
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|error| format!("Invalid agent provider record: {error}"))
        })
        .transpose()
}

/// Normalize optional provider metadata: `null` or `{}` clears stored metadata,
/// while omitting the field on update (`None`) preserves the existing value.
fn normalize_meta_value(meta: Option<&Value>) -> Option<Value> {
    match meta {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) if map.is_empty() => None,
        Some(other) => Some(other.clone()),
    }
}

pub fn create_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    input: &AgentProviderInput,
) -> Result<AgentProviderRecord, String> {
    create_agent_provider_in_scope(db, &agent_cli_key(agent_id), input)
}

pub fn create_agent_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
    input: &AgentProviderInput,
) -> Result<AgentProviderRecord, String> {
    let normalized = input.normalized()?;
    let sort_index = list_agent_providers_in_scope(db, scope)?
        .iter()
        .map(|provider| provider.sort_index)
        .max()
        .unwrap_or(-1)
        + 1;
    let now = chrono::Utc::now().to_rfc3339();
    let record = AgentProviderRecord {
        id: String::new(),
        name: normalized.name,
        base_url: normalized.base_url,
        api_key: normalized.api_key,
        api_format: normalized.api_format,
        default_model: normalized.default_model,
        models: normalized.models,
        notes: normalized.notes.unwrap_or_default(),
        is_applied: false,
        is_disabled: false,
        sort_index,
        plugin_provider_id: None,
        created_at: Some(now.clone()),
        updated_at: Some(now),
        meta: normalize_meta_value(input.meta.as_ref()),
    };
    let value = serde_json::to_value(&record)
        .map_err(|error| format!("Failed to encode provider: {error}"))?;
    let created = db.with_conn(|conn| db_create(conn, provider_table_for_scope(scope), &value))?;
    serde_json::from_value(created).map_err(|error| format!("Invalid provider record: {error}"))
}

pub fn update_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
    input: &AgentProviderInput,
) -> Result<AgentProviderRecord, String> {
    update_agent_provider_in_scope(db, &agent_cli_key(agent_id), provider_id, input)
}

pub fn update_agent_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
    provider_id: &str,
    input: &AgentProviderInput,
) -> Result<AgentProviderRecord, String> {
    let Some(existing) = get_agent_provider_in_scope(db, scope, provider_id)? else {
        return Err("Provider not found".to_string());
    };
    let mut normalized = input.normalized()?;
    if normalized.api_key.is_empty() {
        normalized.api_key = existing.api_key;
    }
    let record = AgentProviderRecord {
        id: existing.id,
        name: normalized.name,
        base_url: normalized.base_url,
        api_key: normalized.api_key,
        api_format: normalized.api_format,
        default_model: normalized.default_model,
        models: normalized.models,
        notes: normalized
            .notes
            .unwrap_or_else(|| existing.notes.clone()),
        is_applied: existing.is_applied,
        is_disabled: existing.is_disabled,
        sort_index: existing.sort_index,
        plugin_provider_id: existing.plugin_provider_id,
        created_at: existing.created_at.clone(),
        updated_at: Some(chrono::Utc::now().to_rfc3339()),
        meta: match input.meta.as_ref() {
            None => existing.meta,
            Some(value) => normalize_meta_value(Some(value)),
        },
    };
    let value = serde_json::to_value(&record)
        .map_err(|error| format!("Failed to encode provider: {error}"))?;
    db.with_conn(|conn| db_put(conn, provider_table_for_scope(scope), provider_id, &value))?;
    Ok(record)
}

pub fn delete_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
) -> Result<bool, String> {
    delete_agent_provider_in_scope(db, &agent_cli_key(agent_id), provider_id)
}

pub fn delete_agent_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
    provider_id: &str,
) -> Result<bool, String> {
    db.with_conn(|conn| db_delete(conn, provider_table_for_scope(scope), provider_id))
}

pub fn set_agent_provider_disabled(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
    disabled: bool,
) -> Result<(), String> {
    set_agent_provider_disabled_in_scope(db, &agent_cli_key(agent_id), provider_id, disabled)
}

pub fn set_agent_provider_disabled_in_scope(
    db: &SqliteDbState,
    scope: &str,
    provider_id: &str,
    disabled: bool,
) -> Result<(), String> {
    db.with_conn(|conn| {
        db_patch_fields(
            conn,
            provider_table_for_scope(scope),
            provider_id,
            &[("is_disabled", json!(disabled))],
        )
        .and_then(|record| record.ok_or_else(|| "Provider not found".to_string()))
        .map(|_| ())
    })
}

pub fn set_applied_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: Option<&str>,
) -> Result<(), String> {
    set_applied_agent_provider_in_scope(db, &agent_cli_key(agent_id), provider_id)
}

pub fn set_applied_agent_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
    provider_id: Option<&str>,
) -> Result<(), String> {
    let now = chrono::Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, provider_table_for_scope(scope), provider_id, &now)
    })
}

pub fn reorder_agent_providers(
    db: &SqliteDbState,
    agent_id: &str,
    ordered_ids: &[String],
) -> Result<(), String> {
    reorder_agent_providers_in_scope(db, &agent_cli_key(agent_id), ordered_ids)
}

pub fn reorder_agent_providers_in_scope(
    db: &SqliteDbState,
    scope: &str,
    ordered_ids: &[String],
) -> Result<(), String> {
    db.with_conn(|conn| {
        for (index, id) in ordered_ids.iter().enumerate() {
            db_patch_fields(
                conn,
                provider_table_for_scope(scope),
                id,
                &[("sort_index", json!(index as i64))],
            )?;
        }
        Ok(())
    })
}

pub fn applied_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
) -> Result<Option<AgentProviderRecord>, String> {
    applied_agent_provider_in_scope(db, &agent_cli_key(agent_id))
}

pub fn applied_agent_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
) -> Result<Option<AgentProviderRecord>, String> {
    Ok(list_agent_providers_in_scope(db, scope)?
        .into_iter()
        .find(|provider| provider.is_applied))
}

/// Models the agent should publish.
///
/// Without failover the app talks to exactly one provider — the applied one —
/// so only that provider's models may appear in the catalog. With failover the
/// catalog is the union of every enabled provider, applied first.
pub fn catalog_models(
    db: &SqliteDbState,
    agent_id: &str,
    supports_failover: bool,
) -> Result<Vec<AgentModelRecord>, String> {
    catalog_models_in_scope(db, &agent_cli_key(agent_id), supports_failover)
}

pub fn catalog_models_in_scope(
    db: &SqliteDbState,
    scope: &str,
    supports_failover: bool,
) -> Result<Vec<AgentModelRecord>, String> {
    let providers = list_agent_providers_in_scope(db, scope)?;
    if !supports_failover {
        let Some(applied) = providers
            .iter()
            .find(|provider| provider.is_applied && !provider.is_disabled)
        else {
            return Ok(Vec::new());
        };
        if applied.models.is_empty() {
            let default_model = applied.default_model.trim();
            return Ok(if default_model.is_empty() {
                Vec::new()
            } else {
                vec![AgentModelRecord {
                    id: default_model.to_string(),
                    name: default_model.to_string(),
                    ..AgentModelRecord::default()
                }]
            });
        }
        return Ok(applied.models.clone());
    }
    let mut ordered: Vec<&AgentProviderRecord> = providers
        .iter()
        .filter(|provider| !provider.is_disabled)
        .collect();
    ordered.sort_by_key(|provider| !provider.is_applied);
    let mut seen = std::collections::BTreeSet::new();
    let mut models = Vec::new();
    for provider in ordered {
        for model in &provider.models {
            if seen.insert(model.id.clone()) {
                models.push(model.clone());
            }
        }
    }
    Ok(models)
}

/// Complete one agent model record into the JSON object passed to agent
/// packages as a gateway catalog entry (`formatModels` / `projectGateway`).
///
/// `route_reasoning_efforts` carries the live model-router route card's effort
/// list and is consulted only when the record itself declares none. Thinking
/// stays off when neither the record nor its efforts enable it; the preset
/// catalog must not force it back on for a user who switched thinking off.
pub fn gateway_agent_model_json(
    model: &AgentModelRecord,
    route_reasoning_efforts: Option<&[String]>,
) -> Value {
    let max_context_tokens = model
        .max_context_tokens
        .or_else(|| preset_models::context_limit_for_model_id(&model.id));
    let max_output_tokens = model
        .max_output_tokens
        .or_else(|| preset_models::output_limit_for_model_id(&model.id));
    let preset_supports_images =
        preset_models::input_modalities_for_model_id(&model.id).is_some_and(|modalities| {
            modalities
                .iter()
                .any(|modality| modality == "image")
        });
    let supports_images = model.supports_images || preset_supports_images;
    let model_efforts = normalize_reasoning_efforts(model.reasoning_efforts.iter());
    let supports_thinking = model.supports_thinking || !model_efforts.is_empty();
    let efforts = if !supports_thinking {
        Vec::new()
    } else if !model_efforts.is_empty() {
        model_efforts
    } else {
        let route_efforts = normalize_reasoning_efforts(
            route_reasoning_efforts
                .into_iter()
                .flatten()
                .map(String::as_str),
        );
        if !route_efforts.is_empty() {
            route_efforts
        } else {
            let preset_efforts = preset_models::find_preset_model_for_id(&model.id, None)
                .and_then(|spec| spec.variants)
                .map(|variants| {
                    normalize_reasoning_efforts(variants.keys().map(String::as_str))
                })
                .unwrap_or_default();
            if !preset_efforts.is_empty() {
                preset_efforts
            } else {
                ["low", "medium", "high"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            }
        }
    };
    let default_effort = if supports_thinking {
        normalize_default_effort(model.default_effort.as_deref(), &efforts)
    } else {
        None
    };
    let name = if model.name.is_empty() || model.name == model.id {
        preset_models::display_name_for_model_id(&model.id)
            .unwrap_or_else(|| model.name.clone())
    } else {
        model.name.clone()
    };
    json!({
        "id": model.id,
        "name": if name.is_empty() { model.id.clone() } else { name },
        "context": max_context_tokens,
        "output": max_output_tokens,
        "images": supports_images,
        "efforts": efforts,
        "defaultEffort": default_effort,
        "maxTokens": max_context_tokens,
        "maxOutputTokens": max_output_tokens,
        "supportsImages": supports_images,
        "supportsThinking": supports_thinking,
    })
}

/// Whether an agent provider row points at the built-in model router.
///
/// The record's own plugin link (`plugin_provider_id` or a `pluginProvider` /
/// `plugin_provider` metadata reference) is authoritative and works even after
/// the gateway port changes. Only records without any link fall back to the
/// base URL, which must belong to this gateway's own listener.
pub fn agent_provider_is_model_router(
    provider: &AgentProviderRecord,
    gateway_addrs: &[SocketAddr],
) -> bool {
    agent_provider_is_model_router_with_root_compat(provider, gateway_addrs, false)
}

/// Root-compat aware variant of [`agent_provider_is_model_router`]. With the
/// switch enabled, a local gateway root path (`/`, `/v1`, `/v1beta`) counts as
/// the built-in model router.
pub fn agent_provider_is_model_router_with_root_compat(
    provider: &AgentProviderRecord,
    gateway_addrs: &[SocketAddr],
    root_compat_enabled: bool,
) -> bool {
    if provider
        .plugin_provider_id
        .as_deref()
        .map(str::trim)
        .filter(|provider_id| !provider_id.is_empty())
        .is_some_and(|provider_id| {
            crate::plugins::model_router::is_model_router_provider(provider_id, None)
        })
    {
        return true;
    }
    if let Some(reference) = provider.meta.as_ref().and_then(|meta| {
        meta.get("pluginProvider")
            .or_else(|| meta.get("plugin_provider"))
    }) {
        let provider_id = reference
            .get("providerId")
            .or_else(|| reference.get("provider_id"))
            .and_then(Value::as_str)
            .map(str::trim);
        let plugin_spec = reference
            .get("pluginSpec")
            .or_else(|| reference.get("plugin_spec"))
            .and_then(Value::as_str)
            .map(str::trim);
        if provider_id.is_some_and(|provider_id| {
            crate::plugins::model_router::is_model_router_provider(provider_id, plugin_spec)
        }) {
            return true;
        }
    }
    crate::coding::proxy_gateway::self_loop::is_local_gateway_model_router_url_with_root_compat(
        &provider.base_url,
        gateway_addrs,
        root_compat_enabled,
    )
}

/// Merge live model-router catalog entries with one provider's stored model
/// snapshot.
///
/// A stored record for the same id belongs to the user and keeps its thinking
/// settings (`supports_thinking`, `reasoning_efforts`, `default_effort`), so an
/// explicit thinking-off choice is never overridden by the live route card.
/// Routes absent from the snapshot get a synthetic record whose
/// `supports_thinking` comes from the live route card / preset fallback. The
/// live route's normalized efforts are returned alongside each record when
/// non-empty so [`gateway_agent_model_json`] can expand variants.
pub fn merge_live_model_router_routes(
    stored_models: &[AgentModelRecord],
    live_entries: &[crate::plugins::model_router::EnabledModelRouteCatalogEntry],
) -> Vec<(AgentModelRecord, Option<Vec<String>>)> {
    let stored_by_id: std::collections::HashMap<&str, &AgentModelRecord> = stored_models
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();
    let mut seen = std::collections::BTreeSet::new();
    let mut merged = Vec::new();
    for entry in live_entries {
        let id = entry.info.id.trim().to_string();
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let name = entry.info.name.trim();
        let route_efforts =
            (!entry.reasoning_efforts.is_empty()).then(|| entry.reasoning_efforts.clone());
        let mut record = match stored_by_id.get(id.as_str()) {
            Some(stored) => (*stored).clone(),
            None => AgentModelRecord {
                id: id.clone(),
                supports_thinking: entry.supports_thinking,
                ..AgentModelRecord::default()
            },
        };
        record.id = id.clone();
        if !name.is_empty() {
            record.name = name.to_string();
        } else if record.name.trim().is_empty() {
            record.name = id;
        }
        merged.push((record, route_efforts));
    }
    merged
}

/// Gateway-mode model catalog for one provider, completed through
/// [`gateway_agent_model_json`]. Model-router rows advertise their live enabled
/// routes (and route-card thinking semantics) instead of the stored snapshot,
/// matching the gateway's `/v1/models` response.
pub fn gateway_provider_models_json(
    db: &SqliteDbState,
    provider: &AgentProviderRecord,
    plugin_manager: Option<&crate::plugins::PluginManagerState>,
    gateway_addrs: &[SocketAddr],
) -> Result<Vec<Value>, String> {
    if !agent_provider_is_model_router_with_root_compat(
        provider,
        gateway_addrs,
        crate::plugins::store::get_model_router_root_compat(db),
    ) {
        return Ok(provider
            .models
            .iter()
            .map(|model| gateway_agent_model_json(model, None))
            .collect());
    }
    let live_routes =
        crate::plugins::model_router::list_enabled_model_infos_with_reasoning_efforts(
            db,
            plugin_manager,
        )?;
    Ok(merge_live_model_router_routes(&provider.models, &live_routes)
        .into_iter()
        .map(|(record, route_efforts)| {
            gateway_agent_model_json(&record, route_efforts.as_deref())
        })
        .collect())
}

/// Insert or refresh the provider row that mirrors a Magpie plugin channel.
/// Matching is by `plugin_provider_id`, so re-adding the same plugin channel
/// updates its models instead of creating a duplicate card.
pub fn upsert_plugin_provider(
    db: &SqliteDbState,
    agent_id: &str,
    plugin_provider_id: &str,
    name: &str,
    base_url: &str,
    models: Vec<AgentModelRecord>,
) -> Result<AgentProviderRecord, String> {
    upsert_plugin_provider_in_scope(
        db,
        &agent_cli_key(agent_id),
        plugin_provider_id,
        name,
        base_url,
        models,
    )
}

pub fn upsert_plugin_provider_in_scope(
    db: &SqliteDbState,
    scope: &str,
    plugin_provider_id: &str,
    name: &str,
    base_url: &str,
    models: Vec<AgentModelRecord>,
) -> Result<AgentProviderRecord, String> {
    upsert_plugin_provider_in_scope_with_api_key(
        db,
        scope,
        plugin_provider_id,
        name,
        base_url,
        models,
        None,
    )
}

/// Upsert a plugin-backed agent provider, optionally writing the real plugin
/// API key into the record. `Some(key)` uses the trimmed key (falling back to
/// the placeholder when blank); `None` preserves an existing record's key so
/// model refreshes never wipe a real secret, and only new records start with
/// the placeholder.
pub fn upsert_plugin_provider_in_scope_with_api_key(
    db: &SqliteDbState,
    scope: &str,
    plugin_provider_id: &str,
    name: &str,
    base_url: &str,
    models: Vec<AgentModelRecord>,
    api_key: Option<&str>,
) -> Result<AgentProviderRecord, String> {
    let existing = list_agent_providers_in_scope(db, scope)?
        .into_iter()
        .find(|provider| provider.plugin_provider_id.as_deref() == Some(plugin_provider_id));
    let mut models = models;
    for model in &mut models {
        normalize_agent_model_record(model);
    }
    let default_model = models.first().map(|model| model.id.clone()).unwrap_or_default();
    let now = chrono::Utc::now().to_rfc3339();
    let resolved_api_key = match api_key {
        Some(api_key) => {
            let trimmed = api_key.trim();
            if trimmed.is_empty() {
                crate::plugins::cli_integration::PLUGIN_API_KEY.to_string()
            } else {
                trimmed.to_string()
            }
        }
        None => existing
            .as_ref()
            .map(|row| row.api_key.trim().to_string())
            .filter(|api_key| !api_key.is_empty())
            .unwrap_or_else(|| crate::plugins::cli_integration::PLUGIN_API_KEY.to_string()),
    };
    let record = AgentProviderRecord {
        id: existing.as_ref().map(|row| row.id.clone()).unwrap_or_default(),
        name: name.to_string(),
        base_url: base_url.to_string(),
        api_key: resolved_api_key,
        api_format: existing
            .as_ref()
            .map(|row| row.api_format.clone())
            .filter(|api_format| !api_format.is_empty())
            .unwrap_or_else(|| DEFAULT_AGENT_API_FORMAT.to_string()),
        default_model: if existing
            .as_ref()
            .is_some_and(|row| !row.default_model.is_empty())
        {
            existing
                .as_ref()
                .map(|row| row.default_model.clone())
                .unwrap_or_default()
        } else {
            default_model
        },
        models,
        notes: existing
            .as_ref()
            .map(|row| row.notes.clone())
            .unwrap_or_default(),
        is_applied: existing.as_ref().is_some_and(|row| row.is_applied),
        is_disabled: existing.as_ref().is_some_and(|row| row.is_disabled),
        sort_index: existing
            .as_ref()
            .map(|row| row.sort_index)
            .unwrap_or_else(|| list_agent_providers_in_scope(db, scope).map(|rows| rows.len()).unwrap_or(0) as i64),
        plugin_provider_id: Some(plugin_provider_id.to_string()),
        created_at: Some(
            existing
                .as_ref()
                .and_then(|row| row.created_at.clone())
                .unwrap_or_else(|| now.clone()),
        ),
        updated_at: Some(now),
        meta: existing.as_ref().and_then(|row| row.meta.clone()),
    };
    if let Some(existing) = existing {
        let value = serde_json::to_value(&record)
            .map_err(|error| format!("Failed to encode provider: {error}"))?;
        db.with_conn(|conn| {
            db_put(conn, provider_table_for_scope(scope), &existing.id, &value)
        })?;
        Ok(record)
    } else {
        let value = serde_json::to_value(&record)
            .map_err(|error| format!("Failed to encode provider: {error}"))?;
        let created =
            db.with_conn(|conn| db_create(conn, provider_table_for_scope(scope), &value))?;
        serde_json::from_value(created)
            .map_err(|error| format!("Invalid provider record: {error}"))
    }
}

// ---- Antigravity shared scopes ---------------------------------------------

/// Provider/prompt scope shared by the Antigravity App and CLI plugins.
pub const ANTIGRAVITY_SHARED_PROVIDER_SCOPE: &str = "agent:antigravity";
/// Prompt scope shared by the Antigravity App and CLI plugins.
pub const ANTIGRAVITY_SHARED_PROMPT_SCOPE: &str = "agent:antigravity";
/// Takeover directory/manifest scope shared by the Antigravity App and CLI
/// plugins.
pub const ANTIGRAVITY_SHARED_TAKEOVER_SCOPE: &str = "antigravity";
/// Official-account scope shared by the Antigravity App and CLI plugins
/// (`official_account:antigravity` / kind `oauth_account`).
pub const ANTIGRAVITY_SHARED_OFFICIAL_ACCOUNT_SCOPE: &str = "antigravity";

const LEGACY_ANTIGRAVITY_AGENT_SCOPE: &str = "agent:antigravity_app";
const LEGACY_ANTIGRAVITY_TAKEOVER_SCOPE: &str = "antigravity_app";
const NATIVE_ANTIGRAVITY_PROMPT_SCOPE: &str = "antigravity";

fn prompt_table_for_scope(scope: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt).name(),
        TableScope::dynamic_cli_kind(scope.to_string(), CliConfigKind::Prompt.as_str()),
    )
}

/// Upgrade the pre-shared-scope Antigravity data written by older builds.
///
/// The App and CLI plugins now share one provider scope, one prompt scope, one
/// official-account scope and one takeover directory. This migration moves old
/// `agent:antigravity_app` rows to `agent:antigravity`, merges and deletes the
/// native prompt/provider/common-config rows, moves native official accounts
/// into `official_account:antigravity` / kind `oauth_account`, installs the
/// CLI plugin when old data was migrated, and moves
/// `agent-cli/antigravity_app/` to `agent-cli/antigravity/` with its backups.
///
/// Every step is idempotent: it checks whether legacy data still exists before
/// writing, never duplicates a row, and a second call is a no-op. It only
/// touches the database and gateway paths it is given, so tests never read or
/// write real user state.
pub fn migrate_antigravity_shared_scopes(
    db: &SqliteDbState,
    gateway_paths: &ProxyGatewayPaths,
) -> Result<(), String> {
    // Discovery and every agent command call this opportunistically, and they
    // can run on different threads (gateway request + UI). Serialize the whole
    // migration so two runs cannot interleave their table moves or file renames.
    static MIGRATION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = MIGRATION_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let moved_accounts = migrate_antigravity_accounts(db)?;
    migrate_antigravity_providers(db)?;
    let moved_prompts = migrate_antigravity_prompts(db)?;
    cleanup_native_antigravity_tables(db)?;
    migrate_antigravity_official_account_index(db)?;
    migrate_antigravity_takeover_dir(gateway_paths)?;
    auto_install_antigravity_cli_if_needed(db, moved_accounts, moved_prompts)?;
    Ok(())
}

/// Dynamic `cli_config` table for the shared Antigravity official accounts.
/// The old native rows lived in `cli_official_account`; this is the single
/// storage location the plugin driver reads.
fn antigravity_account_table() -> ScopedTable {
    ScopedTable::new(
        DbTable::CliConfig(Cli::Claude, CliConfigKind::Settings).name(),
        TableScope::dynamic_cli_kind(
            format!("official_account:{ANTIGRAVITY_SHARED_OFFICIAL_ACCOUNT_SCOPE}"),
            "oauth_account",
        ),
    )
}

const LOCAL_OFFICIAL_ACCOUNT_ID: &str = "__local__";

/// Move native `cli_official_account` rows into the shared plugin scope.
///
/// * `__local__` is written only when the target does not already have it.
/// * Managed accounts dedupe by `id` or case-insensitive `email`; a target
///   match wins.
/// * If any target row is already applied, migrated rows are forced to
///   `is_applied = false` so two accounts cannot claim the live credential.
/// * `provider_id` belonged to the deleted native provider row and is dropped.
/// * Every old row is deleted in the same transaction, including skipped
///   duplicates, so a rerun is a no-op.
fn migrate_antigravity_accounts(db: &SqliteDbState) -> Result<usize, String> {
    let legacy_table = DbTable::CliOfficialAccount(Cli::Antigravity);
    let legacy_rows = db.with_conn(|conn| db_list(conn, legacy_table.clone(), None))?;
    if legacy_rows.is_empty() {
        return Ok(0);
    }
    let target_table = antigravity_account_table();

    db.with_conn_mut(|conn| {
        db_transaction(conn, |transaction| {
            let target_rows = db_list(transaction, target_table.clone(), None)?;
            let mut target_has_applied = target_rows.iter().any(|row| {
                row.get("is_applied").and_then(Value::as_bool) == Some(true)
            });
            let target_local_exists = target_rows.iter().any(|row| {
                row.get("id").and_then(Value::as_str) == Some(LOCAL_OFFICIAL_ACCOUNT_ID)
            });
            let mut target_ids: Vec<String> = target_rows
                .iter()
                .filter_map(|row| row.get("id").and_then(Value::as_str).map(str::to_string))
                .collect();
            let mut target_emails: Vec<String> = target_rows
                .iter()
                .filter(|row| {
                    row.get("id").and_then(Value::as_str) != Some(LOCAL_OFFICIAL_ACCOUNT_ID)
                })
                .filter_map(|row| row.get("email").and_then(Value::as_str))
                .map(|email| email.trim().to_ascii_lowercase())
                .filter(|email| !email.is_empty())
                .collect();
            let mut moved_managed = 0usize;

            for value in &legacy_rows {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Native Antigravity account record is missing its id".to_string())?
                    .to_string();

                if id == LOCAL_OFFICIAL_ACCOUNT_ID {
                    if !target_local_exists {
                        let mut record = value.clone();
                        if let Some(object) = record.as_object_mut() {
                            object.remove("provider_id");
                        }
                        db_put(transaction, target_table.clone(), &id, &record)?;
                    }
                    continue;
                }

                let email = value
                    .get("email")
                    .and_then(Value::as_str)
                    .map(|email| email.trim().to_ascii_lowercase())
                    .filter(|email| !email.is_empty());
                if target_ids.iter().any(|existing| existing == &id)
                    || email.as_ref().is_some_and(|email| target_emails.iter().any(|existing| existing == email))
                {
                    continue;
                }

                let mut record = value.clone();
                if let Some(object) = record.as_object_mut() {
                    object.remove("provider_id");
                }
                if target_has_applied {
                    record["is_applied"] = json!(false);
                }
                let was_applied = record.get("is_applied").and_then(Value::as_bool) == Some(true);
                db_put(transaction, target_table.clone(), &id, &record)?;
                moved_managed += 1;
                target_ids.push(id);
                if let Some(email) = email {
                    target_emails.push(email);
                }
                if was_applied {
                    // A later migrated row must not become a second applied
                    // account.
                    target_has_applied = true;
                }
            }

            for value in &legacy_rows {
                if let Some(id) = value.get("id").and_then(Value::as_str) {
                    db_delete(transaction, legacy_table.clone(), id)?;
                }
            }
            Ok(moved_managed)
        })
    })
}

fn migrate_antigravity_providers(db: &SqliteDbState) -> Result<(), String> {
    let legacy_table = provider_table_for_scope(LEGACY_ANTIGRAVITY_AGENT_SCOPE);
    let legacy_count = db.with_conn(|conn| db_count(conn, legacy_table.clone()))?;
    if legacy_count == 0 {
        return Ok(());
    }
    let legacy_rows = db.with_conn(|conn| db_list(conn, legacy_table.clone(), None))?;
    let target_table = provider_table_for_scope(ANTIGRAVITY_SHARED_PROVIDER_SCOPE);

    db.with_conn_mut(|conn| {
        db_transaction(conn, |transaction| {
            for value in &legacy_rows {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Legacy Antigravity provider record is missing its id".to_string())?
                    .to_string();
                // A row already present in the shared scope wins; the legacy
                // row is still removed so a later run does not retry forever.
                if db_get(transaction, target_table.clone(), &id)?.is_none() {
                    db_put(transaction, target_table.clone(), &id, value)?;
                }
                db_delete(transaction, legacy_table.clone(), &id)?;
            }
            Ok(())
        })
    })
}

fn migrate_antigravity_prompts(db: &SqliteDbState) -> Result<usize, String> {
    let target_table = prompt_table_for_scope(ANTIGRAVITY_SHARED_PROMPT_SCOPE);
    let legacy_table = prompt_table_for_scope(LEGACY_ANTIGRAVITY_AGENT_SCOPE);
    let native_table = prompt_table_for_scope(NATIVE_ANTIGRAVITY_PROMPT_SCOPE);
    // The legacy plugin-page rows are merged row by row even when the shared
    // scope already has presets: a partial earlier run must not strand them.
    let legacy_rows = db.with_conn(|conn| db_list(conn, legacy_table.clone(), None))?;
    let native_rows = db.with_conn(|conn| db_list(conn, native_table.clone(), None))?;
    if legacy_rows.is_empty() && native_rows.is_empty() {
        return Ok(0);
    }

    db.with_conn_mut(|conn| {
        db_transaction(conn, |transaction| {
            // Move presets created on the old plugin page first; a target row
            // with the same id already wins, but the legacy row is still
            // removed so a later run does not retry forever.
            for value in &legacy_rows {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Legacy Antigravity prompt record is missing its id".to_string())?
                    .to_string();
                if db_get(transaction, target_table.clone(), &id)?.is_none() {
                    db_put(transaction, target_table.clone(), &id, value)?;
                }
                db_delete(transaction, legacy_table.clone(), &id)?;
            }

            // Merge the native global presets one by one. Skip identical rows
            // (same id or same name+content) instead of replacing the shared
            // scope, so a user-edited shared preset wins.
            let mut target_rows = db_list(transaction, target_table.clone(), None)?;
            let mut target_has_applied = target_rows.iter().any(|row| {
                row.get("is_applied").and_then(Value::as_bool) == Some(true)
            });
            let mut moved_native = 0usize;

            for value in &native_rows {
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "Native Antigravity prompt record is missing its id".to_string()
                    })?
                    .to_string();
                if target_rows
                    .iter()
                    .any(|row| row.get("id").and_then(Value::as_str) == Some(id.as_str()))
                {
                    continue;
                }
                let name = value.get("name").and_then(Value::as_str).unwrap_or("");
                let content = value
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if target_rows.iter().any(|row| {
                    row.get("name").and_then(Value::as_str).unwrap_or("") == name
                        && row.get("content").and_then(Value::as_str).unwrap_or("") == content
                }) {
                    continue;
                }

                let mut record = value.clone();
                if target_has_applied {
                    record["is_applied"] = json!(false);
                }
                let was_applied =
                    record.get("is_applied").and_then(Value::as_bool) == Some(true);
                db_put(transaction, target_table.clone(), &id, &record)?;
                target_rows.push(record);
                moved_native += 1;
                if was_applied {
                    target_has_applied = true;
                }
            }

            // The native prompt page is gone; delete every old row in the
            // same transaction, including skipped duplicates.
            for value in &native_rows {
                if let Some(id) = value.get("id").and_then(Value::as_str) {
                    db_delete(transaction, native_table.clone(), id)?;
                }
            }
            Ok(moved_native)
        })
    })
}

/// Delete the native provider/common-config rows that no longer have an owner.
fn cleanup_native_antigravity_tables(db: &SqliteDbState) -> Result<(), String> {
    db.with_conn(|conn| {
        db_delete_all(conn, DbTable::CliProvider(Cli::Antigravity))?;
        db_delete_all(
            conn,
            DbTable::CliConfig(Cli::Antigravity, CliConfigKind::Common),
        )?;
        Ok(())
    })
}

/// Move the old per-agent `official_account_index` into the shared
/// `scope:agent:antigravity` record and clear the legacy fields.
fn migrate_antigravity_official_account_index(db: &SqliteDbState) -> Result<(), String> {
    let shared_id = official_account_index_record_id(ANTIGRAVITY_SHARED_PROVIDER_SCOPE);
    db.with_conn(|conn| {
        let shared = db_get(conn, agent_state_table(), &shared_id)?;
        let shared_is_set = shared
            .as_ref()
            .and_then(official_account_index_from_record)
            .is_some();
        if !shared_is_set {
            let mut migrated_index = None;
            for legacy_id in ["antigravity_app", "antigravity_cli"] {
                let record = db_get(conn, agent_state_table(), legacy_id)?;
                if let Some(index) = record
                    .as_ref()
                    .and_then(official_account_index_from_record)
                    .filter(|index| *index > 0)
                {
                    migrated_index = Some(index);
                    break;
                }
            }
            if let Some(index) = migrated_index {
                db_put(
                    conn,
                    agent_state_table(),
                    &shared_id,
                    &json!({
                        "provider_scope": ANTIGRAVITY_SHARED_PROVIDER_SCOPE,
                        "official_account_index": index,
                    }),
                )?;
            }
        }

        for legacy_id in ["antigravity_app", "antigravity_cli"] {
            let Some(record) = db_get(conn, agent_state_table(), legacy_id)? else {
                continue;
            };
            if record
                .get("official_account_index")
                .is_some_and(|value| !value.is_null())
            {
                db_patch_fields(
                    conn,
                    agent_state_table(),
                    legacy_id,
                    &[("official_account_index", Value::Null)],
                )?;
            }
        }
        Ok(())
    })
}

/// First launch after the upgrade installs the built-in CLI plugin so existing
/// native prompts/accounts remain reachable. An existing `antigravity_cli`
/// record means the user already decided (including an explicit uninstall), so
/// it is never overwritten.
fn auto_install_antigravity_cli_if_needed(
    db: &SqliteDbState,
    moved_accounts: usize,
    moved_prompts: usize,
) -> Result<(), String> {
    if moved_accounts == 0 && moved_prompts == 0 {
        return Ok(());
    }
    db.with_conn(|conn| {
        if db_get(conn, agent_state_table(), "antigravity_cli")?.is_some() {
            return Ok(());
        }
        db_put(
            conn,
            agent_state_table(),
            "antigravity_cli",
            &json!({
                "agent_id": "antigravity_cli",
                "installed": true,
                "enabled": true,
            }),
        )
    })
}

fn migrate_antigravity_takeover_dir(gateway_paths: &ProxyGatewayPaths) -> Result<(), String> {
    let target_dir = gateway_paths.agent_cli_dir(ANTIGRAVITY_SHARED_TAKEOVER_SCOPE);
    let legacy_dir = gateway_paths.agent_cli_dir(LEGACY_ANTIGRAVITY_TAKEOVER_SCOPE);
    let target_manifest = target_dir.join("manifest.json");
    let legacy_manifest = legacy_dir.join("manifest.json");
    if target_manifest.is_file() || !legacy_manifest.is_file() {
        return Ok(());
    }

    let bytes = std::fs::read(&legacy_manifest).map_err(|error| {
        format!(
            "Failed to read legacy Antigravity manifest '{}': {error}",
            legacy_manifest.display()
        )
    })?;
    let mut manifest: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid legacy Antigravity manifest '{}': {error}",
            legacy_manifest.display()
        )
    })?;
    let object = manifest.as_object_mut().ok_or_else(|| {
        format!(
            "Legacy Antigravity manifest '{}' is not a JSON object",
            legacy_manifest.display()
        )
    })?;
    // The manifest is now read through the shared scope, so its recorded
    // scopes must point there; the old values would misroute the gateway.
    object.insert(
        "providerScope".to_string(),
        Value::String(ANTIGRAVITY_SHARED_PROVIDER_SCOPE.to_string()),
    );
    object.insert(
        "takeoverScope".to_string(),
        Value::String(ANTIGRAVITY_SHARED_TAKEOVER_SCOPE.to_string()),
    );

    let legacy_backups = legacy_dir.join("backups");
    if legacy_backups.is_dir() {
        copy_directory(&legacy_backups, &target_dir.join("backups"))?;
    }
    std::fs::create_dir_all(&target_dir).map_err(|error| {
        format!(
            "Failed to create Antigravity takeover directory '{}': {error}",
            target_dir.display()
        )
    })?;
    let text = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("Failed to serialize Antigravity manifest: {error}"))?;
    // A unique suffix keeps concurrent runs from clobbering each other's
    // partial write (the process-wide mutex normally prevents it, but a stale
    // temp file from a crashed run must not be reused either).
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or(0)
    );
    let temporary = target_manifest.with_extension(format!("json.{suffix}.tmp"));
    std::fs::write(&temporary, text).map_err(|error| {
        format!(
            "Failed to write '{}': {error}",
            temporary.display()
        )
    })?;
    std::fs::rename(&temporary, &target_manifest).map_err(|error| {
        format!(
            "Failed to install '{}': {error}",
            target_manifest.display()
        )
    })?;
    // The backup copies are in place and the manifest now points at the new
    // directory. Remove the old manifest first: even if Windows keeps the
    // directory locked, a second run must not see a legacy manifest and try to
    // migrate again.
    match std::fs::remove_file(&legacy_manifest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            log::warn!(
                "failed to remove legacy Antigravity manifest '{}': {error}",
                legacy_manifest.display()
            );
        }
    }
    if let Err(error) = std::fs::remove_dir_all(&legacy_dir) {
        log::warn!(
            "failed to remove legacy Antigravity takeover directory '{}': {error}",
            legacy_dir.display()
        );
    }
    Ok(())
}

fn copy_directory(source: &Path, target: &Path) -> Result<(), String> {
    std::fs::create_dir_all(target).map_err(|error| {
        format!("Failed to create '{}': {error}", target.display())
    })?;
    let entries = std::fs::read_dir(source)
        .map_err(|error| format!("Failed to read '{}': {error}", source.display()))?;
    for entry in entries.flatten() {
        let file_type = entry
            .file_type()
            .map_err(|error| format!("Failed to inspect '{}': {error}", entry.path().display()))?;
        let destination = target.join(entry.file_name());
        if file_type.is_dir() {
            copy_directory(&entry.path(), &destination)?;
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &destination).map_err(|error| {
                format!(
                    "Failed to copy '{}' to '{}': {error}",
                    entry.path().display(),
                    destination.display()
                )
            })?;
        }
    }
    Ok(())
}

pub fn agent_manifest_by_id<'a>(
    agents: &'a [AgentManifest],
    agent_id: &str,
) -> Option<&'a AgentManifest> {
    agents.iter().find(|agent| agent.id == agent_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_dto_uses_camel_case_and_keeps_the_plugin_link() {
        let record = AgentProviderRecord {
            id: "p1".to_string(),
            name: "Channel".to_string(),
            base_url: "http://127.0.0.1:37123/plugin/x/v1".to_string(),
            api_key: "key".to_string(),
            api_format: "openai_chat".to_string(),
            default_model: "m".to_string(),
            models: vec![AgentModelRecord {
                id: "m".to_string(),
                name: "M".to_string(),
                ..AgentModelRecord::default()
            }],
            notes: "team channel".to_string(),
            is_applied: true,
            is_disabled: false,
            sort_index: 2,
            plugin_provider_id: Some("x".to_string()),
            created_at: Some("2026-01-01T00:00:00Z".to_string()),
            updated_at: Some("2026-01-01T00:00:00Z".to_string()),
            meta: None,
        };
        let value = serde_json::to_value(AgentProviderDto::from(&record)).unwrap();
        assert_eq!(value["pluginProviderId"], "x");
        assert_eq!(value["baseUrl"], "http://127.0.0.1:37123/plugin/x/v1");
        assert_eq!(value["apiFormat"], "openai_chat");
        assert_eq!(value["defaultModel"], "m");
        assert_eq!(value["models"][0]["id"], "m");
        assert_eq!(value["notes"], "team channel");
    }

    #[test]
    fn old_records_without_the_plugin_link_still_parse() {
        let value = serde_json::json!({
            "id": "old",
            "name": "Old",
            "base_url": "https://example.com/v1",
            "api_key": "k",
            "default_model": "m",
            "models": []
        });
        let record: AgentProviderRecord = serde_json::from_value(value).unwrap();
        assert!(record.plugin_provider_id.is_none());
        assert_eq!(record.api_format, DEFAULT_AGENT_API_FORMAT);
        assert!(record.notes.is_empty());
    }

    #[test]
    fn provider_notes_are_trimmed_on_create_and_returned_by_the_dto() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut input = provider_input("With notes", "openai_chat", "", &["m1"]);
        input.notes = Some("  team channel  ".to_string());

        let record = create_agent_provider(&db, "agent_notes", &input).unwrap();

        assert_eq!(record.notes, "team channel");
        assert_eq!(AgentProviderDto::from(&record).notes, "team channel");
    }

    #[test]
    fn provider_notes_survive_an_update_that_omits_them() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut input = provider_input("With notes", "openai_chat", "", &["m1"]);
        input.notes = Some("team channel".to_string());
        let record = create_agent_provider(&db, "agent_notes", &input).unwrap();

        let mut update = provider_input("With notes", "openai_chat", "", &["m1"]);
        update.notes = None;
        let updated = update_agent_provider(&db, "agent_notes", &record.id, &update).unwrap();

        assert_eq!(updated.notes, "team channel");
    }

    #[test]
    fn provider_notes_can_be_cleared_with_an_explicit_empty_string() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let mut input = provider_input("With notes", "openai_chat", "", &["m1"]);
        input.notes = Some("team channel".to_string());
        let record = create_agent_provider(&db, "agent_notes", &input).unwrap();

        let mut update = provider_input("With notes", "openai_chat", "", &["m1"]);
        update.notes = Some(String::new());
        let updated = update_agent_provider(&db, "agent_notes", &record.id, &update).unwrap();

        assert!(updated.notes.is_empty());
    }

    #[test]
    fn api_format_defaults_to_openai_chat_and_accepts_known_wire_protocols() {
        assert_eq!(normalize_api_format("").unwrap(), "openai_chat");
        assert_eq!(normalize_api_format("openai/responses").unwrap(), "openai_responses");
        assert_eq!(normalize_api_format("Anthropic").unwrap(), "anthropic");
        assert_eq!(normalize_api_format("gemini-native").unwrap(), "gemini");
        assert!(normalize_api_format("grpc").is_err());
    }

    fn provider_input(
        name: &str,
        api_format: &str,
        default_model: &str,
        models: &[&str],
    ) -> AgentProviderInput {
        AgentProviderInput {
            name: name.to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key: "k".to_string(),
            api_format: api_format.to_string(),
            default_model: default_model.to_string(),
            models: models
                .iter()
                .map(|id| AgentModelDto {
                    id: id.to_string(),
                    ..AgentModelDto::default()
                })
                .collect(),
            notes: None,
            meta: None,
        }
    }

    #[test]
    fn catalog_models_single_mode_publishes_only_the_applied_provider() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let applied =
            create_agent_provider(&db, "agent_a", &provider_input("A", "anthropic", "", &["m1"]))
                .unwrap();
        create_agent_provider(&db, "agent_a", &provider_input("B", "openai_chat", "", &["m2"]))
            .unwrap();
        set_applied_agent_provider(&db, "agent_a", Some(&applied.id)).unwrap();

        let single = catalog_models(&db, "agent_a", false).unwrap();
        assert_eq!(
            single.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(),
            vec!["m1"]
        );

        let failover = catalog_models(&db, "agent_a", true).unwrap();
        assert_eq!(
            failover.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(),
            vec!["m1", "m2"]
        );
    }

    #[test]
    fn builtin_install_state_defaults_to_uninstalled() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        assert!(!is_builtin_agent_installed(&db, "antigravity_app").unwrap());
    }

    /// Install and uninstall write both flags; disabling only writes `enabled`.
    /// This mirrors `plugins_agents_install` / `plugins_agents_uninstall` and
    /// the existing enable switch.
    #[test]
    fn installing_enabling_and_uninstalling_track_two_independent_flags() {
        let db = SqliteDbState::in_memory_for_test().unwrap();

        set_builtin_agent_installed(&db, "antigravity_app", true).unwrap();
        set_agent_enabled(&db, "antigravity_app", true).unwrap();
        assert!(is_builtin_agent_installed(&db, "antigravity_app").unwrap());
        assert!(is_agent_enabled(&db, "antigravity_app").unwrap());

        // Disabling an installed agent must not uninstall it.
        set_agent_enabled(&db, "antigravity_app", false).unwrap();
        assert!(is_builtin_agent_installed(&db, "antigravity_app").unwrap());
        assert!(!is_agent_enabled(&db, "antigravity_app").unwrap());

        // Uninstalling resets both flags.
        set_builtin_agent_installed(&db, "antigravity_app", false).unwrap();
        set_agent_enabled(&db, "antigravity_app", false).unwrap();
        assert!(!is_builtin_agent_installed(&db, "antigravity_app").unwrap());
        assert!(!is_agent_enabled(&db, "antigravity_app").unwrap());
    }

    #[test]
    fn official_account_index_defaults_to_zero() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        assert_eq!(
            official_account_index_for_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE).unwrap(),
            0
        );
    }

    #[test]
    fn official_account_index_is_stored_once_per_provider_scope() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        set_official_account_index_for_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE, 3).unwrap();

        // Both agents resolve the same provider scope, so the write is
        // immediately shared and there is exactly one storage row.
        assert_eq!(
            official_account_index_for_scope(&db, &ANTIGRAVITY_SHARED_PROVIDER_SCOPE).unwrap(),
            3
        );
        let rows = db
            .with_conn(|conn| db_list(conn, agent_state_table(), None))
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], "scope:agent:antigravity");
        // The shared record must not be reported as an agent.
        assert!(load_agent_enabled_map(&db).unwrap().is_empty());
    }

    #[test]
    fn negative_official_account_index_is_clamped_to_zero() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        set_official_account_index_for_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE, -2).unwrap();
        assert_eq!(
            official_account_index_for_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE).unwrap(),
            0
        );
    }

    #[test]
    fn legacy_agent_official_account_index_is_read_until_migrated() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        put_row(
            &db,
            agent_state_table(),
            "antigravity_app",
            json!({ "agent_id": "antigravity_app", "official_account_index": 4 }),
        );

        assert_eq!(
            official_account_index_for_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE).unwrap(),
            4
        );
    }

    #[test]
    fn setting_installed_does_not_touch_the_enable_switch() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        set_agent_enabled(&db, "antigravity_app", false).unwrap();

        set_builtin_agent_installed(&db, "antigravity_app", true).unwrap();

        assert!(is_builtin_agent_installed(&db, "antigravity_app").unwrap());
        assert!(!is_agent_enabled(&db, "antigravity_app").unwrap());
    }

    #[test]
    fn agents_sharing_a_provider_scope_share_rows_and_applied_state() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let scope = "agent:shared_family";

        let created =
            create_agent_provider_in_scope(&db, scope, &provider_input("A", "openai_chat", "", &["m1"]))
                .unwrap();
        let from_other_agent = list_agent_providers_in_scope(&db, "agent:shared_family").unwrap();
        assert_eq!(from_other_agent.len(), 1);
        assert_eq!(from_other_agent[0].id, created.id);

        set_applied_agent_provider_in_scope(&db, scope, Some(&created.id)).unwrap();
        let applied = applied_agent_provider_in_scope(&db, scope).unwrap().unwrap();
        assert_eq!(applied.id, created.id);

        // Legacy wrappers still map to the per-agent `agent:<id>` scope.
        assert!(list_agent_providers(&db, "unrelated_agent").unwrap().is_empty());
        assert!(list_agent_providers_in_scope(&db, "agent:shared_family")
            .unwrap()
            .len()
            == 1);
    }

    fn put_row(db: &SqliteDbState, table: impl Into<ScopedTable>, id: &str, value: Value) {
        let table = table.into();
        db.with_conn(|conn| db_put(conn, table.clone(), id, &value))
            .unwrap();
    }

    fn list_ids(db: &SqliteDbState, table: impl Into<ScopedTable>) -> Vec<String> {
        let table = table.into();
        db.with_conn(|conn| db_list(conn, table, None))
            .unwrap()
            .into_iter()
            .filter_map(|value| {
                value
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    }

    #[test]
    fn antigravity_migration_moves_providers_without_losing_fields() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let legacy_table = provider_table_for_scope(LEGACY_ANTIGRAVITY_AGENT_SCOPE);
        let target_table = provider_table_for_scope(ANTIGRAVITY_SHARED_PROVIDER_SCOPE);
        put_row(
            &db,
            legacy_table.clone(),
            "p1",
            json!({
                "id": "p1",
                "name": "Legacy channel",
                "base_url": "https://example.com/v1",
                "api_key": "secret",
                "api_format": "openai_chat",
                "default_model": "m1",
                "models": [],
                "notes": "kept note",
                "is_applied": true,
                "is_disabled": false,
                "sort_index": 3,
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-02T00:00:00Z",
                "meta": { "customHeaders": { "set": [] } }
            }),
        );
        // The shared scope already owns a row with the same id: it must win,
        // and the legacy duplicate must still be removed.
        put_row(
            &db,
            target_table.clone(),
            "p2",
            json!({
                "id": "p2",
                "name": "Target wins",
                "base_url": "https://example.com/v1",
                "api_key": "k",
                "api_format": "openai_chat",
                "default_model": "m",
                "models": [],
                "notes": "",
                "is_applied": false,
                "is_disabled": false,
                "sort_index": 0
            }),
        );
        put_row(
            &db,
            legacy_table.clone(),
            "p2",
            json!({
                "id": "p2",
                "name": "Legacy conflict",
                "base_url": "https://example.com/v1",
                "api_key": "k",
                "api_format": "openai_chat",
                "default_model": "m",
                "models": [],
                "notes": "",
                "is_applied": false,
                "is_disabled": false,
                "sort_index": 0
            }),
        );

        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        let moved = list_agent_providers_in_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE).unwrap();
        let legacy_provider = moved.iter().find(|row| row.id == "p1").unwrap();
        assert_eq!(legacy_provider.notes, "kept note");
        assert!(legacy_provider.is_applied);
        assert_eq!(legacy_provider.sort_index, 3);
        assert!(legacy_provider.meta.is_some());
        assert_eq!(
            moved.iter().find(|row| row.id == "p2").unwrap().name,
            "Target wins"
        );
        assert!(list_ids(&db, legacy_table.clone()).is_empty());

        // The second pass must not copy anything again.
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();
        assert_eq!(
            list_agent_providers_in_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE)
                .unwrap()
                .len(),
            2
        );
        assert!(list_ids(&db, legacy_table).is_empty());
    }

    #[test]
    fn antigravity_migration_merges_native_prompts_and_deletes_the_old_rows() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let legacy_table = prompt_table_for_scope(LEGACY_ANTIGRAVITY_AGENT_SCOPE);
        let native_table = prompt_table_for_scope(NATIVE_ANTIGRAVITY_PROMPT_SCOPE);
        let target_table = prompt_table_for_scope(ANTIGRAVITY_SHARED_PROMPT_SCOPE);
        put_row(
            &db,
            legacy_table.clone(),
            "plugin-prompt",
            json!({
                "name": "Plugin preset",
                "content": "# Plugin",
                "is_applied": true,
                "sort_index": 0
            }),
        );
        put_row(
            &db,
            native_table.clone(),
            "native-prompt",
            json!({
                "name": "Native preset",
                "content": "# Native",
                "is_applied": true,
                "sort_index": 1,
                "target_file": "GEMINI.md",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-02T00:00:00Z"
            }),
        );

        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        // Both presets move; the native one loses `is_applied` because the
        // target already had an applied row. All other fields are preserved.
        let mut target_ids = list_ids(&db, target_table.clone());
        target_ids.sort();
        assert_eq!(target_ids, vec!["native-prompt", "plugin-prompt"]);
        let native = db
            .with_conn(|conn| db_get(conn, target_table.clone(), "native-prompt"))
            .unwrap()
            .unwrap();
        assert_eq!(native["is_applied"], false);
        assert_eq!(native["target_file"], "GEMINI.md");
        assert_eq!(native["sort_index"], 1);
        assert_eq!(native["created_at"], "2026-01-01T00:00:00Z");
        assert_eq!(native["updated_at"], "2026-01-02T00:00:00Z");
        assert!(list_ids(&db, legacy_table).is_empty());
        assert!(list_ids(&db, native_table.clone()).is_empty());

        // A second run is a no-op.
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();
        assert_eq!(list_ids(&db, target_table.clone()).len(), 2);
        assert!(list_ids(&db, native_table.clone()).is_empty());

        // Identical name+content is skipped, but the native row is still
        // deleted.
        let db = SqliteDbState::in_memory_for_test().unwrap();
        put_row(
            &db,
            target_table.clone(),
            "shared-copy",
            json!({ "name": "Same", "content": "# Same", "is_applied": true }),
        );
        put_row(
            &db,
            native_table.clone(),
            "native-copy",
            json!({ "name": "Same", "content": "# Same", "is_applied": false }),
        );
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();
        assert_eq!(list_ids(&db, target_table.clone()), vec!["shared-copy"]);
        assert!(list_ids(&db, native_table).is_empty());
    }

    #[test]
    fn antigravity_migration_moves_accounts_dedupes_and_cleans_native_tables() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let native_accounts = DbTable::CliOfficialAccount(Cli::Antigravity);
        let target_accounts = antigravity_account_table();
        let native_providers = DbTable::CliProvider(Cli::Antigravity);
        let native_common = DbTable::CliConfig(Cli::Antigravity, CliConfigKind::Common);

        put_row(
            &db,
            native_accounts.clone(),
            "__local__",
            json!({ "kind": "local", "auth_snapshot": "local-blob", "provider_id": "p0" }),
        );
        put_row(
            &db,
            native_accounts.clone(),
            "native-a",
            json!({
                "name": "Alice", "email": "Alice@Example.com", "kind": "oauth",
                "auth_snapshot": "blob-a", "provider_id": "p0", "sort_index": 1,
                "is_applied": true, "custom": { "keep": true }
            }),
        );
        put_row(
            &db,
            native_accounts.clone(),
            "native-dup",
            json!({
                "name": "Alice duplicate", "email": "alice@example.com", "kind": "oauth",
                "auth_snapshot": "blob-dup", "provider_id": "p0"
            }),
        );
        put_row(
            &db,
            native_accounts.clone(),
            "native-b",
            json!({
                "name": "Bob", "email": "bob@example.com", "kind": "oauth",
                "auth_snapshot": "blob-b", "provider_id": "p0", "is_applied": true
            }),
        );
        put_row(
            &db,
            native_providers.clone(),
            "provider-1",
            json!({ "name": "Native provider" }),
        );
        put_row(
            &db,
            native_common.clone(),
            "common",
            json!({ "root_dir": "/native" }),
        );

        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        // Local is moved once; `provider_id` is dropped, everything else kept.
        let local = db
            .with_conn(|conn| db_get(conn, target_accounts.clone(), "__local__"))
            .unwrap()
            .unwrap();
        assert_eq!(local["auth_snapshot"], "local-blob");
        assert!(local.get("provider_id").is_none());

        // Alice wins, duplicate e-mail is skipped, Bob is forced inactive
        // because Alice is already applied in the target scope.
        let alice = db
            .with_conn(|conn| db_get(conn, target_accounts.clone(), "native-a"))
            .unwrap()
            .unwrap();
        assert_eq!(alice["is_applied"], true);
        assert_eq!(alice["custom"]["keep"], true);
        assert!(alice.get("provider_id").is_none());
        let bob = db
            .with_conn(|conn| db_get(conn, target_accounts.clone(), "native-b"))
            .unwrap()
            .unwrap();
        assert_eq!(bob["is_applied"], false);
        assert!(db
            .with_conn(|conn| db_get(conn, target_accounts.clone(), "native-dup"))
            .unwrap()
            .is_none());

        // Old rows and native provider/common tables are gone.
        assert!(list_ids(&db, native_accounts.clone()).is_empty());
        assert!(list_ids(&db, native_providers.clone()).is_empty());
        assert!(list_ids(&db, native_common.clone()).is_empty());

        // Native account migration auto-installs the CLI plugin once.
        let cli_record = db
            .with_conn(|conn| db_get(conn, agent_state_table(), "antigravity_cli"))
            .unwrap()
            .unwrap();
        assert_eq!(cli_record["installed"], true);
        assert_eq!(cli_record["enabled"], true);

        // Second run has no side effects, including no timestamp churn on the
        // migrated rows.
        let local_updated_at = local["updated_at"].clone();
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();
        let local_after = db
            .with_conn(|conn| db_get(conn, target_accounts.clone(), "__local__"))
            .unwrap()
            .unwrap();
        assert_eq!(local_after["updated_at"], local_updated_at);
        assert_eq!(list_ids(&db, target_accounts).len(), 3);
        assert!(list_ids(&db, native_accounts).is_empty());
    }

    #[test]
    fn antigravity_migration_installs_the_cli_for_native_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        put_row(
            &db,
            prompt_table_for_scope(NATIVE_ANTIGRAVITY_PROMPT_SCOPE),
            "native-prompt",
            json!({ "name": "Native", "content": "# Native", "is_applied": true }),
        );

        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        let cli = db
            .with_conn(|conn| db_get(conn, agent_state_table(), "antigravity_cli"))
            .unwrap()
            .unwrap();
        assert_eq!(cli["installed"], true);
        assert_eq!(cli["enabled"], true);
        assert!(is_builtin_agent_installed(&db, "antigravity_cli").unwrap());
    }

    #[test]
    fn antigravity_migration_respects_an_explicit_cli_uninstall() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        put_row(
            &db,
            DbTable::CliOfficialAccount(Cli::Antigravity),
            "native-a",
            json!({ "name": "Alice", "kind": "oauth", "is_applied": false }),
        );
        put_row(
            &db,
            agent_state_table(),
            "antigravity_cli",
            json!({ "agent_id": "antigravity_cli", "installed": false, "enabled": false }),
        );

        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        let record = db
            .with_conn(|conn| db_get(conn, agent_state_table(), "antigravity_cli"))
            .unwrap()
            .unwrap();
        assert_eq!(record["installed"], false);
        assert_eq!(record["enabled"], false);
    }

    #[test]
    fn antigravity_migration_moves_prompt_only_install_and_shared_index() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let native_table = prompt_table_for_scope(NATIVE_ANTIGRAVITY_PROMPT_SCOPE);
        put_row(
            &db,
            native_table.clone(),
            "native-prompt",
            json!({ "name": "Native", "content": "# Native", "is_applied": true }),
        );
        put_row(
            &db,
            agent_state_table(),
            "antigravity_app",
            json!({
                "agent_id": "antigravity_app",
                "installed": true,
                "enabled": true,
                "official_account_index": 2
            }),
        );
        put_row(
            &db,
            agent_state_table(),
            "antigravity_cli",
            json!({
                "agent_id": "antigravity_cli",
                "installed": false,
                "enabled": false,
                "official_account_index": 1
            }),
        );

        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        // A native prompt moved, but the CLI record already exists (an
        // explicit uninstall), so it is not reinstalled.
        let cli = db
            .with_conn(|conn| db_get(conn, agent_state_table(), "antigravity_cli"))
            .unwrap()
            .unwrap();
        assert_eq!(cli["installed"], false);

        // The first non-zero legacy index is moved to the shared key and both
        // old fields are cleared.
        assert_eq!(
            official_account_index_for_scope(&db, ANTIGRAVITY_SHARED_PROVIDER_SCOPE).unwrap(),
            2
        );
        for legacy_id in ["antigravity_app", "antigravity_cli"] {
            let record = db
                .with_conn(|conn| db_get(conn, agent_state_table(), legacy_id))
                .unwrap()
                .unwrap();
            assert!(record["official_account_index"].is_null());
        }

        let before = db
            .with_conn(|conn| db_get(conn, agent_state_table(), "scope:agent:antigravity"))
            .unwrap()
            .unwrap();
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();
        let after = db
            .with_conn(|conn| db_get(conn, agent_state_table(), "scope:agent:antigravity"))
            .unwrap()
            .unwrap();
        assert_eq!(before["updated_at"], after["updated_at"]);
    }

    #[test]
    fn antigravity_migration_moves_the_takeover_directory_with_backups() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let paths = ProxyGatewayPaths::new(temp.path().join("app-data"));
        let legacy_dir = paths.agent_cli_dir(LEGACY_ANTIGRAVITY_TAKEOVER_SCOPE);
        std::fs::create_dir_all(legacy_dir.join("backups")).unwrap();
        std::fs::write(
            legacy_dir.join("manifest.json"),
            json!({
                "schemaVersion": 1,
                "managedBy": "ai-toolbox-agent-cli",
                "agentId": "antigravity_app",
                "agentName": "Antigravity",
                "enabled": true,
                "baseOrigin": "http://127.0.0.1:3425",
                "model": "m",
                "providerScope": "agent:antigravity_app",
                "takeoverScope": "antigravity_app",
                "createdAt": "2026-01-01T00:00:00Z",
                "updatedAt": "2026-01-01T00:00:00Z",
                "files": []
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(legacy_dir.join("backups/main.bak"), "{\"keep\":1}").unwrap();

        migrate_antigravity_shared_scopes(&db, &paths).unwrap();

        let target_dir = paths.agent_cli_dir(ANTIGRAVITY_SHARED_TAKEOVER_SCOPE);
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(target_dir.join("manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["providerScope"], ANTIGRAVITY_SHARED_PROVIDER_SCOPE);
        assert_eq!(manifest["takeoverScope"], ANTIGRAVITY_SHARED_TAKEOVER_SCOPE);
        assert_eq!(
            std::fs::read_to_string(target_dir.join("backups/main.bak")).unwrap(),
            "{\"keep\":1}"
        );
        assert!(!legacy_dir.exists());

        // The second pass sees the new manifest and does nothing.
        migrate_antigravity_shared_scopes(&db, &paths).unwrap();
        assert!(target_dir.join("manifest.json").is_file());
        assert!(!legacy_dir.exists());
    }

    #[test]
    fn catalog_models_single_mode_falls_back_to_the_default_model() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let applied = create_agent_provider(
            &db,
            "agent_b",
            &provider_input("A", "openai_chat", "only/model", &[]),
        )
        .unwrap();
        set_applied_agent_provider(&db, "agent_b", Some(&applied.id)).unwrap();

        let models = catalog_models(&db, "agent_b", false).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "only/model");
    }

    #[test]
    fn agent_model_thinking_fields_normalize_and_persist() {
        assert_eq!(
            normalize_reasoning_efforts(["MAX", " low ", "bogus", "xhigh", "low"]),
            vec!["low", "xhigh", "max"]
        );
        assert_eq!(
            normalize_default_effort(Some(" HIGH "), &["low".to_string(), "high".to_string()]),
            Some("high".to_string())
        );
        assert_eq!(
            normalize_default_effort(Some("max"), &["low".to_string(), "high".to_string()]),
            None
        );
        assert_eq!(normalize_default_effort(Some("max"), &[]), Some("max".to_string()));
        assert_eq!(normalize_default_effort(Some("bogus"), &[]), None);

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let created = create_agent_provider(
            &db,
            "agent_b",
            &provider_input("A", "openai_chat", "m1", &["m1"]),
        )
        .unwrap();

        let mut input = provider_input("A", "openai_chat", "m1", &[]);
        input.models = vec![AgentModelDto {
            id: "m1".to_string(),
            name: "M1".to_string(),
            supports_thinking: false,
            reasoning_efforts: vec![
                "MAX".to_string(),
                " low ".to_string(),
                "bogus".to_string(),
                "max".to_string(),
            ],
            default_effort: Some("MAX".to_string()),
            ..AgentModelDto::default()
        }];
        let updated =
            update_agent_provider(&db, "agent_b", &created.id, &input).unwrap();
        assert!(updated.models[0].supports_thinking);
        assert_eq!(updated.models[0].reasoning_efforts, vec!["low", "max"]);
        assert_eq!(updated.models[0].default_effort.as_deref(), Some("max"));

        let stored = db
            .with_conn(|conn| db_get(conn, provider_table_for_scope("agent:agent_b"), &created.id))
            .unwrap()
            .unwrap();
        assert_eq!(stored["models"][0]["reasoning_efforts"], json!(["low", "max"]));
        assert_eq!(stored["models"][0]["default_effort"], "max");

        // Explicit thinking-off clears both efforts and the default.
        let mut cleared_input = provider_input("A", "openai_chat", "m1", &[]);
        cleared_input.models = vec![AgentModelDto {
            id: "m1".to_string(),
            name: "M1".to_string(),
            supports_thinking: false,
            reasoning_efforts: Vec::new(),
            default_effort: Some("high".to_string()),
            ..AgentModelDto::default()
        }];
        let cleared =
            update_agent_provider(&db, "agent_b", &created.id, &cleared_input).unwrap();
        assert!(!cleared.models[0].supports_thinking);
        assert!(cleared.models[0].reasoning_efforts.is_empty());
        assert_eq!(cleared.models[0].default_effort, None);

        // Records written before these fields existed deserialize unchanged.
        let legacy: AgentModelRecord = serde_json::from_value(json!({
            "id": "legacy",
            "name": "Legacy",
            "supports_thinking": true
        }))
        .unwrap();
        assert!(legacy.reasoning_efforts.is_empty());
        assert_eq!(legacy.default_effort, None);
    }

    #[test]
    fn gateway_agent_model_json_respects_thinking_off_and_effort_priorities() {
        // A user thinking-off switch must not be overridden by the preset
        // catalog's reasoning capability.
        let thinking_off = AgentModelRecord {
            id: "gemini-4-neon".to_string(),
            supports_thinking: false,
            ..AgentModelRecord::default()
        };
        let off_value = gateway_agent_model_json(&thinking_off, Some(&["high".to_string()]));
        assert_eq!(off_value["supportsThinking"], false);
        assert_eq!(off_value["efforts"], json!([]));
        assert_eq!(off_value["defaultEffort"], Value::Null);

        // Explicit record efforts win over route-card efforts and normalize.
        let explicit = AgentModelRecord {
            id: "gemini-4-neon".to_string(),
            supports_thinking: true,
            reasoning_efforts: vec!["HIGH".to_string(), "low".to_string(), "bogus".to_string()],
            default_effort: Some("high".to_string()),
            ..AgentModelRecord::default()
        };
        let explicit_value = gateway_agent_model_json(
            &explicit,
            Some(&["max".to_string(), "xhigh".to_string()]),
        );
        assert_eq!(explicit_value["efforts"], json!(["low", "high"]));
        assert_eq!(explicit_value["defaultEffort"], "high");

        // Live route-card efforts apply when the record declares none.
        let router_model = AgentModelRecord {
            id: "router-model".to_string(),
            supports_thinking: true,
            ..AgentModelRecord::default()
        };
        let router_value = gateway_agent_model_json(
            &router_model,
            Some(&["XHIGH".to_string(), "none".to_string(), "low".to_string()]),
        );
        assert_eq!(router_value["efforts"], json!(["low", "xhigh"]));
        assert_eq!(router_value["defaultEffort"], Value::Null);

        // Preset variants provide the next priority, and a default outside the
        // final effort list is dropped.
        let preset_model = AgentModelRecord {
            id: "gemini-4-neon".to_string(),
            supports_thinking: true,
            default_effort: Some("max".to_string()),
            ..AgentModelRecord::default()
        };
        let preset_value = gateway_agent_model_json(&preset_model, None);
        assert_eq!(
            preset_value["efforts"],
            json!(["low", "medium", "high", "xhigh"])
        );
        assert_eq!(preset_value["defaultEffort"], Value::Null);

        let fallback_model = AgentModelRecord {
            id: "unknown-model-for-agent-catalog".to_string(),
            supports_thinking: true,
            default_effort: Some("medium".to_string()),
            ..AgentModelRecord::default()
        };
        let fallback_value = gateway_agent_model_json(&fallback_model, None);
        assert_eq!(fallback_value["efforts"], json!(["low", "medium", "high"]));
        assert_eq!(fallback_value["defaultEffort"], "medium");
    }

    #[test]
    fn gateway_provider_models_json_uses_live_router_routes_and_route_efforts() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let provider = upsert_plugin_provider_in_scope(
            &db,
            "agent:antigravity",
            "model-router",
            "Router",
            "http://127.0.0.1:37123/plugin/model-router/v1",
            vec![AgentModelRecord {
                id: "gemini-4-neon".to_string(),
                name: "Old Name".to_string(),
                supports_thinking: true,
                ..AgentModelRecord::default()
            }],
        )
        .unwrap();
        crate::plugins::model_router::upsert_model_route(
            &db,
            crate::plugins::model_router::PluginModelRouteUpsertInput {
                model_id: "gemini-4-neon".to_string(),
                display_name: Some("Gemini 4 Neon".to_string()),
                model_card: Some(crate::plugins::model_router::PluginModelRouteCard {
                    reasoning: true,
                    reasoning_efforts: vec![
                        "XHIGH".to_string(),
                        "low".to_string(),
                        "none".to_string(),
                    ],
                    ..Default::default()
                }),
                targets: Some(vec![crate::plugins::model_router::ModelRouteTargetInput {
                    provider_id: "demo-target".to_string(),
                    target_model: "upstream-model".to_string(),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();

        let models = gateway_provider_models_json(&db, &provider, None, &[]).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "gemini-4-neon");
        assert_eq!(models[0]["name"], "Gemini 4 Neon");
        assert_eq!(models[0]["supportsThinking"], true);
        assert_eq!(models[0]["efforts"], json!(["low", "xhigh"]));
        assert_eq!(models[0]["defaultEffort"], Value::Null);
    }

    #[test]
    fn gateway_provider_models_json_derives_new_live_router_route_thinking() {
        use crate::plugins::model_router::{
            upsert_model_route, ModelRouteTargetInput, PluginModelRouteCard,
            PluginModelRouteUpsertInput,
        };

        let db = SqliteDbState::in_memory_for_test().unwrap();
        let provider = upsert_plugin_provider_in_scope(
            &db,
            "agent:antigravity",
            "model-router",
            "Router",
            "http://127.0.0.1:37123/plugin/model-router/v1",
            vec![AgentModelRecord {
                id: "router-snapshot-off".to_string(),
                name: "Router Snapshot Off".to_string(),
                supports_thinking: false,
                ..AgentModelRecord::default()
            }],
        )
        .unwrap();
        let install_route = |model_id: &str, model_card: Option<PluginModelRouteCard>| {
            upsert_model_route(
                &db,
                PluginModelRouteUpsertInput {
                    model_id: model_id.to_string(),
                    model_card,
                    targets: Some(vec![ModelRouteTargetInput {
                        provider_id: "demo-target".to_string(),
                        target_model: "upstream-model".to_string(),
                        ..ModelRouteTargetInput::default()
                    }]),
                    ..PluginModelRouteUpsertInput::default()
                },
            )
            .unwrap();
        };

        // A new route (not in the stored snapshot) with card efforts must be
        // treated as thinking-capable instead of falling back to the synthetic
        // record's default `supports_thinking = false`.
        install_route(
            "router-card-efforts",
            Some(PluginModelRouteCard {
                reasoning_efforts: vec!["low".to_string(), "high".to_string()],
                ..PluginModelRouteCard::default()
            }),
        );
        // An unconfigured card falls back to the preset reasoning capability.
        install_route("gemini-4-neon", None);
        // A configured card that explicitly turns thinking off stays off.
        install_route(
            "router-card-thinking-off",
            Some(PluginModelRouteCard {
                context_limit: Some(128_000),
                ..PluginModelRouteCard::default()
            }),
        );
        // A local snapshot wins over the live card: explicit user thinking-off
        // remains off even when the card declares efforts.
        install_route(
            "router-snapshot-off",
            Some(PluginModelRouteCard {
                reasoning: true,
                reasoning_efforts: vec!["low".to_string(), "high".to_string()],
                ..PluginModelRouteCard::default()
            }),
        );

        let models = gateway_provider_models_json(&db, &provider, None, &[]).unwrap();
        assert_eq!(models.len(), 4);
        let find_model = |id: &str| {
            models
                .iter()
                .find(|model| model["id"] == id)
                .unwrap_or_else(|| panic!("missing model {id}: {models:?}"))
        };

        let card_efforts = find_model("router-card-efforts");
        assert_eq!(card_efforts["supportsThinking"], true);
        assert_eq!(card_efforts["efforts"], json!(["low", "high"]));

        let preset_model = find_model("gemini-4-neon");
        assert_eq!(preset_model["supportsThinking"], true);
        assert_eq!(
            preset_model["efforts"],
            json!(["low", "medium", "high", "xhigh"])
        );

        let card_thinking_off = find_model("router-card-thinking-off");
        assert_eq!(card_thinking_off["supportsThinking"], false);
        assert_eq!(card_thinking_off["efforts"], json!([]));

        let snapshot_off = find_model("router-snapshot-off");
        assert_eq!(snapshot_off["supportsThinking"], false);
        assert_eq!(snapshot_off["efforts"], json!([]));
        assert_eq!(snapshot_off["defaultEffort"], Value::Null);
    }

    #[test]
    fn agent_provider_is_model_router_checks_link_and_local_gateway_address() {
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        let record = |plugin_provider_id: Option<&str>,
                      meta: Option<Value>,
                      base_url: &str| AgentProviderRecord {
            plugin_provider_id: plugin_provider_id.map(str::to_string),
            meta,
            base_url: base_url.to_string(),
            ..AgentProviderRecord::default()
        };

        assert!(agent_provider_is_model_router(
            &record(
                Some("model-router"),
                None,
                "http://127.0.0.1:47123/plugin/model-router/v1"
            ),
            &addrs
        ));
        assert!(agent_provider_is_model_router(
            &record(
                None,
                Some(json!({ "pluginProvider": { "providerId": "model-router" } })),
                "https://api.example.com/v1"
            ),
            &addrs
        ));
        assert!(agent_provider_is_model_router(
            &record(
                None,
                Some(json!({
                    "plugin_provider": {
                        "provider_id": "other",
                        "plugin_spec": crate::plugins::model_router::MODEL_ROUTER_PLUGIN_SPEC
                    }
                })),
                "https://api.example.com/v1"
            ),
            &addrs
        ));
        assert!(agent_provider_is_model_router(
            &record(None, None, "http://127.0.0.1:37123/plugin/model-router/v1"),
            &addrs
        ));
        assert!(!agent_provider_is_model_router(
            &record(None, None, "http://192.0.2.10:37123/plugin/model-router/v1"),
            &addrs
        ));
        assert!(!agent_provider_is_model_router(
            &record(None, None, "http://127.0.0.1:47123/plugin/model-router/v1"),
            &addrs
        ));
        assert!(!agent_provider_is_model_router(
            &record(
                Some("other-provider"),
                None,
                "http://192.0.2.10:37123/plugin/model-router/v1"
            ),
            &addrs
        ));
    }

    #[test]
    fn gateway_provider_models_json_ignores_remote_model_router_urls() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        crate::plugins::model_router::upsert_model_route(
            &db,
            crate::plugins::model_router::PluginModelRouteUpsertInput {
                model_id: "live".to_string(),
                targets: Some(vec![crate::plugins::model_router::ModelRouteTargetInput {
                    provider_id: "demo-target".to_string(),
                    target_model: "upstream-model".to_string(),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        let create = |name: &str, base_url: &str| {
            let mut input = provider_input(name, "openai_chat", "snapshot", &["snapshot"]);
            input.base_url = base_url.to_string();
            create_agent_provider(&db, "agent_demo", &input).unwrap()
        };

        let remote = create("Remote", "http://192.0.2.10:37123/plugin/model-router/v1");
        let models = gateway_provider_models_json(&db, &remote, None, &addrs).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "snapshot");

        let other_port = create("Other port", "http://127.0.0.1:47123/plugin/model-router/v1");
        let models = gateway_provider_models_json(&db, &other_port, None, &addrs).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "snapshot");

        let local = create("Local", "http://127.0.0.1:37123/plugin/model-router/v1");
        let models = gateway_provider_models_json(&db, &local, None, &addrs).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "live");

        let linked = upsert_plugin_provider_in_scope(
            &db,
            "agent:agent_demo",
            "model-router",
            "Linked",
            "http://127.0.0.1:47123/plugin/model-router/v1",
            vec![AgentModelRecord {
                id: "snapshot".to_string(),
                name: "snapshot".to_string(),
                ..AgentModelRecord::default()
            }],
        )
        .unwrap();
        let models = gateway_provider_models_json(&db, &linked, None, &addrs).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "live");
    }

    #[test]
    fn root_compat_recognizes_local_short_root_paths_as_model_router() {
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        let record = |base_url: &str| AgentProviderRecord {
            base_url: base_url.to_string(),
            ..AgentProviderRecord::default()
        };

        for url in [
            "http://127.0.0.1:37123",
            "http://127.0.0.1:37123/v1",
            "http://127.0.0.1:37123/v1beta",
            "http://localhost:37123/v1beta##",
        ] {
            assert!(!agent_provider_is_model_router(&record(url), &addrs), "{url}");
            assert!(
                agent_provider_is_model_router_with_root_compat(&record(url), &addrs, true),
                "{url}"
            );
        }

        for rejected in [
            "http://127.0.0.1:37123/openai/v1",
            "http://127.0.0.1:37123/anthropic",
            "http://127.0.0.1:37123/mcp",
            "http://127.0.0.1:37123/v1/chat/completions",
            "http://192.0.2.10:37123/v1",
        ] {
            assert!(
                !agent_provider_is_model_router_with_root_compat(&record(rejected), &addrs, true),
                "{rejected}"
            );
        }
    }

    #[test]
    fn gateway_provider_models_json_honors_root_compat_for_local_root_urls() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        crate::plugins::model_router::upsert_model_route(
            &db,
            crate::plugins::model_router::PluginModelRouteUpsertInput {
                model_id: "live".to_string(),
                targets: Some(vec![crate::plugins::model_router::ModelRouteTargetInput {
                    provider_id: "demo-target".to_string(),
                    target_model: "upstream-model".to_string(),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        let addrs: Vec<SocketAddr> = vec!["127.0.0.1:37123".parse().unwrap()];
        let mut input = provider_input("Root", "openai_chat", "snapshot", &["snapshot"]);
        input.base_url = "http://127.0.0.1:37123/v1".to_string();
        let provider = create_agent_provider(&db, "agent_demo", &input).unwrap();

        let models = gateway_provider_models_json(&db, &provider, None, &addrs).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "snapshot");

        crate::plugins::store::set_model_router_settings_with_root_compat(
            &db,
            "adaptive",
            "disabled",
            1800,
            Some(true),
        )
        .unwrap();
        let models = gateway_provider_models_json(&db, &provider, None, &addrs).unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["id"], "live");
    }
}
