//! Task-level persistent built-in browser session.
//!
//! A task that declares `browserCapture` gets its own isolated, persistent
//! WebView window (`task-browser-<sha16>`). The user signs in once; closing the
//! window captures the target host's cookies, the page user agent and selected
//! `localStorage` entries, then runs the declared `onCaptureAction` through the
//! normal task sandbox with `ctx.browserSession`.
//!
//! The window label is deliberately absent from `capabilities/default.json`,
//! so the loaded third-party page has zero Tauri command access. Navigation is
//! restricted to `http`/`https`.
//!
//! All window creation/teardown takes the shared
//! [`crate::mini_browser::native_webview_lock`] to avoid the Windows WebView2
//! re-entrancy hang, and cookie reads run on a blocking thread with a timeout
//! because `WebviewWindow::cookies` deadlocks when called synchronously on
//! Windows.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Status of one task's built-in browser session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBrowserStatusView {
    pub open: bool,
    pub has_profile: bool,
    pub supported: bool,
    pub url: Option<String>,
}

/// Read-only capture payload handed to task scripts as `ctx.browserSession`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBrowserSessionPayload {
    pub cookie: String,
    pub cf_clearance: Option<String>,
    pub user_agent: String,
    pub local_storage: BTreeMap<String, String>,
    pub capture_mode: String,
}

#[cfg(feature = "desktop")]
mod imp {
    use std::collections::{BTreeMap, HashMap};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Duration;

    use serde::Deserialize;
    use serde_json::{json, Value};
    use tauri::{Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
    use url::Url;

    use crate::host::AppHandle;
    use crate::http_client::ProxyMode;
    use crate::mini_browser::{native_webview_lock, normalise_browser_url, settle_main_thread};
    use crate::plugins::paths::task_hash_prefix;
    use crate::plugins::store as plugin_store;
    use crate::plugins::PluginManagerState;

    use super::super::commands::TaskRunResponse;
    use super::super::scheduler;
    use super::super::store;
    use super::super::types::{
        ScheduledTaskRecord, TaskBrowserCaptureConfig, TaskFieldDef, TaskSource,
    };
    use super::{TaskBrowserSessionPayload, TaskBrowserStatusView};

    type TaskWindow = WebviewWindow<tauri::Wry>;

    const WINDOW_LABEL_PREFIX: &str = "task-browser-";
    const WINDOW_TITLE_SUFFIX: &str = " — 登录后关闭窗口自动同步";
    const WINDOW_WIDTH: f64 = 1080.0;
    const WINDOW_HEIGHT: f64 = 760.0;

    const COOKIE_READ_TIMEOUT: Duration = Duration::from_secs(10);
    const PAGE_STATE_READ_TIMEOUT: Duration = Duration::from_secs(5);
    const MAX_CAPTURE_COOKIES: usize = 64;
    const MAX_CAPTURE_COOKIE_HEADER_BYTES: usize = 16 * 1024;
    const MAX_CAPTURE_STORAGE_VALUE_BYTES: usize = 16 * 1024;
    const MAX_CAPTURE_STORAGE_TOTAL_BYTES: usize = 64 * 1024;
    const MAX_ENTRY_PATH_CHARS: usize = 256;
    const MAX_USER_AGENT_CHARS: usize = 512;

    /// Bounded retry budget for deleting a profile directory, matching the
    /// mini browser: Windows keeps WebView2's files locked briefly after its
    /// window is destroyed.
    const PROFILE_CLEAR_ATTEMPTS: u32 = 20;
    const PROFILE_CLEAR_RETRY_DELAY: Duration = Duration::from_millis(50);

    struct ActiveSession {
        task_id: String,
        base_url: String,
        entry_path: String,
        target_host: String,
        capture: TaskBrowserCaptureConfig,
        current_url: Arc<Mutex<Option<String>>>,
        /// Unsaved drawer form values forwarded at open time so closing the
        /// window directly auto-syncs with the same draft the modal would use.
        draft_values: Mutex<BTreeMap<String, Value>>,
        /// `status` or `cookie_only`; selects the capture mode used by the
        /// close-window auto-sync.
        capture_mode: Mutex<String>,
        skip_auto_sync: AtomicBool,
        closing: AtomicBool,
    }

    #[derive(Default, Deserialize)]
    #[serde(rename_all = "camelCase", default)]
    struct PageState {
        user_agent: String,
        local_storage: BTreeMap<String, String>,
    }

    struct CookieCandidate {
        rank: (u8, usize, i64),
        value: String,
    }

    fn window_label(task_id: &str) -> String {
        format!("{WINDOW_LABEL_PREFIX}{}", task_hash_prefix(task_id))
    }

    fn session_map() -> &'static Mutex<HashMap<String, Arc<ActiveSession>>> {
        static SESSIONS: OnceLock<Mutex<HashMap<String, Arc<ActiveSession>>>> = OnceLock::new();
        SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn lock_sessions() -> std::sync::MutexGuard<'static, HashMap<String, Arc<ActiveSession>>> {
        session_map()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn insert_session(label: &str, session: Arc<ActiveSession>) {
        lock_sessions().insert(label.to_string(), session);
    }

    fn get_session(label: &str) -> Option<Arc<ActiveSession>> {
        lock_sessions().get(label).cloned()
    }

    fn remove_session(label: &str) {
        lock_sessions().remove(label);
    }

    fn task_browser_capture(
        manager: &PluginManagerState,
        record: &ScheduledTaskRecord,
    ) -> Result<TaskBrowserCaptureConfig, String> {
        match record.source {
            TaskSource::Script => {
                let script_id = record
                    .script_id
                    .as_deref()
                    .ok_or_else(|| "The task has no scriptId".to_string())?;
                let script = store::get_script(manager.db(), script_id)?
                    .ok_or_else(|| format!("Task script '{script_id}' was not found"))?;
                script
                    .browser_capture
                    .ok_or_else(|| "This task does not declare browserCapture".to_string())
            }
            TaskSource::Manifest => {
                let plugin_id = record
                    .plugin_id
                    .as_deref()
                    .ok_or_else(|| "The task has no pluginId".to_string())?;
                let plugin = plugin_store::get_installed_plugin(manager.db(), plugin_id)?
                    .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
                plugin
                    .tasks
                    .into_iter()
                    .find(|task| Some(task.id.as_str()) == record.plugin_task_id.as_deref())
                    .and_then(|task| task.browser_capture)
                    .ok_or_else(|| "This task does not declare browserCapture".to_string())
            }
            TaskSource::Dynamic => {
                Err("This task does not declare browserCapture".to_string())
            }
        }
    }

    fn task_fields(
        manager: &PluginManagerState,
        record: &ScheduledTaskRecord,
    ) -> Vec<TaskFieldDef> {
        match record.source {
            TaskSource::Script => record
                .script_id
                .as_deref()
                .and_then(|id| store::get_script(manager.db(), id).ok().flatten())
                .map(|script| script.fields)
                .unwrap_or_default(),
            TaskSource::Manifest => {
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
            TaskSource::Dynamic => Vec::new(),
        }
    }

    fn resolve_base_url(
        record: &ScheduledTaskRecord,
        fields: &[TaskFieldDef],
        url_field: &str,
        draft_base_url: Option<&str>,
    ) -> Result<String, String> {
        let raw = draft_base_url
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| {
                record
                    .values
                    .get(url_field)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                fields
                    .iter()
                    .find(|field| field.key == url_field)
                    .and_then(|field| field.default_value.as_ref())
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            })
            .ok_or_else(|| format!("The task field '{url_field}' is not configured"))?;
        normalise_browser_url(&raw)
    }

    fn resolve_entry_path(
        capture: &TaskBrowserCaptureConfig,
        override_path: Option<&str>,
    ) -> Result<String, String> {
        let raw = override_path
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(capture.entry_path.as_str());
        if raw.is_empty()
            || !raw.starts_with('/')
            || raw.chars().count() > MAX_ENTRY_PATH_CHARS
            || raw.chars().any(char::is_control)
            || raw.contains("..")
        {
            return Err("Invalid browser entry path".to_string());
        }
        Ok(raw.to_string())
    }

    fn build_target_url(base_url: &str, entry_path: &str) -> Result<Url, String> {
        let combined = format!("{}{}", base_url.trim_end_matches('/'), entry_path);
        let url = Url::parse(&combined).map_err(|error| format!("Invalid browser URL: {error}"))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err("Browser URL must be an http or https address".to_string());
        }
        Ok(url)
    }

    /// Validate the optional capture mode requested at open time. Auto-sync on
    /// window close only distinguishes a drawer cookie sync from a status sync.
    fn normalize_open_capture_mode(raw: Option<&str>) -> Result<Option<&'static str>, String> {
        match raw.map(str::trim) {
            None | Some("") => Ok(None),
            Some("status") => Ok(Some("status")),
            Some("cookie_only") => Ok(Some("cookie_only")),
            Some(other) => Err(format!("Invalid browser capture mode: {other}")),
        }
    }

    /// Whether an already-open window still targets the same site and capture
    /// configuration. Reusing it for a different site would capture the old
    /// site's cookies for the new host.
    fn session_matches_target(
        session: &ActiveSession,
        base_url: &str,
        entry_path: &str,
        target_host: &str,
        target_url: &Url,
        capture: &TaskBrowserCaptureConfig,
    ) -> bool {
        if session.base_url != base_url
            || session.entry_path != entry_path
            || session.target_host != target_host
            || session.capture != *capture
        {
            return false;
        }
        let Ok(session_base) = Url::parse(&session.base_url) else {
            return false;
        };
        session_base.origin().ascii_serialization() == target_url.origin().ascii_serialization()
            && target_url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(target_host))
    }

    async fn resolve_window_proxy(
        manager: &PluginManagerState,
        record: &ScheduledTaskRecord,
    ) -> Option<Url> {
        let follow_app_proxy = match plugin_store::get_plugin_settings(manager.db()) {
            Ok(settings) => settings.follow_app_proxy,
            Err(error) => {
                log::warn!(
                    "Failed to read plugin settings for task {} proxy: {error}",
                    record.id
                );
                true
            }
        };
        match scheduler::resolve_task_proxy(
            manager.db(),
            follow_app_proxy,
            record.proxy_selection.as_ref(),
        )
        .await
        {
            Ok((ProxyMode::Custom, raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return None;
                }
                match Url::parse(trimmed) {
                    Ok(url) if matches!(url.scheme(), "http" | "https" | "socks5") => Some(url),
                    Ok(_) => None,
                    Err(error) => {
                        log::warn!(
                            "Ignoring invalid custom proxy for task {}: {error}",
                            record.id
                        );
                        None
                    }
                }
            }
            Ok(_) => None,
            Err(error) => {
                log::warn!("Failed to resolve proxy for task {}: {error}", record.id);
                None
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn macos_data_store_identifier(task_id: &str) -> [u8; 16] {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(task_id.as_bytes());
        let mut identifier = [0u8; 16];
        identifier.copy_from_slice(&digest[..16]);
        identifier
    }

    fn register_close_handler(
        app: AppHandle,
        manager: PluginManagerState,
        window: &TaskWindow,
        session: Arc<ActiveSession>,
        label: String,
    ) {
        let window_for_event = window.clone();
        window.on_window_event(move |event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if session.skip_auto_sync.load(Ordering::SeqCst) {
                    remove_session(&label);
                    return;
                }
                if session.closing.swap(true, Ordering::SeqCst) {
                    api.prevent_close();
                    return;
                }
                api.prevent_close();
                let app = app.clone();
                let manager = manager.clone();
                let window = window_for_event.clone();
                let session = session.clone();
                let label = label.clone();
                tauri::async_runtime::spawn(async move {
                    finish_and_sync(&app, &manager, &window, &session, &label).await;
                });
            }
            tauri::WindowEvent::Destroyed => {
                remove_session(&label);
            }
            _ => {}
        });
    }

    pub async fn open(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: String,
        draft_base_url: Option<String>,
        entry_path: Option<String>,
        draft_values: Option<BTreeMap<String, Value>>,
        capture_mode: Option<String>,
    ) -> Result<TaskBrowserStatusView, String> {
        let task_id = task_id.trim().to_string();
        if task_id.is_empty() {
            return Err("Task id cannot be empty".to_string());
        }
        let requested_capture_mode = normalize_open_capture_mode(capture_mode.as_deref())?;
        let record = store::get_task_record(manager.db(), &task_id)?
            .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
        let capture = task_browser_capture(manager, &record)?;
        let fields = task_fields(manager, &record);
        let base_url = resolve_base_url(
            &record,
            &fields,
            &capture.url_field,
            draft_base_url.as_deref(),
        )?;
        let entry_path = resolve_entry_path(&capture, entry_path.as_deref())?;
        let target_url = build_target_url(&base_url, &entry_path)?;
        let target_host = target_url
            .host_str()
            .ok_or_else(|| "Browser URL has no host".to_string())?
            .to_ascii_lowercase();
        let label = window_label(&task_id);
        let profile_dir = manager.paths().task_browser_profile_dir(&task_id);
        let proxy_url = resolve_window_proxy(manager, &record).await;

        let _guard = native_webview_lock().await;
        if let Some(window) = app.get_webview_window(&label) {
            match get_session(&label) {
                Some(session)
                    if session_matches_target(
                        &session,
                        &base_url,
                        &entry_path,
                        &target_host,
                        &target_url,
                        &capture,
                    ) =>
                {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                    if let Some(values) = draft_values {
                        if let Ok(mut guard) = session.draft_values.lock() {
                            *guard = values;
                        }
                    }
                    if let Some(mode) = requested_capture_mode {
                        if let Ok(mut guard) = session.capture_mode.lock() {
                            *guard = mode.to_string();
                        }
                    }
                    let url = session
                        .current_url
                        .lock()
                        .ok()
                        .and_then(|guard| guard.clone())
                        .or_else(|| Some(target_url.to_string()));
                    return Ok(TaskBrowserStatusView {
                        open: true,
                        has_profile: profile_dir.is_dir(),
                        supported: true,
                        url,
                    });
                }
                // The task now points at another site (or capture config):
                // drop the old window and session without auto-sync and
                // rebuild below for the new target.
                Some(session) => destroy_window_locked(app, &window, &session, &label).await,
                None => destroy_untracked_window_locked(app, &window, &label).await,
            }
        }
        if let Err(error) = std::fs::create_dir_all(&profile_dir) {
            log::warn!(
                "Failed to create the built-in browser profile directory {}: {error}",
                profile_dir.display()
            );
        }

        let current_url = Arc::new(Mutex::new(Some(target_url.to_string())));
        let nav_url = current_url.clone();
        let title = format!("{}{WINDOW_TITLE_SUFFIX}", record.name);
        let mut builder = WebviewWindowBuilder::new(
            app,
            &label,
            WebviewUrl::External(target_url.clone()),
        )
        .title(title)
        .inner_size(WINDOW_WIDTH, WINDOW_HEIGHT)
        .center()
        .on_navigation(move |url| {
            if matches!(url.scheme(), "http" | "https") {
                if let Ok(mut guard) = nav_url.lock() {
                    *guard = Some(url.to_string());
                }
                true
            } else {
                false
            }
        });
        if let Some(proxy_url) = proxy_url {
            builder = builder.proxy_url(proxy_url);
        }
        #[cfg(target_os = "macos")]
        {
            builder = builder.data_store_identifier(macos_data_store_identifier(&task_id));
        }
        #[cfg(not(target_os = "macos"))]
        {
            builder = builder.data_directory(profile_dir.clone());
        }
        let window = builder
            .build()
            .map_err(|error| format!("Failed to open the built-in browser window: {error}"))?;
        let _ = window.set_focus();
        let session = Arc::new(ActiveSession {
            task_id: task_id.clone(),
            base_url,
            entry_path,
            target_host,
            capture,
            current_url,
            draft_values: Mutex::new(draft_values.unwrap_or_default()),
            capture_mode: Mutex::new(
                requested_capture_mode.unwrap_or("status").to_string(),
            ),
            skip_auto_sync: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        });
        insert_session(&label, session.clone());
        register_close_handler(app.clone(), manager.clone(), &window, session, label);
        Ok(TaskBrowserStatusView {
            open: true,
            has_profile: true,
            supported: true,
            url: Some(target_url.to_string()),
        })
    }

    pub async fn capture(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: String,
        mode: Option<String>,
        close_window: Option<bool>,
        draft_values: Option<BTreeMap<String, Value>>,
    ) -> Result<TaskRunResponse, String> {
        let task_id = task_id.trim().to_string();
        if task_id.is_empty() {
            return Err("Task id cannot be empty".to_string());
        }
        let record = store::get_task_record(manager.db(), &task_id)?
            .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
        let capture_config = task_browser_capture(manager, &record)?;
        let mode = mode.unwrap_or_else(|| "status".to_string());
        if !matches!(mode.as_str(), "status" | "checkin" | "cookie_only") {
            return Err(format!("Invalid browser capture mode: {mode}"));
        }
        let label = window_label(&task_id);
        let window = app
            .get_webview_window(&label)
            .ok_or_else(|| "The built-in browser is not open for this task".to_string())?;
        let session = get_session(&label)
            .ok_or_else(|| "The built-in browser session is not available".to_string())?;
        let payload = capture_browser_session(&window, &session, &mode).await?;
        let close_requested = close_window.unwrap_or(false);
        if close_requested {
            destroy_window(app, &window, &session, &label).await;
        }
        let session_value = serde_json::to_value(&payload)
            .map_err(|error| format!("Failed to encode the browser session: {error}"))?;
        let outcome = scheduler::execute_task_action_with_browser_session(
            manager.clone(),
            Some(app),
            &task_id,
            &capture_config.on_capture_action,
            draft_values.unwrap_or_default(),
            Some(session_value),
        )
        .await?;
        let mut task = store::get_task_view(manager.db(), manager.paths(), &task_id)?
            .ok_or_else(|| format!("Scheduled task '{task_id}' was not found"))?;
        if manager.tasks().is_running(&task.id) {
            task.last_status = Some("running".to_string());
        }
        let _ = app.emit(
            "plugin-tasks-changed",
            json!({
                "taskId": task.id,
                "pluginId": task.plugin_id,
                "status": &outcome.status,
                "change": "browser-capture",
            }),
        );
        let open_after = !close_requested && app.get_webview_window(&label).is_some();
        let _ = app.emit(
            "plugin-tasks-browser-changed",
            json!({
                "taskId": &task_id,
                "open": open_after,
                "captured": true,
                "success": outcome.success,
                "message": &outcome.message,
                "error": &outcome.error,
            }),
        );
        Ok(TaskRunResponse { outcome, task })
    }

    pub async fn close(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: String,
        auto_sync: Option<bool>,
    ) -> Result<(), String> {
        let task_id = task_id.trim().to_string();
        let label = window_label(&task_id);
        let auto_sync = auto_sync.unwrap_or(false);
        let Some(window) = app.get_webview_window(&label) else {
            remove_session(&label);
            return Ok(());
        };
        let session = get_session(&label);
        if auto_sync {
            if let Some(session) = session {
                // The window's `CloseRequested` handler and an IPC close can
                // race; only the caller that wins `closing` runs the capture
                // and action, so the on-capture action never fires twice.
                if session.closing.swap(true, Ordering::SeqCst) {
                    return Ok(());
                }
                finish_and_sync(app, manager, &window, &session, &label).await;
            } else {
                destroy_untracked_window(app, &window, &label).await;
                let _ = app.emit(
                    "plugin-tasks-browser-changed",
                    json!({ "taskId": &task_id, "open": false, "captured": false }),
                );
            }
        } else {
            match session {
                Some(session) => destroy_window(app, &window, &session, &label).await,
                None => destroy_untracked_window(app, &window, &label).await,
            }
            let _ = app.emit(
                "plugin-tasks-browser-changed",
                json!({ "taskId": &task_id, "open": false, "captured": false }),
            );
        }
        Ok(())
    }

    pub async fn clear(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: String,
    ) -> Result<(), String> {
        let task_id = task_id.trim().to_string();
        if task_id.is_empty() {
            return Err("Task id cannot be empty".to_string());
        }
        let label = window_label(&task_id);
        // Hold the shared webview lock for the whole clear so an `open` cannot
        // race the window teardown or recreate the profile directory while it
        // is being removed.
        let _guard = native_webview_lock().await;
        #[cfg(target_os = "macos")]
        let mut had_window = false;
        if let Some(window) = app.get_webview_window(&label) {
            #[cfg(target_os = "macos")]
            {
                had_window = true;
                let _ = window.clear_all_browsing_data();
                // The clear is queued on the main thread; let it run before
                // tearing the window down.
                settle_main_thread(app).await;
            }
            match get_session(&label) {
                Some(session) => destroy_window_locked(app, &window, &session, &label).await,
                None => destroy_untracked_window_locked(app, &window, &label).await,
            }
        }
        #[cfg(target_os = "macos")]
        if !had_window {
            clear_macos_data_store(app, &task_id, &label).await;
        }
        let directory = manager.paths().task_browser_profile_dir(&task_id);
        remove_profile_directory_with_retry(&directory).await?;
        let _ = app.emit(
            "plugin-tasks-browser-changed",
            json!({ "taskId": &task_id, "open": false, "captured": false }),
        );
        Ok(())
    }

    /// Mark a task's active browser session as being deleted.
    ///
    /// Runs synchronously before the task record is removed: a synchronous
    /// Tauri command runs on the main thread that also drives the webview
    /// event loop, so it cannot await the native teardown. Setting the flags
    /// first guarantees a window closed in the meantime can never auto-sync.
    pub fn prepare_delete(task_id: &str) {
        let task_id = task_id.trim();
        let label = window_label(task_id);
        if let Some(session) = get_session(&label) {
            session.skip_auto_sync.store(true, Ordering::SeqCst);
            session.closing.store(true, Ordering::SeqCst);
        }
    }

    /// Best-effort teardown after a task was deleted: destroy any built-in
    /// browser window (without auto-sync) and remove its persistent profile
    /// directory once Windows has released the WebView2 file handles.
    pub async fn cleanup_after_delete(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: String,
    ) {
        let task_id = task_id.trim().to_string();
        if task_id.is_empty() {
            return;
        }
        let label = window_label(&task_id);
        let mut had_window = false;
        {
            let _guard = native_webview_lock().await;
            if let Some(session) = get_session(&label) {
                session.skip_auto_sync.store(true, Ordering::SeqCst);
                session.closing.store(true, Ordering::SeqCst);
            }
            if let Some(window) = app.get_webview_window(&label) {
                had_window = true;
                #[cfg(target_os = "macos")]
                {
                    let _ = window.clear_all_browsing_data();
                    settle_main_thread(app).await;
                }
                let _ = window.destroy();
                remove_session(&label);
                settle_main_thread(app).await;
            } else {
                remove_session(&label);
            }
            #[cfg(target_os = "macos")]
            if !had_window {
                clear_macos_data_store(app, &task_id, &label).await;
            }
        }
        let directory = manager.paths().task_browser_profile_dir(&task_id);
        if let Err(error) = remove_profile_directory_with_retry(&directory).await {
            log::warn!(
                "Failed to delete built-in browser profile {} for task {task_id}: {error}",
                directory.display()
            );
        }
        if had_window {
            let _ = app.emit(
                "plugin-tasks-browser-changed",
                json!({ "taskId": &task_id, "open": false, "captured": false }),
            );
        }
    }

    /// Delete a profile directory with bounded retries: Windows keeps
    /// WebView2's files locked briefly after its window is destroyed.
    async fn remove_profile_directory_with_retry(
        directory: &std::path::Path,
    ) -> Result<(), String> {
        let mut last_error = None;
        for attempt in 0..PROFILE_CLEAR_ATTEMPTS {
            match std::fs::remove_dir_all(directory) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => {
                    last_error = Some(error);
                    if attempt + 1 < PROFILE_CLEAR_ATTEMPTS {
                        tokio::time::sleep(PROFILE_CLEAR_RETRY_DELAY).await;
                    }
                }
            }
        }
        Err(format!(
            "Failed to clear the browser profile: {}",
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "the directory is still in use".to_string())
        ))
    }

    /// On macOS the persistent login state lives in the `WKWebsiteDataStore`
    /// selected by `data_store_identifier`, not in a profile directory. When
    /// no window is open, briefly open a hidden webview bound to the same
    /// data store to clear it, then destroy that webview.
    #[cfg(target_os = "macos")]
    async fn clear_macos_data_store(app: &AppHandle, task_id: &str, label: &str) {
        let blank_url = match Url::parse("about:blank") {
            Ok(url) => url,
            Err(error) => {
                log::warn!(
                    "Failed to build the blank URL for clearing the macOS browser profile: {error}"
                );
                return;
            }
        };
        let temporary_label = format!("{label}-clear");
        let builder =
            WebviewWindowBuilder::new(app, &temporary_label, WebviewUrl::External(blank_url))
                .visible(false)
                .data_store_identifier(macos_data_store_identifier(task_id));
        match builder.build() {
            Ok(window) => {
                let _ = window.clear_all_browsing_data();
                // Let the queued clear run on the main thread before tearing
                // the temporary webview down.
                settle_main_thread(app).await;
                let _ = window.destroy();
                settle_main_thread(app).await;
            }
            Err(error) => {
                log::warn!(
                    "Failed to open a temporary webview to clear the macOS browser profile for task {task_id}: {error}"
                );
            }
        }
    }

    pub async fn status(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: String,
    ) -> Result<TaskBrowserStatusView, String> {
        let task_id = task_id.trim().to_string();
        let label = window_label(&task_id);
        let open = app.get_webview_window(&label).is_some();
        let url = if open {
            get_session(&label).and_then(|session| {
                session
                    .current_url
                    .lock()
                    .ok()
                    .and_then(|guard| guard.clone())
            })
        } else {
            None
        };
        Ok(TaskBrowserStatusView {
            open,
            has_profile: manager.paths().task_browser_profile_dir(&task_id).is_dir(),
            supported: true,
            url,
        })
    }

    /// Destroy a tracked window while the caller already holds the shared
    /// webview lock. Waits for the queued teardown to run before returning so
    /// a following rebuild cannot meet a half-dead webview.
    async fn destroy_window_locked(
        app: &AppHandle,
        window: &TaskWindow,
        session: &ActiveSession,
        label: &str,
    ) {
        session.skip_auto_sync.store(true, Ordering::SeqCst);
        let _ = window.destroy();
        remove_session(label);
        settle_main_thread(app).await;
    }

    async fn destroy_window(
        app: &AppHandle,
        window: &TaskWindow,
        session: &ActiveSession,
        label: &str,
    ) {
        let _guard = native_webview_lock().await;
        destroy_window_locked(app, window, session, label).await;
    }

    async fn destroy_untracked_window_locked(app: &AppHandle, window: &TaskWindow, label: &str) {
        let _ = window.destroy();
        remove_session(label);
        settle_main_thread(app).await;
    }

    async fn destroy_untracked_window(app: &AppHandle, window: &TaskWindow, label: &str) {
        let _guard = native_webview_lock().await;
        destroy_untracked_window_locked(app, window, label).await;
    }

    async fn finish_and_sync(
        app: &AppHandle,
        manager: &PluginManagerState,
        window: &TaskWindow,
        session: &Arc<ActiveSession>,
        label: &str,
    ) {
        session.closing.store(true, Ordering::SeqCst);
        let capture_mode = session
            .capture_mode
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| "status".to_string());
        let capture_result = capture_browser_session(window, session, &capture_mode).await;
        destroy_window(app, window, session, label).await;
        let task_id = session.task_id.clone();
        match capture_result {
            Ok(payload) if !payload.cookie.trim().is_empty() => {
                let action_id = session.capture.on_capture_action.clone();
                let session_value = serde_json::to_value(&payload).ok();
                let draft_values = session
                    .draft_values
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                match scheduler::execute_task_action_with_browser_session(
                    manager.clone(),
                    Some(app),
                    &task_id,
                    &action_id,
                    draft_values,
                    session_value,
                )
                .await
                {
                    Ok(outcome) => {
                        let _ = app.emit(
                            "plugin-tasks-browser-changed",
                            json!({
                                "taskId": &task_id,
                                "open": false,
                                "captured": true,
                                "success": outcome.success,
                                "message": &outcome.message,
                                "error": &outcome.error,
                            }),
                        );
                        emit_tasks_changed_for_sync(app, manager, &task_id, &outcome.status);
                    }
                    Err(error) => {
                        let _ = app.emit(
                            "plugin-tasks-browser-changed",
                            json!({
                                "taskId": &task_id,
                                "open": false,
                                "captured": true,
                                "success": false,
                                "error": error,
                            }),
                        );
                        emit_tasks_changed_for_sync(app, manager, &task_id, "failed");
                    }
                }
            }
            Ok(_) => {
                let _ = app.emit(
                    "plugin-tasks-browser-changed",
                    json!({ "taskId": &task_id, "open": false, "captured": false }),
                );
            }
            Err(error) => {
                log::warn!(
                    "Failed to capture the built-in browser session for task {task_id}: {error}"
                );
                let _ = app.emit(
                    "plugin-tasks-browser-changed",
                    json!({ "taskId": &task_id, "open": false, "captured": false }),
                );
            }
        }
    }

    fn emit_tasks_changed_for_sync(
        app: &AppHandle,
        manager: &PluginManagerState,
        task_id: &str,
        status: &str,
    ) {
        let plugin_id = store::get_task_record(manager.db(), task_id)
            .ok()
            .flatten()
            .and_then(|record| record.plugin_id);
        let _ = app.emit(
            "plugin-tasks-changed",
            json!({
                "taskId": task_id,
                "pluginId": plugin_id,
                "status": status,
                "change": "browser-sync",
            }),
        );
    }

    async fn capture_browser_session(
        window: &TaskWindow,
        session: &ActiveSession,
        mode: &str,
    ) -> Result<TaskBrowserSessionPayload, String> {
        let window_for_cookies = window.clone();
        let cookies = match tokio::time::timeout(
            COOKIE_READ_TIMEOUT,
            tokio::task::spawn_blocking(move || window_for_cookies.cookies()),
        )
        .await
        {
            Ok(Ok(Ok(cookies))) => cookies,
            Ok(Ok(Err(error))) => {
                return Err(format!("Failed to read browser cookies: {error}"));
            }
            Ok(Err(error)) => {
                return Err(format!("Failed to read browser cookies: {error}"));
            }
            Err(_) => return Err("Timed out reading browser cookies".to_string()),
        };
        let (cookie, cf_clearance) = build_cookie_header(&cookies, &session.target_host);

        let base = Url::parse(&session.base_url)
            .map_err(|error| format!("Invalid task base URL: {error}"))?;
        let expected_origin = base.origin().ascii_serialization();
        let script =
            build_page_state_script(&expected_origin, &session.capture.local_storage_keys);
        let page_state = match eval_json_with_timeout(window, script, PAGE_STATE_READ_TIMEOUT)
            .await
        {
            Ok(value) => serde_json::from_value::<PageState>(value).unwrap_or_default(),
            Err(error) => {
                log::warn!(
                    "Failed to read page state from the built-in browser for task {}: {error}",
                    session.task_id
                );
                PageState::default()
            }
        };
        let user_agent: String = page_state
            .user_agent
            .chars()
            .filter(|character| !character.is_control())
            .take(MAX_USER_AGENT_CHARS)
            .collect();
        let mut local_storage = BTreeMap::new();
        let mut storage_bytes = 0usize;
        for key in &session.capture.local_storage_keys {
            let Some(value) = page_state.local_storage.get(key) else {
                continue;
            };
            if value.len() > MAX_CAPTURE_STORAGE_VALUE_BYTES {
                continue;
            }
            if storage_bytes + value.len() > MAX_CAPTURE_STORAGE_TOTAL_BYTES {
                break;
            }
            storage_bytes += value.len();
            local_storage.insert(key.clone(), value.clone());
        }
        Ok(TaskBrowserSessionPayload {
            cookie,
            cf_clearance,
            user_agent,
            local_storage,
            capture_mode: mode.to_string(),
        })
    }

    fn build_cookie_header(
        cookies: &[tauri::webview::Cookie<'static>],
        target_host: &str,
    ) -> (String, Option<String>) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        let mut chosen: BTreeMap<String, CookieCandidate> = BTreeMap::new();
        for cookie in cookies {
            let name = cookie.name();
            let value = cookie.value();
            let Some(raw_domain) = cookie.domain() else {
                continue;
            };
            let domain = raw_domain
                .trim()
                .trim_start_matches('.')
                .to_ascii_lowercase();
            if name.is_empty() || value.is_empty() || domain.is_empty() {
                continue;
            }
            if [name, value, domain.as_str(), cookie.path().unwrap_or("")]
                .iter()
                .any(|part| part.chars().any(char::is_control))
            {
                continue;
            }
            if !cookie_domain_matches(&domain, target_host) {
                continue;
            }
            let expires = cookie.expires_datetime();
            if let Some(expires) = expires {
                if expires.unix_timestamp() <= now {
                    continue;
                }
            }
            if let Some(max_age) = cookie.max_age() {
                if max_age.whole_seconds() <= 0 {
                    continue;
                }
            }
            let exact_host = u8::from(domain == target_host);
            let path_len = cookie.path().map(str::len).unwrap_or(0);
            let expires_rank = expires
                .map(|value| value.unix_timestamp())
                .unwrap_or(i64::MAX);
            let rank = (exact_host, path_len, expires_rank);
            let replace = chosen
                .get(name)
                .map(|existing| rank > existing.rank)
                .unwrap_or(true);
            if replace {
                chosen.insert(
                    name.to_string(),
                    CookieCandidate {
                        rank,
                        value: value.to_string(),
                    },
                );
            }
        }

        let cf_clearance = chosen
            .get("cf_clearance")
            .map(|candidate| candidate.value.clone())
            .filter(|value| !value.is_empty());
        let mut header = String::new();
        let mut count = 0usize;
        for (name, candidate) in &chosen {
            if count >= MAX_CAPTURE_COOKIES {
                break;
            }
            let pair = format!("{name}={}", candidate.value);
            let extra = if header.is_empty() {
                pair.len()
            } else {
                pair.len() + 2
            };
            if header.len() + extra > MAX_CAPTURE_COOKIE_HEADER_BYTES {
                break;
            }
            if !header.is_empty() {
                header.push_str("; ");
            }
            header.push_str(&pair);
            count += 1;
        }
        (header, cf_clearance)
    }

    fn cookie_domain_matches(domain: &str, target_host: &str) -> bool {
        domain == target_host || target_host.ends_with(&format!(".{domain}"))
    }

    fn build_page_state_script(expected_origin: &str, keys: &[String]) -> String {
        let origin_json =
            serde_json::to_string(expected_origin).unwrap_or_else(|_| "\"\"".to_string());
        let keys_json = serde_json::to_string(keys).unwrap_or_else(|_| "[]".to_string());
        format!(
            r#"(function () {{
  var out = {{ userAgent: '', localStorage: {{}} }};
  try {{ out.userAgent = String(navigator.userAgent || ''); }} catch (e) {{}}
  try {{
    if (String(location.origin) === {origin_json}) {{
      var keys = {keys_json};
      var storage = {{}};
      for (var i = 0; i < keys.length; i++) {{
        try {{
          var value = window.localStorage.getItem(keys[i]);
          if (value !== null) storage[keys[i]] = String(value);
        }} catch (e) {{}}
      }}
      out.localStorage = storage;
    }}
  }} catch (e) {{}}
  return JSON.stringify(out);
}})()"#
        )
    }

    async fn eval_json_with_timeout(
        window: &TaskWindow,
        js: String,
        timeout: Duration,
    ) -> Result<Value, String> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        window
            .eval_with_callback(js, move |raw| {
                let _ = tx.send(raw);
            })
            .map_err(|error| format!("Failed to evaluate the browser script: {error}"))?;
        let raw = tokio::time::timeout(timeout, rx.recv())
            .await
            .map_err(|_| "Timed out reading the browser page state".to_string())?
            .ok_or_else(|| "The browser page closed before returning its state".to_string())?;
        parse_eval_json(&raw)
            .ok_or_else(|| "The browser page returned an invalid state payload".to_string())
    }

    fn parse_eval_json(raw: &str) -> Option<Value> {
        let value: Value = serde_json::from_str(raw).ok()?;
        match value {
            Value::String(inner) => serde_json::from_str(&inner).ok(),
            other => Some(other),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn cookie(name: &str, value: &str, domain: &str, path: &str) -> tauri::webview::Cookie<'static> {
            let mut cookie = tauri::webview::Cookie::new(name.to_string(), value.to_string());
            cookie.set_domain(domain.to_string());
            cookie.set_path(path.to_string());
            cookie
        }

        #[test]
        fn cookie_header_keeps_only_target_host_cookies_and_prefers_exact_path() {
            let cookies = vec![
                cookie("session", "parent-root", "example.com", "/"),
                cookie("session", "exact-console", "console.example.com", "/console"),
                cookie("session", "parent-console", ".example.com", "/console"),
                cookie("foreign", "other-host", "evil-example.com", "/"),
                cookie("cf_clearance", "clear-value", ".example.com", "/"),
                {
                    let mut expired = cookie("expired", "old", "console.example.com", "/");
                    let past = tauri::webview::cookie::time::OffsetDateTime::now_utc()
                        - tauri::webview::cookie::time::Duration::hours(1);
                    expired.set_expires(past);
                    expired
                },
                {
                    let mut max_age_expired =
                        cookie("max-age-expired", "old", "console.example.com", "/");
                    max_age_expired
                        .set_max_age(tauri::webview::cookie::time::Duration::seconds(-10));
                    max_age_expired
                },
                cookie("", "empty-name", "console.example.com", "/"),
            ];
            let (header, cf_clearance) =
                build_cookie_header(&cookies, "console.example.com");
            assert_eq!(
                header,
                "cf_clearance=clear-value; session=exact-console"
            );
            assert_eq!(cf_clearance.as_deref(), Some("clear-value"));
        }

        #[test]
        fn cookie_header_respects_count_and_size_limits() {
            let mut cookies = Vec::new();
            for index in 0..(MAX_CAPTURE_COOKIES + 10) {
                cookies.push(cookie(
                    &format!("k{index:03}"),
                    "value",
                    "console.example.com",
                    "/",
                ));
            }
            let (header, _) = build_cookie_header(&cookies, "console.example.com");
            assert_eq!(header.split("; ").count(), MAX_CAPTURE_COOKIES);

            let big_value = "x".repeat(MAX_CAPTURE_COOKIE_HEADER_BYTES);
            let cookies = vec![
                cookie("a", &big_value, "console.example.com", "/"),
                cookie("b", "small", "console.example.com", "/"),
            ];
            let (header, _) = build_cookie_header(&cookies, "console.example.com");
            assert!(header.is_empty(), "oversized cookie header must be capped");
        }

        #[test]
        fn parse_eval_json_accepts_double_encoded_and_direct_objects() {
            let direct = r#"{"userAgent":"UA","localStorage":{"user":"u"}}"#;
            let encoded = serde_json::to_string(direct).unwrap();
            assert_eq!(parse_eval_json(direct).unwrap()["userAgent"], "UA");
            assert_eq!(parse_eval_json(&encoded).unwrap()["userAgent"], "UA");
            assert!(parse_eval_json("not json").is_none());
        }

        #[test]
        fn open_capture_mode_accepts_status_and_cookie_only() {
            assert_eq!(normalize_open_capture_mode(None).unwrap(), None);
            assert_eq!(normalize_open_capture_mode(Some("  ")).unwrap(), None);
            assert_eq!(
                normalize_open_capture_mode(Some(" status ")).unwrap(),
                Some("status")
            );
            assert_eq!(
                normalize_open_capture_mode(Some("cookie_only")).unwrap(),
                Some("cookie_only")
            );
            assert!(normalize_open_capture_mode(Some("checkin")).is_err());
            assert!(normalize_open_capture_mode(Some("other")).is_err());
        }

        #[test]
        fn entry_path_validation_rejects_traversal_and_control_characters() {
            let capture = TaskBrowserCaptureConfig::default();
            assert_eq!(
                resolve_entry_path(&capture, None).unwrap(),
                "/console".to_string()
            );
            for bad in ["console", "/a/../b", "/bad\npath", &format!("/{}", "a".repeat(300))] {
                assert!(
                    resolve_entry_path(&capture, Some(bad)).is_err(),
                    "expected {bad:?} to be rejected"
                );
            }
        }

        fn active_session(base_url: &str, entry_path: &str, target_host: &str) -> ActiveSession {
            ActiveSession {
                task_id: "task".to_string(),
                base_url: base_url.to_string(),
                entry_path: entry_path.to_string(),
                target_host: target_host.to_string(),
                capture: TaskBrowserCaptureConfig::default(),
                current_url: Arc::new(Mutex::new(None)),
                draft_values: Mutex::new(BTreeMap::new()),
                capture_mode: Mutex::new("status".to_string()),
                skip_auto_sync: AtomicBool::new(false),
                closing: AtomicBool::new(false),
            }
        }

        #[test]
        fn reused_window_requires_same_target_and_capture_config() {
            let session = active_session(
                "https://console.example.com",
                "/console",
                "console.example.com",
            );
            let capture = TaskBrowserCaptureConfig::default();
            let target_url = build_target_url("https://console.example.com", "/console").unwrap();
            assert!(session_matches_target(
                &session,
                "https://console.example.com",
                "/console",
                "console.example.com",
                &target_url,
                &capture,
            ));

            // Same site, different entry path rebuilds the window.
            assert!(!session_matches_target(
                &session,
                "https://console.example.com",
                "/admin",
                "console.example.com",
                &build_target_url("https://console.example.com", "/admin").unwrap(),
                &capture,
            ));

            // A different site never reuses the old session.
            assert!(!session_matches_target(
                &session,
                "https://other.example.com",
                "/console",
                "other.example.com",
                &build_target_url("https://other.example.com", "/console").unwrap(),
                &capture,
            ));

            // A changed capture config rebuilds so the new action/keys apply.
            let changed_capture = TaskBrowserCaptureConfig {
                on_capture_action: "checkin".to_string(),
                ..TaskBrowserCaptureConfig::default()
            };
            assert!(!session_matches_target(
                &session,
                "https://console.example.com",
                "/console",
                "console.example.com",
                &target_url,
                &changed_capture,
            ));
        }
    }
}

#[cfg(not(feature = "desktop"))]
mod imp {
    use std::collections::BTreeMap;

    use serde_json::Value;

    use crate::host::AppHandle;
    use crate::plugins::PluginManagerState;

    use super::super::commands::TaskRunResponse;
    use super::TaskBrowserStatusView;

    const UNSUPPORTED: &str = "Built-in task browser is only available in the desktop app";

    pub async fn open(
        _app: &AppHandle,
        _manager: &PluginManagerState,
        _task_id: String,
        _draft_base_url: Option<String>,
        _entry_path: Option<String>,
        _draft_values: Option<BTreeMap<String, Value>>,
        _capture_mode: Option<String>,
    ) -> Result<TaskBrowserStatusView, String> {
        Err(UNSUPPORTED.to_string())
    }

    pub async fn capture(
        _app: &AppHandle,
        _manager: &PluginManagerState,
        _task_id: String,
        _mode: Option<String>,
        _close_window: Option<bool>,
        _draft_values: Option<BTreeMap<String, Value>>,
    ) -> Result<TaskRunResponse, String> {
        Err(UNSUPPORTED.to_string())
    }

    pub async fn close(
        _app: &AppHandle,
        _manager: &PluginManagerState,
        _task_id: String,
        _auto_sync: Option<bool>,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    pub async fn clear(
        _app: &AppHandle,
        _manager: &PluginManagerState,
        _task_id: String,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.to_string())
    }

    pub fn prepare_delete(_task_id: &str) {}

    pub async fn cleanup_after_delete(
        _app: &AppHandle,
        _manager: &PluginManagerState,
        _task_id: String,
    ) {
    }

    pub async fn status(
        _app: &AppHandle,
        _manager: &PluginManagerState,
        _task_id: String,
    ) -> Result<TaskBrowserStatusView, String> {
        Ok(TaskBrowserStatusView {
            open: false,
            has_profile: false,
            supported: false,
            url: None,
        })
    }
}

pub use imp::{capture, cleanup_after_delete, clear, close, open, prepare_delete, status};
