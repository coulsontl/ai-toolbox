//! Headless stubs for plugin extension native webviews.
//!
//! The desktop build embeds isolated Tauri child webviews. The headless server
//! has no webview runtime; commands keep their signatures and report a clear
//! `unsupported_in_headless` error while cleanup paths are no-ops.

use serde::Deserialize;

use crate::db::SqliteDbState;
use crate::host::AppHandle;
use crate::plugins::store;
use crate::plugins::types::InstalledPluginRecord;
use crate::plugins::PluginManager;

pub const WEBVIEW_PERMISSION: &str = "webview:embed";
pub const MAX_WEBVIEWS_PER_PLUGIN: usize = 64;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExtensionWebviewBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

fn unsupported<T>() -> Result<T, String> {
    Err("unsupported_in_headless: plugin extension native webviews are not available in headless mode".to_string())
}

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

#[allow(clippy::too_many_arguments)]
pub async fn mount_embedded(
    _app: &AppHandle,
    _manager: &PluginManager,
    _plugin_id: &str,
    _slot_id: &str,
    _url: &str,
    _profile: Option<&str>,
    _bounds: ExtensionWebviewBounds,
    _visible: bool,
) -> Result<(), String> {
    unsupported()
}

pub async fn set_bounds(
    _app: &AppHandle,
    _plugin_id: &str,
    _slot_id: &str,
    _bounds: ExtensionWebviewBounds,
) -> Result<(), String> {
    unsupported()
}

pub async fn set_visible(
    _app: &AppHandle,
    _plugin_id: &str,
    _slot_id: &str,
    _visible: bool,
) -> Result<(), String> {
    unsupported()
}

pub async fn navigate(
    _app: &AppHandle,
    _plugin_id: &str,
    _slot_id: &str,
    _url: &str,
) -> Result<(), String> {
    unsupported()
}

pub async fn reload(_app: &AppHandle, _plugin_id: &str, _slot_id: &str) -> Result<(), String> {
    unsupported()
}

pub async fn destroy(_app: &AppHandle, _plugin_id: &str, _slot_id: &str) -> Result<(), String> {
    unsupported()
}

#[allow(clippy::too_many_arguments)]
pub async fn open_window(
    _app: &AppHandle,
    _manager: &PluginManager,
    _plugin_id: &str,
    _slot_id: &str,
    _url: &str,
    _title: Option<&str>,
    _profile: Option<&str>,
    _width: Option<f64>,
    _height: Option<f64>,
) -> Result<(), String> {
    unsupported()
}

pub async fn destroy_for_plugin(_app: &AppHandle, _plugin_id: &str) {}

pub async fn destroy_all(_app: &AppHandle) {}

pub async fn hide_all_for_plugin(_app: &AppHandle, _plugin_id: &str) {}
