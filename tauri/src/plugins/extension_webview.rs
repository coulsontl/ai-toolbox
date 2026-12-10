//! Isolated native child webviews and standalone windows for plugin tabs.
//!
//! A plugin tab that needs to embed a third-party page does not get an iframe
//! (many sites send `X-Frame-Options: DENY`); the host creates a native child
//! webview of the main window instead. The label rule
//! (`ext-wv-<hash8>-<slot>` / `ext-win-<hash8>-<slot>`) deliberately keeps
//! these webviews out of `capabilities/default.json`, so the embedded page has
//! zero Tauri API access. Each plugin/profile gets its own webview data
//! directory, navigation is limited to `http`/`https`, and a plugin may have at
//! most [`MAX_WEBVIEWS_PER_PLUGIN`] live webviews.
//!
//! All creation/placement/teardown goes through
//! [`crate::mini_browser::native_webview_lock`], the same lock the mini browser
//! uses: creating a webview pumps the main thread's message loop, and that
//! pump must never dispatch another native call concurrently (the Windows
//! WebView2 re-entrancy hang).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};
use url::Url;

use crate::db::SqliteDbState;

use crate::mini_browser::{native_webview_lock, normalise_browser_url};
use super::paths::plugin_hash_prefix;
use super::store;
use super::types::InstalledPluginRecord;
use super::PluginManager;

pub const WEBVIEW_PERMISSION: &str = "webview:embed";

/// One plugin may keep at most this many live webviews, child and standalone
/// alike, so a runaway tab cannot exhaust the platform webview engine.
pub const MAX_WEBVIEWS_PER_PLUGIN: usize = 64;

const EMBEDDED_PREFIX: &str = "ext-wv-";
const WINDOW_PREFIX: &str = "ext-win-";
const MAIN_WINDOW_LABEL: &str = "main";
const MAX_ID_LEN: usize = 40;
const MAIN_THREAD_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// The rectangle of a child webview in physical pixels relative to the main
/// window's client area.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionWebviewBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// The target the last placement command asked for. Repeated `set_bounds` /
/// `set_visible` calls with the same value cost a map lookup instead of a
/// main-thread round-trip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Placement {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    visible: bool,
}

impl Placement {
    fn same_geometry(&self, other: &Placement) -> bool {
        self.x == other.x
            && self.y == other.y
            && self.width == other.width
            && self.height == other.height
    }
}

static PLACEMENTS: OnceLock<Mutex<HashMap<String, Placement>>> = OnceLock::new();

fn locked_placements() -> MutexGuard<'static, HashMap<String, Placement>> {
    PLACEMENTS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn round_coordinate(value: f64) -> i32 {
    value.round() as i32
}

fn round_dimension(value: f64) -> u32 {
    (value.round() as u32).max(1)
}

fn placement(bounds: ExtensionWebviewBounds, visible: bool) -> Placement {
    Placement {
        x: round_coordinate(bounds.x),
        y: round_coordinate(bounds.y),
        width: round_dimension(bounds.width),
        height: round_dimension(bounds.height),
        visible,
    }
}

fn embedded_bounds(placement: Placement) -> tauri::Rect {
    tauri::Rect {
        position: PhysicalPosition::new(placement.x, placement.y).into(),
        size: PhysicalSize::new(placement.width, placement.height).into(),
    }
}

fn is_navigable(url: &tauri::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn validate_slot_id(value: &str) -> Result<(), String> {
    let bytes = value.trim().as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= MAX_ID_LEN
        && bytes.iter().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(*byte, b'_' | b'-')
        })
        && bytes[0].is_ascii_alphanumeric();
    if valid {
        Ok(())
    } else {
        Err(format!(
            "Invalid webview slot id '{value}' (expected ^[a-z0-9][a-z0-9_-]{{0,39}}$)"
        ))
    }
}

fn checked_profile(profile: Option<&str>) -> Result<String, String> {
    let profile = profile.map(str::trim).filter(|value| !value.is_empty());
    match profile {
        Some(profile) => {
            validate_slot_id(profile)?;
            Ok(profile.to_string())
        }
        None => Ok("default".to_string()),
    }
}

fn embedded_label(sha: &str, slot_id: &str) -> String {
    format!("{EMBEDDED_PREFIX}{sha}-{slot_id}")
}

fn window_label(sha: &str, slot_id: &str) -> String {
    format!("{WINDOW_PREFIX}{sha}-{slot_id}")
}

fn is_plugin_label(label: &str, sha: &str) -> bool {
    let embedded = format!("{EMBEDDED_PREFIX}{sha}-");
    let window = format!("{WINDOW_PREFIX}{sha}-");
    label.starts_with(&embedded) || label.starts_with(&window)
}

fn active_webviews<R: tauri::Runtime>(app: &tauri::AppHandle<R>, sha: &str) -> usize {
    app.webviews()
        .keys()
        .filter(|label| is_plugin_label(label, sha))
        .count()
}

/// The plugin record must exist, be enabled and declare `webview:embed`.
pub(crate) fn ensure_allowed(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    let record = store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    if !record
        .permissions
        .iter()
        .any(|permission| permission == WEBVIEW_PERMISSION)
    {
        return Err(format!(
            "Plugin '{}' does not declare the '{}' permission",
            record.display_name, WEBVIEW_PERMISSION
        ));
    }
    Ok(record)
}

/// Look up a child webview of the main window only. A same-labelled standalone
/// window is a different surface and must not be repositioned by embedded
/// commands.
fn embedded_webview<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
) -> Option<tauri::Webview<R>> {
    let webview = app.get_webview(label)?;
    (webview.window().label() == MAIN_WINDOW_LABEL).then_some(webview)
}

fn close_webview<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str) {
    let Some(webview) = app.get_webview(label) else {
        locked_placements().remove(label);
        return;
    };
    let window = webview.window();
    if window.label() == label {
        let _ = window.close();
    } else {
        let _ = webview.close();
    }
    locked_placements().remove(label);
}

/// Wait until the main thread has run every task already queued for it.
async fn settle_main_thread<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let (tx, rx) = std::sync::mpsc::channel();
    if app
        .run_on_main_thread(move || {
            let _ = tx.send(());
        })
        .is_err()
    {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || rx.recv_timeout(MAIN_THREAD_SETTLE_TIMEOUT)).await;
}

fn normalise_target(raw: &str) -> Result<Url, String> {
    let normalised = normalise_browser_url(raw)?;
    Url::parse(&normalised).map_err(|error| format!("Invalid URL: {error}"))
}

/// Create or reuse one embedded plugin webview.
pub async fn mount_embedded<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    manager: &PluginManager,
    plugin_id: &str,
    slot_id: &str,
    url: &str,
    profile: Option<&str>,
    bounds: ExtensionWebviewBounds,
    visible: bool,
) -> Result<(), String> {
    ensure_allowed(manager.db(), plugin_id)?;
    validate_slot_id(slot_id)?;
    let profile = checked_profile(profile)?;
    let parsed = normalise_target(url)?;
    let sha = plugin_hash_prefix(plugin_id);
    let label = embedded_label(&sha, slot_id);
    let geometry = placement(bounds, visible);

    let _guard = native_webview_lock().await;
    if let Some(existing) = embedded_webview(app, &label) {
        existing
            .navigate(parsed)
            .map_err(|error| format!("Failed to navigate the plugin webview: {error}"))?;
        existing
            .set_bounds(embedded_bounds(geometry))
            .map_err(|error| format!("Failed to place the plugin webview: {error}"))?;
        let _ = if visible {
            existing.show()
        } else {
            existing.hide()
        };
        locked_placements().insert(label, geometry);
        return Ok(());
    }

    if active_webviews(app, &sha) >= MAX_WEBVIEWS_PER_PLUGIN {
        return Err(format!(
            "Plugin '{plugin_id}' already has {MAX_WEBVIEWS_PER_PLUGIN} webviews"
        ));
    }
    let Some(main) = crate::main_window(app) else {
        return Err("The main window is not available".to_string());
    };
    let builder = tauri::WebviewBuilder::new(&label, WebviewUrl::External(parsed))
        .data_directory(manager.paths().webview_profile_dir(plugin_id, &profile))
        // Redirects and `target=_blank` go through the same guard.
        .on_navigation(is_navigable);
    let webview = main
        .add_child(
            builder,
            PhysicalPosition::new(geometry.x, geometry.y),
            PhysicalSize::new(geometry.width, geometry.height),
        )
        .map_err(|error| format!("Failed to create the plugin webview: {error}"))?;
    if !visible {
        let _ = webview.hide();
    }
    locked_placements().insert(label, geometry);
    Ok(())
}

/// Reposition one embedded plugin webview.
pub async fn set_bounds<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    slot_id: &str,
    bounds: ExtensionWebviewBounds,
) -> Result<(), String> {
    validate_slot_id(slot_id)?;
    let label = embedded_label(&plugin_hash_prefix(plugin_id), slot_id);
    let _guard = native_webview_lock().await;
    let Some(webview) = embedded_webview(app, &label) else {
        return Err(format!("No embedded plugin webview '{slot_id}' is open"));
    };
    let geometry = placement(bounds, false);
    let visible = {
        let mut placements = locked_placements();
        let current = placements.get(&label).copied();
        if current.is_some_and(|current| current.same_geometry(&geometry)) {
            return Ok(());
        }
        let visible = current.map(|current| current.visible).unwrap_or(true);
        placements.insert(label, Placement { visible, ..geometry });
        visible
    };
    let desired = Placement {
        visible,
        ..geometry
    };
    webview
        .set_bounds(embedded_bounds(desired))
        .map_err(|error| format!("Failed to place the plugin webview: {error}"))
}

/// Show or hide one embedded plugin webview, keeping it alive.
pub async fn set_visible<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    slot_id: &str,
    visible: bool,
) -> Result<(), String> {
    validate_slot_id(slot_id)?;
    let label = embedded_label(&plugin_hash_prefix(plugin_id), slot_id);
    let _guard = native_webview_lock().await;
    let Some(webview) = embedded_webview(app, &label) else {
        return Err(format!("No embedded plugin webview '{slot_id}' is open"));
    };
    {
        let mut placements = locked_placements();
        let current = placements.get(&label).copied();
        if current.is_some_and(|current| current.visible == visible) {
            return Ok(());
        }
        let current = current.unwrap_or_default();
        placements.insert(label, Placement { visible, ..current });
    }
    if visible {
        webview
            .show()
            .map_err(|error| format!("Failed to show the plugin webview: {error}"))
    } else {
        webview
            .hide()
            .map_err(|error| format!("Failed to hide the plugin webview: {error}"))
    }
}

/// Navigate one embedded plugin webview. Only `http`/`https` is accepted.
pub async fn navigate<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    slot_id: &str,
    url: &str,
) -> Result<(), String> {
    validate_slot_id(slot_id)?;
    let parsed = normalise_target(url)?;
    let label = embedded_label(&plugin_hash_prefix(plugin_id), slot_id);
    let _guard = native_webview_lock().await;
    let Some(webview) = embedded_webview(app, &label) else {
        return Err(format!("No embedded plugin webview '{slot_id}' is open"));
    };
    webview
        .navigate(parsed)
        .map_err(|error| format!("Failed to navigate the plugin webview: {error}"))
}

/// Reload one embedded plugin webview.
pub async fn reload<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    slot_id: &str,
) -> Result<(), String> {
    validate_slot_id(slot_id)?;
    let label = embedded_label(&plugin_hash_prefix(plugin_id), slot_id);
    let _guard = native_webview_lock().await;
    let Some(webview) = embedded_webview(app, &label) else {
        return Err(format!("No embedded plugin webview '{slot_id}' is open"));
    };
    webview
        .reload()
        .map_err(|error| format!("Failed to reload the plugin webview: {error}"))
}

/// Destroy one embedded plugin webview.
pub async fn destroy<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    slot_id: &str,
) -> Result<(), String> {
    validate_slot_id(slot_id)?;
    let label = embedded_label(&plugin_hash_prefix(plugin_id), slot_id);
    let _guard = native_webview_lock().await;
    if app.get_webview(&label).is_some() {
        close_webview(app, &label);
        settle_main_thread(app).await;
    }
    Ok(())
}

/// Open a standalone window backed by the same per-plugin/profile data
/// directory as the embedded mode.
#[allow(clippy::too_many_arguments)]
pub async fn open_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    manager: &PluginManager,
    plugin_id: &str,
    slot_id: &str,
    url: &str,
    title: Option<&str>,
    profile: Option<&str>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<(), String> {
    ensure_allowed(manager.db(), plugin_id)?;
    validate_slot_id(slot_id)?;
    let profile = checked_profile(profile)?;
    let parsed = normalise_target(url)?;
    let sha = plugin_hash_prefix(plugin_id);
    let label = window_label(&sha, slot_id);

    let _guard = native_webview_lock().await;
    if let Some(existing) = app.get_webview(&label) {
        existing
            .navigate(parsed)
            .map_err(|error| format!("Failed to navigate the plugin window: {error}"))?;
        let window = existing.window();
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        return Ok(());
    }
    if active_webviews(app, &sha) >= MAX_WEBVIEWS_PER_PLUGIN {
        return Err(format!(
            "Plugin '{plugin_id}' already has {MAX_WEBVIEWS_PER_PLUGIN} webviews"
        ));
    }

    let window_title = title
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("AI Toolbox Plugin")
        .to_string();
    let width = width.unwrap_or(960.0).clamp(320.0, 3840.0);
    let height = height.unwrap_or(720.0).clamp(240.0, 2160.0);
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(parsed))
        .title(window_title)
        .inner_size(width, height)
        .data_directory(manager.paths().webview_profile_dir(plugin_id, &profile))
        .on_navigation(is_navigable);
    let window = builder
        .build()
        .map_err(|error| format!("Failed to open the plugin window: {error}"))?;
    let _ = window.set_focus();
    Ok(())
}

/// Close every embedded and standalone webview of one plugin. Called when the
/// plugin is disabled, uninstalled or reloaded.
pub async fn destroy_for_plugin<R: tauri::Runtime>(app: &tauri::AppHandle<R>, plugin_id: &str) {
    let sha = plugin_hash_prefix(plugin_id);
    let labels: Vec<String> = app
        .webviews()
        .into_keys()
        .filter(|label| is_plugin_label(label, &sha))
        .collect();
    if labels.is_empty() {
        return;
    }
    let _guard = native_webview_lock().await;
    for label in labels {
        close_webview(app, &label);
    }
    settle_main_thread(app).await;
}

/// Close every plugin extension webview, whichever plugin owns it. Used by a
/// full plugin reload, where no single id scopes the change.
pub async fn destroy_all<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let labels: Vec<String> = app
        .webviews()
        .into_keys()
        .filter(|label| {
            label.starts_with(EMBEDDED_PREFIX) || label.starts_with(WINDOW_PREFIX)
        })
        .collect();
    if labels.is_empty() {
        return;
    }
    let _guard = native_webview_lock().await;
    for label in labels {
        close_webview(app, &label);
    }
    settle_main_thread(app).await;
}

/// Hide every embedded webview of one plugin without destroying it.
pub async fn hide_all_for_plugin<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
) {
    let sha = plugin_hash_prefix(plugin_id);
    let embedded_prefix = format!("{EMBEDDED_PREFIX}{sha}-");
    let labels: Vec<String> = app
        .webviews()
        .into_keys()
        .filter(|label| label.starts_with(&embedded_prefix))
        .collect();
    if labels.is_empty() {
        return;
    }
    let _guard = native_webview_lock().await;
    for label in labels {
        if let Some(webview) = app.get_webview(&label) {
            let _ = webview.hide();
        }
        if let Some(placement) = locked_placements().get_mut(&label) {
            placement.visible = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_and_profile_ids_follow_the_plugin_id_rule() {
        assert!(validate_slot_id("board").is_ok());
        assert!(validate_slot_id("board-2_x").is_ok());
        assert!(validate_slot_id("").is_err());
        assert!(validate_slot_id("-board").is_err());
        assert!(validate_slot_id("Board").is_err());
        assert!(validate_slot_id("board/slot").is_err());
        assert!(validate_slot_id(&"a".repeat(41)).is_err());
        assert_eq!(checked_profile(None).unwrap(), "default");
        assert_eq!(checked_profile(Some(" work ")).unwrap(), "work");
        assert!(checked_profile(Some("../evil")).is_err());
    }

    #[test]
    fn labels_are_plugin_scoped_and_hard_to_confuse() {
        let sha = plugin_hash_prefix("demo-plugin");
        assert_eq!(
            embedded_label(&sha, "board"),
            format!("ext-wv-{sha}-board")
        );
        assert_eq!(window_label(&sha, "board"), format!("ext-win-{sha}-board"));
        assert!(is_plugin_label(&format!("ext-wv-{sha}-board"), &sha));
        assert!(is_plugin_label(&format!("ext-win-{sha}-board"), &sha));
        assert!(!is_plugin_label(&format!("ext-wv-{}-board", plugin_hash_prefix("other")), &sha));
        assert!(!is_plugin_label("mini-browser", &sha));
    }

    #[test]
    fn placement_rounding_matches_the_mini_browser_rules() {
        let value = placement(
            ExtensionWebviewBounds {
                x: 10.4,
                y: -3.6,
                width: 0.2,
                height: 100.6,
            },
            true,
        );
        assert_eq!(value.x, 10);
        assert_eq!(value.y, -4);
        assert_eq!(value.width, 1);
        assert_eq!(value.height, 101);
        assert!(value.visible);
        assert!(value.same_geometry(&Placement {
            visible: false,
            ..value
        }));
    }

    #[test]
    fn only_http_and_https_urls_normalise() {
        assert_eq!(
            normalise_target("https://example.com/a").unwrap().as_str(),
            "https://example.com/a"
        );
        assert_eq!(
            normalise_target("example.com/a").unwrap().as_str(),
            "https://example.com/a"
        );
        assert!(normalise_target("file:///etc/passwd").is_err());
        assert!(normalise_target("javascript:alert(1)").is_err());
    }
}
