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

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::helpers::{
    db_create, db_delete, db_get, db_list, db_patch_fields, db_put, db_update_applied_status,
};
use crate::db::schema::{
    Cli, DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind, ScopedTable, TableScope,
};
use crate::db::SqliteDbState;

use super::AgentManifest;

fn provider_table(agent_id: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliProvider(Cli::Claude).name(),
        TableScope::dynamic_cli(format!("agent:{agent_id}")),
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

fn normalize_api_format(raw: &str) -> Result<String, String> {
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentModelRecord {
    pub id: String,
    pub name: String,
    pub max_context_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_images: bool,
    pub supports_thinking: bool,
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
                })
                .collect(),
            notes: record.notes.clone(),
            is_applied: record.is_applied,
            is_disabled: record.is_disabled,
            sort_index: record.sort_index,
            plugin_provider_id: record.plugin_provider_id.clone(),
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
                supports_thinking: model.supports_thinking,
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

/// Sort position of the official-account card inside the agent's provider
/// list. Missing records, missing fields and negative values all mean `0`.
pub fn official_account_index(db: &SqliteDbState, agent_id: &str) -> Result<i64, String> {
    let value = db.with_conn(|conn| db_get(conn, agent_state_table(), agent_id))?;
    let index = value
        .and_then(|record| {
            record
                .get("official_account_index")
                .and_then(Value::as_i64)
        })
        .unwrap_or(0);
    Ok(index.max(0))
}

/// Persist only the official-account card position. Existing `enabled` /
/// `installed` flags are preserved by patching the one field.
pub fn set_agent_official_account_index(
    db: &SqliteDbState,
    agent_id: &str,
    index: i64,
) -> Result<(), String> {
    let index = index.max(0);
    db.with_conn(|conn| {
        if db_get(conn, agent_state_table(), agent_id)?.is_some() {
            db_patch_fields(
                conn,
                agent_state_table(),
                agent_id,
                &[("official_account_index", json!(index))],
            )
            .map(|_| ())
        } else {
            db_put(
                conn,
                agent_state_table(),
                agent_id,
                &json!({ "agent_id": agent_id, "official_account_index": index }),
            )
        }
    })
}

// ---- Providers --------------------------------------------------------------

pub fn list_agent_providers(
    db: &SqliteDbState,
    agent_id: &str,
) -> Result<Vec<AgentProviderRecord>, String> {
    let order = OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("created_at", OrderDirection::Asc)?,
    ]);
    let values = db.with_conn(|conn| db_list(conn, provider_table(agent_id), Some(&order)))?;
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
    let value = db.with_conn(|conn| db_get(conn, provider_table(agent_id), provider_id))?;
    value
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|error| format!("Invalid agent provider record: {error}"))
        })
        .transpose()
}

pub fn create_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    input: &AgentProviderInput,
) -> Result<AgentProviderRecord, String> {
    let normalized = input.normalized()?;
    let sort_index = list_agent_providers(db, agent_id)?
        .iter()
        .map(|provider| provider.sort_index)
        .max()
        .unwrap_or(-1)
        + 1;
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
    };
    let value = serde_json::to_value(&record)
        .map_err(|error| format!("Failed to encode provider: {error}"))?;
    let created = db.with_conn(|conn| db_create(conn, provider_table(agent_id), &value))?;
    serde_json::from_value(created).map_err(|error| format!("Invalid provider record: {error}"))
}

pub fn update_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
    input: &AgentProviderInput,
) -> Result<AgentProviderRecord, String> {
    let Some(existing) = get_agent_provider(db, agent_id, provider_id)? else {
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
    };
    let value = serde_json::to_value(&record)
        .map_err(|error| format!("Failed to encode provider: {error}"))?;
    db.with_conn(|conn| db_put(conn, provider_table(agent_id), provider_id, &value))?;
    Ok(record)
}

pub fn delete_agent_provider(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
) -> Result<bool, String> {
    db.with_conn(|conn| db_delete(conn, provider_table(agent_id), provider_id))
}

pub fn set_agent_provider_disabled(
    db: &SqliteDbState,
    agent_id: &str,
    provider_id: &str,
    disabled: bool,
) -> Result<(), String> {
    db.with_conn(|conn| {
        db_patch_fields(
            conn,
            provider_table(agent_id),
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
    let now = chrono::Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, provider_table(agent_id), provider_id, &now)
    })
}

pub fn reorder_agent_providers(
    db: &SqliteDbState,
    agent_id: &str,
    ordered_ids: &[String],
) -> Result<(), String> {
    db.with_conn(|conn| {
        for (index, id) in ordered_ids.iter().enumerate() {
            db_patch_fields(
                conn,
                provider_table(agent_id),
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
    Ok(list_agent_providers(db, agent_id)?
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
    let providers = list_agent_providers(db, agent_id)?;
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
    let existing = list_agent_providers(db, agent_id)?
        .into_iter()
        .find(|provider| provider.plugin_provider_id.as_deref() == Some(plugin_provider_id));
    let default_model = models.first().map(|model| model.id.clone()).unwrap_or_default();
    let record = AgentProviderRecord {
        id: existing.as_ref().map(|row| row.id.clone()).unwrap_or_default(),
        name: name.to_string(),
        base_url: base_url.to_string(),
        api_key: crate::plugins::cli_integration::PLUGIN_API_KEY.to_string(),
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
            .unwrap_or_else(|| list_agent_providers(db, agent_id).map(|rows| rows.len()).unwrap_or(0) as i64),
        plugin_provider_id: Some(plugin_provider_id.to_string()),
    };
    if let Some(existing) = existing {
        let value = serde_json::to_value(&record)
            .map_err(|error| format!("Failed to encode provider: {error}"))?;
        db.with_conn(|conn| db_put(conn, provider_table(agent_id), &existing.id, &value))?;
        Ok(record)
    } else {
        let value = serde_json::to_value(&record)
            .map_err(|error| format!("Failed to encode provider: {error}"))?;
        let created = db.with_conn(|conn| db_create(conn, provider_table(agent_id), &value))?;
        serde_json::from_value(created)
            .map_err(|error| format!("Invalid provider record: {error}"))
    }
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
        assert_eq!(official_account_index(&db, "antigravity_app").unwrap(), 0);
    }

    #[test]
    fn setting_the_official_account_index_preserves_enabled_and_installed() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        set_builtin_agent_installed(&db, "antigravity_app", true).unwrap();
        set_agent_enabled(&db, "antigravity_app", true).unwrap();

        set_agent_official_account_index(&db, "antigravity_app", 3).unwrap();

        assert_eq!(official_account_index(&db, "antigravity_app").unwrap(), 3);
        assert!(is_builtin_agent_installed(&db, "antigravity_app").unwrap());
        assert!(is_agent_enabled(&db, "antigravity_app").unwrap());
    }

    #[test]
    fn negative_official_account_index_is_clamped_to_zero() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        set_agent_official_account_index(&db, "antigravity_app", -2).unwrap();
        assert_eq!(official_account_index(&db, "antigravity_app").unwrap(), 0);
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
}
