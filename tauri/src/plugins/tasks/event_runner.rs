//! `event` task runner: hands one scheduled run to a plugin page.
//!
//! The host emits `plugin-task-trigger` with a fresh `runId`; the plugin page
//! answers through the Bridge with [`complete_event_run`]. A page that never
//! answers (closed tab, crashed renderer) is given up on after the task's own
//! timeout and reported as `skipped`, so the scheduler keeps ticking.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use crate::host::Emitter;
use tokio::sync::{oneshot, Notify};

use super::types::{ScheduledTaskRecord, TaskExecutionOutcome};

const MAX_MESSAGE_CHARS: usize = 1000;
const MAX_STATUS_ENTRIES: usize = 32;
const MAX_PATCH_FORM_ENTRIES: usize = 32;
const MAX_QR_TEXT_CHARS: usize = 4096;
const MAX_IMAGE_DATA_URL_BYTES: usize = 2 * 1024 * 1024;

/// One waiting event run. `plugin_id` lets the Bridge prove the page that
/// answers actually owns the run before the result is accepted.
struct PendingRun {
    plugin_id: Option<String>,
    sender: oneshot::Sender<TaskExecutionOutcome>,
}

static PENDING: OnceLock<Mutex<HashMap<String, PendingRun>>> = OnceLock::new();
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

fn pending() -> &'static Mutex<HashMap<String, PendingRun>> {
    PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock_pending() -> Result<std::sync::MutexGuard<'static, HashMap<String, PendingRun>>, String> {
    pending()
        .lock()
        .map_err(|_| "The event task registry is unavailable".to_string())
}

/// Normalize whatever a page sends back into a safe outcome.
///
/// The page is untrusted input: messages are truncated, statuses must be one
/// of the four known values, and QR / image payloads are size-checked.
pub fn sanitize_outcome(
    mut outcome: TaskExecutionOutcome,
    elapsed_ms: i64,
) -> TaskExecutionOutcome {
    if outcome.status.trim().is_empty() {
        outcome.status = if outcome.success {
            "success".to_string()
        } else {
            "failed".to_string()
        };
    }
    if !matches!(
        outcome.status.as_str(),
        "success" | "failed" | "cancelled" | "skipped"
    ) {
        outcome.status = if outcome.success {
            "success".to_string()
        } else {
            "failed".to_string()
        };
    }
    outcome.success = outcome.status == "success";
    if outcome.duration_ms <= 0 {
        outcome.duration_ms = elapsed_ms.max(0);
    }
    if let Some(message) = &outcome.message {
        outcome.message = Some(message.chars().take(MAX_MESSAGE_CHARS).collect());
    }
    if let Some(error) = &outcome.error {
        outcome.error = Some(error.chars().take(MAX_MESSAGE_CHARS).collect());
    }
    if let Some(level) = &outcome.level {
        if !matches!(level.as_str(), "success" | "info" | "warning" | "error") {
            outcome.level = None;
        }
    }
    if let Some(patch) = &mut outcome.status_patch {
        for value in patch.values_mut() {
            if value.chars().count() > 200 {
                *value = value.chars().take(200).collect();
            }
        }
        while patch.len() > MAX_STATUS_ENTRIES {
            let Some(last) = patch.keys().next_back().cloned() else {
                break;
            };
            patch.remove(&last);
        }
    }
    if let Some(qr_text) = &outcome.qr_text {
        let trimmed = qr_text.trim();
        if trimmed.is_empty() || trimmed.chars().count() > MAX_QR_TEXT_CHARS {
            outcome.qr_text = None;
        } else if trimmed.len() != qr_text.len() {
            outcome.qr_text = Some(trimmed.to_string());
        }
    }
    if let Some(image) = &outcome.image_data_url {
        if !is_safe_image_data_url(image) {
            outcome.image_data_url = None;
        }
    }
    if let Some(form) = &mut outcome.patch_form {
        while form.len() > MAX_PATCH_FORM_ENTRIES {
            let Some(last) = form.keys().next_back().cloned() else {
                break;
            };
            form.remove(&last);
        }
    }
    outcome
}

fn is_safe_image_data_url(raw: &str) -> bool {
    if raw.len() > MAX_IMAGE_DATA_URL_BYTES {
        return false;
    }
    [
        "data:image/png;base64,",
        "data:image/jpeg;base64,",
        "data:image/webp;base64,",
        "data:image/gif;base64,",
    ]
    .iter()
    .any(|prefix| raw.starts_with(prefix))
}

fn skipped_outcome(started: Instant, message: &str) -> TaskExecutionOutcome {
    TaskExecutionOutcome {
        success: false,
        status: "skipped".to_string(),
        duration_ms: started.elapsed().as_millis() as i64,
        message: Some(message.to_string()),
        level: Some("warning".to_string()),
        ..TaskExecutionOutcome::default()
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

/// Dispatch one `event` runner run to its plugin page.
#[allow(clippy::too_many_arguments)]
pub async fn dispatch_event_task(
    app: Option<&crate::host::AppHandle>,
    record: &ScheduledTaskRecord,
    trigger: &str,
    action_id: Option<&str>,
    params: Value,
    abort: Arc<AtomicBool>,
    abort_notify: Arc<Notify>,
) -> TaskExecutionOutcome {
    let started = Instant::now();
    let Some(app) = app else {
        return skipped_outcome(
            started,
            "No application window is available for this event task",
        );
    };
    let app = app.clone();
    dispatch_with_emit(
        move |payload| {
            app.emit("plugin-task-trigger", payload)
                .map_err(|error| error.to_string())
        },
        record,
        trigger,
        action_id,
        params,
        abort,
        abort_notify,
    )
    .await
}

/// The dispatch core, with the transport injected so tests can observe the
/// payload without a real window.
async fn dispatch_with_emit<F>(
    emit: F,
    record: &ScheduledTaskRecord,
    trigger: &str,
    action_id: Option<&str>,
    params: Value,
    abort: Arc<AtomicBool>,
    abort_notify: Arc<Notify>,
) -> TaskExecutionOutcome
where
    F: FnOnce(Value) -> Result<(), String>,
{
    let started = Instant::now();
    if abort.load(Ordering::SeqCst) {
        return TaskExecutionOutcome {
            success: false,
            status: "cancelled".to_string(),
            duration_ms: started.elapsed().as_millis() as i64,
            message: Some("The task was stopped before it was dispatched".to_string()),
            level: Some("warning".to_string()),
            ..TaskExecutionOutcome::default()
        };
    }
    // `tabId` is optional: `null` targets any open page of the plugin and the
    // frontend delivers the trigger to the first matching subscriber.
    let tab_id = record.tab_id.clone();

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let seq = NEXT_SEQ.fetch_add(1, Ordering::SeqCst);
    let payload = json!({
        "runId": &run_id,
        "seq": seq,
        "pluginId": record.plugin_id,
        "taskId": record.id,
        "pluginTaskId": record.plugin_task_id,
        "tabId": tab_id,
        "trigger": trigger,
        "actionId": action_id,
        "params": params,
    });

    let (sender, receiver) = oneshot::channel();
    {
        let Ok(mut guard) = lock_pending() else {
            return failed_outcome(
                started,
                "The event task registry is unavailable".to_string(),
            );
        };
        guard.insert(
            run_id.clone(),
            PendingRun {
                plugin_id: record.plugin_id.clone(),
                sender,
            },
        );
    }
    if let Err(error) = emit(payload) {
        if let Ok(mut guard) = lock_pending() {
            guard.remove(&run_id);
        }
        return failed_outcome(
            started,
            format!("Failed to dispatch the task to its plugin page: {error}"),
        );
    }

    let timeout_secs = u64::from(record.timeout_secs.clamp(1, 300));
    let mut receiver = receiver;
    let received = tokio::select! {
        result = &mut receiver => result.ok(),
        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => None,
        _ = abort_notify.notified() => None,
    };

    let elapsed_ms = started.elapsed().as_millis() as i64;
    match received {
        Some(outcome) => sanitize_outcome(outcome, elapsed_ms),
        None => {
            if let Ok(mut guard) = lock_pending() {
                guard.remove(&run_id);
            }
            if abort.load(Ordering::SeqCst) {
                TaskExecutionOutcome {
                    success: false,
                    status: "cancelled".to_string(),
                    duration_ms: elapsed_ms,
                    message: Some("The task was stopped".to_string()),
                    level: Some("warning".to_string()),
                    ..TaskExecutionOutcome::default()
                }
            } else {
                skipped_outcome(
                    started,
                    "The target plugin page did not respond to the task callback (it may not be open)",
                )
            }
        }
    }
}

/// Deliver one page's result to the waiting run. Called by the Bridge command.
///
/// When `plugin_id` is given (every Bridge call), the run must belong to that
/// plugin; a mismatch leaves the run waiting so the real owner can still
/// answer.
pub fn complete_event_run(
    run_id: &str,
    plugin_id: Option<&str>,
    outcome: TaskExecutionOutcome,
) -> Result<(), String> {
    let mut guard = lock_pending()?;
    let pending = guard
        .get(run_id)
        .ok_or_else(|| format!("Task run '{run_id}' is no longer waiting for a result"))?;
    if let Some(plugin_id) = plugin_id {
        if pending.plugin_id.as_deref() != Some(plugin_id) {
            return Err(format!(
                "Task run '{run_id}' does not belong to plugin '{plugin_id}'"
            ));
        }
    }
    let pending = guard
        .remove(run_id)
        .ok_or_else(|| format!("Task run '{run_id}' is no longer waiting for a result"))?;
    drop(guard);
    pending
        .sender
        .send(outcome)
        .map_err(|_| format!("Task run '{run_id}' has already ended"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::tasks::types::{TaskRunner, TaskSchedule, TaskSource};
    use std::collections::BTreeMap;

    fn event_record(timeout_secs: u32) -> ScheduledTaskRecord {
        ScheduledTaskRecord {
            id: "task-1".to_string(),
            source: TaskSource::Manifest,
            runner: TaskRunner::Event,
            plugin_id: Some("demo-plugin".to_string()),
            plugin_task_id: Some("refresh".to_string()),
            script_id: None,
            entry: None,
            tab_id: Some("board".to_string()),
            name: "Refresh".to_string(),
            name_customized: false,
            description: String::new(),
            schedule: TaskSchedule::Interval { minutes: 5 },
            timeout_secs,
            enabled: true,
            notify_allowed: true,
            notify_on_failure: true,
            max_retries: 0,
            retry_delay_minutes: crate::plugins::tasks::types::DEFAULT_RETRY_DELAY_MINUTES,
            consecutive_failures: 0,
            retry_attempts: 0,
            jitter_minutes: 0,
            proxy_selection: None,
            domains: Vec::new(),
            values: BTreeMap::new(),
            secrets_enc: String::new(),
            status_summary: BTreeMap::new(),
            last_run_at: None,
            next_run_at: None,
            next_nominal_at: None,
            last_status: None,
            last_duration_ms: None,
            last_message: None,
            last_error: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[tokio::test]
    async fn without_a_window_the_run_is_skipped() {
        let outcome = dispatch_event_task(
            None,
            &event_record(5),
            "schedule",
            None,
            json!({}),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
        )
        .await;
        assert_eq!(outcome.status, "skipped");
        assert!(!outcome.success);
        assert!(outcome.message.unwrap().contains("No application window"));
    }

    #[tokio::test]
    async fn a_page_result_completes_the_waiting_run() {
        let (payload_tx, payload_rx) = oneshot::channel();
        let record = event_record(5);
        let handle = tokio::spawn(async move {
            dispatch_with_emit(
                move |payload| {
                    let _ = payload_tx.send(payload);
                    Ok(())
                },
                &record,
                "action",
                Some("refresh-now"),
                json!({ "user": "alice" }),
                Arc::new(AtomicBool::new(false)),
                Arc::new(Notify::new()),
            )
            .await
        });

        let payload = payload_rx.await.expect("dispatch payload");
        assert_eq!(payload["taskId"], "task-1");
        assert_eq!(payload["pluginTaskId"], "refresh");
        assert_eq!(payload["pluginId"], "demo-plugin");
        assert_eq!(payload["tabId"], "board");
        assert_eq!(payload["trigger"], "action");
        assert_eq!(payload["actionId"], "refresh-now");
        assert_eq!(payload["params"]["user"], "alice");
        assert!(payload["runId"].as_str().unwrap().len() > 8);

        let run_id = payload["runId"].as_str().unwrap().to_string();
        complete_event_run(
            &run_id,
            Some("demo-plugin"),
            TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                duration_ms: 12,
                message: Some("done".to_string()),
                level: Some("success".to_string()),
                ..TaskExecutionOutcome::default()
            },
        )
        .unwrap();

        let outcome = handle.await.unwrap();
        assert_eq!(outcome.status, "success");
        assert_eq!(outcome.message.as_deref(), Some("done"));
        // Completing the same run twice is refused.
        assert!(complete_event_run(&run_id, None, TaskExecutionOutcome::default()).is_err());
    }

    #[tokio::test]
    async fn an_event_task_without_a_tab_target_emits_a_null_tab() {
        let (payload_tx, payload_rx) = oneshot::channel();
        let mut record = event_record(5);
        record.tab_id = None;
        let handle = tokio::spawn(async move {
            dispatch_with_emit(
                move |payload| {
                    let _ = payload_tx.send(payload);
                    Ok(())
                },
                &record,
                "schedule",
                None,
                json!({}),
                Arc::new(AtomicBool::new(false)),
                Arc::new(Notify::new()),
            )
            .await
        });

        let payload = payload_rx.await.expect("dispatch payload");
        assert!(payload["tabId"].is_null());
        let run_id = payload["runId"].as_str().unwrap().to_string();
        complete_event_run(
            &run_id,
            Some("demo-plugin"),
            TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                ..TaskExecutionOutcome::default()
            },
        )
        .unwrap();
        assert_eq!(handle.await.unwrap().status, "success");
    }

    #[tokio::test]
    async fn a_silent_page_is_skipped_after_the_timeout() {
        let record = event_record(1);
        let outcome = dispatch_with_emit(
            |_| Ok(()),
            &record,
            "schedule",
            None,
            json!({}),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Notify::new()),
        )
        .await;
        assert_eq!(outcome.status, "skipped");
        assert!(
            outcome.message.unwrap().contains("did not respond"),
            "expected a response hint"
        );
    }

    #[tokio::test]
    async fn an_abort_wakes_the_waiting_run() {
        let record = event_record(30);
        let abort = Arc::new(AtomicBool::new(false));
        let abort_notify = Arc::new(Notify::new());
        let stopping = abort.clone();
        let notifier = abort_notify.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            stopping.store(true, Ordering::SeqCst);
            notifier.notify_waiters();
        });
        let outcome = dispatch_with_emit(
            |_| Ok(()),
            &record,
            "schedule",
            None,
            json!({}),
            abort,
            abort_notify,
        )
        .await;
        assert_eq!(outcome.status, "cancelled");
    }

    #[tokio::test]
    async fn completion_for_an_unknown_run_is_rejected() {
        let error =
            complete_event_run("missing-run", None, TaskExecutionOutcome::default()).unwrap_err();
        assert!(error.contains("no longer waiting"), "{error}");
    }

    #[tokio::test]
    async fn completion_from_another_plugin_is_rejected_and_keeps_the_run_waiting() {
        let (payload_tx, payload_rx) = oneshot::channel();
        let record = event_record(5);
        let handle = tokio::spawn(async move {
            dispatch_with_emit(
                move |payload| {
                    let _ = payload_tx.send(payload);
                    Ok(())
                },
                &record,
                "schedule",
                None,
                json!({}),
                Arc::new(AtomicBool::new(false)),
                Arc::new(Notify::new()),
            )
            .await
        });

        let payload = payload_rx.await.expect("dispatch payload");
        let run_id = payload["runId"].as_str().unwrap().to_string();
        let error = complete_event_run(
            &run_id,
            Some("other-plugin"),
            TaskExecutionOutcome::default(),
        )
        .unwrap_err();
        assert!(error.contains("does not belong"), "{error}");

        // The real owner can still complete it afterwards.
        complete_event_run(
            &run_id,
            Some("demo-plugin"),
            TaskExecutionOutcome {
                success: true,
                status: "success".to_string(),
                ..TaskExecutionOutcome::default()
            },
        )
        .unwrap();
        assert_eq!(handle.await.unwrap().status, "success");
    }

    #[test]
    fn page_outcomes_are_bounded_and_normalized() {
        let outcome = sanitize_outcome(
            TaskExecutionOutcome {
                success: true,
                status: "weird".to_string(),
                message: Some("m".repeat(MAX_MESSAGE_CHARS + 50)),
                level: Some("debug".to_string()),
                qr_text: Some("q".repeat(MAX_QR_TEXT_CHARS + 1)),
                image_data_url: Some("https://example.com/x.png".to_string()),
                status_patch: Some(
                    (0..40)
                        .map(|index| (format!("k{index}"), "v".to_string()))
                        .collect(),
                ),
                ..TaskExecutionOutcome::default()
            },
            7,
        );
        assert_eq!(outcome.status, "success");
        assert!(outcome.success);
        assert_eq!(outcome.duration_ms, 7);
        assert_eq!(
            outcome.message.as_deref().unwrap().chars().count(),
            MAX_MESSAGE_CHARS
        );
        assert!(outcome.level.is_none());
        assert!(outcome.qr_text.is_none());
        assert!(outcome.image_data_url.is_none());
        assert_eq!(
            outcome.status_patch.as_ref().unwrap().len(),
            MAX_STATUS_ENTRIES
        );
    }
}
