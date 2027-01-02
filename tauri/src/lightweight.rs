use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use tauri::{Manager, Runtime};

static LIGHTWEIGHT_MODE: AtomicBool = AtomicBool::new(false);

/// Set once `window.destroy()` succeeds in [`enter_lightweight_mode`]. The next
/// wake-up consumes this flag and waits for the queued `WindowMessage::Destroy`
/// to settle on the main thread before creating a fresh native webview.
static NEEDS_TEARDOWN_SETTLE: AtomicBool = AtomicBool::new(false);

/// Window geometry captured before the main window is destroyed, restored when
/// the window is rebuilt. Physical pixels are converted to logical units so the
/// values can be fed back into `WebviewWindowBuilder`.
static SAVED_GEOMETRY: Mutex<Option<WindowGeometry>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowGeometry {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
}

impl WindowGeometry {
    /// Convert physical-pixel window metrics into logical units for
    /// `WebviewWindowBuilder`.
    pub fn from_physical(
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        scale_factor: f64,
        maximized: bool,
    ) -> WindowGeometry {
        let scale = if scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        WindowGeometry {
            x: x as f64 / scale,
            y: y as f64 / scale,
            width: width as f64 / scale,
            height: height as f64 / scale,
            maximized,
        }
    }
}

fn store_saved_geometry(geometry: Option<WindowGeometry>) {
    if let Ok(mut guard) = SAVED_GEOMETRY.lock() {
        *guard = geometry;
    }
}

fn take_saved_geometry() -> Option<WindowGeometry> {
    SAVED_GEOMETRY
        .lock()
        .ok()
        .and_then(|mut guard| guard.take())
}

/// Put back geometry captured before a rebuild that failed. A non-empty slot
/// wins, so a newer concurrently captured value is never overwritten.
fn restore_saved_geometry_if_empty(geometry: Option<WindowGeometry>) {
    if let Ok(mut guard) = SAVED_GEOMETRY.lock() {
        if guard.is_none() {
            *guard = geometry;
        }
    }
}

fn capture_window_geometry<R: Runtime>(window: &tauri::Window<R>) -> Option<WindowGeometry> {
    // A never-shown window (e.g. start-lightweight startup) has no meaningful
    // geometry worth restoring on rebuild.
    if !window.is_visible().unwrap_or(false) {
        return None;
    }
    let position = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    let maximized = window.is_maximized().unwrap_or(false);
    let scale_factor = window.scale_factor().unwrap_or(1.0);
    Some(WindowGeometry::from_physical(
        position.x,
        position.y,
        size.width,
        size.height,
        scale_factor,
        maximized,
    ))
}

pub fn is_lightweight_mode() -> bool {
    LIGHTWEIGHT_MODE.load(Ordering::Acquire)
}

fn refresh_tray_menus_async<R: Runtime>(app: &tauri::AppHandle<R>) {
    // Skip before `tray::create_tray` manages `TrayIcon` (e.g. cold-start
    // deep-link wake-up during `setup()`), otherwise `refresh_tray_menus`
    // would panic looking up `app.state::<TrayIcon>()`.
    if app.try_state::<tauri::tray::TrayIcon>().is_none() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = crate::tray::refresh_tray_menus(&app).await;
    });
}

fn show_and_focus_main_window<R: Runtime>(app: &tauri::AppHandle<R>, window: &tauri::Window<R>) {
    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy;
        let _ = app.set_activation_policy(ActivationPolicy::Regular);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

/// Enter lightweight mode directly during `setup()` so a cold start with
/// `start_lightweight = true` never builds and immediately destroys a native
/// WebView2 window.
pub fn enter_lightweight_mode_at_startup<R: Runtime>(app: &tauri::AppHandle<R>) {
    LIGHTWEIGHT_MODE.store(true, Ordering::Release);

    if let Some(state) = app.try_state::<crate::coding::deeplink::DeepLinkState>() {
        state.mark_frontend_not_ready();
    }

    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy;
        let _ = app.set_activation_policy(ActivationPolicy::Accessory);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;

    // The tray has not been created yet during setup(), so there are no tray
    // menus to refresh here; `create_tray` reads the current mode on creation.
    log::info!("Entered lightweight mode (startup)");
}

/// Release rebuildable in-process caches and trim the OS working set.
///
/// Never closes the SQLite connection or touches gateway routing caches:
/// background tasks and the proxy gateway keep running unchanged.
pub(crate) fn trim_process_memory(
    db: Option<&crate::db::SqliteDbState>,
    plugin_manager: Option<&crate::plugins::PluginManagerState>,
) {
    if let Some(db) = db {
        if let Err(error) = db.shrink_memory() {
            log::warn!("SQLite shrink_memory failed during lightweight trim: {error}");
        }
    }
    crate::plugins::market::clear_local_metadata_cache();
    if let Some(plugin_manager) = plugin_manager {
        plugin_manager.gateway().clear_raw_provider_listing();
    }
    trim_os_working_set();
}

#[cfg(target_os = "windows")]
fn trim_os_working_set() {
    use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};

    unsafe {
        let heap = GetProcessHeap();
        if !heap.is_null() {
            let _ = HeapCompact(heap, 0);
        }
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(target_os = "windows"))]
fn trim_os_working_set() {}

/// Schedule a deferred memory trim after lightweight mode has been entered.
///
/// The delay lets the destroyed WebView2 finish its native teardown and lets
/// queued events settle before the backend trims its caches and working set.
pub fn schedule_lightweight_memory_trim<R: Runtime>(app: &tauri::AppHandle<R>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        // A quick wake-up must cancel the trim: the window is alive again.
        if !is_lightweight_mode() {
            return;
        }
        let db = app
            .try_state::<crate::db::SqliteDbState>()
            .map(|state| state.inner().clone());
        let plugin_manager = app
            .try_state::<crate::plugins::PluginManagerState>()
            .map(|state| state.inner().clone());
        let trimmed = tokio::task::spawn_blocking(move || {
            trim_process_memory(db.as_ref(), plugin_manager.as_ref());
        })
        .await;
        match trimmed {
            Ok(()) => log::debug!("Lightweight memory trim complete"),
            Err(error) => log::warn!("Lightweight memory trim task failed: {error}"),
        }
    });
}

/// Destroy the main window to release WebView memory while keeping the backend
/// (tray, gateway, schedulers) running. Idempotent: entering again while the
/// window is already absent just re-asserts the flag.
pub fn enter_lightweight_mode<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<(), String> {
    let previous_mode = LIGHTWEIGHT_MODE.swap(true, Ordering::AcqRel);
    let deeplink_state = app.try_state::<crate::coding::deeplink::DeepLinkState>();
    let frontend_was_ready = deeplink_state
        .as_ref()
        .map(|state| state.mark_frontend_not_ready())
        .unwrap_or(false);

    // macOS: hide the app from the Dock even when there is no live main window
    // to destroy (re-entering lightweight mode is idempotent).
    #[cfg(target_os = "macos")]
    {
        use tauri::ActivationPolicy;
        let _ = app.set_activation_policy(ActivationPolicy::Accessory);
    }

    if let Some(window) = crate::main_window(app) {
        store_saved_geometry(capture_window_geometry(&window));

        // Destroying a webview only queues its native teardown on the main
        // thread. Mark settle-needed *before* calling `destroy()` so a
        // concurrent wake-up cannot slip between `destroy()` returning and
        // this flag being observed.
        let previous_teardown_settle = NEEDS_TEARDOWN_SETTLE.swap(true, Ordering::AcqRel);
        if let Err(error) = window.destroy() {
            NEEDS_TEARDOWN_SETTLE.store(previous_teardown_settle, Ordering::Release);
            LIGHTWEIGHT_MODE.store(previous_mode, Ordering::Release);
            if frontend_was_ready {
                if let Some(state) = deeplink_state {
                    state.mark_frontend_ready();
                }
            }
            return Err(format!("Failed to destroy main window: {error}"));
        }
    }

    refresh_tray_menus_async(app);
    log::info!("Entered lightweight mode");
    schedule_lightweight_memory_trim(app);
    Ok(())
}

/// Wake (or rebuild) the main window without blocking the caller.
///
/// This is the single entry point for every wake source: second-instance
/// activation, tray menu clicks, deep links and macOS Reopen.
///
/// Why the work always runs on a spawned task, never inline:
/// - On Windows, `tauri-plugin-single-instance` delivers second-instance
///   activations inside a synchronous cross-process
///   `SendMessageW(hwnd, WM_COPYDATA, ...)` call. The deep-link plugin's
///   Windows URL handoff uses the same `WM_COPYDATA` path, and tray menu
///   clicks arrive in `on_menu_event` on the main thread.
/// - `tauri-runtime-wry` executes `send_user_message` (and
///   `app.run_on_main_thread`) synchronously and inline when called from the
///   main thread. Building a WebView2 window inside the `WM_COPYDATA` stack
///   frame runs WebView2 creation and its message pump inside a cross-process
///   synchronous `SendMessage` call, deadlocking both processes: the existing
///   instance hangs (`AppHangB1`) and the launching instance blocks in
///   `SendMessageW`.
/// - Spawning a Tokio task and creating the window inside `spawn_blocking`
///   keeps it off the main-thread callback stack, so `tauri-runtime-wry` posts
///   `Message::CreateWindow` to the top-level event loop instead of running it
///   inline.
pub fn wake_main_window<R: Runtime>(app: &tauri::AppHandle<R>, source: &'static str) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        wake_main_window_async(app, source).await;
    });
}

async fn wake_main_window_async<R: Runtime>(app: tauri::AppHandle<R>, source: &'static str) {
    // Share the lock with mini-browser/plugin webview creation so native
    // webview operations stay serialized, and so two concurrent wake requests
    // cannot both attempt to recreate the "main" window.
    let _guard = crate::mini_browser::native_webview_lock().await;

    // Wait for any queued teardown of the previous webview to run on the main
    // thread before creating a new WebView2 environment.
    if NEEDS_TEARDOWN_SETTLE.swap(false, Ordering::AcqRel) {
        crate::mini_browser::settle_main_thread(&app).await;
    }

    if let Some(window) = crate::main_window(&app) {
        show_and_focus_main_window(&app, &window);
        if LIGHTWEIGHT_MODE.swap(false, Ordering::AcqRel) {
            refresh_tray_menus_async(&app);
            log::info!("Exited lightweight mode ({source})");
        }
        return;
    }

    let geometry = take_saved_geometry();
    let app_for_build = app.clone();
    let build_result = tokio::task::spawn_blocking(move || {
        // Re-apply the persisted UI zoom when the main window is rebuilt so a
        // wake-up from lightweight mode matches a cold start.
        let ui_zoom = app_for_build
            .try_state::<crate::db::SqliteDbState>()
            .and_then(|sqlite_state| {
                crate::settings::store::load_settings_from_sqlite_state(&sqlite_state).ok()
            })
            .map(|settings| settings.ui_zoom)
            .unwrap_or(crate::settings::DEFAULT_UI_ZOOM);
        crate::build_main_window(&app_for_build, geometry, ui_zoom).map(|_| ())
    })
    .await;

    match build_result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            restore_saved_geometry_if_empty(geometry);
            log::warn!("Failed to exit lightweight mode ({source}): {error}");
            return;
        }
        Err(error) => {
            restore_saved_geometry_if_empty(geometry);
            log::warn!("Failed to exit lightweight mode ({source}): {error}");
            return;
        }
    }

    if let Some(window) = crate::main_window(&app) {
        show_and_focus_main_window(&app, &window);
    }
    LIGHTWEIGHT_MODE.store(false, Ordering::Release);
    refresh_tray_menus_async(&app);
    log::info!("Exited lightweight mode ({source})");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialize tests that touch process-wide lightweight state.
    static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

    fn lock_test_state() -> std::sync::MutexGuard<'static, ()> {
        TEST_STATE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn converts_physical_metrics_to_logical_units() {
        let geometry = WindowGeometry::from_physical(150, 90, 1920, 1200, 1.5, false);
        assert_eq!(geometry.x, 100.0);
        assert_eq!(geometry.y, 60.0);
        assert_eq!(geometry.width, 1280.0);
        assert_eq!(geometry.height, 800.0);
        assert!(!geometry.maximized);
    }

    #[test]
    fn tolerates_invalid_scale_factor() {
        let geometry = WindowGeometry::from_physical(10, 20, 800, 600, 0.0, true);
        assert_eq!(geometry.x, 10.0);
        assert_eq!(geometry.width, 800.0);
        assert!(geometry.maximized);
    }

    #[test]
    fn saved_geometry_round_trips_once() {
        let _guard = lock_test_state();
        store_saved_geometry(None);
        assert!(take_saved_geometry().is_none());

        let geometry = WindowGeometry {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            maximized: false,
        };
        store_saved_geometry(Some(geometry));
        assert_eq!(take_saved_geometry(), Some(geometry));
        // Second take sees the cleared value.
        assert!(take_saved_geometry().is_none());

        store_saved_geometry(None);
    }

    #[test]
    fn restore_saved_geometry_restores_empty_slot() {
        let _guard = lock_test_state();
        store_saved_geometry(None);

        let geometry = WindowGeometry {
            x: 10.0,
            y: 20.0,
            width: 800.0,
            height: 600.0,
            maximized: true,
        };
        restore_saved_geometry_if_empty(Some(geometry));
        assert_eq!(take_saved_geometry(), Some(geometry));
        assert!(take_saved_geometry().is_none());

        store_saved_geometry(None);
    }

    #[test]
    fn restore_saved_geometry_keeps_existing_geometry() {
        let _guard = lock_test_state();
        let existing = WindowGeometry {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            maximized: false,
        };
        let newer = WindowGeometry {
            x: 5.0,
            y: 6.0,
            width: 7.0,
            height: 8.0,
            maximized: true,
        };
        store_saved_geometry(Some(existing));

        restore_saved_geometry_if_empty(Some(newer));
        assert_eq!(take_saved_geometry(), Some(existing));

        store_saved_geometry(None);
    }

    #[test]
    fn teardown_settle_flag_is_consumed_once() {
        let _guard = lock_test_state();
        NEEDS_TEARDOWN_SETTLE.store(false, Ordering::Release);
        assert!(!NEEDS_TEARDOWN_SETTLE.swap(false, Ordering::AcqRel));

        NEEDS_TEARDOWN_SETTLE.store(true, Ordering::Release);
        assert!(NEEDS_TEARDOWN_SETTLE.swap(false, Ordering::AcqRel));
        assert!(!NEEDS_TEARDOWN_SETTLE.swap(false, Ordering::AcqRel));

        NEEDS_TEARDOWN_SETTLE.store(false, Ordering::Release);
    }

    #[test]
    fn trim_process_memory_releases_caches_without_touching_provider_cache() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::db::SqliteDbState::in_memory_for_test().unwrap();
        assert!(
            db.shrink_memory().is_ok(),
            "PRAGMA shrink_memory must succeed on an open connection"
        );

        let manager =
            crate::plugins::PluginManager::new(db.clone(), root.path().to_path_buf());
        let gateway = manager.gateway();
        let listing = serde_json::json!([
            {
                "id": "demo",
                "spec": "demo-plugin@1.0.0",
                "name": "Demo Provider",
                "models": []
            }
        ]);
        let generation = gateway.provider_listing_generation();
        assert!(gateway.store_raw_provider_listing_if_current(listing, generation));
        assert!(gateway.cached_raw_provider_listing().is_some());
        assert_eq!(gateway.cached_provider_rows().len(), 1);

        let paths = crate::plugins::paths::PluginPaths::new(root.path());
        let cache_guard = crate::plugins::market::lock_local_metadata_cache_for_test();
        let _ = crate::plugins::market::local_market_metadata_shared(&paths);
        assert!(
            crate::plugins::market::has_local_metadata_cache_entry_for_test(&paths),
            "the local market metadata cache must be populated before the trim"
        );

        trim_process_memory(Some(&db), Some(&manager));

        assert!(
            !crate::plugins::market::has_local_metadata_cache_entry_for_test(&paths),
            "the local market metadata cache must be cleared by the trim"
        );
        drop(cache_guard);

        // Only the raw listing is dropped; provider_cache keeps serving gateway
        // routing and /v1/models.
        assert!(gateway.cached_raw_provider_listing().is_none());
        assert_eq!(gateway.cached_provider_rows().len(), 1);

        // Missing state handles must not panic.
        trim_process_memory(None, None);
    }
}
