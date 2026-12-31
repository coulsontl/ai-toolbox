//! Tauri commands and plugin-page Bridge entry points for scheduled tasks.
//!
//! Every mutation emits `plugin-tasks-changed` so the desktop task page and
//! plugin pages stay in sync. Bridge calls never trust the page: each one
//! re-reads the plugin, checks it is enabled and holds `tasks:read` (or
//! `tasks:manage` for writes), and confirms the target task belongs to that
//! plugin.
//!
//! Dynamic tasks are the only task kind a plugin page may create or delete.
//! `sandbox` entries must resolve inside the plugin package, `host` tasks need
//! a provider or async-hooks entry to run in Bun, and `event` tasks default to
//! the calling tab. Task domains never widen the plugin's `net.allowHosts`,
//! and notifications require the plugin's `tasks:notify` permission.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use crate::host::{AppHandle, Emitter, State};

use crate::db::SqliteDbState;
use crate::http_client::ProxyMode;
use crate::plugins::installer;
use crate::plugins::store as plugin_store;
use crate::plugins::types::InstalledPluginRecord;
use crate::plugins::PluginManagerState;

use super::browser::{self, TaskBrowserStatusView};
use super::captcha;
use super::cron;
use super::event_runner;
use super::notify;
use super::runs;
use super::sandbox::{self, SandboxCaptchaContext, SandboxInput, SandboxNotifyContext};
use super::scheduler;
use super::store;
use super::types::{
    normalize_domain, ScheduledTaskPatchInput, ScheduledTaskRecord, ScheduledTaskUpsertInput,
    ScheduledTaskView, TaskCaptchaServicePatch, TaskCaptchaSettingsPatch,
    TaskCaptchaSettingsView, TaskCaptchaTestResponse, TaskExecutionOutcome, TaskFieldDef,
    TaskNotifySettingsPatch, TaskNotifySettingsView, TaskRunRecord, TaskRunner, TaskSchedule,
    TaskScriptRecord, TaskSource,
};

/// How many dynamic tasks one plugin page may own at once.
pub const MAX_DYNAMIC_TASKS_PER_PLUGIN: usize = 32;

const TASKS_READ_PERMISSION: &str = "tasks:read";
const TASKS_MANAGE_PERMISSION: &str = "tasks:manage";
const TASKS_NOTIFY_PERMISSION: &str = "tasks:notify";
const NET_FETCH_PERMISSION: &str = "net:fetch";

fn emit_tasks_changed(app: &AppHandle, payload: Value) {
    let _ = app.emit("plugin-tasks-changed", payload);
}

fn task_change_payload(view: &ScheduledTaskView, change: &str) -> Value {
    json!({
        "taskId": view.id,
        "pluginId": view.plugin_id,
        "status": view.last_status,
        "change": change,
    })
}

/// Reflect the scheduler's in-memory run state in a task view.
fn overlay_running(manager: &PluginManagerState, view: &mut ScheduledTaskView) {
    if manager.tasks().is_running(&view.id) {
        view.last_status = Some("running".to_string());
    }
}

// ---- Task scripts -----------------------------------------------------------

/// Every local or imported cron/delay task script.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_list(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<TaskScriptRecord>, String> {
    store::list_scripts(manager.db())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_get(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<Option<TaskScriptRecord>, String> {
    store::get_script(manager.db(), &id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_save(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    script: TaskScriptRecord,
) -> Result<TaskScriptRecord, String> {
    let saved = store::upsert_script(manager.db(), script)?;
    emit_tasks_changed(
        &app,
        json!({ "scriptId": saved.id, "change": "script-saved" }),
    );
    Ok(saved)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_patch(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
    enabled: Option<bool>,
    notify_allowed: Option<bool>,
) -> Result<TaskScriptRecord, String> {
    let saved = store::patch_script(manager.db(), &id, enabled, notify_allowed)?;
    emit_tasks_changed(
        &app,
        json!({ "scriptId": saved.id, "change": "script-patched" }),
    );
    Ok(saved)
}

/// Delete a script after stopping every task created from it.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_delete(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<(), String> {
    for task in store::list_task_records(manager.db())? {
        if task.source == TaskSource::Script && task.script_id.as_deref() == Some(id.as_str()) {
            let _ = manager.tasks().stop_task(&task.id);
        }
    }
    if !store::delete_script(manager.db(), manager.paths(), &id)? {
        return Err(format!("Task script '{id}' was not found"));
    }
    emit_tasks_changed(&app, json!({ "scriptId": id, "change": "script-deleted" }));
    Ok(())
}

/// Parse a shareable single-file script without saving it.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_parse(raw_script: String) -> Result<TaskScriptParseResponse, String> {
    let script = super::types::parse_single_file(&raw_script)?;
    Ok(TaskScriptParseResponse { script, raw_script })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_export(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<TaskScriptExportResponse, String> {
    let script = store::get_script(manager.db(), &id)?
        .ok_or_else(|| format!("Task script '{id}' was not found"))?;
    Ok(TaskScriptExportResponse {
        filename: format!("{}.task.js", script.id),
        content: super::types::serialize_single_file(&script),
    })
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_scripts_import(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    raw_script: String,
) -> Result<TaskScriptRecord, String> {
    let script = super::types::parse_single_file(&raw_script)?;
    let saved = store::upsert_script(manager.db(), script)?;
    emit_tasks_changed(
        &app,
        json!({ "scriptId": saved.id, "change": "script-imported" }),
    );
    Ok(saved)
}

/// Merge preview form values: script defaults, then the source task's saved
/// values and decrypted secrets, then explicit request values. An empty or
/// null request value never clears a secret inherited from the source task.
fn merge_preview_form_values(
    fields: &[TaskFieldDef],
    source_values: Option<&BTreeMap<String, Value>>,
    source_secrets: Option<&BTreeMap<String, String>>,
    incoming_values: Option<BTreeMap<String, Value>>,
) -> BTreeMap<String, Value> {
    let mut form_values = BTreeMap::new();
    for field in fields {
        if let Some(default_value) = &field.default_value {
            form_values.insert(field.key.clone(), default_value.clone());
        }
    }
    if let Some(source_values) = source_values {
        for (key, value) in source_values {
            form_values.insert(key.clone(), value.clone());
        }
    }
    if let Some(source_secrets) = source_secrets {
        for (key, value) in source_secrets {
            form_values.insert(key.clone(), Value::String(value.clone()));
        }
    }
    if let Some(incoming_values) = incoming_values {
        for (key, value) in incoming_values {
            let is_empty_override = value.is_null() || value.as_str() == Some("");
            let inherited_secret = source_secrets.is_some_and(|secrets| secrets.contains_key(&key))
                && fields.iter().any(|field| field.secret && field.key == key);
            if is_empty_override && inherited_secret {
                continue;
            }
            form_values.insert(key, value);
        }
    }
    form_values
}

/// Run a script once in preview mode: no persistence, no real notifications.
///
/// `source_task_id` lets the preview reuse the saved values and decrypted
/// secrets of an existing scheduled task instance for this run only. The
/// decrypted values stay in process memory and are never returned or logged.
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_task_scripts_preview(
    manager: State<'_, PluginManagerState>,
    script: TaskScriptRecord,
    action_id: Option<String>,
    values: Option<BTreeMap<String, Value>>,
    storage: Option<BTreeMap<String, String>>,
    source_task_id: Option<String>,
) -> Result<TaskPreviewResponse, String> {
    let manager = manager.inner().clone();
    let source_task_id = source_task_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());
    let (source_values, source_secrets, source_proxy_selection) = match &source_task_id {
        Some(source_id) => {
            let record = store::get_task_record(manager.db(), source_id)?
                .ok_or_else(|| format!("Scheduled task '{source_id}' was not found"))?;
            let secrets = store::decrypt_task_secrets(manager.paths(), &record)?;
            (
                Some(record.values),
                Some(secrets),
                record.proxy_selection.clone(),
            )
        }
        None => (None, None, None),
    };
    let form_values = merge_preview_form_values(
        &script.fields,
        source_values.as_ref(),
        source_secrets.as_ref(),
        values,
    );
    let settings = store::get_notify_settings_record(manager.db()).unwrap_or_default();
    let captcha_settings = store::get_captcha_settings_record(manager.db()).unwrap_or_default();
    let client = manager.http_client().await.ok();
    let follow_app_proxy = match plugin_store::get_plugin_settings(manager.db()) {
        Ok(settings) => settings.follow_app_proxy,
        Err(error) => {
            log::warn!("Failed to read plugin settings for script preview proxy: {error}");
            true
        }
    };
    let (proxy_mode, proxy_url) = match scheduler::resolve_task_proxy(
        manager.db(),
        follow_app_proxy,
        source_proxy_selection.as_ref(),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(error) => {
            log::warn!("Script preview proxy resolution failed, falling back to direct: {error}");
            (ProxyMode::Direct, String::new())
        }
    };
    let captcha_enabled_for_preview = script.declares_captcha && captcha_settings.enabled;
    let (captcha_client, captcha_gateway_addrs) = if captcha_enabled_for_preview {
        let captcha_timeout_secs =
            u64::from(captcha::max_captcha_timeout_secs(&captcha_settings)) + 5;
        match captcha::build_captcha_http_client(
            manager.db(),
            captcha_settings.proxy_selection.as_ref(),
            captcha_timeout_secs,
        )
        .await
        {
            Ok((client, gateway_addrs)) => (Some(client), gateway_addrs),
            Err(error) => {
                // Preview never calls the solver, so a broken captcha proxy
                // must not block previewing the script.
                log::warn!(
                    "Failed to build the CF auto-solve HTTP client for script preview, continuing without captcha: {error}"
                );
                (None, Vec::new())
            }
        }
    } else {
        (None, Vec::new())
    };
    let captcha_proxy_url = if captcha_enabled_for_preview {
        scheduler::captcha_proxy_from_resolved(proxy_mode, &proxy_url)
    } else {
        None
    };
    let outcome = sandbox::preview_script(SandboxInput {
        task_id: script.id.clone(),
        task_name: script.name.clone(),
        plugin_id: None,
        trigger: "preview".to_string(),
        action_id,
        form_values,
        initial_storage: storage.unwrap_or_default(),
        domains: script.domains.clone(),
        declares_notify: script.declares_notify,
        declares_channels_quota_write: false,
        declares_captcha: script.declares_captcha,
        manager: None,
        notify_allowed: script.notify_allowed,
        proxy_mode,
        proxy_url,
        timeout_secs: script.default_timeout_secs,
        preview_mode: true,
        script_body: script.script_body,
        notify: SandboxNotifyContext {
            app: None,
            client: client.clone(),
            paths: Some(manager.paths().clone()),
            settings: Some(settings),
        },
        captcha: SandboxCaptchaContext {
            client: captcha_client,
            paths: Some(manager.paths().clone()),
            settings: Some(captcha_settings),
            proxy_url: captcha_proxy_url,
            gateway_addrs: captcha_gateway_addrs,
            task_deadline: None,
        },
        browser_session: None,
        abort: Default::default(),
        abort_notify: Default::default(),
    })
    .await;
    let storage = outcome.new_storage.clone();
    Ok(TaskPreviewResponse { outcome, storage })
}

// ---- Scheduled task instances ----------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_list(
    manager: State<'_, PluginManagerState>,
) -> Result<Vec<ScheduledTaskView>, String> {
    let mut views = store::list_tasks(manager.db(), manager.paths())?;
    for view in &mut views {
        overlay_running(manager.inner(), view);
    }
    Ok(views)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_get(
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<Option<ScheduledTaskView>, String> {
    let mut view = store::get_task_view(manager.db(), manager.paths(), &id)?;
    if let Some(view) = &mut view {
        overlay_running(manager.inner(), view);
    }
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_save(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: ScheduledTaskUpsertInput,
) -> Result<ScheduledTaskView, String> {
    let mut view = store::save_task(manager.db(), manager.paths(), input)?;
    overlay_running(manager.inner(), &mut view);
    emit_tasks_changed(&app, task_change_payload(&view, "saved"));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_patch(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
    patch: ScheduledTaskPatchInput,
) -> Result<ScheduledTaskView, String> {
    let mut view = store::patch_task(manager.db(), manager.paths(), &id, patch)?;
    overlay_running(manager.inner(), &mut view);
    emit_tasks_changed(&app, task_change_payload(&view, "patched"));
    Ok(view)
}

/// Reveal one saved secret value for a single task, on demand.
///
/// Desktop / panel RPC only — never exposed through the Control API or the
/// `aitoolbox` CLI, which only ever see `savedSecrets: { key: true }`.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_reveal_secret(
    manager: State<'_, PluginManagerState>,
    id: String,
    key: String,
) -> Result<Option<String>, String> {
    store::reveal_task_secret(manager.db(), manager.paths(), &id, &key)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_delete(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<(), String> {
    let manager = manager.inner().clone();
    let _ = manager.tasks().stop_task(&id);
    // A synchronous Tauri command runs on the main thread that also pumps the
    // webview event loop, so the native close cannot be awaited here. Disable
    // auto-sync first, delete the record, then let the async runtime tear the
    // window down and remove its profile once WebView2 releases the files.
    browser::prepare_delete(&id);
    let delete_result =
        store::delete_task_without_browser_profile(manager.db(), manager.paths(), &id);
    let cleanup_app = app.clone();
    let cleanup_manager = manager.clone();
    let cleanup_task_id = id.clone();
    crate::host::async_runtime::spawn(async move {
        browser::cleanup_after_delete(&cleanup_app, &cleanup_manager, cleanup_task_id).await;
    });
    if !delete_result? {
        return Err(format!("Scheduled task '{id}' was not found"));
    }
    emit_tasks_changed(&app, json!({ "taskId": id, "change": "deleted" }));
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_duplicate(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<ScheduledTaskView, String> {
    let view = store::duplicate_task(manager.db(), manager.paths(), &id)?;
    emit_tasks_changed(&app, task_change_payload(&view, "duplicated"));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_run(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<TaskRunResponse, String> {
    let manager = manager.inner().clone();
    run_task_internal(&app, &manager, &id, "manual").await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_stop(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<(), String> {
    stop_task_internal(&app, manager.inner(), &id)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_action(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
    action_id: String,
    draft_values: Option<BTreeMap<String, Value>>,
) -> Result<TaskRunResponse, String> {
    let manager = manager.inner().clone();
    let outcome = scheduler::execute_task_action(
        manager.clone(),
        Some(&app),
        &id,
        &action_id,
        draft_values.unwrap_or_default(),
    )
    .await?;
    let mut task = task_view_for_emit(&manager, &id)?;
    overlay_running(&manager, &mut task);
    emit_tasks_changed(
        &app,
        json!({
            "taskId": task.id,
            "pluginId": task.plugin_id,
            "status": outcome.status,
            "change": "action",
        }),
    );
    Ok(TaskRunResponse { outcome, task })
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_browser_open(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    task_id: String,
    draft_base_url: Option<String>,
    entry_path: Option<String>,
    draft_values: Option<BTreeMap<String, Value>>,
    capture_mode: Option<String>,
) -> Result<TaskBrowserStatusView, String> {
    browser::open(
        &app,
        manager.inner(),
        task_id,
        draft_base_url,
        entry_path,
        draft_values,
        capture_mode,
    )
    .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_browser_capture(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    task_id: String,
    mode: Option<String>,
    close_window: Option<bool>,
    draft_values: Option<BTreeMap<String, Value>>,
) -> Result<TaskRunResponse, String> {
    browser::capture(
        &app,
        manager.inner(),
        task_id,
        mode,
        close_window,
        draft_values,
    )
    .await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_browser_close(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    task_id: String,
    auto_sync: Option<bool>,
) -> Result<(), String> {
    browser::close(&app, manager.inner(), task_id, auto_sync).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_browser_clear(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    task_id: String,
) -> Result<(), String> {
    browser::clear(&app, manager.inner(), task_id).await
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_tasks_browser_status(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    task_id: String,
) -> Result<TaskBrowserStatusView, String> {
    browser::status(&app, manager.inner(), task_id).await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_runs_list(
    manager: State<'_, PluginManagerState>,
    id: String,
    limit: Option<usize>,
) -> Result<Vec<TaskRunRecord>, String> {
    runs::list_runs(manager.paths(), &id, limit.unwrap_or(30))
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_runs_clear(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    id: String,
) -> Result<(), String> {
    runs::clear_runs(manager.paths(), &id)?;
    emit_tasks_changed(&app, json!({ "taskId": id, "change": "runs-cleared" }));
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_tasks_preview_cron(
    expr: String,
    count: Option<usize>,
    timezone: Option<String>,
) -> TaskCronPreviewResponse {
    let count = count.unwrap_or(5).clamp(1, 10);
    match cron::preview_next_runs(&expr, count, timezone.as_deref()) {
        Ok(next_runs) => TaskCronPreviewResponse {
            valid: true,
            next_runs,
            error: None,
        },
        Err(error) => TaskCronPreviewResponse {
            valid: false,
            next_runs: Vec::new(),
            error: Some(error),
        },
    }
}

// ---- Notification settings --------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_notify_get(
    manager: State<'_, PluginManagerState>,
) -> Result<TaskNotifySettingsView, String> {
    store::get_notify_settings_view(manager.db(), manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_notify_save(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    patch: TaskNotifySettingsPatch,
) -> Result<TaskNotifySettingsView, String> {
    let view = store::save_notify_settings(manager.db(), manager.paths(), patch)?;
    emit_tasks_changed(&app, json!({ "change": "notify-settings" }));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_task_notify_test(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    channel: String,
    channel_id: Option<String>,
    draft_patch: Option<TaskNotifySettingsPatch>,
) -> Result<TaskNotifyTestResponse, String> {
    let manager = manager.inner().clone();
    let original_channel = channel.clone();
    let stored = store::get_notify_settings_record(manager.db())?;
    let client = manager.http_client().await?;
    let patch = draft_patch.unwrap_or_default();
    match notify::test_channel(
        Some(&app),
        &client,
        manager.paths(),
        &stored,
        &channel,
        channel_id.as_deref(),
        &patch,
    )
    .await
    {
        Ok(name) => Ok(TaskNotifyTestResponse {
            channel: name,
            ok: true,
            message: Some("Test notification sent".to_string()),
        }),
        Err(error) => Ok(TaskNotifyTestResponse {
            channel: original_channel,
            ok: false,
            message: Some(error),
        }),
    }
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_task_notify_send(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    title: Option<String>,
    body: Option<String>,
    data: Option<Value>,
) -> Result<Value, String> {
    let manager = manager.inner().clone();
    let (title, body, data) = notify::validate_notification_payload(
        title.as_deref().unwrap_or(""),
        body.as_deref().unwrap_or(""),
        data.as_ref(),
    )?;
    let result =
        notify::send_direct_notification(Some(&app), &manager, "task", &title, &body, &data)
            .await?;
    serde_json::to_value(result)
        .map_err(|error| format!("Failed to serialize notification result: {error}"))
}

// ---- CF auto-solve settings -------------------------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_captcha_get(
    manager: State<'_, PluginManagerState>,
) -> Result<TaskCaptchaSettingsView, String> {
    store::get_captcha_settings_view(manager.db(), manager.paths())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_captcha_save(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    patch: TaskCaptchaSettingsPatch,
) -> Result<TaskCaptchaSettingsView, String> {
    let view = store::save_captcha_settings(manager.db(), manager.paths(), patch)?;
    emit_tasks_changed(&app, json!({ "change": "captcha-settings" }));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_task_captcha_test(
    manager: State<'_, PluginManagerState>,
    service_id: Option<String>,
    draft_patch: Option<TaskCaptchaSettingsPatch>,
) -> Result<TaskCaptchaTestResponse, String> {
    let manager = manager.inner().clone();
    let failure = |service_id: Option<String>,
                   error_code: Option<String>,
                   message: String| TaskCaptchaTestResponse {
        ok: false,
        probe_skipped: false,
        service_id,
        error_code,
        message: Some(message),
        balance: None,
    };
    let stored = match store::get_captcha_settings_record(manager.db()) {
        Ok(record) => record,
        Err(error) => return Ok(failure(service_id, None, error)),
    };
    let mut record = stored;
    if let Err(error) = store::apply_captcha_patch(
        manager.paths(),
        &mut record,
        &draft_patch.unwrap_or_default(),
    ) {
        return Ok(failure(service_id, None, error));
    }
    let requested_id = service_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    let target = match requested_id.as_deref() {
        Some(id) => record
            .services
            .iter()
            .find(|service| service.id == id)
            .cloned()
            .map(|service| (id.to_string(), service)),
        None => record
            .services
            .iter()
            .find(|service| service.enabled)
            .or_else(|| record.services.first())
            .map(|service| {
                let id = service.id.clone();
                (id, service.clone())
            }),
    };
    let Some((target_id, target)) = target else {
        let message = if requested_id.is_some() {
            "The selected CF auto-solve service was not found".to_string()
        } else {
            "No CF auto-solve service is configured".to_string()
        };
        return Ok(failure(requested_id, None, message));
    };
    let response_service_id = (!target_id.trim().is_empty()).then_some(target_id.clone());
    if let Err(error) = store::validate_captcha_service(&target) {
        return Ok(failure(response_service_id, None, error));
    }
    let timeout_secs = u64::from(target.timeout_secs.clamp(10, 180)) + 5;
    let (client, gateway_addrs) = match captcha::build_captcha_http_client(
        manager.db(),
        record.proxy_selection.as_ref(),
        timeout_secs,
    )
    .await
    {
        Ok(pair) => pair,
        Err(error) => return Ok(failure(response_service_id, None, error)),
    };
    let mut response = captcha::test_service(
        &client,
        &gateway_addrs,
        manager.paths(),
        &target,
        None,
    )
    .await;
    if response.service_id.as_deref().map(str::trim).unwrap_or("").is_empty() {
        response.service_id = response_service_id;
    }
    Ok(response)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_captcha_service_add(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    service: TaskCaptchaServicePatch,
) -> Result<TaskCaptchaSettingsView, String> {
    let view = store::add_captcha_service(manager.db(), manager.paths(), service)?;
    emit_tasks_changed(&app, json!({ "change": "captcha-settings" }));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_captcha_service_update(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    service_id: String,
    patch: TaskCaptchaServicePatch,
) -> Result<TaskCaptchaSettingsView, String> {
    let view =
        store::update_captcha_service(manager.db(), manager.paths(), &service_id, patch)?;
    emit_tasks_changed(&app, json!({ "change": "captcha-settings" }));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_captcha_service_delete(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    service_id: String,
) -> Result<TaskCaptchaSettingsView, String> {
    let view = store::delete_captcha_service(manager.db(), manager.paths(), &service_id)?;
    emit_tasks_changed(&app, json!({ "change": "captcha-settings" }));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_task_captcha_service_reorder(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    service_ids: Vec<String>,
) -> Result<TaskCaptchaSettingsView, String> {
    let view =
        store::reorder_captcha_services(manager.db(), manager.paths(), &service_ids)?;
    emit_tasks_changed(&app, json!({ "change": "captcha-settings" }));
    Ok(view)
}

// ---- Bridge: plugin pages and extension tabs ---------------------------------

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_list(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
) -> Result<Vec<ScheduledTaskView>, String> {
    let manager = manager.inner();
    require_bridge_plugin(manager.db(), &plugin_id, false)?;
    let mut views = store::list_tasks_for_plugin(manager.db(), manager.paths(), &plugin_id)?;
    for view in &mut views {
        overlay_running(manager, view);
    }
    Ok(views)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_get(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    task_id: String,
) -> Result<Option<ScheduledTaskView>, String> {
    let manager = manager.inner();
    require_bridge_plugin(manager.db(), &plugin_id, false)?;
    let Some(mut view) = store::get_task_view(manager.db(), manager.paths(), &task_id)? else {
        return Ok(None);
    };
    if view.plugin_id.as_deref() != Some(plugin_id.as_str()) {
        return Ok(None);
    }
    overlay_running(manager, &mut view);
    Ok(Some(view))
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_register(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    spec: BridgeTaskRegisterInput,
) -> Result<ScheduledTaskView, String> {
    let manager = manager.inner();
    let plugin = require_bridge_plugin(manager.db(), &plugin_id, true)?;

    let dynamic_count = store::list_task_records(manager.db())?
        .iter()
        .filter(|task| {
            task.source == TaskSource::Dynamic
                && task.plugin_id.as_deref() == Some(plugin_id.as_str())
        })
        .count();
    if dynamic_count >= MAX_DYNAMIC_TASKS_PER_PLUGIN {
        return Err(format!(
            "Plugin '{}' already owns {MAX_DYNAMIC_TASKS_PER_PLUGIN} dynamic tasks",
            plugin.display_name
        ));
    }

    let entry = validate_bridge_runner(manager, &plugin, spec.runner, spec.entry.as_deref())?;
    let domains = ensure_bridge_domains(&plugin, &spec.domains)?;
    let notify_allowed = match spec.notify_allowed {
        Some(true) if !plugin_allows_notify(&plugin) => {
            return Err(format!(
                "Plugin '{}' does not declare the '{TASKS_NOTIFY_PERMISSION}' permission",
                plugin.display_name
            ));
        }
        Some(value) => value,
        None => plugin_allows_notify(&plugin),
    };
    let plugin_task_id = match spec.plugin_task_id {
        Some(id) => {
            let id = id.trim().to_string();
            if !valid_task_slug(&id) {
                return Err("pluginTaskId must match ^[a-z0-9][a-z0-9_-]{0,39}$".to_string());
            }
            id
        }
        None => uuid::Uuid::new_v4().simple().to_string(),
    };
    let tab_id = spec
        .tab_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let schedule = cron::normalize_schedule(&spec.schedule)?;

    let input = ScheduledTaskUpsertInput {
        id: None,
        source: TaskSource::Dynamic,
        runner: spec.runner,
        plugin_id: Some(plugin.id.clone()),
        plugin_task_id: Some(plugin_task_id),
        script_id: None,
        entry,
        tab_id,
        name: spec.name,
        description: spec.description,
        schedule,
        timeout_secs: spec.timeout_secs.clamp(1, 300),
        enabled: spec.enabled,
        notify_allowed,
        notify_on_failure: true,
        max_retries: 0,
        retry_delay_minutes: super::types::DEFAULT_RETRY_DELAY_MINUTES,
        jitter_minutes: 0,
        proxy_selection: None,
        domains,
        values: spec.values,
        secrets: spec.secrets,
        clear_secrets: Vec::new(),
    };
    let view = store::save_task(manager.db(), manager.paths(), input)?;
    emit_tasks_changed(&app, task_change_payload(&view, "registered"));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_update(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    task_id: String,
    patch: ScheduledTaskPatchInput,
) -> Result<ScheduledTaskView, String> {
    let manager = manager.inner();
    let plugin = require_bridge_plugin(manager.db(), &plugin_id, true)?;
    require_owned_task(manager, &plugin_id, &task_id)?;
    if let Some(domains) = &patch.domains {
        ensure_bridge_domains(&plugin, domains)?;
    }
    if patch.notify_allowed == Some(true) && !plugin_allows_notify(&plugin) {
        return Err(format!(
            "Plugin '{}' does not declare the '{TASKS_NOTIFY_PERMISSION}' permission",
            plugin.display_name
        ));
    }
    let mut view = store::patch_task(manager.db(), manager.paths(), &task_id, patch)?;
    overlay_running(manager, &mut view);
    emit_tasks_changed(&app, task_change_payload(&view, "patched"));
    Ok(view)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_unregister(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    task_id: String,
) -> Result<(), String> {
    let manager = manager.inner();
    require_bridge_plugin(manager.db(), &plugin_id, true)?;
    let record = require_owned_task(manager, &plugin_id, &task_id)?;
    ensure_dynamic_task_removable(&record)?;
    let _ = manager.tasks().stop_task(&task_id);
    if !store::delete_task(manager.db(), manager.paths(), &task_id)? {
        return Err(format!("Scheduled task '{task_id}' was not found"));
    }
    emit_tasks_changed(
        &app,
        json!({ "taskId": task_id, "pluginId": plugin_id, "change": "unregistered" }),
    );
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub async fn plugins_bridge_tasks_run(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    task_id: String,
) -> Result<TaskRunResponse, String> {
    let manager = manager.inner().clone();
    require_bridge_plugin(manager.db(), &plugin_id, true)?;
    require_owned_task(&manager, &plugin_id, &task_id)?;
    run_task_internal(&app, &manager, &task_id, "manual").await
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_stop(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    task_id: String,
) -> Result<(), String> {
    let manager = manager.inner();
    require_bridge_plugin(manager.db(), &plugin_id, true)?;
    require_owned_task(manager, &plugin_id, &task_id)?;
    stop_task_internal(&app, manager, &task_id)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_runs(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    task_id: String,
    limit: Option<usize>,
) -> Result<Vec<TaskRunRecord>, String> {
    let manager = manager.inner();
    require_bridge_plugin(manager.db(), &plugin_id, false)?;
    require_owned_task(manager, &plugin_id, &task_id)?;
    runs::list_runs(manager.paths(), &task_id, limit.unwrap_or(30))
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_bridge_tasks_complete_event(
    manager: State<'_, PluginManagerState>,
    plugin_id: String,
    run_id: String,
    outcome: TaskExecutionOutcome,
) -> Result<(), String> {
    let manager = manager.inner();
    require_bridge_plugin(manager.db(), &plugin_id, false)?;
    event_runner::complete_event_run(&run_id, Some(&plugin_id), outcome)
}

// ---- Shared helpers ---------------------------------------------------------

fn task_view_for_emit(
    manager: &PluginManagerState,
    task_id: &str,
) -> Result<ScheduledTaskView, String> {
    store::get_task_view(manager.db(), manager.paths(), task_id)?
        .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))
}

async fn run_task_internal(
    app: &AppHandle,
    manager: &PluginManagerState,
    task_id: &str,
    trigger: &str,
) -> Result<TaskRunResponse, String> {
    let outcome =
        scheduler::execute_scheduled_task(manager.clone(), Some(app), task_id, trigger, None)
            .await?;
    let mut task = task_view_for_emit(manager, task_id)?;
    overlay_running(manager, &mut task);
    emit_tasks_changed(
        app,
        json!({
            "taskId": task.id,
            "pluginId": task.plugin_id,
            "status": outcome.status,
            "change": "run",
        }),
    );
    Ok(TaskRunResponse { outcome, task })
}

fn stop_task_internal(
    app: &AppHandle,
    manager: &PluginManagerState,
    task_id: &str,
) -> Result<(), String> {
    // A stop request is a desired state, not a strict operation: stopping an
    // idle task succeeds instead of turning a harmless click into an error.
    let view = task_view_for_emit(manager, task_id)?;
    if manager.tasks().is_running(task_id) {
        manager.tasks().stop_task(task_id)?;
    }
    emit_tasks_changed(
        app,
        json!({
            "taskId": view.id,
            "pluginId": view.plugin_id,
            "status": view.last_status,
            "change": "stop",
        }),
    );
    Ok(())
}

/// Re-read one plugin and require the permission a Bridge call needs.
///
/// `manage` is required for writes; read calls accept `tasks:read` or the
/// implied `tasks:manage`.
fn require_bridge_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
    manage: bool,
) -> Result<InstalledPluginRecord, String> {
    let plugin = plugin_store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !plugin.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    let allowed = if manage {
        plugin
            .permissions
            .iter()
            .any(|permission| permission == TASKS_MANAGE_PERMISSION)
    } else {
        plugin.permissions.iter().any(|permission| {
            permission == TASKS_READ_PERMISSION || permission == TASKS_MANAGE_PERMISSION
        })
    };
    if !allowed {
        let required = if manage {
            TASKS_MANAGE_PERMISSION
        } else {
            TASKS_READ_PERMISSION
        };
        return Err(format!(
            "Plugin '{}' does not declare the '{required}' permission",
            plugin.display_name
        ));
    }
    Ok(plugin)
}

/// Load one task and prove it belongs to the calling plugin. A task owned by
/// another plugin is reported as not found so ids cannot be probed.
fn require_owned_task(
    manager: &PluginManagerState,
    plugin_id: &str,
    task_id: &str,
) -> Result<ScheduledTaskRecord, String> {
    let record = store::get_task_record(manager.db(), task_id)?
        .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
    if record.plugin_id.as_deref() != Some(plugin_id) {
        return Err(format!(
            "Scheduled task '{task_id}' was not found for plugin '{plugin_id}'"
        ));
    }
    Ok(record)
}

fn ensure_dynamic_task_removable(record: &ScheduledTaskRecord) -> Result<(), String> {
    match record.source {
        TaskSource::Dynamic => Ok(()),
        TaskSource::Manifest => Err(format!(
            "Only dynamic tasks can be unregistered; manifest task '{}' is managed by package.json",
            record.id
        )),
        TaskSource::Script => Err(format!(
            "Only dynamic tasks can be unregistered; task '{}' is not a dynamic task",
            record.id
        )),
    }
}

fn valid_task_slug(id: &str) -> bool {
    let bytes = id.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 40
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn plugin_allows_notify(plugin: &InstalledPluginRecord) -> bool {
    plugin
        .permissions
        .iter()
        .any(|permission| permission == TASKS_NOTIFY_PERMISSION)
}

fn plugin_hosts(plugin: &InstalledPluginRecord) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in &plugin.net_allow_hosts {
        match normalize_domain(raw) {
            Ok(domain) => {
                if !hosts.contains(&domain) {
                    hosts.push(domain);
                }
            }
            Err(error) => log::warn!(
                "Plugin '{}' declares an invalid task network host: {error}",
                plugin.id
            ),
        }
    }
    hosts
}

/// Normalize a dynamic task's domains and prove they never widen the plugin's
/// own network allow-list. A plugin without `net:fetch` cannot ask for any
/// domain at all.
fn ensure_bridge_domains(
    plugin: &InstalledPluginRecord,
    raw_domains: &[String],
) -> Result<Vec<String>, String> {
    let mut domains = Vec::new();
    for raw in raw_domains {
        let domain = normalize_domain(raw)?;
        if !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    if domains.is_empty() {
        return Ok(domains);
    }
    if !plugin
        .permissions
        .iter()
        .any(|permission| permission == NET_FETCH_PERMISSION)
    {
        return Err(format!(
            "Plugin '{}' does not declare the '{NET_FETCH_PERMISSION}' permission",
            plugin.display_name
        ));
    }
    let hosts = plugin_hosts(plugin);
    for domain in &domains {
        let covered = if domain == "*" {
            hosts.iter().any(|entry| entry == "*")
        } else if let Some(suffix) = domain.strip_prefix("*.") {
            !suffix.is_empty() && hosts.iter().any(|entry| entry == "*" || entry == domain)
        } else {
            sandbox::host_matches_allow_list(&hosts, domain)
        };
        if !covered {
            return Err(format!(
                "Task domain '{domain}' is not allowed by plugin '{}' net.allowHosts",
                plugin.display_name
            ));
        }
    }
    Ok(domains)
}

/// Check one dynamic runner's host requirements and return the normalized
/// sandbox entry (if any).
fn validate_bridge_runner(
    manager: &PluginManagerState,
    plugin: &InstalledPluginRecord,
    runner: TaskRunner,
    entry: Option<&str>,
) -> Result<Option<String>, String> {
    match runner {
        TaskRunner::Sandbox => {
            let entry = entry
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    "Sandbox tasks require an entry script inside the plugin package".to_string()
                })?;
            let root = installer::plugin_target_path(manager.paths(), plugin);
            // Validates existence, size, extension and path escape.
            sandbox::read_manifest_script(&root, entry)?;
            Ok(Some(entry.to_string()))
        }
        TaskRunner::Host => {
            if !plugin.has_provider_entry && !plugin.contributions.has_hooks {
                return Err(format!(
                    "Plugin '{}' has no provider or gateway-hooks entry for host tasks",
                    plugin.display_name
                ));
            }
            Ok(None)
        }
        TaskRunner::Event => Ok(None),
    }
}

// ---- Command DTOs -----------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskScriptParseResponse {
    pub script: TaskScriptRecord,
    pub raw_script: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskScriptExportResponse {
    pub filename: String,
    pub content: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPreviewResponse {
    pub outcome: TaskExecutionOutcome,
    pub storage: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRunResponse {
    pub outcome: TaskExecutionOutcome,
    pub task: ScheduledTaskView,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCronPreviewResponse {
    pub valid: bool,
    pub next_runs: Vec<i64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNotifyTestResponse {
    pub channel: String,
    pub ok: bool,
    pub message: Option<String>,
}

/// One dynamic task a plugin page registers through the Bridge.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeTaskRegisterInput {
    #[serde(default)]
    pub plugin_task_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_bridge_runner")]
    pub runner: TaskRunner,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub tab_id: Option<String>,
    #[serde(default)]
    pub schedule: TaskSchedule,
    #[serde(default = "default_bridge_timeout_secs")]
    pub timeout_secs: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Omitted defaults to "the plugin declares `tasks:notify`".
    #[serde(default)]
    pub notify_allowed: Option<bool>,
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub values: BTreeMap<String, Value>,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

fn default_bridge_runner() -> TaskRunner {
    TaskRunner::Event
}

fn default_bridge_timeout_secs() -> u32 {
    super::types::DEFAULT_TIMEOUT_SECS
}

fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tasks::types::TaskSchedule;
    use crate::plugins::PluginManager;

    fn test_manager() -> (tempfile::TempDir, PluginManagerState) {
        let dir = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        let manager = PluginManager::new(db, dir.path().join("appdata"));
        (dir, manager)
    }

    fn install_plugin(
        manager: &PluginManagerState,
        permissions: Vec<&str>,
        hosts: Vec<&str>,
        has_provider_entry: bool,
        has_hooks: bool,
    ) {
        plugin_store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "demo".to_string(),
                spec: "demo".to_string(),
                package_name: "demo".to_string(),
                display_name: "Demo".to_string(),
                version: "1.0.0".to_string(),
                enabled: true,
                has_provider_entry,
                contributions: crate::plugins::types::PluginContributions {
                    has_hooks,
                    ..Default::default()
                },
                permissions: permissions.into_iter().map(str::to_string).collect(),
                net_allow_hosts: hosts.into_iter().map(str::to_string).collect(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn bridge_permissions_require_manage_for_writes_and_accept_it_for_reads() {
        let (_dir, manager) = test_manager();
        install_plugin(&manager, vec!["tasks:read"], Vec::new(), false, false);
        assert!(require_bridge_plugin(manager.db(), "demo", false).is_ok());
        assert!(require_bridge_plugin(manager.db(), "demo", true).is_err());

        install_plugin(&manager, vec!["tasks:manage"], Vec::new(), false, false);
        assert!(require_bridge_plugin(manager.db(), "demo", true).is_ok());
        assert!(require_bridge_plugin(manager.db(), "demo", false).is_ok());
    }

    #[test]
    fn bridge_rejects_a_disabled_or_missing_plugin() {
        let (_dir, manager) = test_manager();
        assert!(require_bridge_plugin(manager.db(), "demo", false).is_err());

        install_plugin(&manager, vec!["tasks:manage"], Vec::new(), false, false);
        let mut record = plugin_store::get_installed_plugin(manager.db(), "demo")
            .unwrap()
            .unwrap();
        record.enabled = false;
        plugin_store::upsert_installed_plugin(manager.db(), &record).unwrap();
        assert!(require_bridge_plugin(manager.db(), "demo", false).is_err());
    }

    #[test]
    fn task_domains_cannot_widen_the_plugin_allow_list() {
        let (_dir, manager) = test_manager();
        install_plugin(
            &manager,
            vec!["tasks:manage", "net:fetch"],
            vec!["api.example.com", "*.example.org"],
            false,
            false,
        );
        let plugin = plugin_store::get_installed_plugin(manager.db(), "demo")
            .unwrap()
            .unwrap();

        assert_eq!(
            ensure_bridge_domains(&plugin, &["api.example.com".to_string()]).unwrap(),
            vec!["api.example.com"]
        );
        assert_eq!(
            ensure_bridge_domains(&plugin, &["sub.example.org".to_string()]).unwrap(),
            vec!["sub.example.org"]
        );
        assert_eq!(
            ensure_bridge_domains(&plugin, &["*.example.org".to_string()]).unwrap(),
            vec!["*.example.org"]
        );
        assert!(ensure_bridge_domains(&plugin, &["evil.example.net".to_string()]).is_err());
        // A wildcard request cannot be narrowed from an exact host.
        assert!(ensure_bridge_domains(&plugin, &["*.api.example.com".to_string()]).is_err());
        assert!(ensure_bridge_domains(&plugin, &["*".to_string()]).is_err());
    }

    #[test]
    fn task_domains_require_the_net_fetch_permission() {
        let (_dir, manager) = test_manager();
        install_plugin(
            &manager,
            vec!["tasks:manage"],
            vec!["api.example.com"],
            false,
            false,
        );
        let plugin = plugin_store::get_installed_plugin(manager.db(), "demo")
            .unwrap()
            .unwrap();
        let error = ensure_bridge_domains(&plugin, &["api.example.com".to_string()]).unwrap_err();
        assert!(error.contains("net:fetch"), "{error}");
        // No domains at all never needs the permission.
        assert!(ensure_bridge_domains(&plugin, &[]).unwrap().is_empty());
    }

    #[test]
    fn dynamic_runner_requirements_are_enforced() {
        let (_dir, manager) = test_manager();
        install_plugin(&manager, vec!["tasks:manage"], Vec::new(), false, false);
        let plugin = plugin_store::get_installed_plugin(manager.db(), "demo")
            .unwrap()
            .unwrap();

        let error =
            validate_bridge_runner(&manager, &plugin, TaskRunner::Sandbox, None).unwrap_err();
        assert!(error.contains("entry"), "{error}");
        let error = validate_bridge_runner(&manager, &plugin, TaskRunner::Host, None).unwrap_err();
        assert!(error.contains("provider"), "{error}");
        assert_eq!(
            validate_bridge_runner(&manager, &plugin, TaskRunner::Event, None).unwrap(),
            None
        );

        install_plugin(&manager, vec!["tasks:manage"], Vec::new(), true, false);
        let plugin = plugin_store::get_installed_plugin(manager.db(), "demo")
            .unwrap()
            .unwrap();
        assert!(validate_bridge_runner(&manager, &plugin, TaskRunner::Host, None).is_ok());
    }

    #[test]
    fn bridge_task_ids_follow_the_manifest_slug_rule() {
        assert!(valid_task_slug("refresh"));
        assert!(valid_task_slug("refresh_2"));
        assert!(valid_task_slug("2fast"));
        assert!(!valid_task_slug(""));
        assert!(!valid_task_slug("Bad"));
        assert!(!valid_task_slug("has space"));
        assert!(!valid_task_slug(&"a".repeat(41)));
    }

    #[test]
    fn unregister_only_accepts_owned_dynamic_tasks() {
        let (_dir, manager) = test_manager();
        install_plugin(&manager, vec!["tasks:manage"], Vec::new(), false, false);
        let saved = store::save_task(
            manager.db(),
            manager.paths(),
            ScheduledTaskUpsertInput {
                source: TaskSource::Manifest,
                runner: TaskRunner::Event,
                plugin_id: Some("demo".to_string()),
                plugin_task_id: Some("daily".to_string()),
                name: "Daily".to_string(),
                ..Default::default()
            },
        )
        .unwrap();

        let record = require_owned_task(&manager, "demo", &saved.id).unwrap();
        let error = ensure_dynamic_task_removable(&record).unwrap_err();
        assert!(error.contains("managed by package.json"), "{error}");

        // A task owned by another plugin keeps the not-found wording.
        let error = require_owned_task(&manager, "other", &saved.id).unwrap_err();
        assert!(error.contains("not found"), "{error}");

        let dynamic = ScheduledTaskRecord {
            source: TaskSource::Dynamic,
            ..record
        };
        assert!(ensure_dynamic_task_removable(&dynamic).is_ok());
    }

    #[test]
    fn cron_preview_reports_invalid_expressions_in_band() {
        let response = plugins_tasks_preview_cron("0 9 * * *".to_string(), Some(3), None);
        assert!(response.valid);
        assert_eq!(response.next_runs.len(), 3);
        assert!(response.error.is_none());

        let response = plugins_tasks_preview_cron("0 9 * *".to_string(), None, None);
        assert!(!response.valid);
        assert!(response.next_runs.is_empty());
        assert!(response.error.unwrap().contains("5 fields"));

        let response = plugins_tasks_preview_cron(
            "0 9 * * *".to_string(),
            Some(2),
            Some("Asia/Shanghai".to_string()),
        );
        assert!(response.valid);
        assert_eq!(response.next_runs.len(), 2);

        let response = plugins_tasks_preview_cron(
            "0 9 * * *".to_string(),
            Some(2),
            Some("Mars/Phobos".to_string()),
        );
        assert!(!response.valid);
        assert!(response.next_runs.is_empty());
        assert!(response.error.unwrap().contains("Invalid IANA timezone"));
    }

    fn preview_field(key: &str, secret: bool, default_value: Option<&str>) -> TaskFieldDef {
        TaskFieldDef {
            key: key.to_string(),
            label: key.to_string(),
            field_type: if secret { "password" } else { "text" }.to_string(),
            secret,
            default_value: default_value.map(|value| Value::String(value.to_string())),
            ..Default::default()
        }
    }

    #[test]
    fn preview_form_values_layer_defaults_source_task_and_overrides() {
        let fields = vec![
            preview_field("account", false, Some("default-account")),
            preview_field("region", false, None),
            preview_field("token", true, None),
        ];
        let source_values = BTreeMap::from([
            (
                "account".to_string(),
                Value::String("saved-account".to_string()),
            ),
            ("region".to_string(), Value::String("eu".to_string())),
        ]);
        let source_secrets = BTreeMap::from([("token".to_string(), "saved-token".to_string())]);

        // Defaults < source values/decrypted secrets < explicit request values.
        let incoming = BTreeMap::from([
            (
                "account".to_string(),
                Value::String("explicit-account".to_string()),
            ),
            (
                "token".to_string(),
                Value::String("explicit-token".to_string()),
            ),
        ]);
        let merged = merge_preview_form_values(
            &fields,
            Some(&source_values),
            Some(&source_secrets),
            Some(incoming),
        );
        assert_eq!(merged.get("account"), Some(&json!("explicit-account")));
        assert_eq!(merged.get("region"), Some(&json!("eu")));
        assert_eq!(merged.get("token"), Some(&json!("explicit-token")));

        // Empty strings and null never clear a decrypted source secret, while
        // non-secret fields can still be cleared explicitly.
        let incoming = BTreeMap::from([
            ("account".to_string(), Value::String(String::new())),
            ("region".to_string(), Value::Null),
            ("token".to_string(), Value::String(String::new())),
        ]);
        let merged = merge_preview_form_values(
            &fields,
            Some(&source_values),
            Some(&source_secrets),
            Some(incoming),
        );
        assert_eq!(merged.get("account"), Some(&json!("")));
        assert_eq!(merged.get("region"), Some(&Value::Null));
        assert_eq!(merged.get("token"), Some(&json!("saved-token")));

        let incoming = BTreeMap::from([("token".to_string(), Value::Null)]);
        let merged = merge_preview_form_values(
            &fields,
            Some(&source_values),
            Some(&source_secrets),
            Some(incoming),
        );
        assert_eq!(merged.get("token"), Some(&json!("saved-token")));

        // Without a source task only defaults and request values apply, and an
        // empty secret value is kept as sent.
        let incoming = BTreeMap::from([
            ("token".to_string(), Value::String(String::new())),
            ("region".to_string(), Value::String("us".to_string())),
        ]);
        let merged = merge_preview_form_values(&fields, None, None, Some(incoming));
        assert_eq!(merged.get("account"), Some(&json!("default-account")));
        assert_eq!(merged.get("region"), Some(&json!("us")));
        assert_eq!(merged.get("token"), Some(&json!("")));
    }

    #[test]
    fn bridge_register_runner_defaults_to_event() {
        let spec: BridgeTaskRegisterInput =
            serde_json::from_value(json!({ "name": "Demo" })).unwrap();
        assert_eq!(spec.runner, TaskRunner::Event);
        assert_eq!(spec.timeout_secs, 60);
        assert!(spec.enabled);
        assert!(spec.notify_allowed.is_none());
        assert!(matches!(spec.schedule, TaskSchedule::Cron { .. }));
    }
}
