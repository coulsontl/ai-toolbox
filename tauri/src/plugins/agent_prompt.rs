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
use crate::host::Emitter;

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
use crate::plugins::agent_rt::{self, AgentManifest};
use crate::plugins::PluginManagerState;

const PROMPT_PRODUCT_NAME: &str = "Agent CLI";

/// Every preset row of one prompt scope lives in this dynamic table. The scope
/// comes from `agent.prompt_scope()` (`agent:<id>` unless the package shares a
/// custom scope).
fn prompt_table(scope: &str) -> ScopedTable {
    ScopedTable::new(
        DbTable::CliConfig(Cli::Claude, CliConfigKind::Prompt).name(),
        TableScope::dynamic_cli_kind(scope.to_string(), CliConfigKind::Prompt.as_str()),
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
    /// Declared spelling of the target file. Missing means the agent's default
    /// (first) target.
    target_file: Option<String>,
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
            "target_file": self.target_file,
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
            target_file: self.target_file,
            is_applied: self.is_applied,
            sort_index: self.sort_index,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Frontend DTO (camelCase). `target_file` is the manifest spelling of the
/// writable rule file (`library.instructions` or one of
/// `library.instructionTargets`).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPromptConfigDto {
    pub id: String,
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub target_file: Option<String>,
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
    /// `None` keeps the existing target on update and the default on create.
    #[serde(default)]
    pub target_file: Option<String>,
}

/// One local rule file discovered for display (targets plus read-only globs).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPromptLocalFile {
    /// Manifest spelling (`~/.gemini/config/GEMINI.md`).
    pub path: String,
    pub resolved_path: String,
    pub exists: bool,
    /// Whether this file is one of the writable prompt targets.
    pub is_target: bool,
}

fn get_prompt(
    db: &SqliteDbState,
    scope: &str,
    prompt_id: &str,
) -> Result<Option<AgentPromptRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, prompt_table(scope), prompt_id))?;
    value
        .map(|value| AgentPromptRecord::from_value(value).map(|(_, record)| record))
        .transpose()
}

fn list_prompt_records(
    db: &SqliteDbState,
    scope: &str,
) -> Result<Vec<(String, AgentPromptRecord)>, String> {
    let order = prompt_order()?;
    let values = db.with_conn(|conn| db_list(conn, prompt_table(scope), Some(&order)))?;
    values
        .into_iter()
        .map(AgentPromptRecord::from_value)
        .collect()
}

fn next_sort_index(db: &SqliteDbState, scope: &str) -> Result<i64, String> {
    db.with_conn(|conn| {
        Ok(db_max_i64(
            conn,
            prompt_table(scope),
            &JsonFieldPath::new("sort_index")?,
        )?
        .map(|value| value + 1)
        .unwrap_or(0))
    })
}

fn local_prompt_dto(content: String, target_file: Option<String>) -> AgentPromptConfigDto {
    AgentPromptConfigDto {
        id: LOCAL_CONFIG_ID.to_string(),
        name: LOCAL_CONFIG_NAME.to_string(),
        content,
        target_file,
        is_applied: true,
        sort_index: None,
        created_at: None,
        updated_at: None,
    }
}

fn list_prompt_configs(
    db: &SqliteDbState,
    scope: &str,
    default_target: (&str, &Path),
) -> Result<Vec<AgentPromptConfigDto>, String> {
    let configs = list_prompt_records(db, scope)?
        .into_iter()
        .map(|(id, record)| record.into_dto(id))
        .collect::<Vec<_>>();
    if !configs.is_empty() {
        return Ok(configs);
    }
    match read_prompt_content_file(default_target.1, PROMPT_PRODUCT_NAME)? {
        Some(content) => Ok(vec![local_prompt_dto(
            content,
            Some(default_target.0.to_string()),
        )]),
        None => Ok(Vec::new()),
    }
}

fn create_prompt_config(
    db: &SqliteDbState,
    scope: &str,
    target_file: Option<String>,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let now = Local::now().to_rfc3339();
    let record = AgentPromptRecord {
        name: input.name,
        content: input.content,
        target_file,
        is_applied: false,
        sort_index: Some(next_sort_index(db, scope)?),
        created_at: Some(now.clone()),
        updated_at: Some(now),
    };
    let id = db_new_id();
    db.with_conn(|conn| db_put(conn, prompt_table(scope), &id, &record.to_value()))?;
    Ok(record.into_dto(id))
}

fn update_prompt_config(
    db: &SqliteDbState,
    scope: &str,
    agent: &AgentManifest,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let id = input
        .id
        .clone()
        .ok_or_else(|| "ID is required for update".to_string())?;
    let existing =
        get_prompt(db, scope, &id)?.ok_or_else(|| format!("Agent prompt '{id}' not found"))?;
    // A historical row may reference a target the package no longer declares.
    // Tolerate it (so editing the preset still works) and fall back to the
    // current default target when the caller does not pick one.
    let previous_target = resolve_prompt_target(agent, existing.target_file.as_deref()).ok();
    let next_target = match input.target_file.as_deref() {
        Some(value) => resolve_prompt_target(agent, Some(value))?,
        None => match &previous_target {
            Some(target) => target.clone(),
            None => resolve_prompt_target(agent, None)?,
        },
    };
    let record = AgentPromptRecord {
        name: input.name,
        content: input.content,
        target_file: Some(next_target.0.clone()),
        is_applied: existing.is_applied,
        sort_index: existing.sort_index,
        created_at: existing.created_at,
        updated_at: Some(Local::now().to_rfc3339()),
    };
    db.with_conn(|conn| db_put(conn, prompt_table(scope), &id, &record.to_value()))?;
    if record.is_applied {
        // Write the new target first so a failure never leaves both files empty,
        // then clear the file the previous target owned.
        write_prompt_content_file(&next_target.1, Some(&record.content), PROMPT_PRODUCT_NAME)?;
        if let Some(previous) = &previous_target {
            if !same_prompt_target(&previous.1, &next_target.1) {
                write_prompt_content_file(&previous.1, None, PROMPT_PRODUCT_NAME)?;
            }
        }
    }
    Ok(record.into_dto(id))
}

fn delete_prompt_config(db: &SqliteDbState, scope: &str, prompt_id: &str) -> Result<(), String> {
    // Only the DB row goes away. The live file is the CLI's runtime state and
    // stays untouched, exactly like every native CLI's delete.
    db.with_conn(|conn| db_delete(conn, prompt_table(scope), prompt_id))
        .map(|_| ())
}

fn apply_prompt_config(
    db: &SqliteDbState,
    scope: &str,
    agent: &AgentManifest,
    prompt_id: &str,
) -> Result<(), String> {
    let prompt = get_prompt(db, scope, prompt_id)?
        .ok_or_else(|| format!("Agent prompt '{prompt_id}' not found"))?;
    let next_target = resolve_prompt_target(agent, prompt.target_file.as_deref())?;
    // Write the new target before clearing the old one so a failure never
    // leaves every rule file empty.
    write_prompt_content_file(&next_target.1, Some(&prompt.content), PROMPT_PRODUCT_NAME)?;
    for (other_id, other) in list_prompt_records(db, scope)? {
        if other_id == prompt_id || !other.is_applied {
            continue;
        }
        if let Ok(previous) = resolve_prompt_target(agent, other.target_file.as_deref()) {
            if !same_prompt_target(&previous.1, &next_target.1) {
                write_prompt_content_file(&previous.1, None, PROMPT_PRODUCT_NAME)?;
            }
        }
    }
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| {
        db_update_applied_status(conn, prompt_table(scope), Some(prompt_id), &now)
    })
}

fn disable_prompt_config(
    db: &SqliteDbState,
    scope: &str,
    agent: &AgentManifest,
    prompt_id: &str,
) -> Result<(), String> {
    // The id only gates the call (`GlobalPromptApi.disableConfig(configId)`);
    // disabling is global to the scope, like every native CLI.
    let prompt = get_prompt(db, scope, prompt_id)?
        .ok_or_else(|| format!("Agent prompt '{prompt_id}' not found"))?;
    let target = resolve_prompt_target(agent, prompt.target_file.as_deref())?;
    write_prompt_content_file(&target.1, None, PROMPT_PRODUCT_NAME)?;
    let now = Local::now().to_rfc3339();
    db.with_conn_mut(|conn| db_update_applied_status(conn, prompt_table(scope), None, &now))?;
    Ok(())
}

fn reorder_prompt_configs(
    db: &SqliteDbState,
    scope: &str,
    ordered_ids: &[String],
) -> Result<(), String> {
    let now = Local::now().to_rfc3339();
    db.with_conn(|conn| {
        for (index, id) in ordered_ids.iter().enumerate() {
            db_patch_fields(
                conn,
                prompt_table(scope),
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
    scope: &str,
    agent: &AgentManifest,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let target = resolve_prompt_target(agent, input.target_file.as_deref())?;
    let content = if input.content.trim().is_empty() {
        read_prompt_content_file(&target.1, PROMPT_PRODUCT_NAME)?.unwrap_or_default()
    } else {
        input.content
    };
    let created = create_prompt_config(
        db,
        scope,
        Some(target.0.clone()),
        AgentPromptConfigInput {
            id: None,
            name: input.name,
            content,
            target_file: None,
        },
    )?;
    apply_prompt_config(db, scope, agent, &created.id)?;
    let record = get_prompt(db, scope, &created.id)?
        .ok_or_else(|| format!("Agent prompt '{}' not found", created.id))?;
    Ok(record.into_dto(created.id))
}

/// Resolve `target_file` against the agent's declared writable targets.
///
/// `None` / an empty value means the default (first) target. A declared value
/// that is not in the manifest whitelist is rejected, so a stale UI cannot
/// write an undeclared file.
fn resolve_prompt_target(
    agent: &AgentManifest,
    requested: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let targets = agent.allowed_prompt_targets()?;
    if targets.is_empty() {
        return Err(format!(
            "Agent CLI '{}' does not declare prompt management \
             (capabilities.prompt and library.instructions or \
             library.instructionTargets are required)",
            agent.id
        ));
    }
    let requested = requested.map(str::trim).filter(|value| !value.is_empty());
    match requested {
        None => Ok(targets[0].clone()),
        Some(raw) => targets
            .into_iter()
            .find(|(declared, _)| declared == raw)
            .ok_or_else(|| {
                format!("Prompt target file '{raw}' is not declared by this agent")
            }),
    }
}

/// Whether two resolved targets point at the same file. Compared through the
/// normalized path (Windows case-insensitive), not the manifest spelling, so
/// `~/.GEMINI.md` and `$HOME/.GEMINI.md` are one target.
fn same_prompt_target(left: &Path, right: &Path) -> bool {
    agent_rt::prompt_target_key(left) == agent_rt::prompt_target_key(right)
}

/// Resolve the agent and its default writable prompt file. A missing
/// capability or target declaration is a hard error: the frontend hides the
/// section, and a stale UI must not be able to write anywhere.
fn resolve_prompt_context(
    manager: &PluginManagerState,
    agent_id: &str,
) -> Result<(AgentManifest, (String, PathBuf)), String> {
    let agent = agent_commands::find_agent(manager, agent_id)?;
    if !agent.capabilities.prompt {
        return Err(format!(
            "Agent CLI '{}' does not declare prompt management (capabilities.prompt)",
            agent.id
        ));
    }
    let target = resolve_prompt_target(&agent, None)?;
    Ok((agent, target))
}

/// Tray helper: current presets for one agent, read-only.
pub(crate) fn list_for_agent(
    manager: &PluginManagerState,
    agent: &AgentManifest,
) -> Result<Vec<AgentPromptConfigDto>, String> {
    let target = resolve_prompt_target(agent, None)?;
    list_prompt_configs(
        manager.db(),
        &agent.prompt_scope(),
        (&target.0, target.1.as_path()),
    )
}

/// Tray helper: apply one preset through the same core path as the page.
pub(crate) fn apply_for_agent(
    manager: &PluginManagerState,
    agent: &AgentManifest,
    prompt_id: &str,
) -> Result<(), String> {
    resolve_prompt_target(agent, None)?;
    apply_prompt_config(
        manager.db(),
        &agent.prompt_scope(),
        agent,
        prompt_id,
    )
}

/// Read-only scan of the declared targets plus `library.extraRuleGlobs`.
pub(crate) fn scan_local_rule_files(
    agent: &AgentManifest,
) -> Result<Vec<AgentPromptLocalFile>, String> {
    let mut files = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (declared, path) in agent.allowed_prompt_targets()? {
        if !path.is_file() {
            continue;
        }
        let resolved = path.to_string_lossy().to_string();
        if seen.insert(resolved.clone()) {
            files.push(AgentPromptLocalFile {
                path: declared,
                resolved_path: resolved,
                exists: true,
                is_target: true,
            });
        }
    }
    let globs = agent
        .library
        .as_ref()
        .map(|library| library.extra_rule_globs.clone())
        .unwrap_or_default();
    for raw in globs {
        let expanded = match agent_rt::expand_read_only_path(&raw, &agent.home) {
            Ok(path) => path,
            Err(error) => return Err(error),
        };
        let pattern = expanded.to_string_lossy().to_string();
        let mut matches: Vec<PathBuf> = match glob::glob(&pattern) {
            Ok(entries) => entries.filter_map(Result::ok).filter(|path| path.is_file()).collect(),
            Err(_) => continue,
        };
        matches.sort();
        for path in matches {
            let resolved = path.to_string_lossy().to_string();
            if seen.insert(resolved.clone()) {
                files.push(AgentPromptLocalFile {
                    path: raw.clone(),
                    resolved_path: resolved,
                    exists: true,
                    is_target: false,
                });
            }
        }
    }
    Ok(files)
}

fn emit_config_changed(app: &crate::host::AppHandle) {
    let _ = app.emit("config-changed", "window");
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_configs_list(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentPromptConfigDto>, String> {
    let (agent, target) = resolve_prompt_context(&manager, &agent_id)?;
    list_prompt_configs(
        manager.db(),
        &agent.prompt_scope(),
        (&target.0, target.1.as_path()),
    )
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_config_create(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let (agent, target) = resolve_prompt_context(&manager, &agent_id)?;
    let target_file = match input.target_file.as_deref() {
        Some(value) => Some(resolve_prompt_target(&agent, Some(value))?.0),
        None => Some(target.0),
    };
    let created = create_prompt_config(
        manager.db(),
        &agent.prompt_scope(),
        target_file,
        input,
    )?;
    emit_config_changed(&app);
    Ok(created)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_config_update(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    let updated = update_prompt_config(
        manager.db(),
        &agent.prompt_scope(),
        &agent,
        input,
    )?;
    emit_config_changed(&app);
    Ok(updated)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_config_delete(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    id: String,
) -> Result<(), String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    delete_prompt_config(manager.db(), &agent.prompt_scope(), &id)?;
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_config_apply(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    config_id: String,
) -> Result<(), String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    apply_prompt_config(
        manager.db(),
        &agent.prompt_scope(),
        &agent,
        &config_id,
    )?;
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_config_disable(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    config_id: String,
) -> Result<(), String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    disable_prompt_config(
        manager.db(),
        &agent.prompt_scope(),
        &agent,
        &config_id,
    )?;
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_configs_reorder(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    ids: Vec<String>,
) -> Result<(), String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    reorder_prompt_configs(manager.db(), &agent.prompt_scope(), &ids)?;
    emit_config_changed(&app);
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_local_save(
    manager: crate::host::State<'_, PluginManagerState>,
    app: crate::host::AppHandle,
    agent_id: String,
    input: AgentPromptConfigInput,
) -> Result<AgentPromptConfigDto, String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    let saved = save_local_prompt_config(
        manager.db(),
        &agent.prompt_scope(),
        &agent,
        input,
    )?;
    emit_config_changed(&app);
    Ok(saved)
}

/// Read-only local rule files for the prompt section's footer.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_cli_prompt_local_files(
    manager: crate::host::State<'_, PluginManagerState>,
    agent_id: String,
) -> Result<Vec<AgentPromptLocalFile>, String> {
    let (agent, _) = resolve_prompt_context(&manager, &agent_id)?;
    scan_local_rule_files(&agent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::agent_rt::{manifest_from_agent_value, AgentSource};
    use serde_json::json;

    fn input(name: &str, content: &str) -> AgentPromptConfigInput {
        AgentPromptConfigInput {
            id: None,
            name: name.to_string(),
            content: content.to_string(),
            target_file: None,
        }
    }

    fn prompt_agent(home: &Path, instructions: &str, targets: &[&str]) -> AgentManifest {
        let root = home.join("package");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("agent.js"), "export const agent = {}").unwrap();
        let value = json!({
            "id": "demo",
            "name": "Demo",
            "config": "~/.demo/config.json",
            "capabilities": { "prompt": true },
            "library": {
                "instructions": instructions,
                "instructionTargets": targets,
            }
        });
        manifest_from_agent_value(
            &root,
            &root.join("agent.js"),
            &value,
            home,
            AgentSource::Builtin,
            "1.0.0".to_string(),
        )
        .unwrap()
    }

    #[test]
    fn antigravity_app_and_cli_share_prompt_presets() {
        let temp = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager =
            crate::plugins::PluginManager::new(db, temp.path().join("app-data"));

        let app = agent_commands::find_agent(&manager, "antigravity_app").unwrap();
        let cli = agent_commands::find_agent(&manager, "antigravity_cli").unwrap();
        assert_eq!(app.prompt_scope(), cli.prompt_scope());
        assert_eq!(app.prompt_scope(), "agent:antigravity");
        // Both pages write the same four Gemini rule targets.
        assert_eq!(app.allowed_prompt_targets().unwrap().len(), 4);
        assert_eq!(
            app.allowed_prompt_targets().unwrap(),
            cli.allowed_prompt_targets().unwrap()
        );

        let created = create_prompt_config(
            manager.db(),
            &app.prompt_scope(),
            Some("~/.gemini/config/GEMINI.md".to_string()),
            input("Shared preset", "# Shared"),
        )
        .unwrap();

        // A read through the CLI scope sees the preset created on the App
        // page immediately; the file is only read when writing targets.
        let target = temp.path().join("GEMINI.md");
        let visible = list_prompt_configs(
            manager.db(),
            &cli.prompt_scope(),
            ("~/.gemini/config/GEMINI.md", target.as_path()),
        )
        .unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, created.id);
        assert_eq!(visible[0].content, "# Shared");
    }

    #[test]
    fn prompt_scope_is_isolated_between_agents() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target_a = dir.path().join("a.md");
        let target_b = dir.path().join("b.md");

        let first =
            create_prompt_config(&db, "agent:agent_a", None, input("A", "# A")).unwrap();
        let second =
            create_prompt_config(&db, "agent:agent_b", None, input("B", "# B")).unwrap();

        let list_a =
            list_prompt_configs(&db, "agent:agent_a", ("a.md", &target_a)).unwrap();
        let list_b =
            list_prompt_configs(&db, "agent:agent_b", ("b.md", &target_b)).unwrap();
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

        let agent_a = prompt_agent(dir.path(), "~/a.md", &[]);
        // A write in one scope must not leak applied state into the other.
        apply_prompt_config(&db, "agent:agent_a", &agent_a, &first.id).unwrap();
        assert!(
            get_prompt(&db, "agent:agent_a", &first.id)
                .unwrap()
                .unwrap()
                .is_applied
        );
        assert!(
            !get_prompt(&db, "agent:agent_b", &second.id)
                .unwrap()
                .unwrap()
                .is_applied
        );
    }

    #[test]
    fn agents_sharing_a_prompt_scope_share_presets() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let scope = "agent:shared_prompt";

        let created =
            create_prompt_config(&db, scope, Some("~/.rules.md".to_string()), input("A", "# A"))
                .unwrap();
        let from_sibling =
            list_prompt_configs(&db, "agent:shared_prompt", ("~/.rules.md", &target)).unwrap();
        assert_eq!(from_sibling.len(), 1);
        assert_eq!(from_sibling[0].id, created.id);
        assert_eq!(
            from_sibling[0].target_file.as_deref(),
            Some("~/.rules.md")
        );
    }

    #[test]
    fn an_empty_database_synthesises_the_local_prompt() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("GEMINI.md");

        assert!(
            list_prompt_configs(&db, "agent:agent_local", ("~/.GEMINI.md", &target))
                .unwrap()
                .is_empty()
        );

        std::fs::write(&target, "  # Live rules\n").unwrap();
        let configs =
            list_prompt_configs(&db, "agent:agent_local", ("~/.GEMINI.md", &target)).unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].id, LOCAL_CONFIG_ID);
        assert_eq!(configs[0].name, LOCAL_CONFIG_NAME);
        assert_eq!(configs[0].content, "# Live rules");
        assert_eq!(configs[0].target_file.as_deref(), Some("~/.GEMINI.md"));
        assert!(configs[0].is_applied);
        assert!(configs[0].sort_index.is_none());
    }

    #[test]
    fn apply_writes_the_file_disable_empties_it_and_delete_keeps_it() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let agent = prompt_agent(dir.path(), "~/rules.md", &[]);
        let scope = agent.prompt_scope();
        let first = create_prompt_config(&db, &scope, None, input("One", "# One")).unwrap();
        let second = create_prompt_config(&db, &scope, None, input("Two", "# Two")).unwrap();

        apply_prompt_config(&db, &scope, &agent, &first.id).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# One");

        // Applying another preset clears the previous applied flag.
        apply_prompt_config(&db, &scope, &agent, &second.id).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# Two");
        assert!(!get_prompt(&db, &scope, &first.id).unwrap().unwrap().is_applied);
        assert!(get_prompt(&db, &scope, &second.id).unwrap().unwrap().is_applied);

        disable_prompt_config(&db, &scope, &agent, &second.id).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
        assert!(!get_prompt(&db, &scope, &second.id).unwrap().unwrap().is_applied);

        apply_prompt_config(&db, &scope, &agent, &first.id).unwrap();
        delete_prompt_config(&db, &scope, &first.id).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# One",
            "delete must not touch the live file"
        );
        assert!(get_prompt(&db, &scope, &first.id).unwrap().is_none());
    }

    #[test]
    fn updating_the_applied_preset_rewrites_the_file_and_others_do_not() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let agent = prompt_agent(dir.path(), "~/rules.md", &[]);
        let scope = agent.prompt_scope();
        let applied = create_prompt_config(&db, &scope, None, input("Applied", "# v1")).unwrap();
        let idle = create_prompt_config(&db, &scope, None, input("Idle", "# idle")).unwrap();
        apply_prompt_config(&db, &scope, &agent, &applied.id).unwrap();

        let mut edited = input("Applied", "# v2");
        edited.id = Some(applied.id.clone());
        update_prompt_config(&db, &scope, &agent, edited).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# v2");

        let mut edited_idle = input("Idle", "# idle v2");
        edited_idle.id = Some(idle.id.clone());
        update_prompt_config(&db, &scope, &agent, edited_idle).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "# v2",
            "updating a non-applied preset must not write the target file"
        );
    }

    #[test]
    fn switching_the_prompt_target_clears_the_previous_file() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let agent = prompt_agent(
            dir.path(),
            "~/config/GEMINI.md",
            &["~/config/GEMINI.md", "~/config/AGENTS.md"],
        );
        let scope = agent.prompt_scope();
        let targets = agent.allowed_prompt_targets().unwrap();
        let first_path = targets[0].1.clone();
        let second_path = targets[1].1.clone();

        let first = create_prompt_config(
            &db,
            &scope,
            Some(targets[0].0.clone()),
            input("First", "# One"),
        )
        .unwrap();
        let second = create_prompt_config(
            &db,
            &scope,
            Some(targets[1].0.clone()),
            input("Second", "# Two"),
        )
        .unwrap();
        apply_prompt_config(&db, &scope, &agent, &first.id).unwrap();
        assert_eq!(std::fs::read_to_string(&first_path).unwrap(), "# One");

        // Applying the second target clears the first applied target.
        apply_prompt_config(&db, &scope, &agent, &second.id).unwrap();
        assert_eq!(std::fs::read_to_string(&second_path).unwrap(), "# Two");
        assert_eq!(
            std::fs::read_to_string(&first_path).unwrap(),
            "",
            "the previous applied target must be cleared"
        );

        // Editing the applied preset into the other target moves the content
        // and clears the target it used to own.
        let mut moved = input("Second", "# Two moved");
        moved.id = Some(second.id.clone());
        moved.target_file = Some(targets[0].0.clone());
        update_prompt_config(&db, &scope, &agent, moved).unwrap();
        assert_eq!(std::fs::read_to_string(&first_path).unwrap(), "# Two moved");
        assert_eq!(std::fs::read_to_string(&second_path).unwrap(), "");

        // An undeclared target is rejected.
        assert!(resolve_prompt_target(&agent, Some("~/.config/OTHER.md")).is_err());
    }

    #[test]
    fn saving_the_local_file_adopts_it_and_applies_the_new_preset() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        std::fs::write(&target, "# Live rules\n").unwrap();
        let agent = prompt_agent(dir.path(), "~/rules.md", &[]);
        let scope = agent.prompt_scope();

        let saved =
            save_local_prompt_config(&db, &scope, &agent, input("Adopted", "")).unwrap();
        assert_eq!(saved.content, "# Live rules");
        assert!(saved.is_applied);
        assert_eq!(saved.name, "Adopted");
        assert_eq!(saved.target_file.as_deref(), Some("~/rules.md"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# Live rules");

        let configs = list_prompt_configs(&db, &scope, ("~/rules.md", &target)).unwrap();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].id, saved.id);
    }

    #[test]
    fn reorder_persists_the_requested_order() {
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rules.md");
        let scope = "agent:agent_r";
        let first = create_prompt_config(&db, scope, None, input("First", "1")).unwrap();
        let second = create_prompt_config(&db, scope, None, input("Second", "2")).unwrap();
        let third = create_prompt_config(&db, scope, None, input("Third", "3")).unwrap();

        reorder_prompt_configs(
            &db,
            scope,
            &[third.id.clone(), first.id.clone(), second.id.clone()],
        )
        .unwrap();

        let names = list_prompt_configs(&db, scope, ("rules.md", &target))
            .unwrap()
            .into_iter()
            .map(|config| config.name)
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["Third", "First", "Second"]);
    }
}
