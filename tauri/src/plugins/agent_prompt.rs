//! Global prompt presets for plugin CLI agents.
//!
//! The prompt target file is declared by the manifest (`library.instructions`)
//! and gated by `capabilities.prompt`; without both, every command here fails
//! and the page renders no prompt section. Presets reuse the consolidated
//! `cli_config` table under the dynamic scope `agent:<id>`, so no schema
//! migration is needed and two agents can never see each other's presets.
//!
//! Semantics mirror the native CLIs (CodeBuddy is the reference):
//! - `list` synthesises a `__local__` row from the live file when the DB is
//!   empty, so an existing hand-written rules file is visible and adoptable;
//! - create adds an unapplied preset; update rewrites the file only when the
//!   edited preset is the applied one;
//! - delete removes the DB row and keeps the file;
//! - apply clears every applied flag in the scope and writes the file;
//! - disable clears every applied flag and empties the file;
//! - saveLocal adopts the live file as a new preset and applies it.

use std::path::{Path, PathBuf};

use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::Emitter;

use crate::coding::db_new_id;
use crate::coding::local_bridge::{LOCAL_CONFIG_ID, LOCAL_CONFIG_NAME};
use crate::coding::prompt_file::{read_prompt_content_file, write_prompt_content_file};
use crate::db::helpers::{
    db_delete, db_get, db_list, db_max_i64, db_patch_fields, db_put, db_update_applied_status,
};
use crate::db::schema::{
    Cli, CliConfigKind, DbTable, JsonFieldPath, OrderDirection, OrderField, OrderSpec, ScopedTable,
    TableScope,
};
use crate::db::SqliteDbState;
use crate::plugins::agent_commands;
use crate::plugins::agent_rt;
use crate::plugins::PluginManagerState;

const PROMPT_PRODUCT_NAME: &str = "Agent CLI";

/// Every preset row of one agent lives in this dynamic scope.
fn prompt_table(agent_id: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt).name(),
        TableScope::dynamic_cli_kind(format!("agent:{agent_id}"), CliConfigKind::Prompt.as_str()),
    )
}

fn prompt_order() -> Result<OrderSpec, String> {
    Ok(OrderSpec::new(vec![
        OrderField::json_integer("sort_index", OrderDirection::Asc)?,
        OrderField::json_text("name", OrderDirection::Asc)?,
    ]))
}

/// Persisted shape. Keys stay snake_case to match the native preset rows.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct AgentPromptRecord {
    name: String,
    content: String,
    is_applied: bool,
    sort_index: Option<i64>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

impl AgentPromptRecord {
    fn from_value(value: Value) -> Result<(String, Self), String> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let record = serde_json::from_value(value)
            .map_err(|error| format!("Invalid agent prompt record: {error}"))?;
        Ok((id, record))
    }

    fn to_value(&self) -> Value {
        json!({
            "name": self.name,
            "content": self.content,
            "is_applied": self.is_applied,
            "sort_index": self.sort_index,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }

    fn into_dto(self, id: String) -> AgentPromptConfigDto {
        AgentPromptConfigDto {
            id,
            name: self.name,
            content: self.content,
            is_applied: self.is_applied,
            sort_index: self.sort_index,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Frontend DTO (camelCase). No target-file field: the manifest owns it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPromptConfigDto {
    pub id: String,
    pub name: String,
    pub content: String,
    pub is_applied: bool,
    pub sort_index: Option<i64>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPromptConfigInput {
    pub id: Option<String>,
    pub name: String,
    pub content: String,
}

fn get_prompt(
    db: &SqliteDbState,
    agent_id: &str,
    prompt_id: &str,
) -> Result<Option<AgentPromptRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, prompt_table(agent_id), prompt_id))?;
    value
        .map(|value| AgentPromptRecord::from_value(value).map(|(_, record)| record))
        .transpose()
}

fn next_sort_index(db: &SqliteDbState, agent_id: &str) -> Result<i64, String> {
    db.with_conn(|conn| {
        Ok(db_max_i64(
            conn,
            prompt_table(agent_id),
            &JsonFieldPath::new("sort_index")?,
        )?
        .map(|value| value + 1)
        .unwrap_or(0))
    })
}

fn local_prompt_dto(content: String) -> AgentPromptConfigDto {
    AgentPromptConfigDto {
        id: LOCAL_CONFIG_ID.to_string(),
        name: LOCAL_CONFIG_NAME.to_string(),
        content,
        is_applied: true,
        sort_index: None,
        created_at: None,
        updated_at: None,
    }
}

fn list_prompt_configs(
    db: &SqliteDbState,
    agent_id: &str,
    target: &Path,
) -> Result<Vec<AgentPromptConfigDto>, String> {
    let order = prompt_order()?;
    let values = db.with_conn(|conn| db_list(conn, prompt_table(agent_id), Some(&order)))?;
    let configs = values
        .into_iter()
        .map(|value| AgentPromptRecord::from_value(value).map(|(id, record)| record.into_dto(id)))
        .collect::<Result<Vec<_>, _>>()?;
    if !configs.is_empty() {
        return Ok(configs);
    }
    match read_prompt_content_file(target, PROMPT_PRODUCT_NAME)? {
        Some(content) => Ok(vec![local_prompt_dto(content)]),
        None => Ok(Vec::new()),
    }
}

fn create_prompt_config(
    db: &SqliteDbState,
    agent_id: &str,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let now = Local::now().to_rfc3339();
    let record = AgentPromptRecord {
        name: input.name,
        content: input.content,
        is_applied: false,
        sort_index: Some(next_sort_index(db, agent_id)?),
        created_at: Some(now.clone()),
        updated_at: Some(now),
    };
    let id = db_new_id();
    db.with_conn(|conn| db_put(conn, prompt_table(agent_id), &id, &record.to_value()))?;
    Ok(record.into_dto(id))
}

fn update_prompt_config(
    db: &SqliteDbState,
    agent_id: &str,
    target: &Path,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let id = input
        .id
        .clone()
        .ok_or_else(|| "ID is required for update".to_string())?;
    let existing =
        get_prompt(db, agent_id, &id)?.ok_or_else(|| format!("Agent prompt '{id}' not found"))?;
    let record = AgentPromptRecord {
        name: input.name,
        content: input.content,
        is_applied: existing.is_applied,
        sort_index: existing.sort_index,
        created_at: existing.created_at,
        updated_at: Some(Local::now().to_rfc3339()),
    };
    db.with_conn(|conn| db_put(conn, prompt_table(agent_id), &id, &record.to_value()))?;
    if record.is_applied {
        write_prompt_content_file(target, Some(&record.content), PROMPT_PRODUCT_NAME)?;
    }
    Ok(record.into_dto(id))
}

fn delete_prompt_config(db: &SqliteDbState, agent_id: &str, prompt_id: &str) -> Result<(), String> {
    // Only the DB row goes away. The live file is the CLI's runtime state and
    // stays untouched, exactly like every native CLI's delete.
    db.with_conn(|conn| db_delete(conn, prompt_table(agent_id), prompt_id))
        .map(|_| ())
}

fn apply_prompt_config(
    db: &SqliteDbState,
    agent_id: &str,
    target: &Path,
    prompt_id: &str,
) -> Result<(), String> {
    let prompt = get_prompt(db, agent_id, prompt_id)?
        .ok_or_else(|| format!("Agent prompt '{prompt_id}' not found"))?;
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, prompt_table(agent_id), Some(prompt_id), &now)
    })?;
    write_prompt_content_file(target, Some(&prompt.content), PROMPT_PRODUCT_NAME)?;
    Ok(())
}

fn disable_prompt_config(
    db: &SqliteDbState,
    agent_id: &str,
    target: &Path,
    prompt_id: &str,
) -> Result<(), String> {
    // The id only gates the call (`GlobalPromptApi.disableConfig(configId)`);
    // disabling is global to the scope, like every native CLI.
    get_prompt(db, agent_id, prompt_id)?
        .ok_or_else(|| format!("Agent prompt '{prompt_id}' not found"))?;
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| db_update_applied_status(conn, prompt_table(agent_id), None, &now))?;
    write_prompt_content_file(target, None, PROMPT_PRODUCT_NAME)?;
    Ok(())
}

fn reorder_prompt_configs(
    db: &SqliteDbState,
    agent_id: &str,
    ordered_ids: &[String],
) -> Result<(), String> {
    let now = Local::now().to_rfc3339();
    db.with_conn(|conn| {
        for (index, id) in ordered_ids.iter().enumerate() {
            db_patch_fields(
                conn,
                prompt_table(agent_id),
                id,
                &[
                    ("sort_index", json!(index as i64)),
                    ("updated_at", json!(now)),
                ],
            )?;
        }
        Ok(())
    })
}

fn save_local_prompt_config(
    db: &SqliteDbState,
    agent_id: &str,
    target: &Path,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let content = if input.content.trim().is_empty() {
        read_prompt_content_file(target, PROMPT_PRODUCT_NAME)?.unwrap_or_default()
    } else {
        input.content
    };
    let created = create_prompt_config(
        db,
        agent_id,
        AgentPromptConfigInput {
            id: None,
            name: input.name,
            content,
        },
    )?;
    apply_prompt_config(db, agent_id, target, &created.id)?;
    let record = get_prompt(db, agent_id, &created.id)?
        .ok_or_else(|| format!("Agent prompt '{}' not found", created.id))?;
    Ok(record.into_dto(created.id))
}

/// Resolve the agent and its writable prompt file. A missing capability or
/// `library.instructions` is a hard error: the frontend hides the section, and
/// a stale UI must not be able to write anywhere.
fn resolve_prompt_target(manager: &PluginManagerState, agent_id: &str) -> Result<PathBuf, String> {
    let agent = agent_commands::find_agent(manager, agent_id)?;
    agent_rt::require_prompt_target_path(&agent)
}

fn emit_config_changed(app: &tauri::AppHandle) {
    let _ = app.emit("config-changed", "window");
}

#[tauri::command]
pub fn plugins_cli_prompt_configs_list(
    manager: tauri::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentPromptConfigDto>, String> {
    let target = resolve_prompt_target(&manager, &agent_id)?;
    list_prompt_configs(manager.db(), &agent_id, &target)
}

#[tauri::command]
pub fn plugins_cli_prompt_config_create(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    resolve_prompt_target(&manager, &agent_id)?;
    let created = create_prompt_config(manager.db(), &agent_id, input)?;
    emit_config_changed(&app);
    Ok(created)
}

#[tauri::command]
pub fn plugins_cli_prompt_config_update(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let target = resolve_prompt_target(&manager, &agent_id)?;
    let updated = update_prompt_config(manager.db(), &agent_id, &target, input)?;
    emit_config_changed(&app);
    Ok(updated)
}

#[tauri::command]
pub fn plugins_cli_prompt_config_delete(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    id: String,
) -> Result<(), String> {
    resolve_prompt_target(&manager, &agent_id)?;
    delete_prompt_config(manager.db(), &agent_id, &id)?;
    emit_config_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn plugins_cli_prompt_config_apply(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    config_id: String,
) -> Result<(), String> {
    let target = resolve_prompt_target(&manager, &agent_id)?;
    apply_prompt_config(manager.db(), &agent_id, &target, &config_id)?;
    emit_config_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn plugins_cli_prompt_config_disable(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    config_id: String,
) -> Result<(), String> {
    let target = resolve_prompt_target(&manager, &agent_id)?;
    disable_prompt_config(manager.db(), &agent_id, &target, &config_id)?;
    emit_config_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn plugins_cli_prompt_configs_reorder(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    ids: Vec<String>,
) -> Result<(), String> {
    resolve_prompt_target(&manager, &agent_id)?;
    reorder_prompt_configs(manager.db(), &agent_id, &ids)?;
    emit_config_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn plugins_cli_prompt_local_save(
    manager: tauri::State<'_, PluginManagerState>,
    app: tauri::AppHandle,
    agent_id: String,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let target = resolve_prompt_target(&manager, &agent_id)?;
    let saved = save_local_prompt_config(manager.db(), &agent_id, &target, input)?;
    emit_config_changed(&app);
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(name: &str, content: &str) -> AgentPromptConfigInput {
        AgentPromptConfigInput {
            id: None,
            name: name.to_string(),
            content: content.to_string(),
        }
    }

    #[test]
    fn prompt_scope_is_isolated_between_agents() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target_a = dir.path().join("a.md");
        let target_b = dir.path().join("b.md");

        let first = create_prompt_config(&db, "agent_a", input("A", "# A")).unwrap();
        let second = create_prompt_config(&db, "agent_b", input("B", "# B")).unwrap();

        let list_a = list_prompt_configs(&db, "agent_a", &target_a).unwrap();
        let list_b = list_prompt_configs(&db, "agent_b", &target_b).unwrap();
        assert_eq!(
            list_a
                .iter()
                .map(|config| config.id.as_str())
                .collect::<Vec<_>>(),
            vec![first.id.as_str()]
        );
        assert_eq!(
            list_b
                .iter()
                .map(|config| config.id.as_str())
                .collect::<Vec<_>>(),
            vec![second.id.as_str()]
        );

        // A write in one scope must not leak applied state into the other.
        apply_prompt_config(&db, "agent_a", &target_a, &first.id).unwrap();
        assert!(
            get_prompt(&db, "agent_a", &first.id)
                .unwrap()
                .unwrap()
                .is_applied
        );
        assert!(
            !get_prompt(&db, "agent_b", &second.id)
                .unwrap()
                .unwrap()
                .is_applied
        );
    }

    #[test]
    fn an_empty_database_synthesises_the_local_prompt() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("GEMINI.md");

        assert!(list_prompt_configs(&db, "agent_local", &target)
            .unwrap()
            .is_empty());

        std::fs::write(&target, "  # Live rules\n").unwrap();
        let configs = list_prompt_configs(&db, "agent_local", &target).unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].id, LOCAL_CONFIG_ID);
        assert_eq!(configs[0].name, LOCAL_CONFIG_NAME);
        assert_eq!(configs[0].content, "# Live rules");
        assert!(configs[0].is_applied);
        assert!(configs[0].sort_index.is_none());
    }

    #[test]
    fn apply_writes_the_file_disable_empties_it_and_delete_keeps_it() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let first = create_prompt_config(&db, "agent_x", input("One", "# One")).unwrap();
        let second = create_prompt_config(&db, "agent_x", input("Two", "# Two")).unwrap();

        apply_prompt_config(&db, "agent_x", &target, &first.id).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# One");

        // Applying another preset clears the previous applied flag.
        apply_prompt_config(&db, "agent_x", &target, &second.id).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# Two");
        assert!(
            !get_prompt(&db, "agent_x", &first.id)
                .unwrap()
                .unwrap()
                .is_applied
        );
        assert!(
            get_prompt(&db, "agent_x", &second.id)
                .unwrap()
                .unwrap()
                .is_applied
        );

        disable_prompt_config(&db, "agent_x", &target, &second.id).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
        assert!(
            !get_prompt(&db, "agent_x", &second.id)
                .unwrap()
                .unwrap()
                .is_applied
        );

        apply_prompt_config(&db, "agent_x", &target, &first.id).unwrap();
        delete_prompt_config(&db, "agent_x", &first.id).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# One",
            "delete must not touch the live file"
        );
        assert!(get_prompt(&db, "agent_x", &first.id).unwrap().is_none());
    }

    #[test]
    fn updating_the_applied_preset_rewrites_the_file_and_others_do_not() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let applied = create_prompt_config(&db, "agent_u", input("Applied", "# v1")).unwrap();
        let idle = create_prompt_config(&db, "agent_u", input("Idle", "# idle")).unwrap();
        apply_prompt_config(&db, "agent_u", &target, &applied.id).unwrap();

        let mut edited = input("Applied", "# v2");
        edited.id = Some(applied.id.clone());
        update_prompt_config(&db, "agent_u", &target, edited).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# v2");

        let mut edited_idle = input("Idle", "# idle v2");
        edited_idle.id = Some(idle.id.clone());
        update_prompt_config(&db, "agent_u", &target, edited_idle).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# v2",
            "updating a non-applied preset must not write the target file"
        );
    }

    #[test]
    fn saving_the_local_file_adopts_it_and_applies_the_new_preset() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        std::fs::write(&target, "# Live rules\n").unwrap();

        let saved =
            save_local_prompt_config(&db, "agent_s", &target, input("Adopted", "")).unwrap();
        assert_eq!(saved.content, "# Live rules");
        assert!(saved.is_applied);
        assert_eq!(saved.name, "Adopted");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# Live rules");

        let configs = list_prompt_configs(&db, "agent_s", &target).unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].id, saved.id);
    }

    #[test]
    fn reorder_persists_the_requested_order() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let first = create_prompt_config(&db, "agent_r", input("First", "1")).unwrap();
        let second = create_prompt_config(&db, "agent_r", input("Second", "2")).unwrap();
        let third = create_prompt_config(&db, "agent_r", input("Third", "3")).unwrap();

        reorder_prompt_configs(
            &db,
            "agent_r",
            &[third.id.clone(), first.id.clone(), second.id.clone()],
        )
        .unwrap();

        let names = list_prompt_configs(&db, "agent_r", &target)
            .unwrap()
            .into_iter()
            .map(|config| config.name)
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["Third", "First", "Second"]);
    }
}
