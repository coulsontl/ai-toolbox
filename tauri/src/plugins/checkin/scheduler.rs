//! The check-in orchestration scheduler.
//!
//! One background loop waits 30 seconds after startup and then ticks every
//! 30 seconds. Each tick evaluates the persisted schedule against the current
//! Beijing clock and executes due accounts serially with a random 2–6 second
//! gap between accounts. Per-account claims keep the tick loop and an
//! immediate `run_plan_now` from ever running the same account twice at once.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::host::{AppHandle, Emitter};
use crate::plugins::gateway_bridge;
use crate::plugins::PluginManagerState;

use super::planner::{self, CheckinAccountInput, CheckinEvaluationInputs};
use super::store;
use super::types::{CheckinRunRecord, RecordCheckinContext, RunCheckinPlanResult};

const DEFAULT_INITIAL_DELAY: Duration = Duration::from_secs(30);
const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_INTER_ACCOUNT_GAP_SECS: (u64, u64) = (2, 6);

/// Tunable scheduler timings, exposed so tests can disable real sleeps.
#[derive(Clone, Debug)]
pub struct CheckinSchedulerOptions {
    pub initial_delay: Duration,
    pub tick_interval: Duration,
    /// Inclusive `(min, max)` seconds slept between accounts; `(0, 0)`
    /// disables the gap (used by unit tests).
    pub inter_account_delay_secs: (u64, u64),
}

impl Default for CheckinSchedulerOptions {
    fn default() -> Self {
        Self {
            initial_delay: DEFAULT_INITIAL_DELAY,
            tick_interval: DEFAULT_TICK_INTERVAL,
            inter_account_delay_secs: DEFAULT_INTER_ACCOUNT_GAP_SECS,
        }
    }
}

struct AccountClaimGuard {
    key: String,
    active_accounts: Arc<Mutex<HashSet<String>>>,
}

impl Drop for AccountClaimGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.active_accounts.lock() {
            active.remove(&self.key);
        }
    }
}

struct TickGuard {
    tick_in_flight: Arc<AtomicBool>,
}

impl Drop for TickGuard {
    fn drop(&mut self) {
        self.tick_in_flight.store(false, Ordering::SeqCst);
    }
}

/// Process-wide check-in scheduler owned by [`crate::plugins::PluginManager`].
pub struct CheckinScheduler {
    started: AtomicBool,
    stop_requested: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    tick_in_flight: Arc<AtomicBool>,
    active_accounts: Arc<Mutex<HashSet<String>>>,
    app_handle: Arc<Mutex<Option<AppHandle>>>,
    options: CheckinSchedulerOptions,
}

impl Default for CheckinScheduler {
    fn default() -> Self {
        Self::new()
    }
}

fn account_claim_key(provider_id: &str, account_key: &str) -> String {
    format!("{}\u{0}{}", provider_id.trim(), account_key.trim())
}

fn random_gap_seconds(range: (u64, u64)) -> u64 {
    let low = range.0.min(range.1);
    let high = range.0.max(range.1);
    if low == high {
        return low;
    }
    let span = high - low + 1;
    let mut bytes = [0u8; 8];
    let random = if SystemRandom::new().fill(&mut bytes).is_ok() {
        u64::from_be_bytes(bytes)
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| u64::from(duration.subsec_nanos()))
            .unwrap_or(0)
    };
    low + (random % span)
}

/// Emit the shared invalidation event for the check-in page.
pub fn emit_checkin_changed(app: &AppHandle, payload: Value) {
    let _ = app.emit("plugin-checkin-changed", payload);
}

impl CheckinScheduler {
    pub fn new() -> Self {
        Self::with_options(CheckinSchedulerOptions::default())
    }

    pub fn with_options(options: CheckinSchedulerOptions) -> Self {
        Self {
            started: AtomicBool::new(false),
            stop_requested: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
            tick_in_flight: Arc::new(AtomicBool::new(false)),
            active_accounts: Arc::new(Mutex::new(HashSet::new())),
            app_handle: Arc::new(Mutex::new(None)),
            options,
        }
    }

    pub fn options(&self) -> &CheckinSchedulerOptions {
        &self.options
    }

    /// Whether a backup restore asked the scheduler to skip work.
    pub fn is_stop_requested(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    /// Claim one account so a tick and an immediate plan run cannot execute it
    /// at the same time. The returned guard releases the claim on drop.
    fn try_claim_account(
        &self,
        provider_id: &str,
        account_key: &str,
    ) -> Option<AccountClaimGuard> {
        let key = account_claim_key(provider_id, account_key);
        let mut active = self
            .active_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !active.insert(key.clone()) {
            return None;
        }
        Some(AccountClaimGuard {
            key,
            active_accounts: self.active_accounts.clone(),
        })
    }

    #[cfg(test)]
    pub(crate) fn is_account_active(&self, provider_id: &str, account_key: &str) -> bool {
        let key = account_claim_key(provider_id, account_key);
        self.active_accounts
            .lock()
            .map(|active| active.contains(&key))
            .unwrap_or(false)
    }

    #[cfg(test)]
    fn try_begin_tick(&self) -> Option<TickGuard> {
        if self.tick_in_flight.swap(true, Ordering::SeqCst) {
            return None;
        }
        Some(TickGuard {
            tick_in_flight: self.tick_in_flight.clone(),
        })
    }

    /// Emit a check-in change from code paths that do not carry an
    /// [`AppHandle`] (the legacy `plugins_account_checkin` signature). The
    /// handle is captured when [`Self::start`] runs.
    pub fn emit_changed(&self, payload: Value) {
        let handle = self
            .app_handle
            .lock()
            .ok()
            .and_then(|slot| slot.clone());
        if let Some(app) = handle {
            emit_checkin_changed(&app, payload);
        }
    }

    /// Ask the scheduler to skip work before a backup restore overwrites
    /// plugin files. Any in-progress tick stops between accounts; the next
    /// wake cycle clears the one-shot pause so scheduling resumes afterwards.
    pub fn stop_for_restore(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
    }

    /// Start the background loop. Calling it twice is a no-op.
    pub fn start(&self, app: AppHandle, manager: PluginManagerState) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(mut slot) = self.app_handle.lock() {
            *slot = Some(app.clone());
        }
        let stop_requested = self.stop_requested.clone();
        let stop_notify = self.stop_notify.clone();
        let tick_in_flight = self.tick_in_flight.clone();
        let active_accounts = self.active_accounts.clone();
        let options = self.options.clone();
        crate::host::async_runtime::spawn(async move {
            let mut first_cycle = true;
            loop {
                let delay = if first_cycle {
                    first_cycle = false;
                    options.initial_delay
                } else {
                    options.tick_interval
                };
                if wait_or_stop(delay, &stop_requested, &stop_notify).await {
                    // One-shot pause: skip this cycle, resume after the next
                    // full interval.
                    stop_requested.store(false, Ordering::SeqCst);
                    continue;
                }
                if stop_requested.swap(false, Ordering::SeqCst) {
                    continue;
                }
                if tick_in_flight.swap(true, Ordering::SeqCst) {
                    continue;
                }
                let _guard = TickGuard {
                    tick_in_flight: tick_in_flight.clone(),
                };
                run_scheduled_tick(
                    &app,
                    &manager,
                    &options,
                    &stop_requested,
                    &stop_notify,
                    &active_accounts,
                )
                .await;
            }
        });
    }

    /// Immediately run every eligible account of one plan, regardless of the
    /// schedule's enabled switches, clock slots, terminal results or the
    /// vendor's `until` guard. Only disabled accounts/plugins and accounts
    /// already in flight are skipped.
    pub async fn run_plan_now(
        &self,
        manager: PluginManagerState,
        app: Option<&AppHandle>,
        plan_id: &str,
    ) -> Result<RunCheckinPlanResult, String> {
        let plan_id = plan_id.trim();
        let config = store::load_config(manager.db())?;
        let plan = config
            .plans
            .iter()
            .find(|plan| plan.id == plan_id)
            .cloned()
            .ok_or_else(|| format!("Check-in plan '{plan_id}' was not found"))?;
        let cached_provider_rows = manager.gateway().cached_provider_rows();
        let runtime = store::load_runtime_accounts(
            manager.db(),
            manager.paths(),
            &cached_provider_rows,
        )?;
        let now = planner::beijing_now();
        let today = planner::beijing_day(now);
        let provider_names = store::provider_display_names(&manager);
        let inputs = store::build_account_inputs(&config, &today, &runtime, &provider_names);
        let plan_inputs: Vec<&CheckinAccountInput> = inputs
            .iter()
            .filter(|input| input.plan_id == plan.id)
            .collect();
        let mut result = RunCheckinPlanResult {
            plan_id: plan.id.clone(),
            total: plan_inputs.len(),
            ..RunCheckinPlanResult::default()
        };

        let mut eligible: Vec<&CheckinAccountInput> = Vec::new();
        for input in plan_inputs {
            if let Some(reason) = manual_run_skip_reason(input) {
                log::info!(
                    "Immediate check-in skipped {}/{}: {reason}",
                    input.provider_id,
                    input.account_key
                );
                result.skipped += 1;
            } else {
                eligible.push(input);
            }
        }
        let mut pending = eligible.len();
        for input in eligible {
            if self.is_stop_requested() {
                log::info!(
                    "Immediate check-in skipped {}/{}: stop_requested",
                    input.provider_id,
                    input.account_key
                );
                result.skipped += 1;
                pending = pending.saturating_sub(1);
                continue;
            }
            let Some(claim) = self.try_claim_account(&input.provider_id, &input.account_key)
            else {
                log::info!(
                    "Immediate check-in skipped {}/{}: account_in_flight",
                    input.provider_id,
                    input.account_key
                );
                result.skipped += 1;
                pending = pending.saturating_sub(1);
                continue;
            };
            let context = RecordCheckinContext {
                plan_id: input.plan_id.clone(),
                plan_name: input.plan_name.clone(),
                provider_id: input.provider_id.clone(),
                provider_name: input.provider_name.clone(),
                account_key: input.account_key.clone(),
                account_display_name: input.account_display_name.clone(),
                source: "manual".to_string(),
                window_label: planner::window_label(input.window_start_mins, input.window_end_mins),
                fixed_retry_slot: None,
            };
            let recorded = execute_account_checkin(&manager, &context).await;
            drop(claim);
            pending = pending.saturating_sub(1);
            match recorded {
                Ok(record) => {
                    if record.outcome == "failed" {
                        result.failed += 1;
                    } else {
                        result.succeeded += 1;
                    }
                    emit_run_changed(app, &record);
                    result.results.push(record);
                }
                Err(error) => {
                    log::warn!(
                        "Immediate check-in for {}/{} could not be saved: {error}",
                        context.provider_id,
                        context.account_key
                    );
                    result.failed += 1;
                }
            }
            if pending > 0 {
                let gap = random_gap_seconds(self.options.inter_account_delay_secs);
                if gap > 0 {
                    tokio::time::sleep(Duration::from_secs(gap)).await;
                }
            }
        }
        Ok(result)
    }
}

fn run_changed_payload(record: &CheckinRunRecord) -> Value {
    json!({
        "change": "run",
        "planId": record.plan_id,
        "planName": record.plan_name,
        "providerId": record.provider_id,
        "accountKey": record.account_key,
        "source": record.source,
        "outcome": record.outcome,
    })
}

fn emit_run_changed(app: Option<&AppHandle>, record: &CheckinRunRecord) {
    if let Some(app) = app {
        emit_checkin_changed(app, run_changed_payload(record));
    }
}

/// Why an immediate plan run skips one account. Manual runs ignore schedule
/// enablement, terminal results and the vendor's `until` guard; only a
/// disabled account or plugin cannot run.
fn manual_run_skip_reason(input: &CheckinAccountInput) -> Option<&'static str> {
    if !input.account_enabled {
        return Some("account_disabled");
    }
    if !input.plugin_enabled {
        return Some("plugin_disabled");
    }
    None
}

async fn wait_or_stop(
    delay: Duration,
    stop_requested: &AtomicBool,
    stop_notify: &Notify,
) -> bool {
    if stop_requested.load(Ordering::SeqCst) {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(delay) => stop_requested.load(Ordering::SeqCst),
        _ = stop_notify.notified() => true,
    }
}

async fn wait_gap(
    gap_secs: u64,
    stop_requested: &AtomicBool,
    stop_notify: &Notify,
) -> bool {
    if gap_secs == 0 {
        return stop_requested.load(Ordering::SeqCst);
    }
    if stop_requested.load(Ordering::SeqCst) {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs(gap_secs)) => stop_requested.load(Ordering::SeqCst),
        _ = stop_notify.notified() => true,
    }
}

async fn run_scheduled_tick(
    app: &AppHandle,
    manager: &PluginManagerState,
    options: &CheckinSchedulerOptions,
    stop_requested: &AtomicBool,
    stop_notify: &Notify,
    active_accounts: &Arc<Mutex<HashSet<String>>>,
) {
    let config = match store::load_config(manager.db()) {
        Ok(config) => config,
        Err(error) => {
            log::warn!("Failed to load the check-in schedule: {error}");
            return;
        }
    };
    if !config.enabled || stop_requested.load(Ordering::SeqCst) {
        return;
    }
    let cached_provider_rows = manager.gateway().cached_provider_rows();
    let runtime = match store::load_runtime_accounts(
        manager.db(),
        manager.paths(),
        &cached_provider_rows,
    ) {
        Ok(runtime) => runtime,
        Err(error) => {
            log::warn!("Failed to load accounts for check-in scheduling: {error}");
            return;
        }
    };
    let now = planner::beijing_now();
    let today = planner::beijing_day(now);
    let provider_names = store::provider_display_names(manager);
    let inputs = store::build_account_inputs(&config, &today, &runtime, &provider_names);
    let actions = planner::evaluate_due_actions(
        &CheckinEvaluationInputs {
            config: &config,
            accounts: &inputs,
        },
        now,
    );
    if actions.is_empty() {
        return;
    }
    let scheduler_claims = SchedulerClaims {
        active_accounts: active_accounts.clone(),
    };
    for (index, action) in actions.iter().enumerate() {
        if stop_requested.load(Ordering::SeqCst) {
            break;
        }
        let Some(claim) = scheduler_claims.try_claim(&action.provider_id, &action.account_key)
        else {
            continue;
        };
        let context = RecordCheckinContext {
            plan_id: action.plan_id.clone(),
            plan_name: action.plan_name.clone(),
            provider_id: action.provider_id.clone(),
            provider_name: action.provider_name.clone(),
            account_key: action.account_key.clone(),
            account_display_name: action.account_display_name.clone(),
            source: action.source.clone(),
            window_label: action.window_label.clone(),
            fixed_retry_slot: action.fixed_retry_slot.clone(),
        };
        let recorded = execute_account_checkin(manager, &context).await;
        drop(claim);
        match recorded {
            Ok(record) => emit_run_changed(Some(app), &record),
            Err(error) => {
                log::warn!(
                    "Scheduled check-in for {}/{} could not be saved: {error}",
                    action.provider_id,
                    action.account_key
                );
                emit_checkin_changed(
                    app,
                    json!({
                        "change": "run",
                        "planId": action.plan_id,
                        "planName": action.plan_name,
                        "providerId": action.provider_id,
                        "accountKey": action.account_key,
                        "source": action.source,
                        "outcome": "failed",
                        "error": error,
                    }),
                );
            }
        }
        if index + 1 < actions.len() {
            let gap = random_gap_seconds(options.inter_account_delay_secs);
            if wait_gap(gap, stop_requested, stop_notify).await {
                break;
            }
        }
    }
}

/// Claim helper for the tick loop; mirrors `CheckinScheduler::try_claim_account`
/// but works from the shared set passed into the spawned task.
struct SchedulerClaims {
    active_accounts: Arc<Mutex<HashSet<String>>>,
}

impl SchedulerClaims {
    fn try_claim(&self, provider_id: &str, account_key: &str) -> Option<AccountClaimGuard> {
        let key = account_claim_key(provider_id, account_key);
        let mut active = self
            .active_accounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !active.insert(key.clone()) {
            return None;
        }
        Some(AccountClaimGuard {
            key,
            active_accounts: self.active_accounts.clone(),
        })
    }
}

async fn execute_account_checkin(
    manager: &PluginManagerState,
    context: &RecordCheckinContext,
) -> Result<CheckinRunRecord, String> {
    let result = match gateway_bridge::resolve_plugin_proxy(
        manager,
        &context.provider_id,
        &context.account_key,
        None,
    )
    .await
    {
        Ok(proxy) => {
            let params = json!({
                "provider": context.provider_id,
                "account": context.account_key,
                "proxy": proxy,
            });
            match manager.host().checkin(params).await {
                Ok(result) => result,
                Err(error) => json!({ "outcome": "failed", "message": error }),
            }
        }
        Err(error) => {
            log::warn!(
                "Could not resolve the proxy for {}/{}: {error}",
                context.provider_id,
                context.account_key
            );
            json!({ "outcome": "failed", "message": error })
        }
    };
    let now = planner::beijing_now();
    store::record_checkin_outcome(manager.db(), manager.paths(), context, &result, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::SqliteDbState;
    use crate::plugins::PluginManager;
    use crate::plugins::types::PluginAccountMetaRecord;
    use crate::plugins::checkin::types::{CheckinPlanInput, CheckinPlanProvider};

    fn test_manager() -> (PluginManagerState, tempfile::TempDir) {
        let db = SqliteDbState::in_memory_for_test().expect("in-memory database");
        let dir = tempfile::tempdir().expect("tempdir");
        let manager = PluginManager::new(db, dir.path().to_path_buf());
        (manager, dir)
    }

    fn account_input(provider: &str, key: &str, meta: PluginAccountMetaRecord) -> CheckinAccountInput {
        CheckinAccountInput {
            plan_id: "default".to_string(),
            plan_name: "Default".to_string(),
            plan_enabled: true,
            provider_id: provider.to_string(),
            provider_name: provider.to_string(),
            account_key: key.to_string(),
            account_display_name: key.to_string(),
            account_enabled: true,
            plugin_enabled: true,
            window_start_mins: 7 * 60,
            window_end_mins: 7 * 60 + 30,
            scheduled_secs: 7 * 60 * 60,
            meta,
        }
    }

    #[test]
    fn random_gap_stays_within_the_inclusive_range_and_handles_disabled() {
        assert_eq!(random_gap_seconds((0, 0)), 0);
        assert_eq!(random_gap_seconds((4, 4)), 4);
        for _ in 0..64 {
            let gap = random_gap_seconds((2, 6));
            assert!((2..=6).contains(&gap), "gap {gap} out of range");
        }
    }

    #[test]
    fn account_claim_is_exclusive_and_released_on_drop() {
        let scheduler = CheckinScheduler::new();
        let claim = scheduler
            .try_claim_account("demo", "demo#1")
            .expect("first claim");
        assert!(scheduler.is_account_active("demo", "demo#1"));
        assert!(scheduler.try_claim_account("demo", "demo#1").is_none());
        assert!(scheduler.try_claim_account("demo", "demo#2").is_some());
        assert!(scheduler.try_claim_account("other", "demo#1").is_some());
        drop(claim);
        assert!(!scheduler.is_account_active("demo", "demo#1"));
        assert!(scheduler.try_claim_account("demo", "demo#1").is_some());
    }

    #[test]
    fn tick_guard_prevents_reentrant_ticks() {
        let scheduler = CheckinScheduler::new();
        let guard = scheduler.try_begin_tick().expect("first tick");
        assert!(scheduler.try_begin_tick().is_none());
        drop(guard);
        assert!(scheduler.try_begin_tick().is_some());
    }

    #[test]
    fn stop_for_restore_marks_and_wakes_the_pause_flag() {
        let scheduler = CheckinScheduler::new();
        assert!(!scheduler.is_stop_requested());
        scheduler.stop_for_restore();
        assert!(scheduler.is_stop_requested());
    }

    #[tokio::test]
    async fn start_is_idempotent_and_respects_stop_flag_in_wait_helper() {
        let scheduler = CheckinScheduler::with_options(CheckinSchedulerOptions {
            initial_delay: Duration::from_millis(1),
            tick_interval: Duration::from_millis(1),
            inter_account_delay_secs: (0, 0),
        });
        scheduler.stop_for_restore();
        assert!(wait_or_stop(
            Duration::from_millis(1),
            &scheduler.stop_requested,
            &scheduler.stop_notify
        )
        .await);
        let (_manager, _dir) = test_manager();
        // Calling start without an AppHandle is not possible in tests; verify
        // the atomic anti-reentry directly.
        assert!(!scheduler.started.swap(true, Ordering::SeqCst));
        assert!(scheduler.started.swap(true, Ordering::SeqCst));
    }

    #[test]
    fn manual_run_skip_reason_allows_settled_and_waiting_accounts_but_blocks_disabled() {
        let fresh = account_input("demo", "demo", PluginAccountMetaRecord::default());
        assert_eq!(manual_run_skip_reason(&fresh), None);

        let mut failed_today = fresh.clone();
        failed_today.meta.last_checkin_day = Some("2026-12-19".to_string());
        failed_today.meta.last_checkin_outcome = Some("failed".to_string());
        assert_eq!(manual_run_skip_reason(&failed_today), None);

        let mut claimed_today = failed_today.clone();
        for settled in [
            "claimed",
            "done",
            "ineligible",
            "inactive",
            "captcha",
            "action_required",
        ] {
            claimed_today.meta.last_checkin_day = Some("2026-12-19".to_string());
            claimed_today.meta.last_checkin_outcome = Some(settled.to_string());
            assert_eq!(manual_run_skip_reason(&claimed_today), None, "{settled}");
        }

        let mut waiting = fresh.clone();
        waiting.meta.last_checkin_until = Some("2099-12-19T09:00:00+08:00".to_string());
        assert_eq!(manual_run_skip_reason(&waiting), None);
        waiting.meta.last_checkin_until = Some("2020-12-19T07:00:00+08:00".to_string());
        assert_eq!(manual_run_skip_reason(&waiting), None);

        let mut plugin_disabled = fresh.clone();
        plugin_disabled.plugin_enabled = false;
        assert_eq!(
            manual_run_skip_reason(&plugin_disabled),
            Some("plugin_disabled")
        );
        let mut account_disabled = fresh;
        account_disabled.account_enabled = false;
        assert_eq!(
            manual_run_skip_reason(&account_disabled),
            Some("account_disabled")
        );
    }

    #[test]
    fn manual_run_skip_reason_allows_same_day_done_regardless_of_vendor_day() {
        let mut rolled = account_input("demo", "demo", PluginAccountMetaRecord::default());
        rolled.meta.last_checkin_day = Some("2026-12-19".to_string());
        rolled.meta.last_checkin_outcome = Some("done".to_string());
        rolled.meta.last_checkin_at = Some("2026-12-19T09:00:00+08:00".to_string());
        rolled.meta.last_checkin_until = Some("2026-12-19T10:00:00+08:00".to_string());
        assert_eq!(manual_run_skip_reason(&rolled), None);

        // Missing `last_checkin_at` also remains eligible for manual runs.
        rolled.meta.last_checkin_at = None;
        assert_eq!(manual_run_skip_reason(&rolled), None);

        // A newer check-in at/after `until` never blocks the manual run either.
        rolled.meta.last_checkin_at = Some("2026-12-19T10:05:00+08:00".to_string());
        assert_eq!(manual_run_skip_reason(&rolled), None);
    }

    fn dynamic_plugin_account_manager(
        plugin_enabled: bool,
    ) -> (PluginManagerState, tempfile::TempDir) {
        use crate::plugins::store as plugin_store;
        use crate::plugins::types::{InstalledPluginRecord, PluginKind};

        let (manager, dir) = test_manager();
        manager.paths().ensure_dirs().expect("plugin dirs");
        plugin_store::upsert_installed_plugin(
            manager.db(),
            &InstalledPluginRecord {
                id: "opencode-anyrouter-auth".to_string(),
                spec: "github:Guardinary/opencode-anyrouter-auth".to_string(),
                package_name: "opencode-anyrouter-auth".to_string(),
                kind: PluginKind::Provider,
                enabled: plugin_enabled,
                has_provider_entry: true,
                providers: Vec::new(),
                ..InstalledPluginRecord::default()
            },
        )
        .expect("install dynamic plugin");
        let now = planner::beijing_now();
        let today = planner::beijing_day(now);
        let until = (now + chrono::Duration::hours(1)).to_rfc3339();
        plugin_store::upsert_account_meta(
            manager.db(),
            &PluginAccountMetaRecord {
                id: "anyrouter".to_string(),
                // Legacy fallback value: the provider id, not an installed
                // plugin id.
                plugin_id: "anyrouter".to_string(),
                provider_id: "anyrouter".to_string(),
                enabled: true,
                last_checkin_day: Some(today),
                last_checkin_outcome: Some("claimed".to_string()),
                last_checkin_at: Some(now.to_rfc3339()),
                last_checkin_until: Some(until),
                ..PluginAccountMetaRecord::default()
            },
        )
        .expect("save account meta");
        std::fs::write(
            manager.paths().auth_path(),
            serde_json::json!({"anyrouter": {"type": "api", "key": "test-token"}}).to_string(),
        )
        .expect("write auth file");
        crate::plugins::checkin::store::upsert_plan(
            manager.db(),
            CheckinPlanInput {
                id: Some("dynamic".to_string()),
                name: "Dynamic".to_string(),
                enabled: Some(true),
                start_time: "07:00".to_string(),
                end_time: "07:30".to_string(),
                providers: vec![CheckinPlanProvider {
                    provider_id: "anyrouter".to_string(),
                    custom_start_time: None,
                }],
            },
        )
        .expect("save dynamic plan");
        (manager, dir)
    }

    #[tokio::test]
    async fn run_plan_now_attempts_dynamic_plugin_accounts_settled_today_or_waiting_until() {
        use crate::plugins::store as plugin_store;
        use crate::settings::proxy_pool::ProxySelection;

        let (manager, _dir) = dynamic_plugin_account_manager(true);
        // Force a deterministic failure before the Bun host is started so the
        // test proves the account was attempted (not skipped) without
        // downloading or launching Bun.
        plugin_store::set_provider_proxy(
            manager.db(),
            "anyrouter",
            Some(ProxySelection::profile("missing-profile")),
        )
        .expect("set invalid proxy profile");
        let scheduler = CheckinScheduler::with_options(CheckinSchedulerOptions {
            initial_delay: Duration::ZERO,
            tick_interval: Duration::ZERO,
            inter_account_delay_secs: (0, 0),
        });
        let result = scheduler
            .run_plan_now(manager.clone(), None, "dynamic")
            .await
            .expect("run plan");
        assert_eq!(result.total, 1);
        assert_eq!(
            result.skipped, 0,
            "manual run must not skip settled or waiting accounts"
        );
        assert_eq!(result.succeeded, 0);
        assert_eq!(result.failed, 1);
        assert_eq!(result.results.len(), 1);
        assert_eq!(result.results[0].source, "manual");
        assert_eq!(result.results[0].outcome, "failed");
    }

    #[tokio::test]
    async fn run_plan_now_skips_accounts_of_a_disabled_dynamic_plugin() {
        let (manager, _dir) = dynamic_plugin_account_manager(false);
        let scheduler = CheckinScheduler::with_options(CheckinSchedulerOptions {
            initial_delay: Duration::ZERO,
            tick_interval: Duration::ZERO,
            inter_account_delay_secs: (0, 0),
        });
        let result = scheduler
            .run_plan_now(manager.clone(), None, "dynamic")
            .await
            .expect("run plan");
        assert_eq!(result.total, 1);
        assert_eq!(result.skipped, 1);
        assert_eq!(result.succeeded, 0);
        assert_eq!(result.failed, 0);
        assert!(result.results.is_empty());
    }

    #[tokio::test]
    async fn run_plan_now_rejects_unknown_plans_and_returns_empty_results_for_empty_plans() {
        let (manager, _dir) = test_manager();
        let scheduler = CheckinScheduler::with_options(CheckinSchedulerOptions {
            initial_delay: Duration::ZERO,
            tick_interval: Duration::ZERO,
            inter_account_delay_secs: (0, 0),
        });
        let error = scheduler
            .run_plan_now(manager.clone(), None, "missing")
            .await
            .unwrap_err();
        assert!(error.contains("missing"), "{error}");

        // Bootstrapping creates the default plan; no signed-in accounts means
        // nothing to execute.
        let result = scheduler
            .run_plan_now(manager.clone(), None, "default")
            .await
            .unwrap();
        assert_eq!(result.plan_id, "default");
        assert_eq!(result.total, 0);
        assert_eq!(result.succeeded, 0);
        assert_eq!(result.failed, 0);
        assert_eq!(result.skipped, 0);
        assert!(result.results.is_empty());

        // A plan with a provider but no signed-in accounts is also a no-op.
        crate::plugins::checkin::store::upsert_plan(
            &manager.db(),
            CheckinPlanInput {
                id: Some("custom".to_string()),
                name: "Custom".to_string(),
                enabled: Some(true),
                start_time: "07:00".to_string(),
                end_time: "07:30".to_string(),
                providers: vec![CheckinPlanProvider {
                    provider_id: "demo".to_string(),
                    custom_start_time: None,
                }],
            },
        )
        .unwrap();
        let result = scheduler
            .run_plan_now(manager.clone(), None, "custom")
            .await
            .unwrap();
        assert_eq!(result.plan_id, "custom");
        assert_eq!(result.total, 0);
    }
}
