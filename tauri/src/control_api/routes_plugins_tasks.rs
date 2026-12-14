//! `/v1/plugins/tasks/*` routes for the scheduled-task extension.
//!
//! `tasks` is a reserved plugin namespace: it is dispatched before the generic
//! plugin `:id` arms so `GET /v1/plugins/tasks` is the task list, not a plugin
//! lookup. Every handler calls the existing `plugins_tasks_*` Tauri command
//! (or the `tasks::*` service that command wraps); this module only validates
//! the HTTP shape, gates writes through `approve_write` and redacts the
//! response boundary.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{json, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted};
use super::ServerContext;
use crate::plugins::tasks::types::{ScheduledTaskPatchInput, TaskSchedule};
use crate::plugins::tasks::{commands as task_commands, cron};
use crate::plugins::PluginManagerState;

const DEFAULT_RUNS_LIMIT: usize = 30;
const MAX_RUNS_LIMIT: usize = 200;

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
    let id = segments.get(2).map(String::as_str);
    let tail = segments.get(3).map(String::as_str);
    match (method, segments.len(), id, tail) {
        (&Method::GET, 2, _, _) => list_tasks(context),
        (&Method::GET, 3, Some(id), _) => get_task(context, id),
        (&Method::GET, 4, Some(id), Some("runs")) => list_runs(context, id, query),
        (&Method::PATCH, 3, Some(id), _) => patch_task(context, id, body).await,
        (&Method::POST, 4, Some(id), Some("run")) => run_task(context, id).await,
        (&Method::POST, 4, Some(id), Some("stop")) => stop_task(context, id).await,
        _ => Err(task_route_error(method, segments)),
    }
}

fn list_tasks(context: &ServerContext) -> ApiResult<Value> {
    let tasks =
        task_commands::plugins_tasks_list(manager_state(context)).map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(tasks)?))
}

fn get_task(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = task_commands::plugins_tasks_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Scheduled task '{id}' was not found")))?;
    Ok(redacted(serde_json::to_value(task)?))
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
    task_commands::plugins_tasks_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Scheduled task '{id}' was not found")))?;
    let runs =
        task_commands::plugins_tasks_runs_list(manager_state(context), id.to_string(), Some(limit))
            .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(runs)?))
}

async fn patch_task(context: &ServerContext, id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = task_commands::plugins_tasks_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Scheduled task '{id}' was not found")))?;
    // Validate every field before the desktop dialog appears.
    let patch = parse_task_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.task.patch",
        format!("Update scheduled task '{}'", task.name.trim()),
        Some(id.to_string()),
        false,
    )
    .await?;
    let saved = task_commands::plugins_tasks_patch(
        context.app.clone(),
        manager_state(context),
        id.to_string(),
        patch,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

async fn run_task(context: &ServerContext, id: &str) -> ApiResult<Value> {
    let id = require_task_id(id)?;
    let task = task_commands::plugins_tasks_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Scheduled task '{id}' was not found")))?;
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
    task_commands::plugins_tasks_get(manager_state(context), id.to_string())
        .map_err(ApiError::from)?
        .ok_or_else(|| ApiError::not_found(format!("Scheduled task '{id}' was not found")))?;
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

// ---- Request parsing --------------------------------------------------------

fn require_task_id(raw: &str) -> ApiResult<&str> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(ApiError::not_found("Scheduled task id is required"));
    }
    Ok(id)
}

/// `PATCH` accepts exactly `enabled` / `schedule` / `timeoutSecs` /
/// `notifyAllowed`. Unknown or mistyped fields are rejected before approval.
fn parse_task_patch(body: &Value) -> ApiResult<ScheduledTaskPatchInput> {
    let object = body
        .as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'enabled', 'schedule', 'timeoutSecs' or 'notifyAllowed'",
        ));
    }

    let mut patch = ScheduledTaskPatchInput::default();
    for (key, value) in object {
        match key.as_str() {
            "enabled" => {
                patch.enabled = Some(
                    value
                        .as_bool()
                        .ok_or_else(|| ApiError::bad_request("'enabled' must be a boolean"))?,
                );
            }
            "notifyAllowed" => {
                patch.notify_allowed =
                    Some(value.as_bool().ok_or_else(|| {
                        ApiError::bad_request("'notifyAllowed' must be a boolean")
                    })?);
            }
            "timeoutSecs" => {
                let seconds = value
                    .as_u64()
                    .ok_or_else(|| ApiError::bad_request("'timeoutSecs' must be an integer"))?;
                if !(1..=300).contains(&seconds) {
                    return Err(ApiError::bad_request(
                        "'timeoutSecs' must be between 1 and 300",
                    ));
                }
                patch.timeout_secs = Some(seconds as u32);
            }
            "schedule" => {
                let schedule: TaskSchedule =
                    serde_json::from_value(value.clone()).map_err(|error| {
                        ApiError::bad_request(format!("Invalid 'schedule': {error}"))
                    })?;
                cron::normalize_schedule(&schedule)
                    .map_err(|error| ApiError::bad_request(error))?;
                patch.schedule = Some(schedule);
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "Unknown scheduled task field '{other}'"
                )));
            }
        }
    }
    Ok(patch)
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

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn the_tasks_namespace_is_reserved_before_plugin_ids() {
        for parts in [
            vec!["plugins", "tasks"],
            vec!["plugins", "tasks", "abc"],
            vec!["plugins", "tasks", "abc", "runs"],
            vec!["plugins", "tasks", "abc", "run"],
            vec!["plugins", "tasks", "abc", "stop"],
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
        ] {
            assert_eq!(
                task_route_error(&method, &segments(&parts)).status,
                405,
                "{parts:?}"
            );
        }
        assert_eq!(
            task_route_error(&method, &segments(&["plugins", "tasks", "abc", "extra"])).status,
            404
        );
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
    fn patch_rejects_empty_unknown_or_mistyped_bodies() {
        assert!(parse_task_patch(&json!({})).is_err());
        assert!(parse_task_patch(&json!({ "name": "Renamed" })).is_err());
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
}
