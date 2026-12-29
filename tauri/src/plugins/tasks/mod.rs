//! Scheduled-task extension for the plugin system.
//!
//! The module is deliberately independent from the Magpie background tasks:
//! it owns its own storage kinds (`task_script`, `scheduled_task`,
//! `task_notify_settings`, `task_captcha_settings`), key file, run logs and
//! scheduler. See `tauri/src/plugins/AGENTS.md` for the design constraints.

pub mod browser;
pub mod captcha;
pub mod commands;
pub mod cron;
pub mod crypto;
pub mod event_runner;
pub mod notify;
pub mod runs;
pub mod sandbox;
pub mod scheduler;
pub mod store;
pub mod types;

pub use browser::{TaskBrowserSessionPayload, TaskBrowserStatusView};
pub use event_runner::complete_event_run;
pub use sandbox::{execute_sandbox, preview_script, SandboxInput};
pub use scheduler::{
    execute_scheduled_task, execute_task_action, execute_task_action_with_browser_session,
    stop_tasks_for_plugin, RunningGuard, TaskScheduler,
};
pub use types::{
    ScheduledTaskPatchInput, ScheduledTaskRecord, ScheduledTaskUpsertInput, ScheduledTaskView,
    TaskActionDef, TaskBrowserCaptureConfig, TaskCaptchaBalance, TaskCaptchaServicePatch,
    TaskCaptchaServicePreset, TaskCaptchaServiceRecord, TaskCaptchaServiceView,
    TaskCaptchaSettingsPatch, TaskCaptchaSettingsRecord, TaskCaptchaSettingsView,
    TaskCaptchaTestResponse, TaskExecutionOutcome, TaskFieldDef, TaskNotifySettingsPatch,
    TaskNotifySettingsRecord, TaskNotifySettingsView, TaskRunRecord, TaskRunner, TaskSchedule,
    TaskScriptRecord, TaskSource, TaskStatusFieldDef,
};
