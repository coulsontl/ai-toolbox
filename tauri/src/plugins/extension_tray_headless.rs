//! Headless stubs for plugin-contributed system-tray menus.
//!
//! The headless server has no system tray. Runtime menu mutations report a
//! clear `unsupported_in_headless` error and cleanup paths are no-ops.

use crate::db::SqliteDbState;
use crate::host::AppHandle;
use crate::plugins::types::{ExtensionTrayItemsSnapshot, PluginTrayMenuItem};

pub const TRAY_MENU_PERMISSION: &str = "tray:menu";

fn unsupported<T>() -> Result<T, String> {
    Err("unsupported_in_headless: system tray menus are not available in headless mode".to_string())
}

pub fn set_dynamic_items(
    _db: &SqliteDbState,
    _plugin_id: &str,
    _items: Vec<PluginTrayMenuItem>,
) -> Result<ExtensionTrayItemsSnapshot, String> {
    unsupported()
}

pub fn clear_dynamic_items(_plugin_id: &str) {}

pub fn clear_for_plugin(_plugin_id: &str) {}

pub fn clear_stale_dynamic_items(_db: &SqliteDbState) -> Result<(), String> {
    Ok(())
}

pub fn get_effective_items(
    _db: &SqliteDbState,
    _plugin_id: &str,
) -> Result<ExtensionTrayItemsSnapshot, String> {
    unsupported()
}

pub async fn trigger_tray_item_by_id(
    _app: &AppHandle,
    _plugin_id: &str,
    _item_id: &str,
) -> Result<(), String> {
    unsupported()
}
