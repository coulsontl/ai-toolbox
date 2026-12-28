//! DTOs and persisted records for plugin check-in orchestration.
//!
//! Every wire-facing struct is `camelCase` so the plugin workstation frontend
//! and the persisted `plugin_entity` JSONB row share one shape. New persisted
//! fields either have `#[serde(default)]` or struct-level defaults, so records
//! written by older builds keep decoding without a schema migration.

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

pub const DEFAULT_CHECKIN_START_TIME: &str = "07:00";
pub const DEFAULT_CHECKIN_END_TIME: &str = "07:30";
pub const DEFAULT_RETRY_DELAY_MINUTES: u32 = 30;
pub const DEFAULT_MAX_RETRIES_PER_DAY: u32 = 3;
pub const DEFAULT_CHECKIN_RUNS_RETENTION_DAYS: i64 = 30;
pub const MAX_FIXED_RETRY_TIMES: usize = 12;
pub const MIN_RETRY_DELAY_MINUTES: u32 = 5;
pub const MAX_RETRY_DELAY_MINUTES: u32 = 720;
pub const MIN_MAX_RETRIES_PER_DAY: u32 = 1;
pub const MAX_MAX_RETRIES_PER_DAY: u32 = 20;

/// 32 hex characters from the OS random source. Used as the schedule seed for
/// deterministic per-day shuffle and jitter; never a secret.
pub fn generate_random_seed() -> String {
    let mut bytes = [0u8; 16];
    if SystemRandom::new().fill(&mut bytes).is_err() {
        log::error!("Failed to generate a check-in schedule seed from the OS random source");
        return format!("{:032x}", uuid::Uuid::new_v4().as_u128());
    }
    hex::encode(bytes)
}

fn default_fixed_retry_times() -> Vec<String> {
    vec!["12:00".to_string(), "20:00".to_string()]
}

fn default_plan_id() -> String {
    "default".to_string()
}

fn default_start_time() -> String {
    DEFAULT_CHECKIN_START_TIME.to_string()
}

fn default_end_time() -> String {
    DEFAULT_CHECKIN_END_TIME.to_string()
}

/// When a scheduled check-in should notify the user's notification channels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckinNotifyMode {
    #[default]
    Off,
    OnFailure,
    Always,
}

/// One provider inside a check-in plan, with an optional per-channel start
/// override that keeps the plan's window duration and optional notification
/// routing. Records written by older builds decode with notifications off.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinPlanProvider {
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub custom_start_time: Option<String>,
    #[serde(default)]
    pub notify_mode: CheckinNotifyMode,
    #[serde(default)]
    pub notify_channel_ids: Vec<String>,
}

/// One persisted check-in plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckinPlan {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub start_time: String,
    pub end_time: String,
    pub providers: Vec<CheckinPlanProvider>,
    pub last_run_at: Option<String>,
}

impl Default for CheckinPlan {
    fn default() -> Self {
        Self {
            id: default_plan_id(),
            name: String::new(),
            enabled: true,
            start_time: DEFAULT_CHECKIN_START_TIME.to_string(),
            end_time: DEFAULT_CHECKIN_END_TIME.to_string(),
            providers: Vec::new(),
            last_run_at: None,
        }
    }
}

/// Create / update payload for one plan. Missing `id` creates a new plan;
/// missing `enabled` defaults to `true`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinPlanInput {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default = "default_start_time")]
    pub start_time: String,
    #[serde(default = "default_end_time")]
    pub end_time: String,
    #[serde(default)]
    pub providers: Vec<CheckinPlanProvider>,
}

/// Failure retry policy (automatic delayed retries + fixed daily slots).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckinRetryConfig {
    pub auto_retry_enabled: bool,
    pub retry_delay_minutes: u32,
    pub max_retries_per_day: u32,
    pub fixed_retry_enabled: bool,
    pub fixed_retry_times: Vec<String>,
}

impl Default for CheckinRetryConfig {
    fn default() -> Self {
        Self {
            auto_retry_enabled: true,
            retry_delay_minutes: DEFAULT_RETRY_DELAY_MINUTES,
            max_retries_per_day: DEFAULT_MAX_RETRIES_PER_DAY,
            fixed_retry_enabled: false,
            fixed_retry_times: default_fixed_retry_times(),
        }
    }
}

impl CheckinRetryConfig {
    /// Clamp numeric limits, validate `HH:mm` slots, dedupe, sort ascending
    /// and keep at most [`MAX_FIXED_RETRY_TIMES`] entries.
    pub fn normalize(&self) -> Result<Self, String> {
        let mut fixed_retry_times = Vec::new();
        for raw in &self.fixed_retry_times {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let minutes = super::planner::parse_hhmm(trimmed).ok_or_else(|| {
                format!("Invalid fixed retry time '{raw}', expected HH:mm")
            })?;
            let formatted = super::planner::format_hhmm(minutes);
            if !fixed_retry_times.contains(&formatted) {
                fixed_retry_times.push(formatted);
            }
        }
        fixed_retry_times.sort();
        fixed_retry_times.truncate(MAX_FIXED_RETRY_TIMES);
        Ok(Self {
            auto_retry_enabled: self.auto_retry_enabled,
            retry_delay_minutes: self
                .retry_delay_minutes
                .clamp(MIN_RETRY_DELAY_MINUTES, MAX_RETRY_DELAY_MINUTES),
            max_retries_per_day: self
                .max_retries_per_day
                .clamp(MIN_MAX_RETRIES_PER_DAY, MAX_MAX_RETRIES_PER_DAY),
            fixed_retry_enabled: self.fixed_retry_enabled,
            fixed_retry_times,
        })
    }
}

/// The singleton persisted schedule record (`plugin_entity` /
/// `checkin_schedule`, id `config`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CheckinScheduleConfig {
    pub enabled: bool,
    pub random_seed: String,
    pub plans: Vec<CheckinPlan>,
    pub retry: CheckinRetryConfig,
    pub updated_at: String,
}

impl Default for CheckinScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            random_seed: generate_random_seed(),
            plans: Vec::new(),
            retry: CheckinRetryConfig::default(),
            updated_at: String::new(),
        }
    }
}

/// One account slot in the schedule snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinAccountSlotView {
    pub provider_id: String,
    pub account_key: String,
    pub display_name: String,
    pub plan_id: String,
    pub plan_name: String,
    pub window_start: String,
    pub window_end: String,
    pub scheduled_at: String,
    pub scheduled_time: String,
    /// `done` | `settled` | `failed` | `waiting_until` | `pending`.
    pub status: String,
    pub last_checkin_outcome: Option<String>,
    pub last_checkin_at: Option<String>,
    pub last_checkin_message: Option<String>,
    pub last_checkin_until: Option<String>,
    pub retry_count_today: u32,
    pub next_retry_at: Option<String>,
}

/// Accounts sharing one effective window inside a plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinWindowGroupView {
    pub window_start: String,
    pub window_end: String,
    pub provider_ids: Vec<String>,
    pub total_accounts: usize,
    pub completed_accounts: usize,
    pub failed_accounts: usize,
}

/// Plan-level overview in the snapshot.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinPlanOverview {
    pub plan: CheckinPlan,
    pub total_accounts: usize,
    pub completed_accounts: usize,
    pub failed_accounts: usize,
    pub windows: Vec<CheckinWindowGroupView>,
    pub slots: Vec<CheckinAccountSlotView>,
}

/// Single source of truth for the check-in orchestration UI.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinScheduleSnapshot {
    pub beijing_day: String,
    pub server_time: String,
    pub config: CheckinScheduleConfig,
    pub next_run_at: Option<String>,
    pub today_total_accounts: usize,
    pub today_completed_accounts: usize,
    pub today_failed_accounts: usize,
    pub plans: Vec<CheckinPlanOverview>,
}

/// One persisted check-in run record (`checkin-runs/YYYY-MM-DD.jsonl`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinRunRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub beijing_day: String,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub account_key: String,
    #[serde(default)]
    pub account_display_name: String,
    /// `scheduled` | `retry` | `manual`.
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub plan_id: String,
    #[serde(default)]
    pub plan_name: String,
    #[serde(default)]
    pub window_label: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub credit: Option<f64>,
    #[serde(default)]
    pub streak: Option<u64>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Filter accepted by `plugins_checkin_list_runs`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinRunsQuery {
    /// `all` | `today` | `7d` | `30d`.
    #[serde(default)]
    pub range: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Filtered run list; `total` counts every match before `limit`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckinRunsResponse {
    pub items: Vec<CheckinRunRecord>,
    pub total: usize,
}

/// Result of an immediate plan run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCheckinPlanResult {
    pub plan_id: String,
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub skipped: usize,
    pub results: Vec<CheckinRunRecord>,
}

/// Internal context passed into the unified check-in result recorder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordCheckinContext {
    pub plan_id: String,
    pub plan_name: String,
    pub provider_id: String,
    pub provider_name: String,
    pub account_key: String,
    pub account_display_name: String,
    pub source: String,
    pub window_label: String,
    pub fixed_retry_slot: Option<String>,
}
