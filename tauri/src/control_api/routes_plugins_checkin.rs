//! `/v1/plugins/checkin/*` routes for automatic plugin check-in orchestration.
//!
//! `checkin` is a reserved plugin namespace: it is dispatched before the
//! generic plugin `:id` arms so `GET /v1/plugins/checkin` is the schedule
//! snapshot, not a plugin lookup. Every handler calls the existing
//! `plugins_checkin_*` Tauri command (or `checkin::store::load_config` /
//! `checkin::planner::parse_hhmm` for preflight checks); this module only
//! validates the HTTP shape, gates writes through `approve_write` and redacts
//! the response boundary.
//!
//! Every body/query validation runs before `approve_write`, so a malformed
//! request or a missing plan id is a 400/404 instead of a desktop approval
//! dialog. The retry patch is re-read and merged after approval so edits that
//! landed while the dialog was open are never rolled back.

use std::collections::HashMap;

use hyper::Method;
use serde_json::{json, Map, Value};
use crate::host::Manager;

use super::approval::RiskLevel;
use super::error::{ApiError, ApiResult};
use super::routes::{approve_write, redacted, reject_unknown_fields};
use super::ServerContext;
use crate::plugins::checkin::planner;
use crate::plugins::checkin::store as checkin_store;
use crate::plugins::checkin::types::{
    CheckinNotifyMode, CheckinPlan, CheckinPlanInput, CheckinPlanProvider, CheckinRetryConfig,
    CheckinRunsQuery, DEFAULT_CHECKIN_END_TIME, DEFAULT_CHECKIN_START_TIME,
    MAX_FIXED_RETRY_TIMES, MAX_MAX_RETRIES_PER_DAY, MAX_RETRY_DELAY_MINUTES,
    MIN_MAX_RETRIES_PER_DAY, MIN_RETRY_DELAY_MINUTES,
};
use crate::plugins::checkin::commands as checkin_commands;
use crate::plugins::PluginManagerState;

const PLAN_FIELDS: [&str; 6] = ["id", "name", "enabled", "startTime", "endTime", "providers"];
const PLAN_PROVIDER_FIELDS: [&str; 4] = [
    "providerId",
    "customStartTime",
    "notifyMode",
    "notifyChannelIds",
];
const RETRY_FIELDS: [&str; 5] = [
    "autoRetryEnabled",
    "retryDelayMinutes",
    "maxRetriesPerDay",
    "fixedRetryEnabled",
    "fixedRetryTimes",
];
const RUN_RANGES: [&str; 4] = ["all", "today", "7d", "30d"];
const RUN_SOURCES: [&str; 3] = ["scheduled", "retry", "manual"];
const RUN_OUTCOMES: [&str; 7] = [
    "claimed",
    "done",
    "ineligible",
    "inactive",
    "captcha",
    "action_required",
    "failed",
];
const RUNS_LIMIT_MIN: usize = 1;
const RUNS_LIMIT_MAX: usize = 1_000;

/// Reserved namespace check used by `routes_plugins.rs` before its plugin-id
/// arms. Wrong methods still count: the path must never fall through.
pub fn is_checkin_route(segments: &[String]) -> bool {
    segments.first().map(String::as_str) == Some("plugins")
        && segments.get(1).map(String::as_str) == Some("checkin")
}

pub async fn dispatch(
    context: &ServerContext,
    method: &Method,
    segments: &[String],
    query: &HashMap<String, String>,
    body: &Value,
) -> ApiResult<Value> {
    let third = segments.get(2).map(String::as_str);
    let fourth = segments.get(3).map(String::as_str);
    let fifth = segments.get(4).map(String::as_str);
    match (method, segments.len(), third, fourth, fifth) {
        (&Method::GET, 2, _, _, _) => get_snapshot(context),
        (&Method::PUT, 3, Some("enabled"), _, _) => set_enabled(context, body).await,
        (&Method::POST, 3, Some("plans"), _, _) => upsert_plan(context, body, None).await,
        (&Method::PUT, 3, Some("retry"), _, _) => save_retry(context, body).await,
        (&Method::GET, 3, Some("runs"), _, _) => list_runs(context, query),
        (&Method::DELETE, 3, Some("runs"), _, _) => clear_runs(context).await,
        (&Method::PUT, 4, Some("plans"), Some(plan_id), _) => {
            upsert_plan(context, body, Some(plan_id)).await
        }
        (&Method::DELETE, 4, Some("plans"), Some(plan_id), _) => {
            delete_plan(context, plan_id).await
        }
        (&Method::PUT, 5, Some("plans"), Some(plan_id), Some("enabled")) => {
            set_plan_enabled(context, plan_id, body).await
        }
        (&Method::POST, 5, Some("plans"), Some(plan_id), Some("run")) => {
            run_plan(context, plan_id, body).await
        }
        _ => Err(checkin_route_error(method, segments)),
    }
}

// ---- Handlers ---------------------------------------------------------------

fn get_snapshot(context: &ServerContext) -> ApiResult<Value> {
    let snapshot = checkin_commands::plugins_checkin_get_snapshot(manager_state(context))
        .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(snapshot)?))
}

async fn set_enabled(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    let enabled = parse_enabled_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.checkin.set_enabled",
        format!(
            "{} automatic plugin check-in schedule",
            if enabled { "Enable" } else { "Disable" }
        ),
        None,
        false,
    )
    .await?;
    let config = checkin_commands::plugins_checkin_set_enabled(
        context.app.clone(),
        manager_state(context),
        enabled,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(config)?))
}

async fn upsert_plan(
    context: &ServerContext,
    body: &Value,
    path_id: Option<&str>,
) -> ApiResult<Value> {
    let forced_id = match path_id {
        Some(raw_id) => Some(require_plan_id(raw_id)?.to_string()),
        None => None,
    };
    // Validate every field before the desktop dialog appears.
    let input = parse_plan_input(body, forced_id.as_deref())?;
    let summary = format!("Save check-in plan '{}'", plan_label(input.id.as_deref(), &input.name));
    let target = input.id.clone();
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.checkin.upsert_plan",
        summary,
        target,
        false,
    )
    .await?;
    let plan = checkin_commands::plugins_checkin_upsert_plan(
        context.app.clone(),
        manager_state(context),
        input,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(plan)?))
}

async fn set_plan_enabled(
    context: &ServerContext,
    raw_id: &str,
    body: &Value,
) -> ApiResult<Value> {
    let id = require_plan_id(raw_id)?.to_string();
    // A typo in the path must be a 404 without opening an approval dialog.
    let current = existing_plan(context, &id)?;
    let enabled = parse_enabled_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.checkin.set_plan_enabled",
        format!(
            "{} check-in plan '{}'",
            if enabled { "Enable" } else { "Disable" },
            plan_label(Some(&current.id), &current.name)
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    let plan = checkin_commands::plugins_checkin_set_plan_enabled(
        context.app.clone(),
        manager_state(context),
        id,
        enabled,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(plan)?))
}

async fn delete_plan(context: &ServerContext, raw_id: &str) -> ApiResult<Value> {
    let id = require_plan_id(raw_id)?.to_string();
    let current = existing_plan(context, &id)?;
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.checkin.delete_plan",
        format!(
            "Delete check-in plan '{}'",
            plan_label(Some(&current.id), &current.name)
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    checkin_commands::plugins_checkin_delete_plan(
        context.app.clone(),
        manager_state(context),
        id.clone(),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "deleted": true, "planId": id })))
}

async fn run_plan(context: &ServerContext, raw_id: &str, body: &Value) -> ApiResult<Value> {
    let id = require_plan_id(raw_id)?.to_string();
    let current = existing_plan(context, &id)?;
    require_empty_body(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.checkin.run_plan",
        format!(
            "Run check-in plan '{}' now",
            plan_label(Some(&current.id), &current.name)
        ),
        Some(id.clone()),
        false,
    )
    .await?;
    let result = checkin_commands::plugins_checkin_run_plan_now(
        context.app.clone(),
        manager_state(context),
        id,
    )
    .await
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(result)?))
}

async fn save_retry(context: &ServerContext, body: &Value) -> ApiResult<Value> {
    // Validate the patch shape and ranges before the approval dialog.
    let patch = parse_retry_patch(body)?;
    approve_write(
        context,
        RiskLevel::L1,
        "plugin.checkin.save_retry",
        "Update check-in retry rules",
        None,
        false,
    )
    .await?;
    // Re-read the latest retry config after the dialog closes so a concurrent
    // edit is merged instead of rolled back by a stale snapshot.
    let latest = checkin_store::load_config(manager_state(context).db())
        .map_err(ApiError::from)?;
    let merged = patch.apply_to(latest.retry);
    let saved = checkin_commands::plugins_checkin_save_retry_config(
        context.app.clone(),
        manager_state(context),
        merged,
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(saved)?))
}

fn list_runs(context: &ServerContext, query: &HashMap<String, String>) -> ApiResult<Value> {
    let parsed = parse_runs_query(query)?;
    let response = checkin_commands::plugins_checkin_list_runs(
        manager_state(context),
        Some(parsed),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(serde_json::to_value(response)?))
}

async fn clear_runs(context: &ServerContext) -> ApiResult<Value> {
    approve_write(
        context,
        RiskLevel::L2,
        "plugin.checkin.clear_runs",
        "Clear all check-in run records",
        None,
        false,
    )
    .await?;
    let removed = checkin_commands::plugins_checkin_clear_runs(
        context.app.clone(),
        manager_state(context),
    )
    .map_err(ApiError::from)?;
    Ok(redacted(json!({ "removed": removed })))
}

// ---- Request parsing --------------------------------------------------------

/// `{ "enabled": true|false }` exactly; unknown keys and non-booleans are a
/// 400 before any approval dialog.
fn parse_enabled_body(body: &Value) -> ApiResult<bool> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &["enabled"], "check-in")?;
    match object.get("enabled") {
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(ApiError::bad_request("'enabled' must be a boolean")),
    }
}

/// Validate one plan payload. With a path id the body id (if present) must
/// match it and the path id wins; without one, a missing id creates a plan.
fn parse_plan_input(body: &Value, forced_id: Option<&str>) -> ApiResult<CheckinPlanInput> {
    let object = require_object(body)?;
    reject_unknown_fields(object, &PLAN_FIELDS, "check-in plan")?;

    let id = parse_plan_id(object.get("id"), forced_id)?;
    let name = match object.get("name") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.trim().to_string(),
        Some(_) => return Err(ApiError::bad_request("'name' must be a string")),
    };
    let enabled = match object.get("enabled") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err(ApiError::bad_request("'enabled' must be a boolean")),
    };
    let (start_time, start_minutes) =
        parse_plan_time(object, "startTime", DEFAULT_CHECKIN_START_TIME)?;
    let (end_time, end_minutes) = parse_plan_time(object, "endTime", DEFAULT_CHECKIN_END_TIME)?;
    if end_minutes < start_minutes {
        return Err(ApiError::bad_request(
            "'endTime' must not be earlier than 'startTime'",
        ));
    }
    let providers = match object.get("providers") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(parse_plan_provider)
            .collect::<ApiResult<Vec<_>>>()?,
        Some(_) => return Err(ApiError::bad_request("'providers' must be an array")),
    };
    Ok(CheckinPlanInput {
        id,
        name,
        enabled,
        start_time,
        end_time,
        providers,
    })
}

fn parse_plan_id(body_id: Option<&Value>, forced_id: Option<&str>) -> ApiResult<Option<String>> {
    match (forced_id, body_id) {
        (Some(path_id), None) | (Some(path_id), Some(Value::Null)) => {
            Ok(Some(path_id.trim().to_string()))
        }
        (Some(path_id), Some(Value::String(body_id))) => {
            let trimmed = body_id.trim();
            if trimmed != path_id.trim() {
                return Err(ApiError::bad_request(
                    "'id' in the body must match the plan id in the path",
                ));
            }
            Ok(Some(path_id.trim().to_string()))
        }
        (Some(_), Some(_)) => Err(ApiError::bad_request("'id' must be a string")),
        (None, None) | (None, Some(Value::Null)) => Ok(None),
        (None, Some(Value::String(raw))) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request("'id' must not be empty"));
            }
            Ok(Some(trimmed.to_string()))
        }
        (None, Some(_)) => Err(ApiError::bad_request("'id' must be a string")),
    }
}

fn parse_plan_time(
    object: &Map<String, Value>,
    key: &str,
    default: &str,
) -> ApiResult<(String, u32)> {
    let raw = match object.get(key) {
        None | Some(Value::Null) => default,
        Some(Value::String(value)) => value.trim(),
        Some(_) => {
            return Err(ApiError::bad_request(format!(
                "'{key}' must be an HH:mm string"
            )))
        }
    };
    let minutes = planner::parse_hhmm(raw).ok_or_else(|| {
        ApiError::bad_request(format!("Invalid '{key}' value '{raw}', expected HH:mm"))
    })?;
    Ok((planner::format_hhmm(minutes), minutes))
}

fn parse_plan_provider(value: &Value) -> ApiResult<CheckinPlanProvider> {
    let object = value.as_object().ok_or_else(|| {
        ApiError::bad_request("'providers' entries must be objects with 'providerId'")
    })?;
    reject_unknown_fields(object, &PLAN_PROVIDER_FIELDS, "check-in plan provider")?;
    let provider_id = match object.get("providerId") {
        Some(Value::String(value)) if !value.trim().is_empty() => value.trim().to_string(),
        Some(Value::String(_)) | None => {
            return Err(ApiError::bad_request(
                "Each check-in plan provider needs a non-empty 'providerId'",
            ))
        }
        Some(_) => return Err(ApiError::bad_request("'providerId' must be a string")),
    };
    let custom_start_time = match object.get("customStartTime") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                let minutes = planner::parse_hhmm(trimmed).ok_or_else(|| {
                    ApiError::bad_request(format!(
                        "Invalid 'customStartTime' value '{trimmed}' for provider '{provider_id}', expected HH:mm"
                    ))
                })?;
                Some(planner::format_hhmm(minutes))
            }
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'customStartTime' must be an HH:mm string or null",
            ))
        }
    };
    let notify_mode = match object.get("notifyMode") {
        None | Some(Value::Null) => CheckinNotifyMode::Off,
        Some(Value::String(value)) => match value.trim() {
            "off" => CheckinNotifyMode::Off,
            "on_failure" => CheckinNotifyMode::OnFailure,
            "always" => CheckinNotifyMode::Always,
            _ => {
                return Err(ApiError::bad_request(
                    "'notifyMode' must be one of off, on_failure, always",
                ))
            }
        },
        Some(_) => {
            return Err(ApiError::bad_request(
                "'notifyMode' must be one of off, on_failure, always",
            ))
        }
    };
    let notify_channel_ids = match object.get("notifyChannelIds") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut ids: Vec<String> = Vec::with_capacity(items.len());
            for item in items {
                let raw = item.as_str().ok_or_else(|| {
                    ApiError::bad_request(
                        "'notifyChannelIds' entries must be non-empty strings",
                    )
                })?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(ApiError::bad_request(
                        "'notifyChannelIds' entries must be non-empty strings",
                    ));
                }
                if !ids.iter().any(|existing| existing == trimmed) {
                    ids.push(trimmed.to_string());
                }
            }
            ids
        }
        Some(_) => {
            return Err(ApiError::bad_request(
                "'notifyChannelIds' must be an array of channel ids",
            ))
        }
    };
    Ok(CheckinPlanProvider {
        provider_id,
        custom_start_time,
        notify_mode,
        notify_channel_ids,
    })
}

/// `POST /plans/:id/run` accepts no body (JSON null) or `{}` only.
fn require_empty_body(body: &Value) -> ApiResult<()> {
    match body {
        Value::Null => Ok(()),
        Value::Object(object) if object.is_empty() => Ok(()),
        _ => Err(ApiError::bad_request(
            "Request body must be empty or an empty JSON object '{}'",
        )),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CheckinRetryPatch {
    auto_retry_enabled: Option<bool>,
    retry_delay_minutes: Option<u32>,
    max_retries_per_day: Option<u32>,
    fixed_retry_enabled: Option<bool>,
    fixed_retry_times: Option<Vec<String>>,
}

impl CheckinRetryPatch {
    /// Merge this validated patch over the latest stored retry config. Fields
    /// omitted from the request keep their stored value.
    fn apply_to(&self, mut base: CheckinRetryConfig) -> CheckinRetryConfig {
        if let Some(value) = self.auto_retry_enabled {
            base.auto_retry_enabled = value;
        }
        if let Some(value) = self.retry_delay_minutes {
            base.retry_delay_minutes = value;
        }
        if let Some(value) = self.max_retries_per_day {
            base.max_retries_per_day = value;
        }
        if let Some(value) = self.fixed_retry_enabled {
            base.fixed_retry_enabled = value;
        }
        if let Some(value) = &self.fixed_retry_times {
            base.fixed_retry_times = value.clone();
        }
        base
    }
}

/// Strict retry patch: unknown keys, wrong types, out-of-range numbers and
/// malformed `HH:mm` slots are rejected before approval instead of being
/// silently clamped by the store.
fn parse_retry_patch(body: &Value) -> ApiResult<CheckinRetryPatch> {
    let object = require_object(body)?;
    if object.is_empty() {
        return Err(ApiError::bad_request(
            "Provide at least one of 'autoRetryEnabled', 'retryDelayMinutes', 'maxRetriesPerDay', 'fixedRetryEnabled' or 'fixedRetryTimes'",
        ));
    }
    reject_unknown_fields(object, &RETRY_FIELDS, "check-in retry")?;
    let mut patch = CheckinRetryPatch::default();
    for (key, value) in object {
        match key.as_str() {
            "autoRetryEnabled" => {
                patch.auto_retry_enabled = Some(
                    value
                        .as_bool()
                        .ok_or_else(|| ApiError::bad_request("'autoRetryEnabled' must be a boolean"))?,
                );
            }
            "retryDelayMinutes" => {
                patch.retry_delay_minutes = Some(parse_ranged_u32(
                    value,
                    "retryDelayMinutes",
                    MIN_RETRY_DELAY_MINUTES,
                    MAX_RETRY_DELAY_MINUTES,
                )?);
            }
            "maxRetriesPerDay" => {
                patch.max_retries_per_day = Some(parse_ranged_u32(
                    value,
                    "maxRetriesPerDay",
                    MIN_MAX_RETRIES_PER_DAY,
                    MAX_MAX_RETRIES_PER_DAY,
                )?);
            }
            "fixedRetryEnabled" => {
                patch.fixed_retry_enabled = Some(
                    value.as_bool().ok_or_else(|| {
                        ApiError::bad_request("'fixedRetryEnabled' must be a boolean")
                    })?,
                );
            }
            "fixedRetryTimes" => {
                patch.fixed_retry_times = Some(parse_fixed_retry_times(value)?);
            }
            _ => {}
        }
    }
    Ok(patch)
}

fn parse_ranged_u32(value: &Value, key: &str, min: u32, max: u32) -> ApiResult<u32> {
    let number = value.as_u64().ok_or_else(|| {
        ApiError::bad_request(format!(
            "'{key}' must be an integer between {min} and {max}"
        ))
    })?;
    if number < u64::from(min) || number > u64::from(max) {
        return Err(ApiError::bad_request(format!(
            "'{key}' must be between {min} and {max}"
        )));
    }
    Ok(number as u32)
}

fn parse_fixed_retry_times(value: &Value) -> ApiResult<Vec<String>> {
    let items = value
        .as_array()
        .ok_or_else(|| ApiError::bad_request("'fixedRetryTimes' must be an array of HH:mm strings"))?;
    if items.len() > MAX_FIXED_RETRY_TIMES {
        return Err(ApiError::bad_request(format!(
            "'fixedRetryTimes' must contain at most {MAX_FIXED_RETRY_TIMES} entries"
        )));
    }
    let mut times = Vec::with_capacity(items.len());
    for item in items {
        let raw = item.as_str().ok_or_else(|| {
            ApiError::bad_request("'fixedRetryTimes' entries must be HH:mm strings")
        })?;
        let trimmed = raw.trim();
        let minutes = planner::parse_hhmm(trimmed).ok_or_else(|| {
            ApiError::bad_request(format!(
                "Invalid fixed retry time '{raw}', expected HH:mm"
            ))
        })?;
        times.push(planner::format_hhmm(minutes));
    }
    Ok(times)
}

fn parse_runs_query(query: &HashMap<String, String>) -> ApiResult<CheckinRunsQuery> {
    let range = parse_enum_query(query, "range", &RUN_RANGES)?;
    // `providerId` is the legacy alias accepted alongside `provider`.
    let provider = parse_optional_query(query, "provider")?;
    let provider_id_alias = parse_optional_query(query, "providerId")?;
    let source = parse_enum_query(query, "source", &RUN_SOURCES)?;
    let outcome = parse_enum_query(query, "outcome", &RUN_OUTCOMES)?;
    let search = parse_optional_query(query, "search")?;
    let limit = match query.get("limit") {
        None => None,
        Some(raw) => Some(parse_runs_limit(raw)?),
    };
    Ok(CheckinRunsQuery {
        range,
        provider_id: provider.or(provider_id_alias),
        source,
        outcome,
        search,
        limit,
    })
}

fn parse_optional_query(
    query: &HashMap<String, String>,
    key: &str,
) -> ApiResult<Option<String>> {
    match query.get(key) {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request(format!("'{key}' must not be empty")));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

fn parse_enum_query(
    query: &HashMap<String, String>,
    key: &str,
    allowed: &[&str],
) -> ApiResult<Option<String>> {
    match query.get(key) {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            allowed
                .iter()
                .find(|candidate| **candidate == trimmed)
                .map(|value| Some((*value).to_string()))
                .ok_or_else(|| {
                    ApiError::bad_request(format!(
                        "'{key}' must be one of {}, got '{raw}'",
                        allowed.join(", ")
                    ))
                })
        }
    }
}

fn parse_runs_limit(raw: &str) -> ApiResult<usize> {
    let trimmed = raw.trim();
    let is_integer = !trimmed.is_empty() && trimmed.bytes().all(|byte| byte.is_ascii_digit());
    if !is_integer {
        return Err(ApiError::bad_request(format!(
            "'limit' must be an integer between {RUNS_LIMIT_MIN} and {RUNS_LIMIT_MAX}"
        )));
    }
    trimmed
        .parse::<usize>()
        .ok()
        .filter(|limit| (RUNS_LIMIT_MIN..=RUNS_LIMIT_MAX).contains(limit))
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "'limit' must be an integer between {RUNS_LIMIT_MIN} and {RUNS_LIMIT_MAX}"
            ))
        })
}

fn require_object(body: &Value) -> ApiResult<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| ApiError::bad_request("Request body must be a JSON object"))
}

// ---- Shared helpers ---------------------------------------------------------

fn require_plan_id(raw: &str) -> ApiResult<&str> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(ApiError::not_found("Check-in plan id is required"));
    }
    Ok(id)
}

/// Human-readable plan label for approval summaries.
fn plan_label(id: Option<&str>, name: &str) -> String {
    let name = name.trim();
    if !name.is_empty() {
        return name.to_string();
    }
    id.map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or("new plan")
        .to_string()
}

/// The existence check that runs before every approval dialog.
fn existing_plan(context: &ServerContext, id: &str) -> ApiResult<CheckinPlan> {
    let config =
        checkin_store::load_config(manager_state(context).db()).map_err(ApiError::from)?;
    existing_plan_from(config.plans, id)
}

fn existing_plan_from(plans: Vec<CheckinPlan>, id: &str) -> ApiResult<CheckinPlan> {
    plans
        .into_iter()
        .find(|plan| plan.id == id)
        .ok_or_else(|| ApiError::not_found(format!("Check-in plan '{id}' was not found")))
}

fn is_known_checkin_path(segments: &[String]) -> bool {
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    matches!(
        parts.as_slice(),
        ["plugins", "checkin"]
            | ["plugins", "checkin", "enabled"]
            | ["plugins", "checkin", "retry"]
            | ["plugins", "checkin", "runs"]
            | ["plugins", "checkin", "plans"]
            | ["plugins", "checkin", "plans", _]
            | ["plugins", "checkin", "plans", _, "enabled"]
            | ["plugins", "checkin", "plans", _, "run"]
    )
}

fn checkin_route_error(method: &Method, segments: &[String]) -> ApiError {
    if is_known_checkin_path(segments) {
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
    use crate::plugins::checkin::types::CheckinRunRecord;

    fn segments(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn query(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn the_checkin_namespace_is_reserved_before_plugin_ids() {
        for parts in [
            vec!["plugins", "checkin"],
            vec!["plugins", "checkin", "enabled"],
            vec!["plugins", "checkin", "retry"],
            vec!["plugins", "checkin", "runs"],
            vec!["plugins", "checkin", "plans"],
            vec!["plugins", "checkin", "plans", "plan-1"],
            vec!["plugins", "checkin", "plans", "plan-1", "enabled"],
            vec!["plugins", "checkin", "plans", "plan-1", "run"],
        ] {
            assert!(is_checkin_route(&segments(&parts)), "{parts:?}");
        }
        assert!(!is_checkin_route(&segments(&["plugins", "checkin-other"])));
        assert!(!is_checkin_route(&segments(&["plugins"])));
        assert!(!is_checkin_route(&segments(&["readers", "checkin"])));
    }

    #[test]
    fn known_checkin_paths_get_405_and_unknown_leaves_get_404() {
        let method = Method::PATCH;
        for parts in [
            vec!["plugins", "checkin"],
            vec!["plugins", "checkin", "enabled"],
            vec!["plugins", "checkin", "retry"],
            vec!["plugins", "checkin", "runs"],
            vec!["plugins", "checkin", "plans"],
            vec!["plugins", "checkin", "plans", "plan-1"],
            vec!["plugins", "checkin", "plans", "plan-1", "enabled"],
            vec!["plugins", "checkin", "plans", "plan-1", "run"],
        ] {
            assert_eq!(
                checkin_route_error(&method, &segments(&parts)).status,
                405,
                "{parts:?}"
            );
        }
        for parts in [
            vec!["plugins", "checkin", "plans", "plan-1", "extra"],
            vec!["plugins", "checkin", "unknown"],
            vec!["plugins", "checkin", "plans", "plan-1", "enabled", "extra"],
        ] {
            assert_eq!(
                checkin_route_error(&method, &segments(&parts)).status,
                404,
                "{parts:?}"
            );
        }
    }

    #[test]
    fn enabled_bodies_require_exactly_one_boolean() {
        assert!(parse_enabled_body(&json!({ "enabled": true })).unwrap());
        assert!(!parse_enabled_body(&json!({ "enabled": false })).unwrap());
        for body in [
            json!({}),
            json!([]),
            json!({ "enabled": "true" }),
            json!({ "enabled": 1 }),
            json!({ "enabled": null }),
            json!({ "enabled": true, "extra": 1 }),
        ] {
            let error = parse_enabled_body(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn plan_input_accepts_documented_fields_and_canonicalizes_times() {
        let input = parse_plan_input(
            &json!({
                "name": " Morning ",
                "enabled": false,
                "startTime": " 07:00 ",
                "endTime": "07:30",
                "providers": [
                    { "providerId": " alpha ", "customStartTime": "08:00" },
                    { "providerId": "beta" },
                    { "providerId": "gamma", "customStartTime": null },
                ],
            }),
            None,
        )
        .unwrap();
        assert!(input.id.is_none());
        assert_eq!(input.name, "Morning");
        assert_eq!(input.enabled, Some(false));
        assert_eq!(input.start_time, "07:00");
        assert_eq!(input.end_time, "07:30");
        assert_eq!(input.providers.len(), 3);
        assert_eq!(input.providers[0].provider_id, "alpha");
        assert_eq!(input.providers[0].custom_start_time.as_deref(), Some("08:00"));
        assert_eq!(input.providers[1].provider_id, "beta");
        assert!(input.providers[1].custom_start_time.is_none());
        assert!(input.providers[2].custom_start_time.is_none());

        // Defaults apply when the optional fields are omitted.
        let input = parse_plan_input(&json!({ "providers": [] }), None).unwrap();
        assert_eq!(input.name, "");
        assert!(input.enabled.is_none());
        assert_eq!(input.start_time, DEFAULT_CHECKIN_START_TIME);
        assert_eq!(input.end_time, DEFAULT_CHECKIN_END_TIME);
        assert!(input.providers.is_empty());

        // POST /plans may carry an explicit id.
        let input = parse_plan_input(&json!({ "id": " plan-1 " }), None).unwrap();
        assert_eq!(input.id.as_deref(), Some("plan-1"));
    }

    #[test]
    fn plan_input_with_path_id_forces_and_checks_the_id() {
        let input = parse_plan_input(&json!({ "id": "plan-1" }), Some("plan-1")).unwrap();
        assert_eq!(input.id.as_deref(), Some("plan-1"));
        let input = parse_plan_input(&json!({ "id": " plan-1 " }), Some("plan-1")).unwrap();
        assert_eq!(input.id.as_deref(), Some("plan-1"));
        let input = parse_plan_input(&json!({}), Some("plan-1")).unwrap();
        assert_eq!(input.id.as_deref(), Some("plan-1"));
        let input = parse_plan_input(&json!({ "id": null }), Some("plan-1")).unwrap();
        assert_eq!(input.id.as_deref(), Some("plan-1"));

        for body in [json!({ "id": "other" }), json!({ "id": 42 })] {
            let error = parse_plan_input(&body, Some("plan-1")).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn plan_provider_notify_fields_are_parsed_and_normalized() {
        let input = parse_plan_input(
            &json!({
                "providers": [
                    {
                        "providerId": "alpha",
                        "notifyMode": "on_failure",
                        "notifyChannelIds": [" ch-a ", "ch-b", "ch-a", " ch-b "]
                    },
                    {
                        "providerId": "beta",
                        "notifyMode": "always",
                        "notifyChannelIds": []
                    },
                    {
                        "providerId": "gamma",
                        "notifyMode": "off",
                        "notifyChannelIds": ["ch-c"]
                    },
                    { "providerId": "delta" },
                    { "providerId": "epsilon", "notifyMode": null, "notifyChannelIds": null }
                ]
            }),
            None,
        )
        .unwrap();
        assert_eq!(input.providers[0].notify_mode, CheckinNotifyMode::OnFailure);
        assert_eq!(
            input.providers[0].notify_channel_ids,
            vec!["ch-a".to_string(), "ch-b".to_string()]
        );
        assert_eq!(input.providers[1].notify_mode, CheckinNotifyMode::Always);
        assert!(input.providers[1].notify_channel_ids.is_empty());
        assert_eq!(input.providers[2].notify_mode, CheckinNotifyMode::Off);
        assert_eq!(
            input.providers[2].notify_channel_ids,
            vec!["ch-c".to_string()]
        );
        assert_eq!(input.providers[3].notify_mode, CheckinNotifyMode::Off);
        assert!(input.providers[3].notify_channel_ids.is_empty());
        assert_eq!(input.providers[4].notify_mode, CheckinNotifyMode::Off);
        assert!(input.providers[4].notify_channel_ids.is_empty());

        let cases = [
            json!({ "providers": [{ "providerId": "demo", "notifyMode": "sometimes" }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyMode": "ON_FAILURE" }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyMode": "" }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyMode": 1 }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyMode": true }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyChannelIds": "ch-a" }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyChannelIds": 1 }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyChannelIds": [42] }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyChannelIds": [null] }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyChannelIds": [""] }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyChannelIds": ["   "] }] }),
            json!({ "providers": [{ "providerId": "demo", "notifyMode": "always", "extra": 1 }] }),
        ];
        for body in cases {
            let error = parse_plan_input(&body, None).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn plan_input_rejects_unknown_malformed_and_reversed_fields() {
        let cases = [
            json!([]),
            json!({ "unknown": true }),
            json!({ "id": "" }),
            json!({ "id": 42 }),
            json!({ "name": 42 }),
            json!({ "enabled": "yes" }),
            json!({ "startTime": "7:00" }),
            json!({ "startTime": "24:00" }),
            json!({ "startTime": "07:60" }),
            json!({ "startTime": 700 }),
            json!({ "endTime": "noon" }),
            json!({ "startTime": "08:00", "endTime": "07:00" }),
            json!({ "providers": "demo" }),
            json!({ "providers": [42] }),
            json!({ "providers": [{}] }),
            json!({ "providers": [{ "providerId": "" }] }),
            json!({ "providers": [{ "providerId": "   " }] }),
            json!({ "providers": [{ "providerId": 1 }] }),
            json!({ "providers": [{ "providerId": "demo", "extra": true }] }),
            json!({ "providers": [{ "providerId": "demo", "customStartTime": "8:00" }] }),
            json!({ "providers": [{ "providerId": "demo", "customStartTime": "25:00" }] }),
            json!({ "providers": [{ "providerId": "demo", "customStartTime": 800 }] }),
        ];
        for body in cases {
            let error = parse_plan_input(&body, None).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn run_body_must_be_empty_or_null() {
        assert!(require_empty_body(&Value::Null).is_ok());
        assert!(require_empty_body(&json!({})).is_ok());
        for body in [json!([]), json!({ "force": true }), json!("x"), json!(true)] {
            assert_eq!(require_empty_body(&body).unwrap_err().status, 400, "{body}");
        }
    }

    #[test]
    fn retry_patch_accepts_full_and_partial_bodies() {
        let patch = parse_retry_patch(&json!({
            "autoRetryEnabled": false,
            "retryDelayMinutes": 5,
            "maxRetriesPerDay": 20,
            "fixedRetryEnabled": true,
            "fixedRetryTimes": ["20:00", " 12:00 "],
        }))
        .unwrap();
        assert_eq!(patch.auto_retry_enabled, Some(false));
        assert_eq!(patch.retry_delay_minutes, Some(5));
        assert_eq!(patch.max_retries_per_day, Some(20));
        assert_eq!(patch.fixed_retry_enabled, Some(true));
        assert_eq!(
            patch.fixed_retry_times,
            Some(vec!["20:00".to_string(), "12:00".to_string()])
        );

        let patch = parse_retry_patch(&json!({ "retryDelayMinutes": 720 })).unwrap();
        assert_eq!(patch.auto_retry_enabled, None);
        assert_eq!(patch.retry_delay_minutes, Some(720));
        assert!(patch.max_retries_per_day.is_none());
        assert!(patch.fixed_retry_times.is_none());

        // An empty array clears the fixed retry times.
        let patch = parse_retry_patch(&json!({ "fixedRetryTimes": [] })).unwrap();
        assert_eq!(patch.fixed_retry_times, Some(Vec::new()));
    }

    #[test]
    fn retry_patch_rejects_unknown_types_and_out_of_range_values() {
        let too_many: Vec<String> = (0..13).map(|hour| format!("{hour:02}:00")).collect();
        let cases = [
            json!([]),
            json!({}),
            json!({ "unknown": true }),
            json!({ "autoRetryEnabled": "yes" }),
            json!({ "autoRetryEnabled": null }),
            json!({ "retryDelayMinutes": 4 }),
            json!({ "retryDelayMinutes": 721 }),
            json!({ "retryDelayMinutes": 30.5 }),
            json!({ "retryDelayMinutes": -1 }),
            json!({ "retryDelayMinutes": "30" }),
            json!({ "maxRetriesPerDay": 0 }),
            json!({ "maxRetriesPerDay": 21 }),
            json!({ "maxRetriesPerDay": 1.5 }),
            json!({ "fixedRetryEnabled": 1 }),
            json!({ "fixedRetryTimes": "12:00" }),
            json!({ "fixedRetryTimes": [42] }),
            json!({ "fixedRetryTimes": [""] }),
            json!({ "fixedRetryTimes": ["noon"] }),
            json!({ "fixedRetryTimes": ["24:00"] }),
            json!({ "fixedRetryTimes": too_many }),
        ];
        for body in cases {
            let error = parse_retry_patch(&body).unwrap_err();
            assert_eq!(error.status, 400, "{body}");
        }
    }

    #[test]
    fn partial_retry_patch_merges_over_the_latest_stored_config() {
        let base = CheckinRetryConfig {
            auto_retry_enabled: true,
            retry_delay_minutes: 30,
            max_retries_per_day: 3,
            fixed_retry_enabled: false,
            fixed_retry_times: vec!["12:00".to_string(), "20:00".to_string()],
        };

        let patch = parse_retry_patch(&json!({ "retryDelayMinutes": 60 })).unwrap();
        let merged = patch.apply_to(base.clone());
        assert_eq!(merged.retry_delay_minutes, 60);
        assert!(merged.auto_retry_enabled);
        assert_eq!(merged.max_retries_per_day, 3);
        assert!(!merged.fixed_retry_enabled);
        assert_eq!(merged.fixed_retry_times, base.fixed_retry_times);

        let patch = parse_retry_patch(&json!({
            "autoRetryEnabled": false,
            "fixedRetryTimes": ["21:00"],
        }))
        .unwrap();
        let merged = patch.apply_to(base.clone());
        assert!(!merged.auto_retry_enabled);
        assert_eq!(merged.retry_delay_minutes, 30);
        assert_eq!(merged.max_retries_per_day, 3);
        assert_eq!(merged.fixed_retry_times, vec!["21:00".to_string()]);
    }

    #[test]
    fn runs_query_defaults_and_accepts_documented_filters() {
        let parsed = parse_runs_query(&HashMap::new()).unwrap();
        assert_eq!(parsed, CheckinRunsQuery::default());

        let parsed = parse_runs_query(&query(&[
            ("range", "7d"),
            ("provider", "demo"),
            ("source", "scheduled"),
            ("outcome", "action_required"),
            ("search", " primary "),
            ("limit", "1"),
        ]))
        .unwrap();
        assert_eq!(parsed.range.as_deref(), Some("7d"));
        assert_eq!(parsed.provider_id.as_deref(), Some("demo"));
        assert_eq!(parsed.source.as_deref(), Some("scheduled"));
        assert_eq!(parsed.outcome.as_deref(), Some("action_required"));
        assert_eq!(parsed.search.as_deref(), Some("primary"));
        assert_eq!(parsed.limit, Some(1));

        // `providerId` is accepted as the alias of `provider`.
        let parsed = parse_runs_query(&query(&[("providerId", "demo")])).unwrap();
        assert_eq!(parsed.provider_id.as_deref(), Some("demo"));

        let parsed = parse_runs_query(&query(&[("limit", "1000")])).unwrap();
        assert_eq!(parsed.limit, Some(1000));

        for range in RUN_RANGES {
            assert_eq!(
                parse_runs_query(&query(&[("range", range)]))
                    .unwrap()
                    .range
                    .as_deref(),
                Some(range)
            );
        }
        for source in RUN_SOURCES {
            assert_eq!(
                parse_runs_query(&query(&[("source", source)]))
                    .unwrap()
                    .source
                    .as_deref(),
                Some(source)
            );
        }
        for outcome in RUN_OUTCOMES {
            assert_eq!(
                parse_runs_query(&query(&[("outcome", outcome)]))
                    .unwrap()
                    .outcome
                    .as_deref(),
                Some(outcome)
            );
        }
    }

    #[test]
    fn runs_query_rejects_unknown_empty_and_out_of_range_values() {
        let cases = [
            vec![("range", "year")],
            vec![("range", "")],
            vec![("range", "TODAY")],
            vec![("source", "auto")],
            vec![("source", "")],
            vec![("outcome", "unknown")],
            vec![("outcome", "")],
            vec![("provider", "")],
            vec![("providerId", "   ")],
            vec![("search", "")],
            vec![("limit", "0")],
            vec![("limit", "1001")],
            vec![("limit", "abc")],
            vec![("limit", "-1")],
            vec![("limit", "1.5")],
            vec![("limit", "")],
        ];
        for entries in cases {
            let error = parse_runs_query(&query(&entries)).unwrap_err();
            assert_eq!(error.status, 400, "{entries:?}");
        }
    }

    #[test]
    fn empty_plan_ids_and_missing_plans_are_404_before_approval() {
        assert_eq!(
            require_plan_id("  ").unwrap_err().status,
            404,
            "an empty id must not reach the command"
        );

        let plans = vec![CheckinPlan {
            id: "plan-1".to_string(),
            name: "Morning".to_string(),
            ..CheckinPlan::default()
        }];
        assert_eq!(existing_plan_from(plans.clone(), "plan-1").unwrap().id, "plan-1");
        let error = existing_plan_from(plans, "missing").unwrap_err();
        assert_eq!(error.status, 404);
        assert_eq!(error.code, "not_found");
    }

    #[test]
    fn plan_labels_prefer_the_name_and_fall_back_to_the_id() {
        assert_eq!(plan_label(Some("plan-1"), " Morning "), "Morning");
        assert_eq!(plan_label(Some(" plan-1 "), "  "), "plan-1");
        assert_eq!(plan_label(None, ""), "new plan");
    }

    #[test]
    fn run_responses_are_redacted_at_the_boundary() {
        let record = CheckinRunRecord {
            id: "run-1".to_string(),
            timestamp: "2026-12-20T07:05:00+08:00".to_string(),
            beijing_day: "2026-12-20".to_string(),
            provider_id: "demo".to_string(),
            provider_name: "Demo Channel".to_string(),
            account_key: "primary".to_string(),
            account_display_name: "Primary Account".to_string(),
            source: "scheduled".to_string(),
            plan_id: "plan-1".to_string(),
            plan_name: "Morning".to_string(),
            window_label: "07:00-07:30".to_string(),
            outcome: "failed".to_string(),
            credit: None,
            streak: None,
            message: Some(
                "upstream rejected api_key = \"sk-live-secret\" (token: tok-123)".to_string(),
            ),
        };
        let response = json!({ "items": [record], "total": 1 });
        let value = redacted(serde_json::to_value(response).unwrap());
        let text = value.to_string();
        assert!(!text.contains("sk-live-secret"), "text: {text}");
        assert!(!text.contains("tok-123"), "text: {text}");

        let item = &value["items"][0];
        assert_eq!(item["providerName"], "Demo Channel");
        assert_eq!(item["accountDisplayName"], "Primary Account");
        assert_eq!(item["outcome"], "failed");
        assert_eq!(item["planId"], "plan-1");
        assert_eq!(item["beijingDay"], "2026-12-20");
    }
}
