//! Persona and settings persistence on top of `plugin_entity` JSONB rows.

use std::collections::{HashMap, HashSet};

use chrono::Local;
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

use crate::db::helpers::{db_delete, db_get, db_list, db_put};
use crate::db::schema::{DbTable, PluginEntityKind};
use crate::db::SqliteDbState;

use super::types::{
    PersonaAppendPosition, PersonaApplyTarget, PersonaMode, PersonaRecord, PersonaScopeMode,
    PersonaSettings, PersonaTargetOverride, PERSONA_SETTINGS_RECORD_ID, PERSONA_SOURCE_BUILTIN,
    PERSONA_SOURCE_MANUAL, NEUTRAL_PERSONA_BODY, TERSE_PERSONA_BODY,
};

fn persona_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::Persona)
}

fn persona_settings_table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::PersonaSettings)
}

pub(super) fn now_rfc3339() -> String {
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

pub(super) fn list_persona_records(db: &SqliteDbState) -> Result<Vec<PersonaRecord>, String> {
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

pub(super) fn is_reserved_persona_id(id: &str) -> bool {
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

/// Split a leading YAML frontmatter block from the document.
///
/// A block counts as frontmatter only when all three hold:
/// 1. the first line is exactly `---` (a trailing `\r` is ignored);
/// 2. the closing line is exactly `---` (never `----` or `---not-a-close`);
/// 3. the block parses to a non-empty YAML mapping.
///
/// Otherwise the whole document is ordinary Markdown: the body is returned
/// unchanged (trimmed), so a plain `---` rule never truncates the text.
pub fn split_frontmatter(raw: &str) -> (Option<&str>, &str) {
    let Some((first_line, rest)) = raw.split_once('\n') else {
        return (None, raw.trim());
    };
    if first_line.trim_end_matches('\r') != "---" {
        return (None, raw.trim());
    }
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        let content = line.trim_end_matches('\n').trim_end_matches('\r');
        if content == "---" {
            let head = &rest[..offset];
            if is_yaml_mapping(head) {
                return (Some(head), rest[offset + line.len()..].trim());
            }
            return (None, raw.trim());
        }
        offset += line.len();
    }
    (None, raw.trim())
}

fn is_yaml_mapping(head: &str) -> bool {
    matches!(
        serde_yaml::from_str::<serde_yaml::Value>(head),
        Ok(serde_yaml::Value::Mapping(mapping)) if !mapping.is_empty()
    )
}

/// Strip a leading YAML frontmatter block and trim the result.
pub fn strip_frontmatter(raw: &str) -> String {
    split_frontmatter(raw)
        .1
        .replace("\r\n", "\n")
        .trim()
        .to_string()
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

/// Delete multiple personas atomically while keeping at least one persona alive.
///
/// Missing or duplicate ids are ignored. If the matched set would remove every
/// stored persona, the call fails without deleting anything. When the active
/// persona is among the deleted ids, `active_persona_id` falls back once to
/// `neutral` (if still present) or the first remaining persona, and any tool
/// override pointing at a deleted id is cleared in the same settings write.
pub fn delete_personas(db: &SqliteDbState, ids: &[String]) -> Result<usize, String> {
    let records = list_persona_records(db)?;
    let existing: HashSet<&str> = records.iter().map(|record| record.id.as_str()).collect();
    let mut target_ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in ids {
        let id = raw.trim();
        if id.is_empty() || !existing.contains(id) || !seen.insert(id.to_string()) {
            continue;
        }
        target_ids.push(id.to_string());
    }
    if target_ids.is_empty() {
        return Ok(0);
    }
    if records.len() <= target_ids.len() {
        return Err("Cannot delete all personas; at least one persona must remain".to_string());
    }

    let deleted_count = db.with_conn(|conn| {
        let mut count = 0usize;
        for id in &target_ids {
            if db_delete(conn, persona_table(), id)? {
                count += 1;
            }
        }
        Ok(count)
    })?;
    if deleted_count == 0 {
        return Ok(0);
    }

    let deleted_set: HashSet<&str> = target_ids.iter().map(String::as_str).collect();
    let mut settings = read_persona_settings(db)?.unwrap_or_default();
    let mut changed = false;
    if settings
        .active_persona_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|active_id| deleted_set.contains(active_id))
    {
        let remaining = sorted_personas(list_persona_records(db)?);
        settings.active_persona_id = remaining
            .iter()
            .find(|record| record.id == "neutral")
            .or_else(|| remaining.first())
            .map(|record| record.id.clone());
        changed = true;
    }
    let overrides_before = settings.overrides.len();
    settings.overrides.retain(|_, entry| {
        !entry
            .persona_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|persona_id| deleted_set.contains(persona_id))
    });
    changed |= settings.overrides.len() != overrides_before;
    if changed {
        settings.updated_at = now_rfc3339();
        write_persona_settings(db, &settings)?;
    }
    Ok(deleted_count)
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
    settings.scope_targets = settings
        .scope_targets
        .iter()
        .map(|target| target.trim().to_string())
        .filter(|target| !target.is_empty())
        .collect();
    settings.github_mirror = settings.github_mirror.trim().to_string();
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

fn parse_setting_enum<T>(
    value: &Value,
    field: &str,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<T, String> {
    let raw = value
        .as_str()
        .ok_or_else(|| format!("'{field}' must be a string"))?;
    parse(raw).ok_or_else(|| format!("Invalid {field} '{}'", raw.trim().to_ascii_lowercase()))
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
        settings.apply_target = parse_setting_enum(value, "applyTarget", PersonaApplyTarget::parse)?;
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
        settings.default_mode = parse_setting_enum(value, "defaultMode", PersonaMode::parse)?;
    }
    if let Some(value) = object.get("appendPosition") {
        settings.append_position =
            parse_setting_enum(value, "appendPosition", PersonaAppendPosition::parse)?;
    }
    if let Some(value) = object.get("scopeMode") {
        settings.scope_mode = parse_setting_enum(value, "scopeMode", PersonaScopeMode::parse)?;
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
                entry.mode = Some(parse_setting_enum(value, "mode", PersonaMode::parse)?);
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

pub(super) fn persist_github_mirror(db: &SqliteDbState, mirror: &str) -> Result<(), String> {
    let mut settings = get_persona_settings(db)?;
    settings.github_mirror = mirror.trim().to_string();
    settings.updated_at = now_rfc3339();
    write_persona_settings(db, &settings)
}
