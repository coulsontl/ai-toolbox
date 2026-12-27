//! Scheduled-task concurrency guard and the 15-second dispatch loop.
//!
//! [`execute_scheduled_task`] and [`execute_task_action`] share one execution
//! path: read the task, take the per-task run guard, dispatch to the sandbox,
//! event-page or Bun host runner, then persist the run trace and outcome.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use crate::host::Emitter;
use tokio::sync::Notify;

use crate::plugins::bun_host::redact_secrets;
use crate::plugins::installer;
use crate::plugins::store as plugin_store;
use crate::plugins::types::InstalledPluginRecord;
use crate::plugins::PluginManagerState;

use super::captcha;
use super::event_runner;
use super::notify;
use super::runs;
use super::sandbox::{self, SandboxCaptchaContext, SandboxInput, SandboxNotifyContext};
use super::store;
use super::types::{
    normalize_domain, ScheduledTaskRecord, TaskCaptchaSettingsRecord, TaskExecutionOutcome,
    TaskFieldDef, TaskRunRecord, TaskRunner, TaskSource,
};

const TICK_INTERVAL: Duration = Duration::from_secs(15);

struct RunningHandle {
    abort: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

/// Removes the task from the running registry when the execution ends.
pub struct RunningGuard {
    task_id: String,
    running: Arc<Mutex<HashMap<String, RunningHandle>>>,
}

impl Drop for RunningGuard {
    fn drop(&mut self) {
        if let Ok(mut running) = self.running.lock() {
            running.remove(&self.task_id);
        }
    }
}

/// Process-wide concurrency guard for scheduled tasks.
pub struct TaskScheduler {
    running: Arc<Mutex<HashMap<String, RunningHandle>>>,
    started: AtomicBool,
}

impl Default for TaskScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskScheduler {
    pub fn new() -> Self {
        Self {
            running: Arc::new(Mutex::new(HashMap::new())),
            started: AtomicBool::new(false),
        }
    }

    pub fn is_running(&self, task_id: &str) -> bool {
        self.running
            .lock()
            .map(|running| running.contains_key(task_id))
            .unwrap_or(false)
    }

    pub fn running_ids(&self) -> HashSet<String> {
        self.running
            .lock()
            .map(|running| running.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Claim one task for execution.
    ///
    /// The returned guard releases the claim on drop; `abort` and `notify` are
    /// handed to the runner so [`Self::stop_task`] can cancel it.
    #[allow(clippy::type_complexity)]
    pub fn acquire_run(
        &self,
        task_id: &str,
    ) -> Result<(RunningGuard, Arc<AtomicBool>, Arc<Notify>), String> {
        let mut running = self
            .running
            .lock()
            .map_err(|_| "The task scheduler lock is unavailable".to_string())?;
        if running.contains_key(task_id) {
            return Err(format!(
                "Scheduled task '{task_id}' is already running; wait or stop it first"
            ));
        }
        let abort = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        running.insert(
            task_id.to_string(),
            RunningHandle {
                abort: abort.clone(),
                notify: notify.clone(),
            },
        );
        Ok((
            RunningGuard {
                task_id: task_id.to_string(),
                running: self.running.clone(),
            },
            abort,
            notify,
        ))
    }

    /// Ask every running task to stop. Used before a backup restore replaces
    /// the on-disk task data; individual failures are only logged so one stuck
    /// task cannot block the restore.
    pub fn stop_all(&self) {
        for task_id in self.running_ids() {
            if let Err(error) = self.stop_task(&task_id) {
                log::warn!("Failed to stop scheduled task '{task_id}' for restore: {error}");
            }
        }
    }

    /// Ask a running task to stop. The runner must check `abort` / `notify`.
    pub fn stop_task(&self, task_id: &str) -> Result<(), String> {
        let running = self
            .running
            .lock()
            .map_err(|_| "The task scheduler lock is unavailable".to_string())?;
        let handle = running
            .get(task_id)
            .ok_or_else(|| format!("Scheduled task '{task_id}' is not running"))?;
        handle.abort.store(true, Ordering::SeqCst);
        handle.notify.notify_waiters();
        Ok(())
    }

    /// Start the dispatch loop. Calling it twice is a no-op.
    pub fn start(&self, app: crate::host::AppHandle, manager: PluginManagerState) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        crate::host::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(TICK_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                run_due_tasks(&app, &manager).await;
            }
        });
    }
}

async fn run_due_tasks(app: &crate::host::AppHandle, manager: &PluginManagerState) {
    let now = store::now_ms();
    let records = match store::list_task_records(manager.db()) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("Failed to read scheduled tasks: {error}");
            return;
        }
    };
    for record in records {
        if !record.enabled
            || record
                .next_run_at
                .map(|next_run_at| next_run_at > now)
                .unwrap_or(true)
        {
            continue;
        }
        if manager.tasks().is_running(&record.id) {
            continue;
        }
        if !task_owner_enabled(manager, &record) {
            continue;
        }

        let task_id = record.id.clone();
        let plugin_id = record.plugin_id.clone();
        let app = app.clone();
        let manager = manager.clone();
        crate::host::async_runtime::spawn(async move {
            let result =
                execute_scheduled_task(manager, Some(&app), &task_id, "schedule", None).await;
            let payload = match &result {
                Ok(outcome) => json!({
                    "taskId": &task_id,
                    "pluginId": &plugin_id,
                    "status": &outcome.status,
                    "change": "run",
                }),
                Err(error) => {
                    log::warn!("Scheduled task {task_id} failed to start: {error}");
                    json!({
                        "taskId": &task_id,
                        "pluginId": &plugin_id,
                        "status": "failed",
                        "change": "run",
                        "error": error,
                    })
                }
            };
            let _ = app.emit("plugin-tasks-changed", payload);
        });
    }
}

/// A script task only runs while its script exists and is enabled; manifest and
/// dynamic tasks only run while their owning plugin is installed and enabled.
fn task_owner_enabled(manager: &PluginManagerState, record: &ScheduledTaskRecord) -> bool {
    match record.source {
        TaskSource::Script => match record.script_id.as_deref() {
            Some(script_id) => store::get_script(manager.db(), script_id)
                .ok()
                .flatten()
                .map(|script| script.enabled)
                .unwrap_or(false),
            None => false,
        },
        TaskSource::Manifest | TaskSource::Dynamic => match record.plugin_id.as_deref() {
            Some(plugin_id) => plugin_store::get_installed_plugin(manager.db(), plugin_id)
                .ok()
                .flatten()
                .map(|plugin| plugin.enabled)
                .unwrap_or(false),
            None => false,
        },
    }
}

/// Execute one task and persist its run trace plus terminal state.
pub async fn execute_scheduled_task(
    manager: PluginManagerState,
    app: Option<&crate::host::AppHandle>,
    task_id: &str,
    trigger: &str,
    action_id: Option<String>,
) -> Result<TaskExecutionOutcome, String> {
    let record = store::get_task_record(manager.db(), task_id)?
        .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
    execute_record(manager, app, record, trigger, action_id, None).await
}

/// Run one custom action button of a sandbox or event task.
///
/// `draft_values` override the saved form values for this run only (the
/// settings form may send unsaved input). A returned `patchForm` and a dirty
/// `ctx.storage` are persisted exactly like a scheduled run.
pub async fn execute_task_action(
    manager: PluginManagerState,
    app: Option<&crate::host::AppHandle>,
    task_id: &str,
    action_id: &str,
    draft_values: BTreeMap<String, Value>,
) -> Result<TaskExecutionOutcome, String> {
    let record = store::get_task_record(manager.db(), task_id)?
        .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
    if record.runner == TaskRunner::Host {
        return Err("Custom actions are only available for sandbox and event tasks".to_string());
    }
    execute_record(
        manager,
        app,
        record,
        "action",
        Some(action_id.to_string()),
        Some(draft_values),
    )
    .await
}

/// Shared execution path for scheduled runs and custom actions.
async fn execute_record(
    manager: PluginManagerState,
    app: Option<&crate::host::AppHandle>,
    record: ScheduledTaskRecord,
    trigger: &str,
    action_id: Option<String>,
    draft_values: Option<BTreeMap<String, Value>>,
) -> Result<TaskExecutionOutcome, String> {
    let task_id = record.id.clone();
    let (_guard, abort, notify) = manager.tasks().acquire_run(&task_id)?;

    let started_at = store::now_ms();
    let secrets = match store::decrypt_task_secrets(manager.paths(), &record) {
        Ok(secrets) => secrets,
        Err(error) => {
            log::warn!("Failed to decrypt secrets for scheduled task {task_id}: {error}");
            BTreeMap::new()
        }
    };
    let storage = match store::read_task_storage(manager.paths(), &task_id) {
        Ok(storage) => storage,
        Err(error) => {
            log::warn!("Failed to read storage for scheduled task {task_id}: {error}");
            BTreeMap::new()
        }
    };

    let started = Instant::now();
    let outcome = dispatch_runner(
        app,
        &manager,
        &record,
        &secrets,
        &storage,
        trigger,
        action_id.as_deref(),
        draft_values.as_ref(),
        abort,
        notify,
    )
    .await;
    let finished_at = store::now_ms();
    let duration_ms = if outcome.duration_ms > 0 {
        outcome.duration_ms
    } else {
        started.elapsed().as_millis() as i64
    };

    let run = TaskRunRecord {
        id: uuid::Uuid::new_v4().simple().to_string(),
        task_id: task_id.clone(),
        trigger: trigger.to_string(),
        action_id,
        started_at,
        finished_at,
        duration_ms,
        status: outcome.status.clone(),
        level: outcome.level.clone(),
        message: outcome.message.clone(),
        error: outcome.error.clone(),
        output: outcome.output.clone(),
    };
    if let Err(error) = runs::append_run(manager.paths(), run) {
        log::warn!("Failed to write the run log for scheduled task {task_id}: {error}");
    }
    let post = store::record_task_execution_result(manager.db(), &task_id, trigger, &outcome)?;
    if trigger == "schedule"
        && post.is_failure
        && !post.will_retry
        && post.notify_allowed
        && post.notify_on_failure
    {
        dispatch_failure_notification(app, &manager, &task_id, &post, &outcome, duration_ms).await;
    }
    if outcome.storage_dirty {
        if let Err(error) =
            store::write_task_storage(manager.paths(), &task_id, &outcome.new_storage)
        {
            log::warn!("Failed to persist storage for scheduled task {task_id}: {error}");
        }
    }
    Ok(outcome)
}

const FAILURE_NOTIFY_DETAIL_CHARS: usize = 300;

/// Body of a host-level failure alert: redacted error detail, duration,
/// consecutive failure count and whether all automatic retries were spent.
fn failure_notification_body(
    post: &store::TaskExecutionPostState,
    outcome: &TaskExecutionOutcome,
    duration_ms: i64,
) -> String {
    let raw_detail = outcome
        .error
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .or_else(|| {
            outcome
                .message
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
        })
        .unwrap_or("The task failed without an error message");
    let detail: String = redact_secrets(raw_detail)
        .trim()
        .chars()
        .take(FAILURE_NOTIFY_DETAIL_CHARS)
        .collect();
    let mut body = format!(
        "{detail}\nDuration: {duration_ms} ms\nConsecutive failures: {}",
        post.consecutive_failures
    );
    if post.max_retries > 0 {
        body.push_str(&format!(
            "\nAll {} retries were exhausted.",
            post.max_retries
        ));
    }
    body
}

/// Send the host-level failure alert. Delivery problems are only logged so a
/// broken notification channel can never change a task's recorded outcome.
async fn dispatch_failure_notification(
    app: Option<&crate::host::AppHandle>,
    manager: &PluginManagerState,
    task_id: &str,
    post: &store::TaskExecutionPostState,
    outcome: &TaskExecutionOutcome,
    duration_ms: i64,
) {
    let settings = match store::get_notify_settings_record(manager.db()) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!(
                "Failed to read notification settings for scheduled task {task_id} failure alert: {error}"
            );
            return;
        }
    };
    let client = match manager.http_client().await {
        Ok(client) => client,
        Err(error) => {
            log::warn!(
                "Failed to build the HTTP client for scheduled task {task_id} failure alert: {error}"
            );
            return;
        }
    };
    let title = format!("Scheduled task failed: {}", post.task_name);
    let body = failure_notification_body(post, outcome, duration_ms);
    let data = json!({
        "taskId": task_id,
        "taskName": post.task_name,
        "status": outcome.status,
        "consecutiveFailures": post.consecutive_failures,
        "maxRetries": post.max_retries,
        "retryAttempt": post.retry_attempt,
        "durationMs": duration_ms,
    });
    let results = notify::dispatch_notification(
        app,
        &client,
        manager.paths(),
        &settings,
        "task_failed",
        &title,
        &body,
        &data,
    )
    .await;
    for (channel, result) in results {
        if let Err(error) = result {
            log::warn!(
                "Failed to send scheduled task {task_id} failure alert via {channel}: {error}"
            );
        }
    }
}

/// Stop every running task owned by one plugin (disable / uninstall).
pub fn stop_tasks_for_plugin(manager: &PluginManagerState, plugin_id: &str) {
    let records = match store::list_task_records(manager.db()) {
        Ok(records) => records,
        Err(error) => {
            log::warn!("Failed to list scheduled tasks while stopping plugin {plugin_id}: {error}");
            return;
        }
    };
    for record in records {
        if record.plugin_id.as_deref() != Some(plugin_id) || !manager.tasks().is_running(&record.id)
        {
            continue;
        }
        if let Err(error) = manager.tasks().stop_task(&record.id) {
            log::warn!("Failed to stop scheduled task {}: {error}", record.id);
        }
    }
}

fn failed_outcome(started: Instant, message: String) -> TaskExecutionOutcome {
    TaskExecutionOutcome {
        success: false,
        status: "failed".to_string(),
        duration_ms: started.elapsed().as_millis() as i64,
        error: Some(message.clone()),
        message: Some(message),
        level: Some("error".to_string()),
        ..TaskExecutionOutcome::default()
    }
}

fn task_plugin(
    manager: &PluginManagerState,
    record: &ScheduledTaskRecord,
) -> Result<InstalledPluginRecord, String> {
    let plugin_id = record
        .plugin_id
        .as_deref()
        .ok_or_else(|| "The task has no pluginId".to_string())?;
    plugin_store::get_installed_plugin(manager.db(), plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))
}

/// The manifest form fields of a plugin task, used to apply defaults to event
/// and host runs the same way the sandbox runner does.
fn manifest_task_fields(
    manager: &PluginManagerState,
    record: &ScheduledTaskRecord,
) -> Vec<TaskFieldDef> {
    if record.source != TaskSource::Manifest {
        return Vec::new();
    }
    let (Some(plugin_id), Some(plugin_task_id)) = (
        record.plugin_id.as_deref(),
        record.plugin_task_id.as_deref(),
    ) else {
        return Vec::new();
    };
    plugin_store::get_installed_plugin(manager.db(), plugin_id)
        .ok()
        .flatten()
        .and_then(|plugin| {
            plugin
                .tasks
                .into_iter()
                .find(|task| task.id == plugin_task_id)
        })
        .map(|task| task.fields)
        .unwrap_or_default()
}

/// Merge the declared defaults, saved values, decrypted secrets and any draft
/// overrides into the object scripts receive as `ctx.form`.
fn build_form_values(
    fields: &[TaskFieldDef],
    values: &BTreeMap<String, Value>,
    secrets: &BTreeMap<String, String>,
    draft_values: Option<&BTreeMap<String, Value>>,
) -> BTreeMap<String, Value> {
    let mut form = BTreeMap::new();
    for field in fields {
        if let Some(default_value) = &field.default_value {
            form.insert(field.key.clone(), default_value.clone());
        }
    }
    for (key, value) in values {
        form.insert(key.clone(), value.clone());
    }
    for (key, value) in secrets {
        form.insert(key.clone(), Value::String(value.clone()));
    }
    if let Some(draft) = draft_values {
        for (key, value) in draft {
            form.insert(key.clone(), value.clone());
        }
    }
    form
}

struct SandboxRunPrep {
    script_body: String,
    fields: Vec<TaskFieldDef>,
    domains: Vec<String>,
    declares_notify: bool,
    declares_channels_quota_write: bool,
    declares_captcha: bool,
    notify_allowed: bool,
}

/// The CF auto-solve proxy override applies only to a sandbox task that
/// declares the captcha permission and has CF auto-solve enabled; every other
/// task keeps the app proxy URL.
///
/// `resolved` is the result of [`captcha::resolve_captcha_proxy_url`] for that
/// task. `direct` forces no proxy, `profile` must resolve (a disabled or
/// missing profile fails the run instead of silently going direct), and
/// `inherit` prefers the resolved global proxy, then falls back to the app
/// proxy URL.
fn effective_sandbox_proxy_url(
    declares_captcha: bool,
    settings: &TaskCaptchaSettingsRecord,
    app_proxy_url: String,
    resolved: Result<Option<String>, String>,
) -> Result<String, String> {
    if !declares_captcha || !settings.enabled {
        return Ok(app_proxy_url);
    }
    let mode = settings
        .proxy_selection
        .as_ref()
        .map(|selection| selection.mode.trim().to_ascii_lowercase());
    match mode.as_deref() {
        Some("direct") => Ok(String::new()),
        Some("profile") => match resolved {
            Ok(Some(url)) if !url.trim().is_empty() => Ok(url),
            Ok(_) => Err(
                "The selected CF auto-solve proxy profile could not be resolved; check the proxy settings"
                    .to_string(),
            ),
            Err(error) => Err(error),
        },
        None | Some("") | Some("inherit") => match resolved {
            Ok(Some(url)) if !url.trim().is_empty() => Ok(url),
            _ => Ok(app_proxy_url),
        },
        Some(other) => Err(format!(
            "Invalid CF auto-solve proxy mode '{other}'; expected inherit, direct or profile"
        )),
    }
}

fn normalize_declared_hosts(raw_hosts: &[String], context: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for raw in raw_hosts {
        match normalize_domain(raw) {
            Ok(domain) => {
                if !hosts.contains(&domain) {
                    hosts.push(domain);
                }
            }
            Err(error) => log::warn!("{context}: {error}"),
        }
    }
    hosts
}

fn prepared_manifest_domains(
    record: &ScheduledTaskRecord,
    plugin: &InstalledPluginRecord,
) -> Vec<String> {
    // Task-level domains belong to manifest tasks only. Dynamic tasks are
    // plugin-registered and must stay confined to `plugin.net_allow_hosts`,
    // even when they reuse a manifest task id as their `pluginTaskId`.
    let manifest_task = if record.source == TaskSource::Manifest {
        record
            .plugin_task_id
            .as_deref()
            .and_then(|task_id| plugin.tasks.iter().find(|task| task.id == task_id))
    } else {
        None
    };
    let allowed_hosts = match manifest_task {
        Some(task) if !task.domains.is_empty() => normalize_declared_hosts(
            &task.domains,
            &format!(
                "Plugin '{}' task '{}' declares an invalid network domain",
                plugin.id, task.id
            ),
        ),
        _ => normalize_declared_hosts(
            &plugin.net_allow_hosts,
            &format!("Plugin '{}' declares an invalid network host", plugin.id),
        ),
    };
    if record.domains.is_empty() {
        return allowed_hosts;
    }
    if allowed_hosts.iter().any(|host| host == "*") {
        return record.domains.clone();
    }
    record
        .domains
        .iter()
        .filter(|domain| allowed_hosts.contains(domain))
        .cloned()
        .collect()
}

fn prepare_sandbox_run(
    manager: &PluginManagerState,
    record: &ScheduledTaskRecord,
) -> Result<SandboxRunPrep, String> {
    match record.source {
        TaskSource::Script => {
            let script_id = record
                .script_id
                .as_deref()
                .ok_or_else(|| "The task has no scriptId".to_string())?;
            let script = store::get_script(manager.db(), script_id)?
                .ok_or_else(|| format!("Task script '{script_id}' was not found"))?;
            if !script.enabled {
                return Err(format!("Task script '{script_id}' is disabled"));
            }
            Ok(SandboxRunPrep {
                script_body: script.script_body,
                fields: script.fields,
                domains: if record.domains.is_empty() {
                    script.domains
                } else {
                    record.domains.clone()
                },
                declares_notify: script.declares_notify,
                declares_channels_quota_write: false,
                declares_captcha: script.declares_captcha,
                notify_allowed: record.notify_allowed && script.notify_allowed,
            })
        }
        TaskSource::Manifest | TaskSource::Dynamic => {
            let plugin = task_plugin(manager, record)?;
            if !plugin.enabled {
                return Err(format!("Plugin '{}' is disabled", plugin.id));
            }
            let entry = record
                .entry
                .as_deref()
                .ok_or_else(|| "The plugin task has no entry script".to_string())?;
            let root = installer::plugin_target_path(manager.paths(), &plugin);
            let script_body = sandbox::read_manifest_script(&root, entry)?;
            // Only manifest tasks carry declared form fields; dynamic tasks
            // keep their values opaque to the host.
            let fields = if record.source == TaskSource::Manifest {
                plugin
                    .tasks
                    .iter()
                    .find(|task| Some(task.id.as_str()) == record.plugin_task_id.as_deref())
                    .map(|task| task.fields.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            Ok(SandboxRunPrep {
                script_body,
                fields,
                domains: prepared_manifest_domains(record, &plugin),
                declares_notify: plugin
                    .permissions
                    .iter()
                    .any(|permission| permission == "tasks:notify"),
                declares_channels_quota_write: plugin
                    .permissions
                    .iter()
                    .any(|permission| permission == "channels:quota:write"),
                declares_captcha: plugin
                    .permissions
                    .iter()
                    .any(|permission| permission == "tasks:captcha"),
                notify_allowed: record.notify_allowed,
            })
        }
    }
}

fn apply_host_result(outcome: &mut TaskExecutionOutcome, value: Value) {
    if let Some(text) = value.as_str() {
        if !text.trim().is_empty() {
            outcome.message = Some(text.chars().take(1000).collect());
        }
        return;
    }
    let Some(object) = value.as_object() else {
        return;
    };
    if let Some(message) = object.get("message").and_then(Value::as_str) {
        outcome.message = Some(message.chars().take(1000).collect());
    }
    if let Some(level) = object.get("level").and_then(Value::as_str) {
        if matches!(level, "success" | "info" | "warning" | "error") {
            outcome.level = Some(level.to_string());
        }
    }
    if let Some(output) = object.get("output").and_then(Value::as_str) {
        outcome.output = output.chars().take(64 * 1024).collect();
    }
    if let Some(status) = object.get("status").and_then(Value::as_object) {
        let mut map = BTreeMap::new();
        for (key, value) in status.iter().take(32) {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Null => continue,
                other => other.to_string(),
            };
            map.insert(key.clone(), text.chars().take(200).collect());
        }
        if !map.is_empty() {
            outcome.status_patch = Some(map);
        }
    }
}

async fn run_host_task(
    manager: &PluginManagerState,
    record: &ScheduledTaskRecord,
    trigger: &str,
    secrets: &BTreeMap<String, String>,
    draft_values: Option<&BTreeMap<String, Value>>,
    abort: Arc<AtomicBool>,
    abort_notify: Arc<Notify>,
    started: Instant,
) -> TaskExecutionOutcome {
    if abort.load(Ordering::SeqCst) {
        return cancelled_outcome(started);
    }
    let plugin = match task_plugin(manager, record) {
        Ok(plugin) => plugin,
        Err(error) => return failed_outcome(started, error),
    };
    if !plugin.enabled {
        return failed_outcome(started, format!("Plugin '{}' is disabled", plugin.id));
    }
    let Some(plugin_task_id) = record.plugin_task_id.as_deref() else {
        return failed_outcome(started, "The host task has no pluginTaskId".to_string());
    };
    let manifest_fields = plugin
        .tasks
        .iter()
        .find(|task| task.id == plugin_task_id)
        .map(|task| task.fields.as_slice())
        .unwrap_or(&[]);
    let form_values = build_form_values(manifest_fields, &record.values, secrets, draft_values);
    let ctx = json!({
        "form": form_values,
        "task": {
            "id": record.id,
            "name": record.name,
            "pluginId": record.plugin_id,
            "trigger": trigger,
            "triggerTime": chrono::Local::now().to_rfc3339(),
        },
    });
    let proxy_url = manager.proxy_url().await.unwrap_or_default();
    let timeout_ms = u64::from(record.timeout_secs.clamp(1, 300)) * 1000;
    match manager
        .host()
        .run_task(
            &plugin.spec,
            plugin_task_id,
            ctx,
            &proxy_url,
            timeout_ms,
            abort.clone(),
            abort_notify,
        )
        .await
    {
        Ok(value) => {
            let mut outcome = TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                duration_ms: started.elapsed().as_millis() as i64,
                ..TaskExecutionOutcome::default()
            };
            apply_host_result(&mut outcome, value);
            outcome
        }
        Err(error) => {
            if abort.load(Ordering::SeqCst) {
                cancelled_outcome(started)
            } else {
                failed_outcome(started, error)
            }
        }
    }
}

fn cancelled_outcome(started: Instant) -> TaskExecutionOutcome {
    TaskExecutionOutcome {
        success: false,
        status: "cancelled".to_string(),
        duration_ms: started.elapsed().as_millis() as i64,
        error: Some("The task was stopped".to_string()),
        message: Some("The task was stopped".to_string()),
        level: Some("warning".to_string()),
        ..TaskExecutionOutcome::default()
    }
}

/// Runner dispatch: sandbox / event / host, all behind the same outcome type.
#[allow(clippy::too_many_arguments)]
async fn dispatch_runner(
    app: Option<&crate::host::AppHandle>,
    manager: &PluginManagerState,
    record: &ScheduledTaskRecord,
    secrets: &BTreeMap<String, String>,
    storage: &BTreeMap<String, String>,
    trigger: &str,
    action_id: Option<&str>,
    draft_values: Option<&BTreeMap<String, Value>>,
    abort: Arc<AtomicBool>,
    notify: Arc<Notify>,
) -> TaskExecutionOutcome {
    let started = Instant::now();
    match record.runner {
        TaskRunner::Sandbox => {
            let prep = match prepare_sandbox_run(manager, record) {
                Ok(prep) => prep,
                Err(error) => return failed_outcome(started, error),
            };
            let form_values =
                build_form_values(&prep.fields, &record.values, secrets, draft_values);
            let settings = store::get_notify_settings_record(manager.db()).unwrap_or_default();
            let captcha_settings =
                store::get_captcha_settings_record(manager.db()).unwrap_or_default();
            let client = manager.http_client().await.ok();
            let captcha_client = crate::plugins::http_client_for(
                manager.db(),
                u64::from(captcha_settings.timeout_secs.clamp(10, 180)) + 5,
            )
            .await
            .ok();
            let app_proxy_url = manager.proxy_url().await.unwrap_or_default();
            let resolved_captcha_proxy = if prep.declares_captcha && captcha_settings.enabled {
                captcha::resolve_captcha_proxy_url(manager.db(), &captcha_settings).await
            } else {
                Ok(None)
            };
            let proxy_url = match effective_sandbox_proxy_url(
                prep.declares_captcha,
                &captcha_settings,
                app_proxy_url,
                resolved_captcha_proxy,
            ) {
                Ok(proxy_url) => proxy_url,
                Err(error) => return failed_outcome(started, error),
            };
            let captcha_proxy_url = if prep.declares_captcha
                && captcha_settings.enabled
                && !proxy_url.trim().is_empty()
            {
                Some(proxy_url.clone())
            } else {
                None
            };
            let input = SandboxInput {
                task_id: record.id.clone(),
                task_name: record.name.clone(),
                plugin_id: record.plugin_id.clone(),
                trigger: trigger.to_string(),
                action_id: action_id.map(str::to_string),
                form_values,
                initial_storage: storage.clone(),
                domains: prep.domains,
                declares_notify: prep.declares_notify,
                declares_channels_quota_write: prep.declares_channels_quota_write,
                declares_captcha: prep.declares_captcha,
                manager: Some(manager.clone()),
                notify_allowed: prep.notify_allowed,
                proxy_url,
                timeout_secs: record.timeout_secs,
                preview_mode: false,
                script_body: prep.script_body,
                notify: SandboxNotifyContext {
                    app: app.cloned(),
                    client,
                    paths: Some(manager.paths().clone()),
                    settings: Some(settings),
                },
                captcha: SandboxCaptchaContext {
                    client: captcha_client,
                    paths: Some(manager.paths().clone()),
                    settings: Some(captcha_settings),
                    proxy_url: captcha_proxy_url,
                },
                abort,
                abort_notify: notify,
            };
            sandbox::execute_sandbox(input).await
        }
        TaskRunner::Event => {
            let manifest_fields = manifest_task_fields(manager, record);
            let form_values =
                build_form_values(&manifest_fields, &record.values, secrets, draft_values);
            event_runner::dispatch_event_task(
                app,
                record,
                trigger,
                action_id,
                Value::Object(form_values.into_iter().collect()),
                abort,
                notify,
            )
            .await
        }
        TaskRunner::Host => {
            run_host_task(
                manager,
                record,
                trigger,
                secrets,
                draft_values,
                abort,
                notify,
                started,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::tasks::types::{ScheduledTaskUpsertInput, TaskSchedule, TaskScriptRecord};
    use crate::plugins::types::PluginTaskManifest;
    use crate::plugins::PluginManager;

    fn test_manager() -> (PluginManagerState, tempfile::TempDir) {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = PluginManager::new(db, dir.path().to_path_buf());
        (manager, dir)
    }

    fn save_demo_task(manager: &PluginManagerState) -> String {
        store::upsert_script(
            manager.db(),
            TaskScriptRecord {
                id: "demo".to_string(),
                name: "Demo".to_string(),
                ..TaskScriptRecord::default()
            },
        )
        .expect("script");
        store::save_task(
            manager.db(),
            manager.paths(),
            ScheduledTaskUpsertInput {
                source: TaskSource::Script,
                script_id: Some("demo".to_string()),
                name: "Demo task".to_string(),
                schedule: TaskSchedule::Interval { minutes: 5 },
                ..Default::default()
            },
        )
        .expect("task")
        .id
    }

    #[test]
    fn manifest_task_domains_cannot_exceed_the_plugin_allow_list() {
        let plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            net_allow_hosts: vec!["api.example.com".to_string(), "*.example.org".to_string()],
            ..InstalledPluginRecord::default()
        };
        let mut record: ScheduledTaskRecord = serde_json::from_value(serde_json::json!({
            "id": "task-1",
            "name": "Task",
            "schedule": { "kind": "interval", "minutes": 5 }
        }))
        .expect("record");

        assert_eq!(
            prepared_manifest_domains(&record, &plugin),
            vec!["api.example.com".to_string(), "*.example.org".to_string()]
        );
        record.domains = vec![
            "api.example.com".to_string(),
            "evil.example.net".to_string(),
        ];
        assert_eq!(
            prepared_manifest_domains(&record, &plugin),
            vec!["api.example.com".to_string()]
        );
        // A record narrowed to hosts the plugin no longer declares denies all
        // network access instead of widening back to the plugin list.
        record.domains = vec!["evil.example.net".to_string()];
        assert!(prepared_manifest_domains(&record, &plugin).is_empty());
    }

    #[test]
    fn manifest_task_level_domains_can_allow_wildcard_and_fall_back_to_plugin_hosts() {
        let plugin = InstalledPluginRecord {
            id: "demo-plugin".to_string(),
            net_allow_hosts: vec!["api.example.com".to_string()],
            tasks: vec![
                PluginTaskManifest {
                    id: "any".to_string(),
                    domains: vec!["*".to_string()],
                    ..PluginTaskManifest::default()
                },
                PluginTaskManifest {
                    id: "inherit".to_string(),
                    ..PluginTaskManifest::default()
                },
                PluginTaskManifest {
                    id: "scoped".to_string(),
                    domains: vec!["*.example.org".to_string()],
                    ..PluginTaskManifest::default()
                },
            ],
            ..InstalledPluginRecord::default()
        };
        let mut record: ScheduledTaskRecord = serde_json::from_value(serde_json::json!({
            "id": "task-1",
            "name": "Task",
            "source": "manifest",
            "pluginTaskId": "any",
            "schedule": { "kind": "interval", "minutes": 5 }
        }))
        .expect("record");

        record.domains = vec![
            "first.example.net".to_string(),
            "second.example.com".to_string(),
        ];
        assert_eq!(
            prepared_manifest_domains(&record, &plugin),
            record.domains
        );

        record.plugin_task_id = Some("inherit".to_string());
        record.domains = vec![
            "api.example.com".to_string(),
            "evil.example.net".to_string(),
        ];
        assert_eq!(
            prepared_manifest_domains(&record, &plugin),
            vec!["api.example.com".to_string()]
        );
        record.domains.clear();
        assert_eq!(
            prepared_manifest_domains(&record, &plugin),
            vec!["api.example.com".to_string()]
        );

        record.plugin_task_id = Some("scoped".to_string());
        record.domains = vec![
            "*.example.org".to_string(),
            "api.example.com".to_string(),
        ];
        assert_eq!(
            prepared_manifest_domains(&record, &plugin),
            vec!["*.example.org".to_string()]
        );

        // Dynamic tasks never inherit a manifest task's wildcard domains, even
        // when they reuse its id as `pluginTaskId`.
        let dynamic_record: ScheduledTaskRecord = serde_json::from_value(serde_json::json!({
            "id": "task-dynamic",
            "name": "Dynamic",
            "source": "dynamic",
            "pluginTaskId": "any",
            "schedule": { "kind": "interval", "minutes": 5 }
        }))
        .expect("dynamic record");
        assert_eq!(
            prepared_manifest_domains(&dynamic_record, &plugin),
            vec!["api.example.com".to_string()]
        );
        let mut narrowed_dynamic = dynamic_record;
        narrowed_dynamic.domains = vec![
            "api.example.com".to_string(),
            "evil.example.net".to_string(),
        ];
        assert_eq!(
            prepared_manifest_domains(&narrowed_dynamic, &plugin),
            vec!["api.example.com".to_string()]
        );
    }

    #[test]
    fn captcha_proxy_override_applies_only_to_declaring_enabled_tasks() {
        let profile_settings = TaskCaptchaSettingsRecord {
            enabled: true,
            proxy_selection: Some(crate::settings::proxy_pool::ProxySelection::profile("corp")),
            ..TaskCaptchaSettingsRecord::default()
        };
        let app_proxy = "http://app-proxy.example:7890".to_string();
        assert_eq!(
            effective_sandbox_proxy_url(
                true,
                &profile_settings,
                app_proxy.clone(),
                Ok(Some("http://captcha-proxy.example:8080".to_string())),
            ),
            Ok("http://captcha-proxy.example:8080".to_string())
        );
        // A profile that fails to resolve (deleted/disabled/SOCKS5) must fail
        // the run instead of silently going direct.
        let error = effective_sandbox_proxy_url(
            true,
            &profile_settings,
            app_proxy.clone(),
            Err("Selected CF auto-solve proxy profile 'corp' is disabled".to_string()),
        )
        .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
        assert!(effective_sandbox_proxy_url(
            true,
            &profile_settings,
            app_proxy.clone(),
            Ok(None),
        )
        .is_err());

        // direct forces no proxy.
        let direct_settings = TaskCaptchaSettingsRecord {
            enabled: true,
            proxy_selection: Some(crate::settings::proxy_pool::ProxySelection::direct()),
            ..TaskCaptchaSettingsRecord::default()
        };
        assert_eq!(
            effective_sandbox_proxy_url(true, &direct_settings, app_proxy.clone(), Ok(None)),
            Ok(String::new())
        );

        // inherit prefers the resolved global proxy, then the app proxy.
        let inherit_settings = TaskCaptchaSettingsRecord {
            enabled: true,
            ..TaskCaptchaSettingsRecord::default()
        };
        assert_eq!(
            effective_sandbox_proxy_url(
                true,
                &inherit_settings,
                app_proxy.clone(),
                Ok(Some("http://global-proxy.example:8000".to_string())),
            ),
            Ok("http://global-proxy.example:8000".to_string())
        );
        assert_eq!(
            effective_sandbox_proxy_url(true, &inherit_settings, app_proxy.clone(), Ok(None)),
            Ok(app_proxy.clone())
        );
        assert_eq!(
            effective_sandbox_proxy_url(
                true,
                &inherit_settings,
                app_proxy.clone(),
                Err("global proxy profile is disabled".to_string()),
            ),
            Ok(app_proxy.clone())
        );

        // Tasks that do not declare captcha, or have CF auto-solve disabled,
        // keep the app proxy untouched.
        assert_eq!(
            effective_sandbox_proxy_url(
                false,
                &profile_settings,
                app_proxy.clone(),
                Ok(Some("http://captcha-proxy.example:8080".to_string())),
            ),
            Ok(app_proxy.clone())
        );
        let disabled = TaskCaptchaSettingsRecord {
            enabled: false,
            ..profile_settings.clone()
        };
        assert_eq!(
            effective_sandbox_proxy_url(
                true,
                &disabled,
                app_proxy.clone(),
                Ok(Some("http://captcha-proxy.example:8080".to_string())),
            ),
            Ok(app_proxy)
        );
    }

    #[test]
    fn acquiring_a_second_run_is_rejected_and_the_guard_releases() {
        let scheduler = TaskScheduler::new();
        let (guard, abort, _notify) = scheduler.acquire_run("task-a").expect("first run");
        assert!(scheduler.is_running("task-a"));
        assert!(scheduler.running_ids().contains("task-a"));
        assert!(scheduler.acquire_run("task-a").is_err());

        assert!(!abort.load(Ordering::SeqCst));
        drop(guard);
        assert!(!scheduler.is_running("task-a"));
        assert!(scheduler.acquire_run("task-a").is_ok());
    }

    #[test]
    fn stop_task_signals_abort_and_requires_a_running_task() {
        let scheduler = TaskScheduler::new();
        let (guard, abort, _notify) = scheduler.acquire_run("task-a").expect("run");
        scheduler.stop_task("task-a").expect("stop");
        assert!(abort.load(Ordering::SeqCst));
        drop(guard);
        assert!(scheduler.stop_task("task-a").is_err());
    }

    #[tokio::test]
    async fn sandbox_execution_records_a_successful_run() {
        let (manager, _dir) = test_manager();
        let task_id = save_demo_task(&manager);

        let outcome = execute_scheduled_task(manager.clone(), None, &task_id, "manual", None)
            .await
            .expect("execute");
        assert_eq!(outcome.status, "success");
        assert!(outcome.success);

        let runs = runs::list_runs(manager.paths(), &task_id, 10).expect("runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].trigger, "manual");
        assert_eq!(runs[0].status, "success");
        assert!(!manager.tasks().is_running(&task_id));

        let record = store::get_task_record(manager.db(), &task_id)
            .expect("record")
            .expect("exists");
        assert_eq!(record.last_status.as_deref(), Some("success"));
        assert!(record.last_run_at.is_some());
        assert!(record.next_run_at.is_some());
    }

    #[tokio::test]
    async fn concurrent_execution_of_the_same_task_is_rejected() {
        let (manager, _dir) = test_manager();
        let task_id = save_demo_task(&manager);
        let (guard, _abort, _notify) = manager.tasks().acquire_run(&task_id).expect("claim");

        let error = execute_scheduled_task(manager.clone(), None, &task_id, "manual", None)
            .await
            .unwrap_err();
        assert!(error.contains("already running"), "{error}");
        drop(guard);
    }

    #[test]
    fn disabled_scripts_and_missing_plugins_do_not_run() {
        let (manager, _dir) = test_manager();
        let task_id = save_demo_task(&manager);
        let record = store::get_task_record(manager.db(), &task_id)
            .unwrap()
            .unwrap();
        assert!(task_owner_enabled(&manager, &record));

        store::patch_script(manager.db(), "demo", Some(false), None).unwrap();
        assert!(!task_owner_enabled(&manager, &record));

        let mut record = record;
        record.source = TaskSource::Manifest;
        record.plugin_id = Some("missing-plugin".to_string());
        assert!(!task_owner_enabled(&manager, &record));
    }

    fn post_state(consecutive_failures: u32, max_retries: u32) -> store::TaskExecutionPostState {
        store::TaskExecutionPostState {
            task_name: "Demo task".to_string(),
            notify_allowed: true,
            notify_on_failure: true,
            is_failure: true,
            will_retry: false,
            retry_attempt: 0,
            max_retries,
            retry_delay_minutes: 10,
            consecutive_failures,
        }
    }

    #[test]
    fn failure_notification_body_redacts_error_and_notes_exhausted_retries() {
        let outcome = TaskExecutionOutcome {
            success: false,
            status: "failed".to_string(),
            error: Some("authorization: Bearer abcdefghijklmnop failed".to_string()),
            message: Some("fallback message".to_string()),
            ..Default::default()
        };
        let body = failure_notification_body(&post_state(3, 2), &outcome, 1234);
        assert!(!body.contains("abcdefghijklmnop"), "{body}");
        assert!(body.contains("failed"), "{body}");
        assert!(!body.contains("fallback message"), "{body}");
        assert!(body.contains("Duration: 1234 ms"), "{body}");
        assert!(body.contains("Consecutive failures: 3"), "{body}");
        assert!(body.contains("All 2 retries were exhausted."), "{body}");

        // Without retries there is no exhaustion note, and the message is used
        // when no error is recorded.
        let outcome = TaskExecutionOutcome {
            success: false,
            status: "failed".to_string(),
            error: None,
            message: Some("plain failure".to_string()),
            ..Default::default()
        };
        let body = failure_notification_body(&post_state(1, 0), &outcome, 10);
        assert!(body.contains("plain failure"), "{body}");
        assert!(!body.contains("retries were exhausted"), "{body}");

        // Long details are truncated.
        let long_error = "x".repeat(1000);
        let outcome = TaskExecutionOutcome {
            success: false,
            status: "failed".to_string(),
            error: Some(long_error),
            ..Default::default()
        };
        let body = failure_notification_body(&post_state(1, 0), &outcome, 5);
        assert!(
            !body.contains(&"x".repeat(FAILURE_NOTIFY_DETAIL_CHARS + 1)),
            "{body}"
        );
    }
}
