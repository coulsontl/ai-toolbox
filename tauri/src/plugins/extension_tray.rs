//! System-tray shortcut menus contributed by extension plugins.
//!
//! A package declares a static menu under `aiToolbox.tray`, and a tab page may
//! replace it at runtime through `aiToolbox.tray.setItems` when the plugin
//! declares the `tray:menu` permission. The effective menu is rendered beside
//! the host's own tray sections; every clickable entry is remembered in
//! [`ACTIVE_MENU_ACTIONS`] so the tray event handler can dispatch it back to
//! the plugin without ever parsing the plugin id out of a menu id.
//!
//! Menu ids are deliberately opaque: `ext_tray_<sha8>::<seq>`. The sha8 prefix
//! is the plugin's hashed id and `seq` is a per-rebuild counter, so a plugin id
//! with Windows-hostile characters can never leak into a native menu id.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use serde_json::json;
use tauri::menu::{CheckMenuItem, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::db::SqliteDbState;

use super::extension_webview;
use super::installer::{normalise_tray_items, validate_tray_items};
use super::page_bridge::encode_path_segment;
use super::paths::plugin_hash_prefix;
use super::store;
use super::types::{
    ExtensionTrayItemsSnapshot, InstalledPluginRecord, PluginTrayMenuItem,
};
use super::PluginManagerState;

/// Permission a plugin must declare before it may replace its tray menu at
/// runtime. A static `aiToolbox.tray` manifest does not need it.
pub const TRAY_MENU_PERMISSION: &str = "tray:menu";

/// Prefix shared by every menu id this module creates. The tray event handler
/// keys off it; keep it stable.
pub(crate) const MENU_ID_PREFIX: &str = "ext_tray_";

/// Event emitted to the frontend after a tray item is clicked.
pub(crate) const TRAY_CLICK_EVENT: &str = "plugin-extension-tray-click";

/// Monotonic sequence attached to every emitted tray click so the frontend can
/// deduplicate events that raced a page reload.
static TRAY_CLICK_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Runtime `setItems` overrides, keyed by plugin id. An empty vector is a real
/// override that hides the static menu.
static DYNAMIC_ITEMS: OnceLock<Mutex<HashMap<String, Vec<PluginTrayMenuItem>>>> = OnceLock::new();
/// Every clickable entry of the menu currently installed in the system tray.
static ACTIVE_MENU_ACTIONS: OnceLock<Mutex<HashMap<String, TrayClickEntry>>> = OnceLock::new();

fn locked_dynamic() -> MutexGuard<'static, HashMap<String, Vec<PluginTrayMenuItem>>> {
    DYNAMIC_ITEMS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn locked_actions() -> MutexGuard<'static, HashMap<String, TrayClickEntry>> {
    ACTIVE_MENU_ACTIONS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One clickable tray entry, denormalized so a click needs no manifest lookup.
#[derive(Clone, Debug)]
struct TrayClickEntry {
    plugin_id: String,
    item_id: String,
    title: String,
    kind: String,
    action: String,
    tab_id: Option<String>,
    open_tab: bool,
    url: Option<String>,
    profile: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    checked: bool,
}

impl TrayClickEntry {
    fn from_item(plugin_id: &str, item: &PluginTrayMenuItem) -> Self {
        Self {
            plugin_id: plugin_id.to_string(),
            item_id: item.id.clone(),
            title: item.title.clone(),
            kind: item.kind.clone(),
            action: item.action.clone(),
            tab_id: item.tab_id.clone(),
            open_tab: item.open_tab,
            url: item.url.clone(),
            profile: item.profile.clone(),
            width: item.width,
            height: item.height,
            checked: item.checked,
        }
    }
}

/// Whether a menu id belongs to a plugin tray entry.
pub(crate) fn is_extension_tray_menu_id(menu_id: &str) -> bool {
    menu_id.starts_with(MENU_ID_PREFIX)
}

fn tray_manifest_title(
    record: &InstalledPluginRecord,
) -> (String, BTreeMap<String, String>) {
    match record.tray.as_ref() {
        Some(tray) => (tray.title.clone(), tray.titles.clone()),
        None => (String::new(), BTreeMap::new()),
    }
}

/// The menu a plugin currently shows. A dynamic override always wins, even
/// when it is an empty list (the page explicitly hid its menu).
fn effective_snapshot(record: &InstalledPluginRecord) -> ExtensionTrayItemsSnapshot {
    let (title, titles) = tray_manifest_title(record);
    if let Some(items) = locked_dynamic().get(&record.id).cloned() {
        return ExtensionTrayItemsSnapshot {
            source: "dynamic".to_string(),
            title,
            titles,
            items,
        };
    }
    if let Some(tray) = record.tray.as_ref() {
        if !tray.items.is_empty() {
            return ExtensionTrayItemsSnapshot {
                source: "manifest".to_string(),
                title,
                titles,
                items: tray.items.clone(),
            };
        }
    }
    ExtensionTrayItemsSnapshot {
        source: "none".to_string(),
        title,
        titles,
        items: Vec::new(),
    }
}

fn load_enabled_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    let record = store::get_installed_plugin(db, plugin_id)?
        .ok_or_else(|| format!("Plugin '{plugin_id}' is not installed"))?;
    if !record.enabled {
        return Err(format!("Plugin '{plugin_id}' is disabled"));
    }
    Ok(record)
}

/// The plugin record plus the `tray:menu` permission check used by the runtime
/// menu API. A static manifest menu never goes through this path.
fn load_enabled_tray_plugin(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<InstalledPluginRecord, String> {
    let record = load_enabled_plugin(db, plugin_id)?;
    if !record
        .permissions
        .iter()
        .any(|permission| permission == TRAY_MENU_PERMISSION)
    {
        return Err(format!(
            "Plugin '{}' does not declare the '{}' permission",
            record.display_name, TRAY_MENU_PERMISSION
        ));
    }
    Ok(record)
}

/// Replace one plugin's tray menu at runtime and answer with the new snapshot.
pub fn set_dynamic_items(
    db: &SqliteDbState,
    plugin_id: &str,
    mut items: Vec<PluginTrayMenuItem>,
) -> Result<ExtensionTrayItemsSnapshot, String> {
    let record = load_enabled_tray_plugin(db, plugin_id)?;
    normalise_tray_items(&mut items);
    validate_tray_items(&items)?;
    locked_dynamic().insert(plugin_id.to_string(), items);
    Ok(effective_snapshot(&record))
}

/// Drop one plugin's runtime override, making its static manifest effective
/// again.
pub fn clear_dynamic_items(plugin_id: &str) {
    locked_dynamic().remove(plugin_id);
}

/// Drop every trace of one plugin from the tray state. Called when a plugin is
/// disabled, uninstalled or reloaded.
pub fn clear_for_plugin(plugin_id: &str) {
    locked_dynamic().remove(plugin_id);
    locked_actions().retain(|_, entry| entry.plugin_id != plugin_id);
}

/// Drop overrides that belong to plugins that are no longer installed or
/// enabled. Used by a full reload, which has no single changed id.
pub fn clear_stale_dynamic_items(db: &SqliteDbState) -> Result<(), String> {
    let available: HashMap<String, bool> = store::list_installed_plugins(db)?
        .into_iter()
        .map(|record| (record.id, record.enabled))
        .collect();
    let is_available = |plugin_id: &str| available.get(plugin_id).copied().unwrap_or(false);
    locked_dynamic().retain(|plugin_id, _| is_available(plugin_id));
    locked_actions().retain(|_, entry| is_available(&entry.plugin_id));
    Ok(())
}

/// The menu one plugin currently shows, as the plugin page sees it.
pub fn get_effective_items(
    db: &SqliteDbState,
    plugin_id: &str,
) -> Result<ExtensionTrayItemsSnapshot, String> {
    let record = load_enabled_plugin(db, plugin_id)?;
    Ok(effective_snapshot(&record))
}

fn localized_title(
    titles: &BTreeMap<String, String>,
    language: &str,
) -> Option<String> {
    let mut candidates: Vec<&str> = vec![language];
    if language.to_ascii_lowercase().starts_with("zh") {
        candidates.extend(["zh-CN", "zh", "en"]);
    } else {
        candidates.extend(["en-US", "en", "zh"]);
    }
    for candidate in candidates {
        if let Some(value) = titles.get(candidate).map(|value| value.trim()) {
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn pick_tray_title(
    titles: &BTreeMap<String, String>,
    title: &str,
    display_name: &str,
    language: &str,
) -> String {
    if let Some(value) = localized_title(titles, language) {
        return value;
    }
    let title = title.trim();
    if !title.is_empty() {
        return title.to_string();
    }
    display_name.trim().to_string()
}

fn pick_item_title(item: &PluginTrayMenuItem, language: &str) -> String {
    localized_title(&item.titles, language).unwrap_or_else(|| item.title.trim().to_string())
}

/// Build one submenu per enabled plugin whose effective tray menu is not
/// empty. Also refreshes [`ACTIVE_MENU_ACTIONS`] for the new menu.
pub fn build_extension_tray_submenus<R: Runtime>(
    app: &AppHandle<R>,
    language: &str,
) -> Result<Vec<Submenu<R>>, String> {
    let Some(manager) = app.try_state::<PluginManagerState>() else {
        // The tray can be created before the plugin manager is registered in
        // tests; an absent manager simply contributes no plugin sections.
        return Ok(Vec::new());
    };
    let records = store::list_installed_plugins(manager.db())?;
    let mut actions = HashMap::new();
    let mut sequence = 0u64;
    let mut submenus = Vec::new();

    for record in records.iter().filter(|record| record.enabled) {
        let snapshot = effective_snapshot(record);
        if snapshot.items.is_empty() {
            continue;
        }
        let sha = plugin_hash_prefix(&record.id);
        let title = pick_tray_title(
            &snapshot.titles,
            &snapshot.title,
            &record.display_name,
            language,
        );
        let submenu = Submenu::with_id(
            app,
            format!("{MENU_ID_PREFIX}menu_{sha}"),
            &title,
            true,
        )
        .map_err(|error| error.to_string())?;
        append_tray_items(
            app,
            &submenu,
            &snapshot.items,
            record,
            &sha,
            language,
            &mut sequence,
            &mut actions,
        )?;
        submenus.push(submenu);
    }

    let mut active = locked_actions();
    active.clear();
    active.extend(actions);
    Ok(submenus)
}

#[allow(clippy::too_many_arguments)]
fn append_tray_items<R: Runtime>(
    app: &AppHandle<R>,
    parent: &Submenu<R>,
    items: &[PluginTrayMenuItem],
    record: &InstalledPluginRecord,
    sha: &str,
    language: &str,
    sequence: &mut u64,
    actions: &mut HashMap<String, TrayClickEntry>,
) -> Result<(), String> {
    for item in items {
        match item.kind.as_str() {
            "separator" => {
                let separator =
                    PredefinedMenuItem::separator(app).map_err(|error| error.to_string())?;
                parent.append(&separator).map_err(|error| error.to_string())?;
            }
            "submenu" => {
                *sequence += 1;
                let title = pick_item_title(item, language);
                let submenu = Submenu::with_id(
                    app,
                    format!("{MENU_ID_PREFIX}{sha}::sub{sequence}"),
                    &title,
                    item.enabled,
                )
                .map_err(|error| error.to_string())?;
                append_tray_items(
                    app, &submenu, &item.children, record, sha, language, sequence, actions,
                )?;
                parent.append(&submenu).map_err(|error| error.to_string())?;
            }
            "check" => {
                *sequence += 1;
                let menu_id = format!("{MENU_ID_PREFIX}{sha}::{sequence}");
                let title = pick_item_title(item, language);
                let entry = CheckMenuItem::with_id(
                    app,
                    &menu_id,
                    &title,
                    item.enabled,
                    item.checked,
                    None::<&str>,
                )
                .map_err(|error| error.to_string())?;
                parent.append(&entry).map_err(|error| error.to_string())?;
                actions.insert(menu_id, TrayClickEntry::from_item(&record.id, item));
            }
            _ => {
                *sequence += 1;
                let menu_id = format!("{MENU_ID_PREFIX}{sha}::{sequence}");
                let title = pick_item_title(item, language);
                let entry = MenuItem::with_id(
                    app,
                    &menu_id,
                    &title,
                    item.enabled,
                    None::<&str>,
                )
                .map_err(|error| error.to_string())?;
                parent.append(&entry).map_err(|error| error.to_string())?;
                actions.insert(menu_id, TrayClickEntry::from_item(&record.id, item));
            }
        }
    }
    Ok(())
}

/// Handle a click on a menu id this module created.
pub async fn handle_tray_menu_click<R: Runtime>(
    app: &AppHandle<R>,
    menu_id: &str,
) -> Result<(), String> {
    let entry = locked_actions().get(menu_id).cloned();
    let Some(entry) = entry else {
        // A stale id from a menu that has already been replaced.
        return Ok(());
    };
    dispatch_tray_entry(app, entry).await
}

/// Trigger one item by id, as the plugin page does through
/// `plugins_extension_tray_trigger_item`. Shares the click dispatch chain.
pub async fn trigger_tray_item_by_id<R: Runtime>(
    app: &AppHandle<R>,
    plugin_id: &str,
    item_id: &str,
) -> Result<(), String> {
    let Some(manager) = app.try_state::<PluginManagerState>() else {
        return Err("Plugin manager is not available".to_string());
    };
    let record = load_enabled_plugin(manager.db(), plugin_id)?;
    let snapshot = effective_snapshot(&record);
    let Some(item) = find_tray_item(&snapshot.items, item_id) else {
        return Err(format!(
            "Plugin '{plugin_id}' has no tray item '{item_id}'"
        ));
    };
    if item.kind != "item" && item.kind != "check" {
        return Err(format!(
            "Tray item '{item_id}' is not a clickable item"
        ));
    }
    dispatch_tray_entry(app, TrayClickEntry::from_item(plugin_id, item)).await
}

fn find_tray_item<'a>(
    items: &'a [PluginTrayMenuItem],
    item_id: &str,
) -> Option<&'a PluginTrayMenuItem> {
    for item in items {
        if item.kind != "separator"
            && item.kind != "submenu"
            && item.id == item_id
        {
            return Some(item);
        }
        if let Some(found) = find_tray_item(&item.children, item_id) {
            return Some(found);
        }
    }
    None
}

fn set_item_checked(items: &mut [PluginTrayMenuItem], item_id: &str, checked: bool) -> bool {
    for item in items {
        if item.kind != "separator" && item.kind != "submenu" && item.id == item_id {
            item.checked = checked;
            return true;
        }
        if set_item_checked(&mut item.children, item_id, checked) {
            return true;
        }
    }
    false
}

/// Flip a check item and remember the new state. Without a dynamic override
/// the static manifest is copied into the dynamic table first, so the flip
/// survives tray rebuilds until the plugin clears or replaces its menu.
fn toggle_check_state(record: &InstalledPluginRecord, item_id: &str, checked: bool) {
    let mut dynamic = locked_dynamic();
    if !dynamic.contains_key(&record.id) {
        let Some(tray) = record.tray.as_ref() else {
            return;
        };
        if tray.items.is_empty() {
            return;
        }
        dynamic.insert(record.id.clone(), tray.items.clone());
    }
    if let Some(items) = dynamic.get_mut(&record.id) {
        set_item_checked(items, item_id, checked);
    }
}

async fn dispatch_tray_entry<R: Runtime>(
    app: &AppHandle<R>,
    mut entry: TrayClickEntry,
) -> Result<(), String> {
    let Some(manager) = app.try_state::<PluginManagerState>() else {
        return Err("Plugin manager is not available".to_string());
    };
    let manager = manager.inner().clone();
    let record = load_enabled_plugin(manager.db(), &entry.plugin_id)?;

    if entry.kind == "check" {
        entry.checked = !entry.checked;
        toggle_check_state(&record, &entry.item_id, entry.checked);
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = crate::tray::refresh_tray_menus(&app_handle).await {
                log::warn!(
                    "Failed to refresh the tray after a plugin tray toggle: {error}"
                );
            }
        });
    }

    match entry.action.as_str() {
        "openWindow" => {
            let url = entry
                .url
                .as_deref()
                .ok_or_else(|| "The tray item has no url".to_string())?;
            // `open_window` re-checks this; checking first keeps the error
            // independent of the window creation path.
            extension_webview::ensure_allowed(manager.db(), &entry.plugin_id)?;
            let slot_id = tray_window_slot(&entry.item_id);
            extension_webview::open_window(
                app,
                &manager,
                &entry.plugin_id,
                &slot_id,
                url,
                Some(entry.title.as_str()),
                entry.profile.as_deref(),
                entry.width.map(f64::from),
                entry.height.map(f64::from),
            )
            .await
        }
        "openTab" => open_tab_or_emit(app, &entry, &record).await,
        "event" if entry.open_tab => open_tab_or_emit(app, &entry, &record).await,
        "event" => emit_tray_click(app, &entry, None),
        other => Err(format!("Unknown tray action '{other}'")),
    }
}

async fn open_tab_or_emit<R: Runtime>(
    app: &AppHandle<R>,
    entry: &TrayClickEntry,
    record: &InstalledPluginRecord,
) -> Result<(), String> {
    let tab_id = entry
        .tab_id
        .clone()
        .or_else(|| record.tabs.first().map(|tab| tab.id.clone()))
        .ok_or_else(|| {
            format!(
                "Plugin '{}' has no tab to open for tray item '{}'",
                entry.plugin_id, entry.item_id
            )
        })?;
    let route = format!(
        "/workbench/{}/{}",
        encode_path_segment(&entry.plugin_id),
        encode_path_segment(&tab_id)
    );
    crate::tray::navigate_main_window_to_route(app, &route);
    emit_tray_click(app, entry, Some(&tab_id))
}

fn emit_tray_click<R: Runtime>(
    app: &AppHandle<R>,
    entry: &TrayClickEntry,
    tab_id: Option<&str>,
) -> Result<(), String> {
    let sequence = TRAY_CLICK_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
    app.emit(
        TRAY_CLICK_EVENT,
        json!({
            "seq": sequence,
            "pluginId": entry.plugin_id,
            "tabId": tab_id,
            "itemId": entry.item_id,
            "checked": entry.checked,
        }),
    )
    .map_err(|error| format!("Failed to emit the plugin tray click: {error}"))
}

/// An item id is a safe slot id already; `tray-` plus truncation keeps the
/// result inside the webview slot rule (`^[a-z0-9][a-z0-9_-]{0,39}$`).
fn tray_window_slot(item_id: &str) -> String {
    let mut slot = String::from("tray-");
    slot.extend(
        item_id
            .chars()
            .filter(|character| {
                character.is_ascii_lowercase()
                    || character.is_ascii_digit()
                    || matches!(character, '_' | '-')
            })
            .take(35),
    );
    slot
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::types::{PluginTabManifest, PluginTrayManifest};

    /// The tray registries are process-wide statics, so tests that write them
    /// must not run in parallel with each other.
    static TRAY_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_tray_state() -> MutexGuard<'static, ()> {
        TRAY_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn test_manager() -> (PluginManagerState, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteDbState::in_memory_for_test().unwrap();
        (
            super::super::PluginManager::new(db, root.path().to_path_buf()),
            root,
        )
    }

    fn tray_item(id: &str, title: &str) -> PluginTrayMenuItem {
        PluginTrayMenuItem {
            id: id.to_string(),
            title: title.to_string(),
            ..PluginTrayMenuItem::default()
        }
    }

    fn insert_plugin(
        db: &SqliteDbState,
        id: &str,
        enabled: bool,
        permissions: Vec<String>,
        tray: Option<PluginTrayManifest>,
    ) {
        store::upsert_installed_plugin(
            db,
            &InstalledPluginRecord {
                id: id.to_string(),
                package_name: id.to_string(),
                display_name: "Tray Demo".to_string(),
                kind: super::super::types::PluginKind::Extension,
                enabled,
                source_type: "local".to_string(),
                permissions,
                tray,
                tabs: vec![PluginTabManifest {
                    id: "board".to_string(),
                    title: "Board".to_string(),
                    entry_file: "index.html".to_string(),
                    ..PluginTabManifest::default()
                }],
                ..InstalledPluginRecord::default()
            },
        )
        .unwrap();
    }

    fn static_tray() -> PluginTrayManifest {
        PluginTrayManifest {
            title: "Demo".to_string(),
            titles: BTreeMap::from([("zh".to_string(), "演示".to_string())]),
            items: vec![
                tray_item("run", "Run"),
                PluginTrayMenuItem {
                    kind: "separator".to_string(),
                    ..PluginTrayMenuItem::default()
                },
                PluginTrayMenuItem {
                    kind: "check".to_string(),
                    id: "flag".to_string(),
                    title: "Flag".to_string(),
                    checked: true,
                    ..PluginTrayMenuItem::default()
                },
            ],
        }
    }

    #[test]
    fn manifest_menu_is_the_effective_menu_without_an_override() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            Vec::new(),
            Some(static_tray()),
        );
        let snapshot = get_effective_items(manager.db(), "tray-demo").unwrap();
        assert_eq!(snapshot.source, "manifest");
        assert_eq!(snapshot.title, "Demo");
        assert_eq!(snapshot.items.len(), 3);
        assert_eq!(snapshot.items[0].title, "Run");
    }

    #[test]
    fn dynamic_items_need_the_permission_and_win_over_the_manifest() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            vec![TRAY_MENU_PERMISSION.to_string()],
            Some(static_tray()),
        );

        let dynamic = vec![tray_item("dynamic", "Dynamic")];
        let snapshot =
            set_dynamic_items(manager.db(), "tray-demo", dynamic.clone()).unwrap();
        assert_eq!(snapshot.source, "dynamic");
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.items[0].id, "dynamic");
        // Title metadata still comes from the manifest.
        assert_eq!(snapshot.title, "Demo");

        clear_dynamic_items("tray-demo");
        let fallback = get_effective_items(manager.db(), "tray-demo").unwrap();
        assert_eq!(fallback.source, "manifest");
        assert_eq!(fallback.items.len(), 3);
    }

    #[test]
    fn an_empty_dynamic_override_hides_the_static_menu() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            vec![TRAY_MENU_PERMISSION.to_string()],
            Some(static_tray()),
        );
        let snapshot = set_dynamic_items(manager.db(), "tray-demo", Vec::new()).unwrap();
        assert_eq!(snapshot.source, "dynamic");
        assert!(snapshot.items.is_empty());
        clear_dynamic_items("tray-demo");
    }

    #[test]
    fn dynamic_items_are_refused_without_the_permission() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            Vec::new(),
            Some(static_tray()),
        );
        let error = set_dynamic_items(
            manager.db(),
            "tray-demo",
            vec![tray_item("run", "Run")],
        )
        .unwrap_err();
        assert!(error.contains(TRAY_MENU_PERMISSION), "{error}");
    }

    #[test]
    fn dynamic_items_are_refused_for_a_disabled_plugin() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            false,
            vec![TRAY_MENU_PERMISSION.to_string()],
            Some(static_tray()),
        );
        let error = set_dynamic_items(
            manager.db(),
            "tray-demo",
            vec![tray_item("run", "Run")],
        )
        .unwrap_err();
        assert!(error.contains("disabled"), "{error}");
    }

    #[test]
    fn stale_and_disabled_overrides_are_cleared() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            vec![TRAY_MENU_PERMISSION.to_string()],
            Some(static_tray()),
        );
        set_dynamic_items(
            manager.db(),
            "tray-demo",
            vec![tray_item("run", "Run")],
        )
        .unwrap();
        let mut record = store::get_installed_plugin(manager.db(), "tray-demo")
            .unwrap()
            .unwrap();
        record.enabled = false;
        store::upsert_installed_plugin(manager.db(), &record).unwrap();

        clear_stale_dynamic_items(manager.db()).unwrap();
        assert!(locked_dynamic().get("tray-demo").is_none());
    }

    #[test]
    fn checking_an_item_flips_the_dynamic_override() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            Vec::new(),
            Some(static_tray()),
        );
        let record = store::get_installed_plugin(manager.db(), "tray-demo")
            .unwrap()
            .unwrap();
        assert!(record.tray.as_ref().unwrap().items[2].checked);

        toggle_check_state(&record, "flag", false);
        let snapshot = get_effective_items(manager.db(), "tray-demo").unwrap();
        assert_eq!(snapshot.source, "dynamic");
        assert!(!snapshot.items[2].checked);
        clear_dynamic_items("tray-demo");
    }

    #[test]
    fn tray_window_slots_stay_inside_the_webview_rule() {
        let _guard = lock_tray_state();
        assert_eq!(tray_window_slot("run"), "tray-run");
        let long = tray_window_slot("a".repeat(40).as_str());
        assert!(long.len() <= 40);
        assert!(long.starts_with('t'));
        assert!(long.chars().all(|character| character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, '_' | '-')));
        assert!(!tray_window_slot("../bad id").contains('.'));
    }

    #[test]
    fn submenus_build_clickable_entries_and_localized_titles() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            Vec::new(),
            Some(static_tray()),
        );
        let app = tauri::test::mock_app();
        app.manage(manager.clone());

        let submenus =
            build_extension_tray_submenus(app.handle(), "zh-CN").expect("tray submenus");
        assert_eq!(submenus.len(), 1);
        assert_eq!(submenus[0].text().expect("submenu title"), "演示");
        let items = submenus[0].items().expect("submenu items");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].as_menuitem().unwrap().text().unwrap(), "Run");
        assert!(items[1].as_predefined_menuitem().is_some());
        let check = items[2].as_check_menuitem().expect("check item");
        assert!(check.is_checked().unwrap());

        let actions = locked_actions();
        assert_eq!(actions.len(), 2);
        assert!(actions.values().any(|entry| entry.item_id == "run"));
        assert!(actions
            .values()
            .any(|entry| entry.item_id == "flag" && entry.kind == "check"));
        drop(actions);

        // A second build replaces the stale registry rather than growing it.
        let rebuilt =
            build_extension_tray_submenus(app.handle(), "en-US").expect("rebuilt submenus");
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(locked_actions().len(), 2);
        clear_for_plugin("tray-demo");
        assert!(locked_actions().is_empty());
    }

    #[test]
    fn dynamic_items_share_the_manifest_validation() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            true,
            vec![TRAY_MENU_PERMISSION.to_string()],
            None,
        );

        let too_deep = vec![PluginTrayMenuItem {
            kind: "submenu".to_string(),
            title: "One".to_string(),
            children: vec![PluginTrayMenuItem {
                kind: "submenu".to_string(),
                title: "Two".to_string(),
                children: vec![tray_item("run", "Run")],
                ..PluginTrayMenuItem::default()
            }],
            ..PluginTrayMenuItem::default()
        }];
        let error = set_dynamic_items(manager.db(), "tray-demo", too_deep).unwrap_err();
        assert!(error.contains("two levels"), "{error}");

        let too_many = (0..crate::plugins::installer::MAX_TRAY_ITEMS + 1)
            .map(|index| tray_item(&format!("item-{index}"), "Item"))
            .collect::<Vec<_>>();
        let error = set_dynamic_items(manager.db(), "tray-demo", too_many).unwrap_err();
        assert!(error.contains("at most"), "{error}");

        let bad_url = vec![PluginTrayMenuItem {
            id: "open".to_string(),
            title: "Open".to_string(),
            action: "openWindow".to_string(),
            url: Some("file:///etc/passwd".to_string()),
            ..PluginTrayMenuItem::default()
        }];
        let error = set_dynamic_items(manager.db(), "tray-demo", bad_url).unwrap_err();
        assert!(error.contains("http"), "{error}");
    }

    #[test]
    fn disabled_plugins_contribute_no_submenu() {
        let _guard = lock_tray_state();
        let (manager, _root) = test_manager();
        insert_plugin(
            manager.db(),
            "tray-demo",
            false,
            Vec::new(),
            Some(static_tray()),
        );
        let app = tauri::test::mock_app();
        app.manage(manager.clone());
        let submenus = build_extension_tray_submenus(app.handle(), "en-US").unwrap();
        assert!(submenus.is_empty());
        assert!(locked_actions().is_empty());
    }
}
