//! SQLite CRUD for task scripts, scheduled tasks and notification settings,
//! plus the encrypted per-task key/value store.
//!
//! All rows reuse `DbTable::PluginEntity` with the three task kinds; no schema
//! migration is involved. Secrets and notification credentials are stored as
//! AES-256-GCM envelopes and are never included in public views.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use crate::db::helpers::{db_delete, db_get, db_list, db_patch_fields, db_put};
use crate::db::schema::{DbTable, OrderDirection, OrderField, OrderSpec, PluginEntityKind};
use crate::db::SqliteDbState;
use crate::plugins::paths::PluginPaths;
use crate::plugins::types::InstalledPluginRecord;
use crate::settings::proxy_pool::{
    find_proxy_profile_by_id, normalize_proxy_selection, ProxySelection,
};

use super::cron;
use super::crypto;
use super::notify::validate_http_url;
use super::runs;
use super::types::{
    normalize_domain, ScheduledTaskPatchInput, ScheduledTaskRecord, ScheduledTaskUpsertInput,
    ScheduledTaskView, TaskCaptchaActionConfig, TaskCaptchaProbeParseConfig,
    TaskCaptchaRequestTemplate, TaskCaptchaServicePatch, TaskCaptchaServicePreset,
    TaskCaptchaServiceRecord, TaskCaptchaSettingsPatch, TaskCaptchaSettingsRecord,
    TaskCaptchaSettingsView, TaskExecutionOutcome, TaskNotifyChannelKind,
    TaskNotifyChannelRecord, TaskNotifyChannelView, TaskNotifySettingsPatch,
    TaskNotifySettingsRecord, TaskNotifySettingsView, TaskRunner, TaskSchedule, TaskScriptRecord,
    TaskSource, CAPTCHA_SETTINGS_SCHEMA_VERSION, DEFAULT_RETRY_DELAY_MINUTES,
    MAX_CAPTCHA_POLL_INTERVAL_MS, MAX_CAPTCHA_SERVICES, MAX_CAPTCHA_TIMEOUT_SECS,
    MAX_JITTER_MINUTES, MAX_NOTIFY_CHANNELS, MAX_RETRY_DELAY_MINUTES, MAX_TASK_RETRIES,
    MIN_CAPTCHA_POLL_INTERVAL_MS, MIN_CAPTCHA_TIMEOUT_SECS, MIN_RETRY_DELAY_MINUTES,
};

const NOTIFY_SETTINGS_ID: &str = "settings";
const CAPTCHA_SETTINGS_ID: &str = "settings";
const MAX_STORAGE_KEYS: usize = 256;
const MAX_STORAGE_BYTES: usize = 256 * 1024;
/// Bounded retry budget for deleting a built-in browser profile directory,
/// matching `tasks::browser::clear`: Windows keeps WebView2's files locked
/// briefly after its window is destroyed.
const TASK_BROWSER_PROFILE_CLEAR_ATTEMPTS: u32 = 20;
const TASK_BROWSER_PROFILE_CLEAR_RETRY_DELAY: std::time::Duration =
    std::time::Duration::from_millis(50);

fn table(kind: PluginEntityKind) -> DbTable {
    DbTable::PluginEntity(kind)
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn record_to_value<T: Serialize>(record: &T) -> Result<Value, String> {
    let mut value = serde_json::to_value(record)
        .map_err(|error| format!("Failed to serialize task record: {error}"))?;
    if let Some(object) = value.as_object_mut() {
        // The row columns own these; a payload copy would be stale or would
        // overwrite helper-managed timestamps.
        object.remove("id");
        object.remove("created_at");
        object.remove("updated_at");
    }
    Ok(value)
}

fn parse_value<T: DeserializeOwned>(value: Value, context: &str) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|error| format!("Failed to decode {context} task record: {error}"))
}

fn insert_record<T: Serialize>(
    db: &SqliteDbState,
    kind: PluginEntityKind,
    id: &str,
    record: &T,
) -> Result<(), String> {
    let value = record_to_value(record)?;
    db.with_conn(|conn| db_put(conn, table(kind), id, &value))
}

fn optional_id(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn normalize_domains(domains: &[String]) -> Result<Vec<String>, String> {
    let mut normalized = Vec::new();
    for raw in domains {
        let domain = normalize_domain(raw)?;
        if !normalized.contains(&domain) {
            normalized.push(domain);
        }
    }
    Ok(normalized)
}

/// `(next_run_at, next_nominal_at)` for a jittered schedule; an invalid stored
/// schedule clears both, matching the previous `.ok()` behaviour.
fn jittered_next_run(
    schedule: &TaskSchedule,
    from_ms: i64,
    jitter_minutes: u32,
) -> (Option<i64>, Option<i64>) {
    match cron::compute_next_run_with_jitter(schedule, from_ms, jitter_minutes) {
        Ok((next_run_at, nominal_at)) => (Some(next_run_at), Some(nominal_at)),
        Err(_) => (None, None),
    }
}

// ---- task scripts ----------------------------------------------------------

pub fn list_scripts(db: &SqliteDbState) -> Result<Vec<TaskScriptRecord>, String> {
    let order = OrderSpec::single(OrderField::created_at(OrderDirection::Asc));
    let values =
        db.with_conn(|conn| db_list(conn, table(PluginEntityKind::TaskScript), Some(&order)))?;
    let mut scripts: Vec<TaskScriptRecord> = values
        .into_iter()
        .map(|value| parse_value(value, "task script"))
        .collect::<Result<_, _>>()?;
    scripts.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(scripts)
}

pub fn get_script(db: &SqliteDbState, id: &str) -> Result<Option<TaskScriptRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(PluginEntityKind::TaskScript), id))?;
    value
        .map(|value| parse_value(value, "task script"))
        .transpose()
}

pub fn upsert_script(
    db: &SqliteDbState,
    mut script: TaskScriptRecord,
) -> Result<TaskScriptRecord, String> {
    super::types::validate_and_normalize_script(&mut script)?;
    let now = now_ms();
    script.created_at = match get_script(db, &script.id)? {
        Some(existing) => existing.created_at,
        None => now,
    };
    script.updated_at = now;
    insert_record(db, PluginEntityKind::TaskScript, &script.id, &script)?;
    get_script(db, &script.id)?
        .ok_or_else(|| format!("Task script '{}' disappeared after write", script.id))
}

pub fn patch_script(
    db: &SqliteDbState,
    id: &str,
    enabled: Option<bool>,
    notify_allowed: Option<bool>,
) -> Result<TaskScriptRecord, String> {
    let mut fields: Vec<(&str, Value)> = Vec::new();
    if let Some(enabled) = enabled {
        fields.push(("enabled", Value::Bool(enabled)));
    }
    if let Some(notify_allowed) = notify_allowed {
        fields.push(("notifyAllowed", Value::Bool(notify_allowed)));
    }
    if fields.is_empty() {
        return get_script(db, id)?.ok_or_else(|| format!("Task script '{id}' was not found"));
    }
    fields.push(("updatedAt", Value::from(now_ms())));
    let value = db.with_conn(|conn| {
        db_patch_fields(conn, table(PluginEntityKind::TaskScript), id, &fields)
    })?;
    value
        .map(|value| parse_value(value, "task script"))
        .transpose()?
        .ok_or_else(|| format!("Task script '{id}' was not found"))
}

/// Delete a script and cascade to every `script` task created from it.
pub fn delete_script(db: &SqliteDbState, paths: &PluginPaths, id: &str) -> Result<bool, String> {
    for task in list_task_records(db)? {
        if task.source == TaskSource::Script && task.script_id.as_deref() == Some(id) {
            delete_task(db, paths, &task.id)?;
        }
    }
    db.with_conn(|conn| db_delete(conn, table(PluginEntityKind::TaskScript), id))
}

// ---- scheduled tasks -------------------------------------------------------

pub fn list_task_records(db: &SqliteDbState) -> Result<Vec<ScheduledTaskRecord>, String> {
    let order = OrderSpec::single(OrderField::created_at(OrderDirection::Asc));
    let values =
        db.with_conn(|conn| db_list(conn, table(PluginEntityKind::ScheduledTask), Some(&order)))?;
    let mut tasks: Vec<ScheduledTaskRecord> = values
        .into_iter()
        .map(|value| parse_value(value, "scheduled task"))
        .collect::<Result<_, _>>()?;
    tasks.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    Ok(tasks)
}

pub fn get_task_record(
    db: &SqliteDbState,
    id: &str,
) -> Result<Option<ScheduledTaskRecord>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(PluginEntityKind::ScheduledTask), id))?;
    value
        .map(|value| parse_value(value, "scheduled task"))
        .transpose()
}

pub fn decrypt_task_secrets(
    paths: &PluginPaths,
    record: &ScheduledTaskRecord,
) -> Result<BTreeMap<String, String>, String> {
    if record.secrets_enc.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    crypto::open_json(paths, &record.secrets_enc)
}

/// Decrypt and return one saved secret for the desktop task settings UI.
///
/// `Ok(None)` means the task has no stored value for `key`. Control API never
/// calls this: its task responses only expose `savedSecrets` key flags.
pub fn reveal_task_secret(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: &str,
    key: &str,
) -> Result<Option<String>, String> {
    let id = id.trim();
    if id.is_empty() {
        return Err("Task id cannot be empty".to_string());
    }
    let key = key.trim();
    if key.is_empty() {
        return Err("Secret key cannot be empty".to_string());
    }
    let record = get_task_record(db, id)?
        .ok_or_else(|| format!("Scheduled task '{id}' was not found"))?;
    let secrets = decrypt_task_secrets(paths, &record)?;
    Ok(secrets.get(key).cloned())
}

fn saved_secret_flags(paths: &PluginPaths, record: &ScheduledTaskRecord) -> BTreeMap<String, bool> {
    match decrypt_task_secrets(paths, record) {
        Ok(secrets) => secrets.into_iter().map(|(key, _)| (key, true)).collect(),
        Err(error) => {
            log::warn!(
                "Failed to decrypt saved secrets for scheduled task {}: {error}",
                record.id
            );
            BTreeMap::new()
        }
    }
}

pub fn list_tasks(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<Vec<ScheduledTaskView>, String> {
    Ok(list_task_records(db)?
        .iter()
        .map(|record| record.to_view(saved_secret_flags(paths, record)))
        .collect())
}

pub fn list_tasks_for_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
) -> Result<Vec<ScheduledTaskView>, String> {
    Ok(list_task_records(db)?
        .iter()
        .filter(|record| record.plugin_id.as_deref() == Some(plugin_id))
        .map(|record| record.to_view(saved_secret_flags(paths, record)))
        .collect())
}

pub fn get_task_view(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: &str,
) -> Result<Option<ScheduledTaskView>, String> {
    Ok(get_task_record(db, id)?.map(|record| record.to_view(saved_secret_flags(paths, &record))))
}

fn script_secret_keys(
    db: &SqliteDbState,
    script_id: Option<&str>,
) -> Result<HashSet<String>, String> {
    let Some(script_id) = script_id else {
        return Ok(HashSet::new());
    };
    Ok(get_script(db, script_id)?
        .map(|script| {
            script
                .fields
                .iter()
                .filter(|field| field.secret)
                .map(|field| field.key.clone())
                .collect()
        })
        .unwrap_or_default())
}

/// Secret field keys declared by a plugin's `aiToolbox.tasks` manifest.
fn manifest_secret_keys(
    db: &SqliteDbState,
    plugin_id: Option<&str>,
    plugin_task_id: Option<&str>,
) -> Result<HashSet<String>, String> {
    let (Some(plugin_id), Some(plugin_task_id)) = (plugin_id, plugin_task_id) else {
        return Ok(HashSet::new());
    };
    Ok(crate::plugins::store::get_installed_plugin(db, plugin_id)?
        .and_then(|plugin| {
            plugin
                .tasks
                .into_iter()
                .find(|task| task.id == plugin_task_id)
        })
        .map(|task| {
            task.fields
                .iter()
                .filter(|field| field.secret)
                .map(|field| field.key.clone())
                .collect()
        })
        .unwrap_or_default())
}

/// Whether a newly created manifest task instance should keep a user-owned name.
///
/// A new instance only inherits the manifest-managed name when it is the first
/// instance of `(pluginId, pluginTaskId)` and its name still matches the
/// manifest title. Any other case — renamed on creation, an extra instance
/// alongside existing siblings, or a missing manifest declaration — keeps the
/// name as user-customized so manifest sync never overwrites it.
fn new_manifest_task_name_customized(
    db: &SqliteDbState,
    plugin_id: Option<&str>,
    plugin_task_id: Option<&str>,
    name: &str,
) -> Result<bool, String> {
    let (Some(plugin_id), Some(plugin_task_id)) = (plugin_id, plugin_task_id) else {
        return Ok(true);
    };
    let manifest_title = crate::plugins::store::get_installed_plugin(db, plugin_id)?
        .and_then(|plugin| {
            plugin
                .tasks
                .into_iter()
                .find(|task| task.id == plugin_task_id)
        })
        .map(|task| task.title);
    let Some(manifest_title) = manifest_title else {
        return Ok(true);
    };
    if name != manifest_title.trim() {
        return Ok(true);
    }
    let has_sibling = list_task_records(db)?.into_iter().any(|task| {
        task.source == TaskSource::Manifest
            && task.plugin_id.as_deref() == Some(plugin_id)
            && task.plugin_task_id.as_deref() == Some(plugin_task_id)
    });
    Ok(has_sibling)
}

/// Create or update a scheduled task.
///
/// Incoming secret values are merged onto the stored map; `clearSecrets`
/// removes entries. Script secret fields sent inside `values` are moved into
/// the encrypted map as well, so a caller that posts the whole form cannot
/// persist them in plain text by accident.
pub fn save_task(
    db: &SqliteDbState,
    paths: &PluginPaths,
    input: ScheduledTaskUpsertInput,
) -> Result<ScheduledTaskView, String> {
    let now = now_ms();
    let existing = match input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        Some(id) => Some(
            get_task_record(db, id)?
                .ok_or_else(|| format!("Scheduled task '{id}' was not found"))?,
        ),
        None => None,
    };
    // Explicit selections are validated and normalized (`inherit` becomes
    // `None`). An omitted selection on update keeps the stored override; on
    // create it stays empty (inherit).
    let proxy_selection = match input.proxy_selection {
        Some(selection) => normalize_proxy_selection(Some(selection))?,
        None => existing
            .as_ref()
            .and_then(|record| record.proxy_selection.clone()),
    };

    let script = match input.source {
        TaskSource::Script => {
            let script_id = optional_id(input.script_id.as_deref())
                .ok_or_else(|| "Script tasks require scriptId".to_string())?;
            Some(
                get_script(db, &script_id)?
                    .ok_or_else(|| format!("Task script '{script_id}' was not found"))?,
            )
        }
        TaskSource::Manifest | TaskSource::Dynamic => None,
    };
    let plugin_id = optional_id(input.plugin_id.as_deref());
    let plugin_task_id = optional_id(input.plugin_task_id.as_deref());
    let entry = optional_id(input.entry.as_deref());
    let tab_id = optional_id(input.tab_id.as_deref());

    match input.source {
        TaskSource::Script => {
            if script.is_none() {
                return Err("Script tasks require scriptId".to_string());
            }
        }
        TaskSource::Manifest | TaskSource::Dynamic => {
            if plugin_id.is_none() {
                return Err("Manifest and dynamic tasks require pluginId".to_string());
            }
            if plugin_task_id.is_none() {
                return Err("Manifest and dynamic tasks require pluginTaskId".to_string());
            }
        }
    }
    if input.runner == TaskRunner::Sandbox
        && input.source == TaskSource::Manifest
        && entry.is_none()
    {
        return Err("Sandbox manifest tasks require entry".to_string());
    }

    let name: String = input.name.trim().chars().take(100).collect();
    if name.is_empty() {
        return Err("Task name cannot be empty".to_string());
    }
    let description: String = input.description.trim().chars().take(2000).collect();
    let schedule = cron::normalize_schedule(&input.schedule)?;
    let timeout_secs = input.timeout_secs.clamp(1, 300);

    let mut domains = normalize_domains(&input.domains)?;
    if domains.is_empty() {
        if let Some(script) = &script {
            domains = script.domains.clone();
        }
    }

    let mut secrets = match &existing {
        Some(record) => decrypt_task_secrets(paths, record)?,
        None => BTreeMap::new(),
    };
    for key in &input.clear_secrets {
        secrets.remove(key.trim());
    }
    let mut secret_keys: HashSet<String> = script
        .as_ref()
        .map(|script| {
            script
                .fields
                .iter()
                .filter(|field| field.secret)
                .map(|field| field.key.clone())
                .collect()
        })
        .unwrap_or_default();
    if input.source == TaskSource::Manifest {
        secret_keys.extend(manifest_secret_keys(
            db,
            plugin_id.as_deref(),
            plugin_task_id.as_deref(),
        )?);
    }
    let mut values = BTreeMap::new();
    for (key, value) in input.values {
        let key = key.trim().to_string();
        if key.is_empty() {
            continue;
        }
        if secret_keys.contains(&key) {
            if let Some(text) = value.as_str() {
                if !text.is_empty() {
                    secrets.insert(key, text.to_string());
                }
            }
        } else {
            values.insert(key, value);
        }
    }
    for (key, value) in input.secrets {
        let key = key.trim();
        if key.is_empty() || value.is_empty() {
            continue;
        }
        secrets.insert(key.to_string(), value);
    }
    let secrets_enc = if secrets.is_empty() {
        String::new()
    } else {
        crypto::seal_json(paths, &secrets)?
    };

    let enabled = input.enabled;
    let jitter_minutes = input.jitter_minutes.min(MAX_JITTER_MINUTES);
    let (next_run_at, next_nominal_at) = if enabled {
        let (next_run_at, nominal_at) =
            cron::compute_next_run_with_jitter(&schedule, now, jitter_minutes)?;
        (Some(next_run_at), Some(nominal_at))
    } else {
        (None, None)
    };
    let max_retries = input.max_retries.min(MAX_TASK_RETRIES);
    let retry_delay_minutes = input
        .retry_delay_minutes
        .clamp(MIN_RETRY_DELAY_MINUTES, MAX_RETRY_DELAY_MINUTES);

    let (
        task_id,
        created_at,
        status_summary,
        last_run_at,
        last_status,
        last_duration_ms,
        last_message,
        last_error,
        consecutive_failures,
        retry_attempts,
    ) = match &existing {
        Some(record) => (
            record.id.clone(),
            record.created_at,
            record.status_summary.clone(),
            record.last_run_at,
            record.last_status.clone(),
            record.last_duration_ms,
            record.last_message.clone(),
            record.last_error.clone(),
            record.consecutive_failures,
            record.retry_attempts,
        ),
        None => (
            uuid::Uuid::new_v4().simple().to_string(),
            now,
            BTreeMap::new(),
            None,
            None,
            None,
            None,
            None,
            0,
            0,
        ),
    };
    let name_customized = match &existing {
        Some(record) => {
            if input.source == TaskSource::Manifest && name != record.name {
                true
            } else {
                record.name_customized
            }
        }
        None => {
            if input.source == TaskSource::Manifest {
                new_manifest_task_name_customized(
                    db,
                    plugin_id.as_deref(),
                    plugin_task_id.as_deref(),
                    &name,
                )?
            } else {
                false
            }
        }
    };

    let record = ScheduledTaskRecord {
        id: task_id.clone(),
        source: input.source,
        runner: input.runner,
        plugin_id,
        plugin_task_id,
        script_id: optional_id(input.script_id.as_deref()),
        entry,
        tab_id,
        name,
        name_customized,
        description,
        schedule,
        timeout_secs,
        enabled,
        notify_allowed: input.notify_allowed,
        notify_on_failure: input.notify_on_failure,
        max_retries,
        retry_delay_minutes,
        consecutive_failures,
        retry_attempts,
        jitter_minutes,
        proxy_selection,
        domains,
        values,
        secrets_enc,
        status_summary,
        last_run_at,
        next_run_at,
        next_nominal_at,
        last_status,
        last_duration_ms,
        last_message,
        last_error,
        created_at,
        updated_at: now,
    };
    insert_record(db, PluginEntityKind::ScheduledTask, &task_id, &record)?;
    if existing.is_none() && record.source == TaskSource::Manifest {
        if let (Some(plugin_id), Some(plugin_task_id)) = (
            record.plugin_id.as_deref(),
            record.plugin_task_id.as_deref(),
        ) {
            crate::plugins::store::clear_manifest_task_dismissed(
                db,
                plugin_id,
                plugin_task_id,
            )?;
        }
    }
    get_task_view(db, paths, &task_id)?
        .ok_or_else(|| format!("Scheduled task '{task_id}' disappeared after write"))
}

pub fn patch_task(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: &str,
    patch: ScheduledTaskPatchInput,
) -> Result<ScheduledTaskView, String> {
    let mut record =
        get_task_record(db, id)?.ok_or_else(|| format!("Scheduled task '{id}' was not found"))?;
    let schedule_changed = patch.schedule.is_some();
    let disabled = patch.enabled == Some(false);

    if let Some(name) = patch.name {
        let name: String = name.trim().chars().take(100).collect();
        if name.is_empty() {
            return Err("Task name cannot be empty".to_string());
        }
        if record.source == TaskSource::Manifest && name != record.name {
            record.name_customized = true;
        }
        record.name = name;
    }
    if let Some(description) = patch.description {
        record.description = description.trim().chars().take(2000).collect();
    }
    if let Some(schedule) = patch.schedule {
        record.schedule = cron::normalize_schedule(&schedule)?;
    }
    if let Some(timeout_secs) = patch.timeout_secs {
        record.timeout_secs = timeout_secs.clamp(1, 300);
    }
    if let Some(enabled) = patch.enabled {
        record.enabled = enabled;
    }
    if let Some(notify_allowed) = patch.notify_allowed {
        record.notify_allowed = notify_allowed;
    }
    if let Some(notify_on_failure) = patch.notify_on_failure {
        record.notify_on_failure = notify_on_failure;
    }
    if let Some(max_retries) = patch.max_retries {
        record.max_retries = max_retries.min(MAX_TASK_RETRIES);
    }
    if let Some(retry_delay_minutes) = patch.retry_delay_minutes {
        record.retry_delay_minutes =
            retry_delay_minutes.clamp(MIN_RETRY_DELAY_MINUTES, MAX_RETRY_DELAY_MINUTES);
    }
    if let Some(jitter_minutes) = patch.jitter_minutes {
        record.jitter_minutes = jitter_minutes.min(MAX_JITTER_MINUTES);
    }
    if let Some(selection) = patch.proxy_selection {
        record.proxy_selection = normalize_proxy_selection(Some(selection))?;
    }
    if let Some(domains) = patch.domains {
        record.domains = normalize_domains(&domains)?;
    }
    if schedule_changed || disabled {
        record.retry_attempts = 0;
    }

    let mut secrets = decrypt_task_secrets(paths, &record)?;
    for key in &patch.clear_secrets {
        secrets.remove(key.trim());
    }
    if let Some(values) = patch.values {
        let mut secret_keys = script_secret_keys(db, record.script_id.as_deref())?;
        if record.source == TaskSource::Manifest {
            secret_keys.extend(manifest_secret_keys(
                db,
                record.plugin_id.as_deref(),
                record.plugin_task_id.as_deref(),
            )?);
        }
        let mut plain_values = BTreeMap::new();
        for (key, value) in values {
            let key = key.trim().to_string();
            if key.is_empty() {
                continue;
            }
            if secret_keys.contains(&key) {
                if let Some(text) = value.as_str() {
                    if !text.is_empty() {
                        secrets.insert(key, text.to_string());
                    }
                }
            } else {
                plain_values.insert(key, value);
            }
        }
        record.values = plain_values;
    }
    for (key, value) in patch.secrets {
        let key = key.trim();
        if key.is_empty() || value.is_empty() {
            continue;
        }
        secrets.insert(key.to_string(), value);
    }
    record.secrets_enc = if secrets.is_empty() {
        String::new()
    } else {
        crypto::seal_json(paths, &secrets)?
    };

    let now = now_ms();
    if record.enabled {
        let (next_run_at, nominal_at) =
            cron::compute_next_run_with_jitter(&record.schedule, now, record.jitter_minutes)?;
        record.next_run_at = Some(next_run_at);
        record.next_nominal_at = Some(nominal_at);
    } else {
        record.next_run_at = None;
        record.next_nominal_at = None;
    }
    record.updated_at = now;
    insert_record(db, PluginEntityKind::ScheduledTask, &record.id, &record)?;
    get_task_view(db, paths, &record.id)?
        .ok_or_else(|| format!("Scheduled task '{id}' disappeared after update"))
}

fn remove_task_browser_profile_best_effort(paths: &PluginPaths, task_id: &str) {
    let dir = paths.task_browser_profile_dir(task_id);
    for attempt in 0..TASK_BROWSER_PROFILE_CLEAR_ATTEMPTS {
        match fs::remove_dir_all(&dir) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                if attempt + 1 < TASK_BROWSER_PROFILE_CLEAR_ATTEMPTS {
                    std::thread::sleep(TASK_BROWSER_PROFILE_CLEAR_RETRY_DELAY);
                } else {
                    log::warn!(
                        "Failed to delete built-in browser profile {} for task {}: {error}",
                        dir.display(),
                        task_id
                    );
                }
            }
        }
    }
}

fn delete_task_record(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: &str,
    mark_manifest_dismissed: bool,
    remove_browser_profile: bool,
) -> Result<bool, String> {
    let record = get_task_record(db, id)?;
    let deleted =
        db.with_conn(|conn| db_delete(conn, table(PluginEntityKind::ScheduledTask), id))?;
    if deleted {
        if mark_manifest_dismissed {
            if let Some(record) = record {
                if record.source == TaskSource::Manifest {
                    if let (Some(plugin_id), Some(plugin_task_id)) = (
                        record.plugin_id.as_deref(),
                        record.plugin_task_id.as_deref(),
                    ) {
                        let has_sibling = list_task_records(db)?.into_iter().any(|task| {
                            task.source == TaskSource::Manifest
                                && task.plugin_id.as_deref() == Some(plugin_id)
                                && task.plugin_task_id.as_deref() == Some(plugin_task_id)
                        });
                        if !has_sibling {
                            crate::plugins::store::mark_manifest_task_dismissed(
                                db,
                                plugin_id,
                                plugin_task_id,
                            )?;
                        }
                    }
                }
            }
        }
        if remove_browser_profile {
            remove_task_browser_profile_best_effort(paths, id);
        }
        runs::delete_runs_file(paths, id)?;
        delete_task_storage(paths, id)?;
    }
    Ok(deleted)
}

pub fn delete_task(db: &SqliteDbState, paths: &PluginPaths, id: &str) -> Result<bool, String> {
    delete_task_record(db, paths, id, true, true)
}

/// Delete a task record without removing its built-in browser profile.
///
/// Used by the IPC delete command, which tears the browser window down and
/// removes the profile asynchronously once the webview has released its files.
pub fn delete_task_without_browser_profile(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: &str,
) -> Result<bool, String> {
    delete_task_record(db, paths, id, true, false)
}

/// Remove every task owned by one plugin.
///
/// The records are always removed so no orphan can keep running after the
/// plugin is gone. Run logs and the encrypted storage are only deleted when
/// `purge_data` is true; otherwise a reinstall can still inspect them. The
/// built-in browser profile is always removed: a reinstalled plugin gets new
/// task ids, so a kept profile would be an unreachable login state on disk.
pub fn delete_tasks_for_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin_id: &str,
    purge_data: bool,
) -> Result<usize, String> {
    let mut deleted = 0;
    for task in list_task_records(db)? {
        if task.plugin_id.as_deref() != Some(plugin_id) {
            continue;
        }
        let removed =
            db.with_conn(|conn| db_delete(conn, table(PluginEntityKind::ScheduledTask), &task.id))?;
        if !removed {
            continue;
        }
        deleted += 1;
        remove_task_browser_profile_best_effort(paths, &task.id);
        if purge_data {
            if let Err(error) = runs::delete_runs_file(paths, &task.id) {
                log::warn!("Failed to delete task run log for {}: {error}", task.id);
            }
            if let Err(error) = delete_task_storage(paths, &task.id) {
                log::warn!("Failed to delete task storage for {}: {error}", task.id);
            }
        }
    }
    crate::plugins::store::clear_dismissed_manifest_tasks_for_plugin(db, plugin_id)?;
    Ok(deleted)
}

/// Materialize one plugin's `aiToolbox.tasks` declarations as scheduled tasks.
///
/// The sync is idempotent: tasks are matched by `(pluginId, pluginTaskId)`, new
/// declarations are inserted, existing rows only take their manifest-owned
/// metadata (name, description, runner, entry, tab, timeout, domains), and
/// manifest tasks that disappeared are deleted. User-owned state — `enabled`,
/// `schedule`, `values`, `secretsEnc`, runtime history and the status summary —
/// is never overwritten. Dynamic tasks are untouched.
pub fn sync_manifest_tasks_for_plugin(
    db: &SqliteDbState,
    paths: &PluginPaths,
    plugin: &InstalledPluginRecord,
) -> Result<(), String> {
    let now = now_ms();
    let dismissed_manifest_tasks =
        crate::plugins::store::get_plugin_settings(db)?.dismissed_manifest_tasks;
    let mut existing: Vec<ScheduledTaskRecord> = list_task_records(db)?
        .into_iter()
        .filter(|task| {
            task.source == TaskSource::Manifest
                && task.plugin_id.as_deref() == Some(plugin.id.as_str())
        })
        .collect();

    let mut plugin_domains = Vec::new();
    for raw in &plugin.net_allow_hosts {
        match normalize_domain(raw) {
            Ok(domain) => {
                if !plugin_domains.contains(&domain) {
                    plugin_domains.push(domain);
                }
            }
            Err(error) => log::warn!(
                "Plugin '{}' declares an invalid task network host: {error}",
                plugin.id
            ),
        }
    }

    for manifest_task in &plugin.tasks {
        let schedule = cron::normalize_schedule(&manifest_task.default_schedule)?;
        let timeout_secs = manifest_task.timeout_secs.clamp(1, 300);
        let domains = if manifest_task.domains.is_empty() {
            plugin_domains.clone()
        } else {
            let mut task_domains = Vec::new();
            for raw in &manifest_task.domains {
                match normalize_domain(raw) {
                    Ok(domain) => {
                        if !task_domains.contains(&domain) {
                            task_domains.push(domain);
                        }
                    }
                    Err(error) => log::warn!(
                        "Plugin '{}' task '{}' declares an invalid network domain: {error}",
                        plugin.id,
                        manifest_task.id
                    ),
                }
            }
            task_domains
        };

        let mut matched = Vec::new();
        let mut remaining = Vec::new();
        for task in existing.drain(..) {
            if task.plugin_task_id.as_deref() == Some(manifest_task.id.as_str()) {
                matched.push(task);
            } else {
                remaining.push(task);
            }
        }
        existing = remaining;

        if !matched.is_empty() {
            for mut record in matched {
                if !record.name_customized {
                    record.name = manifest_task.title.clone();
                }
                record.description = manifest_task.description.clone();
                record.runner = manifest_task.runner;
                record.entry = optional_id(Some(manifest_task.entry.as_str()));
                record.tab_id = manifest_task.tab_id.clone();
                record.timeout_secs = timeout_secs;
                record.domains = domains.clone();
                record.updated_at = now;
                insert_record(db, PluginEntityKind::ScheduledTask, &record.id, &record)?;
            }
            continue;
        }

        let dismissal_key = format!("{}:{}", plugin.id, manifest_task.id);
        if dismissed_manifest_tasks
            .iter()
            .any(|key| key == &dismissal_key)
        {
            continue;
        }

        let task_id = uuid::Uuid::new_v4().simple().to_string();
        let enabled = manifest_task.default_enabled;
        let next_run_at = if enabled {
            cron::compute_next_run_ms(&schedule, now).ok()
        } else {
            None
        };
        let record = ScheduledTaskRecord {
            id: task_id.clone(),
            source: TaskSource::Manifest,
            runner: manifest_task.runner,
            plugin_id: Some(plugin.id.clone()),
            plugin_task_id: Some(manifest_task.id.clone()),
            script_id: None,
            entry: optional_id(Some(manifest_task.entry.as_str())),
            tab_id: manifest_task.tab_id.clone(),
            name: manifest_task.title.clone(),
            name_customized: false,
            description: manifest_task.description.clone(),
            schedule: schedule.clone(),
            timeout_secs,
            enabled,
            notify_allowed: true,
            notify_on_failure: true,
            max_retries: 0,
            retry_delay_minutes: DEFAULT_RETRY_DELAY_MINUTES,
            consecutive_failures: 0,
            retry_attempts: 0,
            jitter_minutes: 0,
            proxy_selection: None,
            domains,
            values: BTreeMap::new(),
            secrets_enc: String::new(),
            status_summary: BTreeMap::new(),
            last_run_at: None,
            next_run_at,
            next_nominal_at: next_run_at,
            last_status: None,
            last_duration_ms: None,
            last_message: None,
            last_error: None,
            created_at: now,
            updated_at: now,
        };
        insert_record(db, PluginEntityKind::ScheduledTask, &task_id, &record)?;
    }

    // Anything still here was removed from the manifest.
    for record in existing {
        delete_task_record(db, paths, &record.id, false, true)?;
    }
    Ok(())
}

pub fn duplicate_task(
    db: &SqliteDbState,
    paths: &PluginPaths,
    id: &str,
) -> Result<ScheduledTaskView, String> {
    let source =
        get_task_record(db, id)?.ok_or_else(|| format!("Scheduled task '{id}' was not found"))?;
    let now = now_ms();
    let base: String = source.name.chars().take(95).collect();
    let name: String = format!("{base} (copy)").chars().take(100).collect();
    let new_id = uuid::Uuid::new_v4().simple().to_string();
    let record = ScheduledTaskRecord {
        id: new_id.clone(),
        name,
        name_customized: source.source == TaskSource::Manifest || source.name_customized,
        enabled: false,
        next_run_at: None,
        next_nominal_at: None,
        last_run_at: None,
        last_status: None,
        last_duration_ms: None,
        last_message: None,
        last_error: None,
        consecutive_failures: 0,
        retry_attempts: 0,
        status_summary: BTreeMap::new(),
        created_at: now,
        updated_at: now,
        // The encrypted map is keyed by the shared task key file, so the
        // ciphertext can be reused without exposing the plaintext.
        secrets_enc: source.secrets_enc.clone(),
        ..source
    };
    insert_record(db, PluginEntityKind::ScheduledTask, &new_id, &record)?;
    get_task_view(db, paths, &new_id)?
        .ok_or_else(|| "Duplicated scheduled task disappeared after write".to_string())
}

/// Post-execution state returned to the scheduler so it can decide whether a
/// host-level failure alert is due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskExecutionPostState {
    pub task_name: String,
    pub notify_allowed: bool,
    pub notify_on_failure: bool,
    pub is_failure: bool,
    pub will_retry: bool,
    pub retry_attempt: u32,
    pub max_retries: u32,
    pub retry_delay_minutes: u32,
    pub consecutive_failures: u32,
}

/// Persist the terminal state of one execution.
///
/// The read-modify-write happens under one connection lock so a concurrent
/// inline patch cannot lose the status summary or terminal fields.
pub fn record_task_execution_result(
    db: &SqliteDbState,
    task_id: &str,
    trigger: &str,
    outcome: &TaskExecutionOutcome,
) -> Result<TaskExecutionPostState, String> {
    let now = now_ms();
    let succeeded = outcome.success || outcome.status == "success";
    let is_failure = !succeeded
        && (outcome.status == "failed"
            || (!outcome.success && !matches!(outcome.status.as_str(), "skipped" | "cancelled")));
    db.with_conn(|conn| {
        let value = db_get(conn, table(PluginEntityKind::ScheduledTask), task_id)?
            .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
        let mut record: ScheduledTaskRecord = parse_value(value, "scheduled task")?;
        // Advance from the nominal time of the pending cycle, never from an
        // early jittered run, so the same cycle cannot fire twice.
        let next_base_ms = now.max(record.next_nominal_at.unwrap_or(now));
        record.last_run_at = Some((now - outcome.duration_ms.max(0)).max(0));
        record.last_status = Some(outcome.status.clone());
        record.last_duration_ms = Some(outcome.duration_ms);
        record.last_message = outcome.message.clone();
        record.last_error = outcome.error.clone();
        if let Some(patch) = &outcome.status_patch {
            for (key, value) in patch {
                record.status_summary.insert(key.clone(), value.clone());
            }
        }

        let mut will_retry = false;
        // Only a scheduled success (or a manual success that clears a pending
        // retry) consumes the current schedule cycle. Other manual/action
        // successes must leave a future scheduled occurrence untouched.
        let advances_schedule = succeeded && (trigger == "schedule" || record.retry_attempts > 0);
        if advances_schedule {
            record.consecutive_failures = 0;
            record.retry_attempts = 0;
            if record.enabled {
                let (next_run_at, nominal_at) = jittered_next_run(
                    &record.schedule,
                    next_base_ms,
                    record.jitter_minutes,
                );
                record.next_run_at = next_run_at;
                record.next_nominal_at = nominal_at;
            } else {
                record.next_run_at = None;
                record.next_nominal_at = None;
            }
        } else if trigger == "schedule" && is_failure {
            record.consecutive_failures = record.consecutive_failures.saturating_add(1);
            if record.enabled
                && record.max_retries > 0
                && record.retry_attempts < record.max_retries
            {
                record.retry_attempts += 1;
                let delay_minutes = record
                    .retry_delay_minutes
                    .clamp(MIN_RETRY_DELAY_MINUTES, MAX_RETRY_DELAY_MINUTES);
                // Retries are exact delays without jitter; the nominal time of
                // the current cycle stays so a later success or exhaustion
                // still advances past it.
                record.next_run_at = Some(now + i64::from(delay_minutes) * 60_000);
                will_retry = true;
            } else {
                record.retry_attempts = 0;
                if record.enabled {
                    let (next_run_at, nominal_at) = jittered_next_run(
                        &record.schedule,
                        next_base_ms,
                        record.jitter_minutes,
                    );
                    record.next_run_at = next_run_at;
                    record.next_nominal_at = nominal_at;
                } else {
                    record.next_run_at = None;
                    record.next_nominal_at = None;
                }
            }
        } else {
            if succeeded {
                record.consecutive_failures = 0;
                record.retry_attempts = 0;
            }
            if !record.enabled {
                record.next_run_at = None;
                record.next_nominal_at = None;
            } else if record.next_run_at.map(|next| next <= now).unwrap_or(true) {
                // Manual / action runs and skipped or cancelled schedule runs must
                // not postpone a future scheduled occurrence, but an expired or
                // missing one is recomputed so the task stays on schedule. Manual
                // runs restart from now; skipped/cancelled scheduled runs advance
                // past the pending cycle's nominal time so an early skip does not
                // fire again at the nominal time.
                let from_ms = if trigger == "schedule" { next_base_ms } else { now };
                let (next_run_at, nominal_at) = jittered_next_run(
                    &record.schedule,
                    from_ms,
                    record.jitter_minutes,
                );
                record.next_run_at = next_run_at;
                record.next_nominal_at = nominal_at;
            }
        }

        record.updated_at = now;
        let post = TaskExecutionPostState {
            task_name: record.name.clone(),
            notify_allowed: record.notify_allowed,
            notify_on_failure: record.notify_on_failure,
            is_failure,
            will_retry,
            retry_attempt: record.retry_attempts,
            max_retries: record.max_retries,
            retry_delay_minutes: record
                .retry_delay_minutes
                .clamp(MIN_RETRY_DELAY_MINUTES, MAX_RETRY_DELAY_MINUTES),
            consecutive_failures: record.consecutive_failures,
        };
        let value = record_to_value(&record)?;
        db_put(
            conn,
            table(PluginEntityKind::ScheduledTask),
            task_id,
            &value,
        )?;
        Ok(post)
    })
}

/// Persist the `patchForm` returned by a run onto the task record.
///
/// Keys declared as secret by the owning script or manifest are merged into the
/// encrypted secrets map and always stripped from the in-memory outcome so
/// they never reach the IPC response; other keys are written to `values`.
pub fn apply_task_patch_form(
    db: &SqliteDbState,
    paths: &PluginPaths,
    task_id: &str,
    outcome: &mut TaskExecutionOutcome,
) -> Result<(), String> {
    let result = apply_task_patch_form_inner(db, paths, task_id, outcome);
    if result.is_err() {
        // Any early failure must never hand plaintext secret fields back to
        // the caller through the IPC response.
        outcome.patch_form = None;
    }
    result
}

fn apply_task_patch_form_inner(
    db: &SqliteDbState,
    paths: &PluginPaths,
    task_id: &str,
    outcome: &mut TaskExecutionOutcome,
) -> Result<(), String> {
    let Some(patch) = outcome.patch_form.as_mut() else {
        return Ok(());
    };
    if patch.is_empty() {
        outcome.patch_form = None;
        return Ok(());
    }
    let Some(record) = get_task_record(db, task_id)? else {
        return Err(format!("Scheduled task '{task_id}' was not found"));
    };
    let mut secret_keys = script_secret_keys(db, record.script_id.as_deref())?;
    secret_keys.extend(manifest_secret_keys(
        db,
        record.plugin_id.as_deref(),
        record.plugin_task_id.as_deref(),
    )?);

    let mut secret_patch = BTreeMap::new();
    let mut plain_patch = BTreeMap::new();
    for (key, value) in patch.iter() {
        if secret_keys.contains(key) {
            if !value.is_null() {
                let text = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                secret_patch.insert(key.clone(), text);
            }
        } else {
            plain_patch.insert(key.clone(), value.clone());
        }
    }
    // Strip secret keys before any fallible persistence step so a failure can
    // never leak plaintext secrets back through the IPC response.
    for key in &secret_keys {
        patch.remove(key);
    }
    if patch.is_empty() {
        outcome.patch_form = None;
    }
    if secret_patch.is_empty() && plain_patch.is_empty() {
        return Ok(());
    }

    let mut record = record;
    if !secret_patch.is_empty() {
        let mut secrets = decrypt_task_secrets(paths, &record)?;
        for (key, value) in secret_patch {
            secrets.insert(key, value);
        }
        record.secrets_enc = crypto::seal_json(paths, &secrets)?;
    }
    for (key, value) in plain_patch {
        record.values.insert(key, value);
    }
    record.updated_at = now_ms();
    insert_record(db, PluginEntityKind::ScheduledTask, &record.id, &record)
}

// ---- encrypted per-task storage -------------------------------------------

fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    let temp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    fs::write(&temp, contents)
        .map_err(|error| format!("Failed to write {}: {error}", temp.display()))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("Failed to replace {}: {error}", path.display())
    })
}

pub fn read_task_storage(
    paths: &PluginPaths,
    task_id: &str,
) -> Result<BTreeMap<String, String>, String> {
    let path = paths.task_storage_path(task_id);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let envelope = fs::read_to_string(&path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    if envelope.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    crypto::open_json(paths, envelope.trim())
}

pub fn write_task_storage(
    paths: &PluginPaths,
    task_id: &str,
    values: &BTreeMap<String, String>,
) -> Result<(), String> {
    if values.len() > MAX_STORAGE_KEYS {
        return Err(format!(
            "Task storage may contain at most {MAX_STORAGE_KEYS} keys"
        ));
    }
    let plain = serde_json::to_vec(values)
        .map_err(|error| format!("Failed to encode task storage: {error}"))?;
    if plain.len() > MAX_STORAGE_BYTES {
        return Err("Task storage exceeds the 256 KiB limit".to_string());
    }
    let envelope = crypto::seal_bytes(paths, &plain)?;
    write_atomic(&paths.task_storage_path(task_id), envelope.as_bytes())
}

pub fn delete_task_storage(paths: &PluginPaths, task_id: &str) -> Result<(), String> {
    let path = paths.task_storage_path(task_id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Failed to delete {}: {error}", path.display())),
    }
}

// ---- notification settings -------------------------------------------------

fn notify_header_names(paths: &PluginPaths, envelope: &str) -> Vec<String> {
    if envelope.trim().is_empty() {
        return Vec::new();
    }
    match crypto::open_json::<BTreeMap<String, String>>(paths, envelope) {
        Ok(headers) => headers.keys().cloned().collect(),
        Err(error) => {
            log::warn!("Failed to decrypt task notification headers: {error}");
            Vec::new()
        }
    }
}

pub fn get_notify_settings_record(db: &SqliteDbState) -> Result<TaskNotifySettingsRecord, String> {
    let value = db.with_conn(|conn| {
        db_get(
            conn,
            table(PluginEntityKind::TaskNotifySettings),
            NOTIFY_SETTINGS_ID,
        )
    })?;
    match value {
        None => Ok(TaskNotifySettingsRecord::default()),
        Some(value) => parse_value(value, "task notification settings"),
    }
}

/// Materialize the channel list, projecting the legacy single-channel
/// settings onto fixed ids when no explicit list has been saved yet.
pub(crate) fn effective_channels(
    record: &TaskNotifySettingsRecord,
) -> Vec<TaskNotifyChannelRecord> {
    if !record.channels.is_empty() {
        return record.channels.clone();
    }
    let mut channels = Vec::new();
    if record.webhook.enabled
        || !record.webhook.url.trim().is_empty()
        || !record.webhook.headers_enc.trim().is_empty()
    {
        channels.push(TaskNotifyChannelRecord {
            id: "webhook-default".to_string(),
            kind: TaskNotifyChannelKind::Webhook,
            enabled: record.webhook.enabled,
            url: record.webhook.url.clone(),
            headers_enc: record.webhook.headers_enc.clone(),
            ..Default::default()
        });
    }
    if record.telegram.enabled
        || !record.telegram.chat_id.trim().is_empty()
        || !record.telegram.bot_token_enc.trim().is_empty()
    {
        channels.push(TaskNotifyChannelRecord {
            id: "telegram-default".to_string(),
            kind: TaskNotifyChannelKind::Telegram,
            enabled: record.telegram.enabled,
            bot_token_enc: record.telegram.bot_token_enc.clone(),
            chat_id: record.telegram.chat_id.clone(),
            api_base: record.telegram.api_base.clone(),
            ..Default::default()
        });
    }
    if record.bark.enabled || !record.bark.device_key_enc.trim().is_empty() {
        channels.push(TaskNotifyChannelRecord {
            id: "bark-default".to_string(),
            kind: TaskNotifyChannelKind::Bark,
            enabled: record.bark.enabled,
            server_url: record.bark.server_url.clone(),
            device_key_enc: record.bark.device_key_enc.clone(),
            group: record.bark.group.clone(),
            sound: record.bark.sound.clone(),
            ..Default::default()
        });
    }
    channels
}

fn channel_views(
    paths: &PluginPaths,
    record: &TaskNotifySettingsRecord,
) -> Vec<TaskNotifyChannelView> {
    effective_channels(record)
        .into_iter()
        .map(|channel| TaskNotifyChannelView {
            id: channel.id,
            kind: channel.kind,
            name: channel.name,
            enabled: channel.enabled,
            message_format: channel.message_format,
            strip_markdown: channel.strip_markdown,
            url: channel.url,
            has_secret: !channel.secret_enc.trim().is_empty(),
            has_headers: !channel.headers_enc.trim().is_empty(),
            header_names: notify_header_names(paths, &channel.headers_enc),
            chat_id: channel.chat_id,
            api_base: channel.api_base,
            has_bot_token: !channel.bot_token_enc.trim().is_empty(),
            server_url: channel.server_url,
            group: channel.group,
            sound: channel.sound,
            has_device_key: !channel.device_key_enc.trim().is_empty(),
        })
        .collect()
}

pub fn get_notify_settings_view(
    db: &SqliteDbState,
    paths: &PluginPaths,
) -> Result<TaskNotifySettingsView, String> {
    let record = get_notify_settings_record(db)?;
    Ok(record.to_view(channel_views(paths, &record)))
}

fn channel_name_suffix(channel: &TaskNotifyChannelRecord) -> String {
    let name = channel.name.trim();
    if name.is_empty() {
        String::new()
    } else {
        format!(" for '{name}'")
    }
}

fn validate_notify_settings(record: &TaskNotifySettingsRecord) -> Result<(), String> {
    for channel in effective_channels(record) {
        if !channel.enabled {
            continue;
        }
        let suffix = channel_name_suffix(&channel);
        match channel.kind {
            TaskNotifyChannelKind::Wecom => {
                validate_http_url(&channel.url, "WeCom webhook URL")?;
            }
            TaskNotifyChannelKind::Dingtalk => {
                validate_http_url(&channel.url, "DingTalk webhook URL")?;
            }
            TaskNotifyChannelKind::Webhook => {
                validate_http_url(&channel.url, "Webhook URL")?;
            }
            TaskNotifyChannelKind::Telegram => {
                if channel.bot_token_enc.trim().is_empty() {
                    return Err(format!(
                        "Telegram notifications require a bot token{suffix}"
                    ));
                }
                if channel.chat_id.trim().is_empty() {
                    return Err(format!("Telegram notifications require a chat id{suffix}"));
                }
                validate_http_url(&channel.api_base, "Telegram API base")?;
            }
            TaskNotifyChannelKind::Bark => {
                if channel.device_key_enc.trim().is_empty() {
                    return Err(format!("Bark notifications require a device key{suffix}"));
                }
                validate_http_url(&channel.server_url, "Bark server URL")?;
            }
        }
    }
    Ok(())
}

fn unique_channel_id(used: &HashSet<String>, baseline: &[TaskNotifyChannelRecord]) -> String {
    loop {
        let suffix = uuid::Uuid::new_v4().simple().to_string();
        let id = format!("ch-{}", &suffix[..8]);
        if !used.contains(&id) && !baseline.iter().any(|channel| channel.id == id) {
            return id;
        }
    }
}

/// Apply a partial update in memory, sealing any plaintext secrets.
///
/// Validation is deliberately left to [`save_notify_settings`] so a settings
/// form can test partially completed drafts.
pub fn apply_notify_patch(
    paths: &PluginPaths,
    record: &mut TaskNotifySettingsRecord,
    patch: &TaskNotifySettingsPatch,
) -> Result<(), String> {
    if let Some(desktop) = &patch.desktop {
        if let Some(enabled) = desktop.enabled {
            record.desktop.enabled = enabled;
        }
    }
    if let Some(channel_patches) = &patch.channels {
        if channel_patches.len() > MAX_NOTIFY_CHANNELS {
            return Err(format!(
                "A maximum of {MAX_NOTIFY_CHANNELS} notification channels is allowed"
            ));
        }
        let baseline = effective_channels(record);
        let mut used_ids = HashSet::new();
        let mut next = Vec::with_capacity(channel_patches.len());
        for channel_patch in channel_patches {
            let requested_id = channel_patch.id.as_deref().map(str::trim).unwrap_or("");
            let mut channel = if requested_id.is_empty() {
                TaskNotifyChannelRecord {
                    id: unique_channel_id(&used_ids, &baseline),
                    ..Default::default()
                }
            } else if let Some(existing) =
                baseline.iter().find(|channel| channel.id == requested_id)
            {
                existing.clone()
            } else {
                TaskNotifyChannelRecord {
                    id: requested_id.to_string(),
                    ..Default::default()
                }
            };
            if !used_ids.insert(channel.id.clone()) {
                return Err(format!("Duplicate notification channel id: {}", channel.id));
            }
            channel.kind = channel_patch.kind;
            if let Some(name) = &channel_patch.name {
                channel.name = name.trim().chars().take(120).collect();
            }
            if let Some(enabled) = channel_patch.enabled {
                channel.enabled = enabled;
            }
            if let Some(message_format) = channel_patch.message_format {
                channel.message_format = message_format;
            }
            if let Some(strip_markdown) = channel_patch.strip_markdown {
                channel.strip_markdown = strip_markdown;
            }
            if let Some(url) = &channel_patch.url {
                channel.url = url.trim().to_string();
            }
            if let Some(chat_id) = &channel_patch.chat_id {
                channel.chat_id = chat_id.trim().to_string();
            }
            if let Some(api_base) = &channel_patch.api_base {
                let api_base = api_base.trim();
                channel.api_base = if api_base.is_empty() {
                    super::types::DEFAULT_TELEGRAM_API_BASE.to_string()
                } else {
                    api_base.to_string()
                };
            }
            if let Some(server_url) = &channel_patch.server_url {
                let server_url = server_url.trim();
                channel.server_url = if server_url.is_empty() {
                    super::types::DEFAULT_BARK_SERVER_URL.to_string()
                } else {
                    server_url.to_string()
                };
            }
            if let Some(group) = &channel_patch.group {
                channel.group = group.trim().to_string();
            }
            if let Some(sound) = &channel_patch.sound {
                channel.sound = sound.trim().to_string();
            }
            if channel_patch.clear_secret == Some(true) {
                channel.secret_enc.clear();
            } else if let Some(secret) = &channel_patch.secret {
                let secret = secret.trim();
                if !secret.is_empty() {
                    channel.secret_enc = crypto::seal_bytes(paths, secret.as_bytes())?;
                }
            }
            if channel_patch.clear_bot_token == Some(true) {
                channel.bot_token_enc.clear();
            } else if let Some(token) = &channel_patch.bot_token {
                let token = token.trim();
                if !token.is_empty() {
                    channel.bot_token_enc = crypto::seal_bytes(paths, token.as_bytes())?;
                }
            }
            if channel_patch.clear_device_key == Some(true) {
                channel.device_key_enc.clear();
            } else if let Some(device_key) = &channel_patch.device_key {
                let device_key = device_key.trim();
                if !device_key.is_empty() {
                    channel.device_key_enc = crypto::seal_bytes(paths, device_key.as_bytes())?;
                }
            }
            if channel_patch.clear_headers == Some(true) {
                channel.headers_enc.clear();
                channel.header_names.clear();
            } else if let Some(headers) = &channel_patch.headers {
                let mut map = BTreeMap::new();
                for (key, value) in headers {
                    let key = key.trim();
                    let value = value.trim();
                    if !key.is_empty() && !value.is_empty() {
                        map.insert(key.to_string(), value.to_string());
                    }
                }
                if map.is_empty() {
                    channel.headers_enc.clear();
                    channel.header_names.clear();
                } else {
                    channel.header_names = map.keys().cloned().collect();
                    channel.headers_enc = crypto::seal_json(paths, &map)?;
                }
            }
            next.push(channel);
        }
        record.channels = next;
        // The explicit list is authoritative from now on. Clearing the legacy
        // singletons also prevents a channel from being sent twice.
        record.webhook = Default::default();
        record.telegram = Default::default();
        record.bark = Default::default();
    }
    Ok(())
}

pub fn save_notify_settings(
    db: &SqliteDbState,
    paths: &PluginPaths,
    patch: TaskNotifySettingsPatch,
) -> Result<TaskNotifySettingsView, String> {
    let mut record = get_notify_settings_record(db)?;
    apply_notify_patch(paths, &mut record, &patch)?;
    validate_notify_settings(&record)?;
    let value = record_to_value(&record)?;
    db.with_conn(|conn| {
        db_put(
            conn,
            table(PluginEntityKind::TaskNotifySettings),
            NOTIFY_SETTINGS_ID,
            &value,
        )
    })?;
    Ok(record.to_view(channel_views(paths, &record)))
}

/// Decrypt one notification secret (bot token or device key).
pub fn decrypt_notify_secret(
    paths: &PluginPaths,
    envelope: &str,
    label: &str,
) -> Result<String, String> {
    if envelope.trim().is_empty() {
        return Err(format!("{label} is not configured"));
    }
    let bytes = crypto::open_bytes(paths, envelope)
        .map_err(|_| format!("{label} could not be decrypted; save it again"))?;
    String::from_utf8(bytes).map_err(|_| format!("{label} is not valid UTF-8"))
}

pub fn decrypt_notify_headers(
    paths: &PluginPaths,
    envelope: &str,
) -> Result<BTreeMap<String, String>, String> {
    if envelope.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    crypto::open_json(paths, envelope)
        .map_err(|_| "Webhook headers could not be decrypted; save them again".to_string())
}

// ---- CF auto-solve (captcha) settings --------------------------------------

pub fn get_captcha_settings_record(
    db: &SqliteDbState,
) -> Result<TaskCaptchaSettingsRecord, String> {
    let value = db.with_conn(|conn| {
        db_get(
            conn,
            table(PluginEntityKind::TaskCaptchaSettings),
            CAPTCHA_SETTINGS_ID,
        )
    })?;
    let Some(value) = value else {
        return Ok(TaskCaptchaSettingsRecord::default());
    };
    // Schema v1 records are intentionally discarded instead of migrated.
    match serde_json::from_value::<TaskCaptchaSettingsRecord>(value) {
        Ok(record) if record.schema_version == CAPTCHA_SETTINGS_SCHEMA_VERSION => Ok(record),
        _ => Ok(TaskCaptchaSettingsRecord::default()),
    }
}

pub fn get_captcha_settings_view(
    db: &SqliteDbState,
    _paths: &PluginPaths,
) -> Result<TaskCaptchaSettingsView, String> {
    Ok(get_captcha_settings_record(db)?.to_view())
}

fn new_captcha_service_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn restore_masked_secret_headers(
    template: &mut TaskCaptchaRequestTemplate,
    previous: Option<&TaskCaptchaRequestTemplate>,
) -> Result<(), String> {
    for header in &mut template.headers {
        if header.value.trim() != "***" {
            continue;
        }
        if !crate::control_api::redact::is_secret_header_name(&header.name) {
            continue;
        }
        let restored = previous.and_then(|old| {
            old.headers
                .iter()
                .find(|candidate| {
                    candidate.name.trim().eq_ignore_ascii_case(header.name.trim())
                        && !candidate.value.trim().is_empty()
                        && candidate.value.trim() != "***"
                })
                .map(|candidate| candidate.value.clone())
        });
        match restored {
            Some(value) => header.value = value,
            None => {
                return Err(format!(
                    "Template header '{}' contains a redaction placeholder; enter the real value or remove the header",
                    header.name.trim()
                ))
            }
        }
    }
    Ok(())
}

fn restore_masked_action_headers(
    action: &mut TaskCaptchaActionConfig,
    previous: Option<&TaskCaptchaActionConfig>,
) -> Result<(), String> {
    restore_masked_secret_headers(&mut action.submit, previous.map(|old| &old.submit))?;
    restore_masked_secret_headers(
        &mut action.poll.request,
        previous.map(|old| &old.poll.request),
    )?;
    Ok(())
}

fn apply_captcha_service_fields(
    paths: &PluginPaths,
    service: &mut TaskCaptchaServiceRecord,
    patch: &TaskCaptchaServicePatch,
    previous: Option<&TaskCaptchaServiceRecord>,
) -> Result<(), String> {
    if let Some(preset) = patch.preset {
        service.preset = preset;
    }
    if let Some(name) = &patch.name {
        service.name = name.trim().to_string();
    }
    if let Some(enabled) = patch.enabled {
        service.enabled = enabled;
    }
    if let Some(base_url) = &patch.base_url {
        service.base_url = base_url.trim().trim_end_matches('/').to_string();
    }
    if let Some(timeout_secs) = patch.timeout_secs {
        service.timeout_secs = timeout_secs;
    }
    if patch.clear_api_key == Some(true) {
        service.api_key_enc.clear();
    } else if let Some(api_key) = &patch.api_key {
        let api_key = api_key.trim();
        if api_key == "***" {
            return Err(
                "CF auto-solve API key cannot be the redaction placeholder; enter a new key or clear the saved key"
                    .to_string(),
            );
        }
        if !api_key.is_empty() {
            service.api_key_enc = crypto::seal_bytes(paths, api_key.as_bytes())?;
        }
    }
    if let Some(turnstile) = &patch.turnstile {
        let mut next = turnstile.clone();
        restore_masked_action_headers(&mut next, previous.map(|old| &old.turnstile))?;
        service.turnstile = next;
    }
    if let Some(cf_clearance) = &patch.cf_clearance {
        let mut next = cf_clearance.clone();
        restore_masked_action_headers(&mut next, previous.map(|old| &old.cf_clearance))?;
        service.cf_clearance = next;
    }
    if let Some(probe) = &patch.probe {
        let mut next = probe.clone();
        restore_masked_secret_headers(
            &mut next.request,
            previous.map(|old| &old.probe.request),
        )?;
        service.probe = next;
    }
    Ok(())
}

fn new_service_from_patch(
    paths: &PluginPaths,
    patch: &TaskCaptchaServicePatch,
    requested_id: Option<&str>,
) -> Result<TaskCaptchaServiceRecord, String> {
    let mut service = match patch.preset.unwrap_or_default() {
        TaskCaptchaServicePreset::FlareSolverr => {
            super::captcha::flaresolverr_service_preset()
        }
        TaskCaptchaServicePreset::Custom => super::captcha::custom_service_template(),
    };
    service.id = requested_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .unwrap_or_else(new_captcha_service_id);
    apply_captcha_service_fields(paths, &mut service, patch, None)?;
    Ok(service)
}

fn add_captcha_service_to_record(
    paths: &PluginPaths,
    record: &mut TaskCaptchaSettingsRecord,
    patch: &TaskCaptchaServicePatch,
) -> Result<(), String> {
    if record.services.len() >= MAX_CAPTCHA_SERVICES {
        return Err(format!(
            "At most {MAX_CAPTCHA_SERVICES} CF auto-solve services can be configured"
        ));
    }
    let requested_id = patch
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    if let Some(id) = requested_id {
        if record.services.iter().any(|service| service.id == id) {
            return Err(format!("CF auto-solve service id '{id}' already exists"));
        }
    }
    let service = new_service_from_patch(paths, patch, requested_id)?;
    record.services.push(service);
    Ok(())
}

fn apply_service_patch(
    paths: &PluginPaths,
    record: &mut TaskCaptchaSettingsRecord,
    service_id: &str,
    patch: &TaskCaptchaServicePatch,
) -> Result<(), String> {
    let service_id = service_id.trim();
    let index = record
        .services
        .iter()
        .position(|service| service.id == service_id)
        .ok_or_else(|| format!("CF auto-solve service '{service_id}' was not found"))?;
    let previous = record.services[index].clone();
    let mut updated = previous.clone();
    apply_captcha_service_fields(paths, &mut updated, patch, Some(&previous))?;
    updated.id = service_id.to_string();
    record.services[index] = updated;
    Ok(())
}

/// Validate a settings patch in memory without persisting it.
pub fn preview_save_captcha_settings(
    db: &SqliteDbState,
    paths: &PluginPaths,
    patch: &TaskCaptchaSettingsPatch,
) -> Result<TaskCaptchaSettingsRecord, String> {
    let mut record = get_captcha_settings_record(db)?;
    apply_captcha_patch(paths, &mut record, patch)?;
    validate_captcha_settings(db, &record)?;
    Ok(record)
}

/// Validate adding one service in memory without persisting it.
pub fn preview_add_captcha_service(
    db: &SqliteDbState,
    paths: &PluginPaths,
    service: &TaskCaptchaServicePatch,
) -> Result<TaskCaptchaSettingsRecord, String> {
    let mut record = get_captcha_settings_record(db)?;
    add_captcha_service_to_record(paths, &mut record, service)?;
    validate_captcha_settings(db, &record)?;
    Ok(record)
}

/// Validate updating one service in memory without persisting it.
pub fn preview_update_captcha_service(
    db: &SqliteDbState,
    paths: &PluginPaths,
    service_id: &str,
    patch: &TaskCaptchaServicePatch,
) -> Result<TaskCaptchaSettingsRecord, String> {
    let mut record = get_captcha_settings_record(db)?;
    apply_service_patch(paths, &mut record, service_id, patch)?;
    validate_captcha_settings(db, &record)?;
    Ok(record)
}

/// Resolve and validate the target service for a connection test without
/// persisting anything. Connection tests may run while CF auto-solve is
/// disabled, so only the selected service and the effective proxy selection
/// after merging any draft patch are validated.
pub fn preview_test_captcha_service(
    db: &SqliteDbState,
    paths: &PluginPaths,
    service_id: Option<&str>,
    draft_patch: Option<&TaskCaptchaSettingsPatch>,
) -> Result<TaskCaptchaServiceRecord, String> {
    let mut record = get_captcha_settings_record(db)?;
    if let Some(patch) = draft_patch {
        apply_captcha_patch(paths, &mut record, patch)?;
    }
    if let Some(selection) = &record.proxy_selection {
        validate_captcha_proxy_selection(db, selection)?;
    }
    let requested_id = service_id
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let target = match requested_id {
        Some(id) => record
            .services
            .iter()
            .find(|service| service.id == id)
            .cloned()
            .ok_or_else(|| format!("The selected CF auto-solve service '{id}' was not found"))?,
        None => record
            .services
            .iter()
            .find(|service| service.enabled)
            .or_else(|| record.services.first())
            .cloned()
            .ok_or_else(|| {
                "No CF auto-solve service is configured; service not found".to_string()
            })?,
    };
    validate_captcha_service(&target)?;
    Ok(target)
}

fn persist_captcha_settings(
    db: &SqliteDbState,
    mut record: TaskCaptchaSettingsRecord,
) -> Result<TaskCaptchaSettingsView, String> {
    record.schema_version = CAPTCHA_SETTINGS_SCHEMA_VERSION;
    validate_captcha_settings(db, &record)?;
    let value = record_to_value(&record)?;
    db.with_conn(|conn| {
        db_put(
            conn,
            table(PluginEntityKind::TaskCaptchaSettings),
            CAPTCHA_SETTINGS_ID,
            &value,
        )
    })?;
    Ok(record.to_view())
}

/// Apply a partial update in memory, sealing any plaintext API keys.
///
/// Validation is deliberately left to [`save_captcha_settings`] and the
/// connection test command so partially completed drafts can be tested.
pub fn apply_captcha_patch(
    paths: &PluginPaths,
    record: &mut TaskCaptchaSettingsRecord,
    patch: &TaskCaptchaSettingsPatch,
) -> Result<(), String> {
    if let Some(enabled) = patch.enabled {
        record.enabled = enabled;
    }
    if let Some(selection) = &patch.proxy_selection {
        record.proxy_selection = normalize_captcha_proxy_selection(Some(selection.clone()))?;
    }
    let Some(service_patches) = &patch.services else {
        return Ok(());
    };
    if service_patches.len() > MAX_CAPTCHA_SERVICES {
        return Err(format!(
            "At most {MAX_CAPTCHA_SERVICES} CF auto-solve services can be configured"
        ));
    }
    let baseline: std::collections::HashMap<String, TaskCaptchaServiceRecord> = record
        .services
        .iter()
        .filter(|service| !service.id.trim().is_empty())
        .map(|service| (service.id.clone(), service.clone()))
        .collect();
    let mut merged: Vec<TaskCaptchaServiceRecord> = Vec::with_capacity(service_patches.len());
    let mut seen_ids: HashSet<String> = HashSet::new();
    for service_patch in service_patches {
        let requested_id = service_patch
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let existing_id = requested_id.and_then(|id| baseline.get(id).map(|_| id));
        let mut service = match existing_id {
            Some(id) => {
                let previous = baseline
                    .get(id)
                    .cloned()
                    .expect("existing id comes from baseline");
                let mut existing = previous.clone();
                apply_captcha_service_fields(
                    paths,
                    &mut existing,
                    service_patch,
                    Some(&previous),
                )?;
                existing
            }
            None => new_service_from_patch(paths, service_patch, requested_id)?,
        };
        if service.id.trim().is_empty() {
            service.id = new_captcha_service_id();
        }
        if !seen_ids.insert(service.id.clone()) {
            return Err(format!(
                "Duplicate CF auto-solve service id '{}'",
                service.id
            ));
        }
        merged.push(service);
    }
    record.services = merged;
    Ok(())
}

/// Normalize one CF auto-solve proxy selection.
///
/// `proxySelection` selects the local connection proxy used to reach the
/// solver service URL, so every task proxy mode is accepted: `inherit`,
/// `system`, `direct` and `profile`. `inherit` collapses to `None` so it is
/// never persisted.
pub fn normalize_captcha_proxy_selection(
    selection: Option<ProxySelection>,
) -> Result<Option<ProxySelection>, String> {
    let Some(selection) = selection else {
        return Ok(None);
    };
    let mode = selection.mode.trim().to_ascii_lowercase();
    let proxy_id = selection
        .proxy_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    match mode.as_str() {
        "" | "inherit" => {
            if proxy_id.is_some() {
                return Err(
                    "CF auto-solve proxy mode 'inherit' does not accept a proxyId".to_string(),
                );
            }
            Ok(None)
        }
        "direct" => {
            if proxy_id.is_some() {
                return Err(
                    "CF auto-solve proxy mode 'direct' does not accept a proxyId".to_string(),
                );
            }
            Ok(Some(ProxySelection::direct()))
        }
        "system" => {
            if proxy_id.is_some() {
                return Err(
                    "CF auto-solve proxy mode 'system' does not accept a proxyId".to_string(),
                );
            }
            Ok(Some(ProxySelection::system()))
        }
        "profile" => {
            let proxy_id = proxy_id.ok_or_else(|| {
                "CF auto-solve proxy mode 'profile' requires a proxyId".to_string()
            })?;
            Ok(Some(ProxySelection::profile(proxy_id)))
        }
        other => Err(format!(
            "Invalid CF auto-solve proxy mode '{other}'; expected inherit, system, direct or profile"
        )),
    }
}

/// Validate a CF auto-solve proxy selection against the named proxy pool.
///
/// A `profile` selection must reference an existing, enabled profile; HTTP,
/// HTTPS and SOCKS5 profiles are all supported because this proxy only connects
/// the local client to the solver service URL.
pub fn validate_captcha_proxy_selection(
    db: &SqliteDbState,
    selection: &ProxySelection,
) -> Result<(), String> {
    let Some(selection) = normalize_captcha_proxy_selection(Some(selection.clone()))? else {
        return Ok(());
    };
    if selection.mode != "profile" {
        return Ok(());
    }
    let proxy_id = selection.proxy_id.as_deref().unwrap_or_default();
    let profile = find_proxy_profile_by_id(db, proxy_id)?.ok_or_else(|| {
        format!("Selected CF auto-solve proxy profile '{proxy_id}' was not found")
    })?;
    if !profile.enabled {
        return Err(format!(
            "Selected CF auto-solve proxy profile '{proxy_id}' is disabled"
        ));
    }
    Ok(())
}

fn validate_parse_paths(paths: &[String], label: &str) -> Result<(), String> {
    for raw in paths {
        if raw.trim().is_empty() {
            continue;
        }
        super::captcha::validate_json_path(raw).map_err(|error| format!("{label}: {error}"))?;
    }
    Ok(())
}

fn has_non_empty_path(paths: &[String]) -> bool {
    paths.iter().any(|path| !path.trim().is_empty())
}

fn validate_captcha_action(
    action: &TaskCaptchaActionConfig,
    label: &str,
    require_token_paths: bool,
    cookie_value_paths_name: &str,
) -> Result<(), String> {
    if !action.enabled {
        return Ok(());
    }
    super::captcha::validate_request_template(&action.submit, &format!("{label} submit request"))?;
    if action.poll.enabled {
        if !(MIN_CAPTCHA_POLL_INTERVAL_MS..=MAX_CAPTCHA_POLL_INTERVAL_MS)
            .contains(&action.poll.interval_ms)
        {
            return Err(format!(
                "{label} poll interval must be between {MIN_CAPTCHA_POLL_INTERVAL_MS} and {MAX_CAPTCHA_POLL_INTERVAL_MS} milliseconds"
            ));
        }
        super::captcha::validate_request_template(
            &action.poll.request,
            &format!("{label} poll request"),
        )?;
        if !has_non_empty_path(&action.parse.task_id_paths) {
            return Err(format!(
                "{label} polling requires at least one task ID JSONPath"
            ));
        }
    }
    let parse = &action.parse;
    let parse_fields: [(&[String], &str); 16] = [
        (&parse.task_id_paths, "taskIdPaths"),
        (&parse.status_paths, "statusPaths"),
        (&parse.error_flag_paths, "errorFlagPaths"),
        (&parse.success_flag_paths, "successFlagPaths"),
        (&parse.error_code_paths, "errorCodePaths"),
        (&parse.error_message_paths, "errorMessagePaths"),
        (&parse.token_paths, "tokenPaths"),
        (&parse.user_agent_paths, "userAgentPaths"),
        (&parse.cookie_value_paths, "cookieValuePaths"),
        (&parse.cookie_name_paths, "cookieNamePaths"),
        (&parse.cookie_domain_paths, "cookieDomainPaths"),
        (&parse.cookie_path_paths, "cookiePathPaths"),
        (&parse.cookie_http_only_paths, "cookieHttpOnlyPaths"),
        (&parse.cookie_secure_paths, "cookieSecurePaths"),
        (&parse.proxy_paths, "proxyPaths"),
        (&[], ""),
    ];
    for (paths, field_name) in parse_fields {
        if field_name.is_empty() {
            continue;
        }
        validate_parse_paths(paths, &format!("{label} {field_name}"))?;
    }
    if require_token_paths && !has_non_empty_path(&parse.token_paths) {
        return Err(format!(
            "{label} requires at least one token JSONPath (tokenPaths)"
        ));
    }
    if !require_token_paths && !has_non_empty_path(&parse.cookie_value_paths) {
        return Err(format!(
            "{label} requires at least one cookie value JSONPath ({cookie_value_paths_name})"
        ));
    }
    Ok(())
}

fn validate_probe_paths(parse: &TaskCaptchaProbeParseConfig, label: &str) -> Result<(), String> {
    let fields: [(&[String], &str); 9] = [
        (&parse.error_flag_paths, "errorFlagPaths"),
        (&parse.success_flag_paths, "successFlagPaths"),
        (&parse.error_code_paths, "errorCodePaths"),
        (&parse.error_message_paths, "errorMessagePaths"),
        (&parse.balance_paths, "balancePaths"),
        (&parse.quota_total_paths, "quotaTotalPaths"),
        (&parse.quota_used_paths, "quotaUsedPaths"),
        (&parse.daily_limit_paths, "dailyLimitPaths"),
        (&parse.daily_used_paths, "dailyUsedPaths"),
    ];
    for (paths, field_name) in fields {
        validate_parse_paths(paths, &format!("{label} {field_name}"))?;
    }
    Ok(())
}

/// Validate one CF auto-solve service definition.
pub fn validate_captcha_service(service: &TaskCaptchaServiceRecord) -> Result<(), String> {
    if service.name.trim().is_empty() {
        return Err("CF auto-solve service name cannot be empty".to_string());
    }
    if !service.base_url.trim().is_empty() {
        validate_http_url(&service.base_url, "CF auto-solve service URL")?;
    }
    if !(MIN_CAPTCHA_TIMEOUT_SECS..=MAX_CAPTCHA_TIMEOUT_SECS).contains(&service.timeout_secs) {
        return Err("CF auto-solve service timeout must be between 10 and 180 seconds".to_string());
    }
    if service.enabled && !service.turnstile.enabled && !service.cf_clearance.enabled {
        return Err(format!(
            "Enabled CF auto-solve service '{}' must enable Turnstile or cf_clearance",
            service.name.trim()
        ));
    }
    validate_captcha_action(&service.turnstile, "Turnstile", true, "cookieValuePaths")?;
    validate_captcha_action(
        &service.cf_clearance,
        "cf_clearance",
        false,
        "cookieValuePaths",
    )?;
    if service.probe.enabled {
        super::captcha::validate_request_template(
            &service.probe.request,
            "CF auto-solve probe request",
        )?;
        validate_probe_paths(&service.probe.parse, "CF auto-solve probe")?;
    }
    if service.enabled && service.api_key_enc.trim().is_empty() {
        let references_api_key = (service.turnstile.enabled
            && (super::captcha::template_references_api_key(&service.turnstile.submit)
                || (service.turnstile.poll.enabled
                    && super::captcha::template_references_api_key(
                        &service.turnstile.poll.request,
                    ))))
            || (service.cf_clearance.enabled
                && (super::captcha::template_references_api_key(&service.cf_clearance.submit)
                    || (service.cf_clearance.poll.enabled
                        && super::captcha::template_references_api_key(
                            &service.cf_clearance.poll.request,
                        ))))
            || (service.probe.enabled
                && super::captcha::template_references_api_key(&service.probe.request));
        if references_api_key {
            return Err(format!(
                "CF auto-solve service '{}' references {{{{apiKey}}}} but no API key is configured",
                service.name.trim()
            ));
        }
    }
    Ok(())
}

pub fn validate_captcha_settings(
    db: &SqliteDbState,
    record: &TaskCaptchaSettingsRecord,
) -> Result<(), String> {
    if let Some(selection) = &record.proxy_selection {
        validate_captcha_proxy_selection(db, selection)?;
    }
    if record.services.len() > MAX_CAPTCHA_SERVICES {
        return Err(format!(
            "At most {MAX_CAPTCHA_SERVICES} CF auto-solve services can be configured"
        ));
    }
    let mut seen_ids = HashSet::new();
    for service in &record.services {
        let id = service.id.trim();
        if id.is_empty() {
            return Err("CF auto-solve service ID cannot be empty".to_string());
        }
        if !seen_ids.insert(id.to_string()) {
            return Err(format!("Duplicate CF auto-solve service id '{id}'"));
        }
        validate_captcha_service(service)?;
    }
    if record.enabled && !record.services.iter().any(|service| service.enabled) {
        return Err(
            "CF auto-solve is enabled but no solving service is enabled; disable CF auto-solve first or enable a service"
                .to_string(),
        );
    }
    Ok(())
}

pub fn save_captcha_settings(
    db: &SqliteDbState,
    paths: &PluginPaths,
    patch: TaskCaptchaSettingsPatch,
) -> Result<TaskCaptchaSettingsView, String> {
    let record = preview_save_captcha_settings(db, paths, &patch)?;
    persist_captcha_settings(db, record)
}

pub fn add_captcha_service(
    db: &SqliteDbState,
    paths: &PluginPaths,
    patch: TaskCaptchaServicePatch,
) -> Result<TaskCaptchaSettingsView, String> {
    let record = preview_add_captcha_service(db, paths, &patch)?;
    persist_captcha_settings(db, record)
}

pub fn update_captcha_service(
    db: &SqliteDbState,
    paths: &PluginPaths,
    service_id: &str,
    patch: TaskCaptchaServicePatch,
) -> Result<TaskCaptchaSettingsView, String> {
    let record = preview_update_captcha_service(db, paths, service_id, &patch)?;
    persist_captcha_settings(db, record)
}

pub fn delete_captcha_service(
    db: &SqliteDbState,
    _paths: &PluginPaths,
    service_id: &str,
) -> Result<TaskCaptchaSettingsView, String> {
    let service_id = service_id.trim();
    let mut record = get_captcha_settings_record(db)?;
    let index = record
        .services
        .iter()
        .position(|service| service.id == service_id)
        .ok_or_else(|| format!("CF auto-solve service '{service_id}' was not found"))?;
    record.services.remove(index);
    persist_captcha_settings(db, record)
}

pub fn reorder_captcha_services(
    db: &SqliteDbState,
    _paths: &PluginPaths,
    service_ids: &[String],
) -> Result<TaskCaptchaSettingsView, String> {
    let record = get_captcha_settings_record(db)?;
    let normalized: Vec<String> = service_ids
        .iter()
        .map(|id| id.trim().to_string())
        .collect();
    let mut seen = HashSet::new();
    for id in &normalized {
        if !seen.insert(id.clone()) {
            return Err(format!("Duplicate CF auto-solve service id '{id}'"));
        }
    }
    if normalized.len() != record.services.len() {
        return Err("CF auto-solve service order must list every configured service exactly once".to_string());
    }
    let mut reordered = Vec::with_capacity(record.services.len());
    for id in &normalized {
        let service = record
            .services
            .iter()
            .find(|service| service.id == *id)
            .ok_or_else(|| format!("CF auto-solve service '{id}' was not found"))?;
        reordered.push(service.clone());
    }
    let mut next = record;
    next.services = reordered;
    persist_captcha_settings(db, next)
}

pub fn decrypt_captcha_api_key(paths: &PluginPaths, envelope: &str) -> Result<String, String> {
    if envelope.trim().is_empty() {
        return Err("CF auto-solve API key is not configured".to_string());
    }
    let bytes = crypto::open_bytes(paths, envelope)
        .map_err(|_| "CF auto-solve API key could not be decrypted; save it again".to_string())?;
    String::from_utf8(bytes).map_err(|_| "CF auto-solve API key is not valid UTF-8".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tasks::types::{
        TaskNotifyBarkSettings, TaskNotifyChannelPatch, TaskNotifyMessageFormat,
        TaskNotifyTelegramSettings, TaskNotifyWebhookSettings, TaskSchedule,
    };

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn script() -> TaskScriptRecord {
        TaskScriptRecord {
            id: "demo".to_string(),
            name: "Demo".to_string(),
            default_schedule: TaskSchedule::Interval { minutes: 5 },
            domains: vec!["example.com".to_string()],
            fields: vec![super::super::types::TaskFieldDef {
                key: "token".to_string(),
                label: "Token".to_string(),
                field_type: "password".to_string(),
                secret: true,
                ..Default::default()
            }],
            ..TaskScriptRecord::default()
        }
    }

    fn task_input(script_id: &str) -> ScheduledTaskUpsertInput {
        ScheduledTaskUpsertInput {
            source: TaskSource::Script,
            script_id: Some(script_id.to_string()),
            name: "Demo task".to_string(),
            schedule: TaskSchedule::Interval { minutes: 10 },
            ..Default::default()
        }
    }

    #[test]
    fn scripts_roundtrip_and_validation_is_enforced() {
        let db = test_db();
        let saved = upsert_script(&db, script()).unwrap();
        assert!(saved.created_at > 0);
        assert_eq!(list_scripts(&db).unwrap().len(), 1);

        let mut invalid = script();
        invalid.name = "   ".to_string();
        assert!(upsert_script(&db, invalid).is_err());

        let patched = patch_script(&db, "demo", Some(false), None).unwrap();
        assert!(!patched.enabled);
        assert_eq!(get_script(&db, "demo").unwrap().unwrap().enabled, false);
        assert!(patch_script(&db, "missing", Some(true), None).is_err());
    }

    #[test]
    fn saving_tasks_moves_script_secrets_into_the_encrypted_map() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.values.insert(
            "token".to_string(),
            Value::String("super-secret".to_string()),
        );
        input
            .values
            .insert("account".to_string(), Value::String("alice".to_string()));
        let view = save_task(&db, &paths, input).unwrap();

        assert_eq!(view.values.get("account").unwrap(), "alice");
        assert!(!view.values.contains_key("token"));
        assert_eq!(view.saved_secrets.get("token"), Some(&true));
        assert_eq!(view.domains, vec!["example.com"]);
        assert!(view.next_run_at.is_some());

        let record = get_task_record(&db, &view.id).unwrap().unwrap();
        let raw = serde_json::to_string(&record).unwrap();
        assert!(!raw.contains("super-secret"));
        assert_eq!(
            decrypt_task_secrets(&paths, &record)
                .unwrap()
                .get("token")
                .map(String::as_str),
            Some("super-secret")
        );
    }

    #[test]
    fn updating_a_task_preserves_secrets_and_status_unless_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input
            .secrets
            .insert("token".to_string(), "first-secret".to_string());
        let saved = save_task(&db, &paths, input).unwrap();
        record_task_execution_result(
            &db,
            &saved.id,
            "manual",
            &TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                duration_ms: 12,
                message: Some("done".to_string()),
                status_patch: Some(BTreeMap::from([("balance".to_string(), "42".to_string())])),
                ..Default::default()
            },
        )
        .unwrap();

        let mut update = task_input("demo");
        update.id = Some(saved.id.clone());
        update.name = "Renamed".to_string();
        let updated = save_task(&db, &paths, update).unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.saved_secrets.get("token"), Some(&true));
        assert_eq!(updated.status_summary.get("balance").unwrap(), "42");
        assert_eq!(updated.last_status.as_deref(), Some("success"));

        let mut clear = task_input("demo");
        clear.id = Some(saved.id.clone());
        clear.clear_secrets = vec!["token".to_string()];
        let cleared = save_task(&db, &paths, clear).unwrap();
        assert!(cleared.saved_secrets.is_empty());
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert!(record.secrets_enc.is_empty());
    }

    #[test]
    fn patch_task_toggles_enabled_and_recomputes_next_run() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();
        let saved = save_task(&db, &paths, task_input("demo")).unwrap();
        assert!(saved.next_run_at.is_some());

        let paused = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!paused.enabled);
        assert!(paused.next_run_at.is_none());

        let resumed = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                enabled: Some(true),
                timeout_secs: Some(999),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(resumed.enabled);
        assert!(resumed.next_run_at.is_some());
        assert_eq!(resumed.timeout_secs, 300);
    }

    #[test]
    fn execution_results_update_status_and_next_run() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();
        let saved = save_task(&db, &paths, task_input("demo")).unwrap();

        record_task_execution_result(
            &db,
            &saved.id,
            "manual",
            &TaskExecutionOutcome {
                success: false,
                status: "failed".to_string(),
                duration_ms: 25,
                error: Some("boom".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.last_status.as_deref(), Some("failed"));
        assert_eq!(record.last_duration_ms, Some(25));
        assert_eq!(record.last_error.as_deref(), Some("boom"));
        assert!(record.last_run_at.is_some());
        assert!(record.next_run_at.is_some());
    }

    #[test]
    fn deleting_a_script_cascades_to_its_tasks_and_files() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();
        let saved = save_task(&db, &paths, task_input("demo")).unwrap();
        write_task_storage(
            &paths,
            &saved.id,
            &BTreeMap::from([("k".to_string(), "v".to_string())]),
        )
        .unwrap();
        runs::append_run(
            &paths,
            super::super::types::TaskRunRecord {
                id: "r1".to_string(),
                task_id: saved.id.clone(),
                trigger: "manual".to_string(),
                action_id: None,
                started_at: 1,
                finished_at: 2,
                duration_ms: 1,
                status: "success".to_string(),
                level: None,
                message: None,
                error: None,
                output: "ok".to_string(),
            },
        )
        .unwrap();

        assert!(delete_script(&db, &paths, "demo").unwrap());
        assert!(get_task_record(&db, &saved.id).unwrap().is_none());
        assert!(!paths.task_storage_path(&saved.id).exists());
        assert!(!paths.task_runs_path(&saved.id).exists());
    }

    #[test]
    fn duplicate_task_resets_runtime_state_and_keeps_secrets() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();
        let mut input = task_input("demo");
        input
            .secrets
            .insert("token".to_string(), "secret-value".to_string());
        let saved = save_task(&db, &paths, input).unwrap();
        record_task_execution_result(
            &db,
            &saved.id,
            "manual",
            &TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                duration_ms: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let copy = duplicate_task(&db, &paths, &saved.id).unwrap();
        assert_ne!(copy.id, saved.id);
        assert!(copy.name.ends_with("(copy)"));
        assert!(!copy.enabled);
        assert!(copy.last_status.is_none());
        assert_eq!(copy.saved_secrets.get("token"), Some(&true));
        assert!(copy.next_run_at.is_none());
    }

    #[test]
    fn task_storage_is_encrypted_and_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let values = BTreeMap::from([
            ("cookie".to_string(), "session=abc".to_string()),
            ("counter".to_string(), "3".to_string()),
        ]);

        write_task_storage(&paths, "task-a", &values).unwrap();
        assert_eq!(read_task_storage(&paths, "task-a").unwrap(), values);
        let raw = fs::read_to_string(paths.task_storage_path("task-a")).unwrap();
        assert!(!raw.contains("session=abc"));
        assert!(raw.starts_with("enc:v1:"));

        let too_many: BTreeMap<String, String> = (0..=MAX_STORAGE_KEYS)
            .map(|index| (format!("key-{index}"), "v".to_string()))
            .collect();
        assert!(write_task_storage(&paths, "task-a", &too_many).is_err());

        let too_large = BTreeMap::from([("big".to_string(), "x".repeat(MAX_STORAGE_BYTES))]);
        assert!(write_task_storage(&paths, "task-a", &too_large).is_err());

        delete_task_storage(&paths, "task-a").unwrap();
        delete_task_storage(&paths, "task-a").unwrap();
        assert!(read_task_storage(&paths, "task-a").unwrap().is_empty());
    }

    fn channel_patch(id: &str, kind: TaskNotifyChannelKind) -> TaskNotifyChannelPatch {
        TaskNotifyChannelPatch {
            id: Some(id.to_string()),
            kind,
            ..Default::default()
        }
    }

    fn named_channel_patch(
        id: &str,
        kind: TaskNotifyChannelKind,
        name: &str,
    ) -> TaskNotifyChannelPatch {
        TaskNotifyChannelPatch {
            name: Some(name.to_string()),
            ..channel_patch(id, kind)
        }
    }

    #[test]
    fn legacy_notification_settings_project_into_channels_and_clear_on_save() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let headers_enc = crypto::seal_json(
            &paths,
            &BTreeMap::from([("Authorization".to_string(), "Bearer demo".to_string())]),
        )
        .unwrap();
        let record = TaskNotifySettingsRecord {
            webhook: TaskNotifyWebhookSettings {
                enabled: false,
                url: "https://hooks.example.com/x".to_string(),
                headers_enc,
            },
            telegram: TaskNotifyTelegramSettings {
                enabled: true,
                bot_token_enc: crypto::seal_bytes(&paths, b"123:abc").unwrap(),
                chat_id: "42".to_string(),
                api_base: super::super::types::DEFAULT_TELEGRAM_API_BASE.to_string(),
            },
            bark: TaskNotifyBarkSettings {
                enabled: false,
                server_url: super::super::types::DEFAULT_BARK_SERVER_URL.to_string(),
                device_key_enc: crypto::seal_bytes(&paths, b"bark-key").unwrap(),
                group: "AI Toolbox".to_string(),
                sound: String::new(),
            },
            ..Default::default()
        };
        insert_record(
            &db,
            PluginEntityKind::TaskNotifySettings,
            NOTIFY_SETTINGS_ID,
            &record,
        )
        .unwrap();

        let view = get_notify_settings_view(&db, &paths).unwrap();
        let ids: Vec<&str> = view
            .channels
            .iter()
            .map(|channel| channel.id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["webhook-default", "telegram-default", "bark-default"]
        );
        assert!(view.channels[0].has_headers);
        assert_eq!(view.channels[0].header_names, vec!["Authorization"]);
        assert!(view.channels[1].enabled);
        assert!(view.channels[1].has_bot_token);
        assert_eq!(view.channels[1].chat_id, "42");
        assert_eq!(view.channels[2].group, "AI Toolbox");
        assert!(view.channels[2].has_device_key);

        // Saving an explicit list adopts the projected ids and drops the legacy
        // singletons so no channel can be sent twice.
        let saved = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![
                    channel_patch("webhook-default", TaskNotifyChannelKind::Webhook),
                    channel_patch("telegram-default", TaskNotifyChannelKind::Telegram),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(saved.channels.len(), 2);
        assert!(saved.channels[0].has_headers);
        assert!(saved.channels[1].has_bot_token);

        let stored = get_notify_settings_record(&db).unwrap();
        assert_eq!(stored.webhook, TaskNotifyWebhookSettings::default());
        assert_eq!(stored.telegram, TaskNotifyTelegramSettings::default());
        assert_eq!(stored.bark, TaskNotifyBarkSettings::default());
        assert_eq!(stored.channels.len(), 2);
    }

    #[test]
    fn notification_channel_credentials_survive_resaves_and_can_be_cleared() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let first = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![
                    TaskNotifyChannelPatch {
                        id: Some("wecom-1".to_string()),
                        kind: TaskNotifyChannelKind::Wecom,
                        name: Some("Ops".to_string()),
                        enabled: Some(true),
                        url: Some(
                            "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc".to_string(),
                        ),
                        secret: Some("wecom-secret".to_string()),
                        ..Default::default()
                    },
                    TaskNotifyChannelPatch {
                        id: Some("ding-1".to_string()),
                        kind: TaskNotifyChannelKind::Dingtalk,
                        name: Some("Alerts".to_string()),
                        enabled: Some(true),
                        url: Some(
                            "https://oapi.dingtalk.com/robot/send?access_token=abc".to_string(),
                        ),
                        secret: Some("ding-secret".to_string()),
                        ..Default::default()
                    },
                    TaskNotifyChannelPatch {
                        id: Some("hook-1".to_string()),
                        kind: TaskNotifyChannelKind::Webhook,
                        enabled: Some(true),
                        url: Some("https://hooks.example.com/x".to_string()),
                        headers: Some(BTreeMap::from([(
                            "Authorization".to_string(),
                            "Bearer demo".to_string(),
                        )])),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(first.channels.len(), 3);
        assert!(first.channels[0].has_secret);
        assert!(first.channels[1].has_secret);
        assert!(first.channels[2].has_headers);

        let stored = get_notify_settings_record(&db).unwrap();
        let raw = serde_json::to_string(&stored).unwrap();
        for secret in ["wecom-secret", "ding-secret", "Bearer demo"] {
            assert!(!raw.contains(secret), "{secret} leaked");
        }

        // Renaming only must keep every encrypted credential.
        let renamed = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![
                    named_channel_patch("wecom-1", TaskNotifyChannelKind::Wecom, "Renamed"),
                    named_channel_patch("ding-1", TaskNotifyChannelKind::Dingtalk, "Alerts"),
                    named_channel_patch("hook-1", TaskNotifyChannelKind::Webhook, "Hooks"),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(renamed.channels[0].name, "Renamed");
        assert!(renamed.channels[0].has_secret);
        assert!(renamed.channels[1].has_secret);
        assert!(renamed.channels[2].has_headers);

        let stored = get_notify_settings_record(&db).unwrap();
        let wecom = stored
            .channels
            .iter()
            .find(|channel| channel.id == "wecom-1")
            .unwrap();
        assert_eq!(
            decrypt_notify_secret(&paths, &wecom.secret_enc, "WeCom secret").unwrap(),
            "wecom-secret"
        );
        let hook = stored
            .channels
            .iter()
            .find(|channel| channel.id == "hook-1")
            .unwrap();
        assert_eq!(
            decrypt_notify_headers(&paths, &hook.headers_enc)
                .unwrap()
                .get("Authorization")
                .unwrap(),
            "Bearer demo"
        );

        let cleared = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![
                    TaskNotifyChannelPatch {
                        clear_secret: Some(true),
                        ..channel_patch("wecom-1", TaskNotifyChannelKind::Wecom)
                    },
                    channel_patch("ding-1", TaskNotifyChannelKind::Dingtalk),
                    TaskNotifyChannelPatch {
                        clear_headers: Some(true),
                        ..channel_patch("hook-1", TaskNotifyChannelKind::Webhook)
                    },
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!cleared.channels[0].has_secret);
        assert_eq!(cleared.channels[0].header_names, Vec::<String>::new());
        assert!(cleared.channels[1].has_secret);
        assert!(!cleared.channels[2].has_headers);
        assert!(cleared.channels[2].header_names.is_empty());

        let stored = get_notify_settings_record(&db).unwrap();
        let wecom = stored
            .channels
            .iter()
            .find(|channel| channel.id == "wecom-1")
            .unwrap();
        assert!(wecom.secret_enc.is_empty());
        let ding = stored
            .channels
            .iter()
            .find(|channel| channel.id == "ding-1")
            .unwrap();
        assert!(!ding.secret_enc.is_empty());
        let hook = stored
            .channels
            .iter()
            .find(|channel| channel.id == "hook-1")
            .unwrap();
        assert!(hook.headers_enc.is_empty());
    }

    #[test]
    fn notification_channel_list_is_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let channels: Vec<TaskNotifyChannelPatch> = (0..=MAX_NOTIFY_CHANNELS)
            .map(|_| TaskNotifyChannelPatch {
                kind: TaskNotifyChannelKind::Webhook,
                ..Default::default()
            })
            .collect();
        let error = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(channels),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("30"), "{error}");
    }

    #[test]
    fn enabled_channels_require_their_credentials_on_save() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let error = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![TaskNotifyChannelPatch {
                    id: Some("wecom-1".to_string()),
                    kind: TaskNotifyChannelKind::Wecom,
                    enabled: Some(true),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("WeCom webhook URL"), "{error}");

        let error = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![TaskNotifyChannelPatch {
                    id: Some("telegram-1".to_string()),
                    kind: TaskNotifyChannelKind::Telegram,
                    enabled: Some(true),
                    chat_id: Some("42".to_string()),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("bot token"), "{error}");

        let error = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![TaskNotifyChannelPatch {
                    id: Some("bark-1".to_string()),
                    kind: TaskNotifyChannelKind::Bark,
                    enabled: Some(true),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("device key"), "{error}");

        // A failed save must not persist anything.
        assert!(get_notify_settings_record(&db).unwrap().channels.is_empty());
    }

    #[test]
    fn deleting_the_last_manifest_task_instance_suppresses_manifest_resurrection() {
        use crate::plugins::store::{
            clear_manifest_task_dismissed, get_plugin_settings, mark_manifest_task_dismissed,
            save_plugin_settings,
        };
        use crate::plugins::types::{
            InstalledPluginRecord, PluginKind, PluginTaskManifest, PluginSettings,
        };

        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        let plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            spec: "demo-plugin".to_string(),
            package_name: "demo-plugin".to_string(),
            display_name: "Demo Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            tasks: vec![PluginTaskManifest {
                id: "checkin".to_string(),
                title: "Check-in".to_string(),
                runner: TaskRunner::Sandbox,
                entry: "tasks/checkin.js".to_string(),
                default_schedule: TaskSchedule::Interval { minutes: 30 },
                timeout_secs: 60,
                ..PluginTaskManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        let manifest_input = |name: &str| ScheduledTaskUpsertInput {
            source: TaskSource::Manifest,
            runner: TaskRunner::Sandbox,
            plugin_id: Some("demo-plugin".to_string()),
            plugin_task_id: Some("checkin".to_string()),
            entry: Some("tasks/checkin.js".to_string()),
            name: name.to_string(),
            schedule: TaskSchedule::Interval { minutes: 30 },
            ..Default::default()
        };

        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let tasks = list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap();
        assert_eq!(tasks.len(), 1);
        let second = save_task(&db, &paths, manifest_input("Check-in copy")).unwrap();
        assert_eq!(list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap().len(), 2);

        // Removing one of two siblings keeps the template alive.
        assert!(delete_task(&db, &paths, &tasks[0].id).unwrap());
        assert_eq!(list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap().len(), 1);
        assert!(get_plugin_settings(&db)
            .unwrap()
            .dismissed_manifest_tasks
            .is_empty());

        // Removing the last sibling dismisses the manifest template.
        assert!(delete_task(&db, &paths, &second.id).unwrap());
        assert!(list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap().is_empty());
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["demo-plugin:checkin".to_string()]
        );

        // A generic settings save must preserve the dismissal list.
        save_plugin_settings(&db, &PluginSettings::default()).unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["demo-plugin:checkin".to_string()]
        );

        // Sync/restart must not resurrect the dismissed template.
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        assert!(list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap().is_empty());

        // Helpers dedupe while preserving insertion order.
        mark_manifest_task_dismissed(&db, "other-plugin", "task-b").unwrap();
        mark_manifest_task_dismissed(&db, "other-plugin", "task-a").unwrap();
        mark_manifest_task_dismissed(&db, "other-plugin", "task-b").unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec![
                "demo-plugin:checkin".to_string(),
                "other-plugin:task-b".to_string(),
                "other-plugin:task-a".to_string(),
            ]
        );
        clear_manifest_task_dismissed(&db, "other-plugin", "task-b").unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec![
                "demo-plugin:checkin".to_string(),
                "other-plugin:task-a".to_string(),
            ]
        );

        // Manually recreating an instance clears its dismissal; sync then keeps it.
        let recreated = save_task(&db, &paths, manifest_input("Check-in")).unwrap();
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["other-plugin:task-a".to_string()]
        );
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let tasks = list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, recreated.id);

        // Uninstall clears every dismissal for the plugin so a reinstall initializes again.
        assert!(delete_task(&db, &paths, &recreated.id).unwrap());
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        assert!(list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap().is_empty());
        assert_eq!(
            delete_tasks_for_plugin(&db, &paths, "demo-plugin", true).unwrap(),
            0
        );
        assert_eq!(
            get_plugin_settings(&db).unwrap().dismissed_manifest_tasks,
            vec!["other-plugin:task-a".to_string()]
        );
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        assert_eq!(list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap().len(), 1);
    }

    #[test]
    fn plugin_tasks_are_scoped_and_deleted_together() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let view = save_task(
            &db,
            &paths,
            ScheduledTaskUpsertInput {
                source: TaskSource::Manifest,
                runner: TaskRunner::Sandbox,
                plugin_id: Some("demo-plugin".to_string()),
                plugin_task_id: Some("checkin".to_string()),
                entry: Some("tasks/checkin.js".to_string()),
                name: "Plugin task".to_string(),
                schedule: TaskSchedule::Interval { minutes: 30 },
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            list_tasks_for_plugin(&db, &paths, "demo-plugin")
                .unwrap()
                .len(),
            1
        );

        assert_eq!(
            delete_tasks_for_plugin(&db, &paths, "demo-plugin", true).unwrap(),
            1
        );
        assert!(get_task_record(&db, &view.id).unwrap().is_none());
    }

    #[test]
    fn event_tasks_without_a_tab_are_allowed() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let view = save_task(
            &db,
            &paths,
            ScheduledTaskUpsertInput {
                source: TaskSource::Dynamic,
                runner: TaskRunner::Event,
                plugin_id: Some("demo-plugin".to_string()),
                plugin_task_id: Some("refresh".to_string()),
                tab_id: None,
                name: "Refresh any open page".to_string(),
                schedule: TaskSchedule::Interval { minutes: 5 },
                ..Default::default()
            },
        )
        .unwrap();
        assert!(view.tab_id.is_none());
        assert!(view.next_run_at.is_some());
    }

    #[test]
    fn manifest_tasks_sync_idempotently_and_keep_user_state() {
        use crate::plugins::types::{InstalledPluginRecord, PluginKind, PluginTaskManifest};

        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let mut plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            spec: "demo-plugin".to_string(),
            package_name: "demo-plugin".to_string(),
            display_name: "Demo Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            net_allow_hosts: vec![
                "API.example.com".to_string(),
                "https://api.example.org/path".to_string(),
            ],
            tasks: vec![PluginTaskManifest {
                id: "checkin".to_string(),
                title: "Check-in".to_string(),
                runner: TaskRunner::Sandbox,
                entry: "tasks/checkin.js".to_string(),
                default_schedule: TaskSchedule::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: None,
                },
                timeout_secs: 90,
                ..PluginTaskManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };

        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let tasks = list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].name, "Check-in");
        assert_eq!(tasks[0].runner, TaskRunner::Sandbox);
        assert_eq!(tasks[0].timeout_secs, 90);
        assert_eq!(tasks[0].domains, vec!["api.example.com", "api.example.org"]);
        assert!(tasks[0].notify_on_failure);
        assert_eq!(tasks[0].max_retries, 0);
        assert_eq!(tasks[0].retry_delay_minutes, DEFAULT_RETRY_DELAY_MINUTES);
        assert_eq!(tasks[0].consecutive_failures, 0);
        assert!(tasks[0].next_run_at.is_some());
        assert_eq!(tasks[0].jitter_minutes, 0);
        let task_id = tasks[0].id.clone();
        let created = get_task_record(&db, &task_id).unwrap().unwrap();
        assert_eq!(created.next_nominal_at, created.next_run_at);

        // User state that a sync must preserve.
        patch_task(
            &db,
            &paths,
            &task_id,
            ScheduledTaskPatchInput {
                enabled: Some(false),
                schedule: Some(TaskSchedule::Interval { minutes: 30 }),
                notify_on_failure: Some(false),
                max_retries: Some(3),
                retry_delay_minutes: Some(20),
                jitter_minutes: Some(12),
                values: Some(BTreeMap::from([(
                    "account".to_string(),
                    Value::String("alice".to_string()),
                )])),
                ..Default::default()
            },
        )
        .unwrap();

        // Manifest rename plus a new event task.
        plugin.tasks[0].title = "Renamed check-in".to_string();
        plugin.tasks.push(PluginTaskManifest {
            id: "refresh".to_string(),
            title: "Refresh".to_string(),
            runner: TaskRunner::Event,
            tab_id: Some("board".to_string()),
            ..PluginTaskManifest::default()
        });
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();

        let records = list_task_records(&db).unwrap();
        assert_eq!(records.len(), 2, "the sync must not duplicate tasks");
        let checkin = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("checkin"))
            .unwrap();
        assert_eq!(checkin.name, "Renamed check-in");
        assert!(!checkin.enabled, "a user pause must survive a sync");
        assert_eq!(checkin.schedule, TaskSchedule::Interval { minutes: 30 });
        assert!(!checkin.notify_on_failure);
        assert_eq!(checkin.max_retries, 3);
        assert_eq!(checkin.retry_delay_minutes, 20);
        assert_eq!(checkin.jitter_minutes, 12, "user jitter must survive a sync");
        assert_eq!(
            checkin.values.get("account").and_then(Value::as_str),
            Some("alice")
        );
        let refresh = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("refresh"))
            .unwrap();
        assert_eq!(refresh.runner, TaskRunner::Event);
        assert_eq!(refresh.tab_id.as_deref(), Some("board"));
        assert!(refresh.next_run_at.is_some());

        // Removing a declaration removes its task record.
        plugin.tasks.retain(|task| task.id != "checkin");
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let records = list_task_records(&db).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].plugin_task_id.as_deref(), Some("refresh"));
        assert!(!paths.task_storage_path(&task_id).exists());
    }

    #[test]
    fn manifest_task_duplicates_survive_sync_and_preserve_custom_names() {
        use crate::plugins::types::{InstalledPluginRecord, PluginKind, PluginTaskManifest};

        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let mut plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            spec: "demo-plugin".to_string(),
            package_name: "demo-plugin".to_string(),
            display_name: "Demo Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            net_allow_hosts: vec!["api.example.com".to_string()],
            tasks: vec![PluginTaskManifest {
                id: "checkin".to_string(),
                title: "Check-in".to_string(),
                runner: TaskRunner::Sandbox,
                entry: "tasks/checkin.js".to_string(),
                default_schedule: TaskSchedule::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: None,
                },
                timeout_secs: 90,
                ..PluginTaskManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };

        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let tasks = list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap();
        assert_eq!(tasks.len(), 1);
        let main_id = tasks[0].id.clone();

        let copy = duplicate_task(&db, &paths, &main_id).unwrap();
        let copy_record = get_task_record(&db, &copy.id).unwrap().unwrap();
        assert!(copy_record.name_customized);
        assert_eq!(copy_record.plugin_task_id.as_deref(), Some("checkin"));

        patch_task(
            &db,
            &paths,
            &main_id,
            ScheduledTaskPatchInput {
                name: Some("Site A".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        patch_task(
            &db,
            &paths,
            &copy.id,
            ScheduledTaskPatchInput {
                name: Some("Site B".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        plugin.tasks[0].title = "Renamed check-in".to_string();
        plugin.tasks[0].entry = "tasks/checkin-v2.js".to_string();
        plugin.tasks[0].domains = vec![
            "API.Example.com".to_string(),
            "*.example.org".to_string(),
            "api.example.com".to_string(),
        ];
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();

        let records = list_task_records(&db).unwrap();
        assert_eq!(records.len(), 2, "duplicates must survive a manifest sync");
        let main = records.iter().find(|task| task.id == main_id).unwrap();
        let duplicate = records.iter().find(|task| task.id == copy.id).unwrap();
        assert_eq!(main.name, "Site A");
        assert_eq!(duplicate.name, "Site B");
        for task in [main, duplicate] {
            assert_eq!(task.plugin_task_id.as_deref(), Some("checkin"));
            assert_eq!(task.entry.as_deref(), Some("tasks/checkin-v2.js"));
            assert_eq!(task.domains, vec!["api.example.com", "*.example.org"]);
            assert!(task.name_customized);
        }

        plugin.tasks.clear();
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        assert!(list_task_records(&db).unwrap().is_empty());
    }

    #[test]
    fn saving_a_new_manifest_task_instance_marks_custom_name_and_survives_sync() {
        use crate::plugins::store::upsert_installed_plugin;
        use crate::plugins::types::{InstalledPluginRecord, PluginKind, PluginTaskManifest};

        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let mut plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            spec: "demo-plugin".to_string(),
            package_name: "demo-plugin".to_string(),
            display_name: "Demo Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            net_allow_hosts: vec!["api.example.com".to_string()],
            tasks: vec![PluginTaskManifest {
                id: "checkin".to_string(),
                title: "Check-in".to_string(),
                runner: TaskRunner::Sandbox,
                entry: "tasks/checkin.js".to_string(),
                default_schedule: TaskSchedule::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: None,
                },
                timeout_secs: 90,
                ..PluginTaskManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        upsert_installed_plugin(&db, &plugin).unwrap();

        // The manifest sync creates the first managed instance with the default name.
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let first = list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap();
        assert_eq!(first.len(), 1);
        let first_id = first[0].id.clone();
        let first_record = get_task_record(&db, &first_id).unwrap().unwrap();
        assert!(!first_record.name_customized);

        // A second instance created from the new-task drawer with a custom name.
        let saved = save_task(
            &db,
            &paths,
            ScheduledTaskUpsertInput {
                source: TaskSource::Manifest,
                runner: TaskRunner::Sandbox,
                plugin_id: Some("demo-plugin".to_string()),
                plugin_task_id: Some("checkin".to_string()),
                entry: Some("tasks/checkin.js".to_string()),
                name: "Site B".to_string(),
                schedule: TaskSchedule::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: None,
                },
                ..Default::default()
            },
        )
        .unwrap();
        let second_record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert!(second_record.name_customized);

        // Renaming the manifest title keeps the custom instance name while the
        // manifest-managed first instance follows the new title.
        plugin.tasks[0].title = "Renamed check-in".to_string();
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let records = list_task_records(&db).unwrap();
        assert_eq!(records.len(), 2);
        let first_after = records.iter().find(|task| task.id == first_id).unwrap();
        let second_after = records.iter().find(|task| task.id == saved.id).unwrap();
        assert_eq!(first_after.name, "Renamed check-in");
        assert!(!first_after.name_customized);
        assert_eq!(second_after.name, "Site B");
        assert!(second_after.name_customized);

        // A first instance whose name matches the manifest title stays managed.
        let fresh_temp = tempfile::tempdir().unwrap();
        let fresh_paths = PluginPaths::new(fresh_temp.path());
        let fresh_db = test_db();
        let fresh_plugin = InstalledPluginRecord {
            id: "fresh-plugin".to_string(),
            spec: "fresh-plugin".to_string(),
            package_name: "fresh-plugin".to_string(),
            display_name: "Fresh Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            tasks: vec![PluginTaskManifest {
                id: "checkin".to_string(),
                title: "Check-in".to_string(),
                runner: TaskRunner::Sandbox,
                entry: "tasks/checkin.js".to_string(),
                default_schedule: TaskSchedule::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: None,
                },
                timeout_secs: 90,
                ..PluginTaskManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        upsert_installed_plugin(&fresh_db, &fresh_plugin).unwrap();
        let fresh = save_task(
            &fresh_db,
            &fresh_paths,
            ScheduledTaskUpsertInput {
                source: TaskSource::Manifest,
                runner: TaskRunner::Sandbox,
                plugin_id: Some("fresh-plugin".to_string()),
                plugin_task_id: Some("checkin".to_string()),
                entry: Some("tasks/checkin.js".to_string()),
                name: "Check-in".to_string(),
                schedule: TaskSchedule::Cron {
                    expr: "0 9 * * *".to_string(),
                    timezone: None,
                },
                ..Default::default()
            },
        )
        .unwrap();
        let fresh_record = get_task_record(&fresh_db, &fresh.id).unwrap().unwrap();
        assert!(!fresh_record.name_customized);
    }

    #[test]
    fn manifest_task_level_domains_override_plugin_allow_hosts() {
        use crate::plugins::types::{InstalledPluginRecord, PluginKind, PluginTaskManifest};

        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            spec: "demo-plugin".to_string(),
            package_name: "demo-plugin".to_string(),
            display_name: "Demo Plugin".to_string(),
            version: "1.0.0".to_string(),
            kind: PluginKind::Extension,
            enabled: true,
            source_type: "local".to_string(),
            net_allow_hosts: vec!["API.example.com".to_string()],
            tasks: vec![
                PluginTaskManifest {
                    id: "any-site".to_string(),
                    title: "Any site".to_string(),
                    runner: TaskRunner::Sandbox,
                    entry: "tasks/checkin.js".to_string(),
                    default_schedule: TaskSchedule::Interval { minutes: 5 },
                    domains: vec!["*".to_string()],
                    ..PluginTaskManifest::default()
                },
                PluginTaskManifest {
                    id: "scoped".to_string(),
                    title: "Scoped".to_string(),
                    runner: TaskRunner::Sandbox,
                    entry: "tasks/checkin.js".to_string(),
                    default_schedule: TaskSchedule::Interval { minutes: 5 },
                    domains: vec![
                        "Other.Example.net".to_string(),
                        "*.example.org".to_string(),
                        "other.example.net".to_string(),
                    ],
                    ..PluginTaskManifest::default()
                },
                PluginTaskManifest {
                    id: "inherit".to_string(),
                    title: "Inherit".to_string(),
                    runner: TaskRunner::Sandbox,
                    entry: "tasks/checkin.js".to_string(),
                    default_schedule: TaskSchedule::Interval { minutes: 5 },
                    ..PluginTaskManifest::default()
                },
            ],
            ..InstalledPluginRecord::default()
        };

        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let records = list_task_records(&db).unwrap();
        let wildcard = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("any-site"))
            .unwrap();
        assert_eq!(wildcard.domains, vec!["*".to_string()]);
        let scoped = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("scoped"))
            .unwrap();
        assert_eq!(
            scoped.domains,
            vec!["other.example.net".to_string(), "*.example.org".to_string()]
        );
        let inherited = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("inherit"))
            .unwrap();
        assert_eq!(inherited.domains, vec!["api.example.com".to_string()]);
    }

    #[test]
    fn binding_requirements_are_enforced() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        // Script tasks need an existing script.
        let mut input = task_input("missing");
        input.name = "No script".to_string();
        assert!(save_task(&db, &paths, input).is_err());

        // Manifest tasks need a plugin and a task id.
        let mut input = task_input("demo");
        input.source = TaskSource::Manifest;
        assert!(save_task(&db, &paths, input).is_err());

        // Event runners may target any open page of the plugin.
        let mut input = task_input("demo");
        input.runner = TaskRunner::Event;
        let view = save_task(&db, &paths, input).unwrap();
        assert!(view.tab_id.is_none());
    }

    fn failed_outcome(error: &str) -> TaskExecutionOutcome {
        TaskExecutionOutcome {
            success: false,
            status: "failed".to_string(),
            duration_ms: 25,
            error: Some(error.to_string()),
            ..Default::default()
        }
    }

    fn success_outcome() -> TaskExecutionOutcome {
        TaskExecutionOutcome {
            success: true,
            status: "success".to_string(),
            duration_ms: 10,
            ..Default::default()
        }
    }

    #[test]
    fn task_retry_settings_are_clamped_and_kept_on_edit() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.max_retries = 99;
        input.retry_delay_minutes = 999;
        let saved = save_task(&db, &paths, input).unwrap();
        assert!(saved.notify_on_failure);
        assert_eq!(saved.max_retries, MAX_TASK_RETRIES);
        assert_eq!(saved.retry_delay_minutes, MAX_RETRY_DELAY_MINUTES);
        assert_eq!(saved.consecutive_failures, 0);

        let mut low = task_input("demo");
        low.max_retries = 2;
        low.retry_delay_minutes = 0;
        let clamped = save_task(&db, &paths, low).unwrap();
        assert_eq!(clamped.max_retries, 2);
        assert_eq!(clamped.retry_delay_minutes, MIN_RETRY_DELAY_MINUTES);

        // Editing the task keeps the failure streak tracking.
        let post =
            record_task_execution_result(&db, &clamped.id, "schedule", &failed_outcome("boom"))
                .unwrap();
        assert!(post.will_retry);
        let mut edit = task_input("demo");
        edit.id = Some(clamped.id.clone());
        edit.name = "Renamed".to_string();
        edit.max_retries = 3;
        edit.retry_delay_minutes = 15;
        edit.notify_on_failure = false;
        let edited = save_task(&db, &paths, edit).unwrap();
        assert_eq!(edited.max_retries, 3);
        assert_eq!(edited.retry_delay_minutes, 15);
        assert!(!edited.notify_on_failure);
        assert_eq!(edited.consecutive_failures, 1);
        let record = get_task_record(&db, &clamped.id).unwrap().unwrap();
        assert_eq!(record.retry_attempts, 1);
    }

    #[test]
    fn patch_task_updates_retry_policy_and_resets_retry_attempts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.max_retries = 2;
        input.retry_delay_minutes = 5;
        let saved = save_task(&db, &paths, input).unwrap();

        record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom")).unwrap();
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .retry_attempts,
            1
        );

        // A name-only patch keeps the retry counter.
        let renamed = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                name: Some("Renamed".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(renamed.max_retries, 2);
        assert_eq!(renamed.retry_delay_minutes, 5);
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .retry_attempts,
            1
        );

        // Changing the schedule resets the retry counter.
        patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                schedule: Some(TaskSchedule::Interval { minutes: 15 }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .retry_attempts,
            0
        );

        record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom")).unwrap();
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .retry_attempts,
            1
        );

        // Disabling resets the retry counter and clamps the policy fields.
        let paused = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                enabled: Some(false),
                notify_on_failure: Some(false),
                max_retries: Some(9),
                retry_delay_minutes: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!paused.notify_on_failure);
        assert_eq!(paused.max_retries, MAX_TASK_RETRIES);
        assert_eq!(paused.retry_delay_minutes, MIN_RETRY_DELAY_MINUTES);
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .retry_attempts,
            0
        );
    }

    #[test]
    fn scheduled_failures_retry_until_exhausted_then_alert() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.max_retries = 2;
        input.retry_delay_minutes = 5;
        let saved = save_task(&db, &paths, input).unwrap();

        let before = now_ms();
        let first =
            record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom 1"))
                .unwrap();
        let after = now_ms();
        assert!(first.is_failure);
        assert!(first.will_retry);
        assert!(first.notify_allowed);
        assert!(first.notify_on_failure);
        assert_eq!(first.retry_attempt, 1);
        assert_eq!(first.max_retries, 2);
        assert_eq!(first.retry_delay_minutes, 5);
        assert_eq!(first.consecutive_failures, 1);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        let next = record.next_run_at.unwrap();
        assert!(next >= before + 5 * 60_000);
        assert!(next <= after + 5 * 60_000);

        let second =
            record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom 2"))
                .unwrap();
        assert!(second.will_retry);
        assert_eq!(second.retry_attempt, 2);
        assert_eq!(second.consecutive_failures, 2);

        let third =
            record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom 3"))
                .unwrap();
        assert!(third.is_failure);
        assert!(!third.will_retry);
        assert_eq!(third.retry_attempt, 0);
        assert_eq!(third.consecutive_failures, 3);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.retry_attempts, 0);
        // The next run falls back to the regular schedule (interval 10 minutes).
        assert!(record.next_run_at.unwrap() > now_ms());

        // A success clears the failure streak.
        let success =
            record_task_execution_result(&db, &saved.id, "schedule", &success_outcome()).unwrap();
        assert!(!success.is_failure);
        assert!(!success.will_retry);
        assert_eq!(success.consecutive_failures, 0);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.consecutive_failures, 0);
        assert_eq!(record.retry_attempts, 0);
    }

    #[test]
    fn skipped_scheduled_runs_do_not_count_as_failures() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.max_retries = 2;
        let saved = save_task(&db, &paths, input).unwrap();

        let skipped = record_task_execution_result(
            &db,
            &saved.id,
            "schedule",
            &TaskExecutionOutcome {
                success: false,
                status: "skipped".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!skipped.is_failure);
        assert!(!skipped.will_retry);
        assert_eq!(skipped.consecutive_failures, 0);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.consecutive_failures, 0);
        assert_eq!(record.retry_attempts, 0);
        assert!(record.next_run_at.unwrap() > now_ms());

        let cancelled = record_task_execution_result(
            &db,
            &saved.id,
            "schedule",
            &TaskExecutionOutcome {
                success: false,
                status: "cancelled".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!cancelled.is_failure);
        assert_eq!(cancelled.consecutive_failures, 0);
    }

    #[test]
    fn manual_failures_do_not_retry_or_move_a_future_run() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.max_retries = 3;
        let saved = save_task(&db, &paths, input).unwrap();
        let original_next = saved.next_run_at.expect("next run");

        let post = record_task_execution_result(&db, &saved.id, "manual", &failed_outcome("boom"))
            .unwrap();
        assert!(post.is_failure);
        assert!(!post.will_retry);
        assert_eq!(post.consecutive_failures, 0);
        assert_eq!(post.retry_attempt, 0);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.consecutive_failures, 0);
        assert_eq!(record.retry_attempts, 0);
        assert_eq!(record.next_run_at, Some(original_next));
    }

    #[test]
    fn manual_and_action_successes_do_not_advance_a_future_jittered_run() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.jitter_minutes = 10;
        let saved = save_task(&db, &paths, input).unwrap();
        let before = get_task_record(&db, &saved.id).unwrap().unwrap();
        let original_next = before.next_run_at.expect("next run");
        let original_nominal = before.next_nominal_at.expect("nominal run");

        for trigger in ["manual", "action"] {
            let post =
                record_task_execution_result(&db, &saved.id, trigger, &success_outcome()).unwrap();
            assert!(!post.is_failure);
            let record = get_task_record(&db, &saved.id).unwrap().unwrap();
            assert_eq!(
                record.next_run_at,
                Some(original_next),
                "{trigger} must not resample or postpone the future run"
            );
            assert_eq!(record.next_nominal_at, Some(original_nominal));
        }
    }

    #[test]
    fn manual_run_after_an_expired_early_window_reschedules_from_now() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.jitter_minutes = 10;
        let saved = save_task(&db, &paths, input).unwrap();

        let now = now_ms();
        let nominal = now + 5 * 60_000;
        let mut record = get_task_record(&db, &saved.id).unwrap().unwrap();
        record.next_nominal_at = Some(nominal);
        record.next_run_at = Some(now - 1_000);
        insert_record(&db, PluginEntityKind::ScheduledTask, &saved.id, &record).unwrap();

        let before = now_ms();
        record_task_execution_result(&db, &saved.id, "manual", &success_outcome()).unwrap();
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        let new_nominal = record.next_nominal_at.unwrap();
        // Interval 10 from now, not interval 10 from the old future nominal.
        assert!(new_nominal >= before + 10 * 60_000);
        assert!(new_nominal <= now_ms() + 10 * 60_000);
        assert!(new_nominal < nominal + 10 * 60_000);
        assert!(record.next_run_at.unwrap() > before);
    }

    #[test]
    fn manual_success_clears_a_pending_retry_and_advances_the_cycle() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.jitter_minutes = 5;
        input.max_retries = 1;
        input.retry_delay_minutes = 5;
        let saved = save_task(&db, &paths, input).unwrap();

        let now = now_ms();
        let nominal = now + 8 * 60_000;
        let mut record = get_task_record(&db, &saved.id).unwrap().unwrap();
        record.next_nominal_at = Some(nominal);
        record.next_run_at = Some(now - 1_000);
        insert_record(&db, PluginEntityKind::ScheduledTask, &saved.id, &record).unwrap();

        let post =
            record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom"))
                .unwrap();
        assert!(post.will_retry);

        let post = record_task_execution_result(&db, &saved.id, "manual", &success_outcome()).unwrap();
        assert!(!post.will_retry);
        assert_eq!(post.consecutive_failures, 0);
        assert_eq!(post.retry_attempt, 0);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.retry_attempts, 0);
        assert_eq!(record.next_nominal_at, Some(nominal + 10 * 60_000));
        assert!(record.next_run_at.unwrap() > nominal);
    }

    #[test]
    fn duplicate_task_resets_failure_tracking_but_keeps_retry_policy() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.max_retries = 2;
        input.retry_delay_minutes = 7;
        input.notify_on_failure = false;
        let saved = save_task(&db, &paths, input).unwrap();
        record_task_execution_result(&db, &saved.id, "schedule", &failed_outcome("boom")).unwrap();

        let copy = duplicate_task(&db, &paths, &saved.id).unwrap();
        assert_eq!(copy.consecutive_failures, 0);
        assert_eq!(copy.max_retries, 2);
        assert_eq!(copy.retry_delay_minutes, 7);
        assert!(!copy.notify_on_failure);
        let copy_record = get_task_record(&db, &copy.id).unwrap().unwrap();
        assert_eq!(copy_record.consecutive_failures, 0);
        assert_eq!(copy_record.retry_attempts, 0);
    }

    #[test]
    fn notification_channel_message_format_defaults_and_persists() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let saved = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![TaskNotifyChannelPatch {
                    id: Some("wecom-1".to_string()),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: Some("Ops".to_string()),
                    enabled: Some(true),
                    url: Some(
                        "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc".to_string(),
                    ),
                    message_format: Some(TaskNotifyMessageFormat::Text),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            saved.channels[0].message_format,
            TaskNotifyMessageFormat::Text
        );
        assert!(saved.channels[0].strip_markdown);

        // Renaming without messageFormat or stripMarkdown keeps both stored values.
        let renamed = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![TaskNotifyChannelPatch {
                    id: Some("wecom-1".to_string()),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: Some("Renamed".to_string()),
                    strip_markdown: Some(false),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            renamed.channels[0].message_format,
            TaskNotifyMessageFormat::Text
        );
        assert!(!renamed.channels[0].strip_markdown);
        let stored = get_notify_settings_record(&db).unwrap();
        assert_eq!(
            stored.channels[0].message_format,
            TaskNotifyMessageFormat::Text
        );
        assert!(!stored.channels[0].strip_markdown);

        // A later patch that omits stripMarkdown keeps it false.
        let renamed_again = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![TaskNotifyChannelPatch {
                    id: Some("wecom-1".to_string()),
                    kind: TaskNotifyChannelKind::Wecom,
                    name: Some("Ops".to_string()),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            renamed_again.channels[0].message_format,
            TaskNotifyMessageFormat::Text
        );
        assert!(!renamed_again.channels[0].strip_markdown);

        // A new channel defaults to markdown.
        let added = save_notify_settings(
            &db,
            &paths,
            TaskNotifySettingsPatch {
                channels: Some(vec![
                    TaskNotifyChannelPatch {
                        id: Some("wecom-1".to_string()),
                        kind: TaskNotifyChannelKind::Wecom,
                        name: Some("Ops".to_string()),
                        ..Default::default()
                    },
                    TaskNotifyChannelPatch {
                        id: Some("hook-1".to_string()),
                        kind: TaskNotifyChannelKind::Webhook,
                        url: Some("https://hooks.example.com/x".to_string()),
                        ..Default::default()
                    },
                ]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            added.channels[1].message_format,
            TaskNotifyMessageFormat::Markdown
        );
        assert!(added.channels[1].strip_markdown);

        // Legacy records without messageFormat or stripMarkdown decode as markdown / true.
        let legacy: TaskNotifyChannelRecord =
            serde_json::from_str(r#"{"id":"legacy","kind":"wecom"}"#).expect("legacy channel");
        assert_eq!(legacy.message_format, TaskNotifyMessageFormat::Markdown);
        assert!(legacy.strip_markdown);
    }

    #[test]
    fn early_jittered_run_advances_to_the_next_cycle_without_repeating() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.jitter_minutes = 10;
        let saved = save_task(&db, &paths, input).unwrap();
        assert_eq!(saved.jitter_minutes, 10);

        // Simulate an early jittered run: it fired 8 minutes before the nominal
        // time of its cycle (interval schedule of 10 minutes).
        let now = now_ms();
        let nominal = now + 8 * 60_000;
        let mut record = get_task_record(&db, &saved.id).unwrap().unwrap();
        record.next_nominal_at = Some(nominal);
        record.next_run_at = Some(now - 1_000);
        insert_record(&db, PluginEntityKind::ScheduledTask, &saved.id, &record).unwrap();

        record_task_execution_result(&db, &saved.id, "schedule", &success_outcome()).unwrap();

        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        let new_nominal = record.next_nominal_at.unwrap();
        assert!(new_nominal > nominal, "must advance to the next cycle");
        assert_eq!(new_nominal, nominal + 10 * 60_000);
        let next_run = record.next_run_at.unwrap();
        assert!(next_run > nominal);
        assert!(next_run >= new_nominal - 10 * 60_000);
        assert!(next_run <= new_nominal + 10 * 60_000);
    }

    #[test]
    fn jitter_minutes_are_clamped_and_preserved_across_save_patch_and_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.jitter_minutes = 999;
        let saved = save_task(&db, &paths, input).unwrap();
        assert_eq!(saved.jitter_minutes, MAX_JITTER_MINUTES);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert!(record.next_run_at.is_some());
        assert!(record.next_nominal_at.is_some());

        let patched = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                jitter_minutes: Some(15),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(patched.jitter_minutes, 15);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.jitter_minutes, 15);
        assert!(record.next_nominal_at.is_some());

        let clamped = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                jitter_minutes: Some(500),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(clamped.jitter_minutes, MAX_JITTER_MINUTES);

        let copy = duplicate_task(&db, &paths, &saved.id).unwrap();
        assert_eq!(copy.jitter_minutes, MAX_JITTER_MINUTES);
        let copy_record = get_task_record(&db, &copy.id).unwrap().unwrap();
        assert!(copy_record.next_run_at.is_none());
        assert!(copy_record.next_nominal_at.is_none());

        let paused = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(paused.jitter_minutes, MAX_JITTER_MINUTES);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert!(record.next_run_at.is_none());
        assert!(record.next_nominal_at.is_none());

        let mut disabled_input = task_input("demo");
        disabled_input.enabled = false;
        disabled_input.jitter_minutes = 5;
        let disabled = save_task(&db, &paths, disabled_input).unwrap();
        assert_eq!(disabled.jitter_minutes, 5);
        let record = get_task_record(&db, &disabled.id).unwrap().unwrap();
        assert!(record.next_run_at.is_none());
        assert!(record.next_nominal_at.is_none());
    }

    #[test]
    fn scheduled_retry_keeps_the_nominal_time_until_the_cycle_advances() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        let mut input = task_input("demo");
        input.jitter_minutes = 5;
        input.max_retries = 1;
        input.retry_delay_minutes = 5;
        let saved = save_task(&db, &paths, input).unwrap();

        let now = now_ms();
        let nominal = now + 8 * 60_000;
        let mut record = get_task_record(&db, &saved.id).unwrap().unwrap();
        record.next_nominal_at = Some(nominal);
        record.next_run_at = Some(now - 1_000);
        insert_record(&db, PluginEntityKind::ScheduledTask, &saved.id, &record).unwrap();

        let before = now_ms();
        let post = record_task_execution_result(
            &db,
            &saved.id,
            "schedule",
            &failed_outcome("boom"),
        )
        .unwrap();
        assert!(post.will_retry);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.next_nominal_at, Some(nominal));
        let retry_at = record.next_run_at.unwrap();
        assert!(retry_at >= before + 5 * 60_000);
        assert!(retry_at <= now_ms() + 5 * 60_000);

        // Exhausting the retries advances to the next cycle based on the
        // original nominal time, not the retry time.
        let post = record_task_execution_result(
            &db,
            &saved.id,
            "schedule",
            &failed_outcome("boom 2"),
        )
        .unwrap();
        assert!(!post.will_retry);
        let record = get_task_record(&db, &saved.id).unwrap().unwrap();
        assert_eq!(record.next_nominal_at, Some(nominal + 10 * 60_000));
        assert!(record.next_run_at.unwrap() > nominal);
    }

    fn custom_service_patch(name: &str, base_url: &str) -> TaskCaptchaServicePatch {
        TaskCaptchaServicePatch {
            preset: Some(TaskCaptchaServicePreset::Custom),
            name: Some(name.to_string()),
            base_url: Some(base_url.to_string()),
            ..Default::default()
        }
    }

    fn stored_captcha_value(db: &SqliteDbState) -> Value {
        db.with_conn(|conn| {
            db_get(
                conn,
                table(PluginEntityKind::TaskCaptchaSettings),
                CAPTCHA_SETTINGS_ID,
            )
        })
        .unwrap()
        .expect("stored captcha row")
    }

    #[test]
    fn captcha_settings_default_to_schema_v2_with_no_services() {
        let db = test_db();
        let record = get_captcha_settings_record(&db).unwrap();
        assert_eq!(record, TaskCaptchaSettingsRecord::default());
        assert_eq!(record.schema_version, CAPTCHA_SETTINGS_SCHEMA_VERSION);
        assert!(!record.enabled);
        assert!(record.services.is_empty());
        assert!(record.proxy_selection.is_none());

        let temp = tempfile::tempdir().unwrap();
        let view = get_captcha_settings_view(&db, &PluginPaths::new(temp.path())).unwrap();
        assert_eq!(view.proxy_selection, ProxySelection::inherit());
        assert!(view.services.is_empty());
    }

    #[test]
    fn captcha_settings_discard_legacy_or_corrupt_records() {
        let db = test_db();
        let legacy = serde_json::json!({
            "enabled": true,
            "baseUrl": "https://captcha.example.com",
            "apiKeyEnc": "enc:v1:abc",
            "timeoutSecs": 30,
            "proxy": "http://user:secret-pass@legacy-proxy.example:8080"
        });
        db.with_conn(|conn| {
            db_put(
                conn,
                table(PluginEntityKind::TaskCaptchaSettings),
                CAPTCHA_SETTINGS_ID,
                &legacy,
            )
        })
        .unwrap();
        assert_eq!(
            get_captcha_settings_record(&db).unwrap(),
            TaskCaptchaSettingsRecord::default()
        );

        let wrong_version = serde_json::json!({
            "schemaVersion": 1,
            "enabled": true,
            "services": []
        });
        db.with_conn(|conn| {
            db_put(
                conn,
                table(PluginEntityKind::TaskCaptchaSettings),
                CAPTCHA_SETTINGS_ID,
                &wrong_version,
            )
        })
        .unwrap();
        assert_eq!(
            get_captcha_settings_record(&db).unwrap(),
            TaskCaptchaSettingsRecord::default()
        );

        let corrupt = serde_json::json!({ "schemaVersion": "two", "services": "nope" });
        db.with_conn(|conn| {
            db_put(
                conn,
                table(PluginEntityKind::TaskCaptchaSettings),
                CAPTCHA_SETTINGS_ID,
                &corrupt,
            )
        })
        .unwrap();
        assert_eq!(
            get_captcha_settings_record(&db).unwrap(),
            TaskCaptchaSettingsRecord::default()
        );
    }

    #[test]
    fn saving_captcha_settings_seals_service_keys_and_preserves_blank_keys() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        let profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: "Corp".to_string(),
                protocol: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: 7890,
                username: Some("proxy-user".to_string()),
                password: Some("proxy-secret-pass".to_string()),
                enabled: Some(true),
            },
        )
        .unwrap();

        let view = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                enabled: Some(true),
                proxy_selection: Some(ProxySelection::profile(profile.id.clone())),
                services: Some(vec![TaskCaptchaServicePatch {
                    preset: Some(TaskCaptchaServicePreset::Custom),
                    name: Some("  Primary  ".to_string()),
                    base_url: Some("  https://captcha.example.com///  ".to_string()),
                    api_key: Some("  cf-secret-key  ".to_string()),
                    timeout_secs: Some(45),
                    ..Default::default()
                }]),
            },
        )
        .unwrap();
        assert!(view.enabled);
        assert_eq!(view.proxy_selection, ProxySelection::profile(profile.id.clone()));
        assert_eq!(view.services.len(), 1);
        let service = &view.services[0];
        assert!(!service.id.is_empty());
        assert_eq!(service.name, "Primary");
        assert_eq!(service.base_url, "https://captcha.example.com");
        assert_eq!(service.preset, TaskCaptchaServicePreset::Custom);
        assert!(service.has_api_key);
        assert_eq!(service.timeout_secs, 45);

        let raw = stored_captcha_value(&db);
        let raw_text = raw.to_string();
        assert_eq!(raw["schemaVersion"], 2);
        assert!(!raw_text.contains("cf-secret-key"), "{raw_text}");
        assert!(!raw_text.contains("proxy-user"), "{raw_text}");
        assert!(!raw_text.contains("proxy-secret-pass"), "{raw_text}");
        assert_eq!(raw["proxySelection"]["mode"], "profile");
        assert_eq!(raw["proxySelection"]["proxyId"], profile.id);
        let api_key_enc = raw["services"][0]["apiKeyEnc"]
            .as_str()
            .expect("service apiKeyEnc");
        assert!(api_key_enc.starts_with("enc:v1:"), "{api_key_enc}");
        assert_eq!(
            decrypt_captcha_api_key(&paths, api_key_enc).unwrap(),
            "cf-secret-key"
        );

        // Re-saving with a blank key keeps the stored envelope.
        let service_id = service.id.clone();
        let view = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                services: Some(vec![TaskCaptchaServicePatch {
                    id: Some(service_id.clone()),
                    api_key: Some("   ".to_string()),
                    timeout_secs: Some(90),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(view.services[0].has_api_key);
        assert_eq!(view.services[0].timeout_secs, 90);
        assert_eq!(view.services[0].name, "Primary");
        assert_eq!(
            stored_captcha_value(&db)["services"][0]["apiKeyEnc"]
                .as_str()
                .unwrap(),
            api_key_enc
        );

        // `inherit` clears the stored proxy selection.
        let view = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::inherit()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(view.proxy_selection, ProxySelection::inherit());
        assert!(get_captcha_settings_record(&db).unwrap().proxy_selection.is_none());

        // Clearing the key is allowed after disabling the global switch.
        save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                enabled: Some(false),
                services: Some(vec![TaskCaptchaServicePatch {
                    id: Some(service_id),
                    enabled: Some(false),
                    clear_api_key: Some(true),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        let record = get_captcha_settings_record(&db).unwrap();
        assert!(record.services[0].api_key_enc.is_empty());
        assert_eq!(
            get_captcha_settings_view(&db, &paths)
                .unwrap()
                .services[0]
                .has_api_key,
            false
        );
        assert_eq!(
            stored_captcha_value(&db)["services"][0]["apiKeyEnc"],
            ""
        );
    }

    #[test]
    fn masked_secret_headers_round_trip_and_placeholders_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let mut template = super::super::captcha::custom_service_template().turnstile.submit;
        template.headers = vec![super::super::types::TaskCaptchaKeyValue {
            name: "Authorization".to_string(),
            value: "Bearer literal-secret".to_string(),
        }];
        let view = add_captcha_service(
            &db,
            &paths,
            TaskCaptchaServicePatch {
                preset: Some(TaskCaptchaServicePreset::Custom),
                name: Some("Header Service".to_string()),
                base_url: Some("https://solver.example.com".to_string()),
                api_key: Some("sk-service-key".to_string()),
                turnstile: Some(TaskCaptchaActionConfig {
                    enabled: true,
                    submit: template,
                    poll: super::super::captcha::custom_service_template().turnstile.poll,
                    parse: super::super::captcha::custom_service_template().turnstile.parse,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        let service = view.services[0].clone();
        assert_eq!(service.turnstile.submit.headers[0].value, "***");
        assert!(service.has_api_key);
        let raw_text = stored_captcha_value(&db).to_string();
        assert!(raw_text.contains("Bearer literal-secret"));

        // Round-tripping the masked view keeps the stored literal header.
        let updated = update_captcha_service(
            &db,
            &paths,
            &service.id,
            TaskCaptchaServicePatch {
                turnstile: Some(service.turnstile.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(updated.services[0].turnstile.submit.headers[0].value, "***");
        let record = get_captcha_settings_record(&db).unwrap();
        assert_eq!(
            record.services[0].turnstile.submit.headers[0].value,
            "Bearer literal-secret"
        );

        // A masked header with no stored counterpart is rejected.
        let mut masked = super::super::captcha::custom_service_template().turnstile.submit;
        masked.headers = vec![super::super::types::TaskCaptchaKeyValue {
            name: "Authorization".to_string(),
            value: "***".to_string(),
        }];
        let error = add_captcha_service(
            &db,
            &paths,
            TaskCaptchaServicePatch {
                preset: Some(TaskCaptchaServicePreset::Custom),
                name: Some("Bad Header".to_string()),
                base_url: Some("https://solver.example.com".to_string()),
                turnstile: Some(TaskCaptchaActionConfig {
                    enabled: true,
                    submit: masked,
                    poll: super::super::captcha::custom_service_template().turnstile.poll,
                    parse: super::super::captcha::custom_service_template().turnstile.parse,
                }),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("redaction placeholder"), "{error}");

        // The API key field never accepts the redaction placeholder.
        let error = update_captcha_service(
            &db,
            &paths,
            &service.id,
            TaskCaptchaServicePatch {
                api_key: Some("***".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("redaction placeholder"), "{error}");
    }

    #[test]
    fn captcha_settings_validation_rejects_bad_inputs() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        for mode in ["inherit", "direct", "system"] {
            let error = save_captcha_settings(
                &db,
                &paths,
                TaskCaptchaSettingsPatch {
                    proxy_selection: Some(ProxySelection {
                        mode: mode.to_string(),
                        proxy_id: Some("corp".to_string()),
                    }),
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert!(error.contains("does not accept a proxyId"), "{mode}: {error}");
        }

        let error = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::profile("missing")),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("was not found"), "{error}");

        let disabled = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: "Disabled".to_string(),
                protocol: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: 1080,
                username: None,
                password: None,
                enabled: Some(false),
            },
        )
        .unwrap();
        let error = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::profile(disabled.id)),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("is disabled"), "{error}");

        let error = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("no solving service is enabled"), "{error}");

        // Service-level validation errors.
        let mut bad = super::super::captcha::custom_service_template();
        bad.name = "Bad".to_string();
        bad.id = "bad".to_string();
        bad.base_url = "ftp://captcha.example.com".to_string();
        assert!(validate_captcha_service(&bad).unwrap_err().contains("service URL"));

        bad.base_url = "https://captcha.example.com".to_string();
        bad.timeout_secs = 9;
        assert!(validate_captcha_service(&bad)
            .unwrap_err()
            .contains("between 10 and 180 seconds"));

        bad.timeout_secs = 60;
        bad.name.clear();
        assert!(validate_captcha_service(&bad).unwrap_err().contains("name cannot be empty"));

        bad.name = "Bad".to_string();
        bad.turnstile.enabled = false;
        bad.cf_clearance.enabled = false;
        assert!(validate_captcha_service(&bad)
            .unwrap_err()
            .contains("must enable Turnstile or cf_clearance"));

        bad.turnstile.enabled = true;
        bad.turnstile.poll.interval_ms = 50;
        assert!(validate_captcha_service(&bad)
            .unwrap_err()
            .contains("poll interval"));

        bad.turnstile.poll.interval_ms = 1000;
        bad.turnstile.parse.token_paths = vec!["$[".to_string()];
        assert!(validate_captcha_service(&bad)
            .unwrap_err()
            .contains("Invalid JSONPath"));
        bad.turnstile.parse.token_paths = vec!["$.solution.token".to_string()];

        bad.turnstile.parse.token_paths.clear();
        assert!(validate_captcha_service(&bad)
            .unwrap_err()
            .contains("token JSONPath"));

        let mut authenticated_submit =
            super::super::captcha::custom_service_template().turnstile.submit;
        authenticated_submit.headers = vec![super::super::types::TaskCaptchaKeyValue {
            name: "Authorization".to_string(),
            value: "Bearer {{apiKey}}".to_string(),
        }];
        let custom_template = super::super::captcha::custom_service_template();
        let error = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                enabled: Some(true),
                services: Some(vec![TaskCaptchaServicePatch {
                    preset: Some(TaskCaptchaServicePreset::Custom),
                    name: Some("Needs Key".to_string()),
                    base_url: Some("https://solver.example.com".to_string()),
                    turnstile: Some(TaskCaptchaActionConfig {
                        enabled: true,
                        submit: authenticated_submit,
                        poll: custom_template.turnstile.poll,
                        parse: custom_template.turnstile.parse,
                    }),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("{{apiKey}}"), "{error}");

        // Failed saves never persist anything.
        assert_eq!(
            get_captcha_settings_record(&db).unwrap(),
            TaskCaptchaSettingsRecord::default()
        );

        // The service list is bounded.
        let mut record = TaskCaptchaSettingsRecord::default();
        let too_many = vec![TaskCaptchaServicePatch::default(); MAX_CAPTCHA_SERVICES + 1];
        let error = apply_captcha_patch(
            &paths,
            &mut record,
            &TaskCaptchaSettingsPatch {
                services: Some(too_many),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(error.contains("At most"), "{error}");
    }

    #[test]
    fn captcha_proxy_selection_accepts_system_and_socks5_profiles() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let view = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::system()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(view.proxy_selection, ProxySelection::system());
        assert_eq!(
            get_captcha_settings_record(&db).unwrap().proxy_selection,
            Some(ProxySelection::system())
        );

        let socks = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: "Socks".to_string(),
                protocol: "socks5".to_string(),
                host: "127.0.0.1".to_string(),
                port: 1080,
                username: None,
                password: None,
                enabled: Some(true),
            },
        )
        .unwrap();
        let view = save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::profile(socks.id.clone())),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(view.proxy_selection, ProxySelection::profile(socks.id));
    }

    #[test]
    fn captcha_test_preview_validates_the_effective_proxy_selection() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let profile = crate::settings::proxy_pool::save_proxy_profile(
            &db,
            crate::settings::proxy_pool::SaveProxyProfileInput {
                id: None,
                name: "Corp".to_string(),
                protocol: "http".to_string(),
                host: "127.0.0.1".to_string(),
                port: 7890,
                username: None,
                password: None,
                enabled: Some(true),
            },
        )
        .unwrap();
        save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::profile(profile.id.clone())),
                services: Some(vec![TaskCaptchaServicePatch {
                    preset: Some(TaskCaptchaServicePreset::Custom),
                    name: Some("Primary".to_string()),
                    base_url: Some("https://solver.example.com".to_string()),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(preview_test_captcha_service(&db, &paths, None, None).is_ok());

        // Disabling the stored profile after saving blocks the test before probing.
        crate::settings::proxy_pool::toggle_proxy_profile(&db, &profile.id, false).unwrap();
        let error = preview_test_captcha_service(&db, &paths, None, None).unwrap_err();
        assert!(error.contains("is disabled"), "{error}");

        // A draft patch that switches to another selection is still accepted.
        let preview = preview_test_captcha_service(
            &db,
            &paths,
            None,
            Some(&TaskCaptchaSettingsPatch {
                proxy_selection: Some(ProxySelection::direct()),
                ..Default::default()
            }),
        )
        .unwrap();
        assert_eq!(preview.name, "Primary");
    }

    #[test]
    fn flare_solverr_service_adds_without_api_key_and_apply_patch_supports_preset() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let view = add_captcha_service(
            &db,
            &paths,
            TaskCaptchaServicePatch {
                preset: Some(TaskCaptchaServicePreset::FlareSolverr),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(view.services.len(), 1);
        let service = &view.services[0];
        assert_eq!(service.name, "FlareSolverr（自部署）");
        assert_eq!(service.preset, TaskCaptchaServicePreset::FlareSolverr);
        assert_eq!(service.base_url, "http://127.0.0.1:8191");
        assert!(!service.has_api_key);
        assert!(service.enabled);
        assert!(!service.turnstile.enabled);
        assert!(service.cf_clearance.enabled);
        assert!(!service.cf_clearance.poll.enabled);
        assert!(service.probe.enabled);
        assert_eq!(service.probe.request.url, "{{baseUrl}}/health");
        let raw = stored_captcha_value(&db);
        assert_eq!(raw["services"][0]["preset"], "flaresolverr");
        assert_eq!(raw["services"][0]["apiKeyEnc"], "");

        // A full-list patch creates FlareSolverr services from the same preset.
        let mut record = TaskCaptchaSettingsRecord::default();
        apply_captcha_patch(
            &paths,
            &mut record,
            &TaskCaptchaSettingsPatch {
                services: Some(vec![TaskCaptchaServicePatch {
                    preset: Some(TaskCaptchaServicePreset::FlareSolverr),
                    ..Default::default()
                }]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(record.services.len(), 1);
        assert_eq!(
            record.services[0].preset,
            TaskCaptchaServicePreset::FlareSolverr
        );
        assert_eq!(record.services[0].base_url, "http://127.0.0.1:8191");
        assert!(!record.services[0].cf_clearance.poll.enabled);
    }

    #[test]
    fn captcha_service_crud_add_update_delete_and_reorder() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();

        let first = add_captcha_service(
            &db,
            &paths,
            custom_service_patch("Service A", "https://a.example.com/"),
        )
        .unwrap();
        assert_eq!(first.services.len(), 1);
        let first_id = first.services[0].id.clone();
        assert!(!first_id.is_empty());
        assert_eq!(first.services[0].base_url, "https://a.example.com");
        assert_eq!(first.services[0].preset, TaskCaptchaServicePreset::Custom);

        let second = add_captcha_service(
            &db,
            &paths,
            TaskCaptchaServicePatch {
                preset: Some(TaskCaptchaServicePreset::Custom),
                name: Some("Service B".to_string()),
                base_url: Some("https://b.example.com".to_string()),
                api_key: Some("key-b".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(second.services.len(), 2);
        let second_id = second.services[1].id.clone();
        assert!(second.services[1].has_api_key);
        let raw = stored_captcha_value(&db);
        let second_key = raw["services"][1]["apiKeyEnc"].as_str().unwrap();
        assert_eq!(decrypt_captcha_api_key(&paths, second_key).unwrap(), "key-b");

        let duplicate = add_captcha_service(
            &db,
            &paths,
            TaskCaptchaServicePatch {
                id: Some(first_id.clone()),
                preset: Some(TaskCaptchaServicePreset::Custom),
                name: Some("Dup".to_string()),
                base_url: Some("https://dup.example.com".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(duplicate.contains("already exists"), "{duplicate}");

        let updated = update_captcha_service(
            &db,
            &paths,
            &first_id,
            TaskCaptchaServicePatch {
                name: Some("Service A2".to_string()),
                base_url: Some("https://a2.example.com".to_string()),
                timeout_secs: Some(30),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(updated.services[0].name, "Service A2");
        assert_eq!(updated.services[0].base_url, "https://a2.example.com");
        assert_eq!(updated.services[0].timeout_secs, 30);

        let missing = update_captcha_service(
            &db,
            &paths,
            "missing",
            TaskCaptchaServicePatch::default(),
        )
        .unwrap_err();
        assert!(missing.contains("not found"), "{missing}");

        let reordered = reorder_captcha_services(
            &db,
            &paths,
            &[second_id.clone(), first_id.clone()],
        )
        .unwrap();
        assert_eq!(reordered.services[0].id, second_id);
        assert_eq!(reordered.services[1].id, first_id);

        let bad_order = reorder_captcha_services(&db, &paths, &[second_id.clone()]).unwrap_err();
        assert!(bad_order.contains("every configured service"), "{bad_order}");
        let duplicate_order = reorder_captcha_services(
            &db,
            &paths,
            &[second_id.clone(), second_id.clone()],
        )
        .unwrap_err();
        assert!(duplicate_order.contains("Duplicate"), "{duplicate_order}");
        let unknown_order =
            reorder_captcha_services(&db, &paths, &[second_id.clone(), "unknown".to_string()])
                .unwrap_err();
        assert!(unknown_order.contains("not found"), "{unknown_order}");

        let deleted = delete_captcha_service(&db, &paths, &first_id).unwrap();
        assert_eq!(deleted.services.len(), 1);
        assert_eq!(deleted.services[0].id, second_id);
        let missing_delete = delete_captcha_service(&db, &paths, &first_id).unwrap_err();
        assert!(missing_delete.contains("not found"), "{missing_delete}");

        // Enabling the global switch requires at least one enabled service, so
        // deleting the last enabled service is refused until it is disabled.
        save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        let refused = delete_captcha_service(&db, &paths, &second_id).unwrap_err();
        assert!(refused.contains("disable CF auto-solve first"), "{refused}");
        save_captcha_settings(
            &db,
            &paths,
            TaskCaptchaSettingsPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        let empty = delete_captcha_service(&db, &paths, &second_id).unwrap();
        assert!(empty.services.is_empty());
    }

    #[test]
    fn captcha_api_key_decryption_reports_missing_and_corrupt_envelopes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let sealed = crypto::seal_bytes(&paths, b"key-123").unwrap();
        assert_eq!(decrypt_captcha_api_key(&paths, &sealed).unwrap(), "key-123");

        let error = decrypt_captcha_api_key(&paths, "  ").unwrap_err();
        assert!(error.contains("not configured"), "{error}");
        let error = decrypt_captcha_api_key(&paths, "enc:v1:not-base64!").unwrap_err();
        assert!(error.contains("could not be decrypted"), "{error}");
    }

    #[test]
    fn task_proxy_selection_is_normalized_persisted_patched_and_duplicated() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();

        // New tasks default to inherit (stored as None).
        let saved = save_task(&db, &paths, task_input("demo")).unwrap();
        assert_eq!(saved.proxy_selection, ProxySelection::inherit());
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .proxy_selection,
            None
        );

        // Explicit profile selection persists and is trimmed/normalized.
        let mut profile_input = task_input("demo");
        profile_input.id = Some(saved.id.clone());
        profile_input.proxy_selection = Some(ProxySelection {
            mode: " Profile ".to_string(),
            proxy_id: Some("  corp  ".to_string()),
        });
        let updated = save_task(&db, &paths, profile_input).unwrap();
        assert_eq!(updated.proxy_selection, ProxySelection::profile("corp"));
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .proxy_selection,
            Some(ProxySelection::profile("corp"))
        );

        // An update that omits proxySelection keeps the stored override.
        let mut rename = task_input("demo");
        rename.id = Some(saved.id.clone());
        rename.name = "Renamed".to_string();
        let renamed = save_task(&db, &paths, rename).unwrap();
        assert_eq!(renamed.proxy_selection, ProxySelection::profile("corp"));

        // `inherit` collapses to None on save.
        let mut clear = task_input("demo");
        clear.id = Some(saved.id.clone());
        clear.proxy_selection = Some(ProxySelection::inherit());
        let cleared = save_task(&db, &paths, clear).unwrap();
        assert_eq!(cleared.proxy_selection, ProxySelection::inherit());
        assert_eq!(
            get_task_record(&db, &saved.id)
                .unwrap()
                .unwrap()
                .proxy_selection,
            None
        );

        // Invalid selections are rejected.
        let mut invalid = task_input("demo");
        invalid.id = Some(saved.id.clone());
        invalid.proxy_selection = Some(ProxySelection {
            mode: "bogus".to_string(),
            proxy_id: None,
        });
        assert!(save_task(&db, &paths, invalid).is_err());

        // patch_task sets, validates and clears the override.
        let patched = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                proxy_selection: Some(ProxySelection::profile(" office ")),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(patched.proxy_selection, ProxySelection::profile("office"));
        let system = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                proxy_selection: Some(ProxySelection::system()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(system.proxy_selection, ProxySelection::system());
        let untouched = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(untouched.proxy_selection, ProxySelection::system());
        let inherited = patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                proxy_selection: Some(ProxySelection::inherit()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(inherited.proxy_selection, ProxySelection::inherit());
        assert!(patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                proxy_selection: Some(ProxySelection {
                    mode: "profile".to_string(),
                    proxy_id: None,
                }),
                ..Default::default()
            },
        )
        .is_err());

        // Duplicate keeps the selection.
        patch_task(
            &db,
            &paths,
            &saved.id,
            ScheduledTaskPatchInput {
                proxy_selection: Some(ProxySelection::profile("corp")),
                ..Default::default()
            },
        )
        .unwrap();
        let duplicate = duplicate_task(&db, &paths, &saved.id).unwrap();
        assert_eq!(duplicate.proxy_selection, ProxySelection::profile("corp"));
    }

    #[test]
    fn manifest_sync_keeps_task_proxy_selection_and_defaults_new_tasks_to_inherit() {
        use crate::plugins::types::{InstalledPluginRecord, PluginKind, PluginTaskManifest};

        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        let mut plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            enabled: true,
            kind: PluginKind::Extension,
            tasks: vec![PluginTaskManifest {
                id: "checkin".to_string(),
                title: "Check-in".to_string(),
                runner: TaskRunner::Sandbox,
                entry: "tasks/checkin.js".to_string(),
                ..PluginTaskManifest::default()
            }],
            ..InstalledPluginRecord::default()
        };
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();
        let created = list_tasks_for_plugin(&db, &paths, "demo-plugin").unwrap();
        assert_eq!(created[0].proxy_selection, ProxySelection::inherit());

        patch_task(
            &db,
            &paths,
            &created[0].id,
            ScheduledTaskPatchInput {
                proxy_selection: Some(ProxySelection::profile("corp")),
                ..Default::default()
            },
        )
        .unwrap();

        plugin.tasks.push(PluginTaskManifest {
            id: "refresh".to_string(),
            title: "Refresh".to_string(),
            runner: TaskRunner::Event,
            tab_id: Some("board".to_string()),
            ..PluginTaskManifest::default()
        });
        plugin.tasks[0].title = "Renamed".to_string();
        sync_manifest_tasks_for_plugin(&db, &paths, &plugin).unwrap();

        let records = list_task_records(&db).unwrap();
        let checkin = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("checkin"))
            .unwrap();
        assert_eq!(
            checkin.proxy_selection,
            Some(ProxySelection::profile("corp"))
        );
        let refresh = records
            .iter()
            .find(|task| task.plugin_task_id.as_deref() == Some("refresh"))
            .unwrap();
        assert_eq!(refresh.proxy_selection, None);
    }

    #[test]
    fn reveal_task_secret_returns_saved_values_and_reports_missing_items() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        let db = test_db();
        upsert_script(&db, script()).unwrap();
        let mut input = task_input("demo");
        input
            .secrets
            .insert("token".to_string(), "plain-secret".to_string());
        let saved = save_task(&db, &paths, input).unwrap();

        assert_eq!(
            reveal_task_secret(&db, &paths, &saved.id, " token ").unwrap(),
            Some("plain-secret".to_string())
        );
        assert_eq!(
            reveal_task_secret(&db, &paths, &saved.id, "missing").unwrap(),
            None
        );

        let error = reveal_task_secret(&db, &paths, "missing-task", "token").unwrap_err();
        assert!(error.contains("was not found"), "{error}");
        assert!(reveal_task_secret(&db, &paths, "  ", "token").is_err());
        assert!(reveal_task_secret(&db, &paths, &saved.id, "  ").is_err());
        // Views still expose only key-presence flags.
        assert_eq!(saved.saved_secrets.get("token"), Some(&true));
        assert!(!serde_json::to_string(&saved)
            .unwrap()
            .contains("plain-secret"));
    }
}
