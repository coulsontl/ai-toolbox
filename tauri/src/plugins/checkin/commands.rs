//! Tauri commands for check-in orchestration.
//!
//! Every mutation persists through [`super::store`] or [`super::runs`] and
//! emits `plugin-checkin-changed` so the check-in page and any other open
//! view refresh their snapshot immediately. `plugins_account_checkin` keeps
//! its existing signature and emits the same event through the scheduler's
//! captured app handle.

use std::collections::HashMap;

use serde_json::json;
use crate::host::{AppHandle, State};

use crate::plugins::PluginManagerState;

use super::planner;
use super::runs;
use super::scheduler::emit_checkin_changed;
use super::store;
use super::types::{
    CheckinPlan, CheckinPlanInput, CheckinRetryConfig, CheckinRunRecord, CheckinRunsQuery,
    CheckinRunsResponse, CheckinScheduleConfig, CheckinScheduleSnapshot, RunCheckinPlanResult,
};

/// Current schedule configuration, per-account slot statuses, window groups
/// and the next global run estimate.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_get_snapshot(
    manager: State<'_, PluginManagerState>,
) -> Result<CheckinScheduleSnapshot, String> {
    let provider_names = store::provider_display_names(manager.inner());
    let cached_provider_rows = manager.gateway().cached_provider_rows();
    store::build_snapshot(
        manager.db(),
        manager.paths(),
        &provider_names,
        &cached_provider_rows,
        planner::beijing_now(),
    )
}

/// Turn the whole check-in schedule on or off.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_set_enabled(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    enabled: bool,
) -> Result<CheckinScheduleConfig, String> {
    let config = store::set_schedule_enabled(manager.db(), enabled)?;
    emit_checkin_changed(
        &app,
        json!({ "change": "schedule", "enabled": config.enabled }),
    );
    Ok(config)
}

/// Create or update one plan. Included providers are removed from every
/// other plan and the channel-level switches are resynced.
#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_upsert_plan(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    input: CheckinPlanInput,
) -> Result<CheckinPlan, String> {
    let saved = store::upsert_plan(manager.db(), input)?;
    emit_checkin_changed(&app, json!({ "change": "plan", "planId": saved.id }));
    Ok(saved)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_delete_plan(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plan_id: String,
) -> Result<(), String> {
    store::delete_plan(manager.db(), &plan_id)?;
    emit_checkin_changed(
        &app,
        json!({ "change": "plan", "planId": plan_id.trim(), "deleted": true }),
    );
    Ok(())
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_set_plan_enabled(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plan_id: String,
    enabled: bool,
) -> Result<CheckinPlan, String> {
    let plan = store::set_plan_enabled(manager.db(), &plan_id, enabled)?;
    emit_checkin_changed(
        &app,
        json!({ "change": "plan", "planId": plan.id, "enabled": plan.enabled }),
    );
    Ok(plan)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_save_retry_config(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    retry: CheckinRetryConfig,
) -> Result<CheckinRetryConfig, String> {
    let saved = store::save_retry_config(manager.db(), retry)?;
    emit_checkin_changed(&app, json!({ "change": "retry" }));
    Ok(saved)
}

/// Run every eligible account of one plan immediately (`source = "manual"`).
#[ai_toolbox_rpc_macros::command]
pub async fn plugins_checkin_run_plan_now(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
    plan_id: String,
) -> Result<RunCheckinPlanResult, String> {
    let manager_state = manager.inner().clone();
    let result = manager_state
        .checkin()
        .run_plan_now(manager_state.clone(), Some(&app), &plan_id)
        .await?;
    emit_checkin_changed(
        &app,
        json!({
            "change": "plan-run",
            "planId": result.plan_id,
            "total": result.total,
            "succeeded": result.succeeded,
            "failed": result.failed,
            "skipped": result.skipped,
        }),
    );
    Ok(result)
}

/// Fill missing or id-equal historical provider names with the current
/// display name without rewriting the persisted JSONL run files.
fn enrich_run_provider_names(
    items: &mut [CheckinRunRecord],
    provider_names: &HashMap<String, String>,
) {
    for item in items {
        let provider_id = item.provider_id.trim();
        let provider_name = item.provider_name.trim();
        if provider_name.is_empty() || provider_name == provider_id {
            if let Some(display_name) = provider_names.get(provider_id) {
                let display_name = display_name.trim();
                if !display_name.is_empty() {
                    item.provider_name = display_name.to_string();
                }
            }
        }
    }
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_list_runs(
    manager: State<'_, PluginManagerState>,
    query: Option<CheckinRunsQuery>,
) -> Result<CheckinRunsResponse, String> {
    let mut response = runs::list_runs(manager.paths(), query.unwrap_or_default())?;
    let provider_names = store::provider_display_names(manager.inner());
    enrich_run_provider_names(&mut response.items, &provider_names);
    Ok(response)
}

#[ai_toolbox_rpc_macros::command]
pub fn plugins_checkin_clear_runs(
    app: AppHandle,
    manager: State<'_, PluginManagerState>,
) -> Result<usize, String> {
    let removed = runs::clear_runs(manager.paths())?;
    emit_checkin_changed(&app, json!({ "change": "runs-cleared", "removed": removed }));
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrich_run_provider_names_uses_live_names_only_when_needed() {
        let provider_names = HashMap::from([
            ("anyrouter".to_string(), "AnyRouter".to_string()),
            ("known".to_string(), "Known Channel".to_string()),
        ]);
        let mut items = vec![
            CheckinRunRecord {
                provider_id: "anyrouter".to_string(),
                provider_name: "anyrouter".to_string(),
                ..Default::default()
            },
            CheckinRunRecord {
                provider_id: "known".to_string(),
                provider_name: "Historical Name".to_string(),
                ..Default::default()
            },
            CheckinRunRecord {
                provider_id: "uninstalled".to_string(),
                provider_name: "uninstalled".to_string(),
                ..Default::default()
            },
        ];

        enrich_run_provider_names(&mut items, &provider_names);

        assert_eq!(items[0].provider_name, "AnyRouter");
        assert_eq!(items[1].provider_name, "Historical Name");
        assert_eq!(items[2].provider_name, "uninstalled");
    }
}
