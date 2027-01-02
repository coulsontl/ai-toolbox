#[cfg(feature = "desktop")]
#[allow(unused_imports)]
use tauri::{Emitter, Listener, Manager};

#[cfg(feature = "desktop")]
use std::fs;
#[cfg(feature = "desktop")]
use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(feature = "desktop")]
use std::sync::atomic::Ordering;
#[cfg(feature = "desktop")]
use std::time::Duration;

#[cfg(all(test, feature = "desktop", target_os = "windows"))]
#[link(name = "resource", kind = "static")]
extern "C" {}

#[cfg(feature = "desktop")]
use log::{error, info, warn};
#[cfg(feature = "desktop")]
use simplelog::{
    ColorChoice, CombinedLogger, ConfigBuilder, LevelFilter, TermLogger, TerminalMode, WriteLogger,
};

#[cfg(all(feature = "desktop", target_os = "linux"))]
use std::sync::Arc;
#[cfg(all(feature = "desktop", target_os = "linux"))]
use std::sync::Mutex as StdMutex;

// Module declarations
pub mod app_paths;
#[cfg(feature = "desktop")]
pub mod auto_launch;
#[cfg(feature = "desktop")]
pub mod clipboard;
pub mod coding;
pub mod control_api;
pub mod db;
pub mod host;
pub mod http_client;
#[cfg(feature = "desktop")]
pub mod keep_awake;
#[cfg(feature = "desktop")]
pub mod lightweight;
#[cfg(feature = "desktop")]
pub mod linux_webview;
#[cfg(feature = "desktop")]
pub mod mini_browser;
pub mod plugins;
pub mod proxy_bridge;
#[cfg(feature = "headless")]
pub mod rpc;
pub mod settings;
#[cfg(feature = "desktop")]
pub mod single_instance;
pub mod startup_recovery;
#[cfg(feature = "desktop")]
pub mod tray;
#[cfg(feature = "desktop")]
mod tray_usage;
#[cfg(feature = "desktop")]
pub mod update;
mod update_mirror;
#[cfg(all(feature = "desktop", target_os = "windows"))]
mod windows_launch_guard;

// Re-export SqliteDbState for use in other modules
pub use db::SqliteDbState;
pub(crate) static APP_EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "desktop")]
const DEFAULT_APP_WINDOW_TITLE: &str = "AI Toolbox";
#[cfg(feature = "desktop")]
const APP_WINDOW_TITLE_ENV: &str = "AI_TOOLBOX_WINDOW_TITLE";

#[cfg(feature = "desktop")]
const DEFAULT_WINDOW_WIDTH: f64 = 1200.0;
#[cfg(feature = "desktop")]
const DEFAULT_WINDOW_HEIGHT: f64 = 800.0;
#[cfg(feature = "desktop")]
/// Conservative allowance for the native title bar and window border in logical
/// pixels. `work_area` describes the decorated window, while `inner_size`
/// excludes them.
const WINDOW_CHROME_WIDTH: f64 = 16.0;
#[cfg(feature = "desktop")]
const WINDOW_CHROME_HEIGHT: f64 = 48.0;

#[cfg(feature = "desktop")]
/// Persisted window-state flags.
///
/// `VISIBLE` is deliberately excluded: the plugin's restore path calls
/// `show()`/`set_focus()` whenever that flag is enabled, which would bypass the
/// `start_minimized` / `start_lightweight` startup paths and the deferred
/// `show()` after database initialization.
pub(crate) const WINDOW_STATE_FLAGS: tauri_plugin_window_state::StateFlags =
    tauri_plugin_window_state::StateFlags::POSITION
        .union(tauri_plugin_window_state::StateFlags::SIZE)
        .union(tauri_plugin_window_state::StateFlags::MAXIMIZED);

#[cfg(feature = "desktop")]
fn configured_window_title(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_APP_WINDOW_TITLE)
        .to_string()
}

#[cfg(feature = "desktop")]
fn app_window_title() -> String {
    configured_window_title(std::env::var(APP_WINDOW_TITLE_ENV).ok().as_deref())
}

#[cfg(all(test, feature = "desktop"))]
mod app_identity_tests {
    use super::*;

    #[test]
    fn window_title_defaults_to_ai_toolbox() {
        assert_eq!(configured_window_title(None), "AI Toolbox");
        assert_eq!(configured_window_title(Some("")), "AI Toolbox");
        assert_eq!(configured_window_title(Some("   ")), "AI Toolbox");
    }

    #[test]
    fn window_title_accepts_an_isolated_test_brand() {
        assert_eq!(
            configured_window_title(Some("  AI Router Test  ")),
            "AI Router Test"
        );
    }
}

#[cfg(all(test, feature = "desktop"))]
mod window_geometry_tests {
    use super::*;

    #[test]
    fn default_window_size_is_clamped_to_the_work_area() {
        assert_eq!(default_window_size(None), (1200.0, 800.0));
        assert_eq!(default_window_size(Some((1920.0, 1040.0))), (1200.0, 800.0));
        // The work area must also host the title bar and border, so a 1100×700
        // work area yields a smaller inner size instead of an overflowing outer
        // size.
        assert_eq!(default_window_size(Some((1100.0, 700.0))), (1084.0, 652.0));
    }

    #[test]
    fn first_window_is_centered_inside_the_work_area() {
        assert_eq!(
            centered_in_work_area((0.0, 0.0), (1920.0, 1040.0), (1200.0, 800.0)),
            (360.0, 120.0)
        );
        // A secondary monitor's work area keeps its own origin.
        assert_eq!(
            centered_in_work_area((1920.0, 0.0), (1920.0, 1040.0), (1200.0, 800.0)),
            (2280.0, 120.0)
        );
    }

    #[test]
    fn window_state_never_restores_visibility() {
        use tauri_plugin_window_state::StateFlags;

        assert!(WINDOW_STATE_FLAGS.contains(StateFlags::POSITION));
        assert!(WINDOW_STATE_FLAGS.contains(StateFlags::SIZE));
        assert!(WINDOW_STATE_FLAGS.contains(StateFlags::MAXIMIZED));
        assert!(!WINDOW_STATE_FLAGS.contains(StateFlags::VISIBLE));
    }
}

/// The app's own window.
///
/// Deliberately `Window` and not `WebviewWindow`: once the mini browser is
/// embedded, `main` hosts child webviews, and `Manager::get_webview_window`
/// returns `None` for any window that is not a single-webview window
/// (`Window::is_webview_window()`). Callers that only need window-level
/// behaviour (show / hide / focus / size / position) must use this helper.
#[cfg(feature = "desktop")]
pub(crate) fn main_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Option<tauri::Window<R>> {
    app.get_window("main")
}

/// Default first-launch window size, reduced when the primary monitor's work
/// area (which excludes the taskbar) is smaller than the default. Logical units,
/// matching `inner_size`. The work area is reserved for the decorated window,
/// so the chrome allowance is subtracted before slicing the inner size; the
/// persisted-state path bypasses this and restores the exact saved size.
#[cfg(feature = "desktop")]
fn default_window_size(work_area_size: Option<(f64, f64)>) -> (f64, f64) {
    match work_area_size {
        Some((available_width, available_height)) => (
            DEFAULT_WINDOW_WIDTH.min((available_width - WINDOW_CHROME_WIDTH).max(0.0)),
            DEFAULT_WINDOW_HEIGHT.min((available_height - WINDOW_CHROME_HEIGHT).max(0.0)),
        ),
        None => (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT),
    }
}

/// Center the window inside the work area instead of the full monitor rect, so
/// the taskbar cannot cover its bottom edge on first launch.
#[cfg(feature = "desktop")]
fn centered_in_work_area(
    work_area_origin: (f64, f64),
    work_area_size: (f64, f64),
    window_size: (f64, f64),
) -> (f64, f64) {
    (
        work_area_origin.0 + (work_area_size.0 - window_size.0) / 2.0,
        work_area_origin.1 + (work_area_size.1 - window_size.1) / 2.0,
    )
}

/// Primary monitor work area in logical units as `(origin, size)`.
///
/// Returns `None` when no monitor information is available; callers then fall
/// back to Tauri's own `center()`.
#[cfg(feature = "desktop")]
fn primary_monitor_work_area<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Option<((f64, f64), (f64, f64))> {
    let monitor = app.primary_monitor().ok().flatten()?;
    let scale_factor = monitor.scale_factor();
    let scale_factor = if scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let work_area = monitor.work_area();
    Some((
        (
            work_area.position.x as f64 / scale_factor,
            work_area.position.y as f64 / scale_factor,
        ),
        (
            work_area.size.width as f64 / scale_factor,
            work_area.size.height as f64 / scale_factor,
        ),
    ))
}

/// Create the main window. Shared by startup and lightweight-mode rebuild so
/// both paths produce the same window. `geometry` (logical units) restores the
/// pre-destroy window placement; `None` centers a default-sized window inside
/// the primary monitor's work area. `ui_zoom` is the persisted zoom percentage,
/// applied before the window is shown.
#[cfg(feature = "desktop")]
pub(crate) fn build_main_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    geometry: Option<lightweight::WindowGeometry>,
    ui_zoom: u32,
) -> tauri::Result<tauri::WebviewWindow<R>> {
    use tauri::{WebviewUrl, WebviewWindowBuilder};

    let work_area = primary_monitor_work_area(app);
    let (width, height) = geometry
        .map(|g| (g.width, g.height))
        .unwrap_or_else(|| default_window_size(work_area.map(|(_, size)| size)));

    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
        .title(app_window_title())
        .inner_size(width, height)
        .min_inner_size(800.0, 600.0)
        .visible(false)
        // Without this, WebKitGTK/WebView2 deny navigator.clipboard to the page and
        // Monaco's Ctrl+V paste silently fails on Linux/Windows (issue #341). macOS
        // always allows clipboard access.
        .enable_clipboard_access();

    // Keep the native WebView profile with custom app data too. Leaving this
    // unset without an override preserves Tauri's original platform defaults.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    if app_paths::get_override_info().is_custom {
        builder = builder.data_directory(app_paths::resolved_data_dir().join("webview"));
    }

    builder = match geometry {
        Some(g) => builder.position(g.x, g.y).maximized(g.maximized),
        None => match work_area {
            Some((origin, size)) => {
                let (x, y) = centered_in_work_area(origin, size, (width, height));
                builder.position(x, y)
            }
            None => builder.center(),
        },
    };

    #[cfg(target_os = "macos")]
    {
        use tauri::TitleBarStyle;
        builder = builder
            .title_bar_style(TitleBarStyle::Overlay)
            .hidden_title(true);
    }

    let window = builder.build()?;
    let normalized_zoom = settings::normalize_ui_zoom(ui_zoom);
    if let Err(error) = window.set_zoom(normalized_zoom as f64 / 100.0) {
        warn!(
            "Failed to apply UI zoom {}% to main window: {}",
            normalized_zoom, error
        );
    }
    Ok(window)
}

#[cfg(feature = "desktop")]
/// Set window background color (affects macOS titlebar color)
#[tauri::command]
fn set_window_background_color(window: tauri::Window, r: u8, g: u8, b: u8) -> Result<(), String> {
    use tauri::window::Color;
    window
        .set_background_color(Some(Color(r, g, b, 255)))
        .map_err(|e| format!("Failed to set background color: {}", e))
}

#[cfg(feature = "desktop")]
/// Open a folder in the system file manager
/// If the path is a file, opens the parent directory
/// Creates the directory if it doesn't exist
#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let path = Path::new(&path);

    // Determine the folder to open
    let folder = if path.is_file() {
        path.parent()
            .ok_or_else(|| "Cannot get parent directory".to_string())?
    } else {
        path
    };

    // Create directory if it doesn't exist
    if !folder.exists() {
        fs::create_dir_all(folder).map_err(|e| format!("Failed to create directory: {}", e))?;
    }

    open_folder_in_file_manager(folder)
}

#[cfg(feature = "desktop")]
/// Open an existing folder in the system file manager.
/// If the path is a file, opens the parent directory.
#[tauri::command]
fn open_existing_folder(path: String) -> Result<(), String> {
    let path = Path::new(&path);
    let folder = if path.is_file() {
        path.parent()
            .ok_or_else(|| "Cannot get parent directory".to_string())?
    } else if path.is_dir() {
        path
    } else {
        return Err(format!("Path does not exist: {}", path.display()));
    };

    open_folder_in_file_manager(folder)
}

#[cfg(feature = "desktop")]
fn open_folder_in_file_manager(folder: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(folder)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(folder)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    {
        std::process::Command::new("xdg-open")
            .arg(folder)
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }

    Ok(())
}

#[cfg(feature = "desktop")]
/// 初始化日志系统
/// debug 模式下日志输出到控制台，release 模式下写入文件
fn init_logging() -> Option<std::path::PathBuf> {
    if cfg!(debug_assertions) {
        // 开发模式：日志输出到控制台
        // 只输出本 crate 的 Debug 日志，第三方库只输出 Warn 以上
        let config = ConfigBuilder::new()
            .set_max_level(LevelFilter::Warn)
            .add_filter_allow_str("ai_toolbox")
            .build();
        if TermLogger::init(
            LevelFilter::Debug,
            config,
            TerminalMode::Mixed,
            ColorChoice::Auto,
        )
        .is_err()
        {
            eprintln!("日志系统初始化失败");
        }
        return None;
    }

    // 正式版本：日志写入文件
    let log_dir = app_paths::resolved_data_dir().join("logs");

    if let Err(e) = fs::create_dir_all(&log_dir) {
        eprintln!("无法创建日志目录: {}", e);
        return None;
    }

    let date = chrono::Local::now().format("%Y%m%d");
    let log_file = log_dir.join(format!("ai-toolbox_{}.log", date));

    let file = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file)
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("无法打开日志文件: {}", e);
            return None;
        }
    };

    // `add_filter_allow_str` keeps only records whose target starts with one of
    // the listed prefixes. `tauri_plugin_updater` is allowed on purpose: the
    // updater is the one subsystem users can only diagnose through logs, and its
    // install failures (invalid payload, temp-dir/mount-point mismatch, elevation
    // refused) are otherwise unreachable — the UI has no room for them.
    let file_config = ConfigBuilder::new()
        .set_max_level(LevelFilter::Warn)
        .add_filter_allow_str("ai_toolbox")
        .add_filter_allow_str("tauri_plugin_updater")
        .build();

    if CombinedLogger::init(vec![WriteLogger::new(LevelFilter::Info, file_config, file)]).is_err() {
        eprintln!("日志系统初始化失败");
        return None;
    }

    // 清理旧日志文件（保留最近 7 天）
    if let Ok(entries) = fs::read_dir(&log_dir) {
        let mut log_files: Vec<_> = entries
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.path()
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with("ai-toolbox_"))
                    .unwrap_or(false)
            })
            .collect();

        log_files.sort_by_key(|e| std::cmp::Reverse(e.path()));

        for old_log in log_files.into_iter().skip(7) {
            let _ = fs::remove_file(old_log.path());
        }
    }

    Some(log_file)
}

#[cfg(feature = "desktop")]
/// 设置 panic hook，将 panic 信息写入日志
fn setup_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        // 记录 panic 信息到日志
        let msg = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic".to_string()
        };

        let location = panic_info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown location".to_string());

        error!("PANIC 发生: {} at {}", msg, location);

        // 尝试将错误写入单独的崩溃日志文件
        let log_dir = app_paths::resolved_data_dir().join("logs");
        {
            let crash_file = log_dir.join("CRASH.log");
            let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let crash_msg = format!("[{}] PANIC: {} at {}\n", timestamp, msg, location);
            let _ = std::fs::write(&crash_file, crash_msg);
        }

        // 调用默认 hook
        default_hook(panic_info);
    }));
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn set_env_if_missing(key: &str, value: &str) -> bool {
    if std::env::var_os(key).is_some() {
        return false;
    }
    std::env::set_var(key, value);
    linux_webview::record_injected_environment(key, value);
    true
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn is_wayland_session() -> bool {
    let session_type = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    if session_type.eq_ignore_ascii_case("wayland") {
        return true;
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn is_appimage_runtime() -> bool {
    std::env::var_os("APPIMAGE").is_some() || std::env::var_os("APPDIR").is_some()
}

/// Detect whether the process is running inside a WSL2 distribution (WSLg).
///
/// WSLg exposes a Wayland compositor (Weston) and an XWayland server, but the
/// Wayland path lacks the text-input-v3 protocol that GTK/WebKitGTK rely on for
/// IME input, so Chinese input methods (fcitx5/ibus) cannot deliver candidates
/// to the webview. The XWayland path (`GDK_BACKEND=x11`, workaround level 4)
/// does support IME, and also sidesteps the Mesa/Zink GPU failures that are
/// typical under WSLg (issue #341).
#[cfg(all(feature = "desktop", target_os = "linux"))]
fn is_wsl_runtime() -> bool {
    // WSL2 sets WSL_DISTRO_NAME / WSL_INTEROP / ROOTFS in the environment.
    if std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::env::var_os("WSL_INTEROP").is_some()
        || std::env::var_os("ROOTFS").is_some()
    {
        return true;
    }
    // Fallback: /proc/version mentions Microsoft on WSL.
    std::fs::read_to_string("/proc/version")
        .map(|c| c.to_lowercase().contains("microsoft"))
        .unwrap_or(false)
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
const APPIMAGE_WAYLAND_PRELOAD_APPLIED_ENV: &str = "AI_TOOLBOX_APPIMAGE_WAYLAND_PRELOAD_APPLIED";

#[cfg(all(feature = "desktop", target_os = "linux"))]
const SYSTEM_WAYLAND_CLIENT_LIBRARY_PATHS: &[&str] = &[
    "/usr/lib64/libwayland-client.so.0",
    "/usr/lib/libwayland-client.so.0",
    "/usr/lib/x86_64-linux-gnu/libwayland-client.so.0",
    "/usr/lib/aarch64-linux-gnu/libwayland-client.so.0",
    "/lib64/libwayland-client.so.0",
    "/lib/x86_64-linux-gnu/libwayland-client.so.0",
    "/lib/aarch64-linux-gnu/libwayland-client.so.0",
];

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn env_var_has_value(key: &str) -> bool {
    std::env::var_os(key)
        .map(|value| !value.as_os_str().is_empty())
        .unwrap_or(false)
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn should_reexec_for_appimage_wayland_preload(
    workaround_disabled: bool,
    is_appimage: bool,
    is_wayland: bool,
    preload_already_applied: bool,
    ld_preload_is_set: bool,
    system_library_found: bool,
) -> bool {
    !workaround_disabled
        && is_appimage
        && is_wayland
        && !preload_already_applied
        && !ld_preload_is_set
        && system_library_found
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn find_system_wayland_client_library() -> Option<std::path::PathBuf> {
    SYSTEM_WAYLAND_CLIENT_LIBRARY_PATHS
        .iter()
        .map(std::path::PathBuf::from)
        .find(|path| path.is_file())
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn appimage_reexec_target() -> Result<std::path::PathBuf, String> {
    if let Some(appimage_path) = std::env::var_os("APPIMAGE") {
        if !appimage_path.as_os_str().is_empty() {
            let path = std::path::PathBuf::from(appimage_path);
            if path.is_file() {
                return Ok(path);
            }
            warn!(
                "APPIMAGE points to a missing file ({}); falling back to current executable",
                path.display()
            );
        }
    }

    std::env::current_exe()
        .map_err(|error| format!("Failed to resolve current executable: {error}"))
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn maybe_reexec_appimage_with_system_wayland_client() {
    let workaround_disabled =
        std::env::var_os("AI_TOOLBOX_DISABLE_WAYLAND_WEBVIEW_WORKAROUND").is_some();
    let is_appimage = is_appimage_runtime();
    let is_wayland = is_wayland_session();
    let preload_already_applied = std::env::var_os(APPIMAGE_WAYLAND_PRELOAD_APPLIED_ENV).is_some();
    let ld_preload_is_set = env_var_has_value("LD_PRELOAD");
    let system_library = if !workaround_disabled
        && is_appimage
        && is_wayland
        && !preload_already_applied
        && !ld_preload_is_set
    {
        find_system_wayland_client_library()
    } else {
        None
    };

    if !should_reexec_for_appimage_wayland_preload(
        workaround_disabled,
        is_appimage,
        is_wayland,
        preload_already_applied,
        ld_preload_is_set,
        system_library.is_some(),
    ) {
        if !workaround_disabled
            && is_appimage
            && is_wayland
            && !preload_already_applied
            && !ld_preload_is_set
        {
            warn!(
                "Detected AppImage on Wayland but no system libwayland-client.so.0 was found; continuing with WebKitGTK fallback levels"
            );
        }
        return;
    }

    let Some(system_library) = system_library else {
        return;
    };
    let launch_target = match appimage_reexec_target() {
        Ok(path) => path,
        Err(error) => {
            error!(
                "Failed to prepare AppImage Wayland LD_PRELOAD re-exec: {}; continuing with WebKitGTK fallback levels",
                error
            );
            return;
        }
    };
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

    info!(
        "Detected AppImage on Wayland; re-executing with system libwayland-client ({})",
        system_library.display()
    );

    match std::process::Command::new(&launch_target)
        .args(args)
        .env("LD_PRELOAD", &system_library)
        .env(APPIMAGE_WAYLAND_PRELOAD_APPLIED_ENV, "1")
        .spawn()
    {
        Ok(_) => {
            std::process::exit(0);
        }
        Err(error) => {
            error!(
                "Failed to re-exec AppImage with system libwayland-client ({}): {}; continuing with WebKitGTK fallback levels",
                launch_target.display(),
                error
            );
        }
    }
}

#[cfg(all(feature = "desktop", any(target_os = "linux", test)))]
const WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL: u8 = 4;

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn wayland_webview_workaround_level_path() -> Option<std::path::PathBuf> {
    let base_dir = app_paths::resolved_data_dir();
    Some(
        base_dir
            .join("runtime")
            .join("wayland_webview_workaround_level"),
    )
}

/// Persisted WebKitGTK workaround level, bound to the app version that wrote it.
/// A record written by a different app version is ignored so each release starts
/// from the default level: a downgrade forced by an old WebKitGTK regression must
/// not permanently pin newer releases (and newer system WebKitGTK builds) to a
/// slower rendering path (issue #301).
#[cfg(all(feature = "desktop", any(target_os = "linux", test)))]
#[derive(serde::Serialize, serde::Deserialize)]
struct WaylandWorkaroundLevelRecord {
    level: u8,
    app_version: String,
    #[serde(default)]
    rendering_mode: linux_webview::RenderingMode,
}

// Pure helpers are compiled under `test` on every platform so the version-reset
// semantics can be unit-tested on Windows dev machines; Linux-only callers use
// them through the normal `target_os = "linux"` cfg.
#[cfg(all(feature = "desktop", any(target_os = "linux", test)))]
fn parse_wayland_workaround_level_record_for_mode(
    raw: &str,
    current_app_version: &str,
    mode: linux_webview::RenderingMode,
) -> u8 {
    let Ok(record) = serde_json::from_str::<WaylandWorkaroundLevelRecord>(raw) else {
        // Legacy plain-number format or corrupt content: reset to default.
        return 0;
    };
    if record.app_version != current_app_version || record.rendering_mode != mode {
        return 0;
    }
    record.level.min(WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL)
}

#[cfg(all(feature = "desktop", any(target_os = "linux", test)))]
fn render_wayland_workaround_level_record_for_mode(
    level: u8,
    app_version: &str,
    mode: linux_webview::RenderingMode,
) -> String {
    serde_json::to_string(&WaylandWorkaroundLevelRecord {
        level: level.min(WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL),
        app_version: app_version.to_string(),
        rendering_mode: mode,
    })
    .unwrap_or_else(|_| level.min(WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL).to_string())
}

#[cfg(all(test, feature = "desktop"))]
fn parse_wayland_workaround_level_record(raw: &str, version: &str) -> u8 {
    parse_wayland_workaround_level_record_for_mode(
        raw,
        version,
        linux_webview::RenderingMode::Compatible,
    )
}

#[cfg(all(test, feature = "desktop"))]
fn render_wayland_workaround_level_record(level: u8, version: &str) -> String {
    render_wayland_workaround_level_record_for_mode(
        level,
        version,
        linux_webview::RenderingMode::Compatible,
    )
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn read_wayland_webview_workaround_level(mode: linux_webview::RenderingMode) -> u8 {
    let Some(path) = wayland_webview_workaround_level_path() else {
        return 0;
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return 0;
    };
    parse_wayland_workaround_level_record_for_mode(&raw, env!("CARGO_PKG_VERSION"), mode)
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn write_wayland_webview_workaround_level(level: u8) {
    let Some(path) = wayland_webview_workaround_level_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        &path,
        render_wayland_workaround_level_record_for_mode(
            level,
            env!("CARGO_PKG_VERSION"),
            linux_webview::active_mode(),
        ),
    );
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn try_acquire_single_instance_lock_with_optional_retry(
) -> Result<single_instance::SingleInstanceLock, String> {
    if std::env::var_os("AI_TOOLBOX_RESTART_WAIT_LOCK").is_none() {
        return single_instance::try_acquire_lock();
    }

    let mut last_err: Option<String> = None;
    for _ in 0..20 {
        match single_instance::try_acquire_lock() {
            Ok(lock) => return Ok(lock),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| "Failed to acquire single instance lock".to_string()))
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn setup_linux_wayland_egl_failure_monitor(
    egl_failure_flag: Arc<std::sync::atomic::AtomicBool>,
) -> Arc<std::sync::atomic::AtomicBool> {
    use std::io::{Read, Write};
    use std::os::unix::io::FromRawFd;

    if std::env::var_os("AI_TOOLBOX_DISABLE_WAYLAND_WEBVIEW_WORKAROUND").is_some() {
        return egl_failure_flag;
    }

    let egl_failure_flag_clone = egl_failure_flag.clone();
    let Ok(thread_builder) = std::thread::Builder::new()
        .name("egl-stderr-monitor".to_string())
        .spawn(move || unsafe {
            let mut pipe_fds = [0; 2];
            if libc::pipe(pipe_fds.as_mut_ptr()) != 0 {
                return;
            }

            let read_fd = pipe_fds[0];
            let write_fd = pipe_fds[1];

            let original_stderr_fd = libc::dup(libc::STDERR_FILENO);
            if original_stderr_fd < 0 {
                libc::close(read_fd);
                libc::close(write_fd);
                return;
            }

            if libc::dup2(write_fd, libc::STDERR_FILENO) < 0 {
                libc::close(original_stderr_fd);
                libc::close(read_fd);
                libc::close(write_fd);
                return;
            }
            libc::close(write_fd);

            let mut original_stderr = std::fs::File::from_raw_fd(original_stderr_fd);
            let mut reader = std::fs::File::from_raw_fd(read_fd);

            let mut buf = [0u8; 4096];
            let mut carry = String::new();
            loop {
                let Ok(n) = reader.read(&mut buf) else { break };
                if n == 0 {
                    break;
                }

                let chunk = &buf[..n];
                let _ = original_stderr.write_all(chunk);
                let text = String::from_utf8_lossy(chunk);

                carry.push_str(&text);
                if carry.contains("Could not create default EGL display")
                    || carry.contains("EGL_BAD_PARAMETER")
                {
                    egl_failure_flag_clone.store(true, std::sync::atomic::Ordering::Relaxed);
                }

                if carry.len() > 4096 {
                    let keep_from = carry.len().saturating_sub(2048);
                    carry.drain(..keep_from);
                }
            }
        })
    else {
        return egl_failure_flag;
    };

    let _ = thread_builder;
    egl_failure_flag
}

#[cfg(all(feature = "desktop", target_os = "linux"))]
fn start_linux_wayland_webview_auto_downgrade_watchdog(
    app_handle: tauri::AppHandle,
    current_level: u8,
    egl_failure_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    single_instance_lock_holder: Arc<StdMutex<Option<single_instance::SingleInstanceLock>>>,
) {
    use std::sync::atomic::Ordering;
    use tokio::sync::watch;

    let egl_failure_flag =
        egl_failure_flag.unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));

    info!(
        "Starting WebKitGTK webview auto-downgrade watchdog at level {}",
        current_level
    );

    tauri::async_runtime::spawn(async move {
        let (ready_tx, mut ready_rx) = watch::channel(false);
        let _handler = app_handle.listen("frontend-ready", move |_event| {
            let _ = ready_tx.send(true);
        });

        let timeout_secs = std::env::var("AI_TOOLBOX_FRONTEND_READY_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(20);
        let timeout = Duration::from_secs(timeout_secs);
        let start = std::time::Instant::now();

        loop {
            if lightweight::is_lightweight_mode() {
                info!(
                    "Main window released in lightweight mode; stopping startup webview watchdog"
                );
                return;
            }
            if *ready_rx.borrow() {
                info!("frontend-ready received; WebKitGTK webview auto-downgrade not needed");
                return;
            }

            let egl_failed = egl_failure_flag.load(Ordering::Relaxed);
            if egl_failed || start.elapsed() >= timeout {
                let next_level = if egl_failed {
                    WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL
                } else {
                    (current_level + 1).min(WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL)
                };

                if next_level <= current_level {
                    warn!(
                        "WebKitGTK webview auto-downgrade triggered but already at level {}",
                        current_level
                    );
                    return;
                }

                if egl_failed {
                    warn!(
                        "Detected EGL initialization failure; restarting with WebKitGTK webview workaround level {}",
                        next_level
                    );
                } else {
                    warn!(
                        "frontend-ready not received in {:?}; restarting with WebKitGTK webview workaround level {}",
                        timeout, next_level
                    );
                }

                write_wayland_webview_workaround_level(next_level);

                if let Ok(mut guard) = single_instance_lock_holder.lock() {
                    let _ = guard.take();
                }

                let current_exe = match appimage_reexec_target() {
                    Ok(p) => p,
                    Err(e) => {
                        error!("Failed to get current executable for restart: {}", e);
                        return;
                    }
                };
                let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();

                let mut restart = std::process::Command::new(&current_exe);
                restart.args(args).env("AI_TOOLBOX_RESTART_WAIT_LOCK", "1");
                linux_webview::configure_restart_environment(&mut restart);
                tauri_plugin_single_instance::destroy(&app_handle);
                match restart.spawn() {
                    Ok(_) => {
                        std::process::exit(0);
                    }
                    Err(e) => {
                        error!("Failed to spawn restarted instance: {}", e);
                        return;
                    }
                }
            }

            tokio::select! {
                _ = ready_rx.changed() => {},
                _ = tokio::time::sleep(Duration::from_millis(200)) => {},
            }
        }
    });
}

/// Linux WebKitGTK 白屏兼容级别：0 保留原生渲染，1 禁 DMABuf，2 禁 GPU 进程，
/// 3 禁合成模式，4 在此前基础上回退 X11。
///
/// 兼容模式保留原有默认值：开发构建用 4，正式 Wayland/AppImage 至少用 1。
/// 性能模式显式从 0 探索，仍按应用版本和渲染模式读取启动失败回退记录。
/// 历史环境中 AMD/Intel 的 Skia 规避效果不同；本机 2.50.4 的 Level 0 比 1/2 更流畅，
/// 不能按显卡品牌保证某一级有效。用户设置的环境覆盖保持最高优先级。
/// AppImage 的系统 Wayland 库预加载发生在这段逻辑之前，不受性能模式选择影响。
#[cfg(all(feature = "desktop", target_os = "linux"))]
fn setup_linux_wayland_webview_workaround() -> u8 {
    let mode = linux_webview::load_startup_mode();
    if std::env::var_os("AI_TOOLBOX_DISABLE_WAYLAND_WEBVIEW_WORKAROUND").is_some() {
        info!(
            "WebKitGTK webview workaround disabled via AI_TOOLBOX_DISABLE_WAYLAND_WEBVIEW_WORKAROUND"
        );
        linux_webview::record_startup(mode, 0);
        return 0;
    }

    let session_type = if is_wayland_session() {
        "Wayland"
    } else {
        "X11"
    };

    // 默认保留兼容模式；本机显式选择性能模式后启用原生 GPU/DMABuf，并保留启动失败回退。
    // 显式环境变量仍具有最高优先级，WSLg 也遵循这条规则。
    let level = std::env::var("AI_TOOLBOX_WAYLAND_WEBVIEW_WORKAROUND_LEVEL")
        .ok()
        .and_then(|v| v.trim().parse::<u8>().ok())
        .map(|v| v.min(WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL))
        .unwrap_or_else(|| {
            linux_webview::initial_level(
                cfg!(debug_assertions),
                is_wayland_session(),
                is_appimage_runtime(),
                is_wsl_runtime(),
                mode,
                read_wayland_webview_workaround_level(mode),
            )
        });
    let wsl_min_level = if is_wsl_runtime() {
        WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL
    } else {
        0
    };

    let mut changed = false;
    if level >= 1 {
        changed |= set_env_if_missing("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    if level >= 2 {
        changed |= set_env_if_missing("WEBKIT_DISABLE_GPU_PROCESS", "1");
    }
    if level >= 3 {
        changed |= set_env_if_missing("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    }
    if level >= 4 {
        changed |= set_env_if_missing("GDK_BACKEND", "x11");
    }

    if level == 0 {
        info!(
            "Detected {} session; WebKitGTK GPU/DMABuf is enabled (workaround level 0)",
            session_type
        );
    } else if changed {
        info!(
            "Detected {} session; applied WebKitGTK workarounds (level {}) to avoid white screen",
            session_type, level
        );
    } else {
        info!(
            "Detected {} session; WebKitGTK workarounds (level {}) already set via environment",
            session_type, level
        );
    }

    if level >= 4 {
        if wsl_min_level > 0 {
            info!("Level 4 (WSL2/WSLg): Falling back to X11 backend via GDK_BACKEND=x11 (requires XWayland) so IME input works and GPU failures are avoided");
        } else {
            info!("Level 4: Falling back to X11 backend via GDK_BACKEND=x11 (requires XWayland)");
        }
    }

    linux_webview::record_startup(mode, level);
    level
}

/// Upper bound for blocking cleanup in `RunEvent::Exit`.
///
/// Windows treats an application that does not process window messages for
/// roughly five seconds as not responding during shutdown/sign-out, so its
/// cleanup must finish well before that; other platforms keep a more generous
/// budget.
#[cfg(feature = "desktop")]
const SYSTEM_EXIT_CLEANUP_TIMEOUT: Duration =
    Duration::from_secs(if cfg!(target_os = "windows") { 4 } else { 8 });

#[cfg(feature = "desktop")]
fn cleanup_before_exit_impl(app_handle: &tauri::AppHandle) {
    // A terminal/ACP Antigravity sign-in may have temporarily removed the
    // credential; never leave it empty on quit.
    crate::plugins::antigravity_accounts::abandon_pending_logins_blocking();
    // Reader workers are external processes; kill and reap them before the
    // app exits so none survive as orphans.
    if let Some(manager) = app_handle.try_state::<plugins::PluginManagerState>() {
        manager.readers().shutdown_all();
    }
    // Pending plugin-conflict restore sessions hold decrypted backup copies in
    // the temp directory.
    settings::backup::restore::cleanup_pending_restore_sessions();
    control_api::shutdown_on_exit(app_handle);
}

/// Run the blocking exit cleanup on a worker thread and wait at most
/// [`SYSTEM_EXIT_CLEANUP_TIMEOUT`]. `RunEvent::Exit` has no `ExitRequested`
/// hook to defer to, so a stuck step must not keep the process from exiting
/// (especially on Windows session end).
#[cfg(feature = "desktop")]
fn cleanup_before_system_exit(app_handle: &tauri::AppHandle) {
    let app = app_handle.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        cleanup_before_exit_impl(&app);
        let _ = done_tx.send(());
    });
    if done_rx.recv_timeout(SYSTEM_EXIT_CLEANUP_TIMEOUT).is_err() {
        warn!(
            "System exit cleanup did not finish within {:?}; continuing exit",
            SYSTEM_EXIT_CLEANUP_TIMEOUT
        );
    }
}

#[cfg(feature = "desktop")]
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Windows: an in-app update launched by msiexec inherits its
    // RedirectionGuard policy, which breaks junction/symlink traversal used by
    // CLI discovery and relocated config directories. Check as early as
    // possible (before single-instance locks and any file/CLI probing) and
    // relaunch through the desktop shell when the policy is enforced.
    #[cfg(all(feature = "desktop", target_os = "windows"))]
    windows_launch_guard::maybe_relaunch_without_redirection_guard();

    // Resolve the app data directory *before* anything else: logging, panic
    // dumps and the Wayland workaround-level file all derive from it, and the
    // main SQLite DB is opened from it later in setup(). Reading the bootstrap
    // override here means a custom data path takes effect for the whole
    // session, including diagnostics files.
    app_paths::init_resolved_data_dir();

    // 初始化日志系统
    let log_file = init_logging();
    if let Some(ref path) = log_file {
        eprintln!("日志文件: {:?}", path);
    }

    // 设置 panic hook
    setup_panic_hook();

    info!("========================================");
    info!("AI Toolbox 启动中...");
    info!("版本: {}", env!("CARGO_PKG_VERSION"));
    info!("操作系统: {}", std::env::consts::OS);
    info!("架构: {}", std::env::consts::ARCH);
    info!("========================================");

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    maybe_reexec_appimage_with_system_wayland_client();

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    let wayland_webview_workaround_level = setup_linux_wayland_webview_workaround();

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    let auto_downgrade_enabled = std::env::var_os("AI_TOOLBOX_DISABLE_WAYLAND_WEBVIEW_WORKAROUND")
        .is_none()
        && std::env::var_os("AI_TOOLBOX_WAYLAND_WEBVIEW_WORKAROUND_LEVEL").is_none()
        && wayland_webview_workaround_level < WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL
        && (!cfg!(debug_assertions)
            || std::env::var_os("AI_TOOLBOX_ENABLE_WAYLAND_WEBVIEW_AUTO_DOWNGRADE").is_some());

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    let egl_failure_flag: Option<Arc<std::sync::atomic::AtomicBool>> = if auto_downgrade_enabled {
        Some(setup_linux_wayland_egl_failure_monitor(Arc::new(
            std::sync::atomic::AtomicBool::new(false),
        )))
    } else {
        None
    };

    // Linux: Try to acquire file-based single instance lock as fallback
    // This is needed because D-Bus based detection may not work in all environments
    #[cfg(all(feature = "desktop", target_os = "linux"))]
    let single_instance_lock_holder: Arc<
        StdMutex<Option<single_instance::SingleInstanceLock>>,
    > = Arc::new(StdMutex::new(None));

    #[cfg(all(feature = "desktop", target_os = "linux"))]
    {
        let lock = match try_acquire_single_instance_lock_with_optional_retry() {
            Ok(lock) => {
                info!("文件锁单实例检测成功");
                lock
            }
            Err(e) => {
                error!("单实例检测失败: {}", e);
                eprintln!("AI Toolbox 已经在运行中。");
                eprintln!("{}", e);
                std::process::exit(1);
            }
        };

        if let Ok(mut guard) = single_instance_lock_holder.lock() {
            *guard = Some(lock);
        }
    }

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            info!(
                "收到第二实例唤醒请求 (lightweight_mode={})",
                lightweight::is_lightweight_mode()
            );
            lightweight::wake_main_window(app, "single_instance");
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_notification::init());

    #[cfg(not(test))]
    let builder = builder.plugin(tauri_plugin_dialog::init());

    builder
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(WINDOW_STATE_FLAGS)
                .build(),
        )
        .setup(move |app| {
            info!("开始执行 setup()...");
            let app_handle = app.handle().clone();

            // Resolve the asset scope and initialize data/cache directories
            // before deciding whether to create the main window: a
            // start_lightweight launch skips window creation entirely.
            app_paths::configure_image_asset_scope(&app_handle, &app_paths::resolved_data_dir())?;

            // Create app data directory
            info!("正在获取应用数据目录...");
            let app_data_dir = app_paths::resolved_data_dir();
            info!("应用数据目录: {:?}", app_data_dir);

            if !app_data_dir.exists() {
                info!("创建应用数据目录...");
                if let Err(e) = fs::create_dir_all(&app_data_dir) {
                    error!("无法创建应用数据目录: {}", e);
                    panic!("Failed to create app data dir: {}", e);
                }
            }

            // Initialize models cache directory (file-based, replaces DB table)
            coding::open_code::free_models::set_cache_dir(app_data_dir.clone());
            coding::open_code::free_models::init_default_provider_models();
            info!("模型缓存已初始化 (models.dev.json)");

            // Initialize preset models cache directory
            coding::preset_models::set_cache_dir(app_data_dir.clone());
            info!("预设模型缓存目录已初始化");

            // Initialize gateway provider profiles cache directory
            coding::proxy_gateway::provider_profiles::set_cache_dir(app_data_dir.clone());
            info!("Gateway 供应商 Profile 缓存目录已初始化");

            // Initialize model pricing cache directory
            db::model_pricing_seed::set_cache_dir(app_data_dir.clone());
            db::model_pricing_seed::cleanup_legacy_cache_file(&app_data_dir);
            info!("模型定价缓存目录已初始化");

            let sqlite_db_path = app_data_dir.join(db::SQLITE_DATABASE_FILE);
            info!("正在初始化 SQLite 主数据库: {:?}", sqlite_db_path);
            app.manage(startup_recovery::StartupRecovery::new());
            let allow_failed_pre_migration_backup =
                startup_recovery::take_skip_pre_migration_backup_request();
            let open_result = if allow_failed_pre_migration_backup {
                info!("用户已确认在迁移前备份失败时继续升级，本次启动允许跳过备份");
                SqliteDbState::open_without_pre_migration_backup(sqlite_db_path)
            } else {
                SqliteDbState::open(sqlite_db_path)
            };
            let db_state = match open_result {
                Ok(state) => {
                    info!("SQLite 主数据库初始化成功");
                    state
                }
                Err(e) => {
                    error!("SQLite 主数据库初始化失败: {}", e);
                    #[cfg(not(test))]
                    {
                        let recovery_info = if db::migrations::is_future_schema_error(&e) {
                            Some(startup_recovery::StartupRecoveryInfo {
                                kind: startup_recovery::StartupRecoveryKind::SchemaTooNew,
                                message: db::migrations::future_schema_user_message(&e),
                            })
                        } else if db::sqlite_state::is_pre_migration_backup_failure(&e) {
                            Some(startup_recovery::StartupRecoveryInfo {
                                kind: startup_recovery::StartupRecoveryKind::PreMigrationBackupFailed,
                                message: db::sqlite_state::pre_migration_backup_user_message(&e),
                            })
                        } else {
                            None
                        };
                        if let Some(info) = recovery_info {
                            // The database cannot be opened. Instead of a native
                            // dialog + panic, record the structured recovery
                            // state and build the main window so the frontend
                            // can render the DB-free recovery screen.
                            if let Some(recovery) =
                                app_handle.try_state::<startup_recovery::StartupRecovery>()
                            {
                                recovery.set(info);
                            }
                            // Startup settings are only read after the database
                            // opens, so the main window has not been created yet.
                            let window = build_main_window(
                                &app_handle,
                                None,
                                settings::DEFAULT_UI_ZOOM,
                            )
                            .expect("Failed to create main window");
                            let _ = window.show();
                            let _ = window.set_focus();
                            return Ok(());
                        }
                    }
                    panic!("Failed to initialize SQLite database: {}", e);
                }
            };

            // Read startup behavior synchronously before creating the main
            // window, so start_lightweight can skip build_main_window entirely
            // instead of creating WebView2 just to destroy it moments later.
            let (
                launch_on_startup,
                keep_computer_awake,
                start_minimized,
                start_lightweight,
                ui_zoom,
            ) = match settings::store::load_settings_from_sqlite_state(&db_state) {
                Ok(settings) => (
                    settings.launch_on_startup,
                    settings.keep_computer_awake,
                    settings.start_minimized,
                    settings.start_lightweight,
                    settings.ui_zoom,
                ),
                Err(error) => {
                    warn!("读取启动设置失败: {}", error);
                    (false, false, false, false, settings::DEFAULT_UI_ZOOM)
                }
            };

            #[cfg(all(feature = "desktop", target_os = "linux"))]
            if !start_lightweight && auto_downgrade_enabled {
                start_linux_wayland_webview_auto_downgrade_watchdog(
                    app_handle.clone(),
                    wayland_webview_workaround_level,
                    egl_failure_flag.clone(),
                    single_instance_lock_holder.clone(),
                );
            }

            if start_lightweight {
                // Start directly in lightweight mode without creating the main
                // window (and its native WebView2).
                lightweight::enter_lightweight_mode_at_startup(&app_handle);
            } else {
                // Create main window with platform-specific configuration
                info!("正在创建主窗口...");
                let _window = build_main_window(&app_handle, None, ui_zoom)
                    .expect("Failed to create main window");
            }

            tauri::async_runtime::block_on(async {
                if let Err(e) =
                    coding::runtime_location::refresh_runtime_location_cache_async(&db_state).await
                {
                    warn!("运行时路径缓存初始化失败: {}", e);
                }
                if let Err(e) = coding::codex::init_codex_provider_from_settings(&db_state).await {
                    warn!("Codex 默认配置初始化失败: {}", e);
                }
                if let Err(e) =
                    coding::gemini_cli::init_gemini_cli_provider_from_settings(&db_state).await
                {
                    warn!("Gemini CLI 默认配置初始化失败: {}", e);
                }
                // Gateway plugin system: persistence, markets, the on-demand
                // Bun host and the in-process middleware engine.
                let plugin_manager =
                    plugins::PluginManager::new(db_state.clone(), app_data_dir.clone());

                // Local Agent Control API. The listener is started below only
                // after the state is managed, so the async startup can look it
                // up by type.
                let control_api_settings =
                    control_api::settings::load_control_api_settings(&db_state)
                        .unwrap_or_default();
                app.manage(control_api::ControlApiState::new(
                    app_handle.clone(),
                    db_state.clone(),
                    control_api_settings,
                ));
                info!("Agent Control API 状态已注册到应用");

                let gateway_privacy_db = db_state.clone();
                app.manage(db_state);
                info!("SQLite 主数据库状态已注册到应用");

                let middleware_for_startup = plugin_manager.middleware().clone();
                let tools_manager_for_startup = plugin_manager.clone();
                app.manage(plugin_manager);
                info!("插件管理器已注册到应用");

                // A plugin restore that kept newer local content writes this
                // marker; refresh installed metadata once so SQLite versions
                // and capability manifests match the restored files.
                let refresh_manager = tools_manager_for_startup.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let flag = app_paths::resolved_data_dir().join(
                        settings::backup::plugins::PLUGINS_REFRESH_REQUIRED_FLAG_FILENAME,
                    );
                    if !flag.exists() {
                        return;
                    }
                    let _ = fs::remove_file(&flag);
                    if let Err(error) = plugins::installer::refresh_installed_plugins(
                        refresh_manager.db(),
                        refresh_manager.paths(),
                    ) {
                        warn!("插件恢复后的已安装清单刷新失败: {error}");
                    }
                    refresh_manager.host().refresh_gateway_hooks_flag();
                });

                // One-time (idempotent) native-Antigravity data migration.
                // Runs off the startup path; a failure is logged and must not
                // block the app from launching.
                let migration_manager = tools_manager_for_startup.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let paths = crate::coding::proxy_gateway::paths::ProxyGatewayPaths::new(
                        migration_manager.paths().app_data_dir().to_path_buf(),
                    );
                    if let Err(error) = plugins::agent_rt::store::migrate_antigravity_shared_scopes(
                        migration_manager.db(),
                        &paths,
                    ) {
                        warn!("Antigravity 共享作用域迁移失败: {error}");
                    }
                });
                tauri::async_runtime::spawn(async move {
                    middleware_for_startup.reload().await;
                });
                // Populate the process-wide runtime tool snapshot once at cold
                // start, so the Skills/MCP pages show plugin-declared tools
                // immediately instead of after the first plugin command.
                let tools_manager_for_snapshot = tools_manager_for_startup.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    crate::coding::tools::plugin_registry::sync_plugin_runtime_tools_for_manager(
                        &tools_manager_for_snapshot,
                    );
                });

                let privacy_model_root = coding::proxy_gateway::paths::ProxyGatewayPaths::new(
                    app_data_dir.clone(),
                )
                .privacy_models_dir();
                app.manage(coding::proxy_gateway::ProxyGatewayState::with_model_store(
                    privacy_model_root,
                    Some(gateway_privacy_db),
                ));
                info!("网关状态已注册到应用");

                let control_api_startup_handle = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    use tauri::Manager;
                    let Some(state) =
                        control_api_startup_handle.try_state::<control_api::ControlApiState>()
                    else {
                        return;
                    };
                    match control_api::start_if_enabled(&state).await {
                        Ok(true) => info!("Agent Control API 已启动"),
                        Ok(false) => info!("Agent Control API 未启用"),
                        Err(error) => warn!("Agent Control API 启动失败: {}", error),
                    }
                });

                // Deep-link (`aitoolbox://`) provider import: register state and
                // subscribe to the unified `deep-link://new-url` event. The
                // frontend drains cold-start pending links with a command after
                // its listener is attached.
                app.manage(coding::deeplink::DeepLinkState::default());
                coding::deeplink::install_deeplink_handlers(&app_handle);
                info!("Deep-link handler 已注册");

                // On Windows/Linux dev runs the scheme isn't installed, so
                // register it at runtime. macOS registers via Info.plist on
                // bundle, and `register_all` returns `UnsupportedPlatform`.
                #[cfg(any(windows, target_os = "linux"))]
                {
                    use tauri_plugin_deep_link::DeepLinkExt;
                    // Cold-start fallback: the deep-link plugin's setup runs
                    // BEFORE this user setup closure, so its
                    // `handle_cli_arguments` already emitted
                    // `deep-link://new-url` (carrying the Win/Linux argv URL)
                    // before `on_open_url` was attached above — that early
                    // event is lost. The plugin also stashed the URL in
                    // `DeepLink::current`; drain it here to recover. No-op
                    // when argv had no URL (normal launch) and on macOS (cold
                    // launch there goes through `RunEvent::Opened`, which fires
                    // after setup, so `on_open_url` already catches it).
                    if let Ok(Some(urls)) = app_handle.deep_link().get_current() {
                        for url in urls {
                            if coding::deeplink::handle_deeplink_url(
                                &app_handle,
                                url.as_str(),
                                true,
                            ) {
                                break;
                            }
                        }
                    }
                    if let Err(error) = app_handle.deep_link().register_all() {
                        warn!("Deep-link scheme 运行时注册失败（dev 运行可能不影响已安装构建）: {error}");
                    }
                }

                let gateway_start_app = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let db_state = gateway_start_app.state::<SqliteDbState>();
                    let gateway_state =
                        gateway_start_app.state::<coding::proxy_gateway::ProxyGatewayState>();
                    match coding::proxy_gateway::proxy_gateway_start_if_enabled_on_startup(
                        &db_state,
                        &db_state,
                        &gateway_state,
                        &gateway_start_app,
                    )
                    .await
                    {
                        Ok(Some(status)) => {
                            info!(
                                "代理网关已按上次运行态自动启动: {}",
                                status.base_url.unwrap_or_else(|| "-".to_string())
                            );
                        }
                        Ok(None) => {}
                        Err(error) => {
                            warn!("代理网关自动启动失败: {}", error);
                        }
                    }
                });

                // Shared official-account OAuth refresh: startup pass + per-tool intervals.
                coding::auth_refresh::start(app_handle.clone());

                // Shared remote-resource cache refresh: delayed first pass + 12-hour loop.
                coding::resource_refresh::start(app_handle.clone());

                // Plugin scheduled tasks: 15-second dispatch loop. Only due
                // `runner: "host"` tasks may start Bun; sandbox/event tasks run
                // in-process or through a plugin page.
                tools_manager_for_startup
                    .tasks()
                    .start(app_handle.clone(), tools_manager_for_startup.clone());

                // Plugin auto check-in orchestration: 30-second loop with
                // deterministic Beijing-day slots and per-account jitter.
                tools_manager_for_startup
                    .checkin()
                    .start(app_handle.clone(), tools_manager_for_startup.clone());

                // Plugin host idle sleep: 30-second check that stops Bun only
                // when the opt-in setting allows and nothing depends on it.
                tools_manager_for_startup.host().start_idle_sleep_monitor();

                // Local CLI usage is independent of gateway startup/takeover.
                coding::proxy_gateway::session_import::start(app_handle.clone());

                // Scheduled skills auto-update: startup pass + configurable interval.
                coding::skills::auto_update::start(app_handle.clone());

                // Background Skill discovery + distribution (issue #446).
                coding::skills::auto_discover::start(app_handle.clone());

                // 注册 SSH 会话状态
                let ssh_session = coding::ssh::SshSessionState(std::sync::Arc::new(
                    tokio::sync::Mutex::new(coding::ssh::SshSession::new()),
                ));
                app.manage(ssh_session);
                info!("SSH 会话状态已注册到应用");
            });

            // Create system tray
            info!("正在创建系统托盘...");
            if let Err(e) = tray::create_tray(&app_handle) {
                error!("创建系统托盘失败: {}", e);
                panic!("Failed to create system tray: {}", e);
            }
            info!("系统托盘创建成功");

            // Reclaim SQLite free pages in bounded batches after startup so
            // the first paint and provider list are never blocked by a long
            // VACUUM. Runs once after a short delay and then daily; each pass
            // is bounded by the freelist observed when it starts.
            {
                let app_vacuum = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    loop {
                        let db_state = app_vacuum.state::<SqliteDbState>().inner().clone();
                        let maintenance = tauri::async_runtime::spawn_blocking(move || {
                            db_state.run_incremental_vacuum_maintenance()
                        })
                        .await;
                        match maintenance {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => {
                                warn!(
                                    "[SQLite] Incremental vacuum maintenance failed (will retry later): {error}"
                                );
                            }
                            Err(error) => {
                                warn!("[SQLite] Incremental vacuum task failed: {error}");
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
                    }
                });
            }

            // Windows: `tauri-plugin-updater` keeps the temp directory holding
            // the installer and exits immediately, leaving one directory per
            // in-app update. Clean them one minute after startup whether or not
            // automatic updates are enabled (the delay also lets a freshly
            // launched installer exit first).
            #[cfg(target_os = "windows")]
            {
                let app_cleanup = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let cleanup_app = app_cleanup.clone();
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        update::clean_up_leftover_installers(&cleanup_app);
                    })
                    .await;
                });
            }

            // Listen for config changes to refresh tray menu
            let app_handle_clone = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                let value = app_handle_clone.clone();
                let value_for_closure = value.clone();
                let _listener = value.listen("config-changed", move |_event| {
                    let app = value_for_closure.app_handle().clone();
                    if let Some(gateway_state) =
                        app.try_state::<coding::proxy_gateway::ProxyGatewayState>()
                    {
                        if let Err(error) = gateway_state.clear_provider_cache() {
                            warn!("Failed to clear proxy gateway provider cache: {error}");
                        }
                    }
                    let _ = tauri::async_runtime::spawn(async move {
                        let _ = tray::refresh_tray_menus(&app).await;
                    });
                });

                // Keep this async block alive forever to prevent listener from being dropped
                std::future::pending::<()>().await;
            });

            // Enable auto-launch if setting is true, and handle start_minimized /
            // start_lightweight using the settings read before window creation.
            let app_handle_clone = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                if launch_on_startup {
                    let _ = auto_launch::enable_auto_launch();
                }
                if keep_computer_awake {
                    if let Err(error) = keep_awake::set_keep_awake(true).await {
                        warn!("Failed to restore keep awake at startup: {error}");
                    }
                }

                if start_lightweight {
                    // The window was never created; entering lightweight mode
                    // already happened synchronously in setup().
                    return;
                }

                if !start_minimized {
                    // Show window unless start_minimized is enabled
                    if let Some(window) = main_window(&app_handle_clone) {
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                } else {
                    // macOS: Switch to Accessory mode to hide from Dock
                    #[cfg(target_os = "macos")]
                    {
                        use tauri::ActivationPolicy;
                        let _ = app_handle_clone.set_activation_policy(ActivationPolicy::Accessory);
                    }
                }
            });

            // Listen for WSL sync requests (Windows only)
            #[cfg(target_os = "windows")]
            {
                // OpenCode sync listener
                let app1 = app_handle.clone();
                let app1_clone = app1.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app1.listen("wsl-sync-request-opencode", move |_event| {
                        let app = app1_clone.clone();
                        // Spawn background task without awaiting
                        tauri::async_runtime::spawn(async move {
                            // Re-obtain state inside the spawned task
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("opencode".to_string()),
                                None,
                            )
                            .await;
                            // Ignore result - fire and forget
                            let _ = result;
                        });
                    });

                    // Keep this async block alive forever to prevent listener from being dropped
                    std::future::pending::<()>().await;
                });

                // Claude sync listener
                let app2 = app_handle.clone();
                let app2_clone = app2.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app2.listen("wsl-sync-request-claude", move |_event| {
                        let app = app2_clone.clone();
                        // Spawn background task without awaiting
                        tauri::async_runtime::spawn(async move {
                            // Re-obtain state inside the spawned task
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("claude".to_string()),
                                None,
                            )
                            .await;
                            // Ignore result - fire and forget
                            let _ = result;
                        });
                    });

                    // Keep this async block alive forever to prevent listener from being dropped
                    std::future::pending::<()>().await;
                });

                // Codex sync listener
                let app3 = app_handle.clone();
                let app3_clone = app3.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app3.listen("wsl-sync-request-codex", move |_event| {
                        let app = app3_clone.clone();
                        // Spawn background task without awaiting
                        tauri::async_runtime::spawn(async move {
                            // Re-obtain state inside the spawned task
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("codex".to_string()),
                                None,
                            )
                            .await;
                            // Ignore result - fire and forget
                            let _ = result;
                        });
                    });

                    // Keep this async block alive forever to prevent listener from being dropped
                    std::future::pending::<()>().await;
                });

                // Grok sync listener
                let grok_sync_app = app_handle.clone();
                let grok_sync_listener_app = grok_sync_app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = grok_sync_app.listen("wsl-sync-request-grok", move |_event| {
                        let app = grok_sync_listener_app.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let _ = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("grok".to_string()),
                                None,
                            )
                            .await;
                        });
                    });
                    std::future::pending::<()>().await;
                });

                // OpenClaw sync listener
                let app4 = app_handle.clone();
                let app4_clone = app4.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app4.listen("wsl-sync-request-openclaw", move |_event| {
                        let app = app4_clone.clone();
                        // Spawn background task without awaiting
                        tauri::async_runtime::spawn(async move {
                            // Re-obtain state inside the spawned task
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("openclaw".to_string()),
                                None,
                            )
                            .await;
                            // Ignore result - fire and forget
                            let _ = result;
                        });
                    });

                    // Keep this async block alive forever to prevent listener from being dropped
                    std::future::pending::<()>().await;
                });

                // Gemini CLI sync listener
                let app_gemini = app_handle.clone();
                let app_gemini_clone = app_gemini.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_gemini.listen("wsl-sync-request-geminicli", move |_event| {
                        let app = app_gemini_clone.clone();
                        // Spawn background task without awaiting
                        tauri::async_runtime::spawn(async move {
                            // Re-obtain state inside the spawned task
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("geminicli".to_string()),
                                None,
                            )
                            .await;
                            // Ignore result - fire and forget
                            let _ = result;
                        });
                    });

                    // Keep this async block alive forever to prevent listener from being dropped
                    std::future::pending::<()>().await;
                });

                // Antigravity sync listener
                let app_antigravity = app_handle.clone();
                let app_antigravity_clone = app_antigravity.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_antigravity.listen("wsl-sync-request-antigravity", move |_event| {
                        let app = app_antigravity_clone.clone();
                        // Spawn background task without awaiting
                        tauri::async_runtime::spawn(async move {
                            // Re-obtain state inside the spawned task
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("antigravity".to_string()),
                                None,
                            )
                            .await;
                            // Ignore result - fire and forget
                            let _ = result;
                        });
                    });

                    // Keep this async block alive forever to prevent listener from being dropped
                    std::future::pending::<()>().await;
                });

                // Pi sync listener
                let app_pi = app_handle.clone();
                let app_pi_clone = app_pi.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_pi.listen("wsl-sync-request-pi", move |_event| {
                        let app = app_pi_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("pi".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // Oh My Pi sync listener
                let app_omp = app_handle.clone();
                let app_omp_clone = app_omp.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_omp.listen("wsl-sync-request-omp", move |_event| {
                        let app = app_omp_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("oh_my_pi".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // OmO Native sync listener
                let app_omo_native = app_handle.clone();
                let app_omo_native_clone = app_omo_native.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_omo_native.listen("wsl-sync-request-omo-native", move |_event| {
                        let app = app_omo_native_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("omo_native".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // Hermes sync listener
                let app_hermes = app_handle.clone();
                let app_hermes_clone = app_hermes.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_hermes.listen("wsl-sync-request-hermes", move |_event| {
                        let app = app_hermes_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("hermes".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // dsh sync listener
                let app_dsh = app_handle.clone();
                let app_dsh_clone = app_dsh.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_dsh.listen("wsl-sync-request-dsh", move |_event| {
                        let app = app_dsh_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("dsh".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // Kimi sync listener
                let app_kimi = app_handle.clone();
                let app_kimi_clone = app_kimi.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_kimi.listen("wsl-sync-request-kimi", move |_event| {
                        let app = app_kimi_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("kimi".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // ZCode sync listener
                let app_zcode = app_handle.clone();
                let app_zcode_clone = app_zcode.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_zcode.listen("wsl-sync-request-zcode", move |_event| {
                        let app = app_zcode_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let result = coding::wsl::wsl_sync(
                                db_state,
                                app.clone(),
                                Some("zcode".to_string()),
                                None,
                            )
                            .await;
                            let _ = result;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // MCP-changed listener - triggers MCP WSL sync
                let app_mcp = app_handle.clone();
                let app_mcp_clone = app_mcp.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_mcp.listen("mcp-changed", move |_event| {
                        let app = app_mcp_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            let _ = coding::wsl::sync_mcp_to_wsl(&db_state, app.clone()).await;
                        });
                    });

                    std::future::pending::<()>().await;
                });

                // Skills-changed listener - triggers Skills WSL sync
                let app_skills = app_handle.clone();
                let app_skills_clone = app_skills.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = app_skills.listen("skills-changed", move |_event| {
                        let app = app_skills_clone.clone();
                        tauri::async_runtime::spawn(async move {
                            let db_state = app.state::<crate::SqliteDbState>();
                            if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                                return;
                            }
                            if let Err(error) =
                                coding::wsl::sync_skills_to_wsl(&db_state, app.clone()).await
                            {
                                log::warn!("Event-driven Skills WSL sync failed: {}", error);
                            }
                        });
                    });

                    std::future::pending::<()>().await;
                });
            }

            #[cfg(target_os = "windows")]
            // WSL sync on app startup (delayed to avoid blocking startup)
            {
                info!("正在初始化 WSL 同步任务...");
                let app_clone = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(2)).await;

                    // A restore-specific recovery task starts one second later and owns the
                    // ordering of local re-apply -> Skills -> MCP -> WSL. Do not race it with the
                    // normal startup full sync while either restore flag is still present.
                    {
                        let app_data_dir = app_paths::resolved_data_dir();
                        let resync_flag = app_data_dir
                            .join(settings::backup::utils::RESYNC_REQUIRED_FLAG_FILENAME);
                        let reapply_flag =
                            coding::reapply_applied_runtime::reapply_flag_path(&app_data_dir);
                        if resync_flag.exists() || reapply_flag.exists() {
                            info!("WSL startup sync deferred to post-restore recovery");
                            return;
                        }
                    }

                    let db_state = app_clone.state::<crate::SqliteDbState>();
                    if !coding::wsl::is_wsl_auto_sync_enabled(&db_state).await {
                        return;
                    }
                    let app = app_clone.clone();

                    let _ = coding::wsl::wsl_sync(db_state, app, None, None).await;
                });
            }

            // Restore SSH session from saved config on cold start without triggering full sync.
            {
                let app_ssh_restore = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(3)).await;

                    let db_state = app_ssh_restore.state::<SqliteDbState>();
                    let session_state = app_ssh_restore.state::<coding::ssh::SshSessionState>();
                    let db = db_state.db();

                    match coding::ssh::restore_ssh_session_from_saved_config(
                        &db,
                        session_state.inner(),
                    )
                    .await
                    {
                        Ok(()) => {
                            log::info!("SSH startup session restore completed");
                        }
                        Err(error) => {
                            log::warn!("SSH startup session restore failed: {}", error);
                        }
                    }
                });
            }

            // SSH sync listeners (all platforms)
            {
                // SSH sync request listeners (module-specific)
                // SSH: 定时健康检查（正常 60 秒；连续重连失败指数退避至最多 10 分钟）
                let app_ssh_health = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    // 等待启动同步完成
                    tokio::time::sleep(Duration::from_secs(10)).await;

                    let mut consecutive_failures: u32 = 0;
                    let mut last_failed_conn_id: Option<String> = None;

                    loop {
                        let wait = coding::ssh::next_health_check_delay(consecutive_failures);
                        tokio::time::sleep(wait).await;

                        let session_state = app_ssh_health.state::<coding::ssh::SshSessionState>();
                        let mut session = session_state.0.lock().await;

                        // 只在有配置的连接时检查
                        let Some(current_conn_id) = session.conn().map(|c| c.id.clone()) else {
                            consecutive_failures = 0;
                            last_failed_conn_id = None;
                            continue;
                        };

                        if last_failed_conn_id.as_deref() != Some(current_conn_id.as_str()) {
                            consecutive_failures = 0;
                        }

                        if !session.is_alive() {
                            log::info!("SSH 健康检查：连接已断开，尝试重连...");
                            if let Err(e) = session.ensure_connected().await {
                                consecutive_failures = consecutive_failures.saturating_add(1);
                                last_failed_conn_id = Some(current_conn_id);
                                let next_wait =
                                    coding::ssh::next_health_check_delay(consecutive_failures);
                                log::warn!(
                                    "SSH 重连失败（连续 {} 次，{} 秒后重试）: {}",
                                    consecutive_failures,
                                    next_wait.as_secs(),
                                    e
                                );
                                let _ =
                                    app_ssh_health.emit("ssh-connection-status", "disconnected");
                            } else {
                                consecutive_failures = 0;
                                last_failed_conn_id = None;
                                log::info!("SSH 重连成功");
                                let _ = app_ssh_health.emit("ssh-connection-status", "connected");
                            }
                        } else {
                            consecutive_failures = 0;
                            last_failed_conn_id = None;
                        }
                    }
                });
            }

            // Git cache auto-cleanup task (checks every hour)
            {
                let app_clone = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    // Initial delay before first cleanup
                    tokio::time::sleep(Duration::from_secs(5)).await;

                    // One-time startup cleanup of stale skill update staging dirs.
                    let cleanup_app = app_clone.clone();
                    match tokio::task::spawn_blocking(move || -> Result<usize, String> {
                        let db_state = cleanup_app.state::<crate::SqliteDbState>();
                        let central_dir =
                            coding::skills::central_repo::resolve_central_repo_path_sync(
                                &cleanup_app,
                                &db_state,
                            )
                            .map_err(|error| error.to_string())?;
                        Ok(coding::skills::installer::cleanup_stale_update_staging_dirs(
                            &central_dir,
                        ))
                    })
                    .await
                    {
                        Ok(Ok(removed)) if removed > 0 => {
                            info!(
                                "Skills startup cleanup: removed {} stale update staging dir(s)",
                                removed
                            );
                        }
                        Ok(Ok(_)) => {}
                        Ok(Err(error)) => {
                            warn!(
                                "Skills startup cleanup skipped: failed to resolve central repo path: {}",
                                error
                            );
                        }
                        Err(error) => {
                            warn!("Skills startup cleanup task failed: {}", error);
                        }
                    }

                    loop {
                        let db_state = app_clone.state::<crate::SqliteDbState>();
                        let days =
                            coding::skills::cache_cleanup::get_git_cache_cleanup_days(&db_state)
                                .await;
                        if days > 0 {
                            let max_age = Duration::from_secs((days as u64) * 86400);
                            match coding::skills::cache_cleanup::cleanup_git_cache_dirs(
                                &app_clone, max_age,
                            ) {
                                Ok(count) if count > 0 => {
                                    info!(
                                        "Git cache auto-cleanup: removed {} expired cache(s)",
                                        count
                                    );
                                }
                                Err(e) => {
                                    warn!("Git cache auto-cleanup failed: {}", e);
                                }
                                _ => {}
                            }
                        }

                        // Check every hour
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                    }
                });
            }

            // Keep the tray usage block current without waiting for a settings
            // or config event. Request counts only move when gateway or session
            // traffic lands; polling every 30 seconds gives roughly the same
            // freshness as the gateway's live request feed without touching
            // the DB more than necessary. This path is deliberately
            // "text changed only": rebuilding the native menu on every poll
            // replaced the popup menu (and its click subclass) underneath the
            // user, which made "Quit" miss clicks.
            {
                let app_clone = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        let _ = tray::refresh_tray_usage_if_changed(&app_clone).await;
                    }
                });
            }

            // Check for resync / re-apply flags after restore (delayed to ensure DB is ready)
            {
                let app_clone = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    // Delay to ensure database is fully initialized
                    tokio::time::sleep(Duration::from_secs(3)).await;

                    let app_data_dir = app_paths::resolved_data_dir();
                    let resync_flag =
                        app_data_dir.join(settings::backup::utils::RESYNC_REQUIRED_FLAG_FILENAME);
                    let reapply_flag =
                        coding::reapply_applied_runtime::reapply_flag_path(&app_data_dir);
                    let need_resync = resync_flag.exists();
                    let need_reapply = reapply_flag.exists();
                    let restored_wsl_modules = if need_resync {
                        settings::backup::utils::read_post_restore_resync_wsl_modules(&resync_flag)
                    } else {
                        Vec::new()
                    };

                    if !need_resync && !need_reapply {
                        return;
                    }

                    // Remove flags first to prevent repeated loops on failure.
                    if need_reapply {
                        let _ = fs::remove_file(&reapply_flag);
                    }
                    if need_resync {
                        let _ = fs::remove_file(&resync_flag);
                    }

                    info!(
                        "Post-restore flags detected (reapply={}, resync={}, restored_wsl_modules={:?}), starting serial recovery...",
                        need_reapply, need_resync, restored_wsl_modules
                    );

                    let db_state = app_clone.state::<crate::SqliteDbState>();
                    if let Err(e) =
                        coding::runtime_location::refresh_runtime_location_cache_async(
                            &db_state.db(),
                        )
                        .await
                    {
                        warn!("Post-restore runtime location cache refresh failed: {}", e);
                    }

                    // Re-apply applied providers/prompts before skills/MCP so MCP can write into
                    // the freshly aligned CLI configs.
                    let mut changed_wsl_modules = restored_wsl_modules;
                    let reapply_mode =
                        coding::reapply_applied_runtime::restore_reapply_mode(
                            need_reapply,
                            need_resync,
                        );
                    if reapply_mode
                        != coding::reapply_applied_runtime::RestoreReapplyMode::None
                    {
                        let summary = match reapply_mode {
                            coding::reapply_applied_runtime::RestoreReapplyMode::Full => {
                                coding::reapply_applied_runtime::reapply_applied_runtime_after_restore(
                                    &app_clone,
                                )
                                .await
                            }
                            coding::reapply_applied_runtime::RestoreReapplyMode::PluginsOnly => {
                                coding::reapply_applied_runtime::reapply_applied_opencode_plugins_after_restore(
                                    &app_clone,
                                )
                                .await
                            }
                            coding::reapply_applied_runtime::RestoreReapplyMode::None => {
                                unreachable!("no re-apply mode was filtered above")
                            }
                        };
                        for module in &summary.changed_modules {
                            if !changed_wsl_modules
                                .iter()
                                .any(|existing| existing == module)
                            {
                                changed_wsl_modules.push(module.clone());
                            }
                        }
                        info!(
                            "Post-restore re-apply completed: mode={:?}, applied={}, warnings={}, changed_wsl_modules={:?}",
                            reapply_mode,
                            summary.applied.len(),
                            summary.warnings.len(),
                            changed_wsl_modules
                        );
                        for warning in summary.warnings {
                            warn!("Post-restore re-apply warning: {}", warning);
                        }
                    }

                    if need_resync {
                        // Resync skills
                        match coding::skills::commands::skills_resync_all(
                            app_clone.clone(),
                            db_state.clone(),
                        )
                        .await
                        {
                            Ok(synced) => {
                                info!("Skills resync completed: {} items synced", synced.len());
                            }
                            Err(e) => {
                                warn!("Skills resync failed: {}", e);
                            }
                        }

                        // Resync MCP servers
                        match coding::mcp::commands::mcp_sync_all_without_events(
                            app_clone.clone(),
                            db_state.inner(),
                        )
                        .await
                        {
                            Ok(results) => {
                                let success_count = results.iter().filter(|r| r.success).count();
                                info!(
                                    "MCP resync completed: {}/{} succeeded",
                                    success_count,
                                    results.len()
                                );
                            }
                            Err(e) => {
                                warn!("MCP resync failed: {}", e);
                            }
                        }
                    }

                    // Keep restore recovery single-threaded through the final WSL projection.
                    // A full-sync call is used so MCP/Skills are propagated once, while unchanged
                    // CLI modules are excluded to preserve their local runtime files.
                    if cfg!(target_os = "windows")
                        && coding::wsl::is_wsl_auto_sync_enabled(&db_state).await
                    {
                        let skip_modules =
                            coding::reapply_applied_runtime::unchanged_wsl_modules(
                                &changed_wsl_modules,
                            );
                        match coding::wsl::wsl_sync(
                            db_state,
                            app_clone.clone(),
                            None,
                            Some(skip_modules),
                        )
                        .await
                        {
                            Ok(result) if result.success => {
                                info!(
                                    "Post-restore WSL sync completed: {} file(s) synced",
                                    result.synced_files.len()
                                );
                            }
                            Ok(result) => {
                                warn!(
                                    "Post-restore WSL sync completed with {} error(s): {:?}",
                                    result.errors.len(),
                                    result.errors
                                );
                            }
                            Err(error) => {
                                warn!("Post-restore WSL sync failed: {}", error);
                            }
                        }
                    }

                    info!("Post-restore recovery completed");
                });
            }

            // Start auto-backup scheduler
            settings::backup::auto_backup::start_auto_backup_scheduler(app_handle.clone());

            info!("setup() 完成，应用即将启动");
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if APP_EXIT_REQUESTED.load(Ordering::SeqCst) {
                    return;
                }

                // Only the main window participates in the minimize-to-tray /
                // lightweight-on-close behaviour. Secondary windows (the mini
                // browser) must close normally: without this guard, closing the
                // browser would be swallowed and the app would hide or drop
                // into lightweight mode instead.
                if window.label() != "main" {
                    return;
                }

                let app_handle = window.app_handle().clone();

                if app_handle.try_state::<SqliteDbState>().is_none() {
                    startup_recovery::exit_app(app_handle);
                    return;
                }

                // Check tray-on-close settings with default values.
                let (minimize_to_tray, lightweight_on_close) = app_handle
                    .try_state::<SqliteDbState>()
                    .and_then(|sqlite_state| {
                        settings::store::load_settings_from_sqlite_state(&sqlite_state).ok()
                    })
                    .map(|settings| {
                        (
                            settings.minimize_to_tray_on_close,
                            settings.lightweight_on_close,
                        )
                    })
                    .unwrap_or((true, false));

                if minimize_to_tray {
                    // Tauri dispatches this app-level handler before window-level
                    // listeners, and the lightweight path destroys the window right
                    // here. The plugin's own CloseRequested listener would then read
                    // an already-destroyed window and lose the final size and
                    // maximized flag. Persist while the window is still alive.
                    use tauri_plugin_window_state::AppHandleExt;
                    if let Err(error) = app_handle.save_window_state(WINDOW_STATE_FLAGS) {
                        warn!("Failed to persist window state on close: {error}");
                    }

                    if lightweight_on_close {
                        // Destroy the window entirely to release WebView memory.
                        if let Err(e) = lightweight::enter_lightweight_mode(&app_handle) {
                            warn!("Failed to enter lightweight mode on close: {e}");
                        }
                    } else {
                        // Hide window instead of closing
                        if let Some(window) = main_window(&app_handle) {
                            let _ = window.hide();

                            // macOS: Switch to Accessory mode to hide from Dock
                            #[cfg(target_os = "macos")]
                            {
                                use tauri::ActivationPolicy;
                                let _ =
                                    app_handle.set_activation_policy(ActivationPolicy::Accessory);
                            }
                        }
                    }
                    // Prevent default close behavior
                    api.prevent_close();
                }
                // If minimize_to_tray is false, do nothing - window will close normally
            }
        })
        .invoke_handler(|invoke| {
            #[inline(never)]
            fn core_invoke_handler(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
                let handler: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = tauri::generate_handler![
                    // Common
                    open_folder,
                    open_existing_folder,
            set_window_background_color,
            // Runtime host
            host::get_runtime_capabilities,
            // System clipboard (Monaco context menu + editor clipboard service)
            clipboard::copy_text_to_clipboard,
            clipboard::read_clipboard_text,
            // Mini browser (relay dashboards / API balance)
            mini_browser::mini_browser_open,
            mini_browser::mini_browser_navigate,
            mini_browser::mini_browser_current_url,
            mini_browser::mini_browser_is_open,
            mini_browser::mini_browser_close,
            mini_browser::mini_browser_close_window,
            mini_browser::mini_browser_focus_window,
            mini_browser::mini_browser_list_windows,
            mini_browser::mini_browser_clear_profile,
            // Mini browser (embedded in the main window)
            mini_browser::mini_browser_open_embedded,
            mini_browser::mini_browser_set_bounds,
            mini_browser::mini_browser_set_visible,
            mini_browser::mini_browser_bounds,
            // Update
            update::check_for_updates,
            update::install_update,
            // Startup recovery (DB-free; usable when database is not opened)
            startup_recovery::get_startup_recovery,
            startup_recovery::get_startup_recovery_info,
            startup_recovery::continue_startup_without_pre_migration_backup,
            startup_recovery::exit_app,
            // Settings
            settings::get_settings,
            settings::save_settings,
            settings::set_ui_zoom,
            settings::get_session_detail_filters,
            settings::save_session_detail_filters,
            settings::get_gateway_usage_range,
            settings::save_gateway_usage_range,
            settings::get_gateway_dashboard_layout,
            settings::save_gateway_dashboard_layout,
            settings::reset_gateway_dashboard_layout,
            settings::get_provider_list_state,
            settings::save_provider_sort_mode,
            settings::save_provider_view_mode,
            settings::record_provider_last_used,
            settings::probe_manual_cli_version,
            settings::set_manual_cli_path,
            settings::detect_manual_cli_path,
            settings::normalize_backup_custom_entry_path,
            settings::list_backup_file_filter_path_options,
            settings::set_auto_launch,
            settings::get_auto_launch_status,
            settings::set_keep_awake,
            settings::restart_app,
            linux_webview::get_linux_webview_rendering,
            linux_webview::set_linux_webview_rendering,
            settings::test_proxy_connection,
            settings::list_proxy_profiles,
            settings::save_proxy_profile,
            settings::delete_proxy_profile,
            settings::toggle_proxy_profile,
            settings::test_proxy_profile,
            settings::test_proxy_draft,
            settings::save_proxy_test_url,
            settings::get_proxy_profile_references,
            // Proxy Gateway
            coding::proxy_gateway::proxy_gateway_get_settings,
            coding::proxy_gateway::proxy_gateway_get_privacy_settings,
            coding::proxy_gateway::proxy_gateway_update_privacy_settings,
            coding::proxy_gateway::proxy_gateway_preview_privacy,
            coding::proxy_gateway::proxy_gateway_preview_privacy_settings,
            coding::proxy_gateway::proxy_gateway_reveal_privacy_values,
            coding::proxy_gateway::proxy_gateway_get_privacy_model_status,
            coding::proxy_gateway::proxy_gateway_get_privacy_model_catalog,
            coding::proxy_gateway::proxy_gateway_download_privacy_model,
            coding::proxy_gateway::proxy_gateway_update_settings,
            coding::proxy_gateway::proxy_gateway_start,
            coding::proxy_gateway::proxy_gateway_stop,
            coding::proxy_gateway::proxy_gateway_restart,
            coding::proxy_gateway::proxy_gateway_status,
            coding::proxy_gateway::proxy_gateway_live_requests,
            coding::proxy_gateway::proxy_gateway_health_check,
            coding::proxy_gateway::proxy_gateway_check_port_available,
            coding::proxy_gateway::proxy_gateway_supported_cli_keys,
            coding::proxy_gateway::proxy_gateway_cli_statuses,
            coding::proxy_gateway::proxy_gateway_cli_status,
            coding::proxy_gateway::proxy_gateway_engage_single,
            coding::proxy_gateway::proxy_gateway_engage_failover,
            coding::proxy_gateway::proxy_gateway_engage_aggregate,
            coding::proxy_gateway::proxy_gateway_aggregate_draft,
            coding::proxy_gateway::proxy_gateway_save_aggregate_draft,
            coding::proxy_gateway::proxy_gateway_subagent_catalog,
            coding::proxy_gateway::proxy_gateway_disengage_failover,
            coding::proxy_gateway::proxy_gateway_restore_cli_direct,
            coding::proxy_gateway::proxy_gateway_switch_primary_provider,
            coding::proxy_gateway::proxy_gateway_begin_provider_write,
            coding::proxy_gateway::proxy_gateway_finish_provider_write,
            coding::proxy_gateway::proxy_gateway_stop_preflight,
            coding::proxy_gateway::proxy_gateway_request_logs,
            coding::proxy_gateway::proxy_gateway_request_log_detail,
            coding::proxy_gateway::proxy_gateway_export_request_log_detail,
            coding::proxy_gateway::proxy_gateway_usage_summary,
            coding::proxy_gateway::proxy_gateway_usage_summary_by_cli,
            coding::proxy_gateway::proxy_gateway_usage_trends,
            coding::proxy_gateway::proxy_gateway_provider_stats,
            coding::proxy_gateway::proxy_gateway_model_stats,
            coding::proxy_gateway::proxy_gateway_project_stats,
            coding::proxy_gateway::proxy_gateway_usage_tools,
            coding::proxy_gateway::proxy_gateway_diagnose_session_dedupe,
            coding::proxy_gateway::proxy_gateway_data_source_breakdown,
            coding::proxy_gateway::proxy_gateway_import_session_usage,
            coding::proxy_gateway::proxy_gateway_rebuild_session_usage,
            coding::proxy_gateway::proxy_gateway_start_session_usage_rebuild,
            coding::proxy_gateway::proxy_gateway_session_usage_rebuild_progress,
            coding::proxy_gateway::proxy_gateway_test_provider_model_connectivity,
            coding::proxy_gateway::get_model_pricing_list,
            coding::proxy_gateway::upsert_model_pricing,
            coding::proxy_gateway::delete_model_pricing,
            coding::proxy_gateway::fetch_remote_model_pricing,
            coding::proxy_gateway::proxy_gateway_model_health_entries,
            // Backup - Local
            settings::backup::backup_database,
            settings::backup::restore_database,
            settings::backup::restore::complete_pending_restore,
            settings::backup::restore::cancel_pending_restore,
            settings::backup::get_database_path,
            settings::backup::open_app_data_dir,
            // Backup - Settings (unified save across channels + encryption)
            settings::backup::save_backup_settings,
            settings::backup::get_backup_repository_settings,
            settings::backup::get_backup_encryption_status,
            // Backup - Repository (GitHub/Gitee)
            settings::backup::backup_to_repository,
            settings::backup::list_repository_backups,
            settings::backup::restore_from_repository,
            settings::backup::delete_repository_backup,
            settings::backup::test_backup_repository_connection,
            // Custom data directory (issue #345)
            app_paths::get_app_data_dir_info,
            app_paths::set_app_data_dir_override,
            // Backup - WebDAV
            settings::backup::backup_to_webdav,
            settings::backup::list_webdav_backups,
            settings::backup::restore_from_webdav,
            settings::backup::test_webdav_connection,
            settings::backup::delete_webdav_backup,
            // Claude Code
            coding::claude_code::list_claude_providers,
            coding::claude_code::create_claude_provider,
            coding::claude_code::update_claude_provider,
            coding::claude_code::delete_claude_provider,
            coding::claude_code::reorder_claude_providers,
            coding::claude_code::select_claude_provider,
            coding::claude_code::get_claude_config_path,
            coding::claude_code::get_claude_root_path_info,
            coding::claude_code::reveal_claude_config_folder,
            coding::claude_code::launch_claude_provider_cli,
            coding::claude_code::read_claude_settings,
            coding::claude_code::apply_claude_config,
            coding::claude_code::set_claude_paseo_model_sync_enabled,
            coding::claude_code::toggle_claude_code_provider_disabled,
            coding::claude_code::get_claude_common_config,
            coding::claude_code::extract_claude_common_config_from_current_file,
            coding::claude_code::save_claude_common_config,
            coding::claude_code::save_claude_local_config,
            coding::claude_code::list_claude_all_api_hub_providers,
            coding::claude_code::resolve_claude_all_api_hub_providers,
            coding::claude_code::list_claude_prompt_configs,
            coding::claude_code::create_claude_prompt_config,
            coding::claude_code::update_claude_prompt_config,
            coding::claude_code::delete_claude_prompt_config,
            coding::claude_code::disable_claude_prompt_config,
            coding::claude_code::apply_claude_prompt_config,
            coding::claude_code::reorder_claude_prompt_configs,
            coding::claude_code::save_claude_local_prompt_config,
            coding::claude_code::get_claude_plugin_status,
            coding::claude_code::apply_claude_plugin_config,
            coding::claude_code::get_claude_plugin_runtime_status,
            coding::claude_code::list_claude_installed_plugins,
            coding::claude_code::list_claude_known_marketplaces,
            coding::claude_code::list_claude_marketplace_plugins,
            coding::claude_code::add_claude_marketplace,
            coding::claude_code::update_claude_marketplace,
            coding::claude_code::set_claude_marketplace_auto_update,
            coding::claude_code::remove_claude_marketplace,
            coding::claude_code::install_claude_plugin_user_scope,
            coding::claude_code::enable_claude_plugin_user_scope,
            coding::claude_code::disable_claude_plugin_user_scope,
            coding::claude_code::set_claude_plugins_user_scope_enabled,
            coding::claude_code::update_claude_plugin_user_scope,
            coding::claude_code::uninstall_claude_plugin_user_scope,
            coding::claude_code::get_claude_onboarding_status,
            coding::claude_code::apply_claude_onboarding_skip,
            coding::claude_code::clear_claude_onboarding_skip,
            // Claude Desktop
            coding::claude_desktop::get_claude_desktop_paths,
            coding::claude_desktop::get_claude_desktop_status,
            coding::claude_desktop::get_claude_desktop_preview,
            coding::claude_desktop::list_claude_desktop_providers,
            coding::claude_desktop::create_claude_desktop_provider,
            coding::claude_desktop::update_claude_desktop_provider,
            coding::claude_desktop::toggle_claude_desktop_provider_disabled,
            coding::claude_desktop::delete_claude_desktop_provider,
            coding::claude_desktop::reorder_claude_desktop_providers,
            coding::claude_desktop::select_claude_desktop_provider,
            coding::claude_desktop::apply_claude_desktop_provider,
            coding::claude_desktop::get_claude_desktop_common_config,
            coding::claude_desktop::save_claude_desktop_common_config,
            coding::claude_desktop::import_claude_desktop_providers_from_claude,
            coding::claude_desktop::list_claude_desktop_prompt_configs,
            coding::claude_desktop::create_claude_desktop_prompt_config,
            coding::claude_desktop::update_claude_desktop_prompt_config,
            coding::claude_desktop::delete_claude_desktop_prompt_config,
            coding::claude_desktop::disable_claude_desktop_prompt_config,
            coding::claude_desktop::apply_claude_desktop_prompt_config,
            coding::claude_desktop::reorder_claude_desktop_prompt_configs,
            coding::claude_desktop::save_claude_desktop_local_prompt_config,
            coding::claude_desktop::list_claude_desktop_all_api_hub_providers,
            coding::claude_desktop::resolve_claude_desktop_all_api_hub_providers,
            // Hermes
            coding::hermes::get_hermes_root_path_info,
            coding::hermes::get_hermes_settings_config,
            coding::hermes::save_hermes_settings_config,
            coding::hermes::read_hermes_runtime_config,
            coding::hermes::save_hermes_models_provider,
            coding::hermes::reorder_hermes_providers,
            coding::hermes::delete_hermes_runtime_provider,
            coding::hermes::save_hermes_model_settings,
            coding::hermes::save_hermes_other_settings,
            coding::hermes::get_hermes_memory,
            coding::hermes::set_hermes_memory,
            coding::hermes::get_hermes_memory_limits,
            coding::hermes::set_hermes_memory_enabled,
            coding::hermes::list_hermes_prompt_configs,
            coding::hermes::create_hermes_prompt_config,
            coding::hermes::update_hermes_prompt_config,
            coding::hermes::delete_hermes_prompt_config,
            coding::hermes::disable_hermes_prompt_config,
            coding::hermes::apply_hermes_prompt_config,
            coding::hermes::reorder_hermes_prompt_configs,
            coding::hermes::save_hermes_local_prompt_config,
            coding::hermes::open_hermes_web_ui,
            coding::hermes::launch_hermes_dashboard,
            coding::hermes::list_hermes_all_api_hub_providers,
            coding::hermes::resolve_hermes_all_api_hub_providers,
            coding::dsh::get_dsh_path_info,
            coding::dsh::get_dsh_settings_config,
            coding::dsh::save_dsh_settings_config,
            coding::dsh::read_dsh_runtime_config,
            coding::dsh::save_dsh_models_provider,
            coding::dsh::reorder_dsh_providers,
            coding::dsh::delete_dsh_runtime_provider,
            coding::dsh::save_dsh_model_settings,
            coding::dsh::save_dsh_credential,
            coding::dsh::delete_dsh_credential,
            coding::dsh::get_dsh_credential_value,
            coding::dsh::save_dsh_other_settings,
            coding::dsh::list_dsh_prompt_configs,
            coding::dsh::create_dsh_prompt_config,
            coding::dsh::update_dsh_prompt_config,
            coding::dsh::delete_dsh_prompt_config,
            coding::dsh::disable_dsh_prompt_config,
            coding::dsh::apply_dsh_prompt_config,
            coding::dsh::reorder_dsh_prompt_configs,
            coding::dsh::save_dsh_local_prompt_config,
            coding::dsh::list_dsh_all_api_hub_providers,
            coding::dsh::resolve_dsh_all_api_hub_providers,
            coding::dsh::open_dsh_web_ui,
            coding::dsh::launch_dsh_dashboard,
            coding::dsh::check_dsh_agent_instructions,
            coding::dsh::enable_dsh_agent_instructions,
            // Preset Models
            coding::preset_models::fetch_remote_preset_models,
            coding::preset_models::load_cached_preset_models,
            coding::preset_models::fetch_remote_non_chat_preset_models,
            coding::preset_models::load_cached_non_chat_preset_models,
            coding::preset_models::get_models_dev_catalog_status,
            coding::preset_models::load_models_dev_catalog_presets,
            coding::preset_models::refresh_models_dev_catalog,
            // Gateway Provider Profiles
            coding::proxy_gateway::provider_profiles::fetch_remote_gateway_provider_profiles,
            coding::proxy_gateway::provider_profiles::load_cached_gateway_provider_profiles,
            // OpenCode
            coding::open_code::get_opencode_config_path,
            coding::open_code::get_opencode_v2_config_mode,
            coding::open_code::set_opencode_v2_config_mode,
            coding::open_code::get_opencode_config_path_info,
            coding::open_code::read_opencode_config,
            coding::open_code::get_opencode_preview,
            coding::open_code::save_opencode_auth_config,
            coding::open_code::save_opencode_config,
            coding::open_code::list_opencode_markdown_agents,
            coding::open_code::save_opencode_markdown_agent,
            coding::open_code::delete_opencode_markdown_agent,
            coding::open_code::get_opencode_common_config,
            coding::open_code::save_opencode_common_config,
            coding::open_code::get_opencode_runtime_status,
            coding::open_code::restart_opencode_runtime,
            coding::open_code::set_opencode_runtime_restart_mode,
            coding::open_code::fetch_provider_models,
            coding::open_code::get_opencode_free_models,
            coding::open_code::get_provider_models,
            coding::open_code::get_opencode_unified_models,
            coding::open_code::get_opencode_auth_providers,
            coding::open_code::get_opencode_auth_config_path,
            coding::open_code::backup_opencode_config,
            coding::open_code::test_provider_model_connectivity,
            coding::open_code::list_opencode_favorite_plugins,
            coding::open_code::add_opencode_favorite_plugin,
            coding::open_code::delete_opencode_favorite_plugin,
            coding::open_code::list_opencode_favorite_providers,
            coding::open_code::upsert_opencode_favorite_provider,
            coding::open_code::delete_opencode_favorite_provider,
            coding::open_code::list_opencode_all_api_hub_providers,
            coding::open_code::resolve_opencode_all_api_hub_providers,
            coding::open_code::list_opencode_prompt_configs,
            coding::open_code::create_opencode_prompt_config,
            coding::open_code::update_opencode_prompt_config,
            coding::open_code::delete_opencode_prompt_config,
            coding::open_code::disable_opencode_prompt_config,
            coding::open_code::apply_opencode_prompt_config,
            coding::open_code::reorder_opencode_prompt_configs,
            coding::open_code::save_opencode_local_prompt_config,
            coding::session_manager::list_tool_sessions,
            coding::session_manager::list_tool_session_paths,
            coding::session_manager::get_tool_session_detail,
            coding::session_manager::list_tool_session_subagents,
            coding::session_manager::get_tool_subagent_session_detail,
            coding::session_manager::delete_tool_session,
            coding::session_manager::delete_tool_sessions,
            coding::session_manager::preview_codex_session_cleanup,
            coding::session_manager::scan_codex_scratch_residue,
            coding::session_manager::clean_codex_scratch_residue,
            coding::session_manager::export_tool_session,
            coding::session_manager::export_tool_sessions,
            coding::session_manager::import_tool_session,
            coding::session_manager::rename_tool_session,
            coding::all_api_hub::has_all_api_hub_extension,
            coding::all_api_hub::get_all_api_hub_provider_models,
            coding::cc_switch::has_cc_switch_db,
            coding::cc_switch::list_cc_switch_providers,
            coding::deeplink::mark_deeplink_frontend_ready,
            coding::deeplink::import_from_deeplink_unified,
            coding::deeplink::preview_deeplink_import,
            coding::deeplink::get_provider_share_defaults,
            // Magic Context
            coding::magic_context::read_magic_context_config,
            coding::magic_context::save_magic_context_config,
            coding::magic_context::create_magic_context_config,
            coding::magic_context::run_magic_context_doctor,
            // Codex
            coding::codex::get_codex_config_dir_path,
            coding::codex::launch_codex_provider_cli,
            coding::codex::get_codex_daemon_status,
            coding::codex::restart_codex_daemon,
            // Shared desktop app control (Claude Desktop / Antigravity)
            coding::desktop_app::get_desktop_app_status,
            coding::desktop_app::restart_desktop_app,
            coding::codex::get_codex_root_path_info,
            coding::codex::get_codex_history_sync_status,
            coding::codex::get_codex_history_legacy_hint,
            coding::codex::backup_codex_history,
            coding::codex::sync_codex_history,
            coding::codex::restore_latest_codex_history_backup,
            coding::codex::set_codex_unified_session_history,
            coding::codex::set_codex_preserve_official_auth_on_switch,
            coding::codex::set_codex_daemon_restart_mode,
            coding::codex::set_codex_paseo_model_sync_enabled,
            coding::codex::has_codex_unified_history_backup,
            coding::codex::restore_codex_unified_session_history,
            coding::codex::get_codex_config_file_path,
            coding::codex::get_codex_plugin_runtime_status,
            coding::codex::list_codex_installed_plugins,
            coding::codex::list_codex_marketplaces,
            coding::codex::list_codex_marketplace_plugins,
            coding::codex::list_codex_plugin_workspace_roots,
            coding::codex::add_codex_plugin_workspace_root,
            coding::codex::remove_codex_plugin_workspace_root,
            coding::codex::install_codex_plugin,
            coding::codex::enable_codex_plugin,
            coding::codex::disable_codex_plugin,
            coding::codex::set_codex_installed_plugins_enabled,
            coding::codex::uninstall_codex_plugin,
            coding::codex::enable_codex_plugins_feature,
            coding::codex::reveal_codex_config_folder,
            coding::codex::memories::list_codex_memories,
            coding::codex::memories::read_codex_memory_file,
            coding::codex::memories::write_codex_memory_file,
            coding::codex::memories::rename_codex_memory_entry,
            coding::codex::memories::delete_codex_memory_entries,
            coding::codex::memories::clear_codex_memories,
            coding::codex::memories::reveal_codex_memories_folder,
            coding::codex::list_codex_providers,
            coding::codex::list_codex_official_accounts,
            coding::codex::start_codex_official_account_oauth,
            coding::codex::cancel_codex_official_account_oauth,
            coding::codex::start_codex_official_account_device_auth,
            coding::codex::cancel_codex_official_account_device_auth,
            coding::codex::save_codex_official_local_account,
            coding::codex::import_codex_official_account_auth_json,
            coding::codex::apply_codex_official_account,
            coding::codex::delete_codex_official_account,
            coding::codex::refresh_codex_official_account_limits,
            coding::codex::copy_codex_official_account_token,
            coding::codex::fetch_codex_official_models,
            coding::codex::create_codex_provider,
            coding::codex::update_codex_provider,
            coding::codex::delete_codex_provider,
            coding::codex::reorder_codex_providers,
            coding::codex::select_codex_provider,
            coding::codex::toggle_codex_provider_disabled,
            coding::codex::read_codex_settings,
            coding::codex::get_codex_common_config,
            coding::codex::extract_codex_common_config_from_current_file,
            coding::codex::save_codex_common_config,
            coding::codex::save_codex_local_config,
            coding::codex::list_codex_all_api_hub_providers,
            coding::codex::resolve_codex_all_api_hub_providers,
            coding::codex::list_codex_prompt_configs,
            coding::codex::create_codex_prompt_config,
            coding::codex::update_codex_prompt_config,
            coding::codex::delete_codex_prompt_config,
            coding::codex::disable_codex_prompt_config,
            coding::codex::apply_codex_prompt_config,
            coding::codex::reorder_codex_prompt_configs,
            coding::codex::save_codex_local_prompt_config,
            // Grok CLI
            coding::grok::get_grok_config_dir_path,
            coding::grok::get_grok_root_path_info,
            coding::grok::get_grok_config_file_path,
            coding::grok::reveal_grok_config_folder,
            coding::grok::fetch_grok_official_models,
            coding::grok::read_grok_settings,
            coding::grok::list_grok_providers,
            coding::grok::create_grok_provider,
            coding::grok::update_grok_provider,
            coding::grok::delete_grok_provider,
            coding::grok::reorder_grok_providers,
            coding::grok::select_grok_provider,
            coding::grok::toggle_grok_provider_disabled,
            coding::grok::save_grok_local_config,
            coding::grok::list_grok_all_api_hub_providers,
            coding::grok::resolve_grok_all_api_hub_providers,
            coding::grok::get_grok_common_config,
            coding::grok::extract_grok_common_config_from_current_file,
            coding::grok::save_grok_common_config,
            coding::grok::list_grok_prompt_configs,
            coding::grok::create_grok_prompt_config,
            coding::grok::update_grok_prompt_config,
            coding::grok::delete_grok_prompt_config,
            coding::grok::disable_grok_prompt_config,
            coding::grok::apply_grok_prompt_config,
            coding::grok::reorder_grok_prompt_configs,
            coding::grok::save_grok_local_prompt_config,
            coding::grok::start_grok_official_account_device_auth,
            coding::grok::cancel_grok_official_account_device_auth,
            coding::grok::get_grok_official_account_auth_status,
            coding::grok::list_grok_official_accounts,
            coding::grok::save_grok_official_local_account,
            coding::grok::apply_grok_official_account,
            coding::grok::refresh_grok_official_account,
            coding::grok::refresh_grok_official_account_limits,
            coding::grok::delete_grok_official_account,
            coding::grok::logout_grok_official_runtime,
            coding::grok::get_grok_plugin_runtime_status,
            coding::grok::list_grok_installed_plugins,
            coding::grok::list_grok_marketplaces,
            coding::grok::list_grok_marketplace_plugins,
            coding::grok::list_grok_plugin_workspace_roots,
            coding::grok::add_grok_plugin_workspace_root,
            coding::grok::remove_grok_plugin_workspace_root,
            coding::grok::install_grok_plugin,
            coding::grok::enable_grok_plugin,
            coding::grok::disable_grok_plugin,
            coding::grok::uninstall_grok_plugin,
            coding::grok::update_grok_plugin,
            coding::grok::get_grok_plugin_details,
            coding::grok::validate_grok_plugin,
            coding::grok::update_grok_plugin_marketplace,
            coding::grok::set_grok_installed_plugins_enabled,
            // Kimi Code CLI
            coding::kimi::get_kimi_root_path_info,
            coding::kimi::get_kimi_config_file_path,
            coding::kimi::reveal_kimi_config_folder,
            coding::kimi::read_kimi_settings,
            coding::kimi::list_kimi_providers,
            coding::kimi::create_kimi_provider,
            coding::kimi::update_kimi_provider,
            coding::kimi::delete_kimi_provider,
            coding::kimi::reorder_kimi_providers,
            coding::kimi::toggle_kimi_provider_disabled,
            coding::kimi::select_kimi_provider,
            coding::kimi::get_kimi_common_config,
            coding::kimi::get_kimi_preset_models,
            coding::kimi::extract_kimi_common_config_from_current_file,
            coding::kimi::save_kimi_common_config,
            coding::kimi::save_kimi_local_config,
            coding::kimi::list_kimi_prompt_configs,
            coding::kimi::create_kimi_prompt_config,
            coding::kimi::update_kimi_prompt_config,
            coding::kimi::delete_kimi_prompt_config,
            coding::kimi::save_kimi_local_prompt_config,
            coding::kimi::disable_kimi_prompt_config,
            coding::kimi::apply_kimi_prompt_config,
            coding::kimi::reorder_kimi_prompt_configs,
            coding::kimi::start_kimi_official_account_device_auth,
            coding::kimi::cancel_kimi_official_account_device_auth,
            coding::kimi::get_kimi_official_account_auth_status,
            coding::kimi::list_kimi_official_accounts,
            coding::kimi::save_kimi_official_local_account,
            coding::kimi::apply_kimi_official_account,
            coding::kimi::delete_kimi_official_account,
            coding::kimi::list_kimi_plugins,
            // WorkBuddy desktop
            coding::workbuddy::get_workbuddy_default_config_dir,
            coding::workbuddy::get_workbuddy_config_dir_without_db,
            coding::workbuddy::get_workbuddy_path_info,
            coding::workbuddy::get_workbuddy_settings_config,
            coding::workbuddy::save_workbuddy_settings_config,
            coding::workbuddy::read_workbuddy_runtime_config,
            coding::workbuddy::read_workbuddy_models_file,
            coding::workbuddy::save_workbuddy_model,
            coding::workbuddy::delete_workbuddy_model,
            coding::workbuddy::delete_workbuddy_provider,
            // CodeBuddy Code CLI
            coding::codebuddy::get_codebuddy_default_config_dir,
            coding::codebuddy::get_codebuddy_config_dir_without_db,
            coding::codebuddy::get_codebuddy_path_info,
            coding::codebuddy::get_codebuddy_settings_config,
            coding::codebuddy::save_codebuddy_settings_config,
            coding::codebuddy::read_codebuddy_settings_file,
            coding::codebuddy::read_codebuddy_models_file,
            coding::codebuddy::read_codebuddy_runtime_config,
            coding::codebuddy::save_codebuddy_model,
            coding::codebuddy::delete_codebuddy_model,
            coding::codebuddy::delete_codebuddy_provider,
            coding::codebuddy::list_codebuddy_prompt_configs,
            coding::codebuddy::create_codebuddy_prompt_config,
            coding::codebuddy::update_codebuddy_prompt_config,
            coding::codebuddy::delete_codebuddy_prompt_config,
            coding::codebuddy::apply_codebuddy_prompt_config,
            coding::codebuddy::save_codebuddy_local_prompt_config,
            coding::codebuddy::disable_codebuddy_prompt_config,
            coding::codebuddy::reorder_codebuddy_prompt_configs,
            // Gemini CLI
            coding::gemini_cli::get_gemini_cli_config_path,
            coding::gemini_cli::get_gemini_cli_root_path_info,
            coding::gemini_cli::reveal_gemini_cli_config_folder,
            coding::gemini_cli::read_gemini_cli_settings,
            coding::gemini_cli::list_gemini_cli_providers,
            coding::gemini_cli::create_gemini_cli_provider,
            coding::gemini_cli::update_gemini_cli_provider,
            coding::gemini_cli::delete_gemini_cli_provider,
            coding::gemini_cli::reorder_gemini_cli_providers,
            coding::gemini_cli::select_gemini_cli_provider,
            coding::gemini_cli::toggle_gemini_cli_provider_disabled,
            coding::gemini_cli::get_gemini_cli_common_config,
            coding::gemini_cli::extract_gemini_cli_common_config_from_current_file,
            coding::gemini_cli::save_gemini_cli_common_config,
            coding::gemini_cli::save_gemini_cli_local_config,
            coding::gemini_cli::fetch_gemini_cli_official_models,
            coding::gemini_cli::list_gemini_cli_prompt_configs,
            coding::gemini_cli::create_gemini_cli_prompt_config,
            coding::gemini_cli::update_gemini_cli_prompt_config,
            coding::gemini_cli::delete_gemini_cli_prompt_config,
            coding::gemini_cli::disable_gemini_cli_prompt_config,
            coding::gemini_cli::apply_gemini_cli_prompt_config,
            coding::gemini_cli::reorder_gemini_cli_prompt_configs,
            coding::gemini_cli::save_gemini_cli_local_prompt_config,
            coding::gemini_cli::list_gemini_cli_official_accounts,
            coding::gemini_cli::start_gemini_cli_official_account_oauth,
            coding::gemini_cli::save_gemini_cli_official_local_account,
            coding::gemini_cli::apply_gemini_cli_official_account,
            coding::gemini_cli::delete_gemini_cli_official_account,
            coding::gemini_cli::refresh_gemini_cli_official_account_limits,
            coding::gemini_cli::copy_gemini_cli_official_account_token,
            // ZCode
            coding::zcode::get_zcode_config_file_path,
            coding::zcode::get_zcode_root_path_info,
            coding::zcode::reveal_zcode_config_folder,
            coding::zcode::read_zcode_settings,
            coding::zcode::get_zcode_generation_status,
            coding::zcode::get_zcode_common_config,
            coding::zcode::save_zcode_common_config,
            coding::zcode::read_zcode_cli_config,
            coding::zcode::save_zcode_cli_config,
            coding::zcode::get_zcode_preview,
            coding::zcode::save_zcode_official_account_index,
            coding::zcode::save_zcode_provider,
            coding::zcode::delete_zcode_provider_from_file,
            coding::zcode::select_zcode_provider,
            coding::zcode::list_zcode_provider_templates,
            coding::zcode::list_zcode_providers,
            coding::zcode::create_zcode_provider,
            coding::zcode::update_zcode_provider,
            coding::zcode::delete_zcode_provider,
            coding::zcode::reorder_zcode_providers,
            coding::zcode::toggle_zcode_provider_disabled,
            coding::zcode::list_zcode_prompt_configs,
            coding::zcode::create_zcode_prompt_config,
            coding::zcode::update_zcode_prompt_config,
            coding::zcode::delete_zcode_prompt_config,
            coding::zcode::apply_zcode_prompt_config,
            coding::zcode::disable_zcode_prompt_config,
            coding::zcode::reorder_zcode_prompt_configs,
            coding::zcode::save_zcode_local_prompt_config,
            coding::zcode::list_zcode_all_api_hub_providers,
            coding::zcode::resolve_zcode_all_api_hub_providers,
            coding::zcode::official_accounts::list_zcode_official_accounts,
            coding::zcode::official_accounts::save_zcode_official_local_account,
            coding::zcode::official_accounts::apply_zcode_official_account,
            coding::zcode::official_accounts::delete_zcode_official_account,
            coding::zcode::official_accounts::start_zcode_official_account_oauth,
            coding::zcode::official_accounts::cancel_zcode_official_account_oauth,
            // Pi
            coding::pi::get_pi_root_path_info,
            coding::pi::get_pi_settings_config,
            coding::pi::save_pi_settings_config,
            coding::pi::read_pi_runtime_config,
            coding::pi::save_pi_model_settings,
            coding::pi::save_pi_other_settings,
            coding::pi::save_pi_auth_provider,
            coding::pi::save_pi_models_provider,
            coding::pi::reorder_pi_providers,
            coding::pi::delete_pi_runtime_provider,
            coding::pi::list_pi_extensions,
            coding::pi::install_pi_extension,
            coding::pi::uninstall_pi_extension,
            coding::pi::update_pi_extensions,
            coding::pi::set_pi_extension_enabled,
            coding::pi::list_pi_prompt_configs,
            coding::pi::create_pi_prompt_config,
            coding::pi::update_pi_prompt_config,
            coding::pi::delete_pi_prompt_config,
            coding::pi::disable_pi_prompt_config,
            coding::pi::apply_pi_prompt_config,
            coding::pi::reorder_pi_prompt_configs,
            coding::pi::save_pi_local_prompt_config,
            // Oh My Pi
            coding::oh_my_pi::get_omp_root_path_info,
            coding::oh_my_pi::list_omp_codex_accounts,
            coding::oh_my_pi::get_omp_codex_account_usage,
            coding::oh_my_pi::import_omp_codex_account,
            coding::oh_my_pi::switch_omp_codex_account,
            coding::oh_my_pi::get_omp_settings_config,
            coding::oh_my_pi::save_omp_settings_config,
            coding::oh_my_pi::read_omp_runtime_config,
            coding::oh_my_pi::refresh_omp_codex_catalog,
            coding::oh_my_pi::save_omp_model_settings,
            coding::oh_my_pi::save_omp_other_settings,
            coding::oh_my_pi::save_omp_models_provider,
            coding::oh_my_pi::reorder_omp_providers,
            coding::oh_my_pi::delete_omp_runtime_provider,
            coding::oh_my_pi::list_omp_agents,
            coding::oh_my_pi::save_omp_agent,
            coding::oh_my_pi::delete_omp_agent,
            coding::oh_my_pi::list_omp_agents_configs,
            coding::oh_my_pi::create_omp_agents_config,
            coding::oh_my_pi::update_omp_agents_config,
            coding::oh_my_pi::delete_omp_agents_config,
            coding::oh_my_pi::apply_omp_agents_config,
            coding::oh_my_pi::clear_omp_agents_applied_config,
            coding::oh_my_pi::toggle_omp_agents_config_disabled,
            coding::oh_my_pi::reorder_omp_agents_configs,
            coding::oh_my_pi::list_omp_extensions,
            coding::oh_my_pi::install_omp_extension,
            coding::oh_my_pi::uninstall_omp_extension,
            coding::oh_my_pi::update_omp_extensions,
            coding::oh_my_pi::list_omp_prompt_configs,
            coding::oh_my_pi::create_omp_prompt_config,
            coding::oh_my_pi::update_omp_prompt_config,
            coding::oh_my_pi::delete_omp_prompt_config,
            coding::oh_my_pi::disable_omp_prompt_config,
            coding::oh_my_pi::apply_omp_prompt_config,
            coding::oh_my_pi::reorder_omp_prompt_configs,
            coding::oh_my_pi::save_omp_local_prompt_config,
            // OmO Native (the standalone `omo` binary / senpi engine)
            coding::omo_native::get_omo_native_root_path_info,
            coding::omo_native::get_omo_native_settings_config,
            coding::omo_native::save_omo_native_settings_config,
            coding::omo_native::read_omo_native_runtime_config,
            coding::omo_native::save_omo_native_model_settings,
            coding::omo_native::get_omo_native_cli_info,
            coding::omo_native::list_omo_native_agents_configs,
            coding::omo_native::create_omo_native_agents_config,
            coding::omo_native::update_omo_native_agents_config,
            coding::omo_native::delete_omo_native_agents_config,
            coding::omo_native::reorder_omo_native_agents_configs,
            coding::omo_native::toggle_omo_native_agents_config_disabled,
            coding::omo_native::apply_omo_native_agents_config,
            coding::omo_native::clear_omo_native_applied_config,
            coding::omo_native::save_omo_native_local_config,
            coding::omo_native::list_omo_native_builtin_agents,
            coding::omo_native::list_omo_native_builtin_categories,
            coding::omo_native::list_omo_native_model_profiles,
            coding::omo_native::list_omo_native_providers,
            coding::omo_native::save_omo_native_provider,
            coding::omo_native::reorder_omo_native_providers,
            coding::omo_native::delete_omo_native_provider,
            coding::omo_native::save_omo_native_other_config,
            coding::omo_native::save_omo_native_other_settings,
            coding::omo_native::list_omo_native_builtin_providers,
            coding::omo_native::save_omo_native_auth_config,
            coding::omo_native::list_omo_native_mcp_servers,
            coding::omo_native::save_omo_native_mcp_server,
            coding::omo_native::delete_omo_native_mcp_server,
            coding::omo_native::list_omo_native_extensions,
            coding::omo_native::install_omo_native_extension,
            coding::omo_native::uninstall_omo_native_extension,
            coding::omo_native::update_omo_native_extensions,
            coding::omo_native::set_omo_native_extension_enabled,
            coding::omo_native::list_omo_native_prompt_configs,
            coding::omo_native::create_omo_native_prompt_config,
            coding::omo_native::update_omo_native_prompt_config,
            coding::omo_native::delete_omo_native_prompt_config,
            coding::omo_native::apply_omo_native_prompt_config,
            coding::omo_native::disable_omo_native_prompt_config,
            coding::omo_native::reorder_omo_native_prompt_configs,
            coding::omo_native::save_omo_native_local_prompt_config,
            // OpenClaw
            coding::open_claw::get_openclaw_config_path,
            coding::open_claw::get_openclaw_config_path_info,
            coding::open_claw::read_openclaw_config,
            coding::open_claw::save_openclaw_config,
            coding::open_claw::backup_openclaw_config,
            coding::open_claw::scan_openclaw_config_health,
            coding::open_claw::get_openclaw_common_config,
            coding::open_claw::save_openclaw_common_config,
            coding::open_claw::get_openclaw_agents_defaults,
            coding::open_claw::set_openclaw_agents_defaults,
            coding::open_claw::get_openclaw_env,
            coding::open_claw::set_openclaw_env,
            coding::open_claw::get_openclaw_tools,
            coding::open_claw::set_openclaw_tools,
            coding::open_claw::list_openclaw_all_api_hub_providers,
            coding::open_claw::resolve_openclaw_all_api_hub_providers,
            coding::open_claw::open_openclaw_web_ui,
            coding::open_claw::launch_openclaw_gateway,
            // Tray
            tray::refresh_tray_menu,
            tray::take_pending_tray_navigation,
            // Oh My OpenAgent
            coding::oh_my_openagent::list_oh_my_openagent_configs,
            coding::oh_my_openagent::create_oh_my_openagent_config,
            coding::oh_my_openagent::update_oh_my_openagent_config,
            coding::oh_my_openagent::delete_oh_my_openagent_config,
            coding::oh_my_openagent::clear_oh_my_openagent_applied_config,
            coding::oh_my_openagent::apply_oh_my_openagent_config,
            coding::oh_my_openagent::reorder_oh_my_openagent_configs,
            coding::oh_my_openagent::toggle_oh_my_openagent_config_disabled,
            coding::oh_my_openagent::get_oh_my_openagent_config_path_info,
            coding::oh_my_openagent::get_oh_my_openagent_global_config,
            coding::oh_my_openagent::save_oh_my_openagent_global_config,
            coding::oh_my_openagent::check_oh_my_openagent_config_exists,
            coding::oh_my_openagent::save_oh_my_openagent_local_config,
            coding::oh_my_openagent::get_oh_my_openagent_upgrade_status,
            coding::oh_my_openagent::upgrade_oh_my_openagent_legacy_setup,
            // Oh My OpenCode Slim
            coding::oh_my_opencode_slim::list_oh_my_opencode_slim_configs,
            coding::oh_my_opencode_slim::create_oh_my_opencode_slim_config,
            coding::oh_my_opencode_slim::update_oh_my_opencode_slim_config,
            coding::oh_my_opencode_slim::delete_oh_my_opencode_slim_config,
            coding::oh_my_opencode_slim::clear_oh_my_opencode_slim_applied_config,
            coding::oh_my_opencode_slim::apply_oh_my_opencode_slim_config,
            coding::oh_my_opencode_slim::reorder_oh_my_opencode_slim_configs,
            coding::oh_my_opencode_slim::toggle_oh_my_opencode_slim_config_disabled,
            coding::oh_my_opencode_slim::get_oh_my_opencode_slim_config_path_info,
            coding::oh_my_opencode_slim::get_oh_my_opencode_slim_global_config,
            coding::oh_my_opencode_slim::save_oh_my_opencode_slim_global_config,
            coding::oh_my_opencode_slim::check_oh_my_opencode_slim_config_exists,
            coding::oh_my_opencode_slim::save_oh_my_opencode_slim_local_config,
            // WSL Sync
            coding::wsl::wsl_detect,
            coding::wsl::wsl_check_distro,
            coding::wsl::wsl_get_distro_state,
            coding::wsl::wsl_get_config,
            coding::wsl::wsl_save_config,
            coding::wsl::wsl_set_skills_sync_filter,
            coding::wsl::wsl_set_mcp_sync_filter,
            coding::wsl::wsl_add_file_mapping,
            coding::wsl::wsl_update_file_mapping,
            coding::wsl::wsl_delete_file_mapping,
            coding::wsl::wsl_reset_file_mappings,
            coding::wsl::wsl_sync,
            coding::wsl::wsl_get_status,
            coding::wsl::wsl_test_path,
            coding::wsl::wsl_get_default_mappings,
            coding::wsl::wsl_open_terminal,
            coding::wsl::wsl_open_folder,
            // SSH Sync
            coding::ssh::ssh_test_connection,
            coding::ssh::ssh_get_config,
            coding::ssh::ssh_save_config,
            coding::ssh::ssh_set_claude_root_permission_fix,
            coding::ssh::ssh_set_skills_sync_filter,
            coding::ssh::ssh_set_mcp_sync_filter,
            coding::ssh::ssh_list_connections,
            coding::ssh::ssh_create_connection,
            coding::ssh::ssh_update_connection,
            coding::ssh::ssh_delete_connection,
            coding::ssh::ssh_set_active_connection,
            coding::ssh::ssh_add_file_mapping,
            coding::ssh::ssh_update_file_mapping,
            coding::ssh::ssh_delete_file_mapping,
            coding::ssh::ssh_reset_file_mappings,
            coding::ssh::ssh_sync,
            coding::ssh::ssh_get_status,
            coding::ssh::ssh_test_local_path,
            coding::ssh::ssh_get_default_mappings,
            // Skills Hub
            coding::skills::skills_get_tool_status,
            coding::skills::skills_get_central_repo_path,
            coding::skills::skills_set_central_repo_path,
            coding::skills::skills_get_default_central_repo_path,
            coding::skills::skills_get_central_repo_path_status,
            coding::skills::skills_preview_central_repo_path,
            coding::skills::skills_apply_central_repo_path_change,
            coding::skills::skills_scan_central_repo,
            coding::skills::skills_adopt_central_repo_skills,
            coding::skills::skills_repair_central_repo_skill,
            coding::skills::skills_get_managed_skills,
            coding::skills::skills_install_local,
            coding::skills::skills_list_local_skills,
            coding::skills::skills_install_local_selection,
            coding::skills::skills_install_git,
            coding::skills::skills_list_git_skills,
            coding::skills::skills_install_git_selection,
            coding::skills::skills_sync_to_tool,
            coding::skills::skills_unsync_from_tool,
            coding::skills::skills_update_managed,
            coding::skills::skills_update_all,
            coding::skills::skills_get_auto_update,
            coding::skills::skills_set_auto_update,
            coding::skills::skills_preview_auto_update_schedule,
            coding::skills::skills_get_auto_sync_sources,
            coding::skills::skills_get_auto_sync,
            coding::skills::skills_set_auto_sync,
            coding::skills::skills_add_auto_sync_dir,
            coding::skills::skills_remove_auto_sync_dir,
            coding::skills::skills_run_auto_sync,
            coding::skills::skills_delete_managed,
            coding::skills::skills_get_onboarding_plan,
            coding::skills::skills_import_existing,
            coding::skills::skills_get_git_cache_cleanup_days,
            coding::skills::skills_set_git_cache_cleanup_days,
            coding::skills::skills_get_git_cache_ttl_secs,
            coding::skills::skills_clear_git_cache,
            coding::skills::skills_get_git_cache_path,
            coding::skills::skills_get_preferred_tools,
            coding::skills::skills_set_preferred_tools,
            coding::skills::skills_get_limit_add_more_to_preferred_tools,
            coding::skills::skills_set_limit_add_more_to_preferred_tools,
            coding::skills::skills_get_show_in_tray,
            coding::skills::skills_set_show_in_tray,
            coding::skills::skills_get_default_view_mode,
            coding::skills::skills_set_default_view_mode,
            coding::skills::skills_get_group_mode,
            coding::skills::skills_set_group_mode,
            // Skills Hub - Custom Tools
            coding::skills::skills_get_custom_tools,
            coding::skills::skills_add_custom_tool,
            coding::skills::skills_remove_custom_tool,
            coding::skills::skills_check_custom_tool_path,
            coding::skills::skills_create_custom_tool_path,
            // Skills Hub - Skill Repos
            coding::skills::skills_get_repos,
            coding::skills::skills_add_repo,
            coding::skills::skills_remove_repo,
            coding::skills::skills_init_default_repos,
            // Skills Hub - Reorder
            coding::skills::skills_reorder,
            coding::skills::skills_get_groups,
            coding::skills::skills_save_group,
            coding::skills::skills_delete_group,
            coding::skills::skills_update_metadata,
            coding::skills::skills_batch_update_group,
            coding::skills::skills_set_management_enabled,
            coding::skills::skills_export_inventory,
            coding::skills::skills_export_inventory_file,
            coding::skills::skills_preview_inventory_import,
            coding::skills::skills_preview_inventory_import_file,
            coding::skills::skills_apply_inventory_import,
            coding::skills::skills_apply_inventory_import_file,
            // Skills Hub - Resync
            coding::skills::skills_resync_all,
            // Skills Hub - Documents
            coding::skills::skills_get_skill_documents,
            // MCP Servers
            coding::mcp::mcp_list_servers,
            coding::mcp::mcp_resolve_package_versions,
            coding::mcp::mcp_create_server,
            coding::mcp::mcp_update_server,
            coding::mcp::mcp_delete_server,
            coding::mcp::mcp_toggle_tool,
            coding::mcp::mcp_reorder_servers,
            coding::mcp::mcp_update_metadata,
            coding::mcp::mcp_sync_to_tool,
            coding::mcp::mcp_sync_all,
            coding::mcp::mcp_import_from_tool,
            coding::mcp::mcp_get_tools,
            coding::mcp::mcp_scan_servers,
            coding::mcp::mcp_get_show_in_tray,
            coding::mcp::mcp_set_show_in_tray,
            coding::mcp::mcp_get_preferred_tools,
            coding::mcp::mcp_set_preferred_tools,
            coding::mcp::mcp_get_limit_add_more_to_preferred_tools,
            coding::mcp::mcp_set_limit_add_more_to_preferred_tools,
            coding::mcp::mcp_get_sync_disabled_to_opencode,
            coding::mcp::mcp_set_sync_disabled_to_opencode,
            coding::mcp::mcp_add_custom_tool,
            coding::mcp::mcp_remove_custom_tool,
            coding::mcp::mcp_set_management_enabled,
            coding::mcp::mcp_restore_tools,
            coding::mcp::mcp_export_group_inventory,
            coding::mcp::mcp_preview_group_inventory_import,
            coding::mcp::mcp_apply_group_inventory_import,
            coding::mcp::mcp_list_groups,
            coding::mcp::mcp_save_group,
            coding::mcp::mcp_delete_group,
            // MCP Favorites
            coding::mcp::mcp_list_favorites,
            coding::mcp::mcp_upsert_favorite,
            coding::mcp::mcp_delete_favorite,
            coding::mcp::mcp_init_default_favorites,
            // Image
            coding::image::image_get_workspace,
            coding::image::image_list_channels,
            coding::image::image_update_channel,
            coding::image::image_delete_channel,
            coding::image::image_delete_job,
            coding::image::image_export_asset,
            coding::image::image_reorder_channels,
            coding::image::image_list_jobs,
            coding::image::image_create_job,
            coding::image::image_reveal_assets_dir,
                ];
                handler(invoke)
            }

            if invoke.message.command().starts_with("plugins_") {
                return plugins::invoke_handler(invoke);
            }
            if invoke.message.command().starts_with("control_api_") {
                return control_api::invoke_handler(invoke);
            }
            core_invoke_handler(invoke)
        })
        .build(tauri::generate_context!())
        .map_err(|e| {
            error!("构建 Tauri 应用失败: {}", e);
            e
        })
        .expect("error while building tauri application")
        .run(move |app_handle, event| {
            match event {
                // Handle macOS dock icon click when app is hidden
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen { .. } => {
                    lightweight::wake_main_window(app_handle, "macos_reopen");
                }
                // Destroying the main window in lightweight mode leaves no alive
                // window, which Tauri reports as an automatic ExitRequested with no
                // code. Keep the process (tray, gateway, schedulers) running. All
                // other exit paths (user close with minimize_to_tray disabled,
                // app.exit, restart) keep their current semantics.
                tauri::RunEvent::ExitRequested { code, api, .. } => {
                    // A request carrying a code is a deliberate exit (tray quit,
                    // restart, in-app update) that the event loop accepted;
                    // stand the tray watchdog down so a slow shutdown is not
                    // truncated. The automatic no-code request below is the
                    // lightweight-mode window loss, which must keep the process.
                    if code.is_some() {
                        tray::note_exit_committed();
                    }
                    if code.is_none() && lightweight::is_lightweight_mode() {
                        api.prevent_exit();
                    }
                }
                // Remove the discovery file and stop accepting connections
                // before the process disappears, so a restart never reads a
                // token that no listener serves.
                tauri::RunEvent::Exit => {
                    // On macOS ⌘Q / Dock quit and Windows WM_ENDSESSION
                    // (shutdown, sign-out or Restart Manager closing the app)
                    // there is no ExitRequested hook to defer to, so the
                    // blocking cleanup runs here with a bounded wait.
                    cleanup_before_system_exit(app_handle);
                    #[cfg(target_os = "windows")]
                    {
                        // tao 0.34 marks the event loop destroyed on
                        // WM_ENDSESSION and returns, expecting Windows to end
                        // the process. Restart Manager only sends the message
                        // and waits, so the next window message would panic
                        // ("cannot move state from Destroyed") or leave a
                        // windowless process behind. Plugin Exit hooks already
                        // ran; remove the tray and exit now. In-app restarts
                        // spawn the next process and terminate directly, so
                        // they never reach this branch.
                        tray::remove_tray_icon_before_exit(app_handle);
                        info!("系统要求退出，清理结束，主动退出进程");
                        std::process::exit(0);
                    }
                }

                _ => {}
            }

            // Avoid unused warnings on platforms where the match arms above are empty.
            let _ = app_handle;
        });
}

#[cfg(all(test, target_os = "linux", feature = "desktop"))]
mod linux_startup_tests {
    use super::*;

    #[test]
    fn appimage_wayland_preload_requires_all_conditions() {
        assert!(should_reexec_for_appimage_wayland_preload(
            false, true, true, false, false, true,
        ));

        assert!(!should_reexec_for_appimage_wayland_preload(
            true, true, true, false, false, true,
        ));
        assert!(!should_reexec_for_appimage_wayland_preload(
            false, false, true, false, false, true,
        ));
        assert!(!should_reexec_for_appimage_wayland_preload(
            false, true, false, false, false, true,
        ));
        assert!(!should_reexec_for_appimage_wayland_preload(
            false, true, true, true, false, true,
        ));
        assert!(!should_reexec_for_appimage_wayland_preload(
            false, true, true, false, true, true,
        ));
        assert!(!should_reexec_for_appimage_wayland_preload(
            false, true, true, false, false, false,
        ));
    }
}

#[cfg(all(test, feature = "desktop"))]
mod wayland_workaround_level_record_tests {
    use super::*;

    #[test]
    fn parses_record_with_matching_version() {
        let raw = render_wayland_workaround_level_record(2, "1.1.4");
        assert_eq!(parse_wayland_workaround_level_record(&raw, "1.1.4"), 2);
    }

    #[test]
    fn resets_when_app_version_differs() {
        let raw = render_wayland_workaround_level_record(3, "1.1.3");
        assert_eq!(parse_wayland_workaround_level_record(&raw, "1.1.4"), 0);
    }

    #[test]
    fn resets_legacy_plain_number_record() {
        assert_eq!(parse_wayland_workaround_level_record("2", "1.1.4"), 0);
        assert_eq!(parse_wayland_workaround_level_record("", "1.1.4"), 0);
    }

    #[test]
    fn clamps_level_above_max() {
        let raw = render_wayland_workaround_level_record(9, "1.1.4");
        assert_eq!(
            parse_wayland_workaround_level_record(&raw, "1.1.4"),
            WAYLAND_WEBVIEW_WORKAROUND_MAX_LEVEL
        );
    }

    #[test]
    fn round_trips_level_zero() {
        let raw = render_wayland_workaround_level_record(0, "1.1.4");
        assert_eq!(parse_wayland_workaround_level_record(&raw, "1.1.4"), 0);
    }
}

#[cfg(all(test, feature = "desktop"))]
mod rendering_mode_fallback_tests {
    use super::*;
    use linux_webview::RenderingMode::{Compatible, Performance};

    #[test]
    fn failure_levels_are_scoped_to_the_rendering_mode_and_app_version() {
        let raw = render_wayland_workaround_level_record_for_mode(3, "1.2.1", Compatible);
        assert_eq!(
            parse_wayland_workaround_level_record_for_mode(&raw, "1.2.1", Compatible),
            3
        );
        assert_eq!(
            parse_wayland_workaround_level_record_for_mode(&raw, "1.2.1", Performance),
            0
        );
        let performance = render_wayland_workaround_level_record_for_mode(1, "1.2.1", Performance);
        assert_eq!(
            parse_wayland_workaround_level_record_for_mode(&performance, "1.2.1", Performance),
            1
        );
        assert_eq!(
            parse_wayland_workaround_level_record_for_mode(&performance, "1.2.2", Performance),
            0
        );
        let legacy = r#"{"level":2,"app_version":"1.2.1"}"#;
        assert_eq!(
            parse_wayland_workaround_level_record_for_mode(legacy, "1.2.1", Compatible),
            2
        );
        assert_eq!(
            parse_wayland_workaround_level_record_for_mode(legacy, "1.2.1", Performance),
            0
        );
    }
}
