use super::proxy_pool::{
    self, ProxyPoolSnapshot, ProxyProfile, ProxyTestResult, SaveProxyProfileInput,
};
use super::store;
use super::types::{
    AppSettings, BackupFileFilterPathOption, GatewayDashboardLayout, GatewayUsageRangeSelection,
    SessionDetailFilters,
};
#[cfg(feature = "desktop")]
use crate::auto_launch;
use crate::db::SqliteDbState;

/// Get settings from database using adapter layer for fault tolerance
#[ai_toolbox_rpc_macros::command]
pub async fn get_settings(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<AppSettings, String> {
    store::load_settings_from_sqlite_state(&sqlite_state)
}

/// Apply the UI zoom percentage to the desktop main window's webview.
///
/// Headless builds have no native window, so this is a no-op. The main window
/// may host embedded mini-browser child webviews, in which case
/// `get_webview_window("main")` returns `None`; looking the main webview up by
/// label keeps zoom working in that state.
pub(crate) fn apply_main_window_zoom(app: &crate::host::AppHandle, zoom: u32) {
    #[cfg(feature = "desktop")]
    {
        use crate::host::Manager;
        let normalized = super::types::normalize_ui_zoom(zoom);
        let scale_factor = normalized as f64 / 100.0;
        let Some(webview) = app.get_webview("main") else {
            return;
        };
        if let Err(error) = webview.set_zoom(scale_factor) {
            log::warn!(
                "Failed to apply UI zoom {}% to main window: {}",
                normalized,
                error
            );
        }
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = (app, zoom);
    }
}

/// Save settings to database using adapter layer.
///
/// `ui_zoom` is owned by the dedicated `set_ui_zoom` single-key patch. A full
/// save carries a settings-page snapshot that may predate a zoom change, so the
/// persisted `ui_zoom` is preserved instead of letting a stale snapshot revert
/// it and snap the live window back with a stale zoom value.
#[ai_toolbox_rpc_macros::command]
pub async fn save_settings(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    mut settings: AppSettings,
) -> Result<(), String> {
    let persisted_ui_zoom = store::load_settings_from_sqlite_state(&sqlite_state)?.ui_zoom;
    settings.ui_zoom = persisted_ui_zoom;
    store::save_settings_to_sqlite_state(&sqlite_state, &settings)?;
    apply_main_window_zoom(&app, persisted_ui_zoom);

    if let Err(err) = crate::host::refresh_tray_menu(&app).await {
        log::warn!("Failed to refresh tray after saving settings: {err}");
    }

    Ok(())
}

/// Persist the desktop UI zoom percentage (clamped to 80..=150), apply it to
/// the main window immediately and return the normalized value.
#[ai_toolbox_rpc_macros::command]
pub async fn set_ui_zoom(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    zoom: u32,
) -> Result<u32, String> {
    let normalized = store::save_ui_zoom_to_sqlite_state(&sqlite_state, zoom)?;
    apply_main_window_zoom(&app, normalized);
    Ok(normalized)
}

/// Load the persisted session-detail filter visibility. Returns `None` when no
/// record exists yet; the frontend falls back to "all visible".
#[ai_toolbox_rpc_macros::command]
pub async fn get_session_detail_filters(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<Option<SessionDetailFilters>, String> {
    store::get_session_detail_filters_from_sqlite_state(&sqlite_state)
}

/// Persist only the nested `session_detail_filters` key.
#[ai_toolbox_rpc_macros::command]
pub async fn save_session_detail_filters(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    filters: SessionDetailFilters,
) -> Result<(), String> {
    store::save_session_detail_filters_to_sqlite_state(&sqlite_state, &filters)
}

/// Read the gateway statistics page's persisted time range.
#[ai_toolbox_rpc_macros::command]
pub async fn get_gateway_usage_range(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<GatewayUsageRangeSelection, String> {
    Ok(store::load_settings_from_sqlite_state(&sqlite_state)?.gateway_usage_range)
}

/// Persist the gateway statistics page's time range and rebuild the tray menu
/// so the usage block immediately reflects the new window.
#[ai_toolbox_rpc_macros::command]
pub async fn save_gateway_usage_range(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    app: crate::host::AppHandle,
    range: GatewayUsageRangeSelection,
) -> Result<(), String> {
    store::save_gateway_usage_range_to_sqlite_state(&sqlite_state, &range)?;
    if let Err(err) = crate::host::refresh_tray_menu(&app).await {
        log::warn!("Failed to refresh tray after saving gateway usage range: {err}");
    }
    Ok(())
}

/// Read the persisted gateway dashboard canvas layout. Rows written before the
/// field existed read back as the default four-block layout.
#[ai_toolbox_rpc_macros::command]
pub async fn get_gateway_dashboard_layout(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<GatewayDashboardLayout, String> {
    Ok(store::load_settings_from_sqlite_state(&sqlite_state)?.gateway_dashboard_layout)
}

/// Validate, normalize and persist only the `gateway_dashboard_layout` key.
/// Returns the normalized layout so the caller can mirror clamped values.
#[ai_toolbox_rpc_macros::command]
pub async fn save_gateway_dashboard_layout(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    layout: GatewayDashboardLayout,
) -> Result<GatewayDashboardLayout, String> {
    store::save_gateway_dashboard_layout_to_sqlite_state(&sqlite_state, &layout)
}

/// Replace the persisted layout with the default four-block layout and return
/// the default layout.
#[ai_toolbox_rpc_macros::command]
pub async fn reset_gateway_dashboard_layout(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<GatewayDashboardLayout, String> {
    store::reset_gateway_dashboard_layout_to_sqlite_state(&sqlite_state)
}

/// Read the provider list UI state: per-module sort modes + last-used map.
#[ai_toolbox_rpc_macros::command]
pub async fn get_provider_list_state(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<super::types::ProviderListState, String> {
    super::provider_list_state::get_provider_list_state(&sqlite_state)
}

/// Persist one module's provider list sort mode.
#[ai_toolbox_rpc_macros::command]
pub async fn save_provider_sort_mode(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    module: String,
    mode: String,
) -> Result<(), String> {
    super::provider_list_state::save_provider_sort_mode_in_sqlite_state(
        &sqlite_state,
        &module,
        &mode,
    )
}

/// Persist one module's provider list layout (`list` / `card`).
#[ai_toolbox_rpc_macros::command]
pub async fn save_provider_view_mode(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    module: String,
    mode: String,
) -> Result<(), String> {
    super::provider_list_state::save_provider_view_mode_in_sqlite_state(
        &sqlite_state,
        &module,
        &mode,
    )
}

/// Record that a provider was just applied/selected. Frontend fallback for
/// module paths where only the frontend knows the provider id (e.g. "set as
/// default model" actions in file-based tabs); DB-backed apply flows record
/// directly inside their backend apply functions.
#[ai_toolbox_rpc_macros::command]
pub async fn record_provider_last_used(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    module: String,
    provider_id: String,
) -> Result<(), String> {
    super::provider_list_state::record_provider_last_used_in_sqlite_state(
        &sqlite_state,
        &module,
        &provider_id,
    )
}

/// Normalize a backup custom entry path for portable storage and display.
#[ai_toolbox_rpc_macros::command]
pub fn normalize_backup_custom_entry_path(path: String) -> String {
    crate::settings::backup::utils::normalize_backup_storage_path(&path)
}

/// Probe a manual CLI path's version (live) without persisting anything.
/// Used by the "More Options" modal to display the version of a saved path and
/// to validate a newly entered path before saving.
#[ai_toolbox_rpc_macros::command]
pub async fn probe_manual_cli_version(path: String) -> Result<String, String> {
    crate::coding::cli_resolver::probe_cli_version(&path).await
}

/// Auto-detect the current local CLI path for a command name and return it so
/// the "More Options" input can be pre-filled. Does not persist anything.
#[ai_toolbox_rpc_macros::command]
pub async fn detect_manual_cli_path(command_name: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        let program = crate::coding::cli_resolver::resolve_local_cli_by_command_name(&command_name)
            .ok_or_else(|| {
                format!("未检测到 `{command_name}` CLI，请确认已安装或手动选择路径。")
            })?;
        Ok(program.path.to_string_lossy().to_string())
    })
    .await
    .map_err(|error| format!("CLI 路径探测任务失败: {error}"))?
}

/// Persist a manual CLI path for a given command name (e.g. `opencode`, `pi`,
/// `claude`, `grok`). Validates the path by probing `--version` first; only a
/// usable CLI is saved. Returns the probed version.
#[ai_toolbox_rpc_macros::command]
pub async fn set_manual_cli_path(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    command_name: String,
    path: String,
) -> Result<String, String> {
    let trimmed = path.trim().to_string();
    let version = if trimmed.is_empty() {
        String::new()
    } else {
        crate::coding::cli_resolver::validate_manual_cli_path(&trimmed).await?
    };

    let mut settings = store::load_settings_from_sqlite_state(&sqlite_state)?;
    if trimmed.is_empty() {
        settings.cli_manual_paths.remove(&command_name);
    } else {
        settings.cli_manual_paths.insert(command_name, trimmed);
    }
    store::save_settings_to_sqlite_state(&sqlite_state, &settings)?;

    Ok(version)
}

/// List backup file paths that can currently be excluded by tool.
#[ai_toolbox_rpc_macros::command]
pub async fn list_backup_file_filter_path_options(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<Vec<BackupFileFilterPathOption>, String> {
    crate::settings::backup::utils::list_backup_file_filter_path_options(&sqlite_state).await
}

/// Set auto launch on startup
#[ai_toolbox_rpc_macros::command]
pub fn set_auto_launch(enabled: bool) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        if enabled {
            auto_launch::enable_auto_launch()
                .map_err(|e| format!("Failed to enable auto launch: {}", e))
        } else {
            auto_launch::disable_auto_launch()
                .map_err(|e| format!("Failed to disable auto launch: {}", e))
        }
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = enabled;
        Err("unsupported_in_headless: auto launch is not available in headless mode".to_string())
    }
}

/// Get auto launch status
#[ai_toolbox_rpc_macros::command]
pub fn get_auto_launch_status() -> Result<bool, String> {
    #[cfg(feature = "desktop")]
    {
        auto_launch::is_auto_launch_enabled()
            .map_err(|e| format!("Failed to check auto launch status: {}", e))
    }
    #[cfg(not(feature = "desktop"))]
    {
        Ok(false)
    }
}

/// Keep the computer awake (prevent idle sleep). Off = restore normal behavior.
#[ai_toolbox_rpc_macros::command]
pub async fn set_keep_awake(enabled: bool) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        crate::keep_awake::set_keep_awake(enabled)
            .await
            .map_err(|error| error.to_string())
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = enabled;
        Err("unsupported_in_headless: keep awake is not available in headless mode".to_string())
    }
}

/// Restart the application
#[ai_toolbox_rpc_macros::command]
pub fn restart_app(_app: crate::host::AppHandle) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        // Get the current executable path
        let current_exe = std::env::current_exe()
            .map_err(|e| format!("Failed to get current executable: {}", e))?;

        // Spawn a new instance and exit the current one
        #[cfg(target_os = "windows")]
        {
            use std::process::Command;
            // Use cmd /c start to spawn a new process and return immediately
            Command::new("cmd")
                .args(&["/c", "start", "", current_exe.to_string_lossy().as_ref()])
                .spawn()
                .map_err(|e| format!("Failed to spawn new process: {}", e))?;
        }

        #[cfg(target_os = "macos")]
        {
            use std::process::Command;
            // On macOS, we need to open the .app bundle, not the binary directly.
            let app_bundle = current_exe
                .parent() // Contents/MacOS
                .and_then(|p| p.parent()) // Contents
                .and_then(|p| p.parent()); // App.app

            match app_bundle {
                Some(bundle_path) if bundle_path.extension().map_or(false, |ext| ext == "app") => {
                    Command::new("open")
                        .arg("-n") // Open a new instance
                        .arg(bundle_path)
                        .spawn()
                        .map_err(|e| format!("Failed to spawn new process: {}", e))?;
                }
                _ => {
                    Command::new(&current_exe)
                        .spawn()
                        .map_err(|e| format!("Failed to spawn new process: {}", e))?;
                }
            }
        }

        #[cfg(target_os = "linux")]
        {
            use std::process::Command;
            let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
            let launch_target = if crate::is_appimage_runtime() {
                crate::appimage_reexec_target()?
            } else {
                current_exe
            };
            let mut restart = Command::new(launch_target);
            restart.args(args).env("AI_TOOLBOX_RESTART_WAIT_LOCK", "1");
            crate::linux_webview::configure_restart_environment(&mut restart);
            tauri_plugin_single_instance::destroy(&_app);
            restart
                .spawn()
                .map_err(|e| format!("Failed to spawn new process: {}", e))?;
        }

        // Exit the current instance
        std::process::exit(0);
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = _app;
        Err("unsupported_in_headless: restarting the process is not available in headless mode"
            .to_string())
    }
}
/// Test proxy connection
#[ai_toolbox_rpc_macros::command]
pub async fn test_proxy_connection(proxy_url: String) -> Result<(), String> {
    crate::http_client::test_proxy(&proxy_url).await
}

/// List every named proxy profile plus the effective connectivity test URL.
#[ai_toolbox_rpc_macros::command]
pub async fn list_proxy_profiles(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
) -> Result<ProxyPoolSnapshot, String> {
    proxy_pool::list_proxy_profiles(&sqlite_state)
}

/// Create or update one named proxy profile.
#[ai_toolbox_rpc_macros::command]
pub async fn save_proxy_profile(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    input: SaveProxyProfileInput,
) -> Result<ProxyProfile, String> {
    proxy_pool::save_proxy_profile(&sqlite_state, input)
}

/// Delete one named proxy profile and return the remaining pool snapshot.
#[ai_toolbox_rpc_macros::command]
pub async fn delete_proxy_profile(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    id: String,
) -> Result<ProxyPoolSnapshot, String> {
    proxy_pool::delete_proxy_profile(&sqlite_state, &id)
}

/// Enable or disable one named proxy profile. When `enabled` is omitted the
/// current enabled state is flipped.
#[ai_toolbox_rpc_macros::command]
pub async fn toggle_proxy_profile(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    id: String,
    enabled: Option<bool>,
) -> Result<ProxyProfile, String> {
    let next_enabled = match enabled {
        Some(value) => value,
        None => {
            let current = proxy_pool::find_proxy_profile_by_id(&sqlite_state, &id)?
                .ok_or_else(|| format!("Proxy profile '{}' was not found", id.trim()))?;
            !current.enabled
        }
    };
    proxy_pool::toggle_proxy_profile(&sqlite_state, &id, next_enabled)
}

/// Run a connectivity test for one stored proxy profile and persist the result.
#[ai_toolbox_rpc_macros::command]
pub async fn test_proxy_profile(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    id: String,
    test_url: Option<String>,
) -> Result<ProxyProfile, String> {
    let profile = proxy_pool::find_proxy_profile_by_id(&sqlite_state, &id)?
        .ok_or_else(|| format!("Proxy profile '{}' was not found", id.trim()))?;
    let target_url = match test_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        Some(url) => url.to_string(),
        None => proxy_pool::proxy_test_url(&sqlite_state)?,
    };
    let result =
        crate::http_client::test_proxy_url_with_target(&profile.to_url(), &target_url).await;
    proxy_pool::record_proxy_profile_test_result(&sqlite_state, &id, result)
}

/// Test an unsaved proxy draft without persisting it.
#[ai_toolbox_rpc_macros::command]
pub async fn test_proxy_draft(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    input: SaveProxyProfileInput,
    test_url: Option<String>,
) -> Result<ProxyTestResult, String> {
    let profile = proxy_pool::draft_profile_from_input(&input)?;
    let target_url = match test_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        Some(url) => url.to_string(),
        None => proxy_pool::proxy_test_url(&sqlite_state)?,
    };
    Ok(
        crate::http_client::test_proxy_url_with_target(&profile.to_url(), &target_url).await,
    )
}

/// Persist the connectivity test target URL used by proxy profile tests.
#[ai_toolbox_rpc_macros::command]
pub async fn save_proxy_test_url(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    test_url: String,
) -> Result<String, String> {
    proxy_pool::save_proxy_test_url(&sqlite_state, &test_url)
}

/// List every channel / account / global setting that references a proxy
/// profile.
#[ai_toolbox_rpc_macros::command]
pub async fn get_proxy_profile_references(
    sqlite_state: crate::host::State<'_, SqliteDbState>,
    id: String,
) -> Result<Vec<String>, String> {
    proxy_pool::get_proxy_profile_references(&sqlite_state, &id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_proxy_connection_surfaces_backend_error_message() {
        let error = test_proxy_connection(String::new())
            .await
            .expect_err("empty proxy URL must fail");
        assert_eq!(error, "Proxy URL is empty");
    }

    #[tokio::test]
    async fn test_proxy_connection_invalid_url_error_redacts_credentials() {
        let error = test_proxy_connection(
            "http://user:secretpass@127.0.0.1:invalid".to_string(),
        )
        .await
        .expect_err("invalid proxy URL must fail");
        assert!(error.contains("Invalid proxy URL"), "{error}");
        assert!(!error.contains("secretpass"), "{error}");
    }
}
