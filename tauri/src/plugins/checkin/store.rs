//! Persistence, bidirectional auto-check-in switch sync and snapshot
//! assembly for check-in orchestration.
//!
//! The whole schedule is one `plugin_entity` record (`checkin_schedule`,
//! id `config`), so no physical table or schema migration is involved. Plans
//! are mutually exclusive per provider: saving a plan removes its providers
//! from every other plan, and the channel-level `provider_auto_checkin` map is
//! kept in sync in both directions.
//!
//! Deadlock rule: never call another public `SqliteDbState` helper inside a
//! `with_conn` closure. Every function here acquires the connection lock only
//! for one short read or write and composes them sequentially.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, FixedOffset};
use serde_json::Value;

use crate::db::helpers::{db_get, db_put};
use crate::db::schema::{DbTable, PluginEntityKind};
use crate::db::SqliteDbState;
use crate::plugins::background_tasks::{
    account_plugin_enabled, PluginResolutionContext,
};
use crate::plugins::bun_host::auth::{self, PluginAccountSummary};
use crate::plugins::gateway_bridge::PluginProviderRow;
use crate::plugins::paths::PluginPaths;
use crate::plugins::store as plugin_store;
use crate::plugins::types::{InstalledPluginRecord, PluginAccountMetaRecord};

use super::planner::{self, CheckinAccountInput};
use super::runs;
use super::types::{
    CheckinAccountSlotView, CheckinNotifyMode, CheckinPlan, CheckinPlanInput,
    CheckinPlanOverview, CheckinPlanProvider, CheckinRetryConfig, CheckinScheduleConfig,
    CheckinScheduleSnapshot, CheckinWindowGroupView, RecordCheckinContext,
};

pub const CONFIG_RECORD_ID: &str = "config";
pub const DEFAULT_PLAN_ID: &str = "default";

fn table() -> DbTable {
    DbTable::PluginEntity(PluginEntityKind::CheckinSchedule)
}

/// Normalize target notification channel ids: trim, drop blanks and dedupe
/// while preserving the first-seen order.
pub fn normalize_notify_channel_ids(ids: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for raw in ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() || normalized.iter().any(|existing| existing == trimmed) {
            continue;
        }
        normalized.push(trimmed.to_string());
    }
    normalized
}

fn now_rfc3339() -> String {
    planner::beijing_now().to_rfc3339()
}

pub(crate) fn read_config(db: &SqliteDbState) -> Result<Option<CheckinScheduleConfig>, String> {
    let value = db.with_conn(|conn| db_get(conn, table(), CONFIG_RECORD_ID))?;
    value
        .map(|value| {
            serde_json::from_value::<CheckinScheduleConfig>(value)
                .map_err(|error| format!("Failed to decode the check-in schedule: {error}"))
        })
        .transpose()
}

fn save_config(db: &SqliteDbState, config: &CheckinScheduleConfig) -> Result<(), String> {
    let value = serde_json::to_value(config)
        .map_err(|error| format!("Failed to encode the check-in schedule: {error}"))?;
    db.with_conn(|conn| db_put(conn, table(), CONFIG_RECORD_ID, &value))
}

/// Load the singleton schedule, bootstrapping it from the existing
/// channel-level auto check-in switches on first access. Missing records get
/// a default `07:00-07:30` plan so the orchestration UI opens on an editable
/// plan even when no channel opted in yet.
pub fn load_config(db: &SqliteDbState) -> Result<CheckinScheduleConfig, String> {
    if let Some(mut config) = read_config(db)? {
        if config.random_seed.trim().is_empty() {
            config.random_seed = super::types::generate_random_seed();
            config.updated_at = now_rfc3339();
            save_config(db, &config)?;
        }
        return Ok(config);
    }
    let config = bootstrap_default_config(db)?;
    save_config(db, &config)?;
    Ok(config)
}

fn bootstrap_default_config(db: &SqliteDbState) -> Result<CheckinScheduleConfig, String> {
    let switches = plugin_store::resolve_provider_auto_checkin(db)?;
    let mut enabled_providers: Vec<String> = switches
        .into_iter()
        .filter(|(provider_id, enabled)| *enabled && !provider_id.trim().is_empty())
        .map(|(provider_id, _)| provider_id)
        .collect();
    enabled_providers.sort();
    let providers = enabled_providers
        .into_iter()
        .map(|provider_id| CheckinPlanProvider {
            provider_id,
            custom_start_time: None,
            notify_mode: CheckinNotifyMode::Off,
            notify_channel_ids: Vec::new(),
        })
        .collect();
    Ok(CheckinScheduleConfig {
        enabled: true,
        random_seed: super::types::generate_random_seed(),
        plans: vec![CheckinPlan {
            id: DEFAULT_PLAN_ID.to_string(),
            name: String::new(),
            enabled: true,
            start_time: super::types::DEFAULT_CHECKIN_START_TIME.to_string(),
            end_time: super::types::DEFAULT_CHECKIN_END_TIME.to_string(),
            providers,
            last_run_at: None,
        }],
        retry: CheckinRetryConfig::default(),
        updated_at: now_rfc3339(),
    })
}

fn collect_provider_ids(config: &CheckinScheduleConfig) -> HashSet<String> {
    config
        .plans
        .iter()
        .flat_map(|plan| plan.providers.iter())
        .map(|provider| provider.provider_id.trim().to_string())
        .filter(|provider_id| !provider_id.is_empty())
        .collect()
}

fn sync_provider_switches(
    db: &SqliteDbState,
    config: &CheckinScheduleConfig,
    affected_providers: &HashSet<String>,
) -> Result<(), String> {
    let enabled_providers: HashSet<String> = config
        .plans
        .iter()
        .filter(|plan| plan.enabled)
        .flat_map(|plan| plan.providers.iter())
        .map(|provider| provider.provider_id.trim().to_string())
        .filter(|provider_id| !provider_id.is_empty())
        .collect();
    let mut updates = HashMap::new();
    for provider_id in affected_providers {
        let trimmed = provider_id.trim();
        if trimmed.is_empty() {
            continue;
        }
        updates.insert(trimmed.to_string(), enabled_providers.contains(trimmed));
    }
    plugin_store::update_provider_auto_checkin_switches(db, &updates)
}

/// Persist one plan. Validation rejects malformed windows and custom start
/// times; providers are deduped and removed from every other plan (mutual
/// exclusion); affected channel switches are resynced afterwards.
pub fn upsert_plan(
    db: &SqliteDbState,
    input: CheckinPlanInput,
) -> Result<CheckinPlan, String> {
    let old_config = load_config(db)?;
    let old_providers = collect_provider_ids(&old_config);

    let start_mins = planner::parse_hhmm(&input.start_time).ok_or_else(|| {
        format!(
            "Invalid plan start time '{}', expected HH:mm",
            input.start_time
        )
    })?;
    let end_mins = planner::parse_hhmm(&input.end_time).ok_or_else(|| {
        format!("Invalid plan end time '{}', expected HH:mm", input.end_time)
    })?;
    if end_mins < start_mins {
        return Err("Plan end time must not be earlier than its start time".to_string());
    }

    let mut providers = Vec::new();
    let mut seen_providers = HashSet::new();
    for provider in input.providers {
        let provider_id = provider.provider_id.trim();
        if provider_id.is_empty() || !seen_providers.insert(provider_id.to_string()) {
            continue;
        }
        let custom_start_time = match provider
            .custom_start_time
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            Some(value) => {
                let minutes = planner::parse_hhmm(value).ok_or_else(|| {
                    format!(
                        "Invalid custom start time '{value}' for provider '{provider_id}', expected HH:mm"
                    )
                })?;
                Some(planner::format_hhmm(minutes))
            }
            None => None,
        };
        providers.push(CheckinPlanProvider {
            provider_id: provider_id.to_string(),
            custom_start_time,
            notify_mode: provider.notify_mode,
            notify_channel_ids: normalize_notify_channel_ids(&provider.notify_channel_ids),
        });
    }

    let plan_id = input
        .id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("plan-{}", uuid::Uuid::new_v4().simple()));
    let existing_index = old_config.plans.iter().position(|plan| plan.id == plan_id);
    let last_run_at = existing_index
        .map(|index| old_config.plans[index].last_run_at.clone())
        .unwrap_or(None);
    let plan = CheckinPlan {
        id: plan_id.clone(),
        name: input.name.trim().to_string(),
        enabled: input.enabled.unwrap_or(true),
        start_time: planner::format_hhmm(start_mins),
        end_time: planner::format_hhmm(end_mins),
        providers: providers.clone(),
        last_run_at,
    };

    let provider_set: HashSet<String> = providers
        .iter()
        .map(|provider| provider.provider_id.clone())
        .collect();
    let mut config = old_config;
    for other in &mut config.plans {
        if other.id == plan_id {
            continue;
        }
        other
            .providers
            .retain(|provider| !provider_set.contains(&provider.provider_id));
    }
    if let Some(index) = existing_index {
        config.plans[index] = plan.clone();
    } else {
        config.plans.push(plan.clone());
    }
    config.updated_at = now_rfc3339();
    save_config(db, &config)?;

    let mut affected = old_providers;
    affected.extend(collect_provider_ids(&config));
    affected.extend(provider_set);
    sync_provider_switches(db, &config, &affected)?;
    Ok(plan)
}

pub fn delete_plan(db: &SqliteDbState, plan_id: &str) -> Result<(), String> {
    let plan_id = plan_id.trim();
    if plan_id.is_empty() {
        return Err("A plan id is required".to_string());
    }
    let mut config = load_config(db)?;
    let old_providers = collect_provider_ids(&config);
    let before = config.plans.len();
    config.plans.retain(|plan| plan.id != plan_id);
    if config.plans.len() == before {
        return Err(format!("Check-in plan '{plan_id}' was not found"));
    }
    config.updated_at = now_rfc3339();
    save_config(db, &config)?;
    sync_provider_switches(db, &config, &old_providers)?;
    Ok(())
}

pub fn set_plan_enabled(
    db: &SqliteDbState,
    plan_id: &str,
    enabled: bool,
) -> Result<CheckinPlan, String> {
    let plan_id = plan_id.trim();
    if plan_id.is_empty() {
        return Err("A plan id is required".to_string());
    }
    let mut config = load_config(db)?;
    let affected = collect_provider_ids(&config);
    let mut updated = None;
    for plan in &mut config.plans {
        if plan.id == plan_id {
            plan.enabled = enabled;
            updated = Some(plan.clone());
        }
    }
    let plan = updated.ok_or_else(|| format!("Check-in plan '{plan_id}' was not found"))?;
    config.updated_at = now_rfc3339();
    save_config(db, &config)?;
    sync_provider_switches(db, &config, &affected)?;
    Ok(plan)
}

pub fn set_schedule_enabled(
    db: &SqliteDbState,
    enabled: bool,
) -> Result<CheckinScheduleConfig, String> {
    let mut config = load_config(db)?;
    config.enabled = enabled;
    config.updated_at = now_rfc3339();
    save_config(db, &config)?;
    Ok(config)
}

pub fn save_retry_config(
    db: &SqliteDbState,
    retry: CheckinRetryConfig,
) -> Result<CheckinRetryConfig, String> {
    let normalized = retry.normalize()?;
    let mut config = load_config(db)?;
    config.retry = normalized.clone();
    config.updated_at = now_rfc3339();
    save_config(db, &config)?;
    Ok(normalized)
}

/// Stamp `last_run_at` on one plan after an account check-in finished.
///
/// Read-modify-write happens inside one connection closure so a concurrently
/// saved plan edit is never overwritten by a stale snapshot.
pub fn note_plan_last_run(
    db: &SqliteDbState,
    plan_id: &str,
    timestamp: &str,
) -> Result<(), String> {
    let plan_id = plan_id.trim();
    if plan_id.is_empty() {
        return Ok(());
    }
    db.with_conn(|conn| {
        let Some(value) = db_get(conn, table(), CONFIG_RECORD_ID)? else {
            return Ok(());
        };
        let mut config: CheckinScheduleConfig = serde_json::from_value(value)
            .map_err(|error| format!("Failed to decode the check-in schedule: {error}"))?;
        let mut changed = false;
        for plan in &mut config.plans {
            if plan.id == plan_id {
                plan.last_run_at = Some(timestamp.to_string());
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        config.updated_at = now_rfc3339();
        let value = serde_json::to_value(&config)
            .map_err(|error| format!("Failed to encode the check-in schedule: {error}"))?;
        db_put(conn, table(), CONFIG_RECORD_ID, &value)
    })
}

/// Reverse sync from `plugins::store::set_provider_auto_checkin`.
///
/// - `enabled == true`: make sure the provider is in an enabled plan. If it is
///   already in one, leave the plans alone; otherwise remove it from any
///   disabled plan and add it to the first enabled plan, enabling/creating the
///   default `07:00-07:30` plan when no enabled plan exists.
/// - `enabled == false`: remove it from every plan.
pub fn apply_provider_switch_to_plans(
    db: &SqliteDbState,
    provider_id: &str,
    enabled: bool,
) -> Result<(), String> {
    let provider_id = provider_id.trim();
    if provider_id.is_empty() {
        return Err("Provider id cannot be empty".to_string());
    }
    let mut config = load_config(db)?;
    let old_providers = collect_provider_ids(&config);
    let mut changed = false;

    if enabled {
        let already_in_enabled_plan = config.plans.iter().any(|plan| {
            plan.enabled
                && plan
                    .providers
                    .iter()
                    .any(|provider| provider.provider_id == provider_id)
        });
        if !already_in_enabled_plan {
            for plan in &mut config.plans {
                plan.providers
                    .retain(|provider| provider.provider_id != provider_id);
            }
            let target_index = if let Some(index) =
                config.plans.iter().position(|plan| plan.enabled)
            {
                index
            } else if let Some(index) = config
                .plans
                .iter()
                .position(|plan| plan.id == DEFAULT_PLAN_ID)
            {
                config.plans[index].enabled = true;
                index
            } else {
                config.plans.insert(0, CheckinPlan::default());
                0
            };
            config.plans[target_index]
                .providers
                .push(CheckinPlanProvider {
                    provider_id: provider_id.to_string(),
                    custom_start_time: None,
                    notify_mode: CheckinNotifyMode::Off,
                    notify_channel_ids: Vec::new(),
                });
            changed = true;
        }
    } else {
        for plan in &mut config.plans {
            let before = plan.providers.len();
            plan.providers
                .retain(|provider| provider.provider_id != provider_id);
            if plan.providers.len() != before {
                changed = true;
            }
        }
    }

    if changed {
        config.updated_at = now_rfc3339();
        save_config(db, &config)?;
        let mut affected = old_providers;
        affected.extend(collect_provider_ids(&config));
        affected.insert(provider_id.to_string());
        sync_provider_switches(db, &config, &affected)?;
    } else if enabled {
        let mut updates = HashMap::new();
        updates.insert(provider_id.to_string(), true);
        plugin_store::update_provider_auto_checkin_switches(db, &updates)?;
    }
    Ok(())
}

/// Remove providers from every plan and force their channel auto check-in
/// switches off.
///
/// Used when a plugin is uninstalled or when the snapshot finds providers no
/// installed plugin serves any more. The schedule record is read but never
/// bootstrapped, so uninstalling a plugin cannot create a schedule. Switches
/// are written as explicit `false` entries (never deleted) so a legacy
/// `AccountMeta.auto_checkin == true` cannot resurrect them on a future
/// bootstrap.
pub fn remove_providers_from_plans(
    db: &SqliteDbState,
    provider_ids: &HashSet<String>,
) -> Result<bool, String> {
    let target_ids: HashSet<String> = provider_ids
        .iter()
        .map(|provider_id| provider_id.trim())
        .filter(|provider_id| !provider_id.is_empty())
        .map(str::to_string)
        .collect();
    if target_ids.is_empty() {
        return Ok(false);
    }

    let mut changed = false;
    let mut removed_providers: HashSet<String> = HashSet::new();
    if let Some(mut config) = read_config(db)? {
        let mut plan_changed = false;
        for plan in &mut config.plans {
            let before = plan.providers.len();
            plan.providers.retain(|provider| {
                let provider_id = provider.provider_id.trim();
                if target_ids.contains(provider_id) {
                    removed_providers.insert(provider_id.to_string());
                    false
                } else {
                    true
                }
            });
            if plan.providers.len() != before {
                plan_changed = true;
            }
        }
        if plan_changed {
            config.updated_at = now_rfc3339();
            save_config(db, &config)?;
            changed = true;
        }
    }

    let resolved = plugin_store::resolve_provider_auto_checkin(db)?;
    let mut updates = HashMap::new();
    for provider_id in &target_ids {
        let effective = resolved.get(provider_id).copied().unwrap_or(false);
        if effective || removed_providers.contains(provider_id) {
            updates.insert(provider_id.clone(), false);
        }
    }
    if !updates.is_empty() {
        plugin_store::update_provider_auto_checkin_switches(db, &updates)?;
        changed = true;
    }
    Ok(changed)
}

// ---- runtime inputs and snapshot -------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct RuntimeAccounts {
    pub accounts: Vec<PluginAccountSummary>,
    pub metas: HashMap<String, PluginAccountMetaRecord>,
    /// Installed plugin records resolved against the cached provider listing.
    pub plugin_resolution: PluginResolutionContext,
}

/// Read the sign-in list, account metadata and installed plugin state that
/// feed scheduling. A broken or missing `plugin-auth.json` degrades to "no
/// signed-in accounts" so the snapshot still renders.
///
/// `cached_provider_rows` is the already-cached gateway provider listing (an
/// empty slice is fine); resolving never starts the Bun host.
pub fn load_runtime_accounts(
    db: &SqliteDbState,
    paths: &PluginPaths,
    cached_provider_rows: &[PluginProviderRow],
) -> Result<RuntimeAccounts, String> {
    let accounts = match auth::list_accounts(db, paths) {
        Ok(accounts) => accounts,
        Err(error) => {
            log::warn!("Failed to read plugin accounts for check-in scheduling: {error}");
            Vec::new()
        }
    };
    let metas = plugin_store::list_account_metas(db)?
        .into_iter()
        .map(|meta| (meta.id.clone(), meta))
        .collect();
    let records: Vec<InstalledPluginRecord> = plugin_store::list_installed_plugins(db)?;
    let plugin_resolution = PluginResolutionContext::from_records(&records, cached_provider_rows);
    Ok(RuntimeAccounts {
        accounts,
        metas,
        plugin_resolution,
    })
}

/// Display names for providers: the cached provider listing first, then the
/// declaring plugin's display name, then the provider id itself.
pub fn provider_display_names(
    manager: &crate::plugins::PluginManagerState,
) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for row in manager.gateway().cached_provider_rows() {
        let name = row.name.trim();
        if !name.is_empty() {
            names.insert(row.id.clone(), name.to_string());
        }
    }
    if let Ok(records) = plugin_store::list_installed_plugins(manager.db()) {
        for record in records {
            let display = record.display_name.trim();
            for provider_id in &record.providers {
                if !names.contains_key(provider_id) {
                    let fallback = if display.is_empty() {
                        provider_id.clone()
                    } else {
                        display.to_string()
                    };
                    names.insert(provider_id.clone(), fallback);
                }
            }
        }
    }
    names
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Expand the config's plans into per-account inputs with deterministic
/// today's slots. Only enabled accounts of each plan provider are included.
pub fn build_account_inputs(
    config: &CheckinScheduleConfig,
    today: &str,
    runtime: &RuntimeAccounts,
    provider_names: &HashMap<String, String>,
) -> Vec<CheckinAccountInput> {
    let mut inputs = Vec::new();
    for plan in &config.plans {
        for plan_provider in &plan.providers {
            let provider_id = plan_provider.provider_id.trim();
            if provider_id.is_empty() {
                continue;
            }
            let (window_start_mins, window_end_mins) =
                planner::resolve_provider_window(plan, plan_provider.custom_start_time.as_deref());
            let provider_accounts: Vec<&PluginAccountSummary> = runtime
                .accounts
                .iter()
                .filter(|account| account.provider == provider_id && account.enabled)
                .collect();
            if provider_accounts.is_empty() {
                continue;
            }
            let account_keys: Vec<String> = provider_accounts
                .iter()
                .map(|account| account.account.clone())
                .collect();
            let slots = planner::compute_account_slots_for_provider(
                &config.random_seed,
                today,
                &plan.id,
                provider_id,
                &account_keys,
                window_start_mins * 60,
                window_end_mins * 60,
            );
            let provider_name = provider_names
                .get(provider_id)
                .and_then(|name| non_empty(name))
                .unwrap_or_else(|| provider_id.to_string());
            for slot in slots {
                let account = provider_accounts
                    .iter()
                    .find(|account| account.account == slot.account_key)
                    .copied();
                let stored_meta = runtime.metas.get(&slot.account_key);
                let meta = stored_meta.cloned().unwrap_or_else(|| PluginAccountMetaRecord {
                    id: slot.account_key.clone(),
                    provider_id: provider_id.to_string(),
                    ..PluginAccountMetaRecord::default()
                });
                let plugin_enabled = account_plugin_enabled(
                    stored_meta,
                    provider_id,
                    &runtime.plugin_resolution,
                );
                let account_display_name = account
                    .and_then(|account| non_empty(&account.display_name))
                    .or_else(|| non_empty(&meta.display_name))
                    .unwrap_or_else(|| slot.account_key.clone());
                inputs.push(CheckinAccountInput {
                    plan_id: plan.id.clone(),
                    plan_name: plan.name.clone(),
                    plan_enabled: plan.enabled,
                    provider_id: provider_id.to_string(),
                    provider_name: provider_name.clone(),
                    account_key: slot.account_key,
                    account_display_name,
                    account_enabled: true,
                    plugin_enabled,
                    window_start_mins,
                    window_end_mins,
                    scheduled_secs: slot.scheduled_secs,
                    meta,
                    notify_mode: plan_provider.notify_mode,
                    notify_channel_ids: plan_provider.notify_channel_ids.clone(),
                });
            }
        }
    }
    inputs
}

fn build_slot_view(
    config: &CheckinScheduleConfig,
    input: &CheckinAccountInput,
    today: &str,
    now: DateTime<FixedOffset>,
) -> CheckinAccountSlotView {
    let meta = &input.meta;
    let window_start = planner::format_hhmm(input.window_start_mins);
    let window_end = planner::format_hhmm(input.window_end_mins);
    let scheduled_at = planner::beijing_datetime_for_day(today, input.scheduled_secs)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_default();
    let scheduled_time = planner::format_hhmm(input.scheduled_secs / 60);
    CheckinAccountSlotView {
        provider_id: input.provider_id.clone(),
        account_key: input.account_key.clone(),
        display_name: input.account_display_name.clone(),
        plan_id: input.plan_id.clone(),
        plan_name: input.plan_name.clone(),
        window_start,
        window_end,
        scheduled_at,
        scheduled_time,
        status: planner::classify_slot_status(meta, today, now).to_string(),
        last_checkin_outcome: meta.last_checkin_outcome.clone(),
        last_checkin_at: meta.last_checkin_at.clone(),
        last_checkin_message: meta.last_checkin_message.clone(),
        last_checkin_until: meta.last_checkin_until.clone(),
        retry_count_today: if planner::vendor_day_rolled(meta, now) {
            0
        } else {
            planner::effective_retry_count(meta, today)
        },
        next_retry_at: planner::next_retry_at_for(
            meta,
            &config.retry,
            input.scheduled_secs,
            today,
            now,
        ),
    }
}

fn build_window_groups(slots: &[CheckinAccountSlotView]) -> Vec<CheckinWindowGroupView> {
    let mut groups: BTreeMap<(String, String), CheckinWindowGroupView> = BTreeMap::new();
    for slot in slots {
        let key = (slot.window_start.clone(), slot.window_end.clone());
        let group = groups.entry(key).or_insert_with(|| CheckinWindowGroupView {
            window_start: slot.window_start.clone(),
            window_end: slot.window_end.clone(),
            provider_ids: Vec::new(),
            total_accounts: 0,
            completed_accounts: 0,
            failed_accounts: 0,
        });
        if !group.provider_ids.contains(&slot.provider_id) {
            group.provider_ids.push(slot.provider_id.clone());
        }
        group.total_accounts += 1;
        if matches!(slot.status.as_str(), "done" | "settled") {
            group.completed_accounts += 1;
        } else if slot.status == "failed" {
            group.failed_accounts += 1;
        }
    }
    groups.into_values().collect()
}

/// Build the UI snapshot from DB + auth + plugin state in one pure assembly.
pub fn build_snapshot(
    db: &SqliteDbState,
    paths: &PluginPaths,
    provider_names: &HashMap<String, String>,
    cached_provider_rows: &[PluginProviderRow],
    now: DateTime<FixedOffset>,
) -> Result<CheckinScheduleSnapshot, String> {
    let mut config = load_config(db)?;
    let runtime = load_runtime_accounts(db, paths, cached_provider_rows)?;
    // Self-heal historical residue: a plan provider no installed plugin
    // serves any more is stripped from every plan and forced off once. In
    // normal operation this set is empty and nothing is written.
    let orphaned_providers: HashSet<String> = config
        .plans
        .iter()
        .flat_map(|plan| plan.providers.iter())
        .map(|provider| provider.provider_id.trim().to_string())
        .filter(|provider_id| {
            runtime
                .plugin_resolution
                .is_provably_uninstalled_provider(provider_id, &runtime.metas)
        })
        .collect();
    if !orphaned_providers.is_empty() {
        remove_providers_from_plans(db, &orphaned_providers)?;
        config = load_config(db)?;
    }
    let today = planner::beijing_day(now);
    let inputs = build_account_inputs(&config, &today, &runtime, provider_names);
    let next_run_at = planner::compute_next_run_at(&config, &inputs, now);

    let mut plans_overview = Vec::with_capacity(config.plans.len());
    let mut today_total_accounts = 0;
    let mut today_completed_accounts = 0;
    let mut today_failed_accounts = 0;
    for plan in &config.plans {
        // Disabled or uninstalled plugins stay out of the visible schedule:
        // `build_account_inputs` still returns them with `plugin_enabled ==
        // false` so `run_plan_now` can log their skips, but they must not
        // appear as pending slots / windows / totals.
        let slots: Vec<CheckinAccountSlotView> = inputs
            .iter()
            .filter(|input| input.plan_id == plan.id && input.plugin_enabled)
            .map(|input| build_slot_view(&config, input, &today, now))
            .collect();
        let total_accounts = slots.len();
        let completed_accounts = slots
            .iter()
            .filter(|slot| matches!(slot.status.as_str(), "done" | "settled"))
            .count();
        let failed_accounts = slots
            .iter()
            .filter(|slot| slot.status == "failed")
            .count();
        let windows = build_window_groups(&slots);
        today_total_accounts += total_accounts;
        today_completed_accounts += completed_accounts;
        today_failed_accounts += failed_accounts;
        plans_overview.push(CheckinPlanOverview {
            plan: plan.clone(),
            total_accounts,
            completed_accounts,
            failed_accounts,
            windows,
            slots,
        });
    }

    Ok(CheckinScheduleSnapshot {
        beijing_day: today,
        server_time: now.to_rfc3339(),
        config,
        next_run_at,
        today_total_accounts,
        today_completed_accounts,
        today_failed_accounts,
        plans: plans_overview,
    })
}

/// Find the plan + window label that owns `provider_id`, used to tag manual
/// single-account runs.
pub fn plan_context_for_provider(
    config: &CheckinScheduleConfig,
    provider_id: &str,
) -> (String, String, String) {
    let provider_id = provider_id.trim();
    for plan in &config.plans {
        if let Some(provider) = plan
            .providers
            .iter()
            .find(|provider| provider.provider_id.trim() == provider_id)
        {
            let (start_mins, end_mins) =
                planner::resolve_provider_window(plan, provider.custom_start_time.as_deref());
            return (
                plan.id.clone(),
                plan.name.clone(),
                planner::window_label(start_mins, end_mins),
            );
        }
    }
    (String::new(), String::new(), String::new())
}

// ---- check-in result recording ----------------------------------------------

/// Apply one check-in result to an account metadata record, maintaining the
/// per-day retry counter and fixed-retry slot marker.
pub fn apply_checkin_result_to_record(
    record: &mut PluginAccountMetaRecord,
    result: &Value,
    source: &str,
    fixed_retry_slot: Option<&str>,
    now: DateTime<FixedOffset>,
) {
    let today = planner::beijing_day(now);
    let same_day = record.last_checkin_day.as_deref() == Some(today.as_str());
    let previous_retry_count = if same_day {
        record.last_checkin_retry_count
    } else {
        0
    };
    if !same_day {
        record.last_checkin_retry_count = 0;
        record.last_fixed_retry_slot = None;
    }

    let outcome = result
        .get("outcome")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|outcome| !outcome.is_empty())
        .unwrap_or("failed")
        .to_string();
    record.last_checkin_day = Some(today);
    record.last_checkin_outcome = Some(outcome);
    record.last_checkin_at = Some(now.to_rfc3339());
    record.last_checkin_message = result
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map(str::to_string);
    record.last_checkin_credit = result.get("credit").and_then(Value::as_f64);
    record.last_checkin_streak = result.get("streak").and_then(Value::as_u64).or_else(|| {
        result
            .get("streak")
            .and_then(Value::as_f64)
            .filter(|streak| *streak >= 0.0)
            .map(|streak| streak.round() as u64)
    });
    record.last_checkin_until = result
        .get("until")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|until| !until.is_empty())
        .map(str::to_string);
    record.last_checkin_retry_count = if source == "retry" {
        previous_retry_count.saturating_add(1)
    } else {
        0
    };
    if let Some(slot) = fixed_retry_slot.map(str::trim).filter(|slot| !slot.is_empty()) {
        record.last_fixed_retry_slot = Some(slot.to_string());
    }
}

/// Update account metadata for one check-in result without writing run logs.
pub fn record_meta_checkin_result(
    db: &SqliteDbState,
    provider: &str,
    account: Option<&str>,
    source: &str,
    fixed_retry_slot: Option<&str>,
    result: &Value,
    now: DateTime<FixedOffset>,
) -> Result<PluginAccountMetaRecord, String> {
    let provider = provider.trim();
    if provider.is_empty() {
        return Err("A provider is required to save a check-in".to_string());
    }
    let account_key = account
        .map(str::trim)
        .filter(|account| !account.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| provider.to_string());
    let mut record =
        crate::plugins::background_tasks::find_account_meta(db, &account_key, provider)?;
    apply_checkin_result_to_record(&mut record, result, source, fixed_retry_slot, now);
    plugin_store::upsert_account_meta(db, &record)
}

fn next_run_sequence() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

/// Unified result landing: update account metadata, append the JSONL run
/// record and stamp the plan's `last_run_at`.
pub fn record_checkin_outcome(
    db: &SqliteDbState,
    paths: &PluginPaths,
    context: &RecordCheckinContext,
    result: &Value,
    now: DateTime<FixedOffset>,
) -> Result<super::types::CheckinRunRecord, String> {
    let saved_meta = record_meta_checkin_result(
        db,
        &context.provider_id,
        Some(&context.account_key),
        &context.source,
        context.fixed_retry_slot.as_deref(),
        result,
        now,
    )?;
    let account_key = if context.account_key.trim().is_empty() {
        context.provider_id.trim().to_string()
    } else {
        context.account_key.trim().to_string()
    };
    let account_display_name = if context.account_display_name.trim().is_empty() {
        non_empty(&saved_meta.display_name).unwrap_or_else(|| account_key.clone())
    } else {
        context.account_display_name.trim().to_string()
    };
    let provider_name = if context.provider_name.trim().is_empty() {
        context.provider_id.trim().to_string()
    } else {
        context.provider_name.trim().to_string()
    };
    let record = super::types::CheckinRunRecord {
        id: format!("{}-{}", now.timestamp_millis(), next_run_sequence()),
        timestamp: now.to_rfc3339(),
        beijing_day: planner::beijing_day(now),
        provider_id: context.provider_id.trim().to_string(),
        provider_name,
        account_key,
        account_display_name,
        source: context.source.trim().to_string(),
        plan_id: context.plan_id.trim().to_string(),
        plan_name: context.plan_name.trim().to_string(),
        window_label: context.window_label.trim().to_string(),
        outcome: saved_meta
            .last_checkin_outcome
            .clone()
            .unwrap_or_else(|| "failed".to_string()),
        credit: saved_meta.last_checkin_credit,
        streak: saved_meta.last_checkin_streak,
        message: saved_meta.last_checkin_message.clone(),
    };
    if let Err(error) = runs::append_run(paths, &record) {
        log::warn!("Failed to append the check-in run log: {error}");
    }
    if let Err(error) = note_plan_last_run(db, &record.plan_id, &record.timestamp) {
        log::warn!("Failed to update the plan last_run_at: {error}");
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::checkin::runs;
    use crate::plugins::checkin::types::CheckinRunsQuery;
    use crate::plugins::types::{PluginKind, PluginSettings};
    use serde_json::json;

    fn test_db() -> SqliteDbState {
        SqliteDbState::in_memory_for_test().expect("in-memory database")
    }

    fn plan_input(id: Option<&str>, name: &str, providers: &[&str]) -> CheckinPlanInput {
        CheckinPlanInput {
            id: id.map(str::to_string),
            name: name.to_string(),
            enabled: Some(true),
            start_time: "07:00".to_string(),
            end_time: "07:30".to_string(),
            providers: providers
                .iter()
                .map(|provider_id| CheckinPlanProvider {
                    provider_id: (*provider_id).to_string(),
                    custom_start_time: None,
                    ..CheckinPlanProvider::default()
                })
                .collect(),
        }
    }

    #[test]
    fn bootstrap_creates_a_default_plan_from_enabled_channel_switches() {
        let db = test_db();
        plugin_store::set_provider_auto_checkin(&db, "beta", true).unwrap();
        plugin_store::set_provider_auto_checkin(&db, "alpha", true).unwrap();
        plugin_store::set_provider_auto_checkin(&db, "off", false).unwrap();

        // The reverse sync already created a "default" plan; verify the
        // bootstrap path itself on a fresh database with legacy flags.
        let db2 = test_db();
        plugin_store::upsert_account_meta(
            &db2,
            &PluginAccountMetaRecord {
                id: "legacy#2".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "legacy".to_string(),
                auto_checkin: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        let config = load_config(&db2).unwrap();
        assert!(config.enabled);
        assert_eq!(config.random_seed.len(), 32);
        assert_eq!(config.plans.len(), 1);
        let plan = &config.plans[0];
        assert_eq!(plan.id, "default");
        assert_eq!(plan.name, "");
        assert!(plan.enabled);
        assert_eq!(plan.start_time, "07:00");
        assert_eq!(plan.end_time, "07:30");
        let providers: Vec<&str> = plan
            .providers
            .iter()
            .map(|provider| provider.provider_id.as_str())
            .collect();
        assert_eq!(providers, vec!["legacy"]);

        // Persisted: a second load returns the same seed and plan.
        let reloaded = load_config(&db2).unwrap();
        assert_eq!(reloaded, config);
    }

    #[test]
    fn bootstrap_without_any_switch_still_presets_an_editable_default_plan() {
        let db = test_db();
        let config = load_config(&db).unwrap();
        assert_eq!(config.plans.len(), 1);
        assert_eq!(config.plans[0].id, "default");
        assert!(config.plans[0].enabled);
        assert_eq!(config.plans[0].start_time, "07:00");
        assert_eq!(config.plans[0].end_time, "07:30");
        assert!(config.plans[0].providers.is_empty());
    }

    #[test]
    fn upsert_plan_validates_and_enforces_mutual_exclusion_and_switch_sync() {
        let db = test_db();
        // Invalid window shapes.
        let mut invalid = plan_input(None, "bad", &["demo"]);
        invalid.start_time = "25:00".to_string();
        assert!(upsert_plan(&db, invalid).is_err());
        let mut reversed = plan_input(None, "bad", &["demo"]);
        reversed.start_time = "08:00".to_string();
        reversed.end_time = "07:00".to_string();
        assert!(upsert_plan(&db, reversed).is_err());
        let mut bad_custom = plan_input(None, "bad", &["demo"]);
        bad_custom.providers[0].custom_start_time = Some("9:00".to_string());
        assert!(upsert_plan(&db, bad_custom).is_err());

        // Duplicate providers collapse; the default plan is replaced cleanly.
        let mut first = plan_input(Some("morning"), "Morning", &["demo", "demo", "other"]);
        first.providers[0].custom_start_time = Some("08:00".to_string());
        let saved = upsert_plan(&db, first).unwrap();
        assert_eq!(saved.id, "morning");
        assert_eq!(saved.providers.len(), 2);
        assert_eq!(saved.providers[0].custom_start_time.as_deref(), Some("08:00"));

        let settings = plugin_store::get_plugin_settings(&db).unwrap();
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&true));
        assert_eq!(settings.provider_auto_checkin.get("other"), Some(&true));

        // Adding `demo` to a second plan removes it from the first plan.
        let second = upsert_plan(&db, plan_input(Some("evening"), "Evening", &["demo"])).unwrap();
        assert_eq!(second.id, "evening");
        let config = load_config(&db).unwrap();
        let morning = config
            .plans
            .iter()
            .find(|plan| plan.id == "morning")
            .unwrap();
        assert_eq!(
            morning
                .providers
                .iter()
                .map(|provider| provider.provider_id.as_str())
                .collect::<Vec<_>>(),
            vec!["other"]
        );
        let evening = config
            .plans
            .iter()
            .find(|plan| plan.id == "evening")
            .unwrap();
        assert_eq!(evening.providers.len(), 1);
        assert_eq!(evening.providers[0].provider_id, "demo");

        // Disabling the evening plan flips `demo` off, leaving `other` on.
        let disabled = set_plan_enabled(&db, "evening", false).unwrap();
        assert!(!disabled.enabled);
        let settings = plugin_store::get_plugin_settings(&db).unwrap();
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&false));
        assert_eq!(settings.provider_auto_checkin.get("other"), Some(&true));

        // Deleting the evening plan keeps it off.
        delete_plan(&db, "evening").unwrap();
        let settings = plugin_store::get_plugin_settings(&db).unwrap();
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&false));
        assert!(delete_plan(&db, "missing").is_err());

        // Re-enabling the morning plan turns on the providers it still owns;
        // `demo` moved to the deleted evening plan, so it stays off.
        let enabled = set_plan_enabled(&db, "morning", true).unwrap();
        assert!(enabled.enabled);
        let settings = plugin_store::get_plugin_settings(&db).unwrap();
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&false));
        assert_eq!(settings.provider_auto_checkin.get("other"), Some(&true));
    }

    #[test]
    fn upsert_plan_without_id_creates_a_unique_plan() {
        let db = test_db();
        let saved = upsert_plan(&db, plan_input(None, "New", &["demo"])).unwrap();
        assert!(saved.id.starts_with("plan-"));
        assert!(saved.last_run_at.is_none());
        assert_eq!(saved.start_time, "07:00");
        assert_eq!(saved.end_time, "07:30");

        // Updating keeps last_run_at.
        note_plan_last_run(&db, &saved.id, "2026-12-19T07:10:00+08:00").unwrap();
        let mut update = plan_input(Some(&saved.id), "Renamed", &["demo"]);
        update.enabled = None;
        let updated = upsert_plan(&db, update).unwrap();
        assert_eq!(updated.name, "Renamed");
        assert!(updated.enabled);
        assert_eq!(
            updated.last_run_at.as_deref(),
            Some("2026-12-19T07:10:00+08:00")
        );
    }

    #[test]
    fn retry_config_is_clamped_normalized_and_validated() {
        let db = test_db();
        let saved = save_retry_config(
            &db,
            CheckinRetryConfig {
                auto_retry_enabled: false,
                retry_delay_minutes: 1,
                max_retries_per_day: 999,
                fixed_retry_enabled: true,
                fixed_retry_times: vec![
                    "20:00".to_string(),
                    " 12:00 ".to_string(),
                    "12:00".to_string(),
                    "".to_string(),
                ],
            },
        )
        .unwrap();
        assert!(!saved.auto_retry_enabled);
        assert_eq!(saved.retry_delay_minutes, 5);
        assert_eq!(saved.max_retries_per_day, 20);
        assert_eq!(saved.fixed_retry_times, vec!["12:00", "20:00"]);

        let many: Vec<String> = (0..20).map(|hour| format!("{hour:02}:00")).collect();
        let truncated = save_retry_config(
            &db,
            CheckinRetryConfig {
                fixed_retry_times: many,
                ..CheckinRetryConfig::default()
            },
        )
        .unwrap();
        assert_eq!(truncated.fixed_retry_times.len(), 12);
        assert_eq!(truncated.fixed_retry_times[0], "00:00");
        assert_eq!(truncated.fixed_retry_times[11], "11:00");

        assert!(save_retry_config(
            &db,
            CheckinRetryConfig {
                fixed_retry_times: vec!["noon".to_string()],
                ..CheckinRetryConfig::default()
            },
        )
        .is_err());
        // The stored config keeps the last valid value.
        let config = load_config(&db).unwrap();
        assert_eq!(config.retry.fixed_retry_times.len(), 12);
    }

    #[test]
    fn channel_switch_reverse_sync_adds_moves_and_removes_plans() {
        let db = test_db();
        // Enable a channel on a fresh database: creates/enables the default plan.
        assert!(plugin_store::set_provider_auto_checkin(&db, "alpha", true).unwrap());
        let config = load_config(&db).unwrap();
        let default_plan = config
            .plans
            .iter()
            .find(|plan| plan.id == "default")
            .unwrap();
        assert!(default_plan.enabled);
        assert_eq!(default_plan.start_time, "07:00");
        assert_eq!(default_plan.end_time, "07:30");
        assert_eq!(default_plan.providers.len(), 1);
        assert_eq!(default_plan.providers[0].provider_id, "alpha");

        // A disabled plan holding "beta": enabling beta moves it into the first
        // enabled plan (the default plan).
        let mut disabled = plan_input(Some("paused"), "Paused", &["beta"]);
        disabled.enabled = Some(false);
        upsert_plan(&db, disabled).unwrap();
        assert_eq!(
            plugin_store::get_plugin_settings(&db)
                .unwrap()
                .provider_auto_checkin
                .get("beta"),
            Some(&false)
        );
        plugin_store::set_provider_auto_checkin(&db, "beta", true).unwrap();
        let config = load_config(&db).unwrap();
        let paused = config
            .plans
            .iter()
            .find(|plan| plan.id == "paused")
            .unwrap();
        assert!(paused.providers.is_empty());
        let default_plan = config
            .plans
            .iter()
            .find(|plan| plan.id == "default")
            .unwrap();
        assert!(default_plan
            .providers
            .iter()
            .any(|provider| provider.provider_id == "beta"));

        // Enabling another provider when no enabled plan exists re-enables the
        // default plan instead of creating a duplicate.
        set_plan_enabled(&db, "default", false).unwrap();
        plugin_store::set_provider_auto_checkin(&db, "gamma", true).unwrap();
        let config = load_config(&db).unwrap();
        let enabled_plans: Vec<&CheckinPlan> =
            config.plans.iter().filter(|plan| plan.enabled).collect();
        assert_eq!(enabled_plans.len(), 1);
        assert_eq!(enabled_plans[0].id, "default");
        assert!(enabled_plans[0]
            .providers
            .iter()
            .any(|provider| provider.provider_id == "gamma"));

        // Turning a channel off removes it from every plan and writes false.
        plugin_store::set_provider_auto_checkin(&db, "gamma", false).unwrap();
        let config = load_config(&db).unwrap();
        assert!(config
            .plans
            .iter()
            .all(|plan| plan.providers.iter().all(|provider| provider.provider_id != "gamma")));
        assert_eq!(
            plugin_store::get_plugin_settings(&db)
                .unwrap()
                .provider_auto_checkin
                .get("gamma"),
            Some(&false)
        );
    }

    #[test]
    fn snapshot_reports_slots_windows_statuses_and_next_run() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                package_name: "demo-plugin".to_string(),
                display_name: "Demo Plugin".to_string(),
                version: "1.0.0".to_string(),
                kind: PluginKind::Provider,
                enabled: true,
                source_type: "npm".to_string(),
                providers: vec!["demo".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({
                "demo": {"type": "oauth", "access": "token-a"},
                "demo#2": {"type": "oauth", "access": "token-b"},
            })
            .to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "demo".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "demo".to_string(),
                display_name: "Primary".to_string(),
                enabled: true,
                last_checkin_day: Some("2026-12-19".to_string()),
                last_checkin_outcome: Some("claimed".to_string()),
                last_checkin_at: Some("2026-12-19T07:10:00+08:00".to_string()),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![CheckinPlan {
            id: "morning".to_string(),
            name: "Morning".to_string(),
            enabled: true,
            start_time: "07:00".to_string(),
            end_time: "07:30".to_string(),
            providers: vec![CheckinPlanProvider {
                provider_id: "demo".to_string(),
                custom_start_time: None,
                ..CheckinPlanProvider::default()
            }],
            last_run_at: None,
        }];
        config.random_seed = "seed-for-snapshot".to_string();
        save_config(&db, &config).unwrap();

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:00:00+08:00").unwrap();
        let names = HashMap::from([("demo".to_string(), "Demo Channel".to_string())]);
        let snapshot = build_snapshot(&db, &paths, &names, &[], now).unwrap();
        assert_eq!(snapshot.beijing_day, "2026-12-19");
        assert_eq!(snapshot.today_total_accounts, 2);
        assert_eq!(snapshot.today_completed_accounts, 1);
        assert_eq!(snapshot.today_failed_accounts, 0);
        assert!(snapshot.next_run_at.is_some());
        assert_eq!(snapshot.plans.len(), 1);
        let overview = &snapshot.plans[0];
        assert_eq!(overview.total_accounts, 2);
        assert_eq!(overview.windows.len(), 1);
        assert_eq!(overview.windows[0].window_start, "07:00");
        assert_eq!(overview.windows[0].window_end, "07:30");
        assert_eq!(overview.windows[0].provider_ids, vec!["demo".to_string()]);
        let primary = overview
            .slots
            .iter()
            .find(|slot| slot.account_key == "demo")
            .unwrap();
        assert_eq!(primary.status, "done");
        assert_eq!(primary.display_name, "Primary");
        assert_eq!(primary.window_start, "07:00");
        assert_eq!(primary.window_end, "07:30");
        assert!(primary.scheduled_at.starts_with("2026-12-19T07:"));
        let secondary = overview
            .slots
            .iter()
            .find(|slot| slot.account_key == "demo#2")
            .unwrap();
        assert_eq!(secondary.status, "pending");
        assert!(secondary.scheduled_at.as_str() < "2026-12-19T07:30:00+08:00");
    }

    #[test]
    fn snapshot_groups_custom_start_windows_and_reports_retry_times() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                package_name: "demo-plugin".to_string(),
                display_name: "Demo Plugin".to_string(),
                enabled: true,
                providers: vec!["alpha".to_string(), "beta".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({
                "alpha": {"type": "oauth", "access": "token-alpha"},
                "beta": {"type": "oauth", "access": "token-beta"},
            })
            .to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "beta".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "beta".to_string(),
                enabled: true,
                last_checkin_day: Some("2026-12-19".to_string()),
                last_checkin_outcome: Some("failed".to_string()),
                last_checkin_at: Some("2026-12-19T08:30:00+08:00".to_string()),
                last_checkin_message: Some("rate limited".to_string()),
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![CheckinPlan {
            id: "mixed".to_string(),
            name: "Mixed".to_string(),
            enabled: true,
            start_time: "07:00".to_string(),
            end_time: "07:30".to_string(),
            providers: vec![
                CheckinPlanProvider {
                    provider_id: "alpha".to_string(),
                    custom_start_time: None,
                    ..CheckinPlanProvider::default()
                },
                CheckinPlanProvider {
                    provider_id: "beta".to_string(),
                    custom_start_time: Some("08:00".to_string()),
                    ..CheckinPlanProvider::default()
                },
            ],
            last_run_at: None,
        }];
        config.random_seed = "seed-for-windows".to_string();
        save_config(&db, &config).unwrap();

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:40:00+08:00").unwrap();
        let snapshot = build_snapshot(&db, &paths, &HashMap::new(), &[], now).unwrap();
        assert_eq!(snapshot.today_total_accounts, 2);
        assert_eq!(snapshot.today_failed_accounts, 1);
        assert_eq!(snapshot.today_completed_accounts, 0);
        let overview = &snapshot.plans[0];
        assert_eq!(overview.windows.len(), 2);
        assert_eq!(overview.windows[0].window_start, "07:00");
        assert_eq!(overview.windows[0].window_end, "07:30");
        assert_eq!(overview.windows[0].provider_ids, vec!["alpha".to_string()]);
        assert_eq!(overview.windows[1].window_start, "08:00");
        assert_eq!(overview.windows[1].window_end, "08:30");
        assert_eq!(overview.windows[1].provider_ids, vec!["beta".to_string()]);
        assert_eq!(overview.windows[1].failed_accounts, 1);

        let beta = overview
            .slots
            .iter()
            .find(|slot| slot.account_key == "beta")
            .unwrap();
        assert_eq!(beta.window_start, "08:00");
        assert_eq!(beta.window_end, "08:30");
        assert_eq!(beta.status, "failed");
        assert_eq!(beta.retry_count_today, 0);
        assert_eq!(
            beta.next_retry_at.as_deref(),
            Some("2026-12-19T09:00:00+08:00")
        );
        let alpha = overview
            .slots
            .iter()
            .find(|slot| slot.account_key == "alpha")
            .unwrap();
        assert_eq!(alpha.status, "pending");
        assert!(alpha.next_retry_at.is_none());
    }

    #[test]
    fn record_checkin_outcome_maintains_retry_slot_and_writes_run_log() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();
        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                package_name: "demo-plugin".to_string(),
                enabled: true,
                providers: vec!["demo".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![CheckinPlan {
            id: "p1".to_string(),
            name: "Plan One".to_string(),
            providers: vec![CheckinPlanProvider {
                provider_id: "demo".to_string(),
                custom_start_time: None,
                ..CheckinPlanProvider::default()
            }],
            ..CheckinPlan::default()
        }];
        save_config(&db, &config).unwrap();

        let context = |source: &str, fixed_retry_slot: Option<&str>| RecordCheckinContext {
            plan_id: "p1".to_string(),
            plan_name: "Plan One".to_string(),
            provider_id: "demo".to_string(),
            provider_name: "Demo Channel".to_string(),
            account_key: "demo".to_string(),
            account_display_name: "Primary".to_string(),
            source: source.to_string(),
            window_label: "07:00-07:30".to_string(),
            fixed_retry_slot: fixed_retry_slot.map(str::to_string),
        };

        // Scheduled failure: retry count stays 0, no fixed slot marker.
        let first_at = DateTime::parse_from_rfc3339("2026-12-19T07:05:00+08:00").unwrap();
        let failed = json!({"outcome": "failed", "message": "network down"});
        let record =
            record_checkin_outcome(&db, &paths, &context("scheduled", None), &failed, first_at)
                .unwrap();
        assert_eq!(record.source, "scheduled");
        assert_eq!(record.outcome, "failed");
        assert_eq!(record.plan_name, "Plan One");
        let meta = plugin_store::list_account_metas(&db).unwrap().remove(0);
        assert_eq!(meta.last_checkin_retry_count, 0);
        assert_eq!(meta.last_fixed_retry_slot, None);

        // Automatic retry increments the daily counter.
        let retry_at = DateTime::parse_from_rfc3339("2026-12-19T07:35:00+08:00").unwrap();
        let record = record_checkin_outcome(
            &db,
            &paths,
            &context("retry", Some("2026-12-19 07:35")),
            &json!({"outcome": "failed", "message": "still down"}),
            retry_at,
        )
        .unwrap();
        assert_eq!(record.source, "retry");
        let meta = plugin_store::list_account_metas(&db).unwrap().remove(0);
        assert_eq!(meta.last_checkin_retry_count, 1);
        assert_eq!(
            meta.last_fixed_retry_slot.as_deref(),
            Some("2026-12-19 07:35")
        );

        // Next Beijing day resets both counters.
        let next_day = DateTime::parse_from_rfc3339("2026-12-20T07:05:00+08:00").unwrap();
        record_checkin_outcome(
            &db,
            &paths,
            &context("scheduled", None),
            &json!({"outcome": "claimed", "credit": 2.5, "streak": 4}),
            next_day,
        )
        .unwrap();
        let meta = plugin_store::list_account_metas(&db).unwrap().remove(0);
        assert_eq!(meta.last_checkin_retry_count, 0);
        assert_eq!(meta.last_fixed_retry_slot, None);
        assert_eq!(meta.last_checkin_day.as_deref(), Some("2026-12-20"));
        assert_eq!(meta.last_checkin_credit, Some(2.5));
        assert_eq!(meta.last_checkin_streak, Some(4));

        // Plan last_run_at follows the newest result.
        let config = load_config(&db).unwrap();
        assert_eq!(
            config.plans[0].last_run_at.as_deref(),
            Some("2026-12-20T07:05:00+08:00")
        );

        // Runs are persisted to checkin-runs/YYYY-MM-DD.jsonl and queryable.
        let listed = runs::list_runs(
            &paths,
            CheckinRunsQuery {
                limit: Some(50),
                ..CheckinRunsQuery::default()
            },
        )
        .unwrap();
        assert_eq!(listed.total, 3);
        assert_eq!(listed.items.len(), 3);
        assert!(paths
            .checkin_runs_dir()
            .join("2026-12-20.jsonl")
            .is_file());
    }

    fn dynamic_open_code_plugin(enabled: bool) -> InstalledPluginRecord {
        InstalledPluginRecord {
            id: "opencode-anyrouter-auth".to_string(),
            spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
            package_name: "opencode-anyrouter-auth".to_string(),
            display_name: "AnyRouter Auth".to_string(),
            kind: PluginKind::Provider,
            enabled,
            has_provider_entry: true,
            providers: Vec::new(),
            ..InstalledPluginRecord::default()
        }
    }

    fn legacy_anyrouter_meta() -> PluginAccountMetaRecord {
        PluginAccountMetaRecord {
            id: "anyrouter".to_string(),
            plugin_id: "anyrouter".to_string(),
            provider_id: "anyrouter".to_string(),
            enabled: true,
            ..PluginAccountMetaRecord::default()
        }
    }

    fn plan_for_providers(plan_id: &str, providers: &[&str]) -> CheckinPlan {
        CheckinPlan {
            id: plan_id.to_string(),
            name: plan_id.to_string(),
            enabled: true,
            start_time: "07:00".to_string(),
            end_time: "07:30".to_string(),
            providers: providers
                .iter()
                .map(|provider_id| CheckinPlanProvider {
                    provider_id: (*provider_id).to_string(),
                    custom_start_time: None,
                    ..CheckinPlanProvider::default()
                })
                .collect(),
            last_run_at: None,
        }
    }

    #[test]
    fn dynamic_provider_plugin_schedules_accounts_with_a_legacy_plugin_id() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        plugin_store::upsert_installed_plugin(&db, &dynamic_open_code_plugin(true)).unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({"anyrouter": {"type": "api", "key": "token"}}).to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(&db, &legacy_anyrouter_meta()).unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![plan_for_providers("dynamic", &["anyrouter"])];
        config.random_seed = "seed-for-dynamic-plugin".to_string();
        save_config(&db, &config).unwrap();

        let today = "2026-12-19";
        let runtime = load_runtime_accounts(&db, &paths, &[]).unwrap();
        let inputs = build_account_inputs(&config, today, &runtime, &HashMap::new());
        assert_eq!(inputs.len(), 1);
        assert!(
            inputs[0].plugin_enabled,
            "dynamic provider plugin must enable its account"
        );

        let before_window = DateTime::parse_from_rfc3339("2026-12-19T06:00:00+08:00").unwrap();
        let snapshot =
            build_snapshot(&db, &paths, &HashMap::new(), &[], before_window).unwrap();
        let next_run_at = snapshot
            .next_run_at
            .expect("snapshot must schedule a next run");
        assert!(next_run_at.starts_with("2026-12-19T07:"), "{next_run_at}");

        let after_slot = DateTime::parse_from_rfc3339("2026-12-19T07:45:00+08:00").unwrap();
        let due = planner::evaluate_due_actions(
            &planner::CheckinEvaluationInputs {
                config: &config,
                accounts: &inputs,
            },
            after_slot,
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].provider_id, "anyrouter");
        assert_eq!(due[0].account_key, "anyrouter");

        // The cached provider listing maps the dynamic provider id back to
        // its plugin and keeps the same decision.
        let cached_rows = vec![PluginProviderRow {
            id: "anyrouter".to_string(),
            spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
            ..PluginProviderRow::default()
        }];
        let cached_runtime = load_runtime_accounts(&db, &paths, &cached_rows).unwrap();
        let cached_inputs = build_account_inputs(&config, today, &cached_runtime, &HashMap::new());
        assert_eq!(cached_inputs.len(), 1);
        assert!(cached_inputs[0].plugin_enabled);
    }

    #[test]
    fn disabled_dynamic_provider_plugin_is_not_scheduled() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        plugin_store::upsert_installed_plugin(&db, &dynamic_open_code_plugin(false)).unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({"anyrouter": {"type": "api", "key": "token"}}).to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(&db, &legacy_anyrouter_meta()).unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![plan_for_providers("dynamic", &["anyrouter"])];
        config.random_seed = "seed-for-disabled-dynamic".to_string();
        save_config(&db, &config).unwrap();

        let today = "2026-12-19";
        let runtime = load_runtime_accounts(&db, &paths, &[]).unwrap();
        let inputs = build_account_inputs(&config, today, &runtime, &HashMap::new());
        assert_eq!(inputs.len(), 1);
        assert!(!inputs[0].plugin_enabled);

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:00:00+08:00").unwrap();
        let snapshot = build_snapshot(&db, &paths, &HashMap::new(), &[], now).unwrap();
        assert_eq!(snapshot.next_run_at, None);
        let due = planner::evaluate_due_actions(
            &planner::CheckinEvaluationInputs {
                config: &config,
                accounts: &inputs,
            },
            now,
        );
        assert!(due.is_empty());
    }

    #[test]
    fn disabled_static_provider_plugin_stays_disabled_next_to_a_dynamic_plugin() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "qoder-plugin".to_string(),
                spec: "qoder-plugin".to_string(),
                package_name: "qoder-plugin".to_string(),
                kind: PluginKind::Provider,
                enabled: false,
                has_provider_entry: true,
                providers: vec!["qoder".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        plugin_store::upsert_installed_plugin(&db, &dynamic_open_code_plugin(true)).unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({
                "qoder": {"type": "oauth", "access": "qoder-token"},
                "anyrouter": {"type": "api", "key": "anyrouter-token"},
            })
            .to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "qoder".to_string(),
                // Legacy fallback value: the provider id.
                plugin_id: "qoder".to_string(),
                provider_id: "qoder".to_string(),
                enabled: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        plugin_store::upsert_account_meta(&db, &legacy_anyrouter_meta()).unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![plan_for_providers("mixed", &["qoder", "anyrouter"])];
        config.random_seed = "seed-for-mixed-plugins".to_string();
        save_config(&db, &config).unwrap();

        let runtime = load_runtime_accounts(&db, &paths, &[]).unwrap();
        let inputs = build_account_inputs(&config, "2026-12-19", &runtime, &HashMap::new());
        assert_eq!(inputs.len(), 2);
        let qoder_input = inputs
            .iter()
            .find(|input| input.provider_id == "qoder")
            .expect("qoder input");
        assert!(
            !qoder_input.plugin_enabled,
            "disabled static plugin must stay disabled"
        );
        let dynamic_input = inputs
            .iter()
            .find(|input| input.provider_id == "anyrouter")
            .expect("dynamic input");
        assert!(dynamic_input.plugin_enabled);

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:00:00+08:00").unwrap();
        assert_eq!(
            planner::compute_next_run_at(&config, std::slice::from_ref(qoder_input), now),
            None,
            "disabled static plugin must not drive next_run_at"
        );
        let due = planner::evaluate_due_actions(
            &planner::CheckinEvaluationInputs {
                config: &config,
                accounts: &inputs,
            },
            now,
        );
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].provider_id, "anyrouter");
    }

    #[test]
    fn remove_providers_from_plans_removes_plan_entries_and_switches_without_bootstrapping() {
        // An uninitialized schedule is never bootstrapped by the cleanup.
        let fresh_db = test_db();
        let removed = remove_providers_from_plans(
            &fresh_db,
            &HashSet::from(["ghost".to_string(), "  ".to_string(), String::new()]),
        )
        .unwrap();
        assert!(!removed);
        assert!(read_config(&fresh_db).unwrap().is_none());
        assert!(plugin_store::get_plugin_settings(&fresh_db)
            .unwrap()
            .provider_auto_checkin
            .is_empty());

        let db = test_db();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![
            plan_for_providers("morning", &["anyrouter", "demo"]),
            plan_for_providers("evening", &["anyrouter", "legacy"]),
        ];
        save_config(&db, &config).unwrap();
        let mut switches = HashMap::new();
        switches.insert("anyrouter".to_string(), true);
        switches.insert("demo".to_string(), true);
        plugin_store::update_provider_auto_checkin_switches(&db, &switches).unwrap();
        // A legacy account-level flag must be suppressed by the explicit false.
        plugin_store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "legacy#1".to_string(),
                plugin_id: "demo-plugin".to_string(),
                provider_id: "legacy".to_string(),
                auto_checkin: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        assert_eq!(
            plugin_store::resolve_provider_auto_checkin(&db)
                .unwrap()
                .get("legacy"),
            Some(&true)
        );

        let changed = remove_providers_from_plans(
            &db,
            &HashSet::from([
                " anyrouter ".to_string(),
                "legacy".to_string(),
                "not-in-any-plan".to_string(),
                String::new(),
            ]),
        )
        .unwrap();
        assert!(changed);

        let config = load_config(&db).unwrap();
        let providers_of = |plan_id: &str| {
            config
                .plans
                .iter()
                .find(|plan| plan.id == plan_id)
                .unwrap()
                .providers
                .iter()
                .map(|provider| provider.provider_id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(providers_of("morning"), vec!["demo"]);
        assert_eq!(providers_of("evening"), Vec::<&str>::new());

        let settings = plugin_store::get_plugin_settings(&db).unwrap();
        assert_eq!(
            settings.provider_auto_checkin.get("anyrouter"),
            Some(&false)
        );
        assert_eq!(settings.provider_auto_checkin.get("legacy"), Some(&false));
        assert_eq!(settings.provider_auto_checkin.get("demo"), Some(&true));
        assert!(!settings
            .provider_auto_checkin
            .contains_key("not-in-any-plan"));
        assert_eq!(
            plugin_store::resolve_provider_auto_checkin(&db)
                .unwrap()
                .get("legacy"),
            Some(&false)
        );

        // Re-running finds nothing left to clean.
        assert!(!remove_providers_from_plans(
            &db,
            &HashSet::from(["anyrouter".to_string(), "legacy".to_string()]),
        )
        .unwrap());
    }

    #[test]
    fn snapshot_hides_accounts_of_disabled_static_and_dynamic_plugins() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "qoder-plugin".to_string(),
                spec: "qoder-plugin".to_string(),
                package_name: "qoder-plugin".to_string(),
                kind: PluginKind::Provider,
                enabled: false,
                source_type: "npm".to_string(),
                has_provider_entry: true,
                providers: vec!["qoder".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        plugin_store::upsert_installed_plugin(&db, &dynamic_open_code_plugin(false)).unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({
                "qoder": {"type": "oauth", "access": "qoder-token"},
                "anyrouter": {"type": "api", "key": "anyrouter-token"},
            })
            .to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(
            &db,
            &PluginAccountMetaRecord {
                id: "qoder".to_string(),
                plugin_id: "qoder-plugin".to_string(),
                provider_id: "qoder".to_string(),
                enabled: true,
                ..PluginAccountMetaRecord::default()
            },
        )
        .unwrap();
        plugin_store::upsert_account_meta(&db, &legacy_anyrouter_meta()).unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![plan_for_providers("disabled", &["qoder", "anyrouter"])];
        config.random_seed = "seed-for-disabled-plugins".to_string();
        save_config(&db, &config).unwrap();

        // The scheduler still sees the inputs (with plugin_enabled = false) so
        // `run_plan_now` can log skipped accounts.
        let runtime = load_runtime_accounts(&db, &paths, &[]).unwrap();
        let inputs = build_account_inputs(&config, "2026-12-19", &runtime, &HashMap::new());
        assert_eq!(inputs.len(), 2);
        assert!(inputs.iter().all(|input| !input.plugin_enabled));

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:00:00+08:00").unwrap();
        let snapshot = build_snapshot(&db, &paths, &HashMap::new(), &[], now).unwrap();
        // Disabled plugins are not orphans: their plan providers stay in place.
        let providers: Vec<&str> = snapshot.plans[0]
            .plan
            .providers
            .iter()
            .map(|provider| provider.provider_id.as_str())
            .collect();
        assert_eq!(providers, vec!["qoder", "anyrouter"]);
        assert_eq!(snapshot.today_total_accounts, 0);
        assert_eq!(snapshot.today_completed_accounts, 0);
        assert_eq!(snapshot.today_failed_accounts, 0);
        assert_eq!(snapshot.next_run_at, None);
        let overview = &snapshot.plans[0];
        assert_eq!(overview.total_accounts, 0);
        assert_eq!(overview.completed_accounts, 0);
        assert_eq!(overview.failed_accounts, 0);
        assert!(overview.windows.is_empty());
        assert!(overview.slots.is_empty());
    }

    #[test]
    fn snapshot_heals_uninstalled_orphan_providers() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        // Only a static plugin and a disabled built-in remain installed.
        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "qoder-plugin".to_string(),
                spec: "qoder-plugin".to_string(),
                package_name: "qoder-plugin".to_string(),
                kind: PluginKind::Provider,
                enabled: true,
                source_type: "npm".to_string(),
                has_provider_entry: true,
                providers: vec!["qoder".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "builtin:search-x".to_string(),
                spec: "builtin:search-x".to_string(),
                package_name: "@ai-toolbox/search-x".to_string(),
                kind: PluginKind::Provider,
                enabled: false,
                source_type: "builtin".to_string(),
                has_provider_entry: true,
                providers: Vec::new(),
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({"anyrouter": {"type": "api", "key": "anyrouter-token"}}).to_string(),
        )
        .unwrap();
        let mut legacy_meta = legacy_anyrouter_meta();
        legacy_meta.auto_checkin = true;
        plugin_store::upsert_account_meta(&db, &legacy_meta).unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![plan_for_providers("default", &["anyrouter"])];
        config.random_seed = "seed-for-orphan-heal".to_string();
        save_config(&db, &config).unwrap();
        let mut switches = HashMap::new();
        switches.insert("anyrouter".to_string(), true);
        plugin_store::update_provider_auto_checkin_switches(&db, &switches).unwrap();

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:00:00+08:00").unwrap();
        let snapshot = build_snapshot(&db, &paths, &HashMap::new(), &[], now).unwrap();
        assert!(snapshot.config.plans[0].providers.is_empty());
        assert_eq!(snapshot.today_total_accounts, 0);
        assert_eq!(snapshot.plans[0].total_accounts, 0);
        assert!(snapshot.plans[0].slots.is_empty());
        assert!(snapshot.plans[0].windows.is_empty());
        assert_eq!(snapshot.next_run_at, None);

        // The cleanup is persisted: the plan and switch stay clean on reload.
        let stored = load_config(&db).unwrap();
        assert!(stored.plans[0].providers.is_empty());
        let settings = plugin_store::get_plugin_settings(&db).unwrap();
        assert_eq!(
            settings.provider_auto_checkin.get("anyrouter"),
            Some(&false)
        );
        assert_eq!(
            plugin_store::resolve_provider_auto_checkin(&db)
                .unwrap()
                .get("anyrouter"),
            Some(&false)
        );
    }

    #[test]
    fn cached_provider_listing_rules_out_providers_absent_from_it() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();

        // Another dynamic provider plugin stays enabled; its provider is in
        // the cached listing, while the uninstalled `anyrouter` is not.
        let live_dynamic = InstalledPluginRecord {
            id: "live-dynamic-auth".to_string(),
            spec: "github:example/live-dynamic-auth".to_string(),
            package_name: "live-dynamic-auth".to_string(),
            display_name: "Live Dynamic Auth".to_string(),
            kind: PluginKind::Provider,
            enabled: true,
            source_type: "github".to_string(),
            has_provider_entry: true,
            providers: Vec::new(),
            ..InstalledPluginRecord::default()
        };
        plugin_store::upsert_installed_plugin(&db, &live_dynamic).unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({
                "anyrouter": {"type": "api", "key": "anyrouter-token"},
                "live-provider": {"type": "api", "key": "live-token"},
            })
            .to_string(),
        )
        .unwrap();
        plugin_store::upsert_account_meta(&db, &legacy_anyrouter_meta()).unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![plan_for_providers(
            "mixed",
            &["anyrouter", "live-provider"],
        )];
        config.random_seed = "seed-for-cached-listing".to_string();
        save_config(&db, &config).unwrap();

        let cached_rows = vec![PluginProviderRow {
            id: "live-provider".to_string(),
            spec: "github:example/live-dynamic-auth".to_string(),
            ..PluginProviderRow::default()
        }];
        let runtime = load_runtime_accounts(&db, &paths, &cached_rows).unwrap();
        assert!(runtime.plugin_resolution.has_cached_provider_listing);
        assert!(runtime.plugin_resolution.has_enabled_dynamic_provider_plugin);
        let legacy_meta = legacy_anyrouter_meta();
        assert!(
            !account_plugin_enabled(Some(&legacy_meta), "anyrouter", &runtime.plugin_resolution),
            "a cached listing without anyrouter must rule it out even with an enabled dynamic plugin"
        );
        assert!(runtime
            .plugin_resolution
            .is_provably_uninstalled_provider("anyrouter", &runtime.metas));
        assert!(!runtime
            .plugin_resolution
            .is_provably_uninstalled_provider("live-provider", &runtime.metas));

        let inputs = build_account_inputs(&config, "2026-12-19", &runtime, &HashMap::new());
        let anyrouter_input = inputs
            .iter()
            .find(|input| input.provider_id == "anyrouter")
            .expect("anyrouter input");
        assert!(!anyrouter_input.plugin_enabled);
        let live_input = inputs
            .iter()
            .find(|input| input.provider_id == "live-provider")
            .expect("live provider input");
        assert!(live_input.plugin_enabled);

        let now = DateTime::parse_from_rfc3339("2026-12-19T08:00:00+08:00").unwrap();
        let snapshot = build_snapshot(&db, &paths, &HashMap::new(), &cached_rows, now).unwrap();
        let providers: Vec<&str> = snapshot.plans[0]
            .plan
            .providers
            .iter()
            .map(|provider| provider.provider_id.as_str())
            .collect();
        assert_eq!(providers, vec!["live-provider"]);
        assert_eq!(snapshot.today_total_accounts, 1);
        assert_eq!(snapshot.plans[0].total_accounts, 1);
        assert_eq!(snapshot.plans[0].slots.len(), 1);
        assert_eq!(snapshot.plans[0].slots[0].provider_id, "live-provider");
        assert_eq!(snapshot.plans[0].windows.len(), 1);
        assert_eq!(
            plugin_store::get_plugin_settings(&db)
                .unwrap()
                .provider_auto_checkin
                .get("anyrouter"),
            Some(&false)
        );
    }

    #[test]
    fn normalize_notify_channel_ids_trims_drops_blanks_and_preserves_order() {
        let ids = vec![
            " ch-a ".to_string(),
            String::new(),
            "   ".to_string(),
            "ch-b".to_string(),
            "ch-a".to_string(),
            "ch-c".to_string(),
        ];
        assert_eq!(
            normalize_notify_channel_ids(&ids),
            vec!["ch-a".to_string(), "ch-b".to_string(), "ch-c".to_string()]
        );
        assert!(normalize_notify_channel_ids(&[]).is_empty());
    }

    #[test]
    fn upsert_plan_preserves_and_normalizes_notify_settings() {
        let db = test_db();
        let mut input = plan_input(Some("notify"), "Notify", &["demo"]);
        input.providers[0].notify_mode = CheckinNotifyMode::OnFailure;
        input.providers[0].notify_channel_ids = vec![
            " ch-a ".to_string(),
            String::new(),
            "ch-b".to_string(),
            "ch-a".to_string(),
        ];
        let saved = upsert_plan(&db, input).unwrap();
        assert_eq!(saved.providers[0].notify_mode, CheckinNotifyMode::OnFailure);
        assert_eq!(
            saved.providers[0].notify_channel_ids,
            vec!["ch-a".to_string(), "ch-b".to_string()]
        );

        // Turning notifications off keeps the normalized target list so the
        // user can toggle the mode back without losing the selection.
        let mut update = plan_input(Some("notify"), "Notify", &["demo"]);
        update.providers[0].notify_mode = CheckinNotifyMode::Off;
        update.providers[0].notify_channel_ids = vec![" ch-b ".to_string(), "ch-b".to_string()];
        let saved = upsert_plan(&db, update).unwrap();
        assert_eq!(saved.providers[0].notify_mode, CheckinNotifyMode::Off);
        assert_eq!(
            saved.providers[0].notify_channel_ids,
            vec!["ch-b".to_string()]
        );
        let reloaded = load_config(&db).unwrap();
        let reloaded_plan = reloaded
            .plans
            .iter()
            .find(|plan| plan.id == "notify")
            .expect("saved notify plan");
        assert_eq!(
            reloaded_plan.providers[0].notify_channel_ids,
            vec!["ch-b".to_string()]
        );

        // Older records without the notification fields decode with defaults.
        let legacy: CheckinPlan = serde_json::from_value(json!({
            "id": "legacy",
            "name": "Legacy",
            "enabled": true,
            "startTime": "07:00",
            "endTime": "07:30",
            "providers": [{ "providerId": "demo", "customStartTime": null }],
        }))
        .unwrap();
        assert_eq!(legacy.providers[0].notify_mode, CheckinNotifyMode::Off);
        assert!(legacy.providers[0].notify_channel_ids.is_empty());
    }

    #[test]
    fn build_account_inputs_forwards_notify_settings() {
        let temp = tempfile::tempdir().unwrap();
        let paths = PluginPaths::new(temp.path());
        paths.ensure_dirs().unwrap();
        let db = test_db();
        plugin_store::upsert_installed_plugin(
            &db,
            &InstalledPluginRecord {
                id: "demo-plugin".to_string(),
                package_name: "demo-plugin".to_string(),
                enabled: true,
                providers: vec!["demo".to_string()],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
        std::fs::write(
            paths.auth_path(),
            json!({"demo": {"type": "api", "key": "token"}}).to_string(),
        )
        .unwrap();
        let mut config = load_config(&db).unwrap();
        config.plans = vec![CheckinPlan {
            id: "p1".to_string(),
            name: "Notify".to_string(),
            enabled: true,
            start_time: "07:00".to_string(),
            end_time: "07:30".to_string(),
            providers: vec![CheckinPlanProvider {
                provider_id: "demo".to_string(),
                custom_start_time: None,
                notify_mode: CheckinNotifyMode::OnFailure,
                notify_channel_ids: vec!["ch-a".to_string(), "ch-b".to_string()],
            }],
            last_run_at: None,
        }];
        config.random_seed = "seed-for-notify".to_string();
        save_config(&db, &config).unwrap();

        let runtime = load_runtime_accounts(&db, &paths, &[]).unwrap();
        let inputs = build_account_inputs(&config, "2026-12-19", &runtime, &HashMap::new());
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].notify_mode, CheckinNotifyMode::OnFailure);
        assert_eq!(
            inputs[0].notify_channel_ids,
            vec!["ch-a".to_string(), "ch-b".to_string()]
        );
    }

    #[test]
    fn legacy_settings_api_keeps_auto_checkin_map_untouched() {
        // Guards the contract that saving the runtime settings form never
        // clobbers switches written by plan syncing.
        let db = test_db();
        let mut config = load_config(&db).unwrap();
        config.plans.push(CheckinPlan {
            id: "p".to_string(),
            name: "P".to_string(),
            providers: vec![CheckinPlanProvider {
                provider_id: "demo".to_string(),
                custom_start_time: None,
                ..CheckinPlanProvider::default()
            }],
            ..CheckinPlan::default()
        });
        save_config(&db, &config).unwrap();
        let mut settings = PluginSettings::default();
        settings.provider_auto_checkin.insert("stale".to_string(), true);
        plugin_store::save_plugin_settings(&db, &settings).unwrap();
        let saved = plugin_store::get_plugin_settings(&db).unwrap();
        assert!(!saved.provider_auto_checkin.contains_key("stale"));
    }
}
