//! `/v1/plugins/tasks/*` routes for the scheduled-task extension.
//!
//! `tasks` is a reserved plugin namespace: it is dispatched before the generic
//! plugin `:id` arms so `GET /v1/plugins/tasks` is the task list, not a plugin
//! lookup. Every handler calls the existing `plugins_tasks_*` /
//! `plugins_task_scripts_*` / `plugins_task_notify_*` /
//! `plugins_task_captcha_*` Tauri command; this
//! module only validates the HTTP shape, gates writes through `approve_write`
//! and redacts the response boundary.
//!
//! `scripts`, `cron-preview`, `notify` and `captcha` are fixed collection
//! subpaths: they are matched before the `:id` task arms so a wrong method is
//! a 405 and never a task lookup. Every body/query validation and resource
//! existence check runs before `approve_write`, so a malformed request or a
//! missing id is a 400/404 instead of a desktop approval dialog.

use std::collections::{BTreeMap, HashMap};

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::redact::{contains_redacted, is_redacted_value};
use super::routes::{approve_write, redacted, reject_unknown_fields};
use super::ServerContext;
use crate::plugins::tasks::types::{
    normalize_domain, validate_and_normalize_script, ScheduledTaskPatchInput,
    ScheduledTaskUpsertInput, TaskCaptchaSettingsPatch, TaskCaptchaSettingsView,
    TaskNotifySettingsPatch, TaskRunner, TaskSchedule, TaskScriptRecord, TaskSource,
    DEFAULT_RETRY_DELAY_MINUTES, MAX_CAPTCHA_TIMEOUT_SECS, MAX_JITTER_MINUTES,
    MAX_NOTIFY_CHANNELS, MAX_RETRY_DELAY_MINUTES, MAX_TASK_RETRIES,
    MIN_CAPTCHA_TIMEOUT_SECS, MIN_RETRY_DELAY_MINUTES,
};
use crate::plugins::tasks::{commands as task_commands, cron};
use crate::plugins::PluginManagerState;

const DEFAULT_RUNS_LIMIT: usize = 30;
const MAX_RUNS_LIMIT: usize = 200;

const TASK_CREATE_FIELDS: [&str; 15] = [
    "scriptId",
    "name",
    "description",
    "schedule",
    "timeoutSecs",
    "enabled",
    "notifyAllowed",
    "notifyOnFailure",
    "maxRetries",
    "retryDelayMinutes",
    "jitterMinutes",
    "domains",
    "values",
    "secrets",
    "clearSecrets",
];
const TASK_PATCH_FIELDS: [&str; 14] = [
    "enabled",
    "schedule",
    "timeoutSecs",
    "notifyAllowed",
    "notifyOnFailure",
    "maxRetries",
    "retryDelayMinutes",
    "jitterMinutes",
    "name",
    "description",
    "domains",
    "values",
    "secrets",
    "clearSecrets",
];
const TASK_ACTION_FIELDS: [&str; 2] = ["actionId", "draftValues"];
const CRON_PREVIEW_FIELDS: [&str; 3] = ["expr", "count", "timezone"];
const DEFAULT_CRON_PREVIEW_COUNT: usize = 5;
const MAX_CRON_PREVIEW_COUNT: usize = 10;
const RAW_SCRIPT_FIELDS: [&str; 1] = ["rawScript"];
const SCRIPT_PATCH_FIELDS: [&str; 2] = ["enabled", "notifyAllowed"];
const SCRIPT_PREVIEW_FIELDS: [&str; 7] = [
    "scriptId",
    "script",
    "rawScript",
    "actionId",
    "values",
    "storage",
    "sourceTaskId",
];
const SCRIPT_PREVIEW_SOURCE_FIELDS: [&str; 3] = ["scriptId", "script", "rawScript"];
/// `import` / `parse` / `preview` are collection actions of `/scripts`; they
/// must never be treated as a script id by the `:id` arms.
const RESERVED_SCRIPT_SEGMENTS: [&str; 3] = ["import", "parse", "preview"];
const NOTIFY_PATCH_FIELDS: [&str; 2] = ["desktop", "channels"];
const NOTIFY_DESKTOP_FIELDS: [&str; 1] = ["enabled"];
const NOTIFY_CHANNEL_PATCH_FIELDS: [&str; 20] = [
    "id",
    "kind",
    "name",
    "enabled",
    "messageFormat",
    "stripMarkdown",
    "url",
    "secret",
    "clearSecret",
    "headers",
    "clearHeaders",
    "botToken",
    "clearBotToken",
    "chatId",
    "apiBase",
    "serverUrl",
    "deviceKey",
    "clearDeviceKey",
    "group",
    "sound",
];
const NOTIFY_TEST_FIELDS: [&str; 3] = ["channel", "channelId", "draftPatch"];
const NOTIFY_SEND_FIELDS: [&str; 3] = ["title", "body", "data"];
const NOTIFY_TEST_CHANNELS: [&str; 6] = [
    "desktop",
    "wecom",
    "dingtalk",
    "webhook",
    "telegram",
    "bark",
];
const CAPTCHA_PATCH_FIELDS: [&str; 6] = [
    "enabled",
    "baseUrl",
    "apiKey",
    "clearApiKey",
    "timeoutSecs",
    "proxySelection",
];
const CAPTCHA_TEST_FIELDS: [&str; 1] = ["draftPatch"];

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_task_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("tasks")
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    // Fixed collection subpaths come before the task `:id` arms.
    match segments.get(2).map(String::as_str) {
        Some("scripts") => dispatch_scripts(context, method, segments, body).await,
        Some("cron-preview") => dispatch_cron_preview(method, segments, body),
        Some("notify") => dispatch_notify(context, method, segments, body).await,
        Some("captcha") => dispatch_captcha(context, method, segments, body).await,
        _ => dispatch_task(context, method, segments, query, body).await,
    }
}

async fn dispatch_task(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    let id = segments.get(2).map(String::as_str);
    let tail = segments.get(3).map(String::as_str);
    match (method, segments.len(), id, tail) {
        (&Method::GET, 2, _, _) => list_tasks(context),
        (&Method::POST, 2, _, _) => create_task(context, body).await,
        (&Method::GET, 3, Some(id), _) => get_task(context, id),
        (&Method::PATCH, 3, Some(id), _) => patch_task(context, id, body).await,
        (&Method::DELETE, 3, Some(id), _) => delete_task(context, id, body).await,
        (&Method::GET, 4, Some(id), Some("runs")) => list_runs(context, id, query),
        (&Method::DELETE, 4, Some(id), Some("runs")) => clear_runs(context, id, body).await,
        (&Method::POST, 4, Some(id), Some("duplicate")) => {
            duplicate_task(context, id, body).await
        }
        (&Method::POST, 4, Some(id), Some("run")) => run_task(context, id).await,
        (&Method::POST, 4, Some(id), Some("stop")) => stop_task(context, id).await,
        (&Method::POST, 4, Some(id), Some("action")) => action_task(context, id, body).await,
        _ => Err(task_route_error(method, segments)),
    }
}

fn dispatch_cron_preview(
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    match (method, segments.len()) {
        (&Method::POST, 3) => preview_cron(body),
        _ => Err(task_route_error(method, segments)),
    }
}

async fn dispatch_notify(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let tail = segments.get(3).map(String::as_str);
    match (method, segments.len(), tail) {
        (&Method::GET, 3, _) => get_notify(context),
        (&Method::PUT, 3, _) => save_notify(context, body).await,
        (&Method::POST, 4, Some("test")) => test_notify(context, body).await,
        (&Method::POST, 4, Some("send")) => send_notify(context, body).await,
        _ => Err(task_route_error(method, segments)),
    }
}

async fn dispatch_captcha(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let tail = segments.get(3).map(String::as_str);
    match (method, segments.len(), tail) {
        (&Method::GET, 3, _) => get_captcha(context),
        (&Method::PUT, 3, _) => save_captcha(context, body).await,
        (&Method::POST, 4, Some("test")) => test_captcha(context, body).await,
        _ => Err(task_route_error(method, segments)),
    }
}

async fn dispatch_scripts(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    body: &Value,
) -> ApiResult<Value> {
    let id = segments.get(3).map(String::as_str);
    let tail = segments.get(4).map(String::as_str);
    match (method, segments.len(), id, tail) {
        (&Method::GET, 3, _, _) => list_scripts(context),
        (&Method::POST, 3, _, _) => save_script(context, body).await,
        (&Method::POST, 4, Some("import"), _) => import_script(context, body).await,
        (&Method::POST, 4, Some("parse"), _) => parse_script(body),
        (&Method::POST, 4, Some("preview"), _) => preview_script(context, body).await,
        (&Method::GET, 4, Some(id), _) if !is_reserved_script_segment(id) => {
            get_script(context, id)
        }
        (&Method::PATCH, 4, Some(id), _) if !is_reserved_script_segment(id) => {
            patch_script(context, id, body).await
        }
        (&Method::DELETE, 4, Some(id), _) if !is_reserved_script_segment(id) => {
            delete_script(context, id, body).await
        }
        (&Method::GET, 5, Some(id), Some("export")) if !is_reserved_script_segment(id) => {
            export_script(context, id)
        }
        _ => Err(task_route_error(method, segments)),
    }
}

// ---- Task instance handlers -------------------------------------------------

fn list_tasks(context: &ServerContext) -> ApiResult<Value> {
    let tasks =
        task_commands::plugins_tasks_list(manager_state(context)).map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(tasks)?))
}

fn get_task(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    Ok(redacted(serde_json::to_value(task)?))
}

async fn create_task(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_task_create(body)?;
    let script = task_commands::plugins_task_scripts_get(
        manager_state(context),
        request.script_id.clone(),
    )
    .map_err(ApiError::from)?
    .ok_or_else(|| {
        ApiError::not_found(format!("Task script '{}' was not found", request.script_id))
    })?;
    let task_name = request.name.clone();
    let input = build_script_task_input(request, &script);
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.create",
        format!(
            "Create scheduled task '{}' from script '{}' ({})",
            task_name.trim(),
            script.name.trim(),
            script.id
        ),
        None,
        false,
    )
    .await?;
    let saved =
        task_commands::plugins_tasks_save(context.app.clone(), manager_state(context), input)
            .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

async fn patch_task(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    // Validate every field before the desktop dialog appears.
    let mut patch = parse_task_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.patch",
        format!("Update scheduled task '{}'", task.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    if let Some(incoming_values) = patch.values.take() {
        // Re-read the latest task after approval and merge the partial
        // `values` map onto it so edits that landed while the dialog was open
        // are never rolled back by a stale snapshot.
        let latest = existing_task(context, id)?;
        patch.values = Some(merge_task_values(latest.values, incoming_values));
    }
    let saved = task_commands::plugins_tasks_patch(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
        patch,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

async fn delete_task(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    require_empty_body(body)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.task.delete",
        format!("Delete scheduled task '{}'", task.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    task_commands::plugins_tasks_delete(context.app.clone(), manager_state(context), id.to_string())
        .map_err(ApiError::from)?;
    Ok(redacted(json!({ "ok": true, "deleted": true, "id": id })))
}

async fn duplicate_task(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    require_empty_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.duplicate",
        format!("Duplicate scheduled task '{}'", task.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    let view = task_commands::plugins_tasks_duplicate(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

async fn action_task(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    let (action_id, draft_values) = parse_task_action(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.action",
        format!(
            "Run action '{}' on scheduled task '{}'",
            action_id,
            task.name.trim()
        ),
        Some(id.to_string()),
        false,
    )
    .await?;
    let result = task_commands::plugins_tasks_action(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
        action_id,
        draft_values,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn clear_runs(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    require_empty_body(body)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.task.clear_runs",
        format!("Clear run history for scheduled task '{}'", task.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    task_commands::plugins_tasks_runs_clear(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "ok": true, "cleared": true, "id": id })))
}

async fn run_task(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = existing_task(context, id)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.run",
        format!("Run scheduled task '{}' now", task.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    // Event tasks wait for their plugin page (up to the task timeout); the
    // route deliberately blocks for the same duration so the caller sees the
    // real outcome instead of an optimistic "started".
    let result = task_commands::plugins_tasks_run(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn stop_task(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    existing_task(context, id)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.stop",
        format!("Stop scheduled task '{id}'"),
        Some(id.to_string()),
        false,
    )
    .await?;
    task_commands::plugins_tasks_stop(context.app.clone(), manager_state(context), id.to_string())
        .map_err(ApiError::from)?;
    Ok(redacted(json!({ "ok": true, "id": id })))
}

fn list_runs(
    context: &ServerContext,
    id: &str,
    query: &HashMap<String, String>,
) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let limit = parse_runs_limit(query)?;
    // A typo should be a 404 rather than an empty list that looks like a task
    // that never ran.
    existing_task(context, id)?;
    let runs =
        task_commands::plugins_tasks_runs_list(manager_state(context), id.to_string(), Some(limit))
            .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(runs)?))
}

fn preview_cron(body: &Value) -> ApiResult<Value> {
    let request = parse_cron_preview(body)?;
    let response = task_commands::plugins_tasks_preview_cron(
        request.expr,
        Some(request.count),
        request.timezone,
    );
    Ok(serde_json::to_value(response)?)
}

// ---- Task script handlers ---------------------------------------------------

fn list_scripts(context: &ServerContext) -> ApiResult<Value> {
    let scripts =
        task_commands::plugins_task_scripts_list(manager_state(context)).map_err(ApiError::from)?;
    // Script payloads contain user-authored JavaScript (`scriptBody`); text
    // redaction would rewrite code such as `const token = ctx.form.token`.
    // Saved credentials never live in a script record, so return it verbatim.
    Ok(serde_json::to_value(scripts)?)
}

fn get_script(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_script_id(id)?;
    let script = existing_script(context, id)?;
    Ok(serde_json::to_value(script)?)
}

async fn save_script(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    require_object(body)?;
    let mut script: TaskScriptRecord = serde_json::from_value(body.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid task script: {error}")))?;
    validate_and_normalize_script(&mut script).map_err(ApiError::bad_request)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_script.save",
        format!("Save task script '{}' ({})", script.name, script.id),
        Some(script.id.clone()),
        false,
    )
    .await?;
    let saved = task_commands::plugins_task_scripts_save(
        context.app.clone(),
        manager_state(context),
        script,
    )
    .map_err(ApiError::from)?;
    Ok(serde_json::to_value(saved)?)
}

async fn import_script(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let raw_script = parse_raw_script_body(body)?;
    let parsed = task_commands::plugins_task_scripts_parse(raw_script.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid task script: {error}")))?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_script.import",
        format!(
            "Import task script '{}' ({})",
            parsed.script.name, parsed.script.id
        ),
        Some(parsed.script.id.clone()),
        false,
    )
    .await?;
    let saved = task_commands::plugins_task_scripts_import(
        context.app.clone(),
        manager_state(context),
        raw_script,
    )
    .map_err(ApiError::from)?;
    Ok(serde_json::to_value(saved)?)
}

fn parse_script(body: &Value) -> ApiResult<Value> {
    let raw_script = parse_raw_script_body(body)?;
    let response =
        task_commands::plugins_task_scripts_parse(raw_script).map_err(ApiError::bad_request)?;
    Ok(serde_json::to_value(response)?)
}

fn export_script(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_script_id(id)?;
    existing_script(context, id)?;
    let response =
        task_commands::plugins_task_scripts_export(manager_state(context), id.to_string())
            .map_err(ApiError::from)?;
    Ok(serde_json::to_value(response)?)
}

async fn patch_script(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_script_id(id)?;
    let script = existing_script(context, id)?;
    let request = parse_script_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_script.patch",
        format!("Update task script '{}'", script.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    let saved = task_commands::plugins_task_scripts_patch(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
        request.enabled,
        request.notify_allowed,
    )
    .map_err(ApiError::from)?;
    Ok(serde_json::to_value(saved)?)
}

async fn delete_script(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_script_id(id)?;
    let script = existing_script(context, id)?;
    require_empty_body(body)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.task_script.delete",
        format!("Delete task script '{}'", script.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    task_commands::plugins_task_scripts_delete(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
    )
    .map_err(ApiError::from)?;
    Ok(json!({ "ok": true, "deleted": true, "id": id }))
}

async fn preview_script(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_script_preview(body)?;
    let script = resolve_preview_script(context, &request)?;
    if let Some(source_task_id) = &request.source_task_id {
        existing_task(context, source_task_id)?;
    }
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_script.preview",
        format!("Preview task script '{}' ({})", script.name, script.id),
        Some(script.id.clone()),
        false,
    )
    .await?;
    let result = task_commands::plugins_task_scripts_preview(
        manager_state(context),
        script,
        request.action_id,
        request.values,
        request.storage,
        request.source_task_id,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

fn resolve_preview_script(
    context: &ServerContext,
    request: &ScriptPreviewRequest,
) -> ApiResult<TaskScriptRecord> {
    if let Some(script_id) = &request.script_id {
        return existing_script(context, script_id);
    }
    if let Some(script) = &request.script {
        return Ok(script.clone());
    }
    let raw_script = request.raw_script.as_deref().ok_or_else(|| {
        ApiError::bad_request("Provide exactly one of 'scriptId', 'script' or 'rawScript'")
    })?;
    let parsed = task_commands::plugins_task_scripts_parse(raw_script.to_string())
        .map_err(|error| ApiError::bad_request(format!("Invalid task script: {error}")))?;
    Ok(parsed.script)
}

// ---- Notification handlers --------------------------------------------------

fn get_notify(context: &ServerContext) -> ApiResult<Value> {
    let view = task_commands::plugins_task_notify_get(manager_state(context))
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

async fn save_notify(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_notify_settings_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_notify.save",
        // Fixed summary: never echo channel credentials or URLs.
        "Update scheduled task notification settings",
        None,
        false,
    )
    .await?;
    let view = task_commands::plugins_task_notify_save(
        context.app.clone(),
        manager_state(context),
        patch,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

async fn test_notify(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_notify_test(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_notify.test",
        format!("Send test notification to {} channel", request.channel),
        None,
        false,
    )
    .await?;
    let result = task_commands::plugins_task_notify_test(
        context.app.clone(),
        manager_state(context),
        request.channel,
        request.channel_id,
        request.draft_patch,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn send_notify(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_notify_send(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_notify.send",
        request.summary,
        None,
        false,
    )
    .await?;
    let result = task_commands::plugins_task_notify_send(
        context.app.clone(),
        manager_state(context),
        request.title,
        request.body,
        request.data,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(result))
}

// ---- CF auto-solve handlers -------------------------------------------------

fn get_captcha(context: &ServerContext) -> ApiResult<Value> {
    let view = task_commands::plugins_task_captcha_get(manager_state(context))
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

async fn save_captcha(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let patch = parse_captcha_settings_patch(body)?;
    // The enable-without-key and proxy-profile checks need the stored settings
    // and must run before approval so a bad combination never opens a dialog.
    let current = task_commands::plugins_task_captcha_get(manager_state(context))
        .map_err(ApiError::from)?;
    validate_captcha_effective_key(&current, &patch)?;
    validate_captcha_proxy_selection_patch(context, &patch)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_captcha.save",
        // Summary shows only the service origin, never path, query, userinfo, proxy or API key.
        captcha_save_approval_summary(&current, &patch),
        None,
        false,
    )
    .await?;
    let view = task_commands::plugins_task_captcha_save(
        context.app.clone(),
        manager_state(context),
        patch,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(view)?))
}

async fn test_captcha(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let request = parse_captcha_test(body)?;
    if let Some(patch) = &request.draft_patch {
        validate_captcha_proxy_selection_patch(context, patch)?;
    }
    let current = task_commands::plugins_task_captcha_get(manager_state(context))
        .map_err(ApiError::from)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task_captcha.test",
        // Summary shows only the service origin, never path, query, userinfo, proxy or API key.
        captcha_test_approval_summary(&current, request.draft_patch.as_ref()),
        None,
        false,
    )
    .await?;
    let result = task_commands::plugins_task_captcha_test(
        manager_state(context),
        request.draft_patch,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

// ---- Shared lookup helpers --------------------------------------------------

fn existing_task(
    context: &ServerContext,
    id: &str,
) -> ApiResult<crate::plugins::tasks::types::ScheduledTaskView> {
    task_commands::plugins_tasks_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Scheduled task '{id}' was not found")))
}

fn existing_script(context: &ServerContext, id: &str) -> ApiResult<TaskScriptRecord> {
    task_commands::plugins_task_scripts_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Task script '{id}' was not found")))
}

// ---- Task request parsing ---------------------------------------------------

#[derive(Clone, Debug)]
struct TaskCreateRequest {
    script_id: String,
    name: String,
    description: String,
    schedule: Option<TaskSchedule>,
    timeout_secs: Option<u32>,
    enabled: Option<bool>,
    notify_allowed: Option<bool>,
    notify_on_failure: Option<bool>,
    max_retries: Option<u32>,
    retry_delay_minutes: Option<u32>,
    jitter_minutes: Option<u32>,
    domains: Vec<String>,
    values: BTreeMap<String, Value>,
    secrets: BTreeMap<String, String>,
    clear_secrets: Vec<String>,
}

fn require_object(body: &Value) -> ApiResult<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))
}

/// `POST /v1/plugins/tasks` accepts exactly the documented create fields.
fn parse_task_create(body: &Value) -> ApiResult<TaskCreateRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &TASK_CREATE_FIELDS, "scheduled task")?;

    let script_id = match object.get("scriptId") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'scriptId' must not be empty")),
        Some(_) => return Err(ApiError::bad_request("'scriptId' must be a string")),
        None => return Err(ApiError::bad_request("'scriptId' is required")),
    };
    let name = match object.get("name") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'name' must not be empty")),
        Some(_) => return Err(ApiError::bad_request("'name' must be a string")),
        None => return Err(ApiError::bad_request("'name' is required")),
    };
    let description = match object.get("description") {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(_) => return Err(ApiError::bad_request("'description' must be a string")),
    };
    let schedule = match object.get("schedule") {
        None => None,
        Some(value) => Some(parse_schedule_value(value)?),
    };
    let timeout_secs = match object.get("timeoutSecs") {
        None => None,
        Some(value) => Some(parse_timeout_secs(value)?),
    };
    let enabled = match object.get("enabled") {
        None => None,
        Some(value) => Some(parse_bool_value(value, "enabled")?),
    };
    let notify_allowed = match object.get("notifyAllowed") {
        None => None,
        Some(value) => Some(parse_bool_value(value, "notifyAllowed")?),
    };
    let notify_on_failure = match object.get("notifyOnFailure") {
        None => None,
        Some(value) => Some(parse_bool_value(value, "notifyOnFailure")?),
    };
    let max_retries = match object.get("maxRetries") {
        None => None,
        Some(value) => Some(parse_max_retries(value)?),
    };
    let retry_delay_minutes = match object.get("retryDelayMinutes") {
        None => None,
        Some(value) => Some(parse_retry_delay_minutes(value)?),
    };
    let jitter_minutes = match object.get("jitterMinutes") {
        None => None,
        Some(value) => Some(parse_jitter_minutes(value)?),
    };
    let domains = match object.get("domains") {
        None => Vec::new(),
        Some(value) => parse_domains_value(value)?,
    };
    let values = match object.get("values") {
        None => BTreeMap::new(),
        Some(value) => parse_values_object(value, "values")?,
    };
    let secrets = match object.get("secrets") {
        None => BTreeMap::new(),
        Some(value) => parse_secrets_value(value)?,
    };
    let clear_secrets = match object.get("clearSecrets") {
        None => Vec::new(),
        Some(value) => parse_clear_secrets_value(value)?,
    };

    Ok(TaskCreateRequest {
        script_id,
        name,
        description,
        schedule,
        timeout_secs,
        enabled,
        notify_allowed,
        notify_on_failure,
        max_retries,
        retry_delay_minutes,
        jitter_minutes,
        domains,
        values,
        secrets,
        clear_secrets,
    })
}

/// Apply the script defaults for every omitted create field.
fn build_script_task_input(
    request: TaskCreateRequest,
    script: &TaskScriptRecord,
) -> ScheduledTaskUpsertInput {
    ScheduledTaskUpsertInput {
        id: None,
        source: TaskSource::Script,
        runner: TaskRunner::Sandbox,
        plugin_id: None,
        plugin_task_id: None,
        script_id: Some(script.id.clone()),
        entry: None,
        tab_id: None,
        name: request.name,
        description: request.description,
        schedule: request
            .schedule
            .unwrap_or_else(|| script.default_schedule.clone()),
        timeout_secs: request.timeout_secs.unwrap_or(script.default_timeout_secs),
        enabled: request.enabled.unwrap_or(true),
        notify_allowed: request.notify_allowed.unwrap_or(script.notify_allowed),
        notify_on_failure: request.notify_on_failure.unwrap_or(true),
        max_retries: request.max_retries.unwrap_or(0),
        retry_delay_minutes: request
            .retry_delay_minutes
            .unwrap_or(DEFAULT_RETRY_DELAY_MINUTES),
        jitter_minutes: request.jitter_minutes.unwrap_or(0),
        domains: request.domains,
        values: request.values,
        secrets: request.secrets,
        clear_secrets: request.clear_secrets,
    }
}

/// `PATCH /v1/plugins/tasks/:id` accepts the four original fields plus the
/// script-task edit fields. Unknown or mistyped fields are rejected before
/// approval.
fn parse_task_patch(body: &Value) -> ApiResult<ScheduledTaskPatchInput> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'enabled', 'schedule', 'timeoutSecs', 'notifyAllowed', 'notifyOnFailure', 'maxRetries', 'retryDelayMinutes', 'jitterMinutes', 'name', 'description', 'domains', 'values', 'secrets' or 'clearSecrets'",
        ));
    }
    reject_unknown_fields(object, &TASK_PATCH_FIELDS, "scheduled task")?;

    let mut patch = ScheduledTaskPatchInput::default();
    for (key, value) in object {
        match key.as_str() {
            "enabled" => {
                patch.enabled = Some(parse_bool_value(value, "enabled")?);
            }
            "notifyAllowed" => {
                patch.notify_allowed = Some(parse_bool_value(value, "notifyAllowed")?);
            }
            "notifyOnFailure" => {
                patch.notify_on_failure = Some(parse_bool_value(value, "notifyOnFailure")?);
            }
            "maxRetries" => {
                patch.max_retries = Some(parse_max_retries(value)?);
            }
            "retryDelayMinutes" => {
                patch.retry_delay_minutes = Some(parse_retry_delay_minutes(value)?);
            }
            "jitterMinutes" => {
                patch.jitter_minutes = Some(parse_jitter_minutes(value)?);
            }
            "timeoutSecs" => {
                patch.timeout_secs = Some(parse_timeout_secs(value)?);
            }
            "schedule" => {
                patch.schedule = Some(parse_schedule_value(value)?);
            }
            "name" => {
                patch.name = Some(parse_non_empty_string(value, "name")?);
            }
            "description" => {
                let text = value
                    .as_str()
                    .ok_or_else(|| ApiError::bad_request("'description' must be a string"))?;
                patch.description = Some(text.to_string());
            }
            "domains" => {
                patch.domains = Some(parse_domains_value(value)?);
            }
            "values" => {
                patch.values = Some(parse_values_object(value, "values")?);
            }
            "secrets" => {
                patch.secrets = parse_secrets_value(value)?;
            }
            "clearSecrets" => {
                patch.clear_secrets = parse_clear_secrets_value(value)?;
            }
            _ => {
                // `reject_unknown_fields` above already handled every other key.
            }
        }
    }
    Ok(patch)
}

/// Merge a partial `values` map onto the latest stored plain values: `null`
/// removes the key, any other value inserts or overwrites it.
fn merge_task_values(
    latest: BTreeMap<String, Value>,
    incoming: BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut merged = latest;
    for (key, value) in incoming {
        let key = key.trim().to_string();
        if key.is_empty() {
            continue;
        }
        if value.is_null() {
            merged.remove(&key);
        } else {
            merged.insert(key, value);
        }
    }
    merged
}

fn parse_task_action(body: &Value) -> ApiResult<(String, Option<BTreeMap<String, Value>>)> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &TASK_ACTION_FIELDS, "scheduled task action")?;
    let action_id = match object.get("actionId") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'actionId' must not be empty")),
        Some(_) => return Err(ApiError::bad_request("'actionId' must be a string")),
        None => return Err(ApiError::bad_request("'actionId' is required")),
    };
    let draft_values = match object.get("draftValues") {
        None => None,
        Some(value) => Some(parse_values_object(value, "draftValues")?),
    };
    Ok((action_id, draft_values))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CronPreviewRequest {
    expr: String,
    count: usize,
    timezone: Option<String>,
}

fn parse_cron_preview(body: &Value) -> ApiResult<CronPreviewRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &CRON_PREVIEW_FIELDS, "cron preview")?;
    let expr = match object.get("expr") {
        Some(Value::String(text)) if !text.trim().is_empty() => text.trim().to_string(),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'expr' must not be empty")),
        Some(_) => return Err(ApiError::bad_request("'expr' must be a string")),
        None => return Err(ApiError::bad_request("'expr' is required")),
    };
    let count = match object.get("count") {
        None => DEFAULT_CRON_PREVIEW_COUNT,
        Some(value) => {
            let raw = value.as_u64().ok_or_else(|| {
                ApiError::bad_request(format!(
                    "'count' must be an integer between 1 and {MAX_CRON_PREVIEW_COUNT}"
                ))
            })?;
            if !(1..=MAX_CRON_PREVIEW_COUNT as u64).contains(&raw) {
                return Err(ApiError::bad_request(format!(
                    "'count' must be between 1 and {MAX_CRON_PREVIEW_COUNT}"
                )));
            }
            raw as usize
        }
    };
    let timezone = match object.get("timezone") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => {
            let tz = cron::parse_timezone(text).map_err(ApiError::bad_request)?;
            Some(tz.name().to_string())
        }
        Some(Value::String(_)) => {
            return Err(ApiError::bad_request("'timezone' must not be empty"))
        }
        Some(_) => return Err(ApiError::bad_request("'timezone' must be a string")),
    };
    Ok(CronPreviewRequest {
        expr,
        count,
        timezone,
    })
}

// ---- Script request parsing -------------------------------------------------

#[derive(Debug)]
struct ScriptPatchRequest {
    enabled: Option<bool>,
    notify_allowed: Option<bool>,
}

#[derive(Debug)]
struct ScriptPreviewRequest {
    script_id: Option<String>,
    script: Option<TaskScriptRecord>,
    raw_script: Option<String>,
    action_id: Option<String>,
    values: Option<BTreeMap<String, Value>>,
    storage: Option<BTreeMap<String, String>>,
    source_task_id: Option<String>,
}

fn parse_raw_script_body(body: &Value) -> ApiResult<String> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &RAW_SCRIPT_FIELDS, "task script")?;
    match object.get("rawScript") {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
        Some(Value::String(_)) => Err(ApiError::bad_request("'rawScript' must not be empty")),
        Some(_) => Err(ApiError::bad_request("'rawScript' must be a string")),
        None => Err(ApiError::bad_request("'rawScript' is required")),
    }
}

fn parse_script_patch(body: &Value) -> ApiResult<ScriptPatchRequest> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'enabled' or 'notifyAllowed'",
        ));
    }
    reject_unknown_fields(object, &SCRIPT_PATCH_FIELDS, "task script")?;
    let mut request = ScriptPatchRequest {
        enabled: None,
        notify_allowed: None,
    };
    for (key, value) in object {
        match key.as_str() {
            "enabled" => request.enabled = Some(parse_bool_value(value, "enabled")?),
            "notifyAllowed" => {
                request.notify_allowed = Some(parse_bool_value(value, "notifyAllowed")?);
            }
            _ => {}
        }
    }
    Ok(request)
}

fn parse_script_preview(body: &Value) -> ApiResult<ScriptPreviewRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &SCRIPT_PREVIEW_FIELDS, "task script preview")?;
    let provided_sources = SCRIPT_PREVIEW_SOURCE_FIELDS
        .iter()
        .filter(|key| object.contains_key(**key))
        .count();
    if provided_sources != 1 {
        return Err(ApiError::bad_request(
            "Provide exactly one of 'scriptId', 'script' or 'rawScript'",
        ));
    }
    let script_id = match object.get("scriptId") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'scriptId' must not be empty")),
        Some(_) => return Err(ApiError::bad_request("'scriptId' must be a string")),
    };
    let script = match object.get("script") {
        None => None,
        Some(value) => {
            if !value.is_object() {
                return Err(ApiError::bad_request("'script' must be a JSON object"));
            }
            let mut script: TaskScriptRecord = serde_json::from_value(value.clone())
                .map_err(|error| ApiError::bad_request(format!("Invalid 'script': {error}")))?;
            validate_and_normalize_script(&mut script).map_err(ApiError::bad_request)?;
            Some(script)
        }
    };
    let raw_script = match object.get("rawScript") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        Some(Value::String(_)) => return Err(ApiError::bad_request("'rawScript' must not be empty")),
        Some(_) => return Err(ApiError::bad_request("'rawScript' must be a string")),
    };
    let action_id = match object.get("actionId") {
        None => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err(ApiError::bad_request("'actionId' must be a string")),
    };
    let values = match object.get("values") {
        None => None,
        Some(value) => Some(parse_values_object(value, "values")?),
    };
    let storage = match object.get("storage") {
        None => None,
        Some(value) => Some(parse_storage_object(value)?),
    };
    let source_task_id = match object.get("sourceTaskId") {
        None => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Some(Value::String(_)) => {
            return Err(ApiError::bad_request("'sourceTaskId' must not be empty"))
        }
        Some(_) => return Err(ApiError::bad_request("'sourceTaskId' must be a string")),
    };
    Ok(ScriptPreviewRequest {
        script_id,
        script,
        raw_script,
        action_id,
        values,
        storage,
        source_task_id,
    })
}

// ---- Notify request parsing -------------------------------------------------

/// Validates and deserializes a `TaskNotifySettingsPatch`.
///
/// Unknown top-level/channel keys, too many channels and any `***` redaction
/// placeholder in a credential or URL field are rejected before approval.
fn parse_notify_settings_patch(body: &Value) -> ApiResult<TaskNotifySettingsPatch> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'desktop' or 'channels'",
        ));
    }
    reject_unknown_fields(object, &NOTIFY_PATCH_FIELDS, "task notification settings")?;

    if let Some(desktop) = object.get("desktop") {
        if !desktop.is_null() {
            let desktop_object = desktop
                .as_object()
                .ok_or_else(|| ApiError::bad_request("'desktop' must be a JSON object"))?;
            reject_unknown_fields(
                desktop_object,
                &NOTIFY_DESKTOP_FIELDS,
                "task notification desktop",
            )?;
            if let Some(enabled) = desktop_object.get("enabled") {
                if !enabled.is_null() {
                    parse_bool_value(enabled, "desktop.enabled")?;
                }
            }
        }
    }

    if let Some(channels) = object.get("channels") {
        if !channels.is_null() {
            let items = channels
                .as_array()
                .ok_or_else(|| ApiError::bad_request("'channels' must be an array"))?;
            if items.len() > MAX_NOTIFY_CHANNELS {
                return Err(ApiError::bad_request(format!(
                    "A maximum of {MAX_NOTIFY_CHANNELS} notification channels is allowed"
                )));
            }
            for item in items {
                validate_notify_channel_patch(item)?;
            }
        }
    }

    serde_json::from_value(body.clone()).map_err(|error| {
        ApiError::bad_request(format!("Invalid task notification settings: {error}"))
    })
}

fn validate_notify_channel_patch(value: &Value) -> ApiResult<()> {
    let object = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Notification channel entries must be JSON objects"))?;
    reject_unknown_fields(
        object,
        &NOTIFY_CHANNEL_PATCH_FIELDS,
        "task notification channel",
    )?;
    // Credential fields and URLs can be masked in GET responses (`***` for a
    // secret, a URL userinfo or a webhook query token); never write them back.
    for field in [
        "url",
        "secret",
        "botToken",
        "deviceKey",
        "apiBase",
        "serverUrl",
    ] {
        let Some(field_value) = object.get(field) else {
            continue;
        };
        if field_value.is_null() {
            continue;
        }
        if field_value.as_str().is_none() {
            return Err(ApiError::bad_request(format!("'{field}' must be a string")));
        }
        if is_redacted_value(field_value) {
            return Err(ApiError::bad_request(format!(
                "'{field}' must not contain the redaction placeholder '***'"
            )));
        }
    }
    if let Some(headers) = object.get("headers") {
        if !headers.is_null() {
            let header_map = headers
                .as_object()
                .ok_or_else(|| ApiError::bad_request("'headers' must be a JSON object of strings"))?;
            for (name, header_value) in header_map {
                if header_value.as_str().is_none() {
                    return Err(ApiError::bad_request(format!(
                        "'headers.{name}' must be a string"
                    )));
                }
                if is_redacted_value(header_value) {
                    return Err(ApiError::bad_request(format!(
                        "'headers.{name}' must not contain the redaction placeholder '***'"
                    )));
                }
            }
        }
    }
    if let Some(message_format) = object.get("messageFormat") {
        if !message_format.is_null() {
            match message_format.as_str() {
                Some("markdown" | "text") => {}
                Some(_) => {
                    return Err(ApiError::bad_request(
                        "'messageFormat' must be one of markdown, text",
                    ))
                }
                None => return Err(ApiError::bad_request("'messageFormat' must be a string")),
            }
        }
    }
    if let Some(strip_markdown) = object.get("stripMarkdown") {
        if !strip_markdown.is_null() {
            parse_bool_value(strip_markdown, "stripMarkdown")?;
        }
    }
    Ok(())
}

#[derive(Debug)]
struct NotifyTestRequest {
    channel: String,
    channel_id: Option<String>,
    draft_patch: Option<TaskNotifySettingsPatch>,
}

fn parse_notify_test(body: &Value) -> ApiResult<NotifyTestRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &NOTIFY_TEST_FIELDS, "task notification test")?;
    let channel = match object.get("channel") {
        Some(Value::String(text)) => {
            let normalized = text.trim().to_ascii_lowercase();
            if !NOTIFY_TEST_CHANNELS.contains(&normalized.as_str()) {
                return Err(ApiError::bad_request(format!(
                    "'channel' must be one of {}",
                    NOTIFY_TEST_CHANNELS.join(", ")
                )));
            }
            normalized
        }
        Some(_) => return Err(ApiError::bad_request("'channel' must be a string")),
        None => return Err(ApiError::bad_request("'channel' is required")),
    };
    let channel_id = match object.get("channelId") {
        None => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err(ApiError::bad_request("'channelId' must be a string")),
    };
    let draft_patch = match object.get("draftPatch") {
        None => None,
        Some(value) => Some(parse_notify_settings_patch(value)?),
    };
    Ok(NotifyTestRequest {
        channel,
        channel_id,
        draft_patch,
    })
}

#[derive(Debug)]
struct NotifySendRequest {
    title: Option<String>,
    body: Option<String>,
    data: Option<Value>,
    summary: String,
}

fn parse_notify_send(body: &Value) -> ApiResult<NotifySendRequest> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &NOTIFY_SEND_FIELDS, "task notification send")?;
    let title = match object.get("title") {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(ApiError::bad_request("'title' must be a string")),
    };
    let body_text = match object.get("body") {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err(ApiError::bad_request("'body' must be a string")),
    };
    let data = match object.get("data") {
        None => None,
        Some(value @ Value::Object(_)) => Some(value.clone()),
        Some(_) => return Err(ApiError::bad_request("'data' must be a JSON object")),
    };
    let (title, body_text, data) = crate::plugins::tasks::notify::validate_notification_payload(
        title.as_deref().unwrap_or(""),
        body_text.as_deref().unwrap_or(""),
        data.as_ref(),
    )
    .map_err(ApiError::bad_request)?;
    let preview: String = title
        .chars()
        .filter(|character| !character.is_control())
        .take(60)
        .collect();
    let summary = if preview.trim().is_empty() {
        "Send notification".to_string()
    } else {
        format!("Send notification: {}", preview.trim())
    };
    Ok(NotifySendRequest {
        title: Some(title),
        body: Some(body_text),
        data: Some(data),
        summary,
    })
}

// ---- CF auto-solve request parsing -----------------------------------------

/// Validates and deserializes a `TaskCaptchaSettingsPatch`.
///
/// Unknown keys, wrong types, `***` redaction placeholders, an invalid
/// `baseUrl` / `proxySelection` and out-of-range `timeoutSecs` are rejected
/// before approval.
fn parse_captcha_settings_patch(body: &Value) -> ApiResult<TaskCaptchaSettingsPatch> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'enabled', 'baseUrl', 'apiKey', 'clearApiKey', 'timeoutSecs' or 'proxySelection'",
        ));
    }
    reject_unknown_fields(object, &CAPTCHA_PATCH_FIELDS, "CF auto-solve settings")?;

    if let Some(value) = object.get("enabled") {
        parse_captcha_bool(value, "enabled")?;
    }
    if let Some(value) = object.get("clearApiKey") {
        parse_captcha_bool(value, "clearApiKey")?;
    }
    for field in ["baseUrl", "apiKey"] {
        let Some(value) = object.get(field) else {
            continue;
        };
        if value.as_str().is_none() {
            return Err(ApiError::bad_request(format!("'{field}' must be a string")));
        }
        if is_redacted_value(value) {
            return Err(ApiError::bad_request(format!(
                "'{field}' must not contain the redaction placeholder '***'"
            )));
        }
    }
    if let Some(value) = object.get("baseUrl") {
        let base_url = value.as_str().unwrap_or_default();
        validate_captcha_url(base_url, "baseUrl")?;
    }
    if let Some(value) = object.get("proxySelection") {
        validate_captcha_proxy_selection_value(value)?;
    }
    if let Some(value) = object.get("timeoutSecs") {
        parse_captcha_timeout_secs(value)?;
    }

    let mut normalized_body = body.clone();
    if object.contains_key("proxySelection") {
        if let Some(selection) = normalized_body
            .get_mut("proxySelection")
            .and_then(Value::as_object_mut)
        {
            if let Some(mode) = selection.get("mode").and_then(Value::as_str) {
                selection.insert("mode".to_string(), json!(mode.trim().to_ascii_lowercase()));
            }
            if let Some(Value::String(proxy_id)) = selection.get("proxyId") {
                let trimmed = proxy_id.trim();
                selection.insert(
                    "proxyId".to_string(),
                    if trimmed.is_empty() {
                        Value::Null
                    } else {
                        json!(trimmed)
                    },
                );
            }
        }
    }

    serde_json::from_value(normalized_body)
        .map_err(|error| ApiError::bad_request(format!("Invalid CF auto-solve settings: {error}")))
}

/// Validates `proxySelection` before deserialization.
///
/// Only `inherit`, `direct` and `profile` are accepted: the cloud solver needs
/// an explicit HTTP proxy URL, so the application-wide `system` mode cannot be
/// forwarded. `profile` requires a non-empty `proxyId`, and `inherit` / `direct`
/// reject a stray one.
fn validate_captcha_proxy_selection_value(value: &Value) -> ApiResult<()> {
    let object = value.as_object().ok_or_else(|| {
        ApiError::bad_request("'proxySelection' must be an object with 'mode' and optional 'proxyId'")
    })?;
    reject_unknown_fields(object, &["mode", "proxyId"], "CF auto-solve proxySelection")?;
    let mode = object
        .get("mode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .ok_or_else(|| {
            ApiError::bad_request(
                "'proxySelection.mode' must be a string: inherit, direct or profile",
            )
        })?
        .to_ascii_lowercase();
    let proxy_id = match object.get("proxyId") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'proxySelection.proxyId' must be a string or null",
            ))
        }
    };
    match mode.as_str() {
        "inherit" | "direct" => {
            if proxy_id.is_some() {
                return Err(ApiError::bad_request(format!(
                    "'proxySelection.proxyId' is only allowed when 'mode' is 'profile', got '{mode}'"
                )));
            }
        }
        "profile" => {
            if proxy_id.is_none() {
                return Err(ApiError::bad_request(
                    "CF auto-solve proxy mode 'profile' requires a non-empty 'proxyId'",
                ));
            }
        }
        "system" => {
            return Err(ApiError::bad_request(
                "CF auto-solve does not support the system proxy mode; choose inherit, direct or a profile",
            ))
        }
        other => {
            return Err(ApiError::bad_request(format!(
                "Invalid CF auto-solve proxy mode '{other}': expected inherit, direct or profile"
            )))
        }
    }
    Ok(())
}

/// Reject a `proxySelection` whose profile is missing, disabled or SOCKS5.
fn validate_captcha_proxy_selection_patch(
    context: &ServerContext,
    patch: &TaskCaptchaSettingsPatch,
) -> ApiResult<()> {
    let Some(selection) = patch.proxy_selection.as_ref() else {
        return Ok(());
    };
    crate::plugins::tasks::store::validate_captcha_proxy_selection(&context.db, selection)
        .map_err(ApiError::bad_request)
}

fn parse_captcha_bool(value: &Value, key: &str) -> ApiResult<bool> {
    value
        .as_bool()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a boolean")))
}

fn parse_captcha_timeout_secs(value: &Value) -> ApiResult<u32> {
    let seconds = value
        .as_u64()
        .ok_or_else(|| ApiError::bad_request("'timeoutSecs' must be an integer"))?;
    if !(u64::from(MIN_CAPTCHA_TIMEOUT_SECS)..=u64::from(MAX_CAPTCHA_TIMEOUT_SECS))
        .contains(&seconds)
    {
        return Err(ApiError::bad_request(format!(
            "'timeoutSecs' must be between {MIN_CAPTCHA_TIMEOUT_SECS} and {MAX_CAPTCHA_TIMEOUT_SECS}"
        )));
    }
    Ok(seconds as u32)
}

/// Extracts only the service origin (`scheme://host[:port]`) from a base URL.
///
/// Approval summaries identify which CF auto-solve service is targeted without
/// echoing paths, queries, fragments, userinfo or API keys. Unparseable URLs
/// collapse to a fixed placeholder instead of leaking raw input.
fn captcha_service_origin(base_url: &str) -> String {
    const FALLBACK: &str = "configured service";
    let Ok(parsed) = url::Url::parse(base_url.trim()) else {
        return FALLBACK.to_string();
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return FALLBACK.to_string();
    }
    let Some(host) = parsed.host_str().filter(|host| !host.trim().is_empty()) else {
        return FALLBACK.to_string();
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match parsed.port() {
        Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
        None => format!("{}://{}", parsed.scheme(), host),
    }
}

/// Builds the save approval summary from the effective merged base URL
/// (current stored settings plus the incoming patch).
fn captcha_save_approval_summary(
    current: &TaskCaptchaSettingsView,
    patch: &TaskCaptchaSettingsPatch,
) -> String {
    let effective_base_url = patch.base_url.as_deref().unwrap_or(&current.base_url);
    format!(
        "Update CF auto-solve settings (service: {})",
        captcha_service_origin(effective_base_url)
    )
}

/// Builds the connection-test approval summary from the effective base URL
/// (current stored settings plus an optional draft patch).
fn captcha_test_approval_summary(
    current: &TaskCaptchaSettingsView,
    draft_patch: Option<&TaskCaptchaSettingsPatch>,
) -> String {
    let effective_base_url = draft_patch
        .and_then(|patch| patch.base_url.as_deref())
        .unwrap_or(&current.base_url);
    format!(
        "Test CF auto-solve connection (service: {})",
        captcha_service_origin(effective_base_url)
    )
}

/// Validates the CF auto-solve service URL.
fn validate_captcha_url(raw: &str, key: &str) -> ApiResult<()> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!(
            "'{key}' must not be empty"
        )));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ApiError::bad_request(format!(
            "'{key}' must not contain whitespace"
        )));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| ApiError::bad_request(format!("'{key}' must be a valid URL")))?;
    let has_host = parsed
        .host_str()
        .is_some_and(|host| !host.trim().is_empty());
    if !matches!(parsed.scheme(), "http" | "https") || !has_host {
        return Err(ApiError::bad_request(format!(
            "'{key}' must start with http:// or https:// and include a host"
        )));
    }
    Ok(())
}

/// Rejects a patch that would leave CF auto-solve enabled without an API key.
///
/// Mirrors `store::apply_captcha_patch`: `clearApiKey: true` wins over a new
/// `apiKey`, a blank `apiKey` keeps the stored key, and a non-blank key
/// replaces it.
fn validate_captcha_effective_key(
    current: &TaskCaptchaSettingsView,
    patch: &TaskCaptchaSettingsPatch,
) -> ApiResult<()> {
    let enabled = patch.enabled.unwrap_or(current.enabled);
    let clears_key = patch.clear_api_key == Some(true);
    let supplies_key = patch
        .api_key
        .as_deref()
        .map(str::trim)
        .is_some_and(|key| !key.is_empty());
    let has_key = if clears_key {
        false
    } else if supplies_key {
        true
    } else {
        current.has_api_key
    };
    if enabled && !has_key {
        return Err(ApiError::bad_request(
            "CF auto-solve cannot be enabled without an API key; configure an API key first",
        ));
    }
    Ok(())
}

#[derive(Debug)]
struct CaptchaTestRequest {
    draft_patch: Option<TaskCaptchaSettingsPatch>,
}

/// `POST /v1/plugins/tasks/captcha/test` accepts an optional `draftPatch`.
/// An empty body, `{}` or `null` tests the stored settings.
fn parse_captcha_test(body: &Value) -> ApiResult<CaptchaTestRequest> {
    if body.is_null() {
        return Ok(CaptchaTestRequest { draft_patch: None });
    }
    let object = require_object(body)?;
    reject_unknown_fields(object, &CAPTCHA_TEST_FIELDS, "CF auto-solve test")?;
    let draft_patch = match object.get("draftPatch") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_captcha_settings_patch(value)?),
    };
    Ok(CaptchaTestRequest { draft_patch })
}

// ---- Field parsing helpers --------------------------------------------------

fn parse_bool_value(value: &Value, key: &str) -> ApiResult<bool> {
    value
        .as_bool()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a boolean")))
}

fn parse_non_empty_string(value: &Value, key: &str) -> ApiResult<String> {
    let text = value
        .as_str()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a string")))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ApiError::bad_request(format!("'{key}' must not be empty")));
    }
    Ok(trimmed.to_string())
}

fn parse_timeout_secs(value: &Value) -> ApiResult<u32> {
    let seconds = value
        .as_u64()
        .ok_or_else(|| ApiError::bad_request("'timeoutSecs' must be an integer"))?;
    if !(1..=300).contains(&seconds) {
        return Err(ApiError::bad_request(
            "'timeoutSecs' must be between 1 and 300",
        ));
    }
    Ok(seconds as u32)
}

fn parse_max_retries(value: &Value) -> ApiResult<u32> {
    let retries = value
        .as_u64()
        .ok_or_else(|| ApiError::bad_request("'maxRetries' must be an integer"))?;
    if retries > u64::from(MAX_TASK_RETRIES) {
        return Err(ApiError::bad_request(format!(
            "'maxRetries' must be between 0 and {MAX_TASK_RETRIES}"
        )));
    }
    Ok(retries as u32)
}

fn parse_retry_delay_minutes(value: &Value) -> ApiResult<u32> {
    let minutes = value
        .as_u64()
        .ok_or_else(|| ApiError::bad_request("'retryDelayMinutes' must be an integer"))?;
    if !(u64::from(MIN_RETRY_DELAY_MINUTES)..=u64::from(MAX_RETRY_DELAY_MINUTES)).contains(&minutes)
    {
        return Err(ApiError::bad_request(format!(
            "'retryDelayMinutes' must be between {MIN_RETRY_DELAY_MINUTES} and {MAX_RETRY_DELAY_MINUTES}"
        )));
    }
    Ok(minutes as u32)
}

fn parse_jitter_minutes(value: &Value) -> ApiResult<u32> {
    let minutes = value
        .as_u64()
        .ok_or_else(|| ApiError::bad_request("'jitterMinutes' must be an integer"))?;
    if minutes > u64::from(MAX_JITTER_MINUTES) {
        return Err(ApiError::bad_request(format!(
            "'jitterMinutes' must be between 0 and {MAX_JITTER_MINUTES}"
        )));
    }
    Ok(minutes as u32)
}

fn parse_schedule_value(value: &Value) -> ApiResult<TaskSchedule> {
    let schedule: TaskSchedule = serde_json::from_value(value.clone())
        .map_err(|error| ApiError::bad_request(format!("Invalid 'schedule': {error}")))?;
    cron::normalize_schedule(&schedule).map_err(ApiError::bad_request)
}

fn parse_domains_value(value: &Value) -> ApiResult<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("'domains' must be an array of strings"))?;
    let mut domains = Vec::new();
    for item in items {
        let raw = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'domains' entries must be strings"))?;
        let domain = normalize_domain(raw).map_err(ApiError::bad_request)?;
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    Ok(domains)
}

fn parse_values_object(value: &Value, key: &str) -> ApiResult<BTreeMap<String, Value>> {
    let map = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request(format!("'{key}' must be a JSON object")))?;
    if contains_redacted(value) {
        return Err(ApiError::bad_request(format!(
            "'{key}' must not contain the redaction placeholder '***'"
        )));
    }
    Ok(map
        .iter()
        .map(|(entry_key, entry_value)| (entry_key.clone(), entry_value.clone()))
        .collect())
}

fn parse_secrets_value(value: &Value) -> ApiResult<BTreeMap<String, String>> {
    let map = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("'secrets' must be a JSON object of strings"))?;
    let mut secrets = BTreeMap::new();
    for (key, item) in map {
        let text = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request(format!("'secrets.{key}' must be a string")))?;
        if is_redacted_value(item) {
            return Err(ApiError::bad_request(format!(
                "'secrets.{key}' must not contain the redaction placeholder '***'"
            )));
        }
        secrets.insert(key.clone(), text.to_string());
    }
    Ok(secrets)
}

fn parse_clear_secrets_value(value: &Value) -> ApiResult<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("'clearSecrets' must be an array of strings"))?;
    let mut keys = Vec::with_capacity(items.len());
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request("'clearSecrets' entries must be strings"))?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(ApiError::bad_request(
                "'clearSecrets' entries must not be empty",
            ));
        }
        keys.push(trimmed.to_string());
    }
    Ok(keys)
}

fn parse_storage_object(value: &Value) -> ApiResult<BTreeMap<String, String>> {
    let map = value
        .as_object()
        .ok_or_else(|| ApiError::bad_request("'storage' must be a JSON object of strings"))?;
    let mut storage = BTreeMap::new();
    for (key, item) in map {
        let text = item
            .as_str()
            .ok_or_else(|| ApiError::bad_request(format!("'storage.{key}' must be a string")))?;
        storage.insert(key.clone(), text.to_string());
    }
    Ok(storage)
}

/// `DELETE` / `duplicate` / `clear runs` accept no body or `{}` only.
fn require_empty_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(object) if object.is_empty() => Ok(()),
        _ => Err(ApiError::bad_request(
            "Request body must be empty or an empty JSON object '{}'",
        )),
    }
}

fn require_task_id(raw: &str) -> ApiResult<&str> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(ApiError::not_found("Scheduled task id is required"));
    }
    Ok(id)
}

fn require_script_id(raw: &str) -> ApiResult<&str> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(ApiError::not_found("Task script id is required"));
    }
    Ok(id)
}

fn is_reserved_script_segment(segment: &str) -> bool {
    RESERVED_SCRIPT_SEGMENTS.contains(&segment)
}

fn parse_runs_limit(query: &HashMap<String, String>) -> ApiResult<usize> {
    match query.get("limit") {
        None => Ok(DEFAULT_RUNS_LIMIT),
        Some(raw) => raw
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|limit| (1..=MAX_RUNS_LIMIT).contains(limit))
            .ok_or_else(|| {
                ApiError::bad_request(format!(
                    "'limit' must be an integer between 1 and {MAX_RUNS_LIMIT}"
                ))
            }),
    }
}

fn is_known_task_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "tasks"]
            | ["plugins", "tasks", _]
            | ["plugins", "tasks", _, "runs"]
            | ["plugins", "tasks", _, "run"]
            | ["plugins", "tasks", _, "stop"]
            | ["plugins", "tasks", _, "duplicate"]
            | ["plugins", "tasks", _, "action"]
            | ["plugins", "tasks", "scripts", _]
            | ["plugins", "tasks", "scripts", _, "export"]
            | ["plugins", "tasks", "notify", "test"]
            | ["plugins", "tasks", "notify", "send"]
            | ["plugins", "tasks", "captcha", "test"]
    )
}

fn task_route_error(method: &Method, segments: &[String]) -> ApiError {
    if is_known_task_path(segments) {
        ApiError::new(
            405,
            "method_not_allowed",
            format!(
                "Method {method} is not allowed on '/{}'",
                segments.join("/")
            ),
        )
    } else {
        ApiError::not_found(format!("Unknown plugin route '/{}'", segments.join("/")))
    }
}

fn manager_state(context: &ServerContext) -> crate::host::State<'_, PluginManagerState> {
    context.app.state::<PluginManagerState>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tasks::types::{
        TaskNotifyChannelKind, TaskNotifyChannelView, TaskNotifyDesktopView,
        TaskNotifyMessageFormat, TaskNotifySettingsView, ScheduledTaskView,
        DEFAULT_BARK_SERVER_URL, DEFAULT_TELEGRAM_API_BASE,
    };
    use crate::settings::proxy_pool::ProxySelection;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn sample_script_record() -> TaskScriptRecord {
        TaskScriptRecord {
            id: "demo-script".to_string(),
            name: "Demo script".to_string(),
            default_schedule: TaskSchedule::Interval { minutes: 5 },
            default_timeout_secs: 30,
            notify_allowed: false,
            domains: vec!["example.com".to_string()],
            ..TaskScriptRecord::default()
        }
    }

    #[test]
    fn notify_send_body_is_validated_and_summarized_without_body_or_data() {
        let request = parse_notify_send(&json!({
            "title": "  Hello\nWorld  ",
            "body": "  Body text  ",
            "data": { "secret": "do-not-log" },
        }))
        .unwrap();
        assert_eq!(request.title.as_deref(), Some("Hello\nWorld"));
        assert_eq!(request.body.as_deref(), Some("Body text"));
        assert_eq!(request.data, Some(json!({ "secret": "do-not-log" })));
        assert_eq!(request.summary, "Send notification: HelloWorld");
        assert!(!request.summary.contains("Body text"));
        assert!(!request.summary.contains("do-not-log"));

        let body_only = parse_notify_send(&json!({ "body": "Only body" })).unwrap();
        assert_eq!(body_only.summary, "Send notification");
        assert_eq!(body_only.data, Some(json!({})));
        assert_eq!(body_only.title.as_deref(), Some(""));

        let long_title = parse_notify_send(&json!({ "title": "x".repeat(100) })).unwrap();
        assert_eq!(
            long_title.summary,
            format!("Send notification: {}", "x".repeat(60))
        );

        for body in [
            json!([]),
            json!({}),
            json!({ "title": "Hi", "extra": true }),
            json!({ "title": 5 }),
            json!({ "body": 5 }),
            json!({ "title": "Hi", "data": ["x"] }),
            json!({ "title": "Hi", "data": null }),
            json!({ "title": "   ", "body": "   " }),
            json!({ "title": "x".repeat(121) }),
            json!({ "body": "x".repeat(2001) }),
        ] {
            let error = parse_notify_send(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn the_tasks_namespace_is_reserved_before_plugin_ids() {
        for parts in [
            vec!["plugins", "tasks"],
            vec!["plugins", "tasks", "abc"],
            vec!["plugins", "tasks", "abc", "runs"],
            vec!["plugins", "tasks", "abc", "run"],
            vec!["plugins", "tasks", "abc", "stop"],
            vec!["plugins", "tasks", "abc", "duplicate"],
            vec!["plugins", "tasks", "abc", "action"],
            vec!["plugins", "tasks", "scripts"],
            vec!["plugins", "tasks", "scripts", "demo-script"],
            vec!["plugins", "tasks", "scripts", "demo-script", "export"],
            vec!["plugins", "tasks", "scripts", "import"],
            vec!["plugins", "tasks", "scripts", "parse"],
            vec!["plugins", "tasks", "scripts", "preview"],
            vec!["plugins", "tasks", "cron-preview"],
            vec!["plugins", "tasks", "notify"],
            vec!["plugins", "tasks", "notify", "test"],
            vec!["plugins", "tasks", "notify", "send"],
            vec!["plugins", "tasks", "captcha"],
            vec!["plugins", "tasks", "captcha", "test"],
        ] {
            assert!(is_task_route(&segments(&parts)), "{parts:?}");
        }
        assert!(!is_task_route(&segments(&["plugins", "tasks-other"])));
        assert!(!is_task_route(&segments(&["plugins"])));
        assert!(!is_task_route(&segments(&["readers", "tasks"])));
    }

    #[test]
    fn known_task_paths_get_405_and_unknown_leaves_get_404() {
        let method = Method::DELETE;
        for parts in [
            vec!["plugins", "tasks", "abc"],
            vec!["plugins", "tasks", "abc", "runs"],
            vec!["plugins", "tasks", "abc", "run"],
            vec!["plugins", "tasks", "abc", "stop"],
            vec!["plugins", "tasks", "abc", "duplicate"],
            vec!["plugins", "tasks", "abc", "action"],
            // Fixed collection subpaths never fall into the `:id` arms.
            vec!["plugins", "tasks", "scripts"],
            vec!["plugins", "tasks", "scripts", "abc"],
            vec!["plugins", "tasks", "scripts", "abc", "export"],
            vec!["plugins", "tasks", "cron-preview"],
            vec!["plugins", "tasks", "notify"],
            vec!["plugins", "tasks", "notify", "test"],
            vec!["plugins", "tasks", "notify", "send"],
            vec!["plugins", "tasks", "captcha"],
            vec!["plugins", "tasks", "captcha", "test"],
        ] {
            assert_eq!(
                task_route_error(&method, &segments(&parts)).status,
                405,
                "{parts:?}"
            );
        }
        for parts in [
            vec!["plugins", "tasks", "abc", "extra"],
            vec!["plugins", "tasks", "scripts", "abc", "extra"],
            vec!["plugins", "tasks", "scripts", "import", "extra"],
            vec!["plugins", "tasks", "notify", "test", "extra"],
            vec!["plugins", "tasks", "notify", "send", "extra"],
            vec!["plugins", "tasks", "captcha", "test", "extra"],
            vec!["plugins", "tasks", "captcha", "send"],
            vec!["plugins", "tasks", "cron-preview", "extra"],
        ] {
            assert_eq!(
                task_route_error(&method, &segments(&parts)).status,
                404,
                "{parts:?}"
            );
        }
    }

    #[test]
    fn script_reserved_segments_never_match_the_script_id_arms() {
        for reserved in ["import", "parse", "preview"] {
            assert!(is_reserved_script_segment(reserved), "{reserved}");
            // A wrong method on a reserved collection action is a 405, not a
            // lookup of a script whose id happens to be "import".
            for method in [Method::GET, Method::PATCH, Method::DELETE, Method::PUT] {
                let error =
                    task_route_error(&method, &segments(&["plugins", "tasks", "scripts", reserved]));
                assert_eq!(error.status, 405, "{method} {reserved}");
                assert_eq!(error.code, "method_not_allowed");
            }
        }
        assert!(!is_reserved_script_segment("demo-script"));
    }

    #[test]
    fn patch_accepts_the_four_documented_fields() {
        let patch = parse_task_patch(&json!({
            "enabled": false,
            "schedule": { "kind": "interval", "minutes": 15 },
            "timeoutSecs": 45,
            "notifyAllowed": true,
        }))
        .unwrap();
        assert_eq!(patch.enabled, Some(false));
        assert_eq!(patch.timeout_secs, Some(45));
        assert_eq!(patch.notify_allowed, Some(true));
        assert_eq!(patch.schedule, Some(TaskSchedule::Interval { minutes: 15 }));
    }

    #[test]
    fn patch_accepts_the_new_task_edit_fields() {
        let patch = parse_task_patch(&json!({
            "name": " Renamed ",
            "description": "new description",
            "domains": ["https://Example.com/path", "example.com"],
            "values": { "account": "alice", "removeMe": null },
            "secrets": { "token": "secret-value" },
            "clearSecrets": ["old-secret"],
        }))
        .unwrap();
        assert_eq!(patch.name.as_deref(), Some("Renamed"));
        assert_eq!(patch.description.as_deref(), Some("new description"));
        assert_eq!(patch.domains, Some(vec!["example.com".to_string()]));
        let values = patch.values.as_ref().unwrap();
        assert_eq!(values.get("account").unwrap(), "alice");
        assert_eq!(values.get("removeMe"), Some(&Value::Null));
        assert_eq!(
            patch.secrets.get("token").map(String::as_str),
            Some("secret-value")
        );
        assert_eq!(patch.clear_secrets, vec!["old-secret".to_string()]);
    }

    #[test]
    fn retry_fields_accept_bounds_and_reject_out_of_range() {
        let patch = parse_task_patch(&json!({
            "notifyOnFailure": false,
            "maxRetries": 5,
            "retryDelayMinutes": 180,
        }))
        .unwrap();
        assert_eq!(patch.notify_on_failure, Some(false));
        assert_eq!(patch.max_retries, Some(5));
        assert_eq!(patch.retry_delay_minutes, Some(180));

        let patch = parse_task_patch(&json!({ "maxRetries": 0, "retryDelayMinutes": 1 })).unwrap();
        assert_eq!(patch.max_retries, Some(0));
        assert_eq!(patch.retry_delay_minutes, Some(1));

        for body in [
            json!({ "notifyOnFailure": "yes" }),
            json!({ "notifyOnFailure": 1 }),
            json!({ "notifyOnFailure": null }),
            json!({ "maxRetries": 6 }),
            json!({ "maxRetries": -1 }),
            json!({ "maxRetries": 1.5 }),
            json!({ "maxRetries": "2" }),
            json!({ "maxRetries": null }),
            json!({ "retryDelayMinutes": 0 }),
            json!({ "retryDelayMinutes": 181 }),
            json!({ "retryDelayMinutes": -5 }),
            json!({ "retryDelayMinutes": 1.5 }),
            json!({ "retryDelayMinutes": "10" }),
            json!({ "retryDelayMinutes": null }),
        ] {
            let error = parse_task_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn patch_rejects_empty_unknown_or_mistyped_bodies() {
        assert!(parse_task_patch(&json!({})).is_err());
        assert!(parse_task_patch(&json!({ "bogus": true })).is_err());
        assert!(parse_task_patch(&json!({ "scriptId": "demo" })).is_err());
        assert!(parse_task_patch(&json!({ "enabled": "yes" })).is_err());
        assert!(parse_task_patch(&json!({ "notifyAllowed": 1 })).is_err());
        assert!(parse_task_patch(&json!({ "timeoutSecs": 0 })).is_err());
        assert!(parse_task_patch(&json!({ "timeoutSecs": 301 })).is_err());
        assert!(parse_task_patch(&json!({ "timeoutSecs": 1.5 })).is_err());
        assert!(parse_task_patch(&json!({ "schedule": "0 9 * * *" })).is_err());
        assert!(
            parse_task_patch(&json!({ "schedule": { "kind": "cron", "expr": "0 9 * *" } }))
                .is_err()
        );
        assert!(
            parse_task_patch(&json!({ "schedule": { "kind": "interval", "minutes": 0 } })).is_err()
        );
    }

    #[test]
    fn patch_rejects_bad_or_redacted_new_field_values() {
        for body in [
            json!({ "name": "" }),
            json!({ "name": "   " }),
            json!({ "name": 1 }),
            json!({ "name": null }),
            json!({ "description": 1 }),
            json!({ "description": null }),
            json!({ "domains": "example.com" }),
            json!({ "domains": [1] }),
            json!({ "domains": ["not a domain"] }),
            json!({ "values": [] }),
            json!({ "values": null }),
            json!({ "values": { "token": "***" } }),
            json!({ "values": { "nested": { "apiKey": "***" } } }),
            json!({ "secrets": [] }),
            json!({ "secrets": null }),
            json!({ "secrets": { "token": 1 } }),
            json!({ "secrets": { "token": "***" } }),
            json!({ "clearSecrets": "token" }),
            json!({ "clearSecrets": [""] }),
            json!({ "clearSecrets": [1] }),
        ] {
            let error = parse_task_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn task_create_parses_documented_fields_and_applies_script_defaults() {
        let request = parse_task_create(&json!({
            "scriptId": " demo-script ",
            "name": " Morning ",
            "description": "runs daily",
            "schedule": { "kind": "cron", "expr": " 0 9 * * * ", "timezone": " Asia/Shanghai " },
            "timeoutSecs": 45,
            "enabled": false,
            "notifyAllowed": true,
            "notifyOnFailure": false,
            "maxRetries": 2,
            "retryDelayMinutes": 15,
            "jitterMinutes": 10,
            "domains": ["https://Example.com/path", "example.com"],
            "values": { "account": "alice", "count": 3 },
            "secrets": { "token": "secret-value" },
            "clearSecrets": ["old-secret"],
        }))
        .unwrap();
        assert_eq!(request.script_id, "demo-script");
        assert_eq!(request.name, "Morning");
        assert_eq!(request.description, "runs daily");
        assert_eq!(
            request.schedule,
            Some(TaskSchedule::Cron {
                expr: "0 9 * * *".to_string(),
                timezone: Some("Asia/Shanghai".to_string()),
            })
        );
        assert_eq!(request.timeout_secs, Some(45));
        assert_eq!(request.enabled, Some(false));
        assert_eq!(request.notify_allowed, Some(true));
        assert_eq!(request.notify_on_failure, Some(false));
        assert_eq!(request.max_retries, Some(2));
        assert_eq!(request.retry_delay_minutes, Some(15));
        assert_eq!(request.jitter_minutes, Some(10));
        assert_eq!(request.domains, vec!["example.com".to_string()]);
        assert_eq!(request.values.get("account").unwrap(), "alice");
        assert_eq!(
            request.secrets.get("token").map(String::as_str),
            Some("secret-value")
        );
        assert_eq!(request.clear_secrets, vec!["old-secret".to_string()]);

        let script = sample_script_record();
        let input = build_script_task_input(request, &script);
        assert!(input.id.is_none());
        assert_eq!(input.source, TaskSource::Script);
        assert_eq!(input.runner, TaskRunner::Sandbox);
        assert_eq!(input.script_id.as_deref(), Some("demo-script"));
        assert_eq!(input.schedule, TaskSchedule::Cron {
            expr: "0 9 * * *".to_string(),
            timezone: Some("Asia/Shanghai".to_string()),
        });
        assert_eq!(input.timeout_secs, 45);
        assert!(!input.enabled);
        assert!(input.notify_allowed);
        assert!(!input.notify_on_failure);
        assert_eq!(input.max_retries, 2);
        assert_eq!(input.retry_delay_minutes, 15);
        assert_eq!(input.jitter_minutes, 10);
        assert_eq!(input.domains, vec!["example.com".to_string()]);

        // Omitted fields take the script defaults.
        let request = parse_task_create(&json!({
            "scriptId": "demo-script",
            "name": "Minimal",
        }))
        .unwrap();
        assert_eq!(request.description, "");
        assert!(request.schedule.is_none());
        assert!(request.timeout_secs.is_none());
        assert!(request.enabled.is_none());
        assert!(request.notify_allowed.is_none());
        assert!(request.notify_on_failure.is_none());
        assert!(request.max_retries.is_none());
        assert!(request.retry_delay_minutes.is_none());
        assert!(request.jitter_minutes.is_none());
        assert!(request.domains.is_empty());
        assert!(request.values.is_empty());
        assert!(request.secrets.is_empty());
        assert!(request.clear_secrets.is_empty());

        let input = build_script_task_input(request, &script);
        assert_eq!(input.schedule, script.default_schedule);
        assert_eq!(input.timeout_secs, script.default_timeout_secs);
        assert_eq!(input.notify_allowed, script.notify_allowed);
        assert!(input.notify_on_failure);
        assert_eq!(input.max_retries, 0);
        assert_eq!(input.retry_delay_minutes, DEFAULT_RETRY_DELAY_MINUTES);
        assert_eq!(input.jitter_minutes, 0);
        assert!(input.enabled);
        assert!(input.domains.is_empty());
    }

    #[test]
    fn task_create_rejects_unknown_missing_mistyped_and_redacted_fields() {
        for body in [
            json!([]),
            json!({}),
            json!({ "name": "Task" }),
            json!({ "scriptId": "demo" }),
            json!({ "scriptId": "  ", "name": "Task" }),
            json!({ "scriptId": 1, "name": "Task" }),
            json!({ "scriptId": "demo", "name": "  " }),
            json!({ "scriptId": "demo", "name": 1 }),
            json!({ "scriptId": "demo", "name": "Task", "extra": true }),
            json!({ "scriptId": "demo", "name": "Task", "description": 1 }),
            json!({ "scriptId": "demo", "name": "Task", "schedule": "0 9 * * *" }),
            json!({ "scriptId": "demo", "name": "Task", "schedule": { "kind": "cron", "expr": "0 9 * *" } }),
            json!({ "scriptId": "demo", "name": "Task", "schedule": { "kind": "interval", "minutes": 0 } }),
            json!({ "scriptId": "demo", "name": "Task", "timeoutSecs": 0 }),
            json!({ "scriptId": "demo", "name": "Task", "timeoutSecs": 301 }),
            json!({ "scriptId": "demo", "name": "Task", "timeoutSecs": 1.5 }),
            json!({ "scriptId": "demo", "name": "Task", "timeoutSecs": "60" }),
            json!({ "scriptId": "demo", "name": "Task", "enabled": "yes" }),
            json!({ "scriptId": "demo", "name": "Task", "notifyAllowed": 1 }),
            json!({ "scriptId": "demo", "name": "Task", "notifyOnFailure": "yes" }),
            json!({ "scriptId": "demo", "name": "Task", "maxRetries": 6 }),
            json!({ "scriptId": "demo", "name": "Task", "maxRetries": -1 }),
            json!({ "scriptId": "demo", "name": "Task", "maxRetries": 1.5 }),
            json!({ "scriptId": "demo", "name": "Task", "maxRetries": "2" }),
            json!({ "scriptId": "demo", "name": "Task", "maxRetries": null }),
            json!({ "scriptId": "demo", "name": "Task", "retryDelayMinutes": 0 }),
            json!({ "scriptId": "demo", "name": "Task", "retryDelayMinutes": 181 }),
            json!({ "scriptId": "demo", "name": "Task", "retryDelayMinutes": 1.5 }),
            json!({ "scriptId": "demo", "name": "Task", "retryDelayMinutes": "10" }),
            json!({ "scriptId": "demo", "name": "Task", "domains": "example.com" }),
            json!({ "scriptId": "demo", "name": "Task", "domains": [1] }),
            json!({ "scriptId": "demo", "name": "Task", "domains": ["not a domain"] }),
            json!({ "scriptId": "demo", "name": "Task", "values": [] }),
            json!({ "scriptId": "demo", "name": "Task", "values": { "token": "***" } }),
            json!({ "scriptId": "demo", "name": "Task", "values": { "nested": { "apiKey": "***" } } }),
            json!({ "scriptId": "demo", "name": "Task", "secrets": [] }),
            json!({ "scriptId": "demo", "name": "Task", "secrets": { "token": 123 } }),
            json!({ "scriptId": "demo", "name": "Task", "secrets": { "token": "***" } }),
            json!({ "scriptId": "demo", "name": "Task", "clearSecrets": "token" }),
            json!({ "scriptId": "demo", "name": "Task", "clearSecrets": [""] }),
            json!({ "scriptId": "demo", "name": "Task", "clearSecrets": [1] }),
        ] {
            let error = parse_task_create(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn partial_values_merge_removes_null_keys_and_keeps_others() {
        let latest = BTreeMap::from([
            ("account".to_string(), json!("alice")),
            ("old".to_string(), json!("keep")),
            ("remove-me".to_string(), json!("x")),
        ]);
        let incoming = BTreeMap::from([
            ("account".to_string(), json!("bob")),
            ("remove-me".to_string(), Value::Null),
            ("new".to_string(), json!({ "a": 1 })),
            ("  ".to_string(), json!("ignored")),
        ]);

        let merged = merge_task_values(latest, incoming);

        assert_eq!(merged.get("account"), Some(&json!("bob")));
        assert_eq!(merged.get("old"), Some(&json!("keep")));
        assert!(!merged.contains_key("remove-me"));
        assert_eq!(merged.get("new"), Some(&json!({ "a": 1 })));
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn task_action_parses_action_id_and_draft_values() {
        let (action_id, draft) = parse_task_action(&json!({
            "actionId": " refresh ",
            "draftValues": { "account": "alice" },
        }))
        .unwrap();
        assert_eq!(action_id, "refresh");
        assert_eq!(draft.unwrap().get("account").unwrap(), "alice");

        let (action_id, draft) = parse_task_action(&json!({ "actionId": "refresh" })).unwrap();
        assert_eq!(action_id, "refresh");
        assert!(draft.is_none());

        for body in [
            json!([]),
            json!({}),
            json!({ "actionId": "" }),
            json!({ "actionId": "  " }),
            json!({ "actionId": 1 }),
            json!({ "actionId": "refresh", "extra": true }),
            json!({ "actionId": "refresh", "draftValues": [] }),
            json!({ "actionId": "refresh", "draftValues": null }),
            json!({ "actionId": "refresh", "draftValues": { "token": "***" } }),
        ] {
            let error = parse_task_action(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn cron_preview_body_defaults_and_bounds() {
        assert_eq!(
            parse_cron_preview(&json!({ "expr": " 0 9 * * * " })).unwrap(),
            CronPreviewRequest {
                expr: "0 9 * * *".to_string(),
                count: DEFAULT_CRON_PREVIEW_COUNT,
                timezone: None,
            }
        );
        assert_eq!(
            parse_cron_preview(&json!({ "expr": "0 9 * * *", "count": 1 }))
                .unwrap()
                .count,
            1
        );
        assert_eq!(
            parse_cron_preview(&json!({ "expr": "0 9 * * *", "count": 10 }))
                .unwrap()
                .count,
            10
        );
        assert_eq!(
            parse_cron_preview(&json!({
                "expr": "0 9 * * *",
                "timezone": " Asia/Shanghai ",
            }))
            .unwrap()
            .timezone
            .as_deref(),
            Some("Asia/Shanghai")
        );
        for body in [
            json!([]),
            json!({}),
            json!({ "expr": "" }),
            json!({ "expr": "  " }),
            json!({ "expr": 1 }),
            json!({ "expr": "0 9 * * *", "count": 0 }),
            json!({ "expr": "0 9 * * *", "count": 11 }),
            json!({ "expr": "0 9 * * *", "count": 1.5 }),
            json!({ "expr": "0 9 * * *", "count": "5" }),
            json!({ "expr": "0 9 * * *", "count": null }),
            json!({ "expr": "0 9 * * *", "timezone": "" }),
            json!({ "expr": "0 9 * * *", "timezone": "   " }),
            json!({ "expr": "0 9 * * *", "timezone": 1 }),
            json!({ "expr": "0 9 * * *", "timezone": null }),
            json!({ "expr": "0 9 * * *", "timezone": "Mars/Phobos" }),
            json!({ "expr": "0 9 * * *", "timezone": "../../etc/passwd" }),
            json!({ "expr": "0 9 * * *", "extra": true }),
        ] {
            let error = parse_cron_preview(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn cron_preview_timezone_reaches_the_preview_command() {
        let response = preview_cron(&json!({
            "expr": "10 8 * * *",
            "count": 2,
            "timezone": "Asia/Shanghai",
        }))
        .unwrap();
        assert_eq!(response["valid"], true);
        assert_eq!(response["nextRuns"].as_array().unwrap().len(), 2);
        assert!(response["error"].is_null());
    }

    #[test]
    fn empty_bodies_accept_null_or_empty_object_only() {
        assert!(require_empty_body(&Value::Null).is_ok());
        assert!(require_empty_body(&json!({})).is_ok());
        for body in [
            json!([]),
            json!({ "force": true }),
            json!({ "id": null }),
            json!("x"),
            json!(true),
        ] {
            let error = require_empty_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn script_raw_body_requires_only_raw_script() {
        assert_eq!(
            parse_raw_script_body(&json!({ "rawScript": " /* demo */ " })).unwrap(),
            " /* demo */ "
        );
        for body in [
            json!([]),
            json!({}),
            json!({ "rawScript": "" }),
            json!({ "rawScript": "   " }),
            json!({ "rawScript": 1 }),
            json!({ "rawScript": "x", "extra": true }),
        ] {
            let error = parse_raw_script_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn script_patch_accepts_enabled_and_notify_allowed_only() {
        let request = parse_script_patch(&json!({
            "enabled": false,
            "notifyAllowed": true,
        }))
        .unwrap();
        assert_eq!(request.enabled, Some(false));
        assert_eq!(request.notify_allowed, Some(true));

        let request = parse_script_patch(&json!({ "enabled": true })).unwrap();
        assert_eq!(request.enabled, Some(true));
        assert_eq!(request.notify_allowed, None);

        for body in [
            json!([]),
            json!({}),
            json!({ "extra": true }),
            json!({ "enabled": "yes" }),
            json!({ "enabled": null }),
            json!({ "notifyAllowed": 1 }),
        ] {
            let error = parse_script_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn script_preview_requires_exactly_one_script_source() {
        let request = parse_script_preview(&json!({ "scriptId": " demo-script " })).unwrap();
        assert_eq!(request.script_id.as_deref(), Some("demo-script"));
        assert!(request.script.is_none());
        assert!(request.raw_script.is_none());

        let request = parse_script_preview(&json!({
            "script": {
                "id": " Demo-Script ",
                "name": " Demo script ",
                "defaultSchedule": { "kind": "interval", "minutes": 5 },
                "scriptBody": "const token = ctx.form.token;\nreturn token;"
            },
            "actionId": " refresh ",
            "values": { "account": "alice" },
            "storage": { "session": "abc" },
            "sourceTaskId": " task-1 "
        }))
        .unwrap();
        let script = request.script.as_ref().unwrap();
        assert_eq!(script.id, "demo-script");
        assert_eq!(script.name, "Demo script");
        assert_eq!(request.action_id.as_deref(), Some("refresh"));
        assert_eq!(request.source_task_id.as_deref(), Some("task-1"));
        assert_eq!(
            request.values.as_ref().unwrap().get("account").unwrap(),
            "alice"
        );
        assert_eq!(
            request
                .storage
                .as_ref()
                .unwrap()
                .get("session")
                .map(String::as_str),
            Some("abc")
        );

        let request = parse_script_preview(&json!({
            "rawScript": "/* @ai-toolbox-task-plugin { ... } */"
        }))
        .unwrap();
        assert_eq!(
            request.raw_script.as_deref(),
            Some("/* @ai-toolbox-task-plugin { ... } */")
        );

        for body in [
            json!([]),
            json!({}),
            json!({ "extra": true }),
            json!({ "scriptId": "demo-script", "rawScript": "/* ... */" }),
            json!({ "scriptId": "demo-script", "script": { "id": "demo", "name": "Demo" } }),
            json!({ "script": { "id": "demo", "name": "Demo" }, "rawScript": "/* ... */" }),
            json!({ "scriptId": "" }),
            json!({ "scriptId": 1 }),
            json!({ "script": 1 }),
            json!({ "script": { "id": "Bad ID", "name": "Demo" } }),
            json!({ "rawScript": "" }),
            json!({ "rawScript": 1 }),
            json!({ "scriptId": "demo", "actionId": 1 }),
            json!({ "scriptId": "demo", "values": [] }),
            json!({ "scriptId": "demo", "values": { "token": "***" } }),
            json!({ "scriptId": "demo", "storage": [] }),
            json!({ "scriptId": "demo", "storage": { "k": 1 } }),
            json!({ "scriptId": "demo", "sourceTaskId": "" }),
            json!({ "scriptId": "demo", "sourceTaskId": "   " }),
            json!({ "scriptId": "demo", "sourceTaskId": 1 }),
            json!({ "scriptId": "demo", "sourceTaskId": null }),
        ] {
            let error = parse_script_preview(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn script_payloads_keep_javascript_bodies_verbatim() {
        let mut script: TaskScriptRecord = serde_json::from_value(json!({
            "id": "demo-script",
            "name": "Demo script",
            "scriptBody": "const token = ctx.form.token;\nreturn token;",
            "fields": [{
                "key": "token",
                "label": "Token",
                "type": "password",
                "defaultValue": "must-be-dropped"
            }]
        }))
        .unwrap();
        validate_and_normalize_script(&mut script).unwrap();
        let value = serde_json::to_value(&script).unwrap();
        assert_eq!(
            value["scriptBody"],
            "const token = ctx.form.token;\nreturn token;"
        );
        assert!(value["fields"][0]["defaultValue"].is_null());
        assert_eq!(value["fields"][0]["secret"], true);
    }

    #[test]
    fn script_ids_must_not_be_blank() {
        assert_eq!(require_script_id("  ").unwrap_err().status, 404);
        assert_eq!(require_script_id(" demo-script ").unwrap(), "demo-script");
    }

    #[test]
    fn notify_patch_accepts_desktop_and_channel_updates() {
        let patch = parse_notify_settings_patch(&json!({
            "desktop": { "enabled": false },
            "channels": [{
                "id": "wecom-1",
                "kind": "wecom",
                "name": "Ops",
                "enabled": true,
                "messageFormat": "text",
                "stripMarkdown": false,
                "url": "https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=abc",
                "secret": "wecom-secret",
                "clearSecret": false,
                "headers": { "Authorization": "Bearer demo" },
                "clearHeaders": false,
                "botToken": "123:abc",
                "clearBotToken": false,
                "chatId": "42",
                "apiBase": "https://api.telegram.org",
                "serverUrl": "https://api.day.app",
                "deviceKey": "bark-key",
                "clearDeviceKey": false,
                "group": "AI Toolbox",
                "sound": "bell"
            }]
        }))
        .unwrap();
        assert_eq!(patch.desktop.as_ref().unwrap().enabled, Some(false));
        let channels = patch.channels.unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].kind, TaskNotifyChannelKind::Wecom);
        assert_eq!(
            channels[0].message_format,
            Some(TaskNotifyMessageFormat::Text)
        );
        assert_eq!(channels[0].strip_markdown, Some(false));
        assert_eq!(channels[0].secret.as_deref(), Some("wecom-secret"));
        assert_eq!(
            channels[0]
                .headers
                .as_ref()
                .unwrap()
                .get("Authorization")
                .map(String::as_str),
            Some("Bearer demo")
        );
        assert_eq!(channels[0].bot_token.as_deref(), Some("123:abc"));
        assert_eq!(channels[0].device_key.as_deref(), Some("bark-key"));

        // Null optional fields and an empty channel list stay valid.
        let patch = parse_notify_settings_patch(&json!({
            "desktop": { "enabled": null },
            "channels": []
        }))
        .unwrap();
        assert_eq!(patch.desktop.as_ref().unwrap().enabled, None);
        assert!(patch.channels.unwrap().is_empty());

        let patch = parse_notify_settings_patch(&json!({
            "channels": [{ "kind": "webhook", "headers": null, "secret": null }]
        }))
        .unwrap();
        assert!(patch.channels.unwrap()[0].headers.is_none());
    }

    #[test]
    fn notify_patch_rejects_unknown_empty_and_redacted_values() {
        let too_many: Vec<Value> = (0..=MAX_NOTIFY_CHANNELS)
            .map(|_| json!({ "kind": "webhook" }))
            .collect();
        let cases = [
            json!([]),
            json!({}),
            json!({ "extra": true }),
            json!({ "desktop": [] }),
            json!({ "desktop": { "extra": true } }),
            json!({ "desktop": { "enabled": "yes" } }),
            json!({ "channels": "x" }),
            json!({ "channels": [1] }),
            json!({ "channels": [{ "extra": true }] }),
            json!({ "channels": [{ "kind": "unknown" }] }),
            json!({ "channels": [{ "kind": "wecom", "secret": "***" }] }),
            json!({ "channels": [{ "kind": "telegram", "botToken": "***" }] }),
            json!({ "channels": [{ "kind": "bark", "deviceKey": "***" }] }),
            json!({ "channels": [{ "kind": "webhook", "url": "https://hooks.example.com/?key=***" }] }),
            json!({ "channels": [{ "kind": "telegram", "apiBase": "https://***@api.telegram.org" }] }),
            json!({ "channels": [{ "kind": "bark", "serverUrl": "https://***@api.day.app" }] }),
            json!({ "channels": [{ "kind": "webhook", "headers": { "Authorization": "***" } }] }),
            json!({ "channels": [{ "kind": "webhook", "secret": 1 }] }),
            json!({ "channels": [{ "kind": "wecom", "messageFormat": "html" }] }),
            json!({ "channels": [{ "kind": "wecom", "messageFormat": "MARKDOWN" }] }),
            json!({ "channels": [{ "kind": "wecom", "messageFormat": 1 }] }),
            json!({ "channels": [{ "kind": "wecom", "stripMarkdown": "yes" }] }),
            json!({ "channels": [{ "kind": "wecom", "stripMarkdown": 1 }] }),
            json!({ "channels": [{ "kind": "webhook", "headers": { "X-Test": 1 } }] }),
            json!({ "channels": [{ "kind": "webhook", "headers": [] }] }),
            json!({ "channels": too_many }),
        ];
        for body in cases {
            let error = parse_notify_settings_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn notify_test_parses_and_normalizes_channel() {
        let request = parse_notify_test(&json!({
            "channel": " WeCom ",
            "channelId": " wecom-1 ",
            "draftPatch": {
                "channels": [{ "id": "wecom-1", "kind": "wecom", "secret": "fresh" }]
            }
        }))
        .unwrap();
        assert_eq!(request.channel, "wecom");
        assert_eq!(request.channel_id.as_deref(), Some("wecom-1"));
        assert!(request.draft_patch.is_some());

        let request = parse_notify_test(&json!({ "channel": "desktop" })).unwrap();
        assert_eq!(request.channel, "desktop");
        assert!(request.channel_id.is_none());
        assert!(request.draft_patch.is_none());

        let request =
            parse_notify_test(&json!({ "channel": "webhook", "channelId": "   " })).unwrap();
        assert!(request.channel_id.is_none());

        for channel in NOTIFY_TEST_CHANNELS {
            let request = parse_notify_test(&json!({ "channel": channel })).unwrap();
            assert_eq!(request.channel, channel);
        }

        for body in [
            json!([]),
            json!({}),
            json!({ "channel": "" }),
            json!({ "channel": "  " }),
            json!({ "channel": "sms" }),
            json!({ "channel": 1 }),
            json!({ "channel": "desktop", "extra": true }),
            json!({ "channel": "desktop", "channelId": 1 }),
            json!({ "channel": "webhook", "draftPatch": {} }),
            json!({ "channel": "webhook", "draftPatch": [] }),
            json!({ "channel": "webhook", "draftPatch": { "channels": [{ "secret": "***" }] } }),
        ] {
            let error = parse_notify_test(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn notify_view_redacts_to_presence_flags() {
        let view = TaskNotifySettingsView {
            desktop: TaskNotifyDesktopView { enabled: true },
            channels: vec![TaskNotifyChannelView {
                id: "ch-1".to_string(),
                kind: TaskNotifyChannelKind::Webhook,
                name: "Hooks".to_string(),
                enabled: true,
                message_format: TaskNotifyMessageFormat::Markdown,
                strip_markdown: true,
                url: "https://hooks.example.com/x".to_string(),
                has_secret: true,
                has_headers: true,
                header_names: vec!["Authorization".to_string()],
                chat_id: String::new(),
                api_base: DEFAULT_TELEGRAM_API_BASE.to_string(),
                has_bot_token: true,
                server_url: DEFAULT_BARK_SERVER_URL.to_string(),
                group: String::new(),
                sound: String::new(),
                has_device_key: true,
            }],
        };
        let value = redacted(serde_json::to_value(view).unwrap());
        let channel = &value["channels"][0];
        assert_eq!(channel["hasSecret"], true);
        assert_eq!(channel["hasHeaders"], true);
        assert_eq!(channel["hasBotToken"], true);
        assert_eq!(channel["hasDeviceKey"], true);
        assert_eq!(channel["headerNames"], json!(["Authorization"]));
    }

    #[test]
    fn task_view_redacts_values_but_keeps_saved_secret_flags() {
        let view = ScheduledTaskView {
            id: "task-1".to_string(),
            source: TaskSource::Script,
            runner: TaskRunner::Sandbox,
            plugin_id: None,
            plugin_task_id: None,
            script_id: Some("demo-script".to_string()),
            entry: None,
            tab_id: None,
            name: "Demo".to_string(),
            description: String::new(),
            schedule: TaskSchedule::Interval { minutes: 5 },
            timeout_secs: 30,
            enabled: true,
            notify_allowed: true,
            notify_on_failure: true,
            max_retries: 0,
            retry_delay_minutes: DEFAULT_RETRY_DELAY_MINUTES,
            consecutive_failures: 0,
            jitter_minutes: 0,
            domains: Vec::new(),
            values: BTreeMap::from([
                ("cookie".to_string(), json!("session=abc123")),
                ("account".to_string(), json!("alice")),
            ]),
            saved_secrets: BTreeMap::from([
                ("cookie".to_string(), true),
                ("token".to_string(), true),
            ]),
            status_summary: BTreeMap::new(),
            last_run_at: None,
            next_run_at: None,
            last_status: None,
            last_duration_ms: None,
            last_message: None,
            last_error: None,
            created_at: 1,
            updated_at: 2,
        };
        let value = redacted(serde_json::to_value(view).unwrap());
        assert_eq!(
            value["savedSecrets"],
            json!({ "cookie": true, "token": true })
        );
        assert_eq!(value["values"]["cookie"], "***");
        assert_eq!(value["values"]["account"], "alice");
        assert_eq!(value["jitterMinutes"], 0);
        assert!(value.get("nextNominalAt").is_none());
        assert!(!value.to_string().contains("session=abc123"));
    }

    #[test]
    fn jitter_minutes_accept_bounds_and_reject_invalid_values() {
        for minutes in [0u32, 10, 60] {
            let patch = parse_task_patch(&json!({ "jitterMinutes": minutes })).unwrap();
            assert_eq!(patch.jitter_minutes, Some(minutes));
        }
        for body in [
            json!({ "jitterMinutes": 61 }),
            json!({ "jitterMinutes": -1 }),
            json!({ "jitterMinutes": "10" }),
            json!({ "jitterMinutes": 1.5 }),
            json!({ "jitterMinutes": null }),
        ] {
            let error = parse_task_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        for minutes in [0u32, 10, 60] {
            let request = parse_task_create(&json!({
                "scriptId": "demo-script",
                "name": "Task",
                "jitterMinutes": minutes,
            }))
            .unwrap();
            assert_eq!(request.jitter_minutes, Some(minutes));
        }
        for value in [json!(61), json!(-1), json!("10"), json!(1.5), json!(null)] {
            let body = json!({
                "scriptId": "demo-script",
                "name": "Task",
                "jitterMinutes": value,
            });
            let error = parse_task_create(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }

        let script = sample_script_record();
        let request = parse_task_create(&json!({
            "scriptId": "demo-script",
            "name": "Task",
            "jitterMinutes": 10,
        }))
        .unwrap();
        assert_eq!(build_script_task_input(request, &script).jitter_minutes, 10);
        let request = parse_task_create(&json!({
            "scriptId": "demo-script",
            "name": "Task",
        }))
        .unwrap();
        assert_eq!(build_script_task_input(request, &script).jitter_minutes, 0);
    }

    #[test]
    fn runs_limit_defaults_and_is_bounded() {
        let mut query = HashMap::new();
        assert_eq!(parse_runs_limit(&query).unwrap(), DEFAULT_RUNS_LIMIT);

        query.insert("limit".to_string(), "5".to_string());
        assert_eq!(parse_runs_limit(&query).unwrap(), 5);
        query.insert("limit".to_string(), "200".to_string());
        assert_eq!(parse_runs_limit(&query).unwrap(), 200);

        for raw in ["0", "201", "-1", "abc", ""] {
            query.insert("limit".to_string(), raw.to_string());
            assert!(parse_runs_limit(&query).is_err(), "{raw}");
        }
    }

    #[test]
    fn empty_task_ids_are_not_found() {
        assert_eq!(require_task_id("  ").unwrap_err().status, 404);
    }

    #[test]
    fn captcha_patch_accepts_full_and_minimal_updates() {
        let patch = parse_captcha_settings_patch(&json!({
            "enabled": true,
            "baseUrl": " https://cloudflare.pigeonw.com/ ",
            "apiKey": "test-key",
            "clearApiKey": false,
            "timeoutSecs": 120,
            "proxySelection": { "mode": "profile", "proxyId": " corp " }
        }))
        .unwrap();
        assert_eq!(patch.enabled, Some(true));
        assert_eq!(
            patch.base_url.as_deref(),
            Some(" https://cloudflare.pigeonw.com/ ")
        );
        assert_eq!(patch.api_key.as_deref(), Some("test-key"));
        assert_eq!(patch.clear_api_key, Some(false));
        assert_eq!(patch.timeout_secs, Some(120));
        assert_eq!(
            patch.proxy_selection,
            Some(ProxySelection::profile("corp"))
        );

        let patch = parse_captcha_settings_patch(&json!({ "enabled": false })).unwrap();
        assert_eq!(patch.enabled, Some(false));
        assert!(patch.base_url.is_none());
        assert!(patch.api_key.is_none());
        assert!(patch.proxy_selection.is_none());

        // A blank apiKey keeps the stored key; inherit clears the selection.
        let patch = parse_captcha_settings_patch(&json!({
            "apiKey": "",
            "proxySelection": { "mode": "inherit" },
            "timeoutSecs": 10
        }))
        .unwrap();
        assert_eq!(patch.api_key.as_deref(), Some(""));
        assert_eq!(
            patch.proxy_selection,
            Some(ProxySelection::inherit())
        );

        let patch = parse_captcha_settings_patch(&json!({
            "proxySelection": { "mode": "direct", "proxyId": null }
        }))
        .unwrap();
        assert_eq!(patch.proxy_selection, Some(ProxySelection::direct()));

        let patch = parse_captcha_settings_patch(&json!({
            "clearApiKey": true,
            "timeoutSecs": 180
        }))
        .unwrap();
        assert_eq!(patch.clear_api_key, Some(true));
        assert_eq!(patch.timeout_secs, Some(180));
    }

    #[test]
    fn captcha_patch_rejects_unknown_empty_mistyped_and_redacted_values() {
        let cases = [
            json!([]),
            json!("settings"),
            json!({}),
            json!({ "extra": true }),
            json!({ "enabled": "yes" }),
            json!({ "enabled": 1 }),
            json!({ "enabled": null }),
            json!({ "clearApiKey": "yes" }),
            json!({ "clearApiKey": null }),
            json!({ "baseUrl": 1 }),
            json!({ "baseUrl": null }),
            json!({ "baseUrl": "" }),
            json!({ "baseUrl": "   " }),
            json!({ "baseUrl": "ftp://example.com" }),
            json!({ "baseUrl": "https://" }),
            json!({ "baseUrl": "https://exa mple.com" }),
            json!({ "baseUrl": "https://example.com/***" }),
            json!({ "apiKey": 1 }),
            json!({ "apiKey": null }),
            json!({ "apiKey": "***" }),
            json!({ "apiKey": "sk-***" }),
            json!({ "proxy": "http://127.0.0.1:7890" }),
            json!({ "proxySelection": 1 }),
            json!({ "proxySelection": null }),
            json!({ "proxySelection": [] }),
            json!({ "proxySelection": {} }),
            json!({ "proxySelection": { "mode": "system" } }),
            json!({ "proxySelection": { "mode": "profile" } }),
            json!({ "proxySelection": { "mode": "profile", "proxyId": "" } }),
            json!({ "proxySelection": { "mode": "profile", "proxyId": "   " } }),
            json!({ "proxySelection": { "mode": "profile", "proxyId": 1 } }),
            json!({ "proxySelection": { "mode": "inherit", "proxyId": "corp" } }),
            json!({ "proxySelection": { "mode": "direct", "proxyId": "corp" } }),
            json!({ "proxySelection": { "mode": "bogus" } }),
            json!({ "proxySelection": { "mode": "profile", "proxyId": "corp", "extra": true } }),
            json!({ "timeoutSecs": 9 }),
            json!({ "timeoutSecs": 181 }),
            json!({ "timeoutSecs": -1 }),
            json!({ "timeoutSecs": "60" }),
            json!({ "timeoutSecs": 60.5 }),
            json!({ "timeoutSecs": null }),
        ];
        for body in cases {
            let error = parse_captcha_settings_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn captcha_test_accepts_optional_draft_patch() {
        let request = parse_captcha_test(&Value::Null).unwrap();
        assert!(request.draft_patch.is_none());
        let request = parse_captcha_test(&json!({})).unwrap();
        assert!(request.draft_patch.is_none());
        let request = parse_captcha_test(&json!({ "draftPatch": null })).unwrap();
        assert!(request.draft_patch.is_none());

        let request = parse_captcha_test(&json!({
            "draftPatch": { "baseUrl": "https://cloudflare.pigeonw.com", "apiKey": "test-key" }
        }))
        .unwrap();
        let patch = request.draft_patch.unwrap();
        assert_eq!(
            patch.base_url.as_deref(),
            Some("https://cloudflare.pigeonw.com")
        );
        assert_eq!(patch.api_key.as_deref(), Some("test-key"));

        for body in [
            json!([]),
            json!({ "extra": true }),
            json!({ "draftPatch": {} }),
            json!({ "draftPatch": [] }),
            json!({ "draftPatch": { "proxySelection": { "mode": "system" } } }),
            json!({ "draftPatch": { "timeoutSecs": 5 } }),
        ] {
            let error = parse_captcha_test(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn captcha_effective_key_rejects_enabling_without_a_key() {
        let without_key = TaskCaptchaSettingsView {
            enabled: false,
            base_url: "https://cloudflare.pigeonw.com".to_string(),
            has_api_key: false,
            timeout_secs: 60,
            proxy_selection: ProxySelection::inherit(),
        };
        let error = validate_captcha_effective_key(
            &without_key,
            &TaskCaptchaSettingsPatch {
                enabled: Some(true),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.status, 400);

        // Supplying a key (or keeping an existing one) allows enabling.
        validate_captcha_effective_key(
            &without_key,
            &TaskCaptchaSettingsPatch {
                enabled: Some(true),
                api_key: Some("test-key".to_string()),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .unwrap();
        // A blank apiKey keeps the stored state, so it cannot enable without one.
        assert!(validate_captcha_effective_key(
            &without_key,
            &TaskCaptchaSettingsPatch {
                enabled: Some(true),
                api_key: Some("   ".to_string()),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .is_err());

        let with_key = TaskCaptchaSettingsView {
            enabled: true,
            has_api_key: true,
            ..without_key.clone()
        };
        validate_captcha_effective_key(
            &with_key,
            &TaskCaptchaSettingsPatch {
                enabled: Some(true),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .unwrap();
        // clearApiKey wins over apiKey and cannot leave the feature enabled.
        assert!(validate_captcha_effective_key(
            &with_key,
            &TaskCaptchaSettingsPatch {
                enabled: Some(true),
                clear_api_key: Some(true),
                api_key: Some("test-key".to_string()),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .is_err());
        assert!(validate_captcha_effective_key(
            &with_key,
            &TaskCaptchaSettingsPatch {
                clear_api_key: Some(true),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .is_err());
        // Clearing the key while disabling is allowed.
        validate_captcha_effective_key(
            &with_key,
            &TaskCaptchaSettingsPatch {
                enabled: Some(false),
                clear_api_key: Some(true),
                ..TaskCaptchaSettingsPatch::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn captcha_service_origin_keeps_only_scheme_host_and_port() {
        assert_eq!(
            captcha_service_origin(
                "https://user:test-pass@cloudflare.pigeonw.com:8443/api/v1?token=test-key#frag"
            ),
            "https://cloudflare.pigeonw.com:8443"
        );
        assert_eq!(
            captcha_service_origin("https://cloudflare.pigeonw.com/api/v1?token=test-key"),
            "https://cloudflare.pigeonw.com"
        );
        assert_eq!(
            captcha_service_origin("  http://127.0.0.1:8080/path  "),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            captcha_service_origin("http://[::1]:8080/api"),
            "http://[::1]:8080"
        );
        assert_eq!(
            captcha_service_origin("http://[::1]/api"),
            "http://[::1]"
        );
        // Invalid or non-http(s) URLs collapse to the placeholder, never raw input.
        for raw in [
            "",
            "not a url",
            "cloudflare.pigeonw.com/api",
            "ftp://cloudflare.pigeonw.com/api",
        ] {
            assert_eq!(captcha_service_origin(raw), "configured service", "{raw}");
        }
    }

    #[test]
    fn captcha_approval_summaries_show_effective_origin_without_secrets() {
        let stored = TaskCaptchaSettingsView {
            enabled: false,
            base_url: "https://user:test-pass@cloudflare.pigeonw.com/api?token=test-key"
                .to_string(),
            has_api_key: false,
            timeout_secs: 60,
            proxy_selection: ProxySelection::inherit(),
        };

        // No baseUrl patch: the stored service origin is shown.
        let keep_summary = captcha_save_approval_summary(
            &stored,
            &TaskCaptchaSettingsPatch {
                enabled: Some(false),
                ..TaskCaptchaSettingsPatch::default()
            },
        );
        assert_eq!(
            keep_summary,
            "Update CF auto-solve settings (service: https://cloudflare.pigeonw.com)"
        );

        // A baseUrl patch replaces the stored URL; only its origin is shown.
        let patch = TaskCaptchaSettingsPatch {
            base_url: Some(
                "https://new:test-pass@captcha.example.com:9443/v2/balance?token=test-key"
                    .to_string(),
            ),
            api_key: Some("test-key".to_string()),
            ..TaskCaptchaSettingsPatch::default()
        };
        let save_summary = captcha_save_approval_summary(&stored, &patch);
        assert_eq!(
            save_summary,
            "Update CF auto-solve settings (service: https://captcha.example.com:9443)"
        );
        for secret in ["test-pass", "test-key", "/v2", "token", "user"] {
            assert!(!save_summary.contains(secret), "{secret}");
        }

        let test_summary = captcha_test_approval_summary(&stored, Some(&patch));
        assert_eq!(
            test_summary,
            "Test CF auto-solve connection (service: https://captcha.example.com:9443)"
        );
        for secret in ["test-pass", "test-key", "/v2", "token", "user"] {
            assert!(!test_summary.contains(secret), "{secret}");
        }

        // No draft or no baseUrl in the draft: falls back to the stored origin.
        assert_eq!(
            captcha_test_approval_summary(&stored, None),
            "Test CF auto-solve connection (service: https://cloudflare.pigeonw.com)"
        );
        assert_eq!(
            captcha_test_approval_summary(
                &stored,
                Some(&TaskCaptchaSettingsPatch::default())
            ),
            "Test CF auto-solve connection (service: https://cloudflare.pigeonw.com)"
        );

        // An unparseable effective URL uses the placeholder.
        let invalid = TaskCaptchaSettingsView {
            base_url: "not a url".to_string(),
            ..stored
        };
        assert_eq!(
            captcha_save_approval_summary(&invalid, &TaskCaptchaSettingsPatch::default()),
            "Update CF auto-solve settings (service: configured service)"
        );
        assert_eq!(
            captcha_test_approval_summary(&invalid, None),
            "Test CF auto-solve connection (service: configured service)"
        );
    }

    #[test]
    fn captcha_view_and_test_response_keep_presence_flags_without_secrets() {
        let view = TaskCaptchaSettingsView {
            enabled: true,
            base_url: "https://cloudflare.pigeonw.com".to_string(),
            has_api_key: true,
            timeout_secs: 60,
            proxy_selection: ProxySelection::profile("corp"),
        };
        let value = redacted(serde_json::to_value(view).unwrap());
        assert_eq!(value["enabled"], true);
        assert_eq!(value["baseUrl"], "https://cloudflare.pigeonw.com");
        assert_eq!(value["hasApiKey"], true);
        assert_eq!(value["timeoutSecs"], 60);
        assert_eq!(value["proxySelection"]["mode"], "profile");
        assert_eq!(value["proxySelection"]["proxyId"], "corp");
        assert!(value.get("proxy").is_none());
        assert!(value.get("apiKey").is_none());

        let result = crate::plugins::tasks::types::TaskCaptchaTestResponse {
            ok: false,
            error_code: Some("ERROR_ZERO_BALANCE".to_string()),
            message: Some("captcha account balance is insufficient".to_string()),
            balance: None,
        };
        let value = redacted(serde_json::to_value(result).unwrap());
        assert_eq!(value["ok"], false);
        assert_eq!(value["errorCode"], "ERROR_ZERO_BALANCE");
        assert!(value["balance"].is_null());
    }
}
