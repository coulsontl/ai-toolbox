//! Startup recovery state and commands.
//!
//! When the SQLite database cannot be opened at startup, the app does not
//! crash. Instead the startup path manages a [`StartupRecovery`] state
//! containing the recovery kind and user-facing error message, shows the main
//! window, and returns early from `setup`. The frontend then queries
//! [`get_startup_recovery_info`] (or the legacy [`get_startup_recovery`]) and
//! renders a lightweight recovery screen with no DB access:
//!
//! - `schema_too_new`: the database schema is newer than the current
//!   `TARGET_SCHEMA_VERSION`; the screen auto-upgrades via
//!   `tauri-plugin-updater`.
//! - `pre_migration_backup_failed`: the mandatory pre-migration backup could
//!   not be created; the database was left untouched and the user can retry,
//!   continue without a backup (one-shot marker + restart), or exit.
//!
//! All commands here are DB-free so they work in the recovery path.
//!
//! # Cross-boundary contract
//!
//! - `StartupRecovery` is **always** managed (with `None`) before
//!   `SqliteDbState::open`, so `get_startup_recovery_info` resolves on every
//!   boot.
//! - The frontend (`web/app/App.tsx`) calls `get_startup_recovery_info`
//!   **before** mounting the normal `<Providers>` tree, so none of the
//!   DB-dependent init effects (`initApp`/`initSettings`/`loadCached*`/
//!   `fetchRemote*`) run when in recovery mode.
//! - `check_for_updates`/`install_update` were refactored to take `AppHandle`
//!   and use `app.try_state::<SqliteDbState>()` (optional). In recovery mode
//!   they fall back to `http_client::create_client_with_env_proxy` / env-proxy
//!   and skip DB-backed proxy configuration.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

/// Why the app entered the DB-free recovery screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupRecoveryKind {
    SchemaTooNew,
    PreMigrationBackupFailed,
}

/// Structured recovery state returned to the frontend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupRecoveryInfo {
    pub kind: StartupRecoveryKind,
    pub message: String,
}

/// Managed state carrying the recovery kind and error message.
///
/// `info` is `Some(...)` when the app booted into recovery mode, and `None`
/// during a normal boot. Always managed (with `None`) so
/// [`get_startup_recovery_info`] resolves in both paths.
#[derive(Default)]
pub struct StartupRecovery {
    info: Arc<Mutex<Option<StartupRecoveryInfo>>>,
}

impl StartupRecovery {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, info: StartupRecoveryInfo) {
        if let Ok(mut guard) = self.info.lock() {
            *guard = Some(info);
        }
    }

    pub fn info(&self) -> Option<StartupRecoveryInfo> {
        self.info.lock().ok().and_then(|guard| guard.clone())
    }
}

/// Returns the recovery error message if the app booted into recovery mode,
/// otherwise `None` (normal boot). Kept for backward compatibility; prefer
/// [`get_startup_recovery_info`] when the recovery kind matters.
#[ai_toolbox_rpc_macros::command]
pub fn get_startup_recovery(state: crate::host::State<'_, StartupRecovery>) -> Option<String> {
    state.info().map(|info| info.message)
}

/// Structured startup recovery state: `None` on a normal boot.
#[ai_toolbox_rpc_macros::command]
pub fn get_startup_recovery_info(
    state: crate::host::State<'_, StartupRecovery>,
) -> Option<StartupRecoveryInfo> {
    state.info()
}

/// Exit the application from the recovery screen (e.g. user gives up after a
/// failed auto-update). Mirrors `tray::request_app_exit`: sets the
/// `APP_EXIT_REQUESTED` flag so shutdown hooks treat it as a user-requested
/// exit, then `app.exit(0)`.
#[ai_toolbox_rpc_macros::command]
pub fn exit_app(app: crate::host::AppHandle) {
    crate::APP_EXIT_REQUESTED.store(true, Ordering::SeqCst);
    #[cfg(feature = "desktop")]
    {
        app.exit(0);
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = app;
    }
}

/// Continue the schema upgrade without a pre-migration backup after the user
/// explicitly chose that path on the recovery screen.
///
/// Persists a short-lived one-shot marker and restarts the app, so the next
/// boot calls `SqliteDbState::open_without_pre_migration_backup`. If the
/// restart fails, the marker is removed so the backup gate stays intact.
#[ai_toolbox_rpc_macros::command]
pub fn continue_startup_without_pre_migration_backup(
    app: crate::host::AppHandle,
) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let marker_path = write_skip_pre_migration_backup_marker()?;
        if let Err(error) = crate::settings::commands::restart_app(app) {
            let _ = std::fs::remove_file(&marker_path);
            return Err(error);
        }
        Ok(())
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = app;
        Err(
            "unsupported_in_headless: continuing without a pre-migration backup requires the desktop app"
                .to_string(),
        )
    }
}

#[cfg(feature = "desktop")]
mod skip_marker {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// Explicit environment override honored by the next desktop launch.
    const ALLOW_FAILED_PRE_MIGRATION_BACKUP_ENV: &str =
        "AI_TOOLBOX_ALLOW_PRE_MIGRATION_BACKUP_FAILURE";
    /// One-shot marker written before restarting from the recovery screen.
    const SKIP_PRE_MIGRATION_BACKUP_MARKER_FILE: &str =
        "ai-toolbox-skip-pre-migration-backup.flag";
    /// A stale marker from a crashed restart must not disable the backup gate.
    const SKIP_MARKER_TTL: Duration = Duration::from_secs(120);

    pub(super) fn marker_path() -> PathBuf {
        std::env::temp_dir().join(SKIP_PRE_MIGRATION_BACKUP_MARKER_FILE)
    }

    pub(super) fn write_marker() -> Result<PathBuf, String> {
        let path = marker_path();
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        fs::write(&path, millis.to_string()).map_err(|error| {
            format!(
                "Failed to write pre-migration backup skip marker {}: {error}",
                path.display()
            )
        })?;
        Ok(path)
    }

    fn is_fresh_marker(content: &str, now: SystemTime) -> bool {
        let Ok(millis) = content.trim().parse::<u64>() else {
            return false;
        };
        let recorded = UNIX_EPOCH + Duration::from_millis(millis);
        now.duration_since(recorded)
            .map(|elapsed| elapsed <= SKIP_MARKER_TTL)
            .unwrap_or(false)
    }

    fn env_override_enabled() -> bool {
        std::env::var(ALLOW_FAILED_PRE_MIGRATION_BACKUP_ENV)
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            })
            .unwrap_or(false)
    }

    /// Whether the next `SqliteDbState::open` should allow a failed
    /// pre-migration backup. Consumes the one-shot marker; the explicit
    /// environment override stays honored for the whole process.
    pub fn take_request() -> bool {
        if env_override_enabled() {
            return true;
        }
        let path = marker_path();
        let Ok(contents) = fs::read_to_string(&path) else {
            return false;
        };
        let _ = fs::remove_file(&path);
        is_fresh_marker(&contents, SystemTime::now())
    }

    #[cfg(test)]
    pub(super) fn write_marker_at(path: &std::path::Path, now: SystemTime) -> std::io::Result<()> {
        let millis = now
            .duration_since(UNIX_EPOCH)
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or(0);
        fs::write(path, millis.to_string())
    }

    #[cfg(test)]
    pub(super) fn marker_is_fresh(content: &str, now: SystemTime) -> bool {
        is_fresh_marker(content, now)
    }
}

#[cfg(feature = "desktop")]
fn write_skip_pre_migration_backup_marker() -> Result<std::path::PathBuf, String> {
    skip_marker::write_marker()
}

/// Whether the next `SqliteDbState::open` should allow a failed pre-migration
/// backup because the user explicitly requested it. Consumes the one-shot
/// marker written by [`continue_startup_without_pre_migration_backup`].
#[cfg(feature = "desktop")]
pub fn take_skip_pre_migration_backup_request() -> bool {
    skip_marker::take_request()
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn recovery_state_reports_structured_kind_and_keeps_message_accessor() {
        let recovery = StartupRecovery::new();
        assert!(recovery.info().is_none());

        recovery.set(StartupRecoveryInfo {
            kind: StartupRecoveryKind::PreMigrationBackupFailed,
            message: "backup failed".to_string(),
        });
        let info = recovery.info().expect("recovery info");
        assert_eq!(info.kind, StartupRecoveryKind::PreMigrationBackupFailed);
        assert_eq!(info.message, "backup failed");
    }

    #[test]
    fn recovery_kinds_serialize_to_snake_case_contract() {
        let schema = serde_json::to_value(StartupRecoveryInfo {
            kind: StartupRecoveryKind::SchemaTooNew,
            message: String::new(),
        })
        .expect("serialize schema recovery");
        assert_eq!(schema["kind"], "schema_too_new");
        let backup = serde_json::to_value(StartupRecoveryKind::PreMigrationBackupFailed)
            .expect("serialize backup recovery");
        assert_eq!(backup, "pre_migration_backup_failed");
    }

    #[test]
    fn skip_marker_expires_after_ttl_and_rejects_malformed_content() {
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let fresh = skip_marker::write_marker_at;
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let marker = temp_dir.path().join("marker");
        fresh(&marker, now).expect("write marker");
        let content = std::fs::read_to_string(&marker).expect("read marker");
        assert!(skip_marker::marker_is_fresh(&content, now + Duration::from_secs(30)));
        assert!(!skip_marker::marker_is_fresh(&content, now + Duration::from_secs(121)));
        assert!(!skip_marker::marker_is_fresh("not-a-number", now));
        assert!(!skip_marker::marker_is_fresh("", now));
    }
}
