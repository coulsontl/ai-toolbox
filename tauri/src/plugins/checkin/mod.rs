//! Automatic plugin check-in orchestration.
//!
//! - [`types`]: camelCase DTOs and the persisted `CheckinScheduleConfig`.
//! - [`planner`]: pure deterministic Beijing-day planning, bucket jitter and
//!   due-action evaluation.
//! - [`store`]: singleton JSONB persistence, bidirectional switch sync,
//!   mutual-exclusion plan edits, snapshot assembly and unified result
//!   recording.
//! - [`runs`]: daily `checkin-runs/YYYY-MM-DD.jsonl` history.
//! - [`scheduler`]: the 30-second background loop and immediate plan runs.
//! - [`commands`]: the `plugins_checkin_*` Tauri/RPC commands.

pub mod commands;
pub mod planner;
pub mod runs;
pub mod scheduler;
pub mod store;
pub mod types;

pub use scheduler::{CheckinScheduler, CheckinSchedulerOptions};
